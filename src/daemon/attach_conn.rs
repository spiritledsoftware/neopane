//! The daemon's side of a new attach (ADR 0013): a connection waiting for
//! its hello, read without blocking, and the frames that answer it.
//! `docs/attach-protocol.md` is the reference.

use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use super::fdpass;
use super::pane_helper;
use crate::attach::{self, ATTACH_PROTOCOL_VERSION, Accept, End, Frame, Hello, Message, Refusal};
use crate::attach::{PaneId, Terminal, Transport};
use crate::log;
use crate::term::modes;

/// How long a connected peer has to send its hello.
pub(crate) const HELLO_TIMEOUT: Duration = Duration::from_secs(2);

/// Bytes read from a pending connection at a time.
const READ_SIZE: usize = 64 << 10;

/// A connection whose hello hasn't all arrived. Its socket is non-blocking.
#[derive(Debug)]
pub(crate) struct Pending {
    pub(crate) stream: UnixStream,
    buf: Vec<u8>,
    /// The terminal that rode on the hello's first byte, under `fd`.
    tty: Option<OwnedFd>,
    /// When it's refused if its hello still hasn't come.
    pub(crate) deadline: Instant,
}

/// A connection's hello, read whole or failed, and what came with it.
#[derive(Debug)]
pub(crate) struct Arrived {
    pub(crate) stream: UnixStream,
    pub(crate) tty: Option<OwnedFd>,
    pub(crate) hello: Result<Hello, attach::Error>,
    /// Whether a hello that can't be read still says it is a requested
    /// pane's, and the pane it names, if that can still be told.
    pub(crate) requested: bool,
    pub(crate) pane: Option<PaneId>,
    /// When its last byte was read, as `log::trace_now` has it: L9 is
    /// timed from here.
    pub(crate) at: u64,
    /// Frames sent after the hello, such as a size.
    pub(crate) rest: Vec<u8>,
}

/// What a read of a pending connection found.
#[derive(Debug)]
pub(crate) enum Step {
    /// Its hello isn't all here yet.
    Waiting(Pending),
    Arrived(Box<Arrived>),
    /// It hung up, or its socket failed, before its hello. Its socket is
    /// still open, for the caller to stop watching before it closes.
    Gone(UnixStream),
}

impl Pending {
    /// A connection the daemon just accepted, its hello due within
    /// `timeout`. Refused `user`, and None, when its peer runs as another
    /// user than `uid`, the daemon's.
    pub(crate) fn new(
        stream: UnixStream,
        timeout: Duration,
        uid: u32,
    ) -> io::Result<Option<Pending>> {
        if pane_helper::peer_uid(&stream)? != uid {
            refuse(
                stream,
                End::refusal(Refusal::User, "you run as another user than the daemon"),
            );
            return Ok(None);
        }
        stream.set_nonblocking(true)?;
        Ok(Some(Pending {
            stream,
            buf: Vec::new(),
            tty: None,
            deadline: Instant::now() + timeout,
        }))
    }

    /// Reads what has come, without blocking.
    pub(crate) fn read(mut self) -> Step {
        let mut chunk = vec![0u8; READ_SIZE];
        loop {
            let r = match fdpass::recv(&self.stream, &mut chunk) {
                Ok(r) => r,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Step::Waiting(self),
                Err(_) => return Step::Gone(self.stream),
            };
            if let Some(fd) = r.fd {
                // SAFETY: a passed fd is ours alone; a second one is closed.
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                self.tty.get_or_insert(fd);
            }
            if r.len == 0 {
                return Step::Gone(self.stream);
            }
            self.buf.extend_from_slice(&chunk[..r.len]);
            match Frame::decode(&self.buf) {
                Ok(None) => continue,
                Ok(Some((frame, n))) => {
                    let at = log::trace_now();
                    let rest = self.buf.split_off(n);
                    let hello = Message::decode_hello(&frame);
                    let unreadable = hello.is_err() && frame.kind == b'h';
                    let requested = unreadable && Hello::reads_requested(&frame.payload);
                    let pane = if requested {
                        Hello::requested_pane(&frame.payload)
                    } else {
                        None
                    };
                    return Step::Arrived(Box::new(Arrived {
                        stream: self.stream,
                        tty: self.tty,
                        hello,
                        requested,
                        pane,
                        at,
                        rest,
                    }));
                }
                Err(e) => {
                    return Step::Arrived(Box::new(Arrived {
                        stream: self.stream,
                        tty: self.tty,
                        hello: Err(e),
                        requested: false,
                        pane: None,
                        at: log::trace_now(),
                        rest: Vec::new(),
                    }));
                }
            }
        }
    }

    /// Waits up to its deadline for the whole hello, blocking: for the
    /// launcher's attach before the loop runs, and the debug daemons.
    pub(crate) fn read_blocking(mut self) -> Step {
        loop {
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                send_end(&self.stream, no_hello());
                return Step::Gone(self.stream);
            }
            let mut fds = [libc::pollfd {
                fd: self.stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
            // SAFETY: one valid pollfd.
            unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) };
            match self.read() {
                Step::Waiting(p) => self = p,
                done => return done,
            }
        }
    }

    /// Its deadline passed with no hello: refused, and closed.
    pub(crate) fn time_out(self) {
        refuse(self.stream, no_hello());
    }
}

/// The refusal of a connection whose hello didn't come in time.
fn no_hello() -> End {
    let secs = HELLO_TIMEOUT.as_secs();
    End::refusal(Refusal::Hello, format!("no hello within {secs} s"))
}

/// This process's effective user id: the user a daemon lets attach.
pub(crate) fn euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() }
}

/// Sends `end`, without waiting for room, and hangs up.
pub(crate) fn refuse(stream: UnixStream, end: End) {
    send_end(&stream, end);
}

/// Sends `end`, the last frame, without waiting for room: a connection
/// whose socket is full is hung up on without it.
pub(crate) fn send_end(stream: &UnixStream, end: End) {
    let _ = stream.set_nonblocking(true);
    if let Ok(bytes) = Message::End(end).encode() {
        let _ = (&*stream).write(&bytes);
    }
}

/// The reply to a control request, from the daemon named `name`: `ok`,
/// any `message`, and what `status` adds.
pub(crate) fn reply(
    name: &str,
    ok: bool,
    message: Option<String>,
    status: Option<attach::Status>,
) -> attach::Reply {
    attach::Reply {
        ok,
        message,
        v: ATTACH_PROTOCOL_VERSION,
        build: attach::build().to_string(),
        name: name.to_string(),
        pid: std::process::id(),
        status,
        waited: None,
    }
}

/// What `status` says of the daemon at `address`, logging to `log`, while
/// it has nothing more to tell: no pane, no pane provider, nothing unsaved,
/// whether kept as `kept` says, and Neovim's directory unknown.
pub(crate) fn idle_status(address: &super::dir::Address, log: &str, kept: bool) -> attach::Status {
    attach::Status {
        address: address.as_arg().as_encoded_bytes().to_vec(),
        panes: 0,
        unsaved: Vec::new(),
        provider: super::daemon::control::NoProvider::None.to_string(),
        dir: None,
        kept: Some(kept),
        capabilities: Some(Vec::new()),
        unsupported: Some(Vec::new()),
        log: Some(log.as_bytes().to_vec()),
        terminals: Some(Vec::new()),
    }
}

/// Refuses an attach that came as the daemon ends, `stopping`.
pub(crate) fn refuse_stopping(stream: UnixStream) {
    refuse(
        stream,
        End::refusal(Refusal::Stopping, "the daemon is ending"),
    );
}

/// How long a control request's reply may wait for room in its socket: a
/// status naming many files may not fit at once.
const REPLY_WITHIN: Duration = Duration::from_millis(500);

/// Sends `reply`, the last frame, and hangs up. A peer that doesn't take it
/// within `REPLY_WITHIN` is hung up on.
pub(crate) fn send_reply(stream: &UnixStream, reply: attach::Reply) {
    let Ok(bytes) = Message::Reply(reply).encode() else {
        return;
    };
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(REPLY_WITHIN));
    let _ = (&*stream).write_all(&bytes);
}

/// The `a` frame accepting an attach: this build, the daemon's name and its
/// log's path.
pub(crate) fn accept_frame(daemon: &str, log: &str) -> Vec<u8> {
    Message::Accept(Accept {
        v: ATTACH_PROTOCOL_VERSION,
        build: attach::build().to_string(),
        daemon: daemon.to_string(),
        log: log.as_bytes().to_vec(),
        features: Vec::new(),
    })
    .encode()
    .expect("an accept fits a frame")
}

/// Sends the `a` frame and the `u` frame with the undo bytes, in one write,
/// waiting for room: the first thing on a new connection, which has room
/// for it, before the daemon sets any of the terminal's modes.
pub(crate) fn send_accept(stream: &UnixStream, daemon: &str, log: &str) -> io::Result<()> {
    let mut bytes = accept_frame(daemon, log);
    let undo = Message::Undo(modes::undo()).encode();
    bytes.extend_from_slice(&undo.expect("the undo bytes fit a `u`"));
    (&*stream).write_all(&bytes)
}

/// Whether a requested or self-attached terminal can be taken: relayed, or
/// under `fd` with a terminal handed over.
pub(crate) fn check_terminal(t: &Terminal, tty: Option<&OwnedFd>) -> Result<(), End> {
    if t.transport == Transport::Relay {
        return Ok(());
    }
    let Some(tty) = tty else {
        return Err(End::refusal(
            Refusal::Terminal,
            "no terminal came with the hello",
        ));
    };
    // SAFETY: `isatty` only inspects the fd.
    if unsafe { libc::isatty(tty.as_raw_fd()) } == 0 {
        return Err(End::refusal(
            Refusal::Terminal,
            "the handed-over file isn't a terminal",
        ));
    }
    Ok(())
}

/// Whether self-attaching terminal `t` comes from the daemon at
/// `address`'s own Neovim (`nested`, ADR 0013, #91 decision 31): `$<NAME>`
/// there is that address, and its tty is one of Neovim's terminals, or it
/// has none. A tmux started from a `:terminal`, which inherited the
/// variable, isn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Nesting {
    No,
    Yes,
    /// Its tty decides: whether it's one of Neovim's terminals' ptys.
    IfNeovims,
}

/// How `nested` goes for self-attaching terminal `t` (see `Nesting`).
pub(crate) fn nesting(t: &Terminal, address: &std::ffi::OsStr) -> Nesting {
    if attach::env_value(&t.env, &super::find::inside_var()) != Some(address.as_encoded_bytes()) {
        Nesting::No
    } else if t.tty.is_empty() {
        Nesting::Yes
    } else {
        Nesting::IfNeovims
    }
}

/// What an attach's hello says of its `terminal`, handed over as `tty`
/// unless relayed, with a self-attach's `hint`, for choosing and reach.
pub(crate) fn attach_hello_of(
    terminal: &crate::attach::Terminal,
    tty: Option<&std::os::fd::OwnedFd>,
    hint: Option<String>,
) -> super::pane::AttachHello {
    super::pane::AttachHello {
        pid: terminal.pid,
        tty: terminal.tty.clone(),
        tty_why: terminal.tty_why.clone(),
        device: tty_device(tty, &terminal.tty),
        env: terminal.env.clone(),
        cwd: terminal.cwd.clone(),
        hint,
    }
}

/// The device of an attaching terminal (`st_rdev`): of `tty`, the
/// terminal handed over, else of the device at `path`, the hello's tty, as
/// a relayed attach has it. None if neither is a terminal.
pub(crate) fn tty_device(tty: Option<&OwnedFd>, path: &[u8]) -> Option<u64> {
    match tty {
        Some(fd) => crate::providers::tty::of_fd(fd.as_fd()),
        None => crate::providers::tty::of_path(path),
    }
}

/// A hello's `file` made absolute against its terminal's `cwd`, if it
/// isn't already; links aren't resolved.
pub(crate) fn file_against_cwd(file: &[u8], cwd: &[u8]) -> Vec<u8> {
    if file.starts_with(b"/") || cwd.is_empty() {
        return file.to_vec();
    }
    let mut out = cwd.to_vec();
    if !out.ends_with(b"/") {
        out.push(b'/');
    }
    out.extend_from_slice(file);
    out
}

/// The refusal for a hello that can't be read: its reason, and a message
/// naming the field, or both builds and versions.
pub(crate) fn refusal_of(e: &attach::Error) -> End {
    End::refusal(e.refusal(), e.to_string())
}

/// The fields of a terminal's attach worth logging: never its environment.
pub(crate) fn describe(purpose: &str, pane: Option<&str>, t: &Terminal, build: &str) -> String {
    let s = t.size;
    let tty = match &t.tty_why {
        Some(why) if t.tty.is_empty() => format!("none ({why})"),
        _ => String::from_utf8_lossy(&t.tty).into_owned(),
    };
    format!(
        "{purpose} pane {} transport {} size {}x{} pid {} tty {} build {build}",
        pane.unwrap_or("-"),
        t.transport.name(),
        s.cols,
        s.rows,
        t.pid,
        tty,
    )
}

/// A frame from an attached helper's socket, read into `buf`: its sizes.
/// Unknown kinds are skipped.
pub(crate) fn next_message(buf: &mut Vec<u8>) -> Result<Option<Message>, attach::Error> {
    loop {
        let Some((frame, n)) = Frame::decode(buf)? else {
            return Ok(None);
        };
        buf.drain(..n);
        if let Some(m) = Message::decode(&frame)? {
            return Ok(Some(m));
        }
    }
}

/// A terminal as a test's helper says it is: `cols` x `rows`, under `fd`.
#[cfg(test)]
pub(crate) fn test_terminal(cols: u16, rows: u16) -> Terminal {
    Terminal {
        transport: Transport::Fd,
        size: crate::attach::Size {
            cols,
            rows,
            px: None,
        },
        pid: std::process::id(),
        tty: Vec::new(),
        tty_why: None,
        env: Vec::new(),
        cwd: b"/".to_vec(),
    }
}

/// A requested pane's hello, as a frame.
#[cfg(test)]
pub(crate) fn requested_hello(pane: crate::attach::PaneId, t: Terminal) -> Vec<u8> {
    let purpose = crate::attach::Purpose::Requested { pane, terminal: t };
    Message::Hello(Hello::new(purpose)).encode().unwrap()
}

/// The launcher's hello, as a frame.
#[cfg(test)]
pub(crate) fn self_hello(t: Terminal) -> Vec<u8> {
    let purpose = crate::attach::Purpose::SelfAttach {
        terminal: t,
        provider: None,
        file: None,
        line: None,
    };
    Message::Hello(Hello::new(purpose)).encode().unwrap()
}

/// Every frame `stream` sends until it hangs up.
#[cfg(test)]
pub(crate) fn read_all_frames(stream: &UnixStream) -> Vec<Message> {
    let _ = stream.set_nonblocking(false);
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut &*stream, &mut bytes).unwrap();
    let mut out = Vec::new();
    while let Some(m) = next_message(&mut bytes).unwrap() {
        out.push(m);
    }
    out
}
