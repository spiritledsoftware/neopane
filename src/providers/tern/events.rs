//! `events` for Tern: subscribes to Tern daemon events on a single held
//! `ClientKind::Cli` connection and re-reads `Inspect` to track this Tern
//! window's focus and layout changes (ADR 0022).
//!
//! Because Tern broadcasts `Event`s across all window keys without
//! filtering, this filters cross-window noise by checking `Inspect.revision`
//! on `LayoutChanged` and per-window tracked panes on `PaneClosed`,
//! `PaneExited`, `PaneResized`, and `PaneSpawned`.
//!
//! Because Tern removes a closed pane via `SwapLayout` before `Kill`, a
//! `LayoutChanged` refresh that sees one or more non-parked panes leave
//! `Structure` reports `"closed"` and any focus change on the same line
//! immediately (preventing `"focus"` from arriving before `"closed"`), and
//! suppresses the trailing `PaneClosed` duplicate.
//!
//! Protocol levels below `87` exit `69` (unsupported); any EOF, error, or
//! timeout after startup exits `1` so neopane restarts `events`.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::Failure;
use super::daemon::Daemon;
use super::proto::{EVENTS_MASK, Event, Inspect};
use super::structure::{active_focus, collect_structure_panes, is_parked, parse_structure};
use crate::providers::builtin::{DONE, Given, print_line};

/// Budget for initial connect/subscribe and each `Inspect` refresh.
const ASK_TIME: Duration = Duration::from_millis(900);

/// Runs `events` until the Tern daemon ends it or stdout closes.
pub(super) fn events(given: &Given) -> Result<(), Failure> {
    let mut daemon = Daemon::ready(given, ASK_TIME)?;
    // Subscribe BEFORE initial Inspect so no event between baseline and
    // subscription is missed.
    daemon.subscribe(EVENTS_MASK)?;
    let initial = daemon.inspect_by(Instant::now() + ASK_TIME)?;
    let mut state = WindowState::from_inspect(&initial)?;

    let first_line = match state.focus {
        Some(f) => json!({ "focus": f.to_string() }).to_string(),
        None => String::new(),
    };
    if print_line(first_line.as_bytes()) != DONE {
        return Err(Failure::Failed("the reader is gone".into()));
    }

    loop {
        let ev = daemon.next_event()?;
        // Coalesce bursty consecutive LayoutChanged frames already queued,
        // without discarding any trailing non-LayoutChanged event.
        if ev == Event::LayoutChanged {
            while daemon.peek_event() == Some(&Event::LayoutChanged) {
                let _ = daemon.try_pop_event();
            }
        }
        let lines = handle_event(&mut daemon, &mut state, ev)?;
        for line in lines {
            if print_line(line.as_bytes()) != DONE {
                return Err(Failure::Failed("the reader is gone".into()));
            }
        }
    }
}

struct WindowState {
    revision: u64,
    focus: Option<u64>,
    /// Panes currently in this Tern window's `Structure` (`root`, `pips`,
    /// `sheets`).
    structure_panes: HashSet<u64>,
    /// Live panes in this Tern window's `Inspect.panes` (`exited.is_none()`)
    /// unioned with `structure_panes`.
    known_panes: HashSet<u64>,
    /// Panes already emitted as `{"closed": ...}`, preventing `LayoutChanged`
    /// + `PaneClosed` or `PaneExited` + `PaneClosed` from double-firing.
    reported_closed: HashSet<u64>,
}

struct Refresh {
    new_focus: Option<u64>,
    closed: Vec<u64>,
}

/// What one `Inspect` says of the window: its parsed `structure`, the
/// active focus, the panes in the structure and the live panes known.
struct Snapshot {
    structure: Value,
    focus: Option<u64>,
    structure_panes: HashSet<u64>,
    known_panes: HashSet<u64>,
}

impl Snapshot {
    fn of(inspect: &Inspect) -> Result<Snapshot, String> {
        let structure = parse_structure(inspect.layout.as_deref())?;
        let focus = active_focus(&structure);
        let mut structure_panes = HashSet::new();
        collect_structure_panes(&structure, &mut structure_panes);
        let mut known_panes = structure_panes.clone();
        for p in &inspect.panes {
            if p.exited.is_none() {
                known_panes.insert(p.pane);
            }
        }
        Ok(Snapshot {
            structure,
            focus,
            structure_panes,
            known_panes,
        })
    }
}

impl WindowState {
    fn from_inspect(inspect: &Inspect) -> Result<Self, String> {
        let snapshot = Snapshot::of(inspect)?;
        Ok(Self {
            revision: inspect.revision,
            focus: snapshot.focus,
            structure_panes: snapshot.structure_panes,
            known_panes: snapshot.known_panes,
            reported_closed: HashSet::new(),
        })
    }

    /// Updates state from a fresh `Inspect`, returning any focus change
    /// and any non-parked panes that vanished from `Structure` (not yet
    /// reported closed).
    fn refresh(&mut self, inspect: &Inspect) -> Result<Refresh, String> {
        let next = Snapshot::of(inspect)?;

        let mut closed: Vec<u64> = self
            .structure_panes
            .iter()
            .copied()
            .filter(|&pane| {
                !next.structure_panes.contains(&pane)
                    && !is_parked(&next.structure, pane)
                    && !self.reported_closed.contains(&pane)
            })
            .collect();
        closed.sort_unstable();
        for &pane in &closed {
            self.reported_closed.insert(pane);
        }

        let prev_focus = self.focus;
        self.revision = inspect.revision;
        self.focus = next.focus;
        self.structure_panes = next.structure_panes;
        self.known_panes = next.known_panes;
        Ok(Refresh {
            new_focus: next.focus.filter(|_| next.focus != prev_focus),
            closed,
        })
    }
}

/// Refreshes `state` from `inspect` and formats the lines the change makes:
/// closed panes, or the new focus if any.
fn refreshed(state: &mut WindowState, inspect: &Inspect) -> Result<Vec<String>, String> {
    let refresh = state.refresh(inspect)?;
    if !refresh.closed.is_empty() {
        return Ok(format_closed_lines(&refresh.closed, refresh.new_focus));
    }
    let line = match refresh.new_focus {
        Some(f) => json!({ "focus": f.to_string() }).to_string(),
        None => String::new(),
    };
    Ok(vec![line])
}

/// Processes one incoming event, returning zero or more output lines.
fn handle_event(
    daemon: &mut Daemon,
    state: &mut WindowState,
    ev: Event,
) -> Result<Vec<String>, String> {
    match ev {
        Event::PaneClosed { pane } | Event::PaneExited { pane } => {
            if state.reported_closed.contains(&pane) || !state.known_panes.contains(&pane) {
                return Ok(Vec::new());
            }
            state.reported_closed.insert(pane);
            let inspect = daemon.inspect_by(Instant::now() + ASK_TIME)?;
            let mut refresh = state.refresh(&inspect)?;
            state.known_panes.remove(&pane);
            let mut closed = vec![pane];
            closed.append(&mut refresh.closed);
            Ok(format_closed_lines(&closed, refresh.new_focus))
        }
        Event::LayoutChanged => {
            let inspect = daemon.inspect_by(Instant::now() + ASK_TIME)?;
            if inspect.revision == state.revision {
                return Ok(Vec::new());
            }
            refreshed(state, &inspect)
        }
        Event::PaneSpawned { pane } => {
            let inspect = daemon.inspect_by(Instant::now() + ASK_TIME)?;
            let belongs = inspect.panes.iter().any(|p| p.pane == pane);
            if !belongs && inspect.revision == state.revision {
                return Ok(Vec::new());
            }
            refreshed(state, &inspect)
        }
        Event::PaneResized { pane } => {
            if state.known_panes.contains(&pane) {
                Ok(vec![String::new()])
            } else {
                Ok(Vec::new())
            }
        }
        Event::Other => Ok(Vec::new()),
    }
}

/// Emits one `{"closed":...}` line per closed pane, attaching `"focus"` on
/// the first line so neopane never sees a fallback focus before its close.
fn format_closed_lines(closed: &[u64], new_focus: Option<u64>) -> Vec<String> {
    let mut lines = Vec::with_capacity(closed.len());
    for (idx, &pane) in closed.iter().enumerate() {
        let mut obj = Map::new();
        obj.insert("closed".into(), pane.to_string().into());
        if idx == 0
            && let Some(f) = new_focus
        {
            obj.insert("focus".into(), f.to_string().into());
        }
        lines.push(Value::Object(obj).to_string());
    }
    lines
}
