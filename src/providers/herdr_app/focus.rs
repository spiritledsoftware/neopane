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
    let terminal = given.text("terminal")?;
    let window = window_of(given)?;
    let mut core = Core::of(given, FOCUS_TIME)?;
    needs(&core, methods(Capability::Focus), || Ok(window.clone()))?;
    let pane = pane_of(&core.doc().map_err(String::from)?, &terminal)?;
    act(&window, &core, "pane.focus", &json!({ "pane": pane }))?;
    Ok(())
}

/// Moves focus `COUNT` panes `DIRECTION`, or says why not.
pub(super) fn focus_direction(given: &Given) -> Result<(), Failure> {
    let direction = given.direction()?;
    let count = given.count()?;
    let window = window_of(given)?;
    let core = Core::of(given, FOCUS_TIME)?;
    needs(&core, methods(Capability::FocusDirection), || {
        Ok(window.clone())
    })?;
    let args = json!({ "direction": direction.name() });
    for _ in 0..count {
        act(&window, &core, "pane.go", &args)?;
    }
    Ok(())
}
