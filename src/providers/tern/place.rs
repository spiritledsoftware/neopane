//! `place_beside` and `resize` for Tern (ADR 0022).
//!
//! - `place_beside` measures the Tern window from the pre-move `Structure`
//!   and `Inspect.panes`, detaches `TERMINAL` from its current Tern tab
//!   and splices it beside `ORIGIN` in `DIRECTION` in one CAS `SwapLayout`,
//!   preserving its pane id and sizing the spliced split from `SIZE` when
//!   measured cells exist (else `RATIO`).
//! - `resize` finds the lowest `Split` holding `TERMINAL` and `ORIGIN`
//!   along `DIRECTION` and updates its `ratio` from `SIZE` plus per-pane
//!   chrome over the active Tern tab's line-sum extent, falling back to
//!   `RATIO` clamped to `0.1..=0.9` when measured cells are absent.

use std::time::Duration;

use serde_json::Value;

use super::daemon::Daemon;
use super::layout::{Measure, measure_window};
use super::structure::{
    Dir, MAX_RATIO, MIN_RATIO, SplitInfo, SplitPlacement, lowest_split, move_beside,
    set_split_ratio,
};
use super::{Failure, parse_pane_id, swap_cas_with_panes};
use crate::providers::builtin::Given;

/// Budget for `place_beside` and `resize`, of their 2 s timeout.
const ACT_TIME: Duration = Duration::from_millis(1500);

/// Parameters for a resize calculation.
struct ResizeReq {
    terminal: u64,
    origin: u64,
    dir: Dir,
    size: u32,
    fallback_ratio: Option<f64>,
}

/// `place_beside`: moves `TERMINAL` beside `ORIGIN` in `DIRECTION`.
pub(super) fn place_beside(given: &Given) -> Result<(), Failure> {
    let terminal = parse_pane_id(&given.text("terminal")?)?;
    let origin = parse_pane_id(&given.text("origin")?)?;
    let dir = Dir::parse(&given.text("direction")?)?;
    let ratio = given.ratio()?.unwrap_or(0.5);
    let size = match given.var("size") {
        Some(raw) if !raw.is_empty() => Some(given.cells("size")?),
        _ => None,
    };

    let mut daemon = Daemon::ready(given, ACT_TIME)?;
    let split_id = daemon.alloc_id()?;
    let place = SplitPlacement {
        origin,
        pane: terminal,
        split_id,
        dir,
        ratio,
    };
    swap_cas_with_panes(&mut daemon, |structure, panes| {
        // Measure BEFORE move_beside mutates the split tree, so rects still
        // match the pre-move PaneInfo dimensions.
        let measure = measure_window(structure, panes);
        move_beside(structure, &place)?;
        if let Some(size) = size {
            apply_resize(
                structure,
                measure,
                &ResizeReq {
                    terminal,
                    origin,
                    dir,
                    size,
                    fallback_ratio: Some(ratio),
                },
            )?;
        }
        Ok(())
    })?;
    Ok(())
}

/// `resize`: updates the split between `TERMINAL` and `ORIGIN` along
/// `DIRECTION` to give `TERMINAL`'s part `SIZE` cells (falling back to
/// `RATIO` when measured cells are unavailable). Leaves `tab.zoomed`
/// unchanged.
pub(super) fn resize(given: &Given) -> Result<(), Failure> {
    let terminal = parse_pane_id(&given.text("terminal")?)?;
    let origin = parse_pane_id(&given.text("origin")?)?;
    let dir = Dir::parse(&given.text("direction")?)?;
    let size = given.cells("size")?;
    let fallback_ratio = given.ratio()?;
    if terminal == origin {
        return Err(Failure::Failed(format!(
            "TERMINAL and ORIGIN are both {terminal}"
        )));
    }

    let mut daemon = Daemon::ready(given, ACT_TIME)?;
    let req = ResizeReq {
        terminal,
        origin,
        dir,
        size,
        fallback_ratio,
    };
    swap_cas_with_panes(&mut daemon, |structure, panes| {
        let measure = measure_window(structure, panes);
        apply_resize(structure, measure, &req)
    })?;
    Ok(())
}

fn apply_resize(structure: &mut Value, measure: Measure, req: &ResizeReq) -> Result<(), String> {
    let info = lowest_split(structure, req.terminal, req.origin)?;
    if info.axis != req.dir.axis() {
        return Err(format!(
            "Tern panes {} and {} aren't split along {:?}",
            req.terminal,
            req.origin,
            req.dir.axis()
        ));
    }
    let term_share = compute_share(measure, &info, req.size, req.fallback_ratio)?;
    let a_ratio = if info.terminal_in_a {
        term_share
    } else {
        1.0 - term_share
    };
    set_split_ratio(structure, info.tab_idx, info.split_id, a_ratio)
}

/// Computes `TERMINAL`'s desired share of its split (`0.1..=0.9`), using
/// measured active-tab line extent + chrome when available, else
/// `fallback_ratio`.
fn compute_share(
    measure: Measure,
    info: &SplitInfo,
    size: u32,
    fallback_ratio: Option<f64>,
) -> Result<f64, String> {
    let axis = info.axis.index();
    if let Some(tab_extent) = measure.extent[axis] {
        let outer = tab_extent * info.share_of_tab;
        let chrome = f64::from(measure.chrome[axis]);
        if let Some(share) = fit_share(outer, chrome, info.terminal_panes, info.origin_panes, size)
        {
            return Ok(share.clamp(MIN_RATIO, MAX_RATIO));
        }
    }
    let ratio = fallback_ratio.ok_or_else(|| {
        "the active Tern tab has no measured cells and no RATIO was provided".to_string()
    })?;
    Ok(ratio.clamp(MIN_RATIO, MAX_RATIO))
}

fn fit_share(
    outer: f64,
    chrome: f64,
    terminal_panes: u32,
    origin_panes: u32,
    size: u32,
) -> Option<f64> {
    if !outer.is_finite() || outer <= 0.0 {
        return None;
    }
    let term_chrome = chrome * f64::from(terminal_panes);
    let orig_chrome = chrome * f64::from(origin_panes);
    let least = term_chrome + 1.0;
    let most = outer - orig_chrome - 1.0;
    if least > most || most.is_nan() {
        return None;
    }
    let wanted = f64::from(size) + term_chrome;
    Some(wanted.clamp(least, most) / outer)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::proto::PaneInfo;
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

    #[test]
    fn resize_uses_measured_line_sum_and_falls_back_to_ratio_when_unsized() {
        let mut s = json!({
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
                "focus": 1,
                "zoomed": false
            }],
            "active": 10
        });
        // Measured 200 cols total (100 + 100, chrome 0): requesting 60 cols for pane 2 -> a_ratio = 0.7
        let panes = [measured(1, 100, 40), measured(2, 100, 40)];
        let m = measure_window(&s, &panes);
        apply_resize(
            &mut s,
            m,
            &ResizeReq {
                terminal: 2,
                origin: 1,
                dir: Dir::Right,
                size: 60,
                fallback_ratio: Some(0.4),
            },
        )
        .unwrap();
        let ratio = s["tabs"][0]["root"]["Split"]["ratio"].as_f64().unwrap();
        assert!((ratio - 0.7).abs() < 1e-9, "got {ratio}");

        // Headless unsized panes -> falls back to RATIO = 0.25 for pane 2 -> a_ratio = 0.75.
        let unmeasured = [PaneInfo {
            pane: 1,
            cols: 80,
            rows: 24,
            width: 0,
            height: 0,
            exited: None,
        }];
        let m = measure_window(&s, &unmeasured);
        apply_resize(
            &mut s,
            m,
            &ResizeReq {
                terminal: 2,
                origin: 1,
                dir: Dir::Right,
                size: 60,
                fallback_ratio: Some(0.25),
            },
        )
        .unwrap();
        let ratio = s["tabs"][0]["root"]["Split"]["ratio"].as_f64().unwrap();
        assert!((ratio - 0.75).abs() < 1e-9, "got {ratio}");
    }

    #[test]
    fn place_beside_measures_pre_move_extent_when_rotating_split() {
        // Two side-by-side 100x40 panes (tab is 200x40). Rotating pane 2
        // below pane 1 with SIZE=15 rows must compute 15/40 = 0.375
        // (a_ratio = 0.625), not 15/80 from summing post-move rects.
        let mut s = json!({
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
                "focus": 1,
                "zoomed": false
            }],
            "active": 10
        });
        let panes = [measured(1, 100, 40), measured(2, 100, 40)];
        let m = measure_window(&s, &panes);
        move_beside(
            &mut s,
            &SplitPlacement {
                origin: 1,
                pane: 2,
                split_id: 21,
                dir: Dir::Down,
                ratio: 0.5,
            },
        )
        .unwrap();
        apply_resize(
            &mut s,
            m,
            &ResizeReq {
                terminal: 2,
                origin: 1,
                dir: Dir::Down,
                size: 15,
                fallback_ratio: Some(0.5),
            },
        )
        .unwrap();
        let ratio = s["tabs"][0]["root"]["Split"]["ratio"].as_f64().unwrap();
        assert!((ratio - 0.625).abs() < 1e-9, "got {ratio}");
    }
}
