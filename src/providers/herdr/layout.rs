//! `report_layout`: the live layout of the whole herdr server, from one
//! `session.snapshot`.
//!
//! - One layout area per tab of every workspace, its id the tab's, such
//!   as `w1:t2`: a herdr tab is a layout area. Foreign panes are in it
//!   too.
//! - Each pane's rect is herdr's, which takes in its frame, as fractions
//!   of its tab's area.
//! - Insets are what an alternate-screen program gets, as every Neovim
//!   pane is one: with herdr's default borders, a frame of one cell all
//!   round in a tab with a split, and none for a lone pane. On the
//!   primary screen herdr keeps a column more on the right for its
//!   scrollbar.
//! - A zoomed tab shows its zoomed pane, its focused one, alone, filling
//!   its area, framed as it is when the tab has a split; herdr gives the
//!   panes it hides their unzoomed rects, which are reported in an area of
//!   their own, `<tab id>~hidden`. The zoom follows focus: focus moved
//!   within a zoomed tab, with herdr's keys or its API, leaves it zoomed
//!   on the pane focused.
//! - `focus` is the server's focused pane: focus is one per server.

use serde_json::{Value, json};

use super::client::{Herdr, UNREADABLE, text};
use crate::providers::builtin::Given;

/// What `report_layout` has, of its 1 s.
const LAYOUT_TIME: std::time::Duration = std::time::Duration::from_millis(900);

/// The live layout, as one line of JSON, or why there's none.
pub(super) fn report_layout(given: &Given) -> Result<String, String> {
    let herdr = Herdr::of(given, LAYOUT_TIME)?;
    let snapshot = herdr.call("session.snapshot", json!({}))?;
    Ok(layout(&snapshot["snapshot"])?.to_string())
}

/// The report of herdr's `snapshot`.
fn layout(snapshot: &Value) -> Result<Value, String> {
    let layouts = snapshot["layouts"].as_array().ok_or(UNREADABLE)?;
    let mut areas = Vec::new();
    for l in layouts {
        areas.extend(areas_of(l)?);
    }
    let mut report = json!({ "areas": areas });
    if let Some(focus) = snapshot["focused_pane_id"].as_str() {
        report["focus"] = focus.into();
    }
    Ok(report)
}

/// The layout areas of one tab's `layout`: the tab's; and in a zoomed tab
/// with others hidden, theirs, `<tab id>~hidden`, where they were.
fn areas_of(layout: &Value) -> Result<Vec<Value>, String> {
    let id = text(layout, "tab_id")?;
    let [ax, ay, aw, ah] = rect(&layout["area"])?;
    if aw <= 0.0 || ah <= 0.0 {
        return Err(format!("herdr tab {id} has no room"));
    }
    let panes = layout["panes"].as_array().ok_or(UNREADABLE)?;
    let framed = panes.len() > 1;
    let terminal = |p: &Value, rect: [f64; 4]| -> Result<Value, String> {
        let mut terminal = json!({ "terminal": text(p, "pane_id")?, "rect": rect });
        if framed {
            terminal["inset"] = json!([1, 1, 1, 1]);
        }
        Ok(terminal)
    };
    let where_it_is = |p: &Value| -> Result<Value, String> {
        let [x, y, w, h] = rect(&p["rect"])?;
        terminal(p, [(x - ax) / aw, (y - ay) / ah, w / aw, h / ah])
    };
    // herdr gives a zoomed tab's panes their unzoomed rects: the zoomed
    // one, its focused pane, takes the whole area, keeping its frame
    if layout["zoomed"] == true {
        let zoomed = layout["focused_pane_id"].as_str().ok_or(UNREADABLE)?;
        let (shown, hidden): (Vec<&Value>, Vec<&Value>) =
            panes.iter().partition(|p| p["pane_id"] == zoomed);
        let [shown] = shown[..] else {
            return Err(UNREADABLE.into());
        };
        let mut areas = vec![json!({
            "id": id,
            "terminals": [terminal(shown, [0.0, 0.0, 1.0, 1.0])?],
        })];
        if !hidden.is_empty() {
            let hidden = hidden
                .into_iter()
                .map(where_it_is)
                .collect::<Result<Vec<_>, _>>()?;
            areas.push(json!({ "id": format!("{id}~hidden"), "terminals": hidden }));
        }
        return Ok(areas);
    }
    let terminals = panes
        .iter()
        .map(where_it_is)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(vec![json!({ "id": id, "terminals": terminals })])
}

/// A herdr rect, `{x, y, width, height}` in cells.
fn rect(r: &Value) -> Result<[f64; 4], String> {
    let cell = |k: &str| r[k].as_f64().ok_or_else(|| String::from(UNREADABLE));
    Ok([cell("x")?, cell("y")?, cell("width")?, cell("height")?])
}
