//! `focus` and `focus_direction` for Tern (ADR 0022).
//!
//! - `focus` commits a `SwapLayout` setting `tab.focus`, `space`,
//!   `active`, `recent`, and `reveal: Some(pane)` (always publishing,
//!   since `Adopt::Update` requires `reveal` to move an attached GUI
//!   window's view).
//! - `focus_direction` resolves `COUNT` steps locally on the active tab's
//!   split tree using Tern's `Node::neighbor_by` geometry, stopping at tab
//!   edges, stepping out of a PiP via its owner, and unzooming when moving
//!   off a zoomed pane, committing one `SwapLayout` only if focus moved.

use std::time::Duration;

use serde_json::Value;

use super::daemon::Daemon;
use super::structure::{Dir, focus_pane, neighbor_by, tab_pips};
use super::{Failure, parse_pane_id, swap_cas_maybe};
use crate::providers::builtin::Given;

/// Budget for `focus` and `focus_direction`, of their 2 s timeout.
const FOCUS_TIME: Duration = Duration::from_millis(1500);

/// `focus`: moves focus to `TERMINAL` (across tabs and spaces).
pub(super) fn focus(given: &Given) -> Result<(), Failure> {
    let terminal = parse_pane_id(&given.text("terminal")?)?;
    let mut daemon = Daemon::of(given, FOCUS_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }
    let raise_id = daemon.alloc_id().unwrap_or(0);
    swap_cas_maybe(&mut daemon, |structure| {
        focus_pane(structure, terminal, raise_id)?;
        Ok(true)
    })?;
    Ok(())
}

/// `focus_direction`: moves focus `COUNT` steps in `DIRECTION`, stopping
/// at tab edges.
pub(super) fn focus_direction(given: &Given) -> Result<(), Failure> {
    let dir = Dir::parse(&given.text("direction")?)?;
    let raw_count = given.var("count").unwrap_or_default();
    let count: u32 = std::str::from_utf8(&raw_count)
        .ok()
        .and_then(|c| c.parse().ok())
        .filter(|c| (1..=20).contains(c))
        .ok_or_else(|| {
            Failure::Failed(format!(
                "COUNT {:?} isn't 1 to 20",
                String::from_utf8_lossy(&raw_count)
            ))
        })?;

    let mut daemon = Daemon::of(given, FOCUS_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }
    swap_cas_maybe(&mut daemon, |structure| {
        let Some(landed) = step_direction(structure, dir, count)? else {
            return Ok(false);
        };
        focus_pane(structure, landed, 0)?;
        Ok(true)
    })?;
    Ok(())
}

/// Resolves `count` geometric steps from the active tab's focused pane.
/// Returns `Ok(Some(landed))` if focus moved, `Ok(None)` if already at an
/// edge (or if there is no active tab/focus).
fn step_direction(structure: &Value, dir: Dir, count: u32) -> Result<Option<u64>, String> {
    let Some(active) = structure.get("active").and_then(Value::as_u64) else {
        return Ok(None);
    };
    let Some(tab) = structure
        .get("tabs")
        .and_then(Value::as_array)
        .and_then(|tabs| tabs.iter().find(|t| t["id"].as_u64() == Some(active)))
    else {
        return Ok(None);
    };
    let Some(start) = tab["focus"].as_u64() else {
        return Ok(None);
    };
    let Some(root) = tab.get("root") else {
        return Ok(None);
    };

    let mut current = start;
    for step in 0..count {
        let next = if step == 0
            && let Some(owner) = tab_pips(tab)
                .find(|p| p["pane"].as_u64() == Some(current))
                .and_then(|p| p["owner"].as_u64())
        {
            neighbor_by(root, owner, dir)?.or(Some(owner))
        } else {
            neighbor_by(root, current, dir)?
        };
        match next {
            Some(target) if target != current => current = target,
            _ => break,
        }
    }
    Ok((current != start).then_some(current))
}
