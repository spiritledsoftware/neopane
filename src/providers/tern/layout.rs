//! `report_layout` and window measurement (`measure_window`) for Tern
//! (ADR 0022).
//!
//! - Every `SavedTab` across all `spaces` of the Tern window produces a
//!   layout area `tab_<id>`, with every leaf of `tab.root` (terminals and
//!   non-terminal blocks alike) reported by its `u64` id string.
//! - A zoomed tab reports `tab.focused_leaf()` alone in `tab_<id>` at
//!   `[0, 0, 1, 1]` and its other tiled leaves in `tab_<id>~hidden` at
//!   their unzoomed rects.
//! - Every Tern PiP and Workplane sheet is placed in its own single-pane
//!   area (`pip_<pane>` / `sheet_<pane>`) at `[0, 0, 1, 1]` with no inset.
//! - Per-pane chrome in cells is solved by least squares on the active
//!   unzoomed tab's measured panes (`exited.is_none() && width > 0 &&
//!   height > 0 && cols > 0 && rows > 0`) when shares along an axis differ
//!   by at least [`SPREAD`], clamped to `[0, MAX_CHROME]` (`12` cols, `8`
//!   rows), else `[0, 0, 0, 0]`.

use std::time::Duration;

use serde_json::{Value, json};

use super::Failure;
use super::daemon::Daemon;
use super::proto::PaneInfo;
use super::structure::{
    active_focus, layout_node, parse_structure, tab_focused_leaf, tab_pips, tab_sheets,
};
use crate::providers::builtin::Given;

/// Budget for `report_layout`, of its 1 s capability timeout.
const LAYOUT_TIME: Duration = Duration::from_millis(900);

/// Minimum share spread across measured panes for chrome least-squares fit.
const SPREAD: f64 = 0.25;

/// Sanity bounds for solved per-pane chrome in cells (cols, rows).
const MAX_CHROME: [f64; 2] = [12.0, 8.0];

/// `report_layout`: live layout JSON for this Tern window.
pub(super) fn report_layout(given: &Given) -> Result<String, Failure> {
    let mut daemon = Daemon::of(given, LAYOUT_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }
    let inspect = daemon.inspect()?;
    let structure = parse_structure(inspect.layout.as_deref())?;
    let report = build_layout(&structure, &inspect.panes)?;
    Ok(report.to_string())
}

/// Measured chrome and tab outer extent (cols, rows) from the active tab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Measure {
    pub chrome: [u32; 2],
    pub extent: [Option<f64>; 2],
}

/// Computes `Measure` from `structure` and `panes` (used by both
/// `report_layout` and `resize`).
pub(super) fn measure_window(structure: &Value, panes: &[PaneInfo]) -> Measure {
    let Some(active_id) = structure.get("active").and_then(Value::as_u64) else {
        return Measure {
            chrome: [0, 0],
            extent: [None, None],
        };
    };
    let Some(tab) = structure
        .get("tabs")
        .and_then(Value::as_array)
        .and_then(|tabs| tabs.iter().find(|t| t["id"].as_u64() == Some(active_id)))
    else {
        return Measure {
            chrome: [0, 0],
            extent: [None, None],
        };
    };
    let zoomed = tab["zoomed"].as_bool() == Some(true);
    let mut rects = Vec::new();
    if zoomed {
        if let Some(focused) = tab_focused_leaf(tab) {
            rects.push((focused, [0.0, 0.0, 1.0, 1.0]));
        }
    } else if let Some(root) = tab.get("root") {
        let _ = layout_node(root, [0.0, 0.0, 1.0, 1.0], &mut rects);
    }

    let chrome = if zoomed {
        [0, 0]
    } else {
        solve_chrome(&rects, panes)
    };
    let extent = [0, 1].map(|axis| line_extent(&rects, panes, axis, chrome[axis]));
    Measure { chrome, extent }
}

/// Builds the `report_layout` JSON object from `structure` and `panes`.
pub(super) fn build_layout(structure: &Value, panes: &[PaneInfo]) -> Result<Value, String> {
    let tabs = match structure.get("tabs").and_then(Value::as_array) {
        Some(tabs) => tabs,
        None => return Ok(json!({ "areas": [] })),
    };
    let [cols, rows] = measure_window(structure, panes).chrome;
    let inset = [cols / 2, rows - rows / 2, cols - cols / 2, rows / 2];

    let mut areas = Vec::new();
    for tab in tabs {
        let Some(tab_id) = tab["id"].as_u64() else {
            return Err("Tern tab has no id".into());
        };
        let Some(root) = tab.get("root") else {
            continue;
        };
        let mut rects = Vec::new();
        layout_node(root, [0.0, 0.0, 1.0, 1.0], &mut rects)?;
        let zoomed = tab["zoomed"].as_bool() == Some(true);
        let focused_leaf = tab_focused_leaf(tab);

        if zoomed && let Some(z) = focused_leaf.filter(|&f| rects.iter().any(|&(id, _)| id == f)) {
            areas.push(json!({
                "id": format!("tab_{tab_id}"),
                "terminals": [terminal_entry(z, [0.0, 0.0, 1.0, 1.0], inset)],
            }));
            let hidden: Vec<Value> = rects
                .iter()
                .filter(|&&(id, _)| id != z)
                .map(|&(id, r)| terminal_entry(id, r, inset))
                .collect();
            if !hidden.is_empty() {
                areas.push(json!({
                    "id": format!("tab_{tab_id}~hidden"),
                    "terminals": hidden,
                }));
            }
        } else if !rects.is_empty() {
            let terminals: Vec<Value> = rects
                .iter()
                .map(|&(id, r)| terminal_entry(id, r, inset))
                .collect();
            areas.push(json!({
                "id": format!("tab_{tab_id}"),
                "terminals": terminals,
            }));
        }

        for pip in tab_pips(tab) {
            if let Some(pid) = pip["pane"].as_u64() {
                areas.push(own_area(&format!("pip_{pid}"), pid));
            }
        }
        for sheet in tab_sheets(tab) {
            if let Some(sid) = sheet["pane"].as_u64() {
                areas.push(own_area(&format!("sheet_{sid}"), sid));
            }
        }
    }

    let mut report = json!({ "areas": areas });
    if let Some(focus) = active_focus(structure) {
        report["focus"] = json!(focus.to_string());
    }
    Ok(report)
}

fn terminal_entry(id: u64, rect: [f64; 4], inset: [u32; 4]) -> Value {
    if inset == [0, 0, 0, 0] {
        json!({ "terminal": id.to_string(), "rect": rect })
    } else {
        json!({ "terminal": id.to_string(), "rect": rect, "inset": inset })
    }
}

fn own_area(area_id: &str, pane: u64) -> Value {
    json!({
        "id": area_id,
        "terminals": [{
            "terminal": pane.to_string(),
            "rect": [0.0, 0.0, 1.0, 1.0],
        }]
    })
}

/// Live, GUI-measured `(cols, rows)` of pane `id`: requires `exited.is_none()`,
/// `width > 0`, `height > 0`, `cols > 0`, `rows > 0` (excluding unsized
/// headless `80x24` defaults whose `width`/`height` are `0`).
fn measured_cells(id: u64, panes: &[PaneInfo]) -> Option<[u32; 2]> {
    let p = panes.iter().find(|p| p.pane == id)?;
    if p.exited.is_none() && p.width > 0 && p.height > 0 && p.cols > 0 && p.rows > 0 {
        Some([p.cols, p.rows])
    } else {
        None
    }
}

/// Least-squares per-pane chrome in cells along each axis from `rects`
/// and `panes`, bounded by `[0, MAX_CHROME]` and requiring share spread
/// `>= SPREAD`; falls back to `0`.
fn solve_chrome(rects: &[(u64, [f64; 4])], panes: &[PaneInfo]) -> [u32; 2] {
    [0, 1].map(|axis| {
        let points: Vec<(f64, f64)> = rects
            .iter()
            .filter_map(|&(id, rect)| {
                let cells = measured_cells(id, panes)?[axis];
                Some((rect[2 + axis], f64::from(cells)))
            })
            .collect();
        solve_axis(&points)
            .filter(|&(outer, chrome)| outer > 0.0 && (0.0..=MAX_CHROME[axis]).contains(&chrome))
            .map(|(_, chrome)| chrome.round() as u32)
            .unwrap_or(0)
    })
}

/// Fits `cells = share * outer - chrome` by least squares. Returns
/// `(outer, chrome)` when at least 2 points span `>= SPREAD`.
fn solve_axis(points: &[(f64, f64)]) -> Option<(f64, f64)> {
    if points.len() < 2 {
        return None;
    }
    let min_s = points.iter().map(|(s, _)| *s).fold(f64::INFINITY, f64::min);
    let max_s = points
        .iter()
        .map(|(s, _)| *s)
        .fold(f64::NEG_INFINITY, f64::max);
    if max_s - min_s < SPREAD {
        return None;
    }
    let n = points.len() as f64;
    let mean_s = points.iter().map(|(s, _)| s).sum::<f64>() / n;
    let mean_c = points.iter().map(|(_, c)| c).sum::<f64>() / n;
    let (mut cov, mut var) = (0.0, 0.0);
    for &(s, c) in points {
        cov += (s - mean_s) * (c - mean_c);
        var += (s - mean_s).powi(2);
    }
    if var <= 0.0 {
        return None;
    }
    let outer = cov / var;
    let chrome = outer * mean_s - mean_c;
    Some((outer, chrome))
}

/// Tab outer extent along `axis` via a line across `rects` through the
/// midpoint of some pane, crossing the fewest all-measured panes.
fn line_extent(
    rects: &[(u64, [f64; 4])],
    panes: &[PaneInfo],
    axis: usize,
    chrome: u32,
) -> Option<f64> {
    let across = 1 - axis;
    let mut best: Option<(usize, f64)> = None;
    for &(_, rect) in rects {
        let line = rect[across] + rect[2 + across] * 0.5;
        let crossed: Vec<u64> = rects
            .iter()
            .filter(|&&(_, r)| r[across] <= line && line < r[across] + r[2 + across])
            .map(|&(id, _)| id)
            .collect();
        if crossed.is_empty() {
            continue;
        }
        let sum: Option<f64> = crossed
            .iter()
            .map(|&id| measured_cells(id, panes).map(|c| f64::from(c[axis] + chrome)))
            .sum();
        if let Some(sum) = sum
            && best.is_none_or(|(n, _)| crossed.len() < n)
        {
            best = Some((crossed.len(), sum));
        }
    }
    best.map(|(_, sum)| sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured(pane: u64, cols: u32, rows: u32) -> PaneInfo {
        PaneInfo {
            pane,
            cols,
            rows,
            width: cols * 10,
            height: rows * 20,
            exited: None,
        }
    }

    fn unmeasured(pane: u64) -> PaneInfo {
        PaneInfo {
            pane,
            cols: 80,
            rows: 24,
            width: 0,
            height: 0,
            exited: None,
        }
    }

    #[test]
    fn solves_chrome_from_asymmetric_measured_panes_and_ignores_unsized_headless() {
        // Tab outer width = 200 cols, per-pane horizontal chrome = 3 cols:
        // 0.25 -> 47 cols, 0.75 -> 147 cols; 0.50 -> 97 cols.
        // Tab outer height = 60 rows, per-pane vertical chrome = 2 rows:
        // 1.0 -> 58 rows, 0.5 -> 28 rows.
        let s = json!({
            "spaces": [{ "id": 1, "name": "Main" }],
            "space": 1,
            "tabs": [{
                "id": 10,
                "space": 1,
                "name": null,
                "root": {
                    "Split": {
                        "id": 20,
                        "axis": "Row",
                        "ratio": 0.25,
                        "a": { "Leaf": 1 },
                        "b": {
                            "Split": {
                                "id": 21,
                                "axis": "Column",
                                "ratio": 0.5,
                                "a": { "Leaf": 2 },
                                "b": { "Leaf": 3 }
                            }
                        }
                    }
                },
                "focus": 1,
                "zoomed": false
            }],
            "active": 10
        });
        let panes = [
            measured(1, 47, 58),
            measured(2, 147, 28),
            measured(3, 147, 28),
        ];
        let m = measure_window(&s, &panes);
        assert_eq!(m.chrome, [3, 2]);
        assert_eq!(m.extent, [Some(200.0), Some(60.0)]);

        let report = build_layout(&s, &panes).unwrap();
        // inset = [cols/2, rows - rows/2, cols - cols/2, rows/2] = [1, 1, 2, 1]
        assert_eq!(
            report["areas"][0]["terminals"][0]["inset"],
            json!([1, 1, 2, 1])
        );
        assert_eq!(report["focus"], "1");

        // Headless unsized panes (width == 0, height == 0) yield [0, 0] chrome and None extent.
        let headless = [unmeasured(1), unmeasured(2), unmeasured(3)];
        assert_eq!(
            measure_window(&s, &headless),
            Measure {
                chrome: [0, 0],
                extent: [None, None],
            }
        );
    }

    #[test]
    fn zoomed_tab_splits_hidden_area_and_pips_and_sheets_get_own_areas() {
        let s = json!({
            "spaces": [{ "id": 1, "name": "Main" }],
            "space": 1,
            "tabs": [{
                "id": 10,
                "space": 1,
                "name": null,
                "root": {
                    "Split": {
                        "id": 20,
                        "axis": "Row",
                        "ratio": 0.5,
                        "a": { "Leaf": 1 },
                        "b": { "Leaf": 2 }
                    }
                },
                "focus": 5,
                "zoomed": true,
                "pips": [{ "pane": 5, "owner": 2, "corner": "BottomRight", "size": {"w": 480, "h": 280}, "raised": 1 }],
                "sheets": [{ "pane": 6 }]
            }],
            "active": 10
        });
        let report = build_layout(&s, &[measured(2, 120, 40)]).unwrap();
        // Focus is PiP 5 -> focused_leaf resolves to owner 2.
        assert_eq!(report["areas"][0]["id"], "tab_10");
        assert_eq!(report["areas"][0]["terminals"][0]["terminal"], "2");
        assert_eq!(
            report["areas"][0]["terminals"][0]["rect"],
            json!([0.0, 0.0, 1.0, 1.0])
        );
        assert_eq!(report["areas"][1]["id"], "tab_10~hidden");
        assert_eq!(report["areas"][1]["terminals"][0]["terminal"], "1");
        assert_eq!(report["areas"][2]["id"], "pip_5");
        assert_eq!(report["areas"][3]["id"], "sheet_6");
        assert_eq!(report["focus"], "5");
    }
}
