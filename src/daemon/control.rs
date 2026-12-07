//! Control requests from the command line's side (#91 decision 26, #94
//! decisions 29–32): `list` asks every running daemon its `status` at once,
//! `status` asks one, and `kill` sends `stop` and waits for the daemon to
//! be gone. Only the frozen fields are relied on, so a daemon of another
//! attach protocol version still answers, as far as it can.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use super::dir::{Address, Base};
use super::pane_helper::peer_uid;
use crate::attach::{End, Frame, Hello, Message, OpenFile, Purpose, Reply, Wait};

/// How long each daemon `list` asks has to answer.
pub const LIST_WITHIN: Duration = Duration::from_secs(2);

/// How long `status` waits for its daemon's answer.
pub const STATUS_WITHIN: Duration = Duration::from_secs(2);

/// How long `kill` waits for the answer to `stop`, then for the daemon to
/// be gone.
pub const KILL_WITHIN: Duration = Duration::from_secs(10);

/// Why a control request got no reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// Nothing came within the time it had.
    NoAnswer(Duration),
    /// Refused before any answer, as an older daemon refuses a hello it
    /// can't read.
    Refused(End),
    /// It hung up without a reply.
    HungUp,
    /// It couldn't be asked: why.
    Failed(String),
}

impl std::fmt::Display for Failure {
    /// As `list` shows it: `didn't answer in 2 s`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::NoAnswer(within) => {
                write!(f, "didn't answer in {} s", crate::util::seconds(*within))
            }
            Failure::Refused(z) => write!(f, "refused: {}", z.message),
            Failure::HungUp => f.write_str("it hung up without an answer"),
            Failure::Failed(why) => f.write_str(why),
        }
    }
}

/// Sends the daemon at `address` a control request for `purpose`, and
/// waits up to `within` for its reply.
pub fn ask(address: &Address, purpose: Purpose, within: Duration) -> Result<Reply, Failure> {
    request(address, purpose, Some(within))
}

/// `ask`, waiting for the reply as long as it takes without `within`.
fn request(
    address: &Address,
    purpose: Purpose,
    within: Option<Duration>,
) -> Result<Reply, Failure> {
    let due = within.map(|w| (Instant::now() + w, w));
    let mut stream = address
        .connect()
        .map_err(|e| Failure::Failed(format!("can't connect: {e}")))?;
    // SAFETY: `geteuid` has no preconditions.
    let ours = unsafe { libc::geteuid() };
    match peer_uid(&stream) {
        Ok(peer) if peer == ours => {}
        Ok(_) => return Err(Failure::Failed("it runs as another user".into())),
        Err(e) => return Err(Failure::Failed(format!("can't check its user: {e}"))),
    }
    let hello = Message::Hello(Hello::new(purpose))
        .encode()
        .expect("a control request fits a frame");
    let write_within = within.unwrap_or(STATUS_WITHIN);
    timeout(stream.set_write_timeout(Some(write_within)))
        .and_then(|()| stream.write_all(&hello))
        .map_err(|e| Failure::Failed(format!("can't send the request: {e}")))?;
    read_reply(&mut stream, due)
}

/// Setting a socket's timeout, which macOS refuses with EINVAL once the
/// peer has hung up: a read then doesn't block, and finds what it sent
/// before, so that's no failure.
fn timeout(set: io::Result<()>) -> io::Result<()> {
    match set {
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Ok(()),
        r => r,
    }
}

/// Reads frames from `stream` until the reply, or a refusal, by `due`, and
/// the time it was given, if it has one.
fn read_reply(stream: &mut UnixStream, due: Option<(Instant, Duration)>) -> Result<Reply, Failure> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 << 10];
    loop {
        while let Some((frame, n)) = Frame::decode(&buf)
            .map_err(|e| Failure::Failed(format!("can't read its answer: {e}")))?
        {
            buf.drain(..n);
            match Message::decode(&frame) {
                Ok(Some(Message::Reply(r))) => return Ok(r),
                Ok(Some(Message::End(z))) => return Err(Failure::Refused(z)),
                Ok(_) => {}
                Err(e) => return Err(Failure::Failed(format!("can't read its answer: {e}"))),
            }
        }
        if let Some((due, within)) = due {
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failure::NoAnswer(within));
            }
            // never 0, which would mean none
            let left = left.max(Duration::from_millis(1));
            timeout(stream.set_read_timeout(Some(left)))
                .map_err(|e| Failure::Failed(format!("can't read its answer: {e}")))?;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(Failure::HungUp),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let within = due.map_or(Duration::ZERO, |(_, w)| w);
                return Err(Failure::NoAnswer(within));
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Failure::Failed(format!("can't read its answer: {e}"))),
        }
    }
}

/// How long `--no-wait` waits for Neovim to open its file.
pub const NO_WAIT_WITHIN: Duration = Duration::from_secs(10);

/// Asks the daemon at `address` to open `open`'s file, absolute, made so
/// against `cwd`, beside the `:terminal` on `tty`, this process's terminal.
/// A waited file is answered once it's done, however long that takes; else
/// once Neovim has it, within `NO_WAIT_WITHIN`.
pub fn open(
    address: &Address,
    cwd: Vec<u8>,
    tty: Option<Vec<u8>>,
    open: OpenFile,
) -> Result<Reply, Failure> {
    let within = match open.wait {
        Wait::UntilDone => None,
        Wait::ForWindow => Some(NO_WAIT_WITHIN),
    };
    let purpose = Purpose::Open {
        pid: Some(std::process::id()),
        cwd,
        tty,
        open,
    };
    request(address, purpose, within)
}

/// How an `open` of `shown` in daemon `daemon`, waiting as `wait` says,
/// went, as one line after `<name>: `; None when it went well (#94
/// decisions 17 and 28).
pub fn opened_line(
    daemon: &str,
    shown: &str,
    wait: Wait,
    answer: &Result<Reply, Failure>,
) -> Option<String> {
    Some(match answer {
        Ok(r) if r.ok && (!wait.until_done() || r.waited == Some(true)) => return None,
        Ok(r) if r.ok => format!("{daemon} can't wait for a file (an older build); not waiting"),
        Ok(r) => r
            .message
            .clone()
            .unwrap_or_else(|| format!("{daemon} didn't open {shown}")),
        Err(Failure::NoAnswer(within)) => format!(
            "{daemon} hasn't opened {shown} in {} s (is Neovim waiting at a prompt?)",
            crate::util::seconds(*within)
        ),
        Err(Failure::Refused(z)) => z.message.clone(),
        Err(Failure::HungUp) => format!("{daemon} ended before {shown} was done"),
        Err(e @ Failure::Failed(_)) => format!("{daemon}: {e}"),
    })
}

/// A status request.
pub fn status_purpose() -> Purpose {
    Purpose::Status {
        pid: Some(std::process::id()),
    }
}

/// A daemon `list` found, and what it answered.
#[derive(Debug, Clone)]
pub struct Listed {
    /// Its directory's name.
    pub name: String,
    pub address: Address,
    pub answer: Result<Reply, Failure>,
}

/// Every live daemon in `base`, sorted by name, each asked its status at
/// once, with `within` to answer. Stale directories are skipped.
pub fn list(base: &Base, within: Duration) -> Vec<Listed> {
    let asking: Vec<_> = base
        .running()
        .into_iter()
        .map(|name| {
            let address = base.address(&name);
            let asked = address.clone();
            let thread = std::thread::spawn(move || ask(&asked, status_purpose(), within));
            (name, address, thread)
        })
        .collect();
    asking
        .into_iter()
        .map(|(name, address, thread)| Listed {
            name,
            address,
            answer: thread
                .join()
                .unwrap_or_else(|_| Err(Failure::Failed("asking it failed".into()))),
        })
        .collect()
}

/// How a `kill` of one daemon went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Killed {
    /// It's gone.
    Gone,
    /// It refused, with its message: unsaved changes.
    Refused(String),
    /// It agreed, but is still there `after` it was asked: its name and
    /// pid.
    StillEnding {
        name: String,
        pid: u32,
        after: Duration,
    },
    /// It didn't answer.
    NoAnswer(Failure),
}

/// Sends `stop`, `force`d or not, to the daemon at `address`, then waits
/// for it to be gone, all within `within`. Never a signal.
pub fn kill(address: &Address, force: bool, within: Duration) -> Killed {
    let due = Instant::now() + within;
    let purpose = Purpose::Stop {
        pid: Some(std::process::id()),
        force,
    };
    let reply = match ask(address, purpose, within) {
        Ok(r) => r,
        Err(e) => return Killed::NoAnswer(e),
    };
    if !reply.ok {
        let why = reply.message.unwrap_or_else(|| "refused to stop".into());
        return Killed::Refused(why);
    }
    while address.answers() || address.dir_locked() {
        if Instant::now() >= due {
            return Killed::StillEnding {
                name: reply.name,
                pid: reply.pid,
                after: within,
            };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Killed::Gone
}

/// The daemon at `address`, for messages: its name, else its address.
pub fn who(address: &Address) -> String {
    address.daemon_name().unwrap_or_else(|| address.to_string())
}

/// Why the daemon at `address` gave no reply, as one line after
/// `<name>: `.
pub fn no_reply(address: &Address, e: &Failure) -> String {
    let who = who(address);
    match e {
        Failure::NoAnswer(_) => match address.log() {
            Some(log) => format!("{who} {e} (log: {})", log.display()),
            None => format!("{who} {e}"),
        },
        Failure::Refused(z) => format!("{who} refused: {}", z.message),
        Failure::HungUp | Failure::Failed(_) => format!("{who}: {e}"),
    }
}

/// How a `kill` of the daemon at `address` went, as one line after
/// `<name>: `; None once it's gone.
pub fn killed_line(address: &Address, killed: &Killed) -> Option<String> {
    Some(match killed {
        Killed::Gone => return None,
        Killed::Refused(why) => why.clone(),
        Killed::StillEnding { name, pid, after } => format!(
            "{name} is still ending after {} s (pid {pid})",
            crate::util::seconds(*after)
        ),
        Killed::NoAnswer(e) => no_reply(address, e),
    })
}

/// `dir` as a person reads it: `~` for `home`, and what's under it.
/// Lossy where it isn't UTF-8.
pub fn shown_dir(dir: &[u8], home: Option<&[u8]>) -> String {
    let home = home
        .filter(|h| h.len() > 1)
        .map(|h| h.strip_suffix(b"/").unwrap_or(h));
    if let Some(home) = home {
        if dir == home {
            return "~".into();
        }
        if let Some(rest) = dir.strip_prefix(home).and_then(|r| r.strip_prefix(b"/")) {
            return format!("~/{}", String::from_utf8_lossy(rest));
        }
    }
    String::from_utf8_lossy(dir).into_owned()
}

/// Files with unsaved changes as a person reads them, joined by `, `:
/// relative to `dir` when under it, else as `shown_dir` shows them, and
/// `[No Name]` for an unnamed buffer.
pub fn shown_files(files: &[Vec<u8>], dir: Option<&[u8]>, home: Option<&[u8]>) -> String {
    let dir = dir
        .filter(|d| d.len() > 1)
        .map(|d| d.strip_suffix(b"/").unwrap_or(d));
    files
        .iter()
        .map(|f| {
            if f.is_empty() {
                return "[No Name]".to_string();
            }
            match dir
                .and_then(|d| f.strip_prefix(d))
                .and_then(|r| r.strip_prefix(b"/"))
            {
                Some(rest) if !rest.is_empty() => String::from_utf8_lossy(rest).into_owned(),
                _ => shown_dir(f, home),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}
