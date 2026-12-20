//! `place_beside` and `resize` for Tern (ADR 0022).
//!
//! - `place_beside` detaches `TERMINAL` from its current tab and splices
//!   it beside `ORIGIN` in `DIRECTION` in one CAS `SwapLayout`, preserving
//!   its pane id and sizing the spliced split from `SIZE` when the active
//!   tab has measured cells (else `RATIO`).
//! - `resize` finds the lowest `Split` holding `TERMINAL` and `ORIGIN`
//!   along `DIRECTION` and updates its `ratio` from `SIZE` plus per-pane
//!   chrome over the active tab's line-sum extent, falling back to `RATIO`
//!   clamped to `0.1..=0.9` when measured cells are absent.

use std::time::Duration;

use serde_json::Value;

use super::daemon::Daemon;
use super::layout::measure_window;
use super::proto::PaneInfo;
use super::structure::{
    Dir, MAX_RATIO, MIN_RATIO, SplitInfo, lowest_split, move_beside, set_split_ratio,
};
use super::{Failure, parse_pane_id, swap_cas_with_panes};
use crate::providers::builtin::Given;

/// Budget for `place_beside` and `resize`, of their 2 s timeout.
const ACT_TIME: Duration = Duration::from_millis(1500);

/// `place_beside`: moves `TERMINAL` beside `ORIGIN` in `DIRECTION`.
pub(super) fn place_beside(given: &Given) -> Result<(), Failure> {
    let terminal = parse_pane_id(&given.text("terminal")?)?;
    let origin = parse_pane_id(&given.text("origin")?)?;
    let dir = Dir::parse(&given.text("direction")?)?;
    let ratio = given.ratio()?.unwrap_or(0.5);
    let size = given.cells("size").ok();

    let mut daemon = Daemon::of(given, ACT_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }
    let split_id = daemon.alloc_id()?;
    swap_cas_with_panes(&mut daemon, |structure, panes| {
        move_beside(structure, terminal, origin, split_id, dir, ratio)?;
        if let Some(size) = size {
            apply_resize(structure, panes, terminal, origin, dir, size, Some(ratio))?;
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

    let mut daemon = Daemon::of(given, ACT_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }
    swap_cas_with_panes(&mut daemon, |structure, panes| {
        apply_resize(
            structure,
            panes,
            terminal,
            origin,
            dir,
            size,
            fallback_ratio,
        )
    })?;
    Ok(())
}

fn apply_resize(
    structure: &mut Value,
    panes: &[PaneInfo],
    terminal: u64,
    origin: u64,
    dir: Dir,
    size: u32,
    fallback_ratio: Option<f64>,
) -> Result<(), String> {
    let info = lowest_split(structure, terminal, origin)?;
    if info.axis != dir.axis() {
        return Err(format!(
            "Tern panes {terminal} and {origin} aren't split along {:?}",
            dir.axis()
        ));
    }
    let term_share = compute_share(structure, panes, &info, size, fallback_ratio)?;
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
    structure: &Value,
    panes: &[PaneInfo],
    info: &SplitInfo,
    size: u32,
    fallback_ratio: Option<f64>,
) -> Result<f64, String> {
    let measure = measure_window(structure, panes);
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
        apply_resize(&mut s, &panes, 2, 1, Dir::Right, 60, Some(0.4)).unwrap();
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
        apply_resize(&mut s, &unmeasured, 2, 1, Dir::Right, 60, Some(0.25)).unwrap();
        let ratio = s["tabs"][0]["root"]["Split"]["ratio"].as_f64().unwrap();
        assert!((ratio - 0.75).abs() < 1e-9, "got {ratio}");
    }
}
