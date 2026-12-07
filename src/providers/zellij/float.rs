//! `open_float`: a zellij floating pane over the origin's tab, running the
//! attach command, its content on the float group's cells.
//!
//! `new-pane --floating --no-focus`, issued from the origin
//! (`ZELLIJ_PANE_ID`), opens it in the origin's tab, moving no client's
//! focus. zellij shows a tab's floats only while one of them has focus, so
//! it is pinned (`--pinned true`), shown whichever pane has focus, as a
//! Neovim float is whichever window is current.
//!
//! zellij's `-x -y --width --height` are the float's frame, in cells of
//! the screen, as `list-panes` gives every rect: its content is a cell
//! inside on each side. The frame asked for is the origin's content's top
//! left moved by `X`,`Y`, less a cell, and `COLS`x`ROWS` and a cell on each
//! side, no left or top under 0; zellij keeps it inside the tab, and the
//! next `report_layout` says where it went. `AREA_BOUNDS` is ignored.

use std::ffi::{OsStr, OsString};

use super::session::Session;
use super::{pane_rows, printed_terminal, terminal_of, terminal_row};
use crate::name::NAME;
use crate::providers::builtin::Given;

/// The new pane's id, `terminal_N`, or why there's none.
pub(super) fn open_float(given: &Given) -> Result<String, String> {
    let session = Session::of(given)?;
    let float = Float {
        origin: terminal_of(given, "origin")?,
        words: given.attach_words()?,
        at: [given.integer("x")?, given.integer("y")?],
        size: [given.cells("cols")?, given.cells("rows")?],
    };
    float.open(&session)
}

/// A float group of `size` cells, cols and rows, at `at` cells from the
/// top left of terminal pane `origin`'s content, running the attach's
/// `words`.
struct Float {
    origin: u32,
    words: Vec<OsString>,
    at: [i64; 2],
    size: [u32; 2],
}

impl Float {
    /// The new pane's id, or why there's none.
    fn open(&self, session: &Session) -> Result<String, String> {
        let panes = session.run(&["list-panes", "--json"])?;
        let corner = content_corner(&panes, self.origin)?;
        let mut args: Vec<OsString> = [
            "new-pane",
            "--floating",
            "--pinned",
            "true",
            "--no-focus",
            "--close-on-exit",
            "--name",
            NAME,
        ]
        .map(OsString::from)
        .to_vec();
        for (flag, n) in ["-x", "-y", "--width", "--height"]
            .into_iter()
            .zip(frame(self.at, self.size, corner))
        {
            args.extend([flag.into(), n.to_string().into()]);
        }
        args.push("--".into());
        args.extend(self.words.iter().cloned());
        let args: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
        printed_terminal(&session.run_from(self.origin, &args)?, "new-pane")
    }
}

/// The top left of terminal pane `origin`'s content, in cells of the
/// screen, as `list-panes --json`, `panes`, gives it; or why not.
fn content_corner(panes: &[u8], origin: u32) -> Result<[i64; 2], String> {
    let rows = pane_rows(panes)?;
    let row = terminal_row(&rows, origin)
        .ok_or_else(|| format!("list-panes doesn't list terminal_{origin}"))?;
    let n = |k: &str| row[k].as_i64();
    match (n("pane_content_x"), n("pane_content_y")) {
        (Some(x), Some(y)) => Ok([x, y]),
        _ => Err(format!("list-panes gave terminal_{origin} as {row}")),
    }
}

/// `new-pane`'s `-x -y --width --height` for a float group of `size`
/// cells, cols and rows, at `at` cells from the top left of the origin's
/// content, which is at `corner` on the screen: the frame a cell outside
/// the group on each side, its left and top no less than 0.
fn frame(at: [i64; 2], size: [u32; 2], corner: [i64; 2]) -> [i64; 4] {
    let [cols, rows] = size.map(i64::from);
    [
        (corner[0] + at[0] - 1).max(0),
        (corner[1] + at[1] - 1).max(0),
        cols + 2,
        rows + 2,
    ]
}
