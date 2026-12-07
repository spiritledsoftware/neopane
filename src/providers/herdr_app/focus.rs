//! `focus` and `focus_direction`, as `docs/capabilities.md`'s Herdr app
//! section gives them: `herdr-app do pane.focus` of the terminal's pane,
//! as the core's doc maps it, and `COUNT` times `herdr-app do pane.go`.
//! Each says `hello` to the core first, which `focus_direction` asks
//! nothing more; no `herdr-app` is unsupported, as is a core or app
//! lacking what they need ([`refused`](super::refused)).

use std::time::Duration;

use serde_json::json;

use super::core::Core;
use super::doc::pane_of;
use super::{Failure, act, methods, needs, window_of};
use crate::config::Capability;
use crate::providers::builtin::Given;

/// What `focus` and `focus_direction` have, of their 2 s.
const FOCUS_TIME: Duration = Duration::from_millis(1500);

/// Focuses the terminal, or says why not.
pub(super) fn focus(given: &Given) -> Result<(), Failure> {
    focus_within(given, FOCUS_TIME)
}

/// `focus`, having `time`.
fn focus_within(given: &Given, time: Duration) -> Result<(), Failure> {
    let terminal = given.text("terminal")?;
    let window = window_of(given)?;
    let mut core = Core::of(given, time)?;
    needs(&core, methods(Capability::Focus), || Ok(window.clone()))?;
    let pane = pane_of(&core.doc().map_err(String::from)?, &terminal)?;
    act(&window, &core, "pane.focus", &json!({ "pane": pane }))?;
    Ok(())
}

/// Moves focus `COUNT` panes `DIRECTION`, or says why not.
pub(super) fn focus_direction(given: &Given) -> Result<(), Failure> {
    focus_direction_within(given, FOCUS_TIME)
}

/// `focus_direction`, having `time`.
fn focus_direction_within(given: &Given, time: Duration) -> Result<(), Failure> {
    let direction = given.var("direction").unwrap_or_default();
    let direction = match direction.as_slice() {
        b"left" => "left",
        b"right" => "right",
        b"up" => "up",
        b"down" => "down",
        other => {
            return Err(Failure::Failed(format!(
                "DIRECTION {:?} isn't left, right, up or down",
                String::from_utf8_lossy(other)
            )));
        }
    };
    let count = given.var("count").unwrap_or_default();
    let count = std::str::from_utf8(&count)
        .ok()
        .and_then(|c| c.parse::<u32>().ok())
        .filter(|c| (1..=20).contains(c))
        .ok_or_else(|| format!("COUNT {:?} isn't 1 to 20", String::from_utf8_lossy(&count)))?;
    let window = window_of(given)?;
    let core = Core::of(given, time)?;
    needs(&core, methods(Capability::FocusDirection), || {
        Ok(window.clone())
    })?;
    let args = json!({ "direction": direction });
    for _ in 0..count {
        act(&window, &core, "pane.go", &args)?;
    }
    Ok(())
}
