//! `inside.zellij`, and the proof `find` runs first: whether an attach's
//! terminal is directly a pane of a zellij server, from the process table
//! alone, running no zellij command. zellij gives no pane's tty or pid,
//! and a command pane ignores OSC 2, so neither a tty nor a title can
//! prove one. What it starts in a pane, a shell or a command, leads its
//! own session on the pane's tty, a child of the server; whatever runs
//! from there shares that session.
//!
//! In order: `ZELLIJ_PANE_ID` and `ZELLIJ_SESSION_NAME` are set; the attach
//! has a tty; its process's session leader is on that tty; and the
//! leader's parent is a process whose base name holds `zellij`. A process
//! table it can't read proves nothing either way: the variables are
//! trusted, as `(unproven: …)` says.
//!
//! The variables alone prove nothing: a multiplexer's panes inherit
//! whatever started its server, so a tmux started in a zellij pane gives
//! every tmux pane that zellij pane's `ZELLIJ_*`.

use crate::config::{Attach, Proof};
use crate::providers::tty::{self, Process, Unread};

/// Whether `attach`'s terminal is a pane of a zellij server, and why.
pub(crate) fn inside(attach: &Attach) -> Proof {
    let var = |name| crate::attach::env_value(&attach.env, name);
    let looked = Looked {
        pane: var("ZELLIJ_PANE_ID"),
        session: var("ZELLIJ_SESSION_NAME"),
        tty: &attach.tty,
        pid: attach.pid,
    };
    match prove(&looked, tty::process, tty::of_pid) {
        Ok(proven) => Proof {
            ok: true,
            why: proven.to_string(),
        },
        Err(why) => Proof { ok: false, why },
    }
}

/// What the proof looks at: the attaching terminal's `ZELLIJ_PANE_ID` and
/// `ZELLIJ_SESSION_NAME`, its tty, and the attach's pid.
pub(super) struct Looked<'a> {
    pub pane: Option<&'a [u8]>,
    pub session: Option<&'a [u8]>,
    pub tty: &'a [u8],
    pub pid: u32,
}

/// The pane a proof found: `terminal_N`, and whether the process table
/// was read for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Proven {
    pub pane: u32,
    pub unproven: bool,
}

impl std::fmt::Display for Proven {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "zellij pane terminal_{}", self.pane)?;
        if self.unproven {
            write!(f, " (unproven: can't read the process table)")?;
        }
        Ok(())
    }
}

/// The proof, reading the process table through `table` and each
/// process's terminal through `tty_of`: the pane, or why not.
pub(super) fn prove(
    looked: &Looked,
    table: impl Fn(u32) -> Result<Process, Unread>,
    tty_of: impl Fn(u32) -> Option<u64>,
) -> Result<Proven, String> {
    let pane = looked
        .pane
        .filter(|p| !p.is_empty())
        .ok_or("ZELLIJ_PANE_ID isn't set")?;
    let pane = std::str::from_utf8(pane)
        .ok()
        .filter(|p| p.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|p| p.parse().ok())
        .ok_or_else(|| {
            format!(
                "ZELLIJ_PANE_ID {:?} isn't a terminal pane's number",
                String::from_utf8_lossy(pane)
            )
        })?;
    if looked.session.is_none_or(<[u8]>::is_empty) {
        return Err("ZELLIJ_SESSION_NAME isn't set".into());
    }
    if looked.tty.is_empty() {
        return Err("the attach has no tty".into());
    }
    let shown = String::from_utf8_lossy(looked.tty).into_owned();
    let device =
        tty::of_path(looked.tty).ok_or_else(|| format!("the attach's tty {shown:?} isn't one"))?;
    let unproven = Ok(Proven {
        pane,
        unproven: true,
    });
    let not = |why: String| {
        Err(format!(
            "this terminal ({shown}) isn't a zellij pane's: {why}"
        ))
    };
    let pid = looked.pid;
    let attach = match table(pid) {
        Ok(p) => p,
        Err(Unread::Gone) => return Err(format!("the attach's process (pid {pid}) has gone")),
        Err(Unread::Unreadable) => return unproven,
    };
    let at = attach.leader;
    let leader = match table(at) {
        Ok(p) => p,
        Err(Unread::Gone) => return not(format!("its session leader (pid {at}) has gone")),
        Err(Unread::Unreadable) => return unproven,
    };
    match tty_of(at) {
        Some(theirs) if theirs == device => {}
        Some(theirs) => {
            let path = tty::path_of_device(theirs).unwrap_or_else(|| "another terminal".into());
            return not(format!(
                "its session leader ({}, pid {at}) is on {path}",
                leader.name
            ));
        }
        None => {
            return not(format!(
                "its session leader ({}, pid {at}) has no terminal",
                leader.name
            ));
        }
    }
    let up = leader.parent;
    let parent = match table(up) {
        Ok(p) => p,
        Err(Unread::Gone) => {
            return not(format!("its session leader's parent (pid {up}) has gone"));
        }
        Err(Unread::Unreadable) => return unproven,
    };
    let base = parent.name.rsplit('/').next().unwrap_or_default();
    if !base.contains("zellij") {
        return not(format!(
            "its session leader's parent is {} (pid {up})",
            parent.name
        ));
    }
    Ok(Proven {
        pane,
        unproven: false,
    })
}
