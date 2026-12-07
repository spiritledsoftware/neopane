//! `events`: herdr's own events, from one `events.subscribe` held open, a
//! line for the daemon as each comes.
//!
//! - **Closes:** `pane.exited` and `pane.closed` print `{"closed": ID}`.
//! - **Focus** is never read from an event: herdr sends them out of causal
//!   order, a `pane.focused` coming before the `pane.created` of its pane,
//!   two in a row naming the panes in either order. After a focus event
//!   (`pane.focused`, `tab.focused`, `workspace.focused`), or a close
//!   (`pane.exited`, `pane.closed`, `tab.closed`), which moves the
//!   server's focus with no focus event, it reads a fresh
//!   `session.snapshot` on a connection of its own, and adds
//!   `"focus": ID` only when the server's focused pane isn't the last it
//!   printed. A focus event that adds nothing prints nothing; a read that
//!   fails, a bare line, the report it has the daemon run telling focus.
//! - **The rest** (a move, a new pane, a layout) print a bare line, so the
//!   layout is read again; so does an event of a kind it doesn't know.
//! - **Its first line** is where focus starts, read once subscribed, if
//!   herdr has a focused pane: the daemon follows moves from there.
//! - **It ends**, exit 1, never 69, when herdr ends the subscription: an
//!   `events_lost` error, herdr closing it, as every connection at a live
//!   handoff, a line that isn't JSON, or no herdr to subscribe to. The
//!   daemon starts it again, and reads the layout. A JSON line that is no
//!   event, as a keepalive might be, is skipped.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::client::Herdr;
use crate::providers::builtin::{DONE, Given, print_line};

/// An event `events` subscribes to. herdr spells each kind twice: dotted
/// in a subscription, `pane.focused`, and with an underscore in the event
/// it sends, `pane_focused`; [`Kind::names`] gives both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    PaneFocused,
    PaneExited,
    PaneClosed,
    PaneMoved,
    PaneCreated,
    LayoutUpdated,
    TabFocused,
    TabClosed,
    WorkspaceFocused,
}

impl Kind {
    /// Every kind subscribed to, in the order subscribed.
    const ALL: [Kind; 9] = [
        Kind::PaneFocused,
        Kind::PaneExited,
        Kind::PaneClosed,
        Kind::PaneMoved,
        Kind::PaneCreated,
        Kind::LayoutUpdated,
        Kind::TabFocused,
        Kind::TabClosed,
        Kind::WorkspaceFocused,
    ];

    /// Its name in a subscription, and in an event herdr sends.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Kind::PaneFocused => ("pane.focused", "pane_focused"),
            Kind::PaneExited => ("pane.exited", "pane_exited"),
            Kind::PaneClosed => ("pane.closed", "pane_closed"),
            Kind::PaneMoved => ("pane.moved", "pane_moved"),
            Kind::PaneCreated => ("pane.created", "pane_created"),
            Kind::LayoutUpdated => ("layout.updated", "layout_updated"),
            Kind::TabFocused => ("tab.focused", "tab_focused"),
            Kind::TabClosed => ("tab.closed", "tab_closed"),
            Kind::WorkspaceFocused => ("workspace.focused", "workspace_focused"),
        }
    }

    /// The kind of an event herdr sent, by its `event`; None for one it
    /// wasn't asked for.
    fn of_event(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.names().1 == name)
    }

    /// A pane's end: its id is printed as `closed`.
    fn closes_a_pane(self) -> bool {
        matches!(self, Kind::PaneExited | Kind::PaneClosed)
    }

    /// Focus moved, though maybe not where the event says.
    fn focuses(self) -> bool {
        matches!(
            self,
            Kind::PaneFocused | Kind::TabFocused | Kind::WorkspaceFocused
        )
    }

    /// After it, the server's focus is read again: a focus event, or a
    /// close, which moves focus with no focus event.
    fn may_move_focus(self) -> bool {
        self.focuses() || self.closes_a_pane() || self == Kind::TabClosed
    }
}

/// What subscribing has, and each read of the server's focus.
const ASK_TIME: Duration = Duration::from_millis(900);

/// Runs `events` on the server `HERDR_SOCKET_PATH` names, until herdr
/// ends it or the daemon stops reading: why it ended.
pub(super) fn events(given: &Given) -> String {
    watch(given, |line| print_line(line.as_bytes()) == DONE)
}

/// Runs `events` with `given`, printing each line with `print`, which says
/// false once the reader is gone: why it ended.
fn watch(given: &Given, mut print: impl FnMut(&str) -> bool) -> String {
    const GONE: &str = "the reader is gone";
    let herdr = match Herdr::of(given, ASK_TIME) {
        Ok(h) => h,
        Err(why) => return why,
    };
    let subscriptions = Kind::ALL.map(|k| k.names().0);
    let mut events = match herdr.subscribe(&subscriptions) {
        Ok(e) => e,
        Err(why) => return why,
    };
    // on a connection of its own, the subscription's being held
    let focused = || -> Result<Option<String>, String> {
        let snapshot = herdr.again(ASK_TIME).call("session.snapshot", json!({}))?;
        Ok(snapshot["snapshot"]["focused_pane_id"]
            .as_str()
            .map(String::from))
    };
    // the focus last printed: where it starts, read once subscribed, what
    // moves it after being in an event
    let mut printed = focused().unwrap_or_else(|why| {
        eprintln!("herdr events: can't read where focus starts: {why}");
        None
    });
    if let Some(pane) = &printed
        && !print(&json!({ "focus": pane }).to_string())
    {
        return GONE.into();
    }
    loop {
        let event = match events.next() {
            Ok(e) => e,
            Err(why) => return why,
        };
        let kind = event["event"].as_str().and_then(Kind::of_event);
        let mut line = Map::new();
        if kind.is_some_and(Kind::closes_a_pane)
            && let Some(pane) = event["data"]["pane_id"].as_str()
        {
            line.insert("closed".into(), pane.into());
        }
        if kind.is_some_and(Kind::may_move_focus) {
            match focused() {
                Ok(Some(now)) if printed.as_ref() != Some(&now) => {
                    line.insert("focus".into(), now.as_str().into());
                    printed = Some(now);
                }
                // nothing new: a focus event changed no layout
                Ok(_) if kind.is_some_and(Kind::focuses) => continue,
                Ok(_) => {}
                // the report the line has the daemon run tells focus
                Err(why) => eprintln!("herdr events: can't read the server's focus: {why}"),
            }
        }
        let line = if line.is_empty() {
            String::new()
        } else {
            Value::Object(line).to_string()
        };
        if !print(&line) {
            return GONE.into();
        }
    }
}
