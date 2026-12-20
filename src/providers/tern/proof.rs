//! Proof that an attaching terminal is directly a Tern pane of the
//! choosing attach's Tern window (`find` and `<name>.inside.tern`):
//!
//! 1. `TERN_PANE` is a `u64`, `TERN_PANE_SOCKET` is non-empty,
//!    `TERN_WINDOW_KEY` is present (empty string allowed for window 1),
//!    and `TTY` is a character device.
//! 2. `Hello { version: 87, kind: Cli, window }` succeeds and the daemon
//!    reports protocol level `>= 87`.
//! 3. `Inspect` lists the pane as live (`exited.is_none()`).
//! 4. `Process` gives `child.pid`, whose controlling terminal (`tty::of_pid`)
//!    matches the attach's `TTY` by device — checked **before** polling
//!    `Structure`, so a nested multiplexer fails in ~1 ms. Unreadable
//!    pid/tty trusts `TERN_PANE` in `find` (with a stderr warning) and
//!    returns `ok: false` in `inside.tern`.
//! 5. The pane appears in some tab's `root`, `pips`, or `sheets` in
//!    `Structure`, polled every 25 ms up to 1 s within the remaining
//!    budget; parked panes are refused. Local PTYs opened by remote Tern
//!    clients (`ssh-key`/`tailscale`) are accepted.

use std::time::{Duration, Instant};

use super::daemon::Daemon;
use super::structure::{find_pane, parse_structure};
use crate::attach::env_value;
use crate::config::{Attach, INSIDE_TIME, Proof};
use crate::providers::builtin::Given;
use crate::providers::tty;

/// Budget for `find`, of its 3 s capability timeout.
const FIND_TIME: Duration = Duration::from_millis(2500);

/// Maximum wait for `Structure` to publish a freshly spawned pane.
const LAYOUT_WAIT: Duration = Duration::from_millis(1000);

/// Poll interval while waiting for `Structure` to include the pane.
const LAYOUT_POLL: Duration = Duration::from_millis(25);

/// What an attach claims about its Tern environment.
pub(super) struct Claim<'a> {
    pub pane: Option<&'a [u8]>,
    pub socket: Option<&'a [u8]>,
    pub window: Option<&'a [u8]>,
    pub tty: &'a [u8],
}

/// Verified Tern pane and whether the TTY proof held.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub pane: u64,
    pub unproven: Option<String>,
}

/// Proves `claim` within `time`, reading a process's controlling terminal
/// through `device_of` (`tty::of_pid`).
pub(super) fn prove(
    claim: &Claim<'_>,
    time: Duration,
    device_of: impl Fn(u32) -> Option<u64>,
) -> Result<Found, String> {
    let due = Instant::now() + time;
    let pane_bytes = set(claim.pane).ok_or("TERN_PANE isn't set")?;
    let pane_str =
        std::str::from_utf8(pane_bytes).map_err(|_| "TERN_PANE isn't valid UTF-8".to_string())?;
    let pane: u64 = pane_str
        .parse()
        .map_err(|_| format!("TERN_PANE {pane_str:?} isn't a pane id"))?;
    let socket = set(claim.socket).ok_or("TERN_PANE_SOCKET isn't set")?;
    let window_bytes = claim.window.ok_or("TERN_WINDOW_KEY isn't set")?;
    let window = std::str::from_utf8(window_bytes)
        .map_err(|_| "TERN_WINDOW_KEY isn't valid UTF-8".to_string())?;
    if claim.tty.is_empty() {
        return Err("the attach has no tty".into());
    }
    let shown_tty = String::from_utf8_lossy(claim.tty).into_owned();
    let ours = tty::of_path(claim.tty)
        .ok_or_else(|| format!("the attach's tty {shown_tty:?} isn't one"))?;

    let mut daemon = Daemon::connect(socket, window, time)?;
    if let Some(why) = daemon.below_floor() {
        return Err(why);
    }

    let mut inspect = daemon.inspect()?;
    let Some(info) = inspect.panes.iter().find(|p| p.pane == pane) else {
        return Err(format!("Tern pane {pane} isn't in Tern window {window:?}"));
    };
    if info.exited.is_some() {
        return Err(format!("Tern pane {pane} has exited"));
    }

    let proc = daemon.process(pane)?;
    let unproven = match proc.child_pid {
        None => Some(format!("Tern pane {pane} has no running child process")),
        Some(pid) => match device_of(pid) {
            None => Some(format!(
                "can't read the terminal of Tern pane {pane}'s process (pid {pid})"
            )),
            Some(theirs) if theirs != ours => {
                let path =
                    tty::path_of_device(theirs).unwrap_or_else(|| format!("device {theirs:#x}"));
                return Err(format!(
                    "this terminal ({shown_tty}) isn't Tern pane {pane}'s ({path})"
                ));
            }
            Some(_) => None,
        },
    };

    // Confirm the pane appears in some tab's root, pips, or sheets (polling
    // briefly in case the GUI has not published Structure yet).
    let poll_until = due.min(Instant::now() + LAYOUT_WAIT);
    loop {
        let structure = parse_structure(inspect.layout.as_deref())?;
        if find_pane(&structure, pane).is_some() {
            return Ok(Found { pane, unproven });
        }
        if Instant::now() + LAYOUT_POLL >= poll_until {
            return Err(format!(
                "Tern pane {pane} isn't in any tab of Tern window {window:?}"
            ));
        }
        std::thread::sleep(LAYOUT_POLL);
        match daemon.inspect_by(due) {
            Ok(next) => inspect = next,
            Err(_) => {
                return Err(format!(
                    "Tern pane {pane} isn't in any tab of Tern window {window:?}"
                ));
            }
        }
    }
}

fn set(v: Option<&[u8]>) -> Option<&[u8]> {
    v.filter(|v| !v.is_empty())
}

/// `find`: prints the attaching terminal's Tern pane id, or explains why
/// it isn't one.
pub(super) fn find(given: &Given) -> Result<String, String> {
    let pane = given.var("env_tern_pane");
    let socket = given.env("TERN_PANE_SOCKET");
    let window = given.env("TERN_WINDOW_KEY");
    let tty = given.var("tty").unwrap_or_default();
    let claim = Claim {
        pane: pane.as_deref(),
        socket: socket.as_deref(),
        window: window.as_deref(),
        tty: &tty,
    };
    let found = prove(&claim, FIND_TIME, tty::of_pid)?;
    if let Some(why) = &found.unproven {
        eprintln!("tern find: {why}: trusting TERN_PANE, as its pane is live");
    }
    Ok(found.pane.to_string())
}

/// `inside.tern`: whether `attach`'s terminal is directly the Tern pane
/// its `TERN_PANE` names. Unprovable is no.
pub(crate) fn inside(attach: &Attach) -> Proof {
    let env = |name| env_value(&attach.env, name);
    let claim = Claim {
        pane: env("TERN_PANE"),
        socket: env("TERN_PANE_SOCKET"),
        window: env("TERN_WINDOW_KEY"),
        tty: &attach.tty,
    };
    match prove(&claim, INSIDE_TIME, tty::of_pid) {
        Ok(Found {
            pane,
            unproven: None,
        }) => Proof {
            ok: true,
            why: format!("Tern pane {pane}"),
        },
        Ok(Found {
            unproven: Some(why),
            ..
        })
        | Err(why) => Proof { ok: false, why },
    }
}
