//! The proof that a terminal is directly a Herdr app pane's hc terminal,
//! which `find`, the config's `<name>.inside.herdr_app` and the built-in
//! default's proofs all run, within [`INSIDE_TIME`], `find` within
//! [`FIND_TIME`]:
//!
//! 1. The terminal's `HC_TERMINAL_ID` names a terminal of this machine: a
//!    remote one, `machine/t7`, is refused.
//! 2. The hc core at `HC_TERMINAL_SOCKET` says `hello` in generation 1,
//!    with `terminal.get` and `doc.get`.
//! 3. `terminal.get` finds the terminal live, and its process's
//!    controlling terminal (`providers::tty`) is the attach's tty, by
//!    device: `HC_TERMINAL_ID` alone isn't proof, as a multiplexer run in
//!    the pane passes it on to its own panes.
//! 4. One block of the core's doc shows it: its Herdr app pane. The app
//!    writes a new terminal's block only once the core has started it, so
//!    an attach run straight in a new pane may ask first: a doc without it
//!    is read again, within the proof's time.
//! 5. `herdr-app status` answers: a window under the attach's
//!    `HERDR_APP_HOME` shows the doc.
//!
//! Unprovable, the terminal having no process or its tty being
//! unreadable, `find` trusts `HC_TERMINAL_ID`, the terminal being live in
//! a pane, as herdr's trusts `HERDR_PANE_ID`; `inside.herdr_app` says no.

use std::time::{Duration, Instant};

use super::core::Core;
use super::window::Window;
use super::{block_of, methods, versions};
use crate::attach::env_value;
use crate::config::{Attach, Capability, INSIDE_TIME, Proof};
use crate::providers::builtin::Given;
use crate::providers::command::commands_env;
use crate::providers::tty;

/// What an attach claims: its `HC_TERMINAL_ID` and `HC_TERMINAL_SOCKET`,
/// and its tty.
pub(super) struct Claim<'a> {
    pub terminal: Option<&'a [u8]>,
    pub socket: Option<&'a [u8]>,
    pub tty: &'a [u8],
}

/// The terminal a claim names, its pane, and whether the proof held.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub terminal: String,
    pub pane: String,
    /// None: proved. Some: unprovable, and why.
    pub unproven: Option<String>,
}

/// Proves `claim` within `time`, reading a process's controlling terminal
/// through `device_of` (`tty::of_pid`), the window through `window`: the
/// terminal and its pane, or why it isn't the attach's.
pub(super) fn prove(
    claim: &Claim,
    time: Duration,
    device_of: impl Fn(u32) -> Option<u64>,
    window: impl Fn() -> Result<Window, String>,
) -> Result<Found, String> {
    let due = Instant::now() + time;
    let terminal = set(claim.terminal).ok_or("HC_TERMINAL_ID isn't set")?;
    let terminal = String::from_utf8_lossy(terminal).into_owned();
    if let Some((machine, _)) = terminal.split_once('/') {
        return Err(format!(
            "hc terminal {terminal} is on machine {machine}: the built-in herdr-app \
             doesn't reach remote spaces"
        ));
    }
    let socket = set(claim.socket).ok_or("HC_TERMINAL_SOCKET isn't set")?;
    if claim.tty.is_empty() {
        return Err("the attach has no tty".into());
    }
    let shown = String::from_utf8_lossy(claim.tty).into_owned();
    let ours =
        tty::of_path(claim.tty).ok_or_else(|| format!("the attach's tty {shown:?} isn't one"))?;
    let app = window()?;
    let mut core = Core::connect(socket, time)?;
    if let Some(why) = core.lacks(methods(Capability::Find)) {
        return Err(format!(
            "{why} ({})",
            versions(&core.hello().version, &window, due)
        ));
    }
    let record = core.terminal(&terminal)?;
    if !record.live {
        return Err(format!("hc terminal {terminal} has finished"));
    }
    let unproven = match record.pid {
        None => Some(format!("hc terminal {terminal} has no process")),
        Some(pid) => match device_of(pid) {
            None => Some(format!(
                "can't read the terminal of hc terminal {terminal}'s process (pid {pid})"
            )),
            Some(theirs) if theirs != ours => {
                let path =
                    tty::path_of_device(theirs).unwrap_or_else(|| format!("device {theirs:#x}"));
                return Err(format!(
                    "this terminal ({shown}) isn't hc terminal {terminal}'s ({path})"
                ));
            }
            Some(_) => None,
        },
    };
    let (pane, _) = block_of(
        &mut core,
        &terminal,
        due.saturating_duration_since(Instant::now()),
    )?;
    app.status(due).map_err(String::from)?;
    Ok(Found {
        terminal,
        pane,
        unproven,
    })
}

/// `v`, unless unset or empty.
fn set(v: Option<&[u8]>) -> Option<&[u8]> {
    v.filter(|v| !v.is_empty())
}

/// What `find`'s proof has, of its 3 s: more than an `inside` proof's
/// [`INSIDE_TIME`], as the doc may show a new terminal's block a while
/// after the terminal starts.
const FIND_TIME: Duration = Duration::from_millis(2500);

/// `find`: the attaching terminal's hc terminal, or why it isn't one.
pub(super) fn find(given: &Given) -> Result<String, String> {
    let found = find_by(given, FIND_TIME, tty::of_pid)?;
    if let Some(why) = &found.unproven {
        eprintln!("herdr-app find: {why}: trusting HC_TERMINAL_ID, as its pane is there");
    }
    Ok(found.terminal)
}

/// `find`'s proof within `time`, reading a process's terminal through
/// `device_of`: what it found, unproven or not.
fn find_by(
    given: &Given,
    time: Duration,
    device_of: impl Fn(u32) -> Option<u64>,
) -> Result<Found, String> {
    let (terminal, socket) = (
        given.var("env_hc_terminal_id"),
        given.env("HC_TERMINAL_SOCKET"),
    );
    let tty = given.var("tty").unwrap_or_default();
    let claim = Claim {
        terminal: terminal.as_deref(),
        socket: socket.as_deref(),
        tty: &tty,
    };
    prove(&claim, time, device_of, || Window::of(given))
}

/// `inside.herdr_app`: whether `attach`'s terminal is directly the hc
/// terminal its `HC_TERMINAL_ID` names, in a Herdr app pane, and why.
/// Unprovable is no.
pub(crate) fn inside(attach: &Attach) -> Proof {
    inside_by(attach, INSIDE_TIME, tty::of_pid, || {
        Window::within(commands_env(&attach.env))
    })
}

/// `inside.herdr_app` within `time`.
fn inside_by(
    attach: &Attach,
    time: Duration,
    device_of: impl Fn(u32) -> Option<u64>,
    window: impl Fn() -> Result<Window, String>,
) -> Proof {
    let env = |name| env_value(&attach.env, name);
    let claim = Claim {
        terminal: env("HC_TERMINAL_ID"),
        socket: env("HC_TERMINAL_SOCKET"),
        tty: &attach.tty,
    };
    match prove(&claim, time, device_of, window) {
        Ok(Found {
            terminal,
            pane,
            unproven: None,
        }) => Proof {
            ok: true,
            why: format!("hc terminal {terminal}, Herdr app pane {pane}"),
        },
        Ok(Found {
            unproven: Some(why),
            ..
        })
        | Err(why) => Proof { ok: false, why },
    }
}
