//! The built-in Tern pane provider's command (ADR 0022): `provider builtin
//! tern CAPABILITY`, which its table runs for each capability. Its reach
//! is one Tern window on one Tern daemon (`TERN_PANE_SOCKET` and
//! `TERN_WINDOW_KEY`, with `find_vars = ["TERN_PANE"]`); Tern spaces inside
//! that Tern window are no boundary. Terminal ids are Tern pane ids (`u64`
//! formatted as decimal strings).
//!
//! - `proto.rs`: minimal hand-written proto3 wire codec for `tern.daemon`
//!   (no `prost` dependency), requiring protocol level `87` (Tern v1.0.0)
//!   and skipping unknown fields/variants.
//! - `daemon.rs`: length-prefixed Unix socket client (`ClientKind::Cli`)
//!   with shared deadline and event buffering.
//! - `structure.rs`: in-place `serde_json::Value` (`preserve_order`)
//!   reader and mutator for Tern's `Structure` JSON.
//! - `proof.rs`: `find` and `<name>.inside.tern` (`Process` TTY proof
//!   before `Structure` poll).
//! - `layout.rs`: `report_layout` and `measure_window` (least-squares
//!   chrome solver on measured panes, zoomed `~hidden`, own areas for Tern
//!   PiPs and Workplane sheets).
//! - `open.rs`: `open_beside` and `open_tab_page` (preflight `Inspect`,
//!   direct-argv `Spawn`, `Inspect` fence, CAS `SwapLayout`, `Kill`
//!   rollback).
//! - `place.rs`: `place_beside` and `resize` (active Tern tab line sum +
//!   chrome with `RATIO` fallback).
//! - `focus.rs`: `focus` (`reveal`) and geometric `focus_direction`
//!   (stopping at Tern tab edges, unzooming when leaving a zoomed pane).
//! - `events.rs`: `Subscribe` + `Inspect` filtered by `revision` and
//!   tracked panes.
//! - `check.rs`: `TernReport` for `provider check`.

pub(crate) mod check;
mod daemon;
mod events;
mod focus;
mod layout;
mod open;
mod place;
mod proof;
mod proto;
mod structure;

pub(crate) use proof::inside;

use std::time::{Duration, Instant};

use serde_json::Value;

use self::daemon::Daemon;
use self::proto::{Inspect, PaneInfo};
use self::structure::{close_pane, parse_structure};
use super::builtin::{DONE, FAILED, Given, UNSUPPORTED, print_line};
use crate::config::Capability;

/// Why a Tern capability did nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// It failed: exit 1.
    Failed(String),
    /// The Tern daemon is older than protocol level 87: exit 69.
    Unsupported(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Failed(why)
    }
}

/// Runs capability `cap` with `given`, printing its output line or
/// `tern CAPABILITY: why` on stderr, and returning the exit code.
pub(crate) fn run(cap: Capability, given: &Given) -> u8 {
    let done = match cap {
        Capability::Find => proof::find(given).map(Some).map_err(Failure::Failed),
        Capability::Close => close(given).map(|()| None),
        Capability::OpenBeside => open::open_beside(given).map(Some),
        Capability::OpenTabPage => open::open_tab_page(given).map(Some),
        Capability::PlaceBeside => place::place_beside(given).map(|()| None),
        Capability::Resize => place::resize(given).map(|()| None),
        Capability::Focus => focus::focus(given).map(|()| None),
        Capability::FocusDirection => focus::focus_direction(given).map(|()| None),
        Capability::ReportLayout => layout::report_layout(given).map(Some),
        Capability::Events => events::events(given).map(|()| None),
        _ => return UNSUPPORTED,
    };
    let (why, code) = match done {
        Ok(Some(line)) => return print_line(line.as_bytes()),
        Ok(None) => return DONE,
        Err(Failure::Failed(why)) => (why, FAILED),
        Err(Failure::Unsupported(why)) => (why, UNSUPPORTED),
    };
    eprintln!("tern {}: {why}", cap.name());
    code
}

/// Budget for `close`, of its 2 s timeout.
const CLOSE_TIME: Duration = Duration::from_millis(1500);

/// Budget for rollback `Kill` after a failed open.
const CLEANUP_TIME: Duration = Duration::from_millis(500);

/// `close`: removes `TERMINAL` from `Structure` first (matching Tern's
/// `Script::close`), then sends idempotent `Request::Kill`. Succeeds if
/// already absent from both `Structure` and `Inspect.panes`.
fn close(given: &Given) -> Result<(), Failure> {
    let terminal = parse_pane_id(&given.text("terminal")?)?;
    let mut daemon = Daemon::ready(given, CLOSE_TIME)?;
    let mut in_panes = false;
    swap_cas_maybe_with_panes(&mut daemon, None, |structure, panes| {
        in_panes = panes.iter().any(|p| p.pane == terminal);
        close_pane(structure, terminal)
    })?;
    if in_panes {
        daemon.kill(terminal)?;
        // Fence so the Tern daemon processes Kill before we exit.
        let _ = daemon.inspect();
    }
    Ok(())
}

/// Parses a decimal Tern pane id (`u64`).
fn parse_pane_id(raw: &str) -> Result<u64, String> {
    raw.parse::<u64>()
        .map_err(|_| format!("Tern pane id {raw:?} isn't a number"))
}

/// Kills `pane` on a fresh connection with [`CLEANUP_TIME`] after a failed
/// open.
fn cleanup_kill(daemon: &Daemon, pane: u64) -> Result<(), String> {
    let mut fresh = daemon.again(CLEANUP_TIME)?;
    fresh.kill(pane)?;
    let _ = fresh.inspect();
    Ok(())
}

/// Runs an optimistic-concurrency `SwapLayout` loop starting from an
/// optional prefetched `Inspect` until `swapped: true` or the connection's
/// deadline expires.
fn swap_cas_from(
    daemon: &mut Daemon,
    first: Option<Inspect>,
    mut edit: impl FnMut(&mut Value) -> Result<(), String>,
) -> Result<(), String> {
    swap_cas_maybe_with_panes(daemon, first, |structure, _| {
        edit(structure)?;
        Ok(true)
    })
}

/// Runs an optimistic-concurrency `SwapLayout` loop passing `Inspect.panes`
/// to `edit`.
fn swap_cas_with_panes(
    daemon: &mut Daemon,
    mut edit: impl FnMut(&mut Value, &[PaneInfo]) -> Result<(), String>,
) -> Result<(), String> {
    swap_cas_maybe_with_panes(daemon, None, |structure, panes| {
        edit(structure, panes)?;
        Ok(true)
    })
}

/// Like [`swap_cas_from`], skipping `SwapLayout` when `edit` returns
/// `Ok(false)`.
fn swap_cas_maybe(
    daemon: &mut Daemon,
    mut edit: impl FnMut(&mut Value) -> Result<bool, String>,
) -> Result<(), String> {
    swap_cas_maybe_with_panes(daemon, None, |structure, _| edit(structure))
}

fn swap_cas_maybe_with_panes(
    daemon: &mut Daemon,
    mut prefetched: Option<Inspect>,
    mut edit: impl FnMut(&mut Value, &[PaneInfo]) -> Result<bool, String>,
) -> Result<(), String> {
    loop {
        let inspect = match prefetched.take() {
            Some(i) => i,
            None => daemon.inspect()?,
        };
        let mut structure = parse_structure(inspect.layout.as_deref())?;
        if !edit(&mut structure, &inspect.panes)? {
            return Ok(());
        }
        let json = serde_json::to_string(&structure)
            .map_err(|e| format!("can't serialize Tern layout JSON: {e}"))?;
        let reply = daemon.swap_layout(inspect.revision, &json)?;
        if reply.swapped {
            return Ok(());
        }
        if Instant::now() >= daemon.due() {
            return Err("Tern layout kept changing before SwapLayout could commit".into());
        }
    }
}
