//! `events` for Tern: subscribes to daemon events on a single held
//! `ClientKind::Cli` connection and re-reads `Inspect` to track this Tern
//! window's focus and layout changes (ADR 0022).
//!
//! Because Tern broadcasts `Event`s across all window keys without
//! filtering, this filters cross-window noise by checking `Inspect.revision`
//! on `LayoutChanged` and `known_panes` on `PaneClosed` / `PaneExited` /
//! `PaneResized` (and `Inspect.panes` membership on `PaneSpawned`).
//!
//! Protocol levels below `87` exit `69` (unsupported); any EOF, error, or
//! timeout after startup exits `1` so the daemon restarts `events`.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::Failure;
use super::daemon::Daemon;
use super::proto::{EVENTS_MASK, Event, Inspect};
use super::structure::{active_focus, parse_structure};
use crate::providers::builtin::{DONE, Given, print_line};

/// Budget for initial connect/subscribe and each `Inspect` refresh.
const ASK_TIME: Duration = Duration::from_millis(900);

/// Runs `events` until the daemon ends it or stdout closes.
pub(super) fn events(given: &Given) -> Result<(), Failure> {
    let mut daemon = Daemon::of(given, ASK_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }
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
        let mut ev = daemon.next_event()?;
        // Coalesce bursty consecutive LayoutChanged frames already queued.
        if ev == Event::LayoutChanged {
            while let Some(next) = daemon.try_pop_event() {
                if next != Event::LayoutChanged {
                    ev = next;
                    break;
                }
            }
        }
        let line = match handle_event(&mut daemon, &mut state, ev)? {
            Some(line) => line,
            None => continue,
        };
        if print_line(line.as_bytes()) != DONE {
            return Err(Failure::Failed("the reader is gone".into()));
        }
    }
}

struct WindowState {
    revision: u64,
    focus: Option<u64>,
    /// Live panes belonging to this Tern window (`Inspect.panes` with
    /// `exited.is_none()`, plus leaves/pips/sheets in `Structure`).
    known_panes: HashSet<u64>,
    /// Panes that disappeared from `known_panes` during a `LayoutChanged`
    /// refresh (e.g. `close` runs `SwapLayout` before `Kill`) and are
    /// awaiting their `PaneClosed` / `PaneExited` event.
    pending_close: HashSet<u64>,
    /// Panes for which we already emitted `{"closed": ...}`, preventing a
    /// `PaneExited` followed by `PaneClosed` from double-firing.
    reported_closed: HashSet<u64>,
}

impl WindowState {
    fn from_inspect(inspect: &Inspect) -> Result<Self, String> {
        let structure = parse_structure(inspect.layout.as_deref())?;
        let focus = active_focus(&structure);
        let mut known_panes = HashSet::new();
        for p in &inspect.panes {
            if p.exited.is_none() {
                known_panes.insert(p.pane);
            }
        }
        collect_structure_panes(&structure, &mut known_panes);
        Ok(Self {
            revision: inspect.revision,
            focus,
            known_panes,
            pending_close: HashSet::new(),
            reported_closed: HashSet::new(),
        })
    }

    /// Updates `revision`, `focus`, and `known_panes` from a fresh
    /// `Inspect`, moving any disappeared panes into `pending_close` unless
    /// already reported closed.
    fn refresh(&mut self, inspect: &Inspect) -> Result<Option<u64>, String> {
        let next = Self::from_inspect(inspect)?;
        let prev_focus = self.focus;
        for &pane in &self.known_panes {
            if !next.known_panes.contains(&pane) && !self.reported_closed.contains(&pane) {
                self.pending_close.insert(pane);
            }
        }
        self.revision = next.revision;
        self.focus = next.focus;
        self.known_panes = next.known_panes;
        Ok(self.focus.filter(|_| self.focus != prev_focus))
    }
}

fn collect_structure_panes(structure: &Value, out: &mut HashSet<u64>) {
    let Some(tabs) = structure.get("tabs").and_then(Value::as_array) else {
        return;
    };
    for tab in tabs {
        if let Some(root) = tab.get("root") {
            collect_node_leaves(root, out);
        }
        for p in tab
            .get("pips")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = p["pane"].as_u64() {
                out.insert(id);
            }
        }
        for s in tab
            .get("sheets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = s["pane"].as_u64() {
                out.insert(id);
            }
        }
    }
}

fn collect_node_leaves(node: &Value, out: &mut HashSet<u64>) {
    if let Some(id) = node.get("Leaf").and_then(Value::as_u64) {
        out.insert(id);
    } else if let Some(split) = node.get("Split") {
        collect_node_leaves(&split["a"], out);
        collect_node_leaves(&split["b"], out);
    }
}

/// Processes one incoming event. Returns `Ok(Some(line))` to print or
/// `Ok(None)` when the event belonged to another Tern window key.
fn handle_event(
    daemon: &mut Daemon,
    state: &mut WindowState,
    ev: Event,
) -> Result<Option<String>, String> {
    match ev {
        Event::PaneClosed { pane } | Event::PaneExited { pane, .. } => {
            if state.reported_closed.contains(&pane) {
                return Ok(None);
            }
            let ours = state.known_panes.contains(&pane) || state.pending_close.contains(&pane);
            if !ours {
                return Ok(None);
            }
            state.pending_close.remove(&pane);
            state.reported_closed.insert(pane);
            let inspect = daemon.inspect_by(Instant::now() + ASK_TIME)?;
            let new_focus = state.refresh(&inspect)?;
            state.known_panes.remove(&pane);
            state.pending_close.remove(&pane);
            let mut obj = Map::new();
            obj.insert("closed".into(), pane.to_string().into());
            if let Some(f) = new_focus {
                obj.insert("focus".into(), f.to_string().into());
            }
            Ok(Some(Value::Object(obj).to_string()))
        }
        Event::LayoutChanged => {
            let inspect = daemon.inspect_by(Instant::now() + ASK_TIME)?;
            if inspect.revision == state.revision {
                return Ok(None);
            }
            let line = match state.refresh(&inspect)? {
                Some(f) => json!({ "focus": f.to_string() }).to_string(),
                None => String::new(),
            };
            Ok(Some(line))
        }
        Event::PaneSpawned { pane } => {
            let inspect = daemon.inspect_by(Instant::now() + ASK_TIME)?;
            let belongs = inspect.panes.iter().any(|p| p.pane == pane);
            if !belongs && inspect.revision == state.revision {
                return Ok(None);
            }
            let line = match state.refresh(&inspect)? {
                Some(f) => json!({ "focus": f.to_string() }).to_string(),
                None => String::new(),
            };
            Ok(Some(line))
        }
        Event::PaneResized { pane } => {
            if state.known_panes.contains(&pane) {
                Ok(Some(String::new()))
            } else {
                Ok(None)
            }
        }
        Event::Other => Ok(None),
    }
}
