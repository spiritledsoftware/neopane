//! `report_layout`, as `docs/capabilities.md`'s Herdr app section gives
//! it: the core's doc and `terminal.list`, then `herdr-app status`.
//!
//! - [`tabs_of`] walks the doc: each tab's panes, at the rects their
//!   weights give them, as fractions of the tab. A pane under a node sized
//!   in pixels is marked so, and the panes beside such a node, which
//!   share a room it takes part of, approximate.
//! - [`layout`] makes the report: an area per tab, each pane inset by
//!   [`chrome`]; a terminal it can't place, under a pixel-sized node or in
//!   two blocks, in an area of its own; `focus` from `status`.
//! - [`chrome`] is the pane chrome in cells: the measured, scaled to the
//!   window's font size, unless the shown tab's cells, by [`solve`], tell
//!   another more than a cell away. The area, cells and inset over share,
//!   is then the same from every pane of a tab within rounding: the app
//!   gives each pane whole cells, about 1 ÷ its share cells off.
//! - [`measure_window`] gives `resize` the same chrome, and a tab's
//!   extent, which the shown tab's cells tell for every tab of the window.
//!
//! The chrome scales by the window's font size only; its zoom and UI font
//! size are left to the solve.
//!
//! There are no `events`, so the report is how the daemon learns a focus
//! move made with the app's keys. That rests on a question still
//! unchecked: whether a mouse click between panes sends focus reports.

use std::time::Duration;

use serde_json::{Value, json};

use super::core::{Core, Terminal, UNREADABLE};
use super::doc::panes_of;
use super::window::Window;
use super::{Failure, methods, needs};
use crate::config::Capability;
use crate::providers::builtin::Given;

/// What `report_layout` has, of its 1 s.
const LAYOUT_TIME: Duration = Duration::from_millis(900);

/// The live layout, as one line of JSON, or why there's none; its
/// warnings on stderr.
pub(super) fn report_layout(given: &Given) -> Result<String, Failure> {
    let (report, warnings) = report_layout_within(given, LAYOUT_TIME)?;
    for warning in warnings {
        eprintln!("herdr-app report_layout: {warning}");
    }
    Ok(report)
}

/// `report_layout`, its requests and `herdr-app status` having `time`:
/// the report, and its warnings. Without a window to ask, the report has
/// no focus, which a warning says.
fn report_layout_within(given: &Given, time: Duration) -> Result<(String, Vec<String>), Failure> {
    let mut core = Core::of(given, time)?;
    let window = Window::of(given);
    needs(&core, methods(Capability::ReportLayout), || window.clone())?;
    let doc = core.doc().map_err(String::from)?;
    let listed = core.list().map_err(String::from)?;
    let mut warnings = Vec::new();
    let status = window
        .and_then(|w| w.status(core.due()).map_err(String::from))
        .map_err(|why| warnings.push(format!("no focus: {why}")))
        .ok();
    let (report, more) = layout(&doc, &listed, status.as_ref())?;
    warnings.extend(more);
    Ok((report.to_string(), warnings))
}

/// A pane's chrome at [`MEASURED_FONT`], in columns and rows (SPI-1214),
/// at the window's zoom 1. It is fixed in pixels, so it is scaled by the
/// window's `font_size` alone: its `zoom` and `ui_font_size` aren't
/// accounted for, which the solve, from the shown tab's cells, covers.
const MEASURED_CHROME: [f64; 2] = [5.0, 4.0];

/// The font size the chrome was measured at.
const MEASURED_FONT: f64 = 14.0;

/// The font sizes taken as the window's: outside them, `status` is taken
/// to be wrong, and the measured font size is used.
const FONTS: std::ops::RangeInclusive<f64> = 4.0..=200.0;

/// How much the shown tab's shares along an axis must differ, the
/// largest less the smallest, for its cells to tell the chrome. The app
/// gives each pane whole cells, so a cell of rounding in one pane moves
/// the solve by its share over the spread: about half a cell for shares
/// of 1 and 0.5, as much as 2.5 cells at this least spread (0.625 and
/// 0.375).
const SPREAD: f64 = 0.25;

/// How far, in cells, a solve must be from the measured chrome to be
/// taken instead: closer, it is taken for the cells' rounding, which at
/// the spreads common in a tab, halves and quarters, moves it about a
/// cell; it can move it more where shares differ by little ([`SPREAD`]).
/// Compared with [`NOISE`] to spare.
const TRUSTED: f64 = 1.0;

/// A float's noise in a solve: a fit whose exact answer is a whole cell
/// may come out a hair either side of it.
const NOISE: f64 = 1e-6;

/// A pane of a tab, where its weights put it.
#[derive(Clone, Copy)]
struct Pane<'a> {
    id: &'a str,
    /// The hc terminal it shows; None for a mod.
    terminal: Option<&'a str>,
    /// x, y, w, h, as fractions of its tab.
    rect: [f64; 4],
    /// Under a node sized in pixels: its rect can't be told.
    px: bool,
    /// Under a split that has a node sized in pixels, which takes room its
    /// weights don't share: its rect is approximate.
    approx: bool,
}

impl Pane<'_> {
    /// Its id in the report: its terminal's, else its own.
    fn reported(&self) -> &str {
        self.terminal.unwrap_or(self.id)
    }
}

/// A tab of the doc, and its panes.
struct Tab<'a> {
    id: &'a str,
    panes: Vec<Pane<'a>>,
}

/// The report `report_layout` prints, from the core's `doc`, its
/// terminals `listed`, and the window's `status`, if it answered; and its
/// warnings. A tab it can't read is left out, which a warning says.
pub(super) fn layout(
    doc: &Value,
    listed: &[Terminal],
    status: Option<&Value>,
) -> Result<(Value, Vec<String>), String> {
    let (tabs, lost, warnings) = tabs_of(doc)?;
    let doubled = |p: &Pane| doubled(doc, p);
    let [cols, rows] = measure(doc, &tabs, listed, status, None).chrome;
    let inset = [cols / 2, rows - rows / 2, cols - cols / 2, rows / 2];
    let mut areas = Vec::new();
    // terminals it can't place in a tab: each alone, by the pane id of its
    // first block, so the daemon keeps no stale place for one
    let mut alone: Vec<(&str, &str)> = Vec::new();
    let mut put_alone = |pane, terminal| {
        if !alone.iter().any(|&(_, t)| t == terminal) {
            alone.push((pane, terminal));
        }
    };
    for tab in &tabs {
        let mut terminals = Vec::new();
        for p in &tab.panes {
            let (in_tab, by_itself) = placing(p, doubled(p));
            if let Some(id) = in_tab {
                terminals.push(json!({ "terminal": id, "rect": p.rect, "inset": inset }));
            }
            if let Some(terminal) = by_itself {
                put_alone(p.id, terminal);
            }
        }
        if !terminals.is_empty() {
            areas.push(json!({ "id": tab.id, "terminals": terminals }));
        }
    }
    for (pane, terminal) in lost {
        put_alone(pane, terminal);
    }
    areas.extend(
        alone
            .into_iter()
            .map(|(pane, terminal)| own_area(pane, terminal)),
    );
    let mut report = json!({ "areas": areas });
    let focused = status.and_then(|s| s["focused_pane"].as_str());
    let focus = tabs
        .iter()
        .flat_map(|t| &t.panes)
        .find(|p| Some(p.id) == focused);
    if let Some(focus) = focus {
        report["focus"] = focus.reported().into();
    }
    Ok((report, warnings))
}

/// Whether pane `p`'s terminal shows in two blocks or more, counted over
/// every block of `doc`, a left-out tab's too, as pane acts count them.
fn doubled(doc: &Value, p: &Pane) -> bool {
    p.terminal.is_some_and(|t| panes_of(doc, t).len() > 1)
}

/// What the shown tab tells of the window, in cells: the pane chrome,
/// columns and rows, as [`chrome`] gives it, and a tab's outer extent
/// along each, if its cells can tell it. Every tab of a window has the
/// same room, so the shown tab's cells measure a hidden one's, whose own
/// may be stale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Measure {
    pub chrome: [u32; 2],
    /// A tab's columns and rows, chrome included, as [`extent`] tells
    /// them; None along an axis no line across the tab crosses only
    /// measured panes.
    pub extent: [Option<f64>; 2],
}

/// The [`Measure`] of the window `doc`, its terminals `listed` and its
/// `status` tell, the shown tab zoomed on pane `zoomed`, if any: that pane
/// fills the tab, its cells the whole tab's, and the others' cells, hidden,
/// are stale, so it alone is measured, and the chrome is the measured, as
/// one pane can't solve it. `report_layout` doesn't know the zoom. Or why
/// the doc can't be read.
pub(super) fn measure_window(
    doc: &Value,
    listed: &[Terminal],
    status: &Value,
    zoomed: Option<&str>,
) -> Result<Measure, String> {
    let (tabs, _, _) = tabs_of(doc)?;
    Ok(measure(doc, &tabs, listed, Some(status), zoomed))
}

/// The [`Measure`] of the window `tabs` are of, by the shown tab's panes
/// whose rects can be told, or its pane `zoomed` alone.
fn measure(
    doc: &Value,
    tabs: &[Tab],
    listed: &[Terminal],
    status: Option<&Value>,
    zoomed: Option<&str>,
) -> Measure {
    let shown = status.and_then(|s| s["tab"].as_str());
    let all: Vec<Pane> = tabs
        .iter()
        .filter(|t| Some(t.id) == shown)
        .flat_map(|t| &t.panes)
        .copied()
        .collect();
    let all = match zoomed.and_then(|z| all.iter().find(|p| p.id == z)) {
        Some(p) => vec![Pane {
            rect: [0.0, 0.0, 1.0, 1.0],
            px: false,
            approx: false,
            ..*p
        }],
        None => all,
    };
    let measured = |p: &Pane| !p.px && !p.approx && !doubled(doc, p);
    let shown: Vec<Pane> = all.iter().filter(|p| measured(p)).copied().collect();
    let font = status
        .and_then(|s| s["font_size"].as_f64())
        .filter(|f| FONTS.contains(f))
        .unwrap_or(MEASURED_FONT);
    let chrome = chrome(&shown, listed, font);
    let extent = [0, 1].map(|axis| {
        let cells = |p: &Pane| {
            let cells = cells_of(p, listed).filter(|_| measured(p))?[axis];
            (cells > 0).then_some(cells)
        };
        extent(&all, axis, cells, chrome[axis])
    });
    Measure { chrome, extent }
}

/// A tab's outer extent along `axis`, of its panes `panes`: the cells, as
/// `cells` gives them, and `chrome` of each pane one line across the tab
/// crosses, a line through the middle of a pane. However the panes are
/// split, such a line crosses the whole tab, so the sum holds whatever
/// weights the cells were laid out by: cells read just after a
/// `layout.resize`, laid out by the weights before it, tell it as well.
/// Of the lines whose panes all have cells, the one crossing the fewest,
/// with the least chrome to be off by; None if there's none.
fn extent(
    panes: &[Pane],
    axis: usize,
    cells: impl Fn(&Pane) -> Option<u32>,
    chrome: u32,
) -> Option<f64> {
    let across = 1 - axis;
    let mut best: Option<(usize, f64)> = None;
    for line in panes
        .iter()
        .map(|p| p.rect[across] + p.rect[2 + across] / 2.0)
    {
        let crossed: Vec<&Pane> = panes
            .iter()
            .filter(|p| p.rect[across] <= line && line < p.rect[across] + p.rect[2 + across])
            .collect();
        let sum: Option<f64> = crossed
            .iter()
            .map(|p| cells(p).map(|c| f64::from(c + chrome)))
            .sum();
        if let Some(sum) = sum
            && best.is_none_or(|(n, _)| crossed.len() < n)
        {
            best = Some((crossed.len(), sum));
        }
    }
    best.map(|(_, sum)| sum)
}

/// The cols and rows of pane `p`'s terminal, if `listed` has it live.
fn cells_of(p: &Pane, listed: &[Terminal]) -> Option<[u32; 2]> {
    let t = listed
        .iter()
        .find(|t| Some(t.address.as_str()) == p.terminal)?;
    t.size.filter(|_| t.live)
}

/// Where pane `p` goes, `doubled` if its terminal shows in two blocks or
/// more: the id it has in its tab's area, if it is in it, and the
/// terminal that is in an area of its own, if any. A doubled terminal
/// is alone, its blocks foreign panes by their pane ids, but for one
/// sized in pixels, which has none; so is a terminal under a node sized
/// in pixels; a mod there is left out.
fn placing<'a>(p: &Pane<'a>, doubled: bool) -> (Option<&'a str>, Option<&'a str>) {
    match (doubled, p.px) {
        (true, px) => ((!px).then_some(p.id), p.terminal),
        (false, true) => (None, p.terminal),
        (false, false) => (Some(p.terminal.unwrap_or(p.id)), None),
    }
}

/// A layout area of its own, id `pane`, for terminal `terminal`, filling
/// it with no inset.
fn own_area(pane: &str, terminal: &str) -> Value {
    let whole = json!({ "terminal": terminal, "rect": [0.0, 0.0, 1.0, 1.0] });
    json!({ "id": pane, "terminals": [whole] })
}

/// The chrome in cells, columns and rows: the measured, at font size
/// `font`, unless `shown`, the shown tab's panes its cells can tell it
/// from, with their sizes as `listed` has them, solve it more than
/// [`TRUSTED`] away, and within 0 and twice the measured.
fn chrome(shown: &[Pane], listed: &[Terminal], font: f64) -> [u32; 2] {
    let size = |p: &Pane| cells_of(p, listed);
    [0, 1].map(|axis| {
        let measured = (MEASURED_CHROME[axis] * MEASURED_FONT / font).round();
        let points: Vec<(f64, f64)> = shown
            .iter()
            .filter_map(|p| Some((p.rect[2 + axis], size(p)?[axis])))
            .filter(|&(_, cells)| cells > 0)
            .map(|(share, cells)| (share, f64::from(cells)))
            .collect();
        let solved = solve(&points)
            .filter(|k| (k - measured).abs() > TRUSTED + NOISE)
            .map(f64::round)
            .filter(|k| (0.0..=2.0 * measured).contains(k));
        solved.unwrap_or(measured) as u32
    })
}

/// The chrome, in cells, that `points`, each pane's share of its tab and
/// its cells along one axis, tell, unrounded: fitting cells = share ×
/// outer − chrome by least squares. None for fewer than two, or shares
/// that don't differ by [`SPREAD`].
fn solve(points: &[(f64, f64)]) -> Option<f64> {
    if points.len() < 2 {
        return None;
    }
    let shares = points.iter().map(|(s, _)| *s);
    let spread = shares.clone().fold(f64::MIN, f64::max) - shares.fold(f64::MAX, f64::min);
    if spread < SPREAD {
        return None;
    }
    let n = points.len() as f64;
    let mean_share = points.iter().map(|(s, _)| s).sum::<f64>() / n;
    let mean_cells = points.iter().map(|(_, c)| c).sum::<f64>() / n;
    let (mut covariance, mut variance) = (0.0, 0.0);
    for (s, c) in points {
        covariance += (s - mean_share) * (c - mean_cells);
        variance += (s - mean_share).powi(2);
    }
    let outer = covariance / variance;
    Some(outer * mean_share - mean_cells)
}

/// A block's pane id and its terminal.
type Block<'a> = (&'a str, &'a str);

/// What [`tabs_of`] reads of a doc: the tabs it can read, the blocks of
/// those it can't, and its warnings.
type Read<'a> = (Vec<Tab<'a>>, Vec<Block<'a>>, Vec<String>);

/// Every tab of `doc` it can read, in the doc's order; none for a doc
/// never written. A doc without spaces or tabs, or a tab without an id,
/// can't be read. A tab whose tree can't be, such as one with a node of a
/// type it doesn't know, is left out, with a warning, but for the blocks
/// in it with a pane id and a terminal, given second. Third, the
/// warnings.
fn tabs_of(doc: &Value) -> Result<Read<'_>, String> {
    let (mut tabs, mut lost, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
    if doc.is_null() {
        return Ok((tabs, lost, warnings));
    }
    for space in doc["spaces"].as_array().ok_or(UNREADABLE)? {
        for tab in space["tabs"].as_array().ok_or(UNREADABLE)? {
            let id = tab["id"].as_str().ok_or(UNREADABLE)?;
            let mut panes = Vec::new();
            let whole = [0.0, 0.0, 1.0, 1.0];
            match walk(&tab["root"], whole, Under::default(), &mut panes) {
                Ok(()) => tabs.push(Tab { id, panes }),
                Err(why) => {
                    warnings.push(format!("tab {id} left out: {why}"));
                    blocks_under(&tab["root"], &mut lost);
                }
            }
        }
    }
    Ok((tabs, lost, warnings))
}

/// Every block under `node`, `node` too, with a pane id and a terminal,
/// added to `blocks`, whatever else the tree holds.
fn blocks_under<'a>(node: &'a Value, blocks: &mut Vec<Block<'a>>) {
    if node["type"] == "block"
        && let (Some(pane), Some(terminal)) =
            (node["id"].as_str(), node["content"]["terminal"].as_str())
    {
        blocks.push((pane, terminal));
    }
    for child in node["children"].as_array().into_iter().flatten() {
        blocks_under(child, blocks);
    }
}

/// What a node is under.
#[derive(Clone, Copy, Default)]
struct Under {
    /// A node sized in pixels.
    px: bool,
    /// A split with a node sized in pixels.
    approx: bool,
}

/// Adds the panes under `node`, `node` itself if it is one, at `rect`, to
/// `panes`; or why its tree can't be read.
fn walk<'a>(
    node: &'a Value,
    rect: [f64; 4],
    under: Under,
    panes: &mut Vec<Pane<'a>>,
) -> Result<(), String> {
    let axis = match node["type"].as_str() {
        Some("block") => {
            panes.push(Pane {
                id: node["id"].as_str().ok_or("a block has no id")?,
                terminal: node["content"]["terminal"].as_str(),
                rect,
                px: under.px,
                approx: under.approx,
            });
            return Ok(());
        }
        Some("row") => 0,
        Some("column") => 1,
        Some(other) => return Err(format!("unknown node type {other:?}")),
        None => return Err("a node has no type".into()),
    };
    let children = node["children"]
        .as_array()
        .ok_or("a split has no children")?;
    let weights = children
        .iter()
        .map(|child| weight(&child["size"]))
        .collect::<Result<Vec<_>, _>>()?;
    let beside_px = weights.iter().any(Option::is_none);
    let total: f64 = weights.iter().flatten().sum();
    let mut at = rect[axis];
    for (child, weight) in children.iter().zip(weights) {
        let Some(weight) = weight else {
            let px = Under { px: true, ..under };
            walk(child, rect, px, panes)?;
            continue;
        };
        let mut part = rect;
        part[axis] = at;
        part[2 + axis] = rect[2 + axis] * weight / total;
        at += part[2 + axis];
        let approx = Under {
            approx: under.approx || beside_px,
            ..under
        };
        walk(child, part, approx, panes)?;
    }
    Ok(())
}

/// A node's weight, from its `size`: 1 with none; None if sized in
/// pixels; or why it can't be read, a weight not above 0.
pub(super) fn weight(size: &Value) -> Result<Option<f64>, String> {
    if size.is_null() {
        return Ok(Some(1.0));
    }
    if size.get("px").is_some() {
        return Ok(None);
    }
    match size["weight"].as_f64() {
        Some(w) if w.is_finite() && w > 0.0 => Ok(Some(w)),
        _ => Err(format!("a size of {size}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live terminal of `size`.
    fn term(address: &str, size: [u32; 2]) -> Terminal {
        Terminal {
            address: address.into(),
            live: true,
            pid: None,
            size: Some(size),
        }
    }

    fn t(id: &str, rect: [f64; 4], inset: [u32; 4]) -> Value {
        json!({ "terminal": id, "rect": rect, "inset": inset })
    }

    fn block(id: &str, content: Value, size: Value) -> Value {
        json!({"type": "block", "id": id, "content": content, "size": size})
    }

    /// The chrome at font size 14: 5 columns, 4 rows; the odd column on
    /// the right.
    const CHROME: [u32; 4] = [2, 2, 3, 2];

    #[test]
    fn solve_fits_the_chrome_by_least_squares_given_shares_that_differ() {
        let near = |got: Option<f64>, want: f64| got.is_some_and(|k| (k - want).abs() < 1e-9);
        assert!(near(solve(&[(1.0, 52.0), (0.5, 24.0)]), 4.0));
        // three on one line
        assert!(near(solve(&[(1.0, 52.0), (0.5, 24.0), (0.25, 10.0)]), 4.0));
        // off the line: the fit
        assert!(near(solve(&[(1.0, 52.0), (0.5, 25.0), (0.5, 23.0)]), 4.0));
        // shares differing by just under a quarter tell nothing
        assert_eq!(solve(&[(0.5, 24.0), (0.26, 10.0)]), None);
        assert_eq!(solve(&[(1.0, 52.0)]), None);
        assert_eq!(solve(&[]), None);
    }

    /// A solve exactly a cell from the measured keeps the measured, though
    /// the fit comes out a hair past it: 4 + 4e-16 and 6 + 3e-15 against 5.
    #[test]
    fn a_solve_a_cell_from_the_measured_keeps_it_whatever_the_float_noise() {
        let pane = |share: f64| Pane {
            id: "p",
            terminal: None,
            rect: [0.0, 0.0, share, share],
            px: false,
            approx: false,
        };
        for (shares, cells) in [([0.8, 0.4, 0.2], [16, 6, 1]), ([1.0, 0.5, 0.5], [14, 4, 4])] {
            let panes: Vec<Pane> = shares
                .iter()
                .enumerate()
                .map(|(i, &s)| Pane {
                    terminal: Some(["t1", "t2", "t3"][i]),
                    ..pane(s)
                })
                .collect();
            let listed: Vec<Terminal> = ["t1", "t2", "t3"]
                .iter()
                .zip(cells)
                .map(|(t, c)| term(t, [c, c]))
                .collect();
            let points: Vec<(f64, f64)> = shares
                .iter()
                .zip(cells)
                .map(|(&s, c)| (s, f64::from(c)))
                .collect();
            let k = solve(&points).unwrap();
            assert!(
                k != 4.0 && k != 6.0 && ((k - 5.0).abs() - 1.0).abs() < 1e-12,
                "{k}"
            );
            assert_eq!(chrome(&panes, &listed, MEASURED_FONT)[0], 5, "{shares:?}");
        }
    }

    /// A mod's pane is a foreign pane, by its pane id. A terminal under a
    /// node sized in pixels, its room unknown in shares, is in an area of
    /// its own, as is one two blocks show, whose blocks are foreign panes;
    /// so the daemon keeps no stale place for either. Focus is told over
    /// every block.
    #[test]
    fn mods_are_foreign_panes_and_terminals_it_cant_place_have_areas_of_their_own() {
        let doc = json!({"spaces": [{"tabs": [{"id": "tb1", "root": {
        "type": "row", "id": "tb1", "children": [
            block("pmod", json!({"mod": "files"}), json!({"weight": 1})),
            block("p1", json!({"terminal": "t1"}), json!({"weight": 3})),
            block("p2", json!({"terminal": "t2"}), json!({"px": 200})),
            {"type": "column", "id": "s1", "size": {"px": 100}, "children": [
                block("p3", json!({"terminal": "t3"}), Value::Null),
                block("pmod2", json!({"mod": "x"}), Value::Null),
            ]},
        ]}}]}, {"tabs": [{"id": "tb2", "root": {
        "type": "column", "id": "tb2", "children": [
            block("p4", json!({"terminal": "t4"}), Value::Null),
            block("p5", json!({"terminal": "t4"}), Value::Null),
        ]}}]}]});
        let mut status = json!({"tab": "tb1", "focused_pane": "pmod", "font_size": 14.0});
        let report = layout(&doc, &[], Some(&status)).unwrap().0;
        let alone = |id: &str, t: &str| json!({"id": id, "terminals": [{"terminal": t, "rect": [0.0, 0.0, 1.0, 1.0]}]});
        assert_eq!(
            report,
            json!({"areas": [
                {"id": "tb1", "terminals": [
                    t("pmod", [0.0, 0.0, 0.25, 1.0], CHROME),
                    t("t1", [0.25, 0.0, 0.75, 1.0], CHROME),
                ]},
                {"id": "tb2", "terminals": [
                    t("p4", [0.0, 0.0, 1.0, 0.5], CHROME),
                    t("p5", [0.0, 0.5, 1.0, 0.5], CHROME),
                ]},
                alone("p2", "t2"),
                alone("p3", "t3"),
                alone("p4", "t4"),
            ], "focus": "pmod"})
        );
        // focus on a block it couldn't place is its terminal all the same
        for (pane, terminal) in [("p3", "t3"), ("p5", "t4"), ("pmod2", "pmod2")] {
            status["focused_pane"] = json!(pane);
            let report = layout(&doc, &[], Some(&status)).unwrap().0;
            assert_eq!(report["focus"], terminal, "{pane}");
        }
    }

    #[test]
    fn zoomed_px_or_approx_pane_measures_the_window_while_unzoomed_and_doubled_stay_excluded() {
        let doc = json!({"spaces": [{"tabs": [
            {"id": "tb1", "root": {
                "type": "row", "id": "tb1", "children": [
                    block("p_px", json!({"terminal": "t_px"}), json!({"px": 200})),
                    block("p_approx", json!({"terminal": "t_approx"}), json!({"weight": 1})),
                ]
            }},
            {"id": "tb2", "root": {
                "type": "row", "id": "tb2", "children": [
                    block("p_dup1", json!({"terminal": "t_dup"}), json!({"px": 200})),
                    block("p_dup2", json!({"terminal": "t_dup"}), json!({"weight": 1})),
                ]
            }},
        ]}]});
        let listed = [
            term("t_px", [100, 40]),
            term("t_approx", [120, 40]),
            term("t_dup", [100, 40]),
        ];
        let status = json!({"tab": "tb1", "font_size": 14.0});

        // Unzoomed: both panes are px or approx, so neither measures the tab.
        assert_eq!(
            measure_window(&doc, &listed, &status, None).unwrap(),
            Measure {
                chrome: [5, 4],
                extent: [None, None],
            }
        );
        // Zoomed on the px pane: fills the tab, so its cells plus chrome give the extent.
        assert_eq!(
            measure_window(&doc, &listed, &status, Some("p_px")).unwrap(),
            Measure {
                chrome: [5, 4],
                extent: [Some(105.0), Some(44.0)],
            }
        );
        // Zoomed on the approx sibling pane: likewise fills the tab.
        assert_eq!(
            measure_window(&doc, &listed, &status, Some("p_approx")).unwrap(),
            Measure {
                chrome: [5, 4],
                extent: [Some(125.0), Some(44.0)],
            }
        );
        // Doubled terminal stays excluded even when zoomed.
        let dup_status = json!({"tab": "tb2", "font_size": 14.0});
        assert_eq!(
            measure_window(&doc, &listed, &dup_status, Some("p_dup1")).unwrap(),
            Measure {
                chrome: [5, 4],
                extent: [None, None],
            }
        );
    }
}
