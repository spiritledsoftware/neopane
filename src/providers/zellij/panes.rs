//! Opening and closing panes.
//!
//! `open_beside` runs `new-pane --no-focus --close-on-exit` issued from the
//! origin (`ZELLIJ_PANE_ID` the origin's number), which splits the origin
//! wherever it is, moving no client's focus, and runs the attach command
//! without a shell. zellij splits only to the right or below, halving the
//! origin: for left or up the new pane then swaps places with the origin,
//! its one neighbour on that side, with `move-pane`; a swap that fails
//! leaves it right or below, said on stderr, and the open still done.
//! zellij takes no size: `SIZE` and `RATIO` are ignored.
//!
//! A split fails while the origin's tab shows its floating panes, and on
//! Linux may still start its command, which attaches only to be refused:
//! so the tab is checked first, and if it shows them, they are hidden
//! around the split and its swap, and shown again. Hiding them failing
//! fails the open, with no split.
//!
//! The command runner kills `open_beside` at 5 s. So that the floats are
//! always shown again, every step but that has a deadline, [`WORK`] from
//! the start, and showing them has [`RESTORE`] more: a step that runs past
//! the deadline is killed, and any step left is skipped, the swap, say.
//!
//! `close` runs `close-pane`, which is done for a pane already gone.

use std::ffi::{OsStr, OsString};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::session::{Ran, Session};
use super::{pane_rows, printed_terminal, terminal_of, terminal_row};
use crate::name::NAME;
use crate::providers::builtin::Given;

/// The time `open_beside` has for all but showing the floats again.
const WORK: Duration = Duration::from_secs(3);
/// The time it has after that to show them again, well inside the
/// runner's 5 s.
const RESTORE: Duration = Duration::from_secs(1);

/// The new pane's id, `terminal_N`, or why there's none.
pub(super) fn open_beside(given: &Given) -> Result<String, String> {
    let session = Session::of(given)?;
    let origin = terminal_of(given, "origin")?;
    let words = given.attach_words()?;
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
    let split = Split {
        origin,
        direction: split,
        swap,
        words,
    };
    let start = Instant::now();
    split.open(&session, start + WORK, start + WORK + RESTORE)
}

/// A split of terminal pane `origin` to `direction`, right or down, then
/// a swap to `swap`, left or up, if any, running the attach's `words`.
struct Split {
    origin: u32,
    direction: &'static str,
    swap: Option<&'static str>,
    words: Vec<OsString>,
}

impl Split {
    /// The new pane's id, or why there's none: every step done by `due`,
    /// but showing the floats again, by `restored`.
    fn open(&self, session: &Session, due: Instant, restored: Instant) -> Result<String, String> {
        // checked first: a split that fails may still start its command,
        // which attaches, to be refused
        let panes = session.run_until(None, &["list-panes", "--json"], due)?;
        let tabs = session.run_until(None, &["list-tabs", "--json", "--all"], due)?;
        let Some(tab) = floats_shown(&panes, &tabs, self.origin) else {
            return self.split(session, due);
        };
        let tab = tab.to_string();
        let show = || {
            let shown =
                session.run_until(None, &["show-floating-panes", "--tab-id", &tab], restored);
            if let Err(why) = shown {
                eprintln!("zellij open_beside: tab {tab}'s floating panes stay hidden: {why}");
            }
        };
        match session.run_until(None, &["hide-floating-panes", "--tab-id", &tab], due) {
            Ok(_) => {}
            Err(why) => {
                // killed, it may have hidden them
                if matches!(why, Ran::TimedOut(_)) {
                    show();
                }
                return Err(format!(
                    "can't hide tab {tab}'s floating panes, which a split can't open under: {why}"
                ));
            }
        }
        let opened = self.split(session, due);
        show();
        opened
    }

    /// The split and the swap, by `due`.
    fn split(&self, session: &Session, due: Instant) -> Result<String, String> {
        let mut args: Vec<&OsStr> = [
            "new-pane",
            "--no-focus",
            "--close-on-exit",
            "--name",
            NAME,
            "--direction",
            self.direction,
            "--",
        ]
        .map(OsStr::new)
        .to_vec();
        args.extend(self.words.iter().map(OsString::as_os_str));
        let new = printed_terminal(
            &session.run_until(Some(self.origin), &args, due)?,
            "new-pane",
        )?;
        if let Some(swap) = self.swap
            && let Err(why) = session.run_until(None, &["move-pane", "--pane-id", &new, swap], due)
        {
            eprintln!(
                "zellij open_beside: {new} stays {} of terminal_{}, not {swap}: {why}",
                self.direction, self.origin
            );
        }
        Ok(new)
    }
}

/// The tab of terminal pane `origin`, if it shows its floating panes, as
/// `list-panes --json`, `panes`, and `list-tabs --json --all`, `tabs`,
/// say.
fn floats_shown(panes: &[u8], tabs: &[u8], origin: u32) -> Option<u64> {
    let rows = pane_rows(panes).ok()?;
    let tab = terminal_row(&rows, origin)?["tab_id"].as_u64()?;
    let tabs: Value = serde_json::from_slice(tabs).ok()?;
    let shown = tabs
        .as_array()?
        .iter()
        .any(|t| t["tab_id"].as_u64() == Some(tab) && t["are_floating_panes_visible"] == true);
    shown.then_some(tab)
}

/// Closes the pane, or says why it may still be there.
pub(super) fn close(given: &Given) -> Result<(), String> {
    closed(&Session::of(given)?, terminal_of(given, "terminal")?)
}

/// Closes terminal pane `pane` of `session`, or says why it may still be
/// there.
fn closed(session: &Session, pane: u32) -> Result<(), String> {
    let id = format!("terminal_{pane}");
    let why = match session.run(&["close-pane", "--pane-id", &id]) {
        Ok(_) | Err(Ran::NoSession(_)) => return Ok(()),
        Err(why) => why,
    };
    // done only if the session's listing proves it gone, or that the
    // session is
    let listed = session.run(&["list-panes", "--json"]);
    match listed.map(|out| pane_rows(&out)) {
        Ok(Ok(rows)) if terminal_row(&rows, pane).is_none() => Ok(()),
        Ok(Ok(_)) => Err(why.to_string()),
        Err(Ran::NoSession(_)) => Ok(()),
        Ok(Err(unlisted)) => Err(format!("{why}; and can't tell it's gone: {unlisted}")),
        Err(unlisted) => Err(format!("{why}; and can't tell it's gone: {unlisted}")),
    }
}
