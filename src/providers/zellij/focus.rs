//! `focus` and `focus_direction`.
//!
//! zellij acts for the client that last pressed a key, wherever it is:
//! before any client has, a focus action moves nobody, and `focus-pane-id`
//! still exits 0; with no client attached, `move-focus` fails.
//!
//! - `focus`: `focus-pane-id`, which goes to the pane's tab. A pane already
//!   focused exits 2, saying `Pane Terminal(N) is already focused` on
//!   stderr: done. Any other failure is one. Focusing
//!   a floating pane shows its tab's floats, and a tiled one hides them.
//! - `focus_direction`: `move-focus` `COUNT` times, one call each. It never
//!   wraps: at the tab's edge it moves nowhere, and exits 0.

use super::session::{Ran, Session};
use super::terminal_of;
use crate::providers::builtin::Given;

/// Focuses the terminal, or says why not.
pub(super) fn focus(given: &Given) -> Result<(), String> {
    focused(&Session::of(given)?, terminal_of(given, "terminal")?)
}

/// Focuses terminal pane `pane` of `session`, or says why not: one already
/// focused is done, as zellij says it with exit 2.
fn focused(session: &Session, pane: u32) -> Result<(), String> {
    let already = format!("Pane Terminal({pane}) is already focused");
    match session.run(&["focus-pane-id", &format!("terminal_{pane}")]) {
        Ok(_) => Ok(()),
        Err(Ran::Exited {
            code: Some(2),
            said,
            ..
        }) if said == already => Ok(()),
        Err(why) => Err(why.into()),
    }
}

/// Moves focus `COUNT` panes `DIRECTION`, or says why not.
pub(super) fn focus_direction(given: &Given) -> Result<(), String> {
    let session = Session::of(given)?;
    let direction = given.var("direction").unwrap_or_default();
    let direction = match direction.as_slice() {
        b"left" => "left",
        b"right" => "right",
        b"up" => "up",
        b"down" => "down",
        other => {
            return Err(format!(
                "DIRECTION {:?} isn't left, right, up or down",
                String::from_utf8_lossy(other)
            ));
        }
    };
    let count = given.var("count").unwrap_or_default();
    let count = std::str::from_utf8(&count)
        .ok()
        .and_then(|c| c.parse::<u32>().ok())
        .filter(|c| (1..=20).contains(c))
        .ok_or_else(|| format!("COUNT {:?} isn't 1 to 20", String::from_utf8_lossy(&count)))?;
    moved(&session, direction, count)
}

/// Moves focus `count` panes `direction` in `session`, or says why not.
fn moved(session: &Session, direction: &str, count: u32) -> Result<(), String> {
    for _ in 0..count {
        session.run(&["move-focus", direction])?;
    }
    Ok(())
}
