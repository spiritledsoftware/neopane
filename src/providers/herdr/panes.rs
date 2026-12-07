//! Opening and closing panes (ADR 0017). herdr's `pane.split` runs no
//! command, so `open_beside` makes the terminal where one can run an
//! argv, a new tab, and moves it:
//!
//! 1. A zoomed origin tab is refused: herdr refuses a move into one.
//! 2. `layout.apply` makes a tab (`focus:false`) in the origin's
//!    workspace, its one pane running the attach command, with no shell,
//!    labelled with the pane title (`TITLE`).
//! 3. [`put_beside`] moves that pane beside the origin, which empties and
//!    closes its tab, swaps the two for left or up, and lays the tab out
//!    again, as herdr resizes no pty on a move. `place_beside` puts a pane
//!    beside its origin the same way.
//!
//! Any failure after the tab is made closes its pane, with a deadline of
//! its own, so a step that ran out of time still cleans up. A
//! `layout.apply` with no answer, as when it ran out of time, may have made
//! its tab all the same: the tab with its label is closed, if herdr has it
//! by then. The pane keeps its id through the move, within its workspace:
//! that is what it prints.

use std::time::Duration;

use serde_json::{Value, json};

use super::client::{Herdr, UNREADABLE, text};
use super::splits::Axis;
use crate::providers::builtin::Given;

/// What `open_beside` has, of its 5 s, for opening.
const OPEN_TIME: Duration = Duration::from_millis(4000);
/// What it has after a failure, for closing what it made.
const CLEANUP_TIME: Duration = Duration::from_millis(500);
/// How long after laying the tab out `open_beside` lays it out again.
const SETTLE: Duration = Duration::from_millis(100);
/// What `close` has, of its 2 s.
const CLOSE_TIME: Duration = Duration::from_millis(1500);

/// The new pane's id, or why there's none.
pub(super) fn open_beside(given: &Given) -> Result<String, String> {
    open_beside_within(given, OPEN_TIME, CLEANUP_TIME)
}

/// `open_beside`, its requests having `time`, and a cleanup after a
/// failure `cleanup` more.
fn open_beside_within(given: &Given, time: Duration, cleanup: Duration) -> Result<String, String> {
    let origin = given.text("origin")?;
    let side = Side::of(given)?;
    let ratio = ratio(given)?;
    let words = given.attach_strings("herdr")?;
    let label = given
        .var("title")
        .filter(|t| !t.is_empty())
        .and_then(|t| String::from_utf8(t).ok());
    let herdr = Herdr::of(given, time)?;

    let snapshot = herdr.call("session.snapshot", json!({}))?;
    let snapshot = &snapshot["snapshot"];
    let layout = tab_of(snapshot, &origin)?;
    let tab = text(layout, "tab_id")?.to_string();
    if layout["zoomed"] == true {
        return Err(format!("herdr tab {tab} is zoomed"));
    }
    let workspace = text(layout, "workspace_id")?;
    let focused = snapshot["focused_pane_id"].as_str();
    let mut apply = json!({
        "workspace_id": workspace,
        "focus": false,
        "root": { "type": "pane", "command": words },
    });
    if let Some(label) = &label {
        apply["tab_label"] = label.as_str().into();
    }
    // with herdr's own error, nothing was made; with no answer, or one
    // that can't be read, its tab may have been
    let made = match herdr.call("layout.apply", apply) {
        Ok(applied) => text(&applied["layout"]["root"], "pane_id").map(String::from),
        Err(refused) if refused.code.is_some() => return Err(refused.why),
        Err(refused) => Err(refused.why),
    };
    let made = made.inspect_err(|_| {
        if let Some(label) = &label {
            close_labelled(&herdr.again(cleanup), label);
        }
    })?;
    let beside = Beside {
        capability: "open_beside",
        origin: &origin,
        tab: &tab,
        side,
        ratio,
        focused,
    };
    put_beside(&herdr, &made, &beside).inspect_err(|_| {
        // in its tab, or wherever it is
        let closed = herdr
            .again(cleanup)
            .call("pane.close", json!({ "pane_id": made }));
        if let Err(e) = closed {
            eprintln!("herdr open_beside: can't close pane {made}: {}", e.why);
        }
    })
}

/// Where [`put_beside`] puts a pane.
pub(super) struct Beside<'a> {
    /// The capability putting it, for stderr.
    pub capability: &'static str,
    pub origin: &'a str,
    /// The origin's tab.
    pub tab: &'a str,
    pub side: Side,
    /// The pane's share of the origin's room, `RATIO`.
    pub ratio: f64,
    /// The server's focused pane before, which keeps the focus.
    pub focused: Option<&'a str>,
}

/// Moves `pane`, in a tab other than the origin's, beside the origin, and
/// lays the origin's tab out again: its id there, or why not.
///
/// herdr puts it only right of or below the origin, its `ratio` the first
/// pane's share; for left or up, `pane.swap` swaps the two. The server's
/// focus stays on the pane it was on: the move focuses the pane only if
/// it had the focus, and a swap focuses its source, the pane if it has the
/// focus, else the origin, the focus then being put back if it is
/// elsewhere, as read just before the swap: the user may have moved it
/// since `focused` was read. Last, the tab's root split is set to the
/// ratio it has: herdr resizes no pty on a move, and laying the tab out
/// again resizes every one. It is set again 100 ms later: a terminal that
/// went to the alternate screen before a client drew it in its new place
/// is otherwise left a column short, herdr keeping its scrollbar's column,
/// until the next layout.
pub(super) fn put_beside(herdr: &Herdr, pane: &str, at: &Beside) -> Result<String, String> {
    let Beside {
        capability,
        origin,
        tab,
        side,
        ratio,
        focused,
    } = *at;
    // herdr's ratio is the first pane's share: the origin's, or after a
    // swap, the moved one's
    let first = if side.before { ratio } else { 1.0 - ratio };
    let first = first.clamp(0.1, 0.9);
    let had_focus = focused == Some(pane);
    let destination = json!({
        "type": "tab",
        "tab_id": tab,
        "target_pane_id": origin,
        "split": side.axis.herdr(),
        "ratio": first,
    });
    let moved = move_pane(herdr, pane, destination, had_focus, |reason| match reason {
        "zoomed_tab" => format!("herdr tab {tab} is zoomed"),
        reason => format!("herdr didn't move pane {pane} beside {origin}: {reason}"),
    })?;
    let pane = text(&moved["pane"], "pane_id")?.to_string();
    let mut laid_out = moved["target_layout"].clone();
    if side.before {
        // where the focus is now: the user may have moved it since
        let now = herdr.call("session.snapshot", json!({})).ok();
        let now = now
            .as_ref()
            .and_then(|s| s["snapshot"]["focused_pane_id"].as_str());
        let focused = now.or(focused);
        let (source, target) = if focused == Some(pane.as_str()) {
            (pane.as_str(), origin)
        } else {
            (origin, pane.as_str())
        };
        let swapped = herdr.call(
            "pane.swap",
            json!({ "source_pane_id": source, "target_pane_id": target }),
        )?;
        laid_out = swapped["swap"]["layout"].clone();
        if let Some(focused) = focused.filter(|f| *f != source)
            && let Err(e) = herdr.call("pane.focus", json!({ "pane_id": focused }))
        {
            eprintln!("herdr {capability}: can't focus {focused} again: {}", e.why);
        }
    }
    let root = root_ratio(&laid_out).ok_or(UNREADABLE)?;
    let lay_out = || {
        herdr.call(
            "layout.set_split_ratio",
            json!({ "tab_id": tab, "path": [], "ratio": root }),
        )
    };
    lay_out()?;
    // a terminal that went to the alternate screen before a client drew
    // it in its new place keeps the scrollbar's column until the tab is
    // laid out again, once drawn
    std::thread::sleep(SETTLE);
    if let Err(e) = lay_out() {
        eprintln!(
            "herdr {capability}: can't lay tab {tab} out again: {}",
            e.why
        );
    }
    Ok(pane)
}

/// Moves `pane` to `destination`, a `pane.move` destination, focusing it
/// if `focus`: herdr's `move_result`, or why it didn't move, `refused`
/// saying why for herdr's reason.
pub(super) fn move_pane(
    herdr: &Herdr,
    pane: &str,
    destination: Value,
    focus: bool,
    refused: impl FnOnce(&str) -> String,
) -> Result<Value, String> {
    let moved = herdr.call(
        "pane.move",
        json!({ "pane_id": pane, "focus": focus, "destination": destination }),
    )?;
    let moved = &moved["move_result"];
    if moved["changed"] != true {
        return Err(moved["reason"]
            .as_str()
            .map_or_else(|| UNREADABLE.into(), refused));
    }
    Ok(moved.clone())
}

/// Closes the tab labelled `label`, which a `layout.apply` with no answer
/// may have made. One herdr makes only later closes itself: the daemon
/// gives up a pane whose open failed, and refuses its attach.
fn close_labelled(herdr: &Herdr, label: &str) {
    let closed = herdr
        .call("session.snapshot", json!({}))
        .and_then(|snapshot| {
            let tab = snapshot["snapshot"]["tabs"]
                .as_array()
                .and_then(|tabs| tabs.iter().find(|t| t["label"] == label))
                .and_then(|t| t["tab_id"].as_str());
            match tab {
                Some(tab) => herdr.call("tab.close", json!({ "tab_id": tab })).map(Some),
                None => Ok(None),
            }
        });
    if let Err(e) = closed {
        eprintln!(
            "herdr open_beside: can't close the tab labelled {label}: {}",
            e.why
        );
    }
}

/// The layout, in `snapshot`, of the tab holding pane `pane`, or why
/// there's none.
pub(super) fn tab_of<'a>(snapshot: &'a Value, pane: &str) -> Result<&'a Value, String> {
    let layouts = snapshot["layouts"].as_array().ok_or(UNREADABLE)?;
    layouts
        .iter()
        .find(|l| {
            l["panes"]
                .as_array()
                .is_some_and(|ps| ps.iter().any(|p| p["pane_id"] == pane))
        })
        .ok_or_else(|| format!("herdr has no pane {pane}"))
}

/// The ratio of the root split of a tab's `layout`: the split whose rect
/// is the whole area. None if it has none.
fn root_ratio(layout: &Value) -> Option<f64> {
    let area = &layout["area"];
    layout["splits"]
        .as_array()?
        .iter()
        .find(|s| s["rect"] == *area)?["ratio"]
        .as_f64()
}

/// Kills the pane, or says why it's still there.
pub(super) fn close(given: &Given) -> Result<(), String> {
    let pane = given.text("terminal")?;
    let herdr = Herdr::of(given, CLOSE_TIME)?;
    match herdr.call("pane.close", json!({ "pane_id": pane })) {
        Ok(_) => Ok(()),
        Err(refused) if refused.code.as_deref() == Some("pane_not_found") => Ok(()),
        Err(refused) => Err(refused.why),
    }
}

/// The side of its origin a terminal goes or is on, from `DIRECTION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Side {
    /// Along which herdr splits them: herdr puts a pane only right of or
    /// below another.
    pub axis: Axis,
    /// Left of or above the origin.
    pub before: bool,
}

impl Side {
    pub(super) fn of(given: &Given) -> Result<Side, String> {
        let direction = given.var("direction").unwrap_or_default();
        let (axis, before) = match direction.as_slice() {
            b"left" => (Axis::SideBySide, true),
            b"right" => (Axis::SideBySide, false),
            b"up" => (Axis::Stacked, true),
            b"down" => (Axis::Stacked, false),
            other => {
                return Err(format!(
                    "DIRECTION {:?} isn't left, right, up or down",
                    String::from_utf8_lossy(other)
                ));
            }
        };
        Ok(Side { axis, before })
    }
}

/// `RATIO`, the terminal's share, between 0 and 1; 0.5 if unset.
pub(super) fn ratio(given: &Given) -> Result<f64, String> {
    Ok(given.ratio()?.unwrap_or(0.5))
}
