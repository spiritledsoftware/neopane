//! Sizes in the Herdr app are weights (ADR 0020): a node of the core's doc
//! has a `size`, `{weight}` relative to its siblings, `{px}`, or none,
//! counted as weight 1; `herdr-app do layout.resize {id, weight}` sets
//! it. Weights share the panes' outer extent, chrome included, which the
//! core's cols and rows leave out.
//!
//! - `resize`, in `report_layout`'s model (`layout.rs`): a pane's outer
//!   extent is its share of its tab, from the weights, times the tab's,
//!   and its content that less the chrome. The doc's lowest split holding
//!   `TERMINAL`'s pane and `ORIGIN`'s, which must be split along
//!   `DIRECTION`, gets weights on the pair of its children holding each
//!   that give the terminal's part `SIZE` cells and the chrome of each
//!   pane along it, out of the pair's outer extent: its share of the tab
//!   times the tab's extent, which [`measure_window`] tells from the shown
//!   tab's cells, as every tab of the window has the same room, and with
//!   the chrome as `report_layout` takes it. So `ORIGIN`'s part comes
//!   short of Neovim's by about a chrome per pane along it, as herdr's
//!   frame does. The pair's ratio is set: in a split of two, by one
//!   `layout.resize` of the terminal's part against the other's; in one
//!   of three or more, by one of each, keeping their sum, so the other
//!   children keep their room, unless the second fails after the first
//!   is set. A part sized in pixels, or a node sized in pixels in a split
//!   along the axis over the pair, exits 1, resizing nothing: the pair's
//!   share can't be told. A zoomed pane of the shown tab, as the app's
//!   `view.json` says, fills it, so it alone measures the window.
//! - `open_beside`, after its split ([`share_by`]): the new pane gets
//!   `RATIO` of the weight it and the origin's pane have, chrome ignored.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::core::Core;
use super::doc::pane_of;
use super::layout::{measure_window, weight};
use super::window::Window;
use super::{Failure, act, methods, needs, refused, window_of};
use crate::config::Capability;
use crate::providers::builtin::Given;

/// What `resize` has, of its 2 s.
const RESIZE_TIME: Duration = Duration::from_millis(1500);

/// The places a weight keeps: the app reads it as an f32.
const WEIGHT_SCALE: f64 = 1e6;

/// `resize`: sets the weights that give `TERMINAL` `SIZE` cells beside
/// `ORIGIN`.
pub(super) fn resize(given: &Given) -> Result<(), Failure> {
    resize_within(given, RESIZE_TIME)
}

/// `resize`, its requests having `time`.
fn resize_within(given: &Given, time: Duration) -> Result<(), Failure> {
    let terminal = given.text("terminal")?;
    let origin = given.text("origin")?;
    let axis = Axis::of(given)?;
    let size = given.cells("size")?;
    if terminal == origin {
        return Err(Failure::Failed(format!(
            "TERMINAL and ORIGIN are both {terminal}"
        )));
    }
    // found first: no herdr-app costs no request of the core
    let window = window_of(given)?;
    let mut core = Core::of(given, time)?;
    needs(&core, methods(Capability::Resize), || Ok(window.clone()))?;

    let doc = core.doc()?;
    let pair = Pair::of(&doc, &terminal, &origin)?;
    if pair.split["type"] != axis.kind() {
        return Err(Failure::Failed(format!(
            "{terminal} and {origin} aren't {}",
            axis.way()
        )));
    }
    // sized in pixels: nothing to ask the core or the window for
    let tab_share = pair.share_of_tab(axis)?;
    let status = window
        .status(core.due())
        .map_err(|ran| match refused(ran, &core, &window) {
            Failure::Failed(why) => {
                Failure::Failed(format!("can't measure the Herdr app window: {why}"))
            }
            lacking => lacking,
        })?;
    let shown = status["tab"]
        .as_str()
        .ok_or_else(|| "herdr-app status names no tab shown".to_string())?;
    let zoomed = zoomed(given, shown)?;
    let listed = core.list()?;
    let measure = measure_window(&doc, &listed, &status, zoomed.as_deref())?;
    let extent = measure.extent[axis.index()].ok_or_else(|| {
        "the shown Herdr app tab has no cells to measure the window by".to_string()
    })?;
    let chrome = f64::from(measure.chrome[axis.index()]);
    let share = pair
        .fit(axis, extent * tab_share, chrome, size)
        .ok_or_else(|| format!("{terminal} and {origin} have no room to share"))?;
    for (id, weight) in pair.settings(share)? {
        act(
            &window,
            &core,
            "layout.resize",
            &json!({ "id": id, "weight": weight }),
        )?;
    }
    Ok(())
}

/// The pane tab `tab` is zoomed on, as the app's `view.json` under its
/// home says, `tabs.<tab>.zoomed`; None where it isn't, or the app has
/// written no `view.json`; or why it can't be read.
fn zoomed(given: &Given, tab: &str) -> Result<Option<String>, String> {
    let home = match given.env("HERDR_APP_HOME").filter(|h| !h.is_empty()) {
        Some(home) => PathBuf::from(OsStr::from_bytes(&home)),
        None => {
            let home = given.env("HOME").unwrap_or_default();
            PathBuf::from(OsStr::from_bytes(&home)).join(".config/herdr-app")
        }
    };
    let file = home.join("view.json");
    let text = match std::fs::read(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("can't read {}: {e}", file.display())),
    };
    let view: Value =
        serde_json::from_slice(&text).map_err(|e| format!("can't read {}: {e}", file.display()))?;
    Ok(view["tabs"][tab]["zoomed"]
        .as_str()
        .filter(|p| !p.is_empty())
        .map(String::from))
}

/// Gives terminal `terminal`'s pane `share` of the weight it and
/// `origin`'s have together, as `doc` shows them, by `layout.resize` before
/// `due`; or why not.
pub(super) fn share_by(
    window: &Window,
    doc: &Value,
    terminal: &str,
    origin: &str,
    share: f64,
    due: Instant,
) -> Result<(), String> {
    let pair = Pair::of(doc, terminal, origin)?;
    for (id, weight) in pair.settings(share)? {
        let args = json!({ "id": id, "weight": weight });
        window.act("layout.resize", &args, due)?;
    }
    Ok(())
}

/// The way a split lays out its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    /// Side by side, a `row`: sized in cols.
    Row,
    /// Stacked, a `column`: sized in rows.
    Column,
}

impl Axis {
    /// `DIRECTION`'s: left and right are side by side.
    fn of(given: &Given) -> Result<Axis, String> {
        let direction = given.var("direction").unwrap_or_default();
        match direction.as_slice() {
            b"left" | b"right" => Ok(Axis::Row),
            b"up" | b"down" => Ok(Axis::Column),
            other => Err(format!(
                "DIRECTION {:?} isn't left, right, up or down",
                String::from_utf8_lossy(other)
            )),
        }
    }

    /// The doc's `type` of a split along it.
    fn kind(self) -> &'static str {
        match self {
            Axis::Row => "row",
            Axis::Column => "column",
        }
    }

    fn way(self) -> &'static str {
        match self {
            Axis::Row => "side by side",
            Axis::Column => "stacked",
        }
    }

    /// Its place in a `[cols, rows]`.
    fn index(self) -> usize {
        match self {
            Axis::Row => 0,
            Axis::Column => 1,
        }
    }
}

/// Node `node`'s weight, as `report_layout` reads it; or why it has
/// none: it is sized in pixels, or its size can't be read.
fn weight_of(node: &Value) -> Result<f64, String> {
    let id = node["id"].as_str().unwrap_or("?");
    match weight(&node["size"]) {
        Ok(Some(w)) => Ok(w),
        Ok(None) => Err(format!("Herdr app node {id} is sized in pixels")),
        Err(why) => Err(format!("Herdr app node {id} has {why}")),
    }
}

/// The lowest split of the doc holding two panes, and its children
/// holding each: the terminal's part and the origin's.
struct Pair<'d> {
    /// The nodes from its tab's root down to the split, both included.
    path: Vec<&'d Value>,
    split: &'d Value,
    part: &'d Value,
    other: &'d Value,
}

impl<'d> Pair<'d> {
    /// The pair of terminal `terminal` and terminal `origin` in `doc`, each
    /// shown in one block of one tab; or why not.
    fn of(doc: &'d Value, terminal: &str, origin: &str) -> Result<Pair<'d>, String> {
        let pane = pane_of(doc, terminal)?;
        let origin_pane = pane_of(doc, origin)?;
        let tabs = doc["spaces"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|space| space["tabs"].as_array().into_iter().flatten());
        for tab in tabs {
            let (Some(to_pane), Some(to_origin)) = (
                path_to(&tab["root"], &pane),
                path_to(&tab["root"], &origin_pane),
            ) else {
                continue;
            };
            let depth = to_pane
                .iter()
                .zip(&to_origin)
                .take_while(|(a, b)| std::ptr::eq(**a, **b))
                .count();
            let (Some(part), Some(other)) = (to_pane.get(depth), to_origin.get(depth)) else {
                return Err(format!("{terminal} and {origin} share a Herdr app pane"));
            };
            return Ok(Pair {
                path: to_pane[..depth].to_vec(),
                split: to_pane[depth - 1],
                part,
                other,
            });
        }
        Err(format!(
            "{terminal} and {origin} aren't in one Herdr app tab"
        ))
    }

    /// The weights of its part and the other, or why they have none.
    fn weights(&self) -> Result<(f64, f64), String> {
        Ok((weight_of(self.part)?, weight_of(self.other)?))
    }

    /// Its outer share of its tab along `axis`, by the weights of every
    /// split along it over the pair, the pair's split too; or why it
    /// can't be told: a node sized in pixels among them, whose room their
    /// weights don't share.
    fn share_of_tab(&self, axis: Axis) -> Result<f64, String> {
        let (part, other) = self.weights()?;
        let mut share = 1.0;
        let held = self.path.iter().skip(1).copied().chain([self.part]);
        for (node, child) in self.path.iter().zip(held) {
            if node["type"] != axis.kind() {
                continue;
            }
            let mut total = 0.0;
            for c in node["children"].as_array().into_iter().flatten() {
                total += weight_of(c)?;
            }
            let held = if std::ptr::eq(*node, self.split) {
                part + other
            } else {
                weight_of(child)?
            };
            share *= held / total;
        }
        Ok(share)
    }

    /// The share of the pair's weight its part takes to have `size` cells
    /// and `chrome` for each pane along `axis`, out of the pair's `outer`
    /// extent, held to leave each part its chrome and a cell; None if
    /// there's no room for that.
    fn fit(&self, axis: Axis, outer: f64, chrome: f64, size: u32) -> Option<f64> {
        let chrome = |node| chrome * panes_along(node, axis) as f64;
        let (part_chrome, other_chrome) = (chrome(self.part), chrome(self.other));
        let (least, most) = (part_chrome + 1.0, outer - other_chrome - 1.0);
        if least > most || most.is_nan() {
            return None;
        }
        let wanted = f64::from(size) + part_chrome;
        Some(wanted.clamp(least, most) / outer)
    }

    /// The `layout.resize`s that give its part `share` of the weight it
    /// and the other have, each node's id and weight; none for a weight
    /// already so. Their ratio is what's set: in a split of two, by the
    /// part's weight alone; in one of more, by both, keeping their sum so
    /// the other children keep their room, once both are set: the part's
    /// first, so if the other's then fails, the sum isn't kept. `share`
    /// must be strictly between 0 and 1.
    fn settings(&self, share: f64) -> Result<Vec<(String, f64)>, String> {
        if !(share > 0.0 && share < 1.0) {
            return Err(format!("a share of {share} isn't between 0 and 1"));
        }
        let (part, other) = self.weights()?;
        let children = self.split["children"].as_array().map_or(0, Vec::len);
        let wanted = if children == 2 {
            // only the ratio counts: the part against the other
            vec![(self.part, part, other * share / (1.0 - share))]
        } else {
            let sum = part + other;
            vec![
                (self.part, part, sum * share),
                (self.other, other, sum * (1.0 - share)),
            ]
        };
        Ok(wanted
            .into_iter()
            .map(|(node, now, weight)| {
                let weight =
                    ((weight * WEIGHT_SCALE).round() / WEIGHT_SCALE).max(1.0 / WEIGHT_SCALE);
                (node, now, weight)
            })
            .filter(|(_, now, weight)| (now - weight).abs() >= 0.5 / WEIGHT_SCALE)
            .map(|(node, _, weight)| (node["id"].as_str().unwrap_or_default().to_string(), weight))
            .collect())
    }
}

/// The nodes from `node` down to block `pane`, both included, if it's
/// under `node`.
fn path_to<'d>(node: &'d Value, pane: &str) -> Option<Vec<&'d Value>> {
    if node["type"] == "block" {
        return (node["id"] == pane).then(|| vec![node]);
    }
    for child in node["children"].as_array().into_iter().flatten() {
        if let Some(mut path) = path_to(child, pane) {
            path.insert(0, node);
            return Some(path);
        }
    }
    None
}

/// The panes along `axis` in `node`, each with its chrome: one for a
/// pane, a split's sum along it, else its most of a child.
fn panes_along(node: &Value, axis: Axis) -> usize {
    let children = node["children"].as_array().into_iter().flatten();
    let counts = children.map(|c| panes_along(c, axis));
    let n = if node["type"] == axis.kind() {
        counts.sum()
    } else {
        counts.max().unwrap_or(0)
    };
    n.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: &str, terminal: &str, size: Value) -> Value {
        json!({"type": "block", "id": id, "content": {"terminal": terminal}, "size": size})
    }

    /// `[t1@0.5 | (t2 / t3)@0.5]`.
    fn nested_doc() -> Value {
        json!({"spaces": [{"tabs": [{"id": "tb1", "root": {
            "type": "row", "id": "tb1", "children": [
                block("p1", "t1", json!({"weight": 0.5})),
                {"type": "column", "id": "s1", "size": {"weight": 0.5}, "children": [
                    block("p2", "t2", Value::Null),
                    block("p3", "t3", Value::Null),
                ]},
            ],
        }}]}]})
    }

    /// `[t4@0.5 | t5@0.25 | (t6 / t7@0.5 / [t8 | t9]@0.5)@0.25]`.
    fn shapes_doc() -> Value {
        json!({"spaces": [{"tabs": [{"id": "tb2", "root": {
            "type": "row", "id": "tb2", "children": [
                block("p4", "t4", json!({"weight": 0.5})),
                block("p5", "t5", json!({"weight": 0.25})),
                {"type": "column", "id": "s6", "size": {"weight": 0.25}, "children": [
                    block("p6", "t6", Value::Null),
                    block("p7", "t7", json!({"weight": 0.5})),
                    {"type": "row", "id": "s8", "size": {"weight": 0.5}, "children": [
                        block("p8", "t8", Value::Null),
                        block("p9", "t9", Value::Null),
                    ]},
                ]},
            ],
        }}]}]})
    }

    #[test]
    fn in_a_split_of_two_the_terminals_part_alone_gets_its_cells_and_chrome() {
        let doc = nested_doc();
        // t1 and the column share the tab's 88 columns; 30 cells and 5 of
        // chrome are 35 of them, so t1's weight is the column's 0.5 * 35 / 53
        let pair = Pair::of(&doc, "t1", "t2").unwrap();
        assert_eq!(pair.share_of_tab(Axis::Row), Ok(1.0));
        let share = pair.fit(Axis::Row, 88.0, 5.0, 30).unwrap();
        assert_eq!(pair.settings(share), Ok(vec![("p1".into(), 0.330189)]));

        // t3 below t2, neither sized (weight 1), 56 rows, chrome 4:
        // clamped past room leaves t2 its chrome + 1 cell; exact match is a no-op
        let col = Pair::of(&doc, "t3", "t2").unwrap();
        assert_eq!(col.share_of_tab(Axis::Column), Ok(1.0));
        let clamped = col.fit(Axis::Column, 56.0, 4.0, 500).unwrap();
        assert_eq!(col.settings(clamped), Ok(vec![("p3".into(), 10.2)]));
        let half = col.fit(Axis::Column, 56.0, 4.0, 24).unwrap();
        assert_eq!(col.settings(half), Ok(vec![]));
        assert_eq!(col.fit(Axis::Column, 9.0, 4.0, 3), None);
    }

    #[test]
    fn a_part_of_several_panes_along_has_the_chrome_of_each() {
        // t6's column right of t4 in a 3-child row: [t8 | t9] puts two panes
        // along it, so 20 cells want 30 of the pair's 66, keeping their 0.75 sum
        let doc = shapes_doc();
        let pair = Pair::of(&doc, "t6", "t4").unwrap();
        let tab_share = pair.share_of_tab(Axis::Row).unwrap();
        assert_eq!(tab_share, 0.75);
        let share = pair.fit(Axis::Row, 88.0 * tab_share, 5.0, 20).unwrap();
        assert_eq!(
            pair.settings(share),
            Ok(vec![("s6".into(), 0.340909), ("p4".into(), 0.409091)])
        );
    }

    #[test]
    fn a_node_sized_in_pixels_across_the_axis_over_the_pair_is_no_matter() {
        // p5 in pixels beside s6: t6 and t7 stacked in s6 still know their
        // share of the tab's height, while t9 and t8 along the row cannot
        let mut doc = shapes_doc();
        doc["spaces"][0]["tabs"][0]["root"]["children"][1]["size"] = json!({"px": 300});
        let stacked = Pair::of(&doc, "t6", "t7").unwrap();
        let tab_share = stacked.share_of_tab(Axis::Column).unwrap();
        assert_eq!(tab_share, 0.75);
        let share = stacked
            .fit(Axis::Column, 56.0 * tab_share, 4.0, 20)
            .unwrap();
        assert_eq!(
            stacked.settings(share),
            Ok(vec![("p6".into(), 0.857143), ("p7".into(), 0.642857)])
        );

        let across = Pair::of(&doc, "t9", "t8").unwrap();
        assert_eq!(
            across.share_of_tab(Axis::Row),
            Err("Herdr app node p5 is sized in pixels".into())
        );
    }
}
