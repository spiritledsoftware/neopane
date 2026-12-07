//! `open_beside` (ADR 0020): the Herdr app's `pane.split` runs an argv, so
//! the terminal is made where it goes, beside its origin's pane:
//!
//! 1. The doc names `ORIGIN`'s pane; a terminal with none, or with
//!    several, exits 1, making nothing.
//! 2. `herdr-app do pane.split`, `right` or `down` of that pane, running
//!    the attach command with no shell. The new pane takes the focus,
//!    which stands. A split refused, run out of time, or whose answer
//!    names no terminal exits 1: a pane it made all the same runs an
//!    attach whose pane id the daemon has given up, which is refused, or
//!    hung up if it had attached, and exits, closing the pane.
//! 3. The core's `terminal.keep {keep: false}` of the new terminal at once,
//!    so the core gives it no shell again once it's lost, as an attach
//!    killed by a signal is: failing, it warns.
//! 4. The doc must show the new terminal in one block, its pane, read
//!    again for a while in case the app writes it late; in none, or in
//!    several, the terminal is killed, on a connection of its own, and it
//!    exits 1.
//! 5. For `left` and `up`, `herdr-app do pane.swap` swaps the new pane
//!    with the origin's, its neighbour that side, the focus staying with
//!    the new pane; failing, it warns, leaving it right or below.
//! 6. With `RATIO`, the new pane gets that share of the weight it and the
//!    origin's pane have together (`sizes.rs`), as the doc shows them,
//!    read again after a swap; failing, it warns, leaving the halves the
//!    split made.
//!
//! What it warns of goes on stderr, after the failure's own words if it
//! fails. Prints the new terminal's address.

use std::time::Duration;

use serde_json::json;

use super::core::Core;
use super::doc::pane_of;
use super::{
    BLOCK_TIME, CLEANUP_TIME, Failure, Opened, block_of, cleanup_kill, methods, needs, noted,
    refused, sizes, window_of,
};
use crate::config::Capability;
use crate::providers::builtin::Given;

/// What `open_beside` has, of its 5 s, for opening.
const OPEN_TIME: Duration = Duration::from_millis(4000);
/// `open_beside`: the new terminal's address, or why there's none.
pub(super) fn open_beside(given: &Given) -> Result<String, Failure> {
    let opened = open_beside_within(given, OPEN_TIME, CLEANUP_TIME, BLOCK_TIME)?;
    for why in &opened.warnings {
        eprintln!("herdr-app open_beside: {why}");
    }
    Ok(opened.terminal)
}

/// `open_beside`, its requests having `time`, waiting at most `block` of
/// it for the new terminal's block, and a cleanup after a failure
/// `cleanup` more.
fn open_beside_within(
    given: &Given,
    time: Duration,
    cleanup: Duration,
    block: Duration,
) -> Result<Opened, Failure> {
    let origin = given.text("origin")?;
    let side = Side::of(given)?;
    let argv = given.attach_strings("herdr-app")?;
    let ratio = given.ratio()?;
    // found first: no herdr-app costs no request of the core
    let window = window_of(given)?;
    let mut core = Core::of(given, time)?;
    needs(
        &core,
        methods(Capability::OpenBeside),
        || Ok(window.clone()),
    )?;
    let due = core.due();

    let origin_pane = pane_of(&core.doc()?, &origin)?;
    let terminal = window
        .split(&origin_pane, side.split, &argv, due)
        .map_err(|ran| refused(ran, &core, &window))?;
    let mut warnings = Vec::new();
    if let Err(e) = core.keep(&terminal, false) {
        warnings.push(format!(
            "can't turn the hc core's keep off for {terminal}: {}",
            e.why
        ));
    }
    let (pane, doc) = match block_of(&mut core, &terminal, block) {
        Ok(found) => found,
        Err(unshown) => {
            if let Err(why) = cleanup_kill(&core, &terminal, cleanup) {
                warnings.insert(0, format!("{terminal} is left: {why}"));
            }
            return Err(noted(unshown.into(), &warnings));
        }
    };
    let mut doc = Some(doc);
    if let Some(toward) = side.swap {
        let swap = json!({ "pane": pane, "direction": toward });
        match window.act("pane.swap", &swap, due) {
            // the doc has changed
            Ok(_) => doc = None,
            Err(ran) => warnings.push(format!("can't swap {terminal}'s pane {toward}: {ran}")),
        }
    }
    if let Some(ratio) = ratio {
        let sized = match doc {
            Some(doc) => Ok(doc),
            None => core.doc().map_err(String::from),
        }
        .and_then(|doc| sizes::share_by(&window, &doc, &terminal, &origin, ratio, due));
        if let Err(why) = sized {
            warnings.push(format!("can't size {terminal}'s pane: {why}"));
        }
    }
    Ok(Opened { terminal, warnings })
}

/// Where a new pane goes, from `DIRECTION`: the app splits only right or
/// down, so left and up are a split and a swap.
#[derive(Debug, Clone, Copy)]
struct Side {
    /// `pane.split`'s `direction`.
    split: &'static str,
    /// `pane.swap`'s `direction` after, if any.
    swap: Option<&'static str>,
}

impl Side {
    fn of(given: &Given) -> Result<Side, String> {
        let direction = given.var("direction").unwrap_or_default();
        let (split, swap) = match direction.as_slice() {
            b"left" => ("right", Some("left")),
            b"right" => ("right", None),
            b"up" => ("down", Some("up")),
            b"down" => ("down", None),
            other => {
                return Err(format!(
                    "DIRECTION {:?} isn't left, right, up or down",
                    String::from_utf8_lossy(other)
                ));
            }
        };
        Ok(Side { split, swap })
    }
}
