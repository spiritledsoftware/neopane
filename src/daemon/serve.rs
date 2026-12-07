//! `neopane daemon NAME [--dedup] [--detach] -- [nvim args]`: the background
//! half of `neopane`. Claims its directory (`dir`), accepts the launcher's
//! attach (a kept daemon, `--detach`, has none: it starts Neovim at once,
//! and tells the launcher its name once Neovim answers),
//! an ordinary self-attach, which chooses the pane provider from its hello,
//! then runs Neovim under `--embed`, sized to it, speaking RPC over its stdin
//! and stdout, and shows its windows in panes (see `Daemon`). Exits when
//! Neovim does, or the last pane goes away with nothing unsaved (ADR 0003);
//! a self-attach then exits with Neovim's status. Attaches that come while
//! Neovim ends are refused as `stopping`.
//!
//! Teardown is by values whose `Drop` does it, declared in the order they
//! must end: the daemon (its panes, then the loop, the pane provider and
//! Neovim), Neovim's process, the socket files, the helpers' socket, and
//! last the lock on the daemon's directory. A start that fails once the first attach is accepted
//! ends it as failed, with the reason. The log stays.
//!
//! Every file of a daemon is in its own directory, `<base>/NAME/` (`dir`),
//! which the daemon claims and holds locked for its whole life.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::attach_conn::{self, Pending, Step, euid};
use super::daemon::{Daemon, StopReason, Token};
use super::dir::{self, Claimed};
use super::event_loop::Loop;
use super::nvim_session::NvimSession;
use super::pane::SelfAttach;
use super::surface::Surface;
use crate::attach::{End, Purpose, Refusal, Transport};
use crate::log::{self, Point, log_info, log_warn};
use crate::name::NAME;
use crate::nvim::nvim::{Frame, Nvim};
use crate::nvim::{msgpack, rpc};
use crate::providers::choose::{self, ByDefault, ChooseBy, Chosen, ConfigRun, DefaultRun};

/// `serve` is a top layer: any error will do.
pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Why the daemon couldn't start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    LauncherGone,
    NoPane,
    /// A `stop` came before the first attach.
    Stopped,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::LauncherGone => write!(f, "the launcher went away"),
            Error::NoPane => write!(f, "the launcher's terminal didn't attach"),
            Error::Stopped => write!(f, "it was stopped before its first attach"),
        }
    }
}

impl std::error::Error for Error {}

/// Makes the log at `path`, for the daemon's stderr: a new file only this user
/// can read, never one that's there already or a link. Appended to, as the
/// launcher adds its trace.
pub(crate) fn create_log(path: &str) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .append(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

/// What `serve` runs against. `run` uses the defaults (`Config::new`); tests
/// swap the seams.
pub(crate) struct Config<'a> {
    /// Starts Neovim: its arguments follow.
    pub(crate) nvim_command: &'a [&'a str],
    /// How long Neovim has to answer its first request.
    pub(crate) nvim_timeout: Duration,
    /// Called once the helpers' socket listens: the launcher may connect.
    /// For a kept daemon, once Neovim has answered too.
    pub(crate) ready: Box<dyn FnMut() -> Result<()> + 'a>,
    /// `--detach`: a kept daemon, which starts Neovim at once, with no
    /// first attach.
    pub(crate) detach: bool,
    /// How requested panes' helpers attach: `<NAME>_TRANSPORT`, read as
    /// the daemon starts.
    pub(crate) transport: Transport,
}

impl<'a> Config<'a> {
    /// The config `run` uses.
    pub(crate) fn new() -> Config<'a> {
        Config {
            nvim_command: &["nvim"],
            nvim_timeout: NVIM_START_TIMEOUT,
            ready: Box::new(|| Ok(())),
            detach: false,
            transport: Transport::from_env(|w| log_warn!("{NAME} daemon: {w}")),
        }
    }
}

/// How long Neovim has to answer its first request. It answers once it
/// waits for input, after the user's config has run.
const NVIM_START_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs the daemon `name`, or with `dedup` the first of `name-2`, `name-3`, …
/// that isn't live. The launcher, which started it in a session of its own,
/// is told on stdout, in one line, `ok <name>` once it may attach, or
/// `error <reason>`.
pub fn run<S: AsRef<OsStr>>(name: &str, dedup: bool, detach: bool, nvim_args: &[S]) -> Result<()> {
    // what the daemon was started with, such as a pipe its shell had, never
    // reaches Neovim
    for fd in inherited_fds() {
        close_on_exec(fd);
    }
    let told = Cell::new(false);
    let logging = Cell::new(None);
    let result = start(name, dedup, detach, nvim_args, &told, &logging);
    if let Err(err) = &result
        && !told.get()
    {
        tell_launcher(&format!("error {}", start_error(err, logging.take())));
    }
    result
}

/// What the launcher is told of `err`, which stopped the start, and prints
/// after `<name>: `: with the daemon's name and log, `(name, log)`, once
/// there is a log. Why is cut to 256 bytes.
fn start_error(err: &dyn std::fmt::Display, logging: Option<(String, String)>) -> String {
    let mut why = err.to_string();
    let mut end = why.len().min(256);
    while !why.is_char_boundary(end) {
        end -= 1;
    }
    why.truncate(end);
    match logging {
        Some((name, log)) => format!("{name} didn't start: {why} (log: {log})"),
        None => why,
    }
}

/// Claims the directory, makes the log our stderr, and serves.
fn start<S: AsRef<OsStr>>(
    name: &str,
    dedup: bool,
    detach: bool,
    nvim_args: &[S],
    told: &Cell<bool>,
    logging: &Cell<Option<(String, String)>>,
) -> Result<()> {
    let base = dir::base()?;
    let claimed = dir::claim_name(&base, name, dedup)?;
    let log = create_log(&claimed.log())?;
    // SAFETY: dup2 onto stderr from an fd we own, closed after.
    if unsafe { libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    drop(log);
    logging.set(Some((claimed.name().to_string(), claimed.log())));
    log::init_daemon();
    let ready = || {
        if !tell_launcher(&format!("ok {}", claimed.name())) {
            return Err(Error::LauncherGone.into());
        }
        told.set(true);
        Ok(())
    };
    let config = Config {
        ready: Box::new(ready),
        detach,
        ..Config::new()
    };
    serve(&claimed, nvim_args, config)
}

/// The open fds above stderr.
fn inherited_fds() -> Vec<RawFd> {
    let Ok(dir) = fs::read_dir("/dev/fd") else {
        return Vec::new();
    };
    // (the directory's own fd is among them, closed by the time they're used)
    dir.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > libc::STDERR_FILENO)
        .collect()
}

/// Makes `fd` close-on-exec, if it's open.
fn close_on_exec(fd: RawFd) {
    // SAFETY: fcntl on an fd number, open or not.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 && flags & libc::FD_CLOEXEC == 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// Tells the launcher `line`, its one line on stdout; then stdout goes
/// nowhere. Whether the launcher got it.
fn tell_launcher(line: &str) -> bool {
    let line = format!("{}\n", line.replace('\n', " "));
    let told = std::io::stdout().lock().write_all(line.as_bytes()).is_ok();
    // SAFETY: plain fd syscalls on a path literal.
    unsafe {
        let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if devnull >= 0 {
            libc::dup2(devnull, libc::STDOUT_FILENO);
            libc::close(devnull);
        }
    }
    told
}

/// Neovim's process, and the thread copying its stderr into the log.
///
/// The daemon ends Neovim by closing its `--embed` channel, dropping its
/// `Nvim` before this: Neovim then exits through `preserve_exit()`, running
/// VimLeave, keeping the swap files of changed buffers and deleting the rest.
/// As this drops, after the panes are hung up, Neovim is waited for, and
/// killed if it hasn't ended within `grace`: one caught in a `system()`
/// call, such as a clipboard read from an autocommand, can hang on its way
/// out, and would keep the daemon waiting for good. Never `:qa`, which can
/// wait at a prompt nobody sees.
struct NvimChild {
    child: Child,
    grace: Duration,
    /// How long a Neovim that closed the channel has to exit by itself before
    /// it's sent SIGHUP.
    exiting: Duration,
    /// Copies Neovim's stderr into ours, the log, until Neovim closes it;
    /// then returns the first bytes.
    stderr: Option<JoinHandle<Vec<u8>>>,
    /// When it's killed if it hasn't ended, once waiting for its end began:
    /// one `grace` from then, however the wait goes.
    ends_by: Option<Instant>,
}

/// How long Neovim has to exit after its channel closes before it's killed.
const NVIM_EXIT_GRACE: Duration = Duration::from_secs(3);

/// How long a Neovim that closed the channel itself has to exit before it's
/// sent SIGHUP. One that's exiting ends within milliseconds of closing it.
const NVIM_EXITING: Duration = Duration::from_millis(500);

/// How long an attach refused as the daemon ends has for its hello.
const STOPPING_HELLO: Duration = Duration::from_millis(500);

/// How much of Neovim's stderr is kept for the reason a start failed.
const STDERR_HEAD: usize = 4096;

impl NvimChild {
    fn new(mut child: Child) -> NvimChild {
        let stderr = child
            .stderr
            .take()
            .map(|from| std::thread::spawn(move || drain_stderr(from)));
        NvimChild {
            child,
            grace: NVIM_EXIT_GRACE,
            exiting: NVIM_EXITING,
            stderr,
            ends_by: None,
        }
    }

    /// Waits up to `limit` for Neovim to end; whether it did.
    fn wait_for_exit(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if !matches!(self.child.try_wait(), Ok(None)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Neovim closed the channel: it's exiting, or a plugin's `:detach` left
    /// it running with no UI. One still running after `exiting` is sent
    /// SIGHUP, which makes it keep its swap files and exit; dropping waits
    /// for it. One that's exiting isn't: a SIGHUP while it deletes its swap
    /// files would keep them. Neovim's exit status, if it exited by itself:
    /// 128 and the signal's number if a signal ended it.
    fn closed_by_nvim(&mut self) -> Option<u8> {
        if self.wait_for_exit(self.exiting) {
            return match nvim_exit(&mut self.child)? {
                NvimExit::Status(n) => Some(n),
                NvimExit::Signal(n) => Some(128u32.saturating_add(n).min(255) as u8),
            };
        }
        // SAFETY: signalling our own child, which hasn't been reaped.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGHUP) };
        None
    }

    /// Waits up to `grace` for Neovim, whose channel has closed, to end,
    /// refusing attaches on `server` meanwhile as `stopping`. Dropping kills
    /// one that hasn't.
    fn wait_refusing(&mut self, server: &UnixListener) {
        let deadline = self.ends_by();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            refuse_stopping(
                server,
                left.clamp(Duration::from_millis(100), STOPPING_HELLO),
            );
            if !matches!(self.child.try_wait(), Ok(None)) || left.is_zero() {
                return;
            }
            let mut fds = [libc::pollfd {
                fd: server.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            // SAFETY: one valid pollfd.
            unsafe { libc::poll(fds.as_mut_ptr(), 1, 10) };
        }
    }

    /// When Neovim is killed if it hasn't ended: one grace after waiting
    /// for its end began, which this begins if it hasn't.
    fn ends_by(&mut self) -> Instant {
        *self
            .ends_by
            .get_or_insert_with(|| Instant::now() + self.grace)
    }

    /// Why a Neovim that closed the channel before it answered failed to
    /// start: how it ended, and the first line it wrote to stderr.
    fn exited_at_once(&mut self) -> StartFailure {
        let exit = if self.wait_for_exit(self.grace) {
            nvim_exit(&mut self.child)
        } else {
            None
        };
        let head = self.stderr_head(Duration::from_secs(1));
        StartFailure::Exited {
            exit,
            message: start_reason(&head),
        }
    }

    /// The first bytes Neovim wrote to stderr, once it has closed it, waiting
    /// up to `limit` for that. Empty if it hasn't.
    fn stderr_head(&mut self, limit: Duration) -> Vec<u8> {
        let deadline = Instant::now() + limit;
        while self.stderr.as_ref().is_some_and(|t| !t.is_finished()) {
            if Instant::now() >= deadline {
                return Vec::new();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.stderr
            .take()
            .and_then(|t| t.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for NvimChild {
    fn drop(&mut self) {
        let left = self.ends_by().saturating_duration_since(Instant::now());
        if self.wait_for_exit(left) {
            return;
        }
        log_warn!(
            "{NAME} daemon: Neovim didn't exit within {:?} of its channel closing; killing it",
            self.grace
        );
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Copies Neovim's stderr, `from`, into ours, the log, until Neovim closes
/// it. Returns its first `STDERR_HEAD` bytes.
fn drain_stderr(mut from: ChildStderr) -> Vec<u8> {
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    let mut log = std::io::stderr();
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => return head,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return head,
        };
        let keep = n.min(STDERR_HEAD - head.len());
        head.extend_from_slice(&buf[..keep]);
        let _ = log.write_all(&buf[..n]);
    }
}

/// The reason a start failed, from what Neovim wrote to stderr: its first
/// line, without `nvim: `, passing over `More info with "nvim -h"`.
fn start_reason(stderr: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != r#"More info with "nvim -h""#)
        .map(|line| line.strip_prefix("nvim: ").unwrap_or(line).to_string())
}

/// The oldest Neovim the daemon runs.
const MIN_VERSION: Version = Version {
    major: 0,
    minor: 12,
    patch: 0,
};

/// A Neovim version, from `nvim_get_api_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    major: i64,
    minor: i64,
    patch: i64,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The version in `frame`, Neovim's answer to `nvim_get_api_info`:
/// `[channel, {version = {major, minor, patch, ...}, ...}]`.
fn api_info_version(frame: &Frame) -> std::result::Result<Version, String> {
    let rpc::Message::Response {
        err, mut result, ..
    } = frame.message().map_err(|e| e.to_string())?
    else {
        return Err("not an answer".to_string());
    };
    if let Some(err) = err {
        return Err(String::from_utf8_lossy(err).into_owned());
    }
    match parse_api_info(&mut result) {
        Ok(Some(version)) => Ok(version),
        Ok(None) => Err("no version in nvim_get_api_info".to_string()),
        Err(e) => Err(format!("nvim_get_api_info: {e}")),
    }
}

/// The version in `d`, at the result of `nvim_get_api_info`.
fn parse_api_info(d: &mut msgpack::Decoder<'_>) -> rpc::Result<Option<Version>> {
    rpc::expect_array(d)?;
    rpc::skip(d)?;
    for _ in 0..rpc::expect_map(d)? {
        if rpc::expect_str(d)? != b"version" {
            rpc::skip(d)?;
            continue;
        }
        let mut v = [None; 3];
        for _ in 0..rpc::expect_map(d)? {
            let slot = match rpc::expect_str(d)? {
                b"major" => &mut v[0],
                b"minor" => &mut v[1],
                b"patch" => &mut v[2],
                _ => {
                    rpc::skip(d)?;
                    continue;
                }
            };
            *slot = Some(rpc::expect_int(d)?);
        }
        let [Some(major), Some(minor), Some(patch)] = v else {
            return Ok(None);
        };
        return Ok(Some(Version {
            major,
            minor,
            patch,
        }));
    }
    Ok(None)
}

/// Whether Neovim's answer to `nvim_get_api_info` says it's new enough.
fn check_version(frame: &Frame) -> std::result::Result<(), StartFailure> {
    let version = api_info_version(frame).map_err(StartFailure::Nvim)?;
    if version < MIN_VERSION {
        return Err(StartFailure::TooOld(version));
    }
    Ok(())
}

/// Starts Neovim for the daemon in `dir`: `command`, then the daemon's
/// arguments, then `nvim_args`, in the launch directory, its RPC on its stdin
/// and stdout and `$<NAME>` the daemon's address. Waits up to `timeout` for
/// it to answer `nvim_get_api_info`, and checks its version.
///
/// Drop the `Nvim` before the `NvimChild`: closing the channel ends Neovim.
fn start_nvim<S: AsRef<OsStr>>(
    command: &[&str],
    dir: &Claimed,
    nvim_args: &[S],
    timeout: Duration,
) -> std::result::Result<(NvimChild, Nvim), StartFailure> {
    // before the user's config, so it can tell it runs under neopane
    let mut child = Command::new(command[0])
        .args(&command[1..])
        .args(["--embed", "--headless", "--listen"])
        .arg(dir.nvim_sock())
        .args(["--cmd", &format!("let g:{NAME} = 1")])
        .args(nvim_args)
        // Neovim's alone: nothing else the daemon runs gets it
        .env(super::find::inside_var(), dir.address().as_arg())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(StartFailure::CantRun)?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    // declared in this order so that, on a return, the channel closes before
    // Neovim is waited for
    let mut child = NvimChild::new(child);
    let mut nvim = Nvim::from_pipes(stdin.unwrap(), stdout.unwrap());

    match first_answer(&mut nvim, timeout) {
        Ok(frame) => check_version(&frame)?,
        Err(NoAnswer::Closed) => return Err(child.exited_at_once()),
        Err(NoAnswer::Failed(failure)) => return Err(failure),
    }
    // Neovim makes its socket under its umask, which its files need. It's
    // there once Neovim answers.
    dir.own_nvim_sock()
        .map_err(|err| StartFailure::Nvim(format!("{}: {err}", dir.nvim_sock().display())))?;
    Ok((child, nvim))
}

/// Why Neovim's first answer didn't come.
enum NoAnswer {
    /// Neovim closed the channel first.
    Closed,
    Failed(StartFailure),
}

/// Asks Neovim for `nvim_get_api_info` and waits up to `timeout` for the
/// answer.
fn first_answer(nvim: &mut Nvim, timeout: Duration) -> std::result::Result<Frame, NoAnswer> {
    let id = nvim.request("nvim_get_api_info", 0);
    // only a Neovim that has closed its stdin refuses it
    nvim.flush().map_err(|_| NoAnswer::Closed)?;
    let deadline = Instant::now() + timeout;
    loop {
        while let Some(frame) = nvim
            .next()
            .map_err(|e| NoAnswer::Failed(StartFailure::Nvim(e.to_string())))?
        {
            if matches!(frame.message(), Ok(rpc::Message::Response { id: got, .. }) if got == id) {
                return Ok(frame);
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let mut fds = [libc::pollfd {
            fd: nvim.read_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: one valid pollfd.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 1, left.as_millis() as libc::c_int) };
        if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if n <= 0 {
            return Err(NoAnswer::Failed(StartFailure::NoAnswer));
        }
        match nvim.read() {
            Ok(true) => {}
            Ok(false) => return Err(NoAnswer::Closed),
            Err(e) => return Err(NoAnswer::Failed(StartFailure::Nvim(e.to_string()))),
        }
    }
}

pub(crate) fn serve<S: AsRef<OsStr>>(
    dir: &Claimed,
    nvim_args: &[S],
    mut config: Config<'_>,
) -> Result<()> {
    let log = dir.log();
    // resolved, symlinks and all: the `npane` link shouldn't end up in every
    // pane's command
    let exe = std::env::current_exe()?.canonicalize()?;

    // open until we exit: every new pane's helper connects here
    let server = dir.bind()?;
    // the socket files, last of all, after Neovim has had its chance to
    // remove its own
    let _files = dir.remove_sockets_on_drop();

    // a kept daemon's launcher is told once Neovim answers
    let mut ready = std::mem::replace(&mut config.ready, Box::new(|| Ok(())));
    let detach = config.detach;
    if !detach {
        ready()?;
    }

    // the first attach is answered before Neovim starts, which is sized to
    // it; a kept daemon has none
    let name = dir.name().to_string();
    let mut first = if detach {
        None
    } else {
        Some(first_attach(&server, &dir.address(), &name, &log)?)
    };
    // the config file, from the start environment only (ADR 0007)
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let config_file = choose::config_path(&std::env::vars_os().collect::<Vec<_>>(), &cwd);
    // it chooses now: the config, the default's proofs, or connecting to
    // Rex, goes on as Neovim starts
    let mut config_run = None;
    let mut default_run = None;
    let chosen = match first.as_ref().and_then(|f| f.hello.as_deref()) {
        Some(h) => match choose::choose_by(config_file.as_ref(), h.hint.as_deref()) {
            ChooseBy::Config(file) => {
                match ConfigRun::start(&exe, file, h.for_config(&name)) {
                    Ok(run) => config_run = Some(run),
                    // tried again, and warned of, at `start`
                    Err(e) => log_warn!("{NAME} daemon: config: can't run {}: {e}", file.display()),
                }
                None
            }
            // warned of at `start`
            ChooseBy::Missing(_) => None,
            ChooseBy::Default => match choose::choose(
                &h.for_config(&name),
                h.hint.as_deref(),
                &exe,
                &mut choose::connect(),
                &choose::prove(),
            ) {
                ByDefault::Now(chosen) => Some(chosen),
                ByDefault::Proving(run) => {
                    default_run = Some(run);
                    None
                }
            },
        },
        // kept: the first attach chooses, as any after the last pane
        None => None,
    };
    // declared in this order so that, on a return, the panes hang up and
    // the channel closes before Neovim is waited for
    let mut child;
    let mut d;
    let choice = FirstChoice {
        chosen,
        config_run,
        default_run,
        config_file,
    };
    match start_daemon(dir, nvim_args, config, &server, exe, &mut first, choice) {
        Ok(started) => (child, d) = started,
        Err(err) => {
            if let Some(first) = first.take() {
                first.fail(&start_error(&*err, Some((name, log))));
            }
            return Err(err);
        }
    }

    if detach {
        ready()?;
    }
    let stop_reason = d.run(&server)?;
    log_info!("{NAME} daemon: {}", stop_reason.tag_name());
    if stop_reason == StopReason::NvimExited {
        // the self-attached panes' helpers exit with Neovim's status
        d.quit_status = child.closed_by_nvim();
    }
    // ending Neovim has begun: the panes hang up and the channel closes,
    // and every attach until Neovim has ended is refused
    drop(d);
    child.wait_refusing(&server);
    Ok(())
}

/// Refuses the attaches waiting on `server` as `stopping`, each once its
/// hello has come, so its helper reads the refusal, or after `within`.
fn refuse_stopping(server: &UnixListener, within: Duration) {
    let _ = server.set_nonblocking(true);
    while let Ok((stream, _)) = server.accept() {
        let Ok(Some(pending)) = Pending::new(stream, within, euid()) else {
            continue;
        };
        if let Step::Arrived(a) = pending.read_blocking() {
            log_info!("{NAME} daemon: refused an attach: ending");
            attach_conn::refuse_stopping(a.stream);
        }
    }
}

/// What `status` says of a daemon that awaits its first attach: no pane,
/// no pane provider, and Neovim's directory to be this one.
fn starting_status(address: &super::dir::Address, log: &str) -> crate::attach::Status {
    crate::attach::Status {
        dir: std::env::current_dir()
            .ok()
            .map(|d| d.into_os_string().into_encoded_bytes()),
        ..attach_conn::idle_status(address, log)
    }
}

/// What the first attach chose before Neovim started, or the config or
/// the default's proofs it started running to choose, and the config file the daemon found at
/// start.
struct FirstChoice {
    chosen: Option<Chosen>,
    config_run: Option<ConfigRun>,
    default_run: Option<DefaultRun>,
    config_file: Option<choose::ConfigFile>,
}

/// Starts Neovim, and the daemon over it, which takes the `first` attach
/// and its `choice`. Neovim's process, and the daemon.
fn start_daemon<S: AsRef<OsStr>>(
    dir: &Claimed,
    nvim_args: &[S],
    config: Config<'_>,
    server: &UnixListener,
    exe: std::path::PathBuf,
    first: &mut Option<SelfAttach>,
    choice: FirstChoice,
) -> Result<(NvimChild, Daemon)> {
    // declared in this order so that, on a return, the channel closes
    // before Neovim is waited for
    let (child, nvim) = start_nvim(config.nvim_command, dir, nvim_args, config.nvim_timeout)?;

    let mut event_loop = Loop::init()?;
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        event_loop.add_signal(sig, Token::Signal as usize)?;
    }
    event_loop.add_read(nvim.read_fd(), Token::NvimChannel as usize)?;
    event_loop.add_read(server.as_raw_fd(), Token::HelperListener as usize)?;

    let mut d = Daemon::new(event_loop, NvimSession::new(nvim), None, exe, dir.address());
    d.name = dir.name().to_string();
    // requested panes' helpers relay too under the diagnostic
    d.transport = config.transport;
    d.log = dir.log();
    d.lifetime.unsaved_file = Some(dir.unsaved());
    d.first_choice = choice.chosen;
    d.first_config = choice.config_run;
    d.first_default = choice.default_run;
    d.config_file = choice.config_file;
    if first.is_some() {
        d.start(first)?;
    } else {
        d.start_kept()?;
    }
    Ok((child, d))
}

/// Why the daemon gave up before showing any window, for the user.
#[derive(Debug)]
enum StartFailure {
    /// `nvim` couldn't be run.
    CantRun(std::io::Error),
    /// Neovim closed its channel before it answered: how it ended, if it
    /// has, and the reason it gave (`start_reason`).
    Exited {
        exit: Option<NvimExit>,
        message: Option<String>,
    },
    TooOld(Version),
    /// Neovim didn't answer in time.
    NoAnswer,
    /// Talking to Neovim went wrong.
    Nvim(String),
}

impl std::fmt::Display for StartFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartFailure::CantRun(e) if e.kind() == std::io::ErrorKind::NotFound => {
                write!(f, "can't run nvim: not found on PATH")
            }
            StartFailure::CantRun(e) => write!(f, "can't run nvim: {e}"),
            StartFailure::Exited { exit, message } => {
                match exit {
                    Some(NvimExit::Status(n)) => write!(f, "Neovim exited at once (status {n})")?,
                    Some(NvimExit::Signal(n)) => {
                        write!(f, "Neovim was killed at once (signal {n})")?
                    }
                    None => write!(f, "Neovim closed its channel before it was ready")?,
                }
                match message {
                    Some(m) => write!(f, ": {m}"),
                    None if exit.is_some() => write!(f, " with no message"),
                    None => Ok(()),
                }
            }
            StartFailure::TooOld(v) => {
                write!(
                    f,
                    "Neovim {}.{} or later is needed; nvim is {v}",
                    MIN_VERSION.major, MIN_VERSION.minor
                )
            }
            StartFailure::NoAnswer => write!(f, "Neovim didn't start in time"),
            StartFailure::Nvim(e) => write!(f, "couldn't talk to Neovim: {e}"),
        }
    }
}

impl std::error::Error for StartFailure {}

/// How Neovim ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NvimExit {
    Status(u8),
    Signal(u32),
}

/// How `child`, which has ended, ended. Reaps it.
fn nvim_exit(child: &mut Child) -> Option<NvimExit> {
    let status = child.try_wait().ok()??;
    if let Some(code) = status.code() {
        return Some(NvimExit::Status(code as u8));
    }
    status.signal().map(|sig| NvimExit::Signal(sig as u32))
}

/// Waits up to 5 s for the first attach, the launcher's, and accepts it:
/// a self-attach; later ones come through the loop. Its hello gets
/// `HELLO_TIMEOUT`, blocking: the loop isn't running yet. A connection that
/// hangs up before its hello, as one finding the daemons running does, or
/// another user's, is passed over.
fn first_attach(
    server: &UnixListener,
    address: &super::dir::Address,
    name: &str,
    log: &str,
) -> Result<SelfAttach> {
    let due = Instant::now() + Duration::from_secs(5);
    let (stream, tty, at, rest, hello) = loop {
        let left = due.saturating_duration_since(Instant::now());
        let mut fds = [libc::pollfd {
            fd: server.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        let ms = left.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) };
        if ready < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if ready <= 0 {
            return Err(Error::NoPane.into());
        }
        let (stream, _) = server.accept()?;
        let Some(pending) = Pending::new(stream, attach_conn::HELLO_TIMEOUT, euid())? else {
            continue;
        };
        let Step::Arrived(a) = pending.read_blocking() else {
            continue;
        };
        let hello = match a.hello {
            Ok(h) => h,
            Err(e) => {
                attach_conn::refuse(a.stream, attach_conn::refusal_of(&e));
                return Err(e.into());
            }
        };
        match hello.purpose {
            // `list` or `kill`, as a daemon starts: answered, and the first
            // attach still awaited
            Purpose::Status { .. } => {
                let status = (hello.v == crate::attach::ATTACH_PROTOCOL_VERSION)
                    .then(|| starting_status(address, log));
                attach_conn::send_reply(&a.stream, attach_conn::reply(name, true, None, status));
            }
            Purpose::Stop { .. } => {
                attach_conn::send_reply(&a.stream, attach_conn::reply(name, true, None, None));
                log_info!("{NAME} daemon: stopped by request before its first attach");
                return Err(Error::Stopped.into());
            }
            _ => break (a.stream, a.tty, a.at, a.rest, hello),
        }
    };
    let Purpose::SelfAttach {
        terminal, provider, ..
    } = hello.purpose
    else {
        let message = format!("the first attach can't be {}", hello.purpose.name());
        attach_conn::refuse(stream, End::refusal(Refusal::Hello, message));
        return Err(Error::NoPane.into());
    };
    log_info!(
        "{NAME} daemon: hello: {}",
        attach_conn::describe("self", None, &terminal, &hello.build)
    );
    if let Err(z) = attach_conn::check_terminal(&terminal, tty.as_ref()) {
        attach_conn::refuse(stream, z);
        return Err(Error::NoPane.into());
    }
    let self_hello = attach_conn::attach_hello_of(&terminal, tty.as_ref(), provider);
    let mut surface = Surface::for_attach(stream, terminal.transport, tty, terminal.size);
    attach_conn::send_accept(&surface.helper_socket, name, log)?;
    // traced as 0, which no pane's id is: its pane is made after
    log::trace_at(Point::Hello, 0, at);
    log::trace(Point::Accepted, 0);
    surface.helper_in = rest;
    Ok(SelfAttach {
        surface,
        terminal: None,
        hello: Some(Box::new(self_hello)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attach::{Ending, Message};
    use crate::daemon::dir::Address;
    use crate::daemon::dir::testing::Scratch;
    use crate::daemon::fdpass;
    use std::os::unix::net::UnixStream;

    mod unattached;

    /// The file `name` in the directory `dir`.
    fn path(dir: &str, name: &str) -> String {
        format!("{dir}/{name}")
    }

    /// A file in the temporary directory for test `name`, not there yet.
    fn temp_file(name: &str) -> std::path::PathBuf {
        let file = std::env::temp_dir().join(format!("{NAME}-{name}-{}", std::process::id()));
        let _ = fs::remove_file(&file);
        file
    }

    /// A daemon's directory, `d`, claimed in a scratch base directory.
    fn test_dir() -> (Scratch, Claimed) {
        let base = Scratch::new();
        let claimed = dir::claim(&base.base(), "d").unwrap();
        (base, claimed)
    }

    /// The launcher, for a test: connects to the daemon's socket as soon as it
    /// listens, and hands over a pseudo-terminal's slave as its pane.
    fn fake_launcher_ready(address: &Address, slave: RawFd) -> Result<UnixStream> {
        let stream = address.connect()?;
        let hello = attach_conn::self_hello(attach_conn::test_terminal(80, 24));
        fdpass::send(&stream, &hello, slave)?;
        // the daemon has its own copy now
        // SAFETY: closing our copy of the slave.
        unsafe { libc::close(slave) };
        Ok(stream)
    }

    fn exists(file: impl AsRef<std::path::Path>) -> bool {
        fs::symlink_metadata(file).is_ok()
    }

    /// Whether `nvim` is installed. Without it, a test skips (a panic under
    /// `CI`).
    fn have_nvim() -> bool {
        match Command::new("nvim")
            .arg("--version")
            .stdout(Stdio::null())
            .status()
        {
            Ok(_) => true,
            Err(_) => crate::nvim::nvim::nvim_missing::<()>().is_some(),
        }
    }

    /// A clean Neovim started as the daemon starts it, in a new daemon
    /// directory, with its swap files in `<dir>/swap` and `args` after.
    struct TestNvim {
        /// Holds the daemon's directory, `d`, and `swap`.
        dir: String,
        _claimed: Claimed,
        nvim: Option<Nvim>,
        child: Option<NvimChild>,
    }

    impl TestNvim {
        /// None (the test skips) without `nvim`.
        fn start(args: &[&str]) -> Option<TestNvim> {
            let dir = Scratch::new().keep();
            let swap = path(&dir, "swap");
            fs::create_dir(&swap).unwrap();
            let directory = format!("set directory={swap}//");
            let mut all = vec!["--cmd", &directory];
            all.extend_from_slice(args);
            let claimed = dir::claim(&dir::Base::at(dir.as_ref()), "d").unwrap();
            let started = start_nvim(&["nvim", "--clean"], &claimed, &all, NVIM_START_TIMEOUT);
            match started {
                Ok((child, mut nvim)) => {
                    // it answered nvim_get_api_info as soon as it could; this
                    // waits for the main loop, its files read
                    let id = nvim.request("nvim_eval", 1);
                    msgpack::write_str(nvim.writer(), "1");
                    nvim.flush().unwrap();
                    until_readable(&nvim);
                    crate::nvim::nvim::wait_response(&mut nvim, id);
                    Some(TestNvim {
                        dir,
                        _claimed: claimed,
                        nvim: Some(nvim),
                        child: Some(child),
                    })
                }
                Err(StartFailure::CantRun(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::remove_dir_all(&dir).unwrap();
                    crate::nvim::nvim::nvim_missing()
                }
                Err(e) => panic!("{e}"),
            }
        }

        /// How many swap files there are.
        fn swap_files(&self) -> usize {
            fs::read_dir(path(&self.dir, "swap")).unwrap().count()
        }

        /// Closes the channel and waits for Neovim to end.
        fn close(&mut self) {
            self.nvim = None;
            self.child = None;
        }
    }

    /// Waits up to 10 s for Neovim to say something, or panics.
    fn until_readable(nvim: &Nvim) {
        let mut fds = [libc::pollfd {
            fd: nvim.read_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: one valid pollfd.
        assert!(
            unsafe { libc::poll(fds.as_mut_ptr(), 1, 10_000) } > 0,
            "TestTimedOut"
        );
    }

    impl Drop for TestNvim {
        fn drop(&mut self) {
            self.close();
            if !self.dir.is_empty() {
                let _ = fs::remove_dir_all(&self.dir);
            }
        }
    }

    #[test]
    fn a_plugins_detach_ends_the_daemon_as_neovim_exiting_keeping_its_log() {
        if !have_nvim() {
            return;
        }
        let (_base, dir) = test_dir();
        let address = dir.address();
        let sock = dir.sock_path();
        // as `run` makes it
        fs::write(dir.log(), "logged\n").unwrap();
        let swap = Scratch::new().keep();
        let file = temp_file("plugin-detach");

        // the pane neopane was run in, read until it closes
        let (master, slave) = crate::daemon::surface::open_pty(80, 24);
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            // SAFETY: `buf` is valid for its length.
            while unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
            // SAFETY: closing the pty's master.
            unsafe { libc::close(master) };
        });
        let mut launcher: Option<UnixStream> = None;

        // a plugin that detaches once windows.lua runs and the daemon is
        // attached: past windows.lua's refusal of a typed :detach
        let plugin = format!(
            "lua local t = vim.uv.new_timer() \
             t:start(50, 50, vim.schedule_wrap(function() \
               if _G.{NAME} and #vim.api.nvim_list_uis() > 0 then \
                 t:stop() vim.cmd('detach') \
               end \
             end))"
        );
        let directory = format!("set directory={swap}//");
        let args = [
            "--cmd",
            &directory,
            file.to_str().unwrap(),
            "-c",
            "normal! ichanged",
            "-c",
            &plugin,
        ];
        let started = Instant::now();
        let result = serve(
            &dir,
            &args,
            Config {
                nvim_command: &["nvim", "--clean"],
                ready: Box::new(|| {
                    launcher = Some(fake_launcher_ready(&address, slave)?);
                    Ok(())
                }),
                ..Config::new()
            },
        );
        let took = started.elapsed();
        drop(launcher);
        reader.join().unwrap();
        // Neovim was sent SIGHUP: its changed buffer's swap is kept
        let swap_files = fs::read_dir(&swap).unwrap().count();
        let _ = fs::remove_dir_all(&swap);
        let _ = fs::remove_file(&file);
        assert!(result.is_ok(), "{result:?}");
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(!exists(&sock), "the daemon's socket is left");
        // a clean end keeps the log
        assert_eq!("logged\n", fs::read_to_string(dir.log()).unwrap());
        assert_eq!(1, swap_files);
    }

    /// Runs a daemon whose Neovim runs `ex` once the daemon has attached
    /// and set it up, from a launcher in a pseudo-terminal. Returns how the
    /// daemon ended and every frame the launcher was sent.
    fn self_attach_running(ex: &str) -> (Result<()>, Vec<Message>) {
        let (_base, dir) = test_dir();
        let address = dir.address();
        let (master, slave) = crate::daemon::surface::open_pty(80, 24);
        let reader = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            // SAFETY: `buf` is valid for its length.
            while unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
            // SAFETY: closing the pty's master.
            unsafe { libc::close(master) };
        });
        let mut launcher: Option<UnixStream> = None;
        let plugin = format!(
            "lua local t = vim.uv.new_timer() \
             t:start(50, 50, vim.schedule_wrap(function() \
               if _G.{NAME} and #vim.api.nvim_list_uis() > 0 then \
                 t:stop() vim.cmd('{ex}') \
               end \
             end))"
        );
        let args = ["-n", "-c", &plugin];
        let result = serve(
            &dir,
            &args,
            Config {
                nvim_command: &["nvim", "--clean"],
                ready: Box::new(|| {
                    launcher = Some(fake_launcher_ready(&address, slave)?);
                    Ok(())
                }),
                ..Config::new()
            },
        );
        let said = attach_conn::read_all_frames(&launcher.unwrap());
        reader.join().unwrap();
        (result, said)
    }

    /// How the launcher exits after an attach that `said` ended, which must
    /// carry Neovim's status: a launcher told none exits 0 anyway.
    fn launcher_exit(said: &[Message]) -> u8 {
        let Some(Message::End(z)) = said.last() else {
            panic!("{said:?}")
        };
        assert_eq!(Ending::Quit, z.as_ending(), "{z:?}");
        let status =
            crate::daemon::pane_helper::ended(crate::daemon::pane_helper::Want::SelfAttach, z)
                .status;
        assert_eq!(Some(status), z.exit, "{z:?}");
        status
    }

    #[test]
    fn a_self_attach_exits_with_neovims_status() {
        if !have_nvim() {
            return;
        }
        for (ex, status) in [("cq 3", 3), ("cq", 1), ("q", 0)] {
            let (result, said) = self_attach_running(ex);
            assert!(result.is_ok(), "{ex}: {result:?}");
            assert_eq!(status, launcher_exit(&said), "{ex}");
        }
    }

    #[test]
    fn closing_the_channel_runs_vimleave_and_removes_an_unchanged_buffers_swap() {
        let marker = temp_file("vimleave");
        let file = temp_file("unchanged");
        fs::write(&file, "text\n").unwrap();
        let vimleave = format!(
            "autocmd VimLeave * call writefile(['left'], '{}')",
            marker.display()
        );
        let Some(mut nvim) = TestNvim::start(&["--cmd", &vimleave, file.to_str().unwrap()]) else {
            return;
        };
        assert_eq!(1, nvim.swap_files());
        nvim.close();
        let (left, swap) = (marker.exists(), nvim.swap_files());
        let _ = fs::remove_file(&marker);
        let _ = fs::remove_file(&file);
        assert!(left, "no VimLeave");
        assert_eq!(0, swap);
    }

    /// Neovim's answer to `nvim_get_api_info`, as recorded from `version`.
    fn api_info(version: &str) -> Frame {
        let bytes: &[u8] = match version {
            "0.11.2" => include_bytes!("../nvim/testdata/nvim_get_api_info_0.11.2.mpack"),
            "0.12.6" => include_bytes!("../nvim/testdata/nvim_get_api_info_0.12.6.mpack"),
            "0.13.0" => include_bytes!("../nvim/testdata/nvim_get_api_info.mpack"),
            _ => unreachable!(),
        };
        Frame(bytes.to_vec())
    }

    fn reason(failure: StartFailure) -> String {
        start_error(&failure, Some(("d".into(), "/tmp/x/log".into())))
    }

    #[test]
    fn a_neovim_older_than_0_12_is_refused_with_its_version() {
        let failure = check_version(&api_info("0.11.2")).unwrap_err();
        assert_eq!(
            "d didn't start: Neovim 0.12 or later is needed; nvim is 0.11.2 (log: /tmp/x/log)",
            reason(failure)
        );
        for newer in ["0.12.6", "0.13.0"] {
            assert!(check_version(&api_info(newer)).is_ok(), "{newer}");
        }
        assert_eq!(
            Ok(Version {
                major: 0,
                minor: 12,
                patch: 6
            }),
            api_info_version(&api_info("0.12.6"))
        );
    }
}
