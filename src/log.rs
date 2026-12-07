//! The log: `<NAME>_LOG`'s levels, and the trace timestamps the latency
//! checks are read from (`docs/latency.md`).
//!
//! The daemon's stderr is its log. A line goes there only if its level is
//! on; `log_warn!`, `log_info!` and `log_debug!` write them. Traces are kept
//! at `debug` only: each is a line in a buffer, written with the next log
//! line, when the buffer fills, or by `flush_traces`. Off, a trace is one
//! atomic load: no syscall, no allocation.

use std::ffi::OsStr;
use std::io::{self, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use crate::name::{self, NAME};

/// How much the log says, least first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum LogLevel {
    /// What went wrong.
    Warn,
    /// And what happened: the default.
    Info,
    /// And the trace timestamps.
    Debug,
}

impl LogLevel {
    /// The level `<NAME>_LOG`'s `value` names: `info` when unset or empty.
    /// For any other value, `info` and a warning to log.
    pub fn parse(value: Option<&OsStr>) -> (LogLevel, Option<String>) {
        let Some(v) = value.filter(|v| !v.is_empty()) else {
            return (LogLevel::Info, None);
        };
        for level in [LogLevel::Warn, LogLevel::Info, LogLevel::Debug] {
            if v.eq_ignore_ascii_case(level.tag_name()) {
                return (level, None);
            }
        }
        let warning = format!(
            "{} is {:?}, not warn, info or debug; using info",
            env_var(),
            v.to_string_lossy()
        );
        (LogLevel::Info, Some(warning))
    }

    /// The level's name, as `<NAME>_LOG` takes it.
    pub fn tag_name(self) -> &'static str {
        match self {
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        }
    }
}

/// The environment variable that sets the level: `<NAME>_LOG`.
pub fn env_var() -> String {
    format!("{}_LOG", name::upper())
}

/// A log's level and its traces waiting. The daemon has one, `LOG`; the
/// functions below use it.
#[derive(Debug)]
pub struct Log {
    level: AtomicU8,
    traces: Mutex<Traces>,
}

static LOG: Log = Log::new();

impl Default for Log {
    fn default() -> Self {
        Log::new()
    }
}

impl Log {
    /// At `info`, with no traces.
    pub const fn new() -> Log {
        Log {
            level: AtomicU8::new(LogLevel::Info as u8),
            traces: Mutex::new(Traces::new()),
        }
    }

    /// Sets the level. At `debug`, makes room for the traces once, up front.
    pub fn set_level(&self, level: LogLevel) {
        self.level.store(level as u8, Ordering::Relaxed);
        self.lock_traces().set_on(level >= LogLevel::Debug);
    }

    /// Whether lines at `level` are logged.
    #[inline]
    pub fn enabled(&self, level: LogLevel) -> bool {
        self.level.load(Ordering::Relaxed) >= level as u8
    }

    /// Whether traces are kept: the level is `debug`.
    #[inline]
    pub fn tracing(&self) -> bool {
        self.enabled(LogLevel::Debug)
    }

    /// Traces `point` for `id` now, at `debug`.
    #[inline]
    pub fn trace(&self, point: Point, id: u64) {
        if self.tracing() {
            self.trace_at(point, id, now_ns(), None);
        }
    }

    /// Traces `point` for `id` now, timed from `from`, at `debug`.
    #[inline]
    pub fn trace_since(&self, point: Point, id: u64, from: Instant) {
        if self.tracing() {
            let now = now_ns();
            let ago = u64::try_from(from.elapsed().as_nanos()).unwrap_or(u64::MAX);
            self.trace_at(point, id, now, Some(now.saturating_sub(ago)));
        }
    }

    /// Traces `point` for `id` at `t`, from `from`, both `now_ns` times, if
    /// traces are kept. A full buffer is written to stderr.
    pub fn trace_at(&self, point: Point, id: u64, t: u64, from: Option<u64>) {
        let mut traces = self.lock_traces();
        traces.record(point, id, t, from);
        if traces.is_full() {
            let _ = traces.write_into(&mut io::stderr().lock());
        }
    }

    /// Writes the traces waiting to `w`, in one write.
    pub fn flush_into(&self, w: &mut impl Write) -> io::Result<()> {
        self.lock_traces().write_into(w)
    }

    /// Writes a log line at `level` to `w`, if it's on, after the traces
    /// waiting.
    pub fn line_into(
        &self,
        w: &mut impl Write,
        level: LogLevel,
        args: std::fmt::Arguments<'_>,
    ) -> io::Result<()> {
        if !self.enabled(level) {
            return Ok(());
        }
        self.flush_into(w)?;
        writeln!(w, "{args}")
    }

    fn lock_traces(&self) -> std::sync::MutexGuard<'_, Traces> {
        // a panic mid-trace leaves a buffer still good to use
        self.traces.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The level `<NAME>_LOG` names, and the warning for a value it isn't one.
pub fn from_env() -> (LogLevel, Option<String>) {
    LogLevel::parse(std::env::var_os(env_var()).as_deref())
}

/// Sets the daemon's level from `<NAME>_LOG`, logging a warning for a value
/// it isn't. Read once, at start.
pub fn init_daemon() -> LogLevel {
    let (level, warning) = from_env();
    set_level(level);
    if let Some(w) = warning {
        line(LogLevel::Warn, format_args!("{NAME} daemon: {w}"));
    }
    level
}

/// Sets the level.
pub fn set_level(level: LogLevel) {
    LOG.set_level(level);
}

/// Whether lines at `level` are logged.
#[inline]
pub fn enabled(level: LogLevel) -> bool {
    LOG.enabled(level)
}

/// Whether traces are kept: the level is `debug`.
#[inline]
pub fn tracing() -> bool {
    LOG.tracing()
}

/// Writes a log line at `level`, if it's on, after the traces waiting. (See
/// `log_warn!`, `log_info!` and `log_debug!`.)
pub fn line(level: LogLevel, args: std::fmt::Arguments<'_>) {
    // a failed log write has nowhere to be told
    let _ = LOG.line_into(&mut io::stderr().lock(), level, args);
}

/// Logs a line at `warn`: something went wrong.
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::log::line($crate::log::LogLevel::Warn, format_args!($($arg)*))
    };
}

/// Logs a line at `info`: something happened.
macro_rules! log_info {
    ($($arg:tt)*) => {
        $crate::log::line($crate::log::LogLevel::Info, format_args!($($arg)*))
    };
}

/// Logs a line at `debug`.
#[allow(unused_macros)]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::log::line($crate::log::LogLevel::Debug, format_args!($($arg)*))
    };
}

#[allow(unused_imports)]
pub(crate) use {log_debug, log_info, log_warn};

/// Declares `Point` and `Point::ALL` from one list, so `ALL` has every point.
macro_rules! points {
    ($($(#[doc = $doc:literal])* $point:ident => $tag:literal,)*) => {
        /// A moment a latency criterion is timed from or to (`docs/latency.md`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Point {
            $($(#[doc = $doc])* $point,)*
        }

        impl Point {
            /// Every point, in the order declared.
            pub const ALL: &'static [Point] = &[$(Point::$point),*];

            /// The point's name, as traced.
            pub fn tag_name(self) -> &'static str {
                match self {
                    $(Point::$point => $tag,)*
                }
            }
        }
    };
}

points! {
    /// L6: the launcher started. Its id is the launcher's pid.
    Exec => "exec",
    /// L1: a new pane's split asked for.
    Split => "split",
    /// L1, L3, L6: a frame written to a pane in full, its last byte gone out.
    Frame => "frame",
    /// L4: a read's keys written to Neovim as `nvim_input`, straight away.
    /// Its `from` is when the read came.
    Input => "input",
    /// L2: as `Input`, for a read held behind a window switch.
    HeldInput => "held_input",
    /// L2: a focus request written to Rex.
    Focus => "focus",
    /// L3: a pane of another tab page became the current pane.
    TabMove => "tab_move",
    /// L5: a pane's terminal was resized.
    Resize => "resize",
    /// L5: the pane's window asked to resize to fit it.
    ResizeSent => "resize_sent",
    /// L8: the panes of a tab page asked to be placed.
    Place => "place",
    /// L8: the last placement answered.
    Placed => "placed",
    /// L7: a self-attached pane accepted, its `find` asked for.
    Accept => "accept",
    /// L7: its `find` confirmed: in reach.
    Found => "found",
    /// L9: a hello received. Fires from #101.
    Hello => "hello",
    /// L9: the hello accepted. Fires from #101.
    Accepted => "accepted",
}

impl Point {
    /// The point named `tag`, as `tag_name` gives it.
    pub fn from_tag(tag: &str) -> Option<Point> {
        Point::ALL.iter().copied().find(|p| p.tag_name() == tag)
    }
}

/// Traces `point` for `id` (a pane, mostly) now, at `debug`.
#[inline]
pub fn trace(point: Point, id: u64) {
    LOG.trace(point, id);
}

/// Traces `point` for `id` now, timed from `from`, at `debug`.
#[inline]
pub fn trace_since(point: Point, id: u64, from: Instant) {
    LOG.trace_since(point, id, from);
}

/// Traces `point` for `id` at `t`, a `now_ns` time taken earlier, at
/// `debug`.
#[inline]
pub fn trace_at(point: Point, id: u64, t: u64) {
    if LOG.tracing() {
        LOG.trace_at(point, id, t, None);
    }
}

/// `now_ns`, at `debug`; 0 otherwise, for a trace that won't be kept.
#[inline]
pub fn trace_now() -> u64 {
    if LOG.tracing() { now_ns() } else { 0 }
}

/// Writes out the traces waiting, as the daemon ends.
pub fn flush_traces() {
    let _ = LOG.flush_into(&mut io::stderr().lock());
}

/// The monotonic clock `Instant` reads, in nanoseconds: the same in every
/// process, so the launcher's traces line up with the daemon's. (macOS's
/// `CLOCK_MONOTONIC` counts only microseconds.)
pub fn now_ns() -> u64 {
    #[cfg(target_vendor = "apple")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_vendor = "apple"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid timespec to fill.
    unsafe { libc::clock_gettime(CLOCK, &mut ts) };
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}

/// Room for the traces between writes: some hundreds of lines.
const TRACES_CAPACITY: usize = 32 * 1024;

/// Trace lines waiting to be written. Off, it keeps nothing and holds no
/// memory.
#[derive(Debug)]
pub struct Traces {
    on: bool,
    buf: Vec<u8>,
}

impl Default for Traces {
    fn default() -> Self {
        Traces::new()
    }
}

impl Traces {
    /// Off, and empty.
    pub const fn new() -> Traces {
        Traces {
            on: false,
            buf: Vec::new(),
        }
    }

    /// Turns keeping traces on, with room for them, or off.
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        if on {
            self.buf.reserve(TRACES_CAPACITY);
        }
    }

    /// Keeps the line for `point`, if on: `<name> trace <point> <id> <t>`,
    /// then ` <from>` if it has one.
    pub fn record(&mut self, point: Point, id: u64, t: u64, from: Option<u64>) {
        if !self.on {
            return;
        }
        // writing to a Vec doesn't fail
        let _ = write!(self.buf, "{NAME} trace {} {id} {t}", point.tag_name());
        if let Some(f) = from {
            let _ = write!(self.buf, " {f}");
        }
        self.buf.push(b'\n');
    }

    /// Whether the buffer should be written out before it grows.
    pub fn is_full(&self) -> bool {
        self.buf.len() >= TRACES_CAPACITY - 256
    }

    /// The lines kept.
    pub fn pending(&self) -> &[u8] {
        &self.buf
    }

    /// Writes the lines kept to `w`, in one write, and empties the buffer.
    pub fn write_into(&mut self, w: &mut impl Write) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let r = w.write_all(&self.buf);
        self.buf.clear();
        r
    }
}
