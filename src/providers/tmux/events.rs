//! `events`: live focus and layout from tmux 3.8's `wait-for -E`, without
//! attaching a client. One waiter per event of [`EVENTS`], each a `tmux
//! wait-for -E NAME`, which ends at that event anywhere on the server.
//!
//! - A waiter that ends with the event is armed again at once. Once no
//!   waiter has ended for [`SETTLE`] since the last was armed again, and
//!   tmux lists every waiter armed, so that each has registered with the
//!   server and what it missed meanwhile shows in the read, it prints one
//!   line: `{"focus":"%N"}` if the focused pane, found as `report_layout`
//!   finds it, changed, else a bare line, so the layout is read again.
//!   Its first line, once the waiters are armed, have settled and are
//!   listed likewise, is where focus starts, if a client shows any: the
//!   daemon follows moves from there. Else it is a bare line: the layout
//!   may have changed before the waiters registered.
//! - A listing is `tmux wait-for -E -l EVENT`, which names each waiter by
//!   its `wait-for` client's pid, so `tmux` must be run, not forked from a
//!   wrapper, for the pid it spawned to be the one listed.
//! - A waiter that fails at once, within [`AT_ONCE`], is dropped; one that
//!   fails later, such as at a server's restart, is armed again, and fails
//!   at once if the server is gone. Once every waiter is gone, it fails.
//! - Below 3.8 there's no `wait-for -E`: it exits 69, and the daemon reads
//!   the layout after each act instead.
//!
//! Control mode, the other way to hear tmux unasked, is no use: a control
//! client counts as attached, runs the user's `client-attached` hooks, and
//! keeps every pane of its session from losing focus. Hooks set on the
//! server would outlive a daemon killed.

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use super::Failure;
use super::layout::focused;
use super::server::{Server, older_than};
use crate::providers::builtin::{DONE, Given, print_line};

/// The first tmux with `wait-for -E`.
pub(super) const FIRST_WITH_EVENTS: (u32, u32) = (3, 8);

/// The events waited for: what moves or resizes panes or windows, or the
/// client the focus is read from. An option that resizes panes, such as
/// `pane-border-status`, ends only `pane-resized`: the layout stays the
/// same.
pub(super) const EVENTS: [&str; 10] = [
    "window-layout-changed",
    "pane-resized",
    "window-pane-changed",
    "session-window-changed",
    "client-session-changed",
    "window-linked",
    "window-unlinked",
    "client-attached",
    "client-detached",
    "client-active",
];

/// How long after an event it waits for the rest of its burst.
const SETTLE: Duration = Duration::from_millis(30);

/// The longest a burst settles, however many waiters keep ending.
const MOST_SETTLE: Duration = Duration::from_millis(250);

/// How often it asks tmux which waiters are registered, while some aren't.
const LISTING_EVERY: Duration = Duration::from_millis(10);

/// A waiter failing sooner than this after it was armed failed at once.
const AT_ONCE: Duration = Duration::from_secs(1);

/// Runs `events` on the server `TMUX` names, until every waiter is gone
/// or the daemon stops reading: why it ended.
pub(super) fn events(given: &Given) -> Failure {
    let server = match Server::of(given) {
        Ok(s) => s,
        Err(why) => return why.into(),
    };
    let version = match Server::version() {
        Ok(v) => v,
        Err(why) => return why.into(),
    };
    if older_than(&version, FIRST_WITH_EVENTS) {
        let (major, minor) = FIRST_WITH_EVENTS;
        return Failure::Unsupported(format!(
            "tmux {version} can't wait for events: that needs {major}.{minor} or newer"
        ));
    }
    let mut waiters = TmuxWaiters::on(server);
    watch(&mut waiters, |line| print_line(line.as_bytes()) == DONE)
}

/// A waiter that ended.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Ended {
    pub event: &'static str,
    /// Whether it ended with its event, not failing.
    pub woke: bool,
    /// How long it ran.
    pub ran: Duration,
}

/// What the loop runs on: tmux's waiters, or a test's.
pub(super) trait Waiters {
    /// Starts a waiter on `event`; `next` tells when it ends.
    fn arm(&mut self, event: &'static str);
    /// The next waiter to end, waiting at most `within`, or until one does
    /// with None.
    fn next(&mut self, within: Option<Duration>) -> Option<Ended>;
    /// Whether every waiter armed that hasn't ended has registered with the
    /// server: it is listed as waiting on its event. A waiter that ended is
    /// no longer waited for.
    fn registered(&mut self) -> bool;
    /// The time, by the clock `next` waits on: what a settle is timed by.
    fn now(&self) -> Instant;
    /// The focused pane, as `report_layout` finds it, if any.
    fn focus(&mut self) -> Option<String>;
}

/// Runs the loop on `waiters`, printing each line with `print`, which
/// says false once the reader is gone: why it ended.
pub(super) fn watch(waiters: &mut impl Waiters, mut print: impl FnMut(&str) -> bool) -> Failure {
    for event in EVENTS {
        waiters.arm(event);
    }
    let mut live = EVENTS.len();
    // where focus starts, read once the waiters have registered, so what
    // happens meanwhile is in it: the daemon follows only moves from there.
    // Printed, bare, when no client shows focus too: see the module doc
    let mut held = VecDeque::new();
    settle(waiters, None, &mut held, &mut live);
    let mut focus = waiters.focus();
    let first = match &focus {
        Some(pane) => json!({ "focus": pane }).to_string(),
        None => String::new(),
    };
    if !print(&first) {
        return Failure::Failed("the reader is gone".into());
    }
    while live > 0 {
        let first = match held.pop_front() {
            Some(first) => first,
            None => match waiters.next(None) {
                Some(first) => first,
                None => continue,
            },
        };
        if !settle(waiters, Some(first), &mut held, &mut live) {
            continue;
        }
        let now = waiters.focus();
        let line = match &now {
            Some(pane) if now != focus => json!({ "focus": pane }).to_string(),
            _ => String::new(),
        };
        if now.is_some() {
            focus = now;
        }
        if !print(&line) {
            return Failure::Failed("the reader is gone".into());
        }
    }
    Failure::Failed("every waiter failed".into())
}

/// Takes `first`, then every waiter that ends until none has for
/// [`SETTLE`] since the last was armed again, at most [`MOST_SETTLE`] in
/// all, past which those still ending are put in `held`, not armed
/// again, to start the next burst. Then it waits until every waiter armed
/// has registered with the server (`registered`), however long that takes,
/// taking those that end meanwhile likewise: a read after it sees what a
/// waiter that was registering missed. One that woke, or failed late, is
/// armed again; one that failed at once is dropped from `live`. Whether
/// any woke, and was armed again.
fn settle(
    waiters: &mut impl Waiters,
    first: Option<Ended>,
    held: &mut VecDeque<Ended>,
    live: &mut usize,
) -> bool {
    let start = waiters.now();
    let mut due = start + SETTLE;
    let mut woke = false;
    let mut ended = first;
    // the last burst's, taken before anything new
    let mut backlog = std::mem::take(held);
    loop {
        if ended.is_none() {
            ended = backlog.pop_front();
        }
        if let Some(e) = ended.take() {
            if e.woke || e.ran >= AT_ONCE {
                if waiters.now() >= start + MOST_SETTLE {
                    held.push_back(e);
                } else {
                    woke |= e.woke;
                    waiters.arm(e.event);
                    due = (waiters.now() + SETTLE).min(start + MOST_SETTLE);
                }
            } else {
                *live -= 1;
            }
        }
        if !backlog.is_empty() {
            continue;
        }
        let left = due.saturating_duration_since(waiters.now());
        ended = waiters.next(Some(left));
        if ended.is_some() {
            continue;
        }
        // the burst is over; what's armed may not have registered, and a
        // change before it does ends no waiter
        while !waiters.registered() {
            ended = waiters.next(Some(LISTING_EVERY));
            if ended.is_some() {
                break;
            }
        }
        if ended.is_none() {
            return woke;
        }
    }
}

/// tmux's waiters: each a `tmux wait-for -E EVENT`, waited for on a thread
/// of its own, which tells the loop as it ends. Those still running are
/// killed as it drops.
struct TmuxWaiters {
    server: Server,
    tx: Sender<Ended>,
    rx: Receiver<Ended>,
    /// The pids of the waiters running.
    running: Arc<Mutex<Vec<u32>>>,
    /// The waiters running that tmux hasn't been seen to list yet, by
    /// event and pid; one that ends leaves it.
    unlisted: Arc<Mutex<Vec<(&'static str, u32)>>>,
}

impl TmuxWaiters {
    fn on(server: Server) -> TmuxWaiters {
        let (tx, rx) = channel();
        TmuxWaiters {
            server,
            tx,
            rx,
            running: Arc::default(),
            unlisted: Arc::default(),
        }
    }
}

/// The pids of the waiters `tmux wait-for -E -l EVENT` printed as `out`,
/// one `client-PID` per line: the pid of each `wait-for` client.
fn listed_pids(out: &[u8]) -> Vec<u32> {
    String::from_utf8_lossy(out)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("client-")?.parse().ok())
        .collect()
}

impl Waiters for TmuxWaiters {
    fn arm(&mut self, event: &'static str) {
        let armed = Instant::now();
        let tx = self.tx.clone();
        // its stdout is ours, the daemon's lines; its stderr goes to the log
        let spawned = self
            .server
            .command(&["wait-for", "-E", event])
            .stdout(Stdio::null())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                eprintln!("tmux events: can't run tmux wait-for -E {event}: {e}");
                let _ = tx.send(Ended {
                    event,
                    woke: false,
                    ran: Duration::ZERO,
                });
                return;
            }
        };
        let pid = child.id();
        self.running.lock().unwrap().push(pid);
        self.unlisted.lock().unwrap().push((event, pid));
        let running = Arc::clone(&self.running);
        let unlisted = Arc::clone(&self.unlisted);
        std::thread::spawn(move || {
            let exited = exited_unreaped(|| wait_unreaped(pid));
            let woke = reap(&mut child, &running, exited, || {});
            unlisted.lock().unwrap().retain(|&(_, p)| p != pid);
            let _ = tx.send(Ended {
                event,
                woke,
                ran: armed.elapsed(),
            });
        });
    }

    fn next(&mut self, within: Option<Duration>) -> Option<Ended> {
        match within {
            None => self.rx.recv().ok(),
            Some(d) => self.rx.recv_timeout(d).ok(),
        }
    }

    fn registered(&mut self) -> bool {
        let mut events: Vec<&str> = Vec::new();
        for &(event, _) in self.unlisted.lock().unwrap().iter() {
            if !events.contains(&event) {
                events.push(event);
            }
        }
        if events.is_empty() {
            return true;
        }
        // one tmux asks for every event: `wait-for -E -l A ; wait-for -E -l B`
        let mut args = Vec::new();
        for event in events {
            if !args.is_empty() {
                args.push(";");
            }
            args.extend(["wait-for", "-E", "-l", event]);
        }
        // a listing that fails shows none: they stay unlisted, and are
        // asked about again, until they register or end
        let listed = self.server.run(&args).map(|out| listed_pids(&out));
        let mut unlisted = self.unlisted.lock().unwrap();
        if let Ok(listed) = listed {
            unlisted.retain(|(_, pid)| !listed.contains(pid));
        }
        unlisted.is_empty()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn focus(&mut self) -> Option<String> {
        focused(&self.server).ok().flatten()
    }
}

/// Waits for waiter `pid` to exit, leaving it unreaped, so its pid stays
/// ours while it's listed.
fn wait_unreaped(pid: u32) -> std::io::Result<()> {
    // SAFETY: zeroed siginfo_t is valid; waitid writes it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: a plain syscall, on our own child, with a valid out-pointer.
    let rc = unsafe {
        libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOWAIT,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Whether `wait`, a [`wait_unreaped`], saw its waiter exit: tried again
/// while a signal interrupts it, false on any other error.
fn exited_unreaped(mut wait: impl FnMut() -> std::io::Result<()>) -> bool {
    loop {
        match wait() {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// Reaps waiter `child`, listed in `running`, and gives whether it woke.
/// One known to have `exited` is unlisted and reaped under the lock, which
/// doesn't block, so `Drop` never signals a pid reused meanwhile. Else it
/// is unlisted first, so `Drop` can no longer signal it, and reaped off the
/// lock: it may run until its event, and `released` is called once it is
/// unlisted and the lock dropped, just before it waits for it.
fn reap(
    child: &mut std::process::Child,
    running: &Mutex<Vec<u32>>,
    exited: bool,
    released: impl FnOnce(),
) -> bool {
    let pid = child.id();
    let mut listed = running.lock().unwrap();
    listed.retain(|&p| p != pid);
    if exited {
        return child.wait().is_ok_and(|s| s.success());
    }
    drop(listed);
    released();
    child.wait().is_ok_and(|s| s.success())
}

impl Drop for TmuxWaiters {
    fn drop(&mut self) {
        // a waiter listed isn't reaped while the lock is held, so its pid
        // is still ours
        for &pid in self.running.lock().unwrap().iter() {
            // SAFETY: a plain syscall, to a waiter of ours.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
    }
}
