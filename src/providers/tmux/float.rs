//! `open_float`: a tmux floating pane over the origin's window, from
//! `new-pane -d`, running the attach command, its content on the float
//! group's cells. tmux 3.7 and newer; older ones have no floats, and it
//! exits 69.

use std::ffi::OsString;

use super::Failure;
use super::layout::{PANES, content_corner};
use super::panes::{attach_words, pane_id, printed_pane};
use super::server::{Server, older_than};
use crate::providers::builtin::Given;

/// The first tmux with floating panes, `new-pane`.
pub(super) const FIRST_WITH_FLOATS: (u32, u32) = (3, 7);

/// The first tmux whose `new-pane -x -y -X -Y` give the frame.
const FIRST_WITH_FRAMED_FLAGS: (u32, u32) = (3, 8);

/// The new pane's id, or why there's none.
pub(super) fn open_float(given: &Given) -> Result<String, Failure> {
    let server = Server::of(given)?;
    let version = Server::version()?;
    let Some(geometry) = Geometry::of(&version) else {
        let (major, minor) = FIRST_WITH_FLOATS;
        return Err(Failure::Unsupported(format!(
            "tmux {version} has no floating panes: they need {major}.{minor} or newer"
        )));
    };
    let origin = pane_id(given, "origin")?;
    let words = attach_words(given)?;
    let at = [given.integer("x")?, given.integer("y")?];
    let size = [given.cells("cols")?, given.cells("rows")?];
    let shown = server.run(&["display-message", "-p", "-t", &origin, PANES])?;
    let [x, y, ox, oy] = placement(geometry, at, size, &shown)?;
    let mut args: Vec<OsString> = vec!["new-pane".into(), "-d".into()];
    for (flag, n) in [("-x", x), ("-y", y), ("-X", ox), ("-Y", oy)] {
        args.extend([flag.into(), n.to_string().into()]);
    }
    args.extend(["-t".into(), origin.into()]);
    args.extend(["-P".into(), "-F".into(), "#{pane_id}".into()]);
    args.extend(words);
    Ok(printed_pane(&server.run(&args)?, "new-pane")?)
}

/// `new-pane`'s `-x -y -X -Y` for a float group of `size` cells at `at`
/// cells from the top left of the origin's content, inside the inset
/// `report_layout` gives it, the origin being `shown`, its line of
/// `PANES`; or why it can't read it.
fn placement(
    geometry: Geometry,
    at: [i64; 2],
    size: [u32; 2],
    shown: &[u8],
) -> Result<[i64; 4], String> {
    let (corner, window) = content_corner(shown).ok_or_else(|| {
        format!(
            "tmux gave the origin's place as {:?}",
            String::from_utf8_lossy(shown).trim()
        )
    })?;
    Ok(flags(geometry, at, size, corner, window))
}

/// What `new-pane`'s `-x -y -X -Y` give, which depends on tmux's version.
/// Either way tmux draws a frame one cell outside the content: kept, as a
/// float with none merges into the pane beneath.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Geometry {
    /// 3.7: the content's size and top left. Its size must be under the
    /// window's.
    Content,
    /// 3.8 and newer: the frame's.
    Frame,
}

impl Geometry {
    /// How tmux `version`, as `tmux -V` gives it after `tmux `, reads the
    /// flags; None below 3.7. A version it can't read, such as `master`,
    /// is taken for the newest.
    fn of(version: &str) -> Option<Geometry> {
        if older_than(version, FIRST_WITH_FLOATS) {
            None
        } else if older_than(version, FIRST_WITH_FRAMED_FLAGS) {
            Some(Geometry::Content)
        } else {
            Some(Geometry::Frame)
        }
    }
}

/// `new-pane`'s `-x -y -X -Y` for a float group of `size` cells, cols and
/// rows, at `at` cells from the top left of the origin's content, which
/// is at `origin` in its window of `window` cells: the content lands
/// on the group, but for 3.7's, which can't be as big as the window.
fn flags(
    geometry: Geometry,
    at: [i64; 2],
    size: [u32; 2],
    origin: [i64; 2],
    window: [u32; 2],
) -> [i64; 4] {
    let left = origin[0] + at[0];
    let top = origin[1] + at[1];
    let [cols, rows] = size.map(i64::from);
    match geometry {
        Geometry::Content => {
            let [most_cols, most_rows] = window.map(|n| (i64::from(n) - 1).max(1));
            [cols.min(most_cols), rows.min(most_rows), left, top]
        }
        Geometry::Frame => [cols + 2, rows + 2, left - 1, top - 1],
    }
}
