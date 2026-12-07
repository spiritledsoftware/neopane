//! The proof that a terminal is a herdr pane, which `find`, the config's
//! `<name>.inside.herdr` and the built-in default's proofs all run, within
//! [`INSIDE_TIME`]: `ping`, refusing a protocol below
//! [`PROTOCOL`](super::client::PROTOCOL); then `pane.process_info` for the
//! pane the terminal's `HERDR_PANE_ID` names, and the controlling terminal
//! of its `shell_pid` (`providers::tty`), compared with the attach's tty
//! by device. herdr's own `tty` field is always empty, and
//! `HERDR_PANE_ID` alone isn't proof: a tmux inside the pane passes it on
//! to its own panes.
//!
//! Unprovable, the pane having no process or its terminal being
//! unreadable, `find` trusts `HERDR_PANE_ID`, the pane being there, as
//! Rex's trusts `REX_BLOCK`; `inside.herdr` says no.

use std::time::Duration;

use serde_json::json;

use super::client::{Herdr, PROTOCOL, UNREADABLE, text};
use crate::attach::env_value;
use crate::config::{Attach, INSIDE_TIME, Proof};
use crate::providers::builtin::Given;
use crate::providers::tty;

/// What an attach claims: its `HERDR_ENV`, `HERDR_PANE_ID` and
/// `HERDR_SOCKET_PATH`, and its tty.
pub(super) struct Claim<'a> {
    pub herdr_env: Option<&'a [u8]>,
    pub pane: Option<&'a [u8]>,
    pub socket: Option<&'a [u8]>,
    pub tty: &'a [u8],
}

/// The pane a claim names, as herdr names it, whether the proof held,
/// and the protocol herdr speaks.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Found {
    pub pane: String,
    /// None: proved. Some: unprovable, and why.
    pub unproven: Option<String>,
    pub protocol: u64,
}

/// Proves `claim` within `time`, reading a process's controlling terminal
/// through `device_of` (`tty::of_pid`): the pane, or why it isn't the
/// attach's.
pub(super) fn prove(
    claim: &Claim,
    time: Duration,
    device_of: impl Fn(u32) -> Option<u64>,
) -> Result<Found, String> {
    if claim.herdr_env != Some(b"1") {
        return Err("HERDR_ENV isn't 1".into());
    }
    let pane = set(claim.pane).ok_or("HERDR_PANE_ID isn't set")?;
    let socket = set(claim.socket).ok_or("HERDR_SOCKET_PATH isn't set")?;
    if claim.tty.is_empty() {
        return Err("the attach has no tty".into());
    }
    let shown = String::from_utf8_lossy(claim.tty).into_owned();
    let ours =
        tty::of_path(claim.tty).ok_or_else(|| format!("the attach's tty {shown:?} isn't one"))?;
    let herdr = Herdr::at(socket, time);
    let protocol = protocol_of(&herdr)?;
    let pane = String::from_utf8_lossy(pane);
    let info = herdr.call("pane.process_info", json!({ "pane_id": pane }))?;
    let info = &info["process_info"];
    let pane = text(info, "pane_id")?.to_string();
    let found = |unproven: Option<String>| Found {
        pane: pane.clone(),
        unproven,
        protocol,
    };
    let pid = match &info["shell_pid"] {
        serde_json::Value::Null => {
            return Ok(found(Some(format!("herdr pane {pane} has no process"))));
        }
        pid => pid
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .ok_or(UNREADABLE)?,
    };
    let Some(theirs) = device_of(pid) else {
        return Ok(found(Some(format!(
            "can't read the terminal of herdr pane {pane}'s process (pid {pid})"
        ))));
    };
    if theirs != ours {
        let path = tty::path_of_device(theirs).unwrap_or_else(|| format!("device {theirs:#x}"));
        return Err(format!(
            "this terminal ({shown}) isn't herdr pane {pane}'s ({path})"
        ));
    }
    Ok(found(None))
}

/// `v`, unless unset or empty.
fn set(v: Option<&[u8]>) -> Option<&[u8]> {
    v.filter(|v| !v.is_empty())
}

/// The protocol herdr speaks, from its `ping`, or why it's refused: one
/// below [`PROTOCOL`], naming both.
fn protocol_of(herdr: &Herdr) -> Result<u64, String> {
    let pong = herdr.call("ping", json!({}))?;
    let protocol = pong["protocol"].as_u64().ok_or(UNREADABLE)?;
    if protocol < PROTOCOL {
        let version = pong["version"].as_str().unwrap_or("?");
        return Err(format!(
            "herdr {version} speaks protocol {protocol}; the built-in herdr needs {PROTOCOL} or newer"
        ));
    }
    Ok(protocol)
}

/// `find`: the attaching terminal's pane, or why it isn't one.
pub(super) fn find(given: &Given) -> Result<String, String> {
    find_by(given, tty::of_pid)
}

/// `find`, reading a process's terminal through `device_of`.
fn find_by(given: &Given, device_of: impl Fn(u32) -> Option<u64>) -> Result<String, String> {
    let (herdr_env, pane, socket) = (
        given.env("HERDR_ENV"),
        given.var("env_herdr_pane_id"),
        given.env("HERDR_SOCKET_PATH"),
    );
    let tty = given.var("tty").unwrap_or_default();
    let claim = Claim {
        herdr_env: herdr_env.as_deref(),
        pane: pane.as_deref(),
        socket: socket.as_deref(),
        tty: &tty,
    };
    let found = prove(&claim, INSIDE_TIME, device_of)?;
    if found.protocol > PROTOCOL {
        eprintln!(
            "herdr find: herdr speaks protocol {}, newer than {PROTOCOL}: trying it",
            found.protocol
        );
    }
    if let Some(why) = &found.unproven {
        eprintln!("herdr find: {why}: trusting HERDR_PANE_ID, as the pane is there");
    }
    Ok(found.pane)
}

/// `inside.herdr`: whether `attach`'s terminal is directly the herdr pane
/// its `HERDR_PANE_ID` names, and why. Unprovable is no.
pub(crate) fn inside(attach: &Attach) -> Proof {
    inside_by(attach, tty::of_pid)
}

fn inside_by(attach: &Attach, device_of: impl Fn(u32) -> Option<u64>) -> Proof {
    let env = |name| env_value(&attach.env, name);
    let claim = Claim {
        herdr_env: env("HERDR_ENV"),
        pane: env("HERDR_PANE_ID"),
        socket: env("HERDR_SOCKET_PATH"),
        tty: &attach.tty,
    };
    match prove(&claim, INSIDE_TIME, device_of) {
        Ok(Found {
            pane,
            unproven: None,
            ..
        }) => Proof {
            ok: true,
            why: format!("herdr pane {pane}"),
        },
        Ok(Found {
            unproven: Some(why),
            ..
        })
        | Err(why) => Proof { ok: false, why },
    }
}
