//! `open_tab_page`: a Herdr app tab is a tab page area, made in `ORIGIN`'s
//! space without showing it or moving focus. `tab.new` with an `argv`
//! runs it through the login shell and keeps that shell after it ends
//! (hc 0.1.21), so the tab is made bare, `tab.new {focus: false, space}`,
//! and the attach split into it with no shell, `pane.split {argv}`; then
//! the tab's first shell is killed, leaving the attach the tab's one pane,
//! which closes, and the tab with it, when the attach ends.
//!
//! The attach's terminal is kept off, so it ends with the core rather than
//! coming back as a fresh shell, and must show in one block of the doc,
//! else it is killed and the open fails. The doc may lag the window's
//! answer, so a block is waited for, a little. What the open made is
//! killed after a failure, with time of its own. A shell kill or keep that
//! fails is only warned of: after the failure's own words, if it fails.

use std::time::Duration;

use serde_json::json;

use super::core::Core;
use super::doc::spaces_of;
use super::{
    BLOCK_TIME, CLEANUP_TIME, Failure, Opened, act, block_of, cleanup_kill, kill, methods, needs,
    noted, refused, window_of,
};
use crate::config::Capability;
use crate::providers::builtin::Given;

/// What `open_tab_page` has: its 5 s timeout less 1 s for the daemon.
const OPEN_TIME: Duration = Duration::from_millis(4000);

/// Where the attach is split from the new tab's shell: anywhere, as the
/// shell is killed, leaving the attach alone.
const SPLIT_SIDE: &str = "right";

/// What an open has, for each part.
#[derive(Debug, Clone, Copy)]
struct Times {
    /// For all of it.
    open: Duration,
    /// After a failure, for killing what it made.
    cleanup: Duration,
    /// The most a block is waited for in the doc.
    block: Duration,
}

/// `open_tab_page`: the attach's terminal, or why there's none.
pub(super) fn open_tab_page(given: &Given) -> Result<String, Failure> {
    let times = Times {
        open: OPEN_TIME,
        cleanup: CLEANUP_TIME,
        block: BLOCK_TIME,
    };
    let opened = open_tab_page_within(given, times)?;
    for why in &opened.warnings {
        eprintln!("herdr-app open_tab_page: {why}");
    }
    Ok(opened.terminal)
}

/// `open_tab_page`, having `times`.
fn open_tab_page_within(given: &Given, times: Times) -> Result<Opened, Failure> {
    let origin = given.text("origin")?;
    let argv = given.attach_strings("herdr-app")?;
    let mut core = Core::of(given, times.open)?;
    let window = window_of(given)?;
    needs(&core, methods(Capability::OpenTabPage), || {
        Ok(window.clone())
    })?;
    let due = core.due();
    let space = match spaces_of(&core.doc()?, &origin).as_slice() {
        [] => return Err(format!("{origin} has no Herdr app pane").into()),
        [one] => one.clone(),
        several => {
            return Err(format!("{origin} shows in {} Herdr app panes", several.len()).into());
        }
    };
    let made = act(
        &window,
        &core,
        "tab.new",
        &json!({ "focus": false, "space": space }),
    )?;
    let shell = made["terminal"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "herdr-app tab.new's answer names no terminal".to_string())?
        .to_string();
    let mut warnings = Vec::new();
    let undo = |core: &Core, terminal: &str, failure: Failure, warnings: &[String]| {
        let mut notes = Vec::new();
        if let Err(why) = cleanup_kill(core, terminal, times.cleanup) {
            notes.push(format!("{terminal} is left: {why}"));
        }
        notes.extend_from_slice(warnings);
        noted(failure, &notes)
    };
    let shell_pane = match block_of(&mut core, &shell, times.block) {
        Ok((pane, _)) => pane,
        Err(unshown) => return Err(undo(&core, &shell, unshown.into(), &warnings)),
    };
    let terminal = match window.split(&shell_pane, SPLIT_SIDE, &argv, due) {
        Ok(terminal) => terminal,
        Err(ran) => {
            let failure = refused(ran, &core, &window);
            return Err(undo(&core, &shell, failure, &warnings));
        }
    };
    if let Err(r) = kill(&mut core, &shell) {
        warnings.push(format!(
            "the new tab's shell {shell} is left, so the tab won't close with the attach: {}",
            r.why
        ));
    }
    if let Err(r) = core.keep(&terminal, false) {
        warnings.push(format!(
            "{terminal} will come back as a shell if the hc core restarts: {}",
            r.why
        ));
    }
    match block_of(&mut core, &terminal, times.block) {
        Ok(_) => Ok(Opened { terminal, warnings }),
        Err(unshown) => Err(undo(&core, &terminal, unshown.into(), &warnings)),
    }
}
