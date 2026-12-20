//! What `provider check` learns of Tern, for its `tern` section:
//! `TERN_PANE_SOCKET`, `TERN_WINDOW_KEY` (`Some("")` vs `None`),
//! `TERN_PANE`, and the Tern daemon's `Welcome` protocol level, build, and
//! floor check (`>= 87`).

use std::time::Duration;

use super::daemon::Daemon;
use crate::attach::env_value;
use crate::config::{Attach, TIME};

/// Probes the Tern daemon for `attach`'s environment within [`TIME`].
pub(crate) fn probe(attach: &Attach) -> TernReport {
    probe_within(attach, TIME)
}

fn probe_within(attach: &Attach, time: Duration) -> TernReport {
    let shown = |v: &[u8]| String::from_utf8_lossy(v).into_owned();
    let socket = env_value(&attach.env, "TERN_PANE_SOCKET")
        .filter(|s| !s.is_empty())
        .map(shown);
    let window = env_value(&attach.env, "TERN_WINDOW_KEY").map(shown);
    let pane = env_value(&attach.env, "TERN_PANE")
        .filter(|p| !p.is_empty())
        .map(shown);

    let connected = match (&socket, &window) {
        (None, _) => Err("TERN_PANE_SOCKET isn't set".to_string()),
        (Some(_), None) => Err("TERN_WINDOW_KEY isn't set".to_string()),
        (Some(socket), Some(window)) => Daemon::connect(socket.as_bytes(), window, time),
    };

    let (protocol, build, answers, floor, error) = match connected {
        Ok(d) => {
            let w = d.welcome();
            let floor_err = d.below_floor();
            (
                Some(w.version),
                w.build.clone(),
                true,
                floor_err.clone(),
                floor_err,
            )
        }
        Err(why) => (None, None, false, None, Some(why)),
    };

    TernReport {
        socket,
        window,
        pane,
        protocol,
        build,
        answers,
        floor,
        error,
    }
}

/// What `provider check` learned of Tern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TernReport {
    /// `TERN_PANE_SOCKET`; None if unset or empty.
    pub socket: Option<String>,
    /// `TERN_WINDOW_KEY`; `Some("")` for the first Tern window, `None` if unset.
    pub window: Option<String>,
    /// `TERN_PANE`; None if unset or empty.
    pub pane: Option<String>,
    /// Tern daemon protocol level from `Welcome.version`.
    pub protocol: Option<u32>,
    /// Tern daemon build hash/tag from `Welcome.build`, if reported.
    pub build: Option<String>,
    /// Whether the Tern daemon answered `Hello`.
    pub answers: bool,
    /// Protocol-floor refusal when the Tern daemon answered below level 87.
    pub floor: Option<String>,
    /// Connection error or protocol-floor refusal (JSON `"error"` field).
    pub error: Option<String>,
}
