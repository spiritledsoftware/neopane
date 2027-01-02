//! The helper (ADR 0013): `<name> attach --address A --pane ID`, which each
//! requested pane's terminal runs, and the launcher's own attach. It checks
//! the daemon runs as its user, waits for its terminal to have a size if it
//! has none, puts its terminal in raw mode, sends its hello with the
//! terminal riding on the first byte, and waits for the answer. Once
//! accepted it sends the terminal's size as it changes, and keeps the latest
//! undo bytes, until the attach ends; then it undoes what the daemon wrote
//! and restores its terminal, however the attach ended.
//! `docs/attach-protocol.md` is the reference.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use super::attach_conn::HELLO_TIMEOUT;
use super::dir::Address;
use super::fdpass;
use crate::attach::frame;
use crate::attach::{
    End, Ending, Frame, Hello, Message, PaneId, Purpose, Refusal, Size, Terminal, Transport,
};
use crate::name::NAME;
use crate::term::raw::Saved;
use crate::term::signals::{self, Signals};

/// How long the helper waits for the daemon's answer.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// The helper never exits sooner after it starts, except by a signal: a
/// terminal that closes as its command exits would take a failure's line
/// with it unread.
pub(crate) const MIN_LIFE: Duration = Duration::from_millis(300);

/// Written before the undo bytes when the daemon cut a frame short, or went
/// without a word: CAN ends a half CSI, and `ESC \` a string.
pub(crate) const CANCEL: &[u8] = b"\x18\x1b\\";

/// How long the helper waits for a terminal with no size to get one before
/// its hello: a terminal may start with no size, as some pane providers'
/// panes do on Linux. Well within the daemon's `HELLO_TIMEOUT`, which counts
/// from the connection. Still with none by then, the hello says
/// `Size::STAND_IN`, and the size is sent once the terminal has one.
pub(crate) const SIZE_WITHIN: Duration = Duration::from_secs(1);
const _: () = assert!(SIZE_WITHIN.as_millis() * 2 <= HELLO_TIMEOUT.as_millis());

/// How often the helper looks again at a terminal with no size.
const SIZE_POLL: Duration = Duration::from_millis(10);

/// The signals that stop the helper. SIGHUP keeps its default action: the
/// terminal is gone.
const STOPPING: [i32; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGQUIT];

/// What the helper attaches as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// A requested pane's terminal, with its pane id.
    Requested(PaneId),
    /// The launcher's terminal.
    SelfAttach,
}

/// How the helper ends: its exit status, and the line it prints on stderr
/// after `<name>: `, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    pub status: u8,
    pub message: Option<String>,
    /// Stopped by a signal: at once, quietly.
    pub(crate) by_signal: bool,
}

impl Exit {
    fn ok() -> Exit {
        Exit {
            status: 0,
            message: None,
            by_signal: false,
        }
    }

    fn fail(message: impl Into<String>) -> Exit {
        Exit {
            status: 1,
            message: Some(message.into()),
            by_signal: false,
        }
    }

    fn signalled() -> Exit {
        Exit {
            status: 1,
            message: None,
            by_signal: true,
        }
    }
}

/// Attaches stdin's terminal to the daemon at `address`, and waits until
/// the attach ends. A failed self-attach then waits for a key, unless a
/// shell started it as a job.
pub fn run(address: &Address, want: Want, transport: Transport) -> Exit {
    run_as(address, Attach::new(want, transport))
}

/// What a self-attach asks of the daemon, beyond a pane.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opening {
    /// The file to open in a new window, absolute, and the cursor's line in
    /// it.
    pub file: Option<Vec<u8>>,
    pub line: Option<u32>,
    /// `--provider P`, the hint, as given (see `provider_hint`).
    pub provider: Option<OsString>,
}

/// Self-attaches stdin's terminal to the daemon at `address`, as `run`
/// does, asking for what `opening` says.
pub fn run_self(address: &Address, transport: Transport, opening: Opening) -> Exit {
    let how = Attach {
        file: opening.file,
        line: opening.line,
        provider: opening.provider,
        ..Attach::new(Want::SelfAttach, transport)
    };
    run_as(address, how)
}

fn run_as(address: &Address, how: Attach) -> Exit {
    let exit = attach_stdin(address, &how);
    if !exit.by_signal {
        wait_out(how.started + how.min_life);
    }
    exit
}

fn attach_stdin(address: &Address, how: &Attach) -> Exit {
    let tty = libc::STDIN_FILENO;
    // SAFETY: `isatty` only inspects the fd.
    if unsafe { libc::isatty(tty) } == 0 {
        return Exit::fail("not a terminal");
    }
    // before the hello, so a resize in between isn't missed
    let mut watched = vec![libc::SIGWINCH];
    watched.extend(STOPPING);
    let mut signals = match Signals::init(&watched) {
        Ok(s) => s,
        Err(e) => return Exit::fail(format!("can't watch for signals: {e}")),
    };
    let exit = match address.connect() {
        Ok(stream) => attach_on(stream, tty, how, Some(&mut signals)),
        Err(e) => Exit::fail(format!("can't connect to {address}: {e}")),
    };
    let exit = match how.want {
        Want::SelfAttach => {
            let mut stderr = io::stderr();
            let due = how.started + how.min_life;
            hold_failure(exit, tty, shell_job(), due, &mut stderr, Some(&mut signals))
        }
        Want::Requested(_) => exit,
    };
    signals.deinit();
    exit
}

/// How the helper attaches.
#[derive(Debug, Clone)]
pub(crate) struct Attach {
    pub(crate) want: Want,
    /// For a self-attach: the file to open in a new window, absolute, and
    /// the cursor's line in it.
    pub(crate) file: Option<Vec<u8>>,
    pub(crate) line: Option<u32>,
    /// For a self-attach: `--provider P`, as given (see `provider_hint`).
    pub(crate) provider: Option<OsString>,
    pub(crate) transport: Transport,
    /// How long the daemon has to answer.
    pub(crate) answer_within: Duration,
    /// How long a terminal with no size has to get one before the hello.
    pub(crate) size_within: Duration,
    /// The user the daemon must run as: ours.
    pub(crate) uid: u32,
    /// When the helper started, and how long it lives at least.
    pub(crate) started: Instant,
    pub(crate) min_life: Duration,
}

impl Attach {
    pub(crate) fn new(want: Want, transport: Transport) -> Attach {
        Attach {
            want,
            file: None,
            line: None,
            provider: None,
            transport,
            answer_within: ANSWER_TIMEOUT,
            size_within: SIZE_WITHIN,
            // SAFETY: `geteuid` has no preconditions.
            uid: unsafe { libc::geteuid() },
            started: Instant::now(),
            min_life: MIN_LIFE,
        }
    }
}

/// The helper's work on a connected `stream`, for terminal `tty`, as `how`
/// says; `signals` reports SIGWINCH and the stopping signals, if given. The
/// daemon is checked to run as `how.uid` before the hello. Unless a signal
/// stopped it, it returns no sooner than `how.min_life` after
/// `how.started`.
pub(crate) fn attach_on(
    stream: UnixStream,
    tty: RawFd,
    how: &Attach,
    signals: Option<&mut Signals>,
) -> Exit {
    let exit = attach_with(stream, tty, how, signals);
    if !exit.by_signal {
        wait_out(how.started + how.min_life);
    }
    exit
}

/// Applies the frames `reader` has decoded, handing output to `tty`:
/// `Ok(Some(exit))` for an `End`, `Ok(None)` when none is left, `Err(())`
/// when a frame can't be decoded.
fn drain_frames(
    reader: &mut Reader,
    restore: &mut Restore,
    tty: RawFd,
    want: Want,
) -> Result<Option<Exit>, ()> {
    loop {
        match reader.decoded() {
            Ok(Some(Message::Undo(undo))) => restore.undo = undo,
            Ok(Some(Message::Output(o))) => write_blocking(tty, &o),
            Ok(Some(Message::End(z))) => {
                restore.end(z.cut);
                return Ok(Some(ended(want, &z)));
            }
            Ok(Some(_)) => {}
            Ok(None) => return Ok(None),
            Err(()) => return Err(()),
        }
    }
}

/// Ends the attach as a stop signal has: keeping any latest undo the daemon
/// sent, closing the socket, and restoring the terminal as stopped.
fn stopped_by_signal(reader: &mut Reader, restore: &mut Restore, mut stream: UnixStream) -> Exit {
    if let Some(undo) = reader.latest_undo(&mut stream) {
        restore.undo = undo;
    }
    drop(stream);
    restore.stopped();
    Exit::signalled()
}

fn attach_with(
    mut stream: UnixStream,
    tty: RawFd,
    how: &Attach,
    mut signals: Option<&mut Signals>,
) -> Exit {
    let Attach {
        want,
        transport,
        answer_within,
        uid,
        ..
    } = *how;
    match peer_uid(&stream) {
        Ok(peer) if check_peer(peer, uid) => {}
        Ok(_) => return Exit::fail("the daemon runs as another user"),
        Err(e) => return Exit::fail(format!("can't check the daemon's user: {e}")),
    }
    let size = match first_size(tty, how.size_within, signals.as_deref_mut()) {
        Ok(size) => size,
        Err(exit) => return exit,
    };
    let terminal = terminal_of(tty, transport, size);
    let mut size = terminal.size;
    let purpose = match want {
        Want::Requested(pane) => Purpose::Requested { pane, terminal },
        Want::SelfAttach => Purpose::SelfAttach {
            terminal,
            provider: provider_hint(how.provider.as_deref()),
            file: how.file.clone(),
            line: how.line,
        },
    };
    let hello = match Message::Hello(Hello::new(purpose)).encode() {
        Ok(b) => b,
        Err(_) => return Exit::fail("environment too large"),
    };
    // raw before the hello, keeping what was typed for the daemon
    let saved = match Saved::raw(tty) {
        Ok(s) => s,
        Err(e) => return Exit::fail(format!("can't set the terminal's mode: {e}")),
    };
    let mut restore = Restore {
        tty,
        saved,
        undo: Vec::new(),
        due: how.started + how.min_life,
    };
    let sent = match transport {
        Transport::Fd => fdpass::send(&stream, &hello, tty),
        Transport::Relay => stream.write_all(&hello),
    };
    if let Err(e) = sent {
        restore.end(false);
        return Exit::fail(format!("can't send the hello: {e}"));
    }

    let mut reader = Reader::default();
    let log = match reader.answer(&mut stream, answer_within, signals.as_deref_mut()) {
        Answer::Accepted(log) => log,
        Answer::Refused(z) => {
            restore.end(false);
            return refused(want, &z);
        }
        Answer::Failed(message) => {
            restore.end(false);
            return Exit::fail(message);
        }
        Answer::Signalled => {
            // `a` and `u` may have come all the same
            return stopped_by_signal(&mut reader, &mut restore, stream);
        }
    };
    let gone = |restore: &Restore| {
        restore.end(true);
        Exit::fail(format!(
            "the daemon went away; see {}",
            String::from_utf8_lossy(&log)
        ))
    };

    // a resize between the hello and now
    if let Some(now) = changed_size(tty, &mut size)
        && send_size(&mut stream, now).is_err()
    {
        return gone(&restore);
    }
    loop {
        // what came with the answer, or in the last read
        match drain_frames(&mut reader, &mut restore, tty, want) {
            Ok(Some(exit)) => return exit,
            Ok(None) => {}
            Err(()) => return gone(&restore),
        }
        // the socket, the signals, and under `relay` the terminal
        let mut fds = [libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        }; 3];
        fds[0].fd = stream.as_raw_fd();
        if let Some(s) = &signals {
            fds[1].fd = s.read_fd;
        }
        if transport == Transport::Relay {
            fds[2].fd = tty;
        }
        // SAFETY: valid pollfds; those of fd -1 are ignored.
        if unsafe { libc::poll(fds.as_mut_ptr(), 3, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return gone(&restore);
        }
        if fds[2].revents != 0 {
            match relay_input(tty, &mut stream) {
                Relayed::Sent => {}
                // the daemon closes the pane; what's left of the terminal
                // is restored as on any other way out. The terminal is
                // looked at before the socket, so what the daemon sent in
                // the same poll, its `u` too, is taken first (SPI-1249);
                // read, it also lets the socket close with an end, not a
                // reset as Linux gives a socket closed with data unread.
                Relayed::TerminalGone => {
                    let cut = reader.take_last(&mut stream, &mut restore);
                    drop(stream);
                    restore.end(cut);
                    return Exit::ok();
                }
                Relayed::ReadFailed(e) => {
                    let cut = reader.take_last(&mut stream, &mut restore);
                    drop(stream);
                    restore.end(cut);
                    return Exit::fail(format!("can't read the terminal: {e}"));
                }
                Relayed::DaemonGone => return gone(&restore),
            }
        }
        if fds[1].revents != 0
            && let Some(s) = signals.as_deref_mut()
        {
            let fired = s.drain().unwrap_or_default();
            if stopping(fired) {
                return stopped_by_signal(&mut reader, &mut restore, stream);
            }
            if fired.contains(libc::SIGWINCH)
                && let Some(now) = changed_size(tty, &mut size)
                && send_size(&mut stream, now).is_err()
            {
                return gone(&restore);
            }
        }
        if fds[0].revents != 0 && reader.read_more(&mut stream).is_err() {
            // the daemon's last frames, if it said any before it went
            if let Ok(Some(exit)) = drain_frames(&mut reader, &mut restore, tty, want) {
                return exit;
            }
            return gone(&restore);
        }
    }
}

/// What relaying the terminal's input did.
enum Relayed {
    Sent,
    /// The terminal hung up: a read of nothing, or EIO, as Linux has a
    /// pty's reads once its master closes.
    TerminalGone,
    /// Reading the terminal failed otherwise.
    ReadFailed(io::Error),
    /// The daemon's socket failed.
    DaemonGone,
}

/// Sends what was typed on terminal `tty`, which has some, in `i` frames,
/// waiting for room.
fn relay_input(tty: RawFd, stream: &mut UnixStream) -> Relayed {
    let mut buf = [0u8; 16 << 10];
    let n = loop {
        // SAFETY: `buf` is valid for its length.
        let n = unsafe { libc::read(tty, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            break n as usize;
        }
        if n == 0 {
            return Relayed::TerminalGone;
        }
        let e = io::Error::last_os_error();
        match e.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock => return Relayed::Sent,
            _ if e.raw_os_error() == Some(libc::EIO) => return Relayed::TerminalGone,
            _ => return Relayed::ReadFailed(e),
        }
    };
    let mut frames = Vec::new();
    frame::encode_split(b'i', &buf[..n], &mut frames).expect("split to fit");
    match stream.write_all(&frames) {
        Ok(()) => Relayed::Sent,
        Err(_) => Relayed::DaemonGone,
    }
}

/// Whether `fired` holds a signal that stops the helper.
fn stopping(fired: signals::Set) -> bool {
    STOPPING.iter().any(|&sig| fired.contains(sig))
}

/// The helper's terminal as it was, and what undoes the daemon's output.
struct Restore {
    tty: RawFd,
    saved: Saved,
    /// The latest `u`.
    undo: Vec<u8>,
    /// Not restored before then: the helper's minimum life.
    due: Instant,
}

impl Restore {
    /// Writes CAN and `ESC \` if `cut`, and the undo bytes, then restores
    /// the terminal once its minimum life is up, dropping what was typed:
    /// a reply to a query the daemon wrote has had time to arrive by then.
    fn end(&self, cut: bool) {
        self.undo(cut);
        wait_out(self.due);
        self.saved.restore();
    }

    /// `end` for a signal: at once, after CAN and `ESC \`, since the daemon
    /// may be mid-frame.
    fn stopped(&self) {
        self.undo(true);
        self.saved.restore();
    }

    fn undo(&self, cut: bool) {
        let mut out = Vec::with_capacity(CANCEL.len() + self.undo.len());
        if cut {
            out.extend_from_slice(CANCEL);
        }
        out.extend_from_slice(&self.undo);
        write_blocking(self.tty, &out);
    }
}

/// Writes all of `bytes` to `fd`, waiting for room as long as it takes,
/// though a daemon left its open file non-blocking. Errors end it: the
/// terminal is gone.
fn write_blocking(fd: RawFd, bytes: &[u8]) {
    let mut done = 0;
    while done < bytes.len() {
        let rest = &bytes[done..];
        // SAFETY: `rest` is valid for `rest.len()` bytes.
        let n = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if n > 0 {
            done += n as usize;
            continue;
        }
        match io::Error::last_os_error().kind() {
            _ if n == 0 => return,
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock => {
                let mut fds = [libc::pollfd {
                    fd,
                    events: libc::POLLOUT,
                    revents: 0,
                }];
                // SAFETY: one valid pollfd.
                unsafe { libc::poll(fds.as_mut_ptr(), 1, -1) };
            }
            _ => return,
        }
    }
}

/// Sleeps until `due`, if it's still ahead.
fn wait_out(due: Instant) {
    let left = due.saturating_duration_since(Instant::now());
    if !left.is_zero() {
        std::thread::sleep(left);
    }
}

/// Waits for a key on terminal `tty`, or a stopping signal, then puts its
/// settings back and drops what else was typed.
pub(crate) fn wait_for_key(tty: RawFd, mut signals: Option<&mut Signals>) {
    let Ok(saved) = Saved::save(tty) else {
        return;
    };
    // blocking, so the read below waits
    saved.restore_flags();
    if saved.make_keyed().is_err() {
        return;
    }
    loop {
        let mut fds = [libc::pollfd {
            fd: tty,
            events: libc::POLLIN,
            revents: 0,
        }; 2];
        let mut n = 1;
        if let Some(s) = &signals {
            fds[1].fd = s.read_fd;
            n = 2;
        }
        // SAFETY: the first `n` pollfds are valid.
        if unsafe { libc::poll(fds.as_mut_ptr(), n as libc::nfds_t, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if fds[0].revents != 0 {
            break;
        }
        if let Some(s) = signals.as_deref_mut()
            && stopping(s.drain().unwrap_or_default())
        {
            break;
        }
    }
    saved.restore();
}

/// The launcher's failure before it could attach, such as a daemon that
/// didn't start, held as a failed self-attach is: see `hold_failure`.
/// `started` is when the launcher started.
pub fn launcher_failed(message: String, started: Instant) -> Exit {
    let exit = Exit::fail(message);
    let tty = libc::STDIN_FILENO;
    // a key wait ended by a stopping signal still restores the terminal
    let Ok(mut signals) = Signals::init(&STOPPING) else {
        return exit;
    };
    let job = shell_job();
    let exit = hold_failure(
        exit,
        tty,
        job,
        started + MIN_LIFE,
        &mut io::stderr(),
        Some(&mut signals),
    );
    signals.deinit();
    exit
}

/// A failed self-attach's exit, once its line is shown: on terminal `tty`,
/// unless a shell started it as a `job`, it writes the line to `out` with
/// ` (press a key)` no sooner than `due`, and waits for a key, so the line
/// stays on a terminal that closes as it exits. The exit then has no line
/// left to print. Any other exit is left as it is.
pub(crate) fn hold_failure(
    exit: Exit,
    tty: RawFd,
    job: bool,
    due: Instant,
    out: &mut dyn Write,
    signals: Option<&mut Signals>,
) -> Exit {
    // SAFETY: `isatty` only inspects the fd.
    let terminal = unsafe { libc::isatty(tty) } == 1;
    let Some(m) = exit.message.as_ref().filter(|_| exit.status != 0) else {
        return exit;
    };
    if job || !terminal {
        return exit;
    }
    wait_out(due);
    let _ = write!(out, "{NAME}: {m} (press a key)");
    let _ = out.flush();
    wait_for_key(tty, signals);
    let _ = writeln!(out);
    Exit {
        message: None,
        ..exit
    }
}

/// A process's group and session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ids {
    pub(crate) pgid: libc::pid_t,
    pub(crate) sid: libc::pid_t,
}

/// Whether a shell started the process of `ours` as a job: its parent is in
/// the same session, in another process group. A failed self-attach waits
/// for a key only when it isn't, so the line stays on a terminal that
/// closes as it exits.
pub(crate) fn is_shell_job(ours: Ids, parent: Option<Ids>) -> bool {
    parent.is_some_and(|p| p.sid == ours.sid && p.pgid != ours.pgid)
}

/// `is_shell_job` for this process.
fn shell_job() -> bool {
    // SAFETY: plain process-id queries.
    unsafe {
        let ours = Ids {
            pgid: libc::getpgrp(),
            sid: libc::getsid(0),
        };
        let ppid = libc::getppid();
        let parent = Ids {
            pgid: libc::getpgid(ppid),
            sid: libc::getsid(ppid),
        };
        let known = parent.pgid >= 0 && parent.sid >= 0;
        is_shell_job(ours, known.then_some(parent))
    }
}

/// The exit for a refusal: a requested pane that is no longer wanted, or a
/// daemon stopping, exits quietly.
pub(crate) fn refused(want: Want, z: &End) -> Exit {
    match (want, z.as_refusal()) {
        (Want::Requested(_), Some(Refusal::PaneExpired | Refusal::Stopping)) => Exit::ok(),
        _ => Exit::fail(z.message.clone()),
    }
}

/// The exit for an attach the daemon ended.
pub(crate) fn ended(want: Want, z: &End) -> Exit {
    match z.as_ending() {
        Ending::Closed | Ending::Stopped | Ending::Detached => Exit::ok(),
        Ending::Quit => Exit {
            status: match want {
                Want::SelfAttach => z.exit.unwrap_or(0),
                Want::Requested(_) => 0,
            },
            ..Exit::ok()
        },
        Ending::Failed => Exit::fail(z.message.clone()),
    }
}

/// What the daemon answered a hello.
enum Answer {
    /// `a`, with the daemon's log's path.
    Accepted(Vec<u8>),
    Refused(End),
    Failed(String),
    /// A stopping signal came first.
    Signalled,
}

/// Frames read from the daemon.
#[derive(Default)]
struct Reader {
    buf: Vec<u8>,
}

impl Reader {
    /// Reads until the answer, for up to `within`, or a stopping signal.
    fn answer(
        &mut self,
        stream: &mut UnixStream,
        within: Duration,
        mut signals: Option<&mut Signals>,
    ) -> Answer {
        let deadline = Instant::now() + within;
        loop {
            match self.decoded() {
                Ok(Some(Message::Accept(a))) => return Answer::Accepted(a.log),
                Ok(Some(Message::End(z))) => return Answer::Refused(z),
                Ok(Some(_)) => continue,
                Ok(None) => {}
                Err(()) => return Answer::Failed("the daemon broke the protocol".into()),
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let secs = within.as_secs_f64();
                return Answer::Failed(format!("no answer from the daemon in {secs} s"));
            }
            let mut fds = [libc::pollfd {
                fd: stream.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }; 2];
            let mut n = 1;
            if let Some(s) = &signals {
                fds[1].fd = s.read_fd;
                n = 2;
            }
            let ms = left.as_millis().clamp(1, i32::MAX as u128) as i32;
            // SAFETY: the first `n` pollfds are valid.
            if unsafe { libc::poll(fds.as_mut_ptr(), n as libc::nfds_t, ms) } <= 0 {
                continue;
            }
            // a resize is sent once accepted
            if n == 2
                && fds[1].revents != 0
                && let Some(s) = signals.as_deref_mut()
                && stopping(s.drain().unwrap_or_default())
            {
                return Answer::Signalled;
            }
            if fds[0].revents != 0 && self.read_more(stream).is_err() {
                return match self.decoded() {
                    Ok(Some(Message::Accept(a))) => Answer::Accepted(a.log),
                    Ok(Some(Message::End(z))) => Answer::Refused(z),
                    _ => Answer::Failed("the daemon hung up".into()),
                };
            }
        }
    }

    /// One read into the buffer. Err when the daemon hung up, or the read
    /// failed.
    fn read_more(&mut self, stream: &mut UnixStream) -> Result<(), ()> {
        let mut chunk = [0u8; 4096];
        let n = loop {
            match stream.read(&mut chunk) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return Err(()),
                Ok(n) => break n,
            }
        };
        if n == 0 {
            return Err(());
        }
        self.buf.extend_from_slice(&chunk[..n]);
        Ok(())
    }

    /// What the daemon has sent, read without waiting, taken as the
    /// helper goes: its output written to the terminal in order, and its
    /// latest `u` kept in `restore`. Whether any output was written, which
    /// more output may have been on its way to finish.
    fn take_last(&mut self, stream: &mut UnixStream, restore: &mut Restore) -> bool {
        let _ = stream.set_nonblocking(true);
        while self.read_more(stream).is_ok() {}
        let mut wrote = false;
        while let Ok(Some(m)) = self.decoded() {
            match m {
                Message::Undo(undo) => restore.undo = undo,
                Message::Output(o) => {
                    write_blocking(restore.tty, &o);
                    wrote = true;
                }
                _ => {}
            }
        }
        wrote
    }

    /// The latest `u` among what the daemon has sent, read without
    /// waiting; None if it sent none.
    fn latest_undo(&mut self, stream: &mut UnixStream) -> Option<Vec<u8>> {
        let _ = stream.set_nonblocking(true);
        while self.read_more(stream).is_ok() {}
        let mut latest = None;
        while let Ok(Some(m)) = self.decoded() {
            if let Message::Undo(undo) = m {
                latest = Some(undo);
            }
        }
        latest
    }

    /// The next whole message in the buffer, if any. Unknown kinds are
    /// skipped. Err when the daemon broke the protocol.
    fn decoded(&mut self) -> Result<Option<Message>, ()> {
        while let Some((frame, n)) = Frame::decode(&self.buf).map_err(|_| ())? {
            self.buf.drain(..n);
            if let Some(m) = Message::decode(&frame).map_err(|_| ())? {
                return Ok(Some(m));
            }
        }
        Ok(None)
    }
}
fn send_size(stream: &mut UnixStream, size: Size) -> io::Result<()> {
    let bytes = Message::Size(size).encode().map_err(io::Error::other)?;
    stream.write_all(&bytes)
}

/// Terminal `tty`'s size once it has one, waiting up to `within`, and
/// `Size::STAND_IN` if it has none by then. Err if it can't be read, or a
/// stopping signal came first: the terminal is untouched yet.
fn first_size(
    tty: RawFd,
    within: Duration,
    mut signals: Option<&mut Signals>,
) -> Result<Size, Exit> {
    let deadline = Instant::now() + within;
    loop {
        let size = size_of(tty).map_err(|e| Exit::fail(format!("can't read the terminal: {e}")))?;
        if size.has_room() {
            return Ok(size);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Size::STAND_IN);
        }
        // SIGWINCH is drained too: the size is read again all the same
        let mut fds = [libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        }];
        if let Some(s) = &signals {
            fds[0].fd = s.read_fd;
        }
        let ms = left.min(SIZE_POLL).as_millis().max(1) as i32;
        // SAFETY: one pollfd, ignored if its fd is -1.
        if unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) } > 0
            && let Some(s) = signals.as_deref_mut()
            && stopping(s.drain().unwrap_or_default())
        {
            return Err(Exit::signalled());
        }
    }
}

/// The terminal's size now, if it has one and it differs from `last`, which
/// it updates.
fn changed_size(tty: RawFd, last: &mut Size) -> Option<Size> {
    let now = size_of(tty).ok().filter(Size::has_room)?;
    if now == *last {
        return None;
    }
    *last = now;
    Some(now)
}

/// The terminal's size, as `TIOCGWINSZ` has it.
pub(crate) fn size_of(tty: RawFd) -> io::Result<Size> {
    let mut ws = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes a winsize through the pointer.
    if unsafe { libc::ioctl(tty, libc::TIOCGWINSZ, &mut ws) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let px = (ws.ws_xpixel != 0 && ws.ws_ypixel != 0)
        .then_some((u32::from(ws.ws_xpixel), u32::from(ws.ws_ypixel)));
    Ok(Size {
        cols: ws.ws_col,
        rows: ws.ws_row,
        px,
    })
}

/// What the hello says of terminal `tty`, of `size`: its device, and this
/// process's pid, environment and working directory.
fn terminal_of(tty: RawFd, transport: Transport, size: Size) -> Terminal {
    let env = environment();
    let (tty, tty_why) = match tty_of(tty) {
        Ok(name) => (name, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    Terminal {
        transport,
        size,
        pid: std::process::id(),
        tty,
        tty_why,
        env,
        cwd: std::env::current_dir()
            .map(|d| d.as_os_str().as_bytes().to_vec())
            .unwrap_or_default(),
    }
}

/// This process's environment, as a hello sends it: raw, each name once.
pub(crate) fn environment() -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut env: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    for (k, v) in std::env::vars_os() {
        let k = k.as_bytes().to_vec();
        if !env.iter().any(|(seen, _)| *seen == k) {
            env.push((k, v.as_bytes().to_vec()));
        }
    }
    env
}

/// The pane provider a self-attach hints at: `given`, `--provider P`, else
/// `$<NAME>_PROVIDER`; empty counts as unset.
pub fn provider_hint(given: Option<&OsStr>) -> Option<String> {
    let env = || std::env::var_os(format!("{}_PROVIDER", crate::name::upper()));
    let hint = match given.filter(|g| !g.is_empty()) {
        Some(given) => given.to_os_string(),
        None => env()?,
    };
    Some(hint.to_string_lossy().into_owned()).filter(|h| !h.is_empty())
}

/// The terminal's device path; empty if it has none.
pub(crate) fn tty_name(tty: RawFd) -> Vec<u8> {
    tty_of(tty).unwrap_or_default()
}

/// The terminal's device path, or why it has none: whether `tty` is a
/// terminal at all, and `ttyname_r`'s errno, for the daemon's log.
fn tty_of(tty: RawFd) -> Result<Vec<u8>, String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for its length.
    let r = unsafe { libc::ttyname_r(tty, buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return Err(tty_failure(tty, r));
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    match &buf[..end] {
        [] => Err("ttyname: empty name".into()),
        name => Ok(name.to_vec()),
    }
}

/// Why `ttyname_r` failed on `tty` with `errno`: `isatty`'s answer, and its
/// errno if it says no, then `ttyname_r`'s.
fn tty_failure(tty: RawFd, errno: i32) -> String {
    // SAFETY: `isatty` only inspects the fd; its errno is read at once.
    let isatty = unsafe { libc::isatty(tty) };
    let isatty_errno = io::Error::last_os_error().raw_os_error().unwrap_or(0);
    let ttyname = format!("ttyname: {}", errno_name(errno));
    if isatty == 1 {
        format!("{ttyname}, though it is a tty")
    } else {
        format!(
            "{ttyname}, not a tty (isatty: {})",
            errno_name(isatty_errno)
        )
    }
}

/// `errno`'s name, as C spells it, else its message.
fn errno_name(errno: i32) -> String {
    let name = match errno {
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::EINTR => "EINTR",
        libc::EIO => "EIO",
        libc::ENXIO => "ENXIO",
        libc::EBADF => "EBADF",
        libc::ENOMEM => "ENOMEM",
        libc::EACCES => "EACCES",
        libc::ENODEV => "ENODEV",
        libc::ENOTDIR => "ENOTDIR",
        libc::EINVAL => "EINVAL",
        libc::ENFILE => "ENFILE",
        libc::EMFILE => "EMFILE",
        libc::ENOTTY => "ENOTTY",
        libc::ERANGE => "ERANGE",
        _ => return io::Error::from_raw_os_error(errno).to_string(),
    };
    name.into()
}

/// The user id of the process on the other end of `stream`.
pub(crate) fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` and `len` are valid for the call.
        let r = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if r < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred.uid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: both out-pointers are valid.
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
}

/// Only the same user is let in, at either end.
fn check_peer(peer: u32, ours: u32) -> bool {
    peer == ours
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attach::{Accept, Message};
    use crate::daemon::surface::open_pty;
    use crate::term::raw;
    use std::os::fd::{FromRawFd, OwnedFd};

    fn pane() -> PaneId {
        PaneId::parse("3-abcdefghij").unwrap()
    }

    /// A fake daemon's side of an attach: its socket, the hello, the
    /// terminal handed over, and the pty's master, which plays the terminal
    /// emulator.
    struct Fake {
        s: UnixStream,
        hello: Hello,
        /// None under the relay.
        tty: Option<OwnedFd>,
        master: RawFd,
    }

    impl Fake {
        /// The terminal handed over.
        fn tty(&self) -> RawFd {
            self.tty.as_ref().expect("the terminal came").as_raw_fd()
        }
    }

    /// What a helper run against a fake daemon did.
    struct Run {
        exit: Exit,
        /// What the helper wrote to its terminal, and the daemon's leftovers.
        shown: Vec<u8>,
        /// The settings are as before, and the file is blocking.
        restored: bool,
        blocking: bool,
    }

    /// Takes the hello and the terminal, if handed over, from `theirs`.
    fn take_hello(theirs: &UnixStream) -> (Hello, Option<OwnedFd>) {
        let mut buf = vec![0u8; 1 << 20];
        let mut got = Vec::new();
        let mut tty = None;
        loop {
            let r = fdpass::recv(theirs, &mut buf).unwrap();
            if let Some(fd) = r.fd {
                tty = Some(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            assert!(r.len > 0, "the helper hung up");
            got.extend_from_slice(&buf[..r.len]);
            if let Some((f, _)) = Frame::decode(&got).unwrap() {
                let hello = Message::decode_hello(&f).unwrap();
                return (hello, tty);
            }
        }
    }

    /// Everything the pty's master has to read now.
    fn drain(master: RawFd) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        unsafe {
            let fl = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, fl | libc::O_NONBLOCK);
            loop {
                let n = libc::read(master, buf.as_mut_ptr().cast(), buf.len());
                if n <= 0 {
                    break;
                }
                out.extend_from_slice(&buf[..n as usize]);
            }
        }
        out
    }

    fn is_blocking(fd: RawFd) -> bool {
        unsafe { libc::fcntl(fd, libc::F_GETFL) & libc::O_NONBLOCK == 0 }
    }

    /// Runs the helper as `how` says over a pty of 80 x 24 against
    /// `daemon`.
    fn against_with(
        how: Attach,
        signals: Option<&mut Signals>,
        daemon: impl FnOnce(Fake) + Send + 'static,
    ) -> Run {
        against_pty(open_pty(80, 24), how, signals, daemon)
    }

    /// `against_with` over the pty `(master, slave)`, which it closes.
    fn against_pty(
        (master, slave): (RawFd, RawFd),
        how: Attach,
        signals: Option<&mut Signals>,
        daemon: impl FnOnce(Fake) + Send + 'static,
    ) -> Run {
        let before = raw::settings(slave);
        let (ours, theirs) = UnixStream::pair().unwrap();
        let fake = std::thread::spawn(move || {
            let (hello, tty) = take_hello(&theirs);
            daemon(Fake {
                s: theirs,
                hello,
                tty,
                master,
            })
        });
        let exit = attach_on(ours, slave, &how, signals);
        fake.join().unwrap();
        let restored = raw::same(&before, &raw::settings(slave));
        let blocking = is_blocking(slave);
        // before the master closes: on Linux the slave is hung up then
        let run = Run {
            exit,
            shown: drain(master),
            restored,
            blocking,
        };
        unsafe {
            libc::close(master);
            libc::close(slave);
        }
        run
    }

    fn against(want: Want, daemon: impl FnOnce(Fake) + Send + 'static) -> Run {
        against_with(Attach::new(want, Transport::Fd), None, daemon)
    }

    fn relayed(want: Want, daemon: impl FnOnce(Fake) + Send + 'static) -> Run {
        against_with(Attach::new(want, Transport::Relay), None, daemon)
    }

    fn send(mut s: &UnixStream, m: Message) {
        s.write_all(&m.encode().unwrap()).unwrap();
    }

    fn accept() -> Message {
        Message::Accept(Accept {
            v: 1,
            build: "x".into(),
            daemon: "d".into(),
            log: b"/tmp/log".to_vec(),
            features: vec![],
        })
    }

    fn undo(bytes: &[u8]) -> Message {
        Message::Undo(bytes.to_vec())
    }

    fn end(ending: Ending, message: &str, cut: bool) -> Message {
        Message::End(End::ending(ending, message, cut))
    }

    #[test]
    fn a_daemon_gone_without_a_word_gets_cancel_and_the_latest_undo() {
        let run = against(Want::Requested(pane()), |f| {
            send(&f.s, accept());
            send(&f.s, undo(b"<undo>"));
            // as killed mid-write: half a sequence, the file left non-blocking
            unsafe {
                let fd = f.tty();
                libc::fcntl(
                    fd,
                    libc::F_SETFL,
                    libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK,
                );
                libc::write(fd, b"\x1b[38;2;".as_ptr().cast(), 7);
            }
        });
        assert_eq!(Exit::fail("the daemon went away; see /tmp/log"), run.exit);
        assert_eq!(b"\x1b[38;2;\x18\x1b\\<undo>", &run.shown[..]);
        assert!(run.restored && run.blocking);
    }

    /// What the helper relays in `i` frames on `theirs`, until `n` bytes.
    fn next_input(theirs: &UnixStream, n: usize) -> Vec<u8> {
        let mut buf = vec![0u8; 1 << 16];
        let mut got = Vec::new();
        let mut typed = Vec::new();
        while typed.len() < n {
            if let Some((f, used)) = Frame::decode(&got).unwrap() {
                got.drain(..used);
                if let Some(Message::Input(i)) = Message::decode(&f).unwrap() {
                    typed.extend_from_slice(&i);
                }
                continue;
            }
            let r = fdpass::recv(theirs, &mut buf).unwrap();
            assert!(r.len > 0, "hung up");
            got.extend_from_slice(&buf[..r.len]);
        }
        typed
    }

    #[test]
    fn relayed_typing_goes_in_i_frames_and_output_comes_in_o_frames() {
        let run = relayed(Want::Requested(pane()), |f| {
            assert!(f.tty.is_none(), "no terminal is handed over");
            let Purpose::Requested { terminal, .. } = &f.hello.purpose else {
                panic!("{:?}", f.hello)
            };
            assert_eq!(Transport::Relay, terminal.transport);
            // typed before the answer, and after
            assert_eq!(1, unsafe { libc::write(f.master, b"a".as_ptr().cast(), 1) });
            send(&f.s, accept());
            send(&f.s, undo(b"<undo>"));
            assert_eq!(2, unsafe {
                libc::write(f.master, b"bc".as_ptr().cast(), 2)
            });
            assert_eq!(b"abc".to_vec(), next_input(&f.s, 3));
            send(&f.s, Message::Output(b"drawn".to_vec()));
            send(&f.s, Message::Output(b" more".to_vec()));
            send(&f.s, end(Ending::Closed, "", false));
        });
        assert_eq!(Exit::ok(), run.exit);
        // the output, then the undo bytes; nothing echoed
        assert_eq!(b"drawn more<undo>", &run.shown[..]);
        assert!(run.restored && run.blocking);
    }
}
