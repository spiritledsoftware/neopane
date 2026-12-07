//! Moving and sizing a terminal against its origin: `place_beside` and
//! `resize` (ADR 0018).
//!
//! - `place_beside`: a zoomed tab, the origin's or the terminal's, is
//!   refused before anything moves, as herdr refuses to move a pane into
//!   or out of one; so is a terminal in another workspace, which a move
//!   would give another id. From another tab, one `pane.move` beside the
//!   origin ([`put_beside`]). Within the origin's tab, which herdr refuses
//!   (`same_tab`), two: out to a new tab of its workspace, `focus:false`,
//!   then beside the origin. If that second move fails, the terminal is
//!   left in its tab of its own and it exits 1, with no way back. The
//!   daemon doesn't ask again until the tab page's windows change, as it
//!   counts the placing done once asked (SPI-1194): the terminal stays in
//!   that tab till then. Last, with `SIZE`, the `resize` below, since
//!   within one tab the room the terminal leaves goes to its neighbour.
//! - `resize` reads the terminal's tab with `pane.layout`, and its split
//!   tree from the split ids (`splits.rs`). The lowest split holding the
//!   terminal and `ORIGIN` gets the ratio that gives the terminal's part
//!   `SIZE` cells of content: each pane across it along the split has a
//!   frame of a cell on each side, as herdr's default borders draw a tab
//!   with a split, and a Neovim pane is on the alternate screen, where
//!   herdr keeps no scrollbar column. One `layout.set_split_ratio`, which
//!   lays the tab out again, resizing every pty in it. A zoom stays.

use std::time::Duration;

use serde_json::json;

use super::client::{Herdr, UNREADABLE, text};
use super::panes::{Beside, Side, move_pane, put_beside, ratio, tab_of};
use super::splits::{Axis, Node, tree};
use crate::providers::builtin::Given;

/// What `place_beside` and `resize` have, of their 2 s.
const MOVE_TIME: Duration = Duration::from_millis(1500);

/// The cells of a pane's frame along a split, both sides together, in a
/// tab with a split.
const FRAME: u16 = 2;

/// Moves the terminal beside the origin, or says why it can't.
pub(super) fn place_beside(given: &Given) -> Result<(), String> {
    let terminal = given.text("terminal")?;
    let origin = given.text("origin")?;
    let side = Side::of(given)?;
    let ratio = ratio(given)?;
    let size = given
        .var("size")
        .filter(|s| !s.is_empty())
        .map(|_| size(given))
        .transpose()?;
    if terminal == origin {
        return Err(format!("herdr pane {terminal} is {origin}"));
    }
    let herdr = Herdr::of(given, MOVE_TIME)?;
    let snapshot = herdr.call("session.snapshot", json!({}))?;
    let snapshot = &snapshot["snapshot"];
    let to = tab_of(snapshot, &origin)?;
    let from = tab_of(snapshot, &terminal)?;
    for layout in [to, from] {
        if layout["zoomed"] == true {
            return Err(format!("herdr tab {} is zoomed", text(layout, "tab_id")?));
        }
    }
    let tab = text(to, "tab_id")?;
    let workspace = text(to, "workspace_id")?;
    let its_workspace = text(from, "workspace_id")?;
    if its_workspace != workspace {
        return Err(format!(
            "herdr pane {terminal} is in workspace {its_workspace}, not {workspace} with \
             {origin}: moved there, it would get another id"
        ));
    }
    let focused = snapshot["focused_pane_id"].as_str();
    let beside = Beside {
        capability: "place_beside",
        origin: &origin,
        tab,
        side,
        ratio,
        focused,
    };
    // within one tab the room it leaves goes to its neighbour, which may
    // be the origin: sized after
    let size_it = |pane: &str| match size {
        Some(size) => size_against(
            &herdr,
            &Sizing {
                terminal: pane,
                origin: &origin,
                axis: side.axis,
                size,
            },
        ),
        None => Ok(()),
    };
    if text(from, "tab_id")? != tab {
        let pane = put_beside(&herdr, &terminal, &beside)?;
        return size_it(&pane);
    }
    // herdr moves no pane within its tab: out to a tab of its own first
    let out = move_pane(
        &herdr,
        &terminal,
        json!({ "type": "new_tab", "workspace_id": workspace }),
        false,
        |reason| format!("herdr didn't move pane {terminal} out of tab {tab}: {reason}"),
    )?;
    let pane = text(&out["pane"], "pane_id")?;
    let own = text(&out["pane"], "tab_id")?;
    // no way back: it stays in its tab of its own, until the daemon asks
    // again once the windows change (SPI-1194)
    let pane = put_beside(&herdr, pane, &beside)
        .map_err(|why| format!("{why}: pane {pane} is left in tab {own}"))?;
    size_it(&pane)
}

/// Sizes the terminal, or says why it can't.
pub(super) fn resize(given: &Given) -> Result<(), String> {
    let terminal = given.text("terminal")?;
    let origin = given.text("origin")?;
    let side = Side::of(given)?;
    let size = size(given)?;
    let herdr = Herdr::of(given, MOVE_TIME)?;
    let sizing = Sizing {
        terminal: &terminal,
        origin: &origin,
        axis: side.axis,
        size,
    };
    size_against(&herdr, &sizing)
}

/// A sizing of a terminal against the terminal across its split.
struct Sizing<'a> {
    terminal: &'a str,
    origin: &'a str,
    /// The way they must be split.
    axis: Axis,
    /// The cells of content the terminal gets along it.
    size: u16,
}

/// A split's new ratio, as `layout.set_split_ratio` takes it.
#[derive(Debug, PartialEq)]
struct SplitSetting {
    /// Its path from the root.
    path: Vec<bool>,
    /// Its first part's share.
    ratio: f64,
}

/// Sizes the terminal of `sizing` in its tab, or says why it can't.
fn size_against(herdr: &Herdr, sizing: &Sizing) -> Result<(), String> {
    let layout = herdr.call("pane.layout", json!({ "pane_id": sizing.terminal }))?;
    let layout = &layout["layout"];
    let tab = text(layout, "tab_id")?;
    let root = tree(layout)?;
    let SplitSetting { path, ratio } = plan(&root, sizing)?;
    herdr.call(
        "layout.set_split_ratio",
        json!({ "tab_id": tab, "path": path, "ratio": ratio }),
    )?;
    Ok(())
}

/// The setting of the lowest split of `root` holding the terminal and the
/// origin of `sizing`, which must be split along its axis, that gives the
/// terminal's part of it its cells of content; or why there's none.
fn plan(root: &Node, sizing: &Sizing) -> Result<SplitSetting, String> {
    let Sizing {
        terminal,
        origin,
        axis,
        size,
    } = *sizing;
    let Some(to_origin) = root.path_to(origin) else {
        return Err(format!(
            "herdr panes {terminal} and {origin} aren't in one tab"
        ));
    };
    let to_terminal = root.path_to(terminal).ok_or(UNREADABLE)?;
    let depth = to_terminal
        .iter()
        .zip(&to_origin)
        .take_while(|(a, b)| a == b)
        .count();
    let Some(Node::Split(split)) = root.at(&to_terminal[..depth]) else {
        return Err(format!("herdr pane {terminal} is {origin}"));
    };
    if split.axis != axis {
        let way = match axis {
            Axis::SideBySide => "side by side",
            Axis::Stacked => "stacked",
        };
        return Err(format!("herdr panes {terminal} and {origin} aren't {way}"));
    }
    let terminal_second = to_terminal[depth];
    let part = if terminal_second {
        &split.second
    } else {
        &split.first
    };
    let total = split.cells;
    if total < 2 {
        return Err(format!(
            "herdr panes {terminal} and {origin} have no room to share"
        ));
    }
    let wanted = size.saturating_add(FRAME.saturating_mul(part.panes_along(axis)));
    let wanted = wanted.clamp(1, total - 1);
    let first = if terminal_second {
        total - wanted
    } else {
        wanted
    };
    Ok(SplitSetting {
        path: split.path.clone(),
        ratio: f64::from(first) / f64::from(total),
    })
}

/// `SIZE`, cells, at least 1; past herdr's most, its most, as a size
/// past the room is held inside it.
fn size(given: &Given) -> Result<u16, String> {
    Ok(u16::try_from(given.cells("size")?).unwrap_or(u16::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(P1 / (P4 | P5)) | (P2 / P3)`, 74x29.
    fn nested() -> Node {
        tree(&json!({
            "tab_id": "w1:t1",
            "area": {"x": 0, "y": 0, "width": 74, "height": 29},
            "panes": [
                {"pane_id": "w1:p1", "rect": {"x": 0, "y": 0, "width": 44, "height": 15}},
                {"pane_id": "w1:p4", "rect": {"x": 0, "y": 15, "width": 13, "height": 14}},
                {"pane_id": "w1:p5", "rect": {"x": 13, "y": 15, "width": 31, "height": 14}},
                {"pane_id": "w1:p2", "rect": {"x": 44, "y": 0, "width": 30, "height": 12}},
                {"pane_id": "w1:p3", "rect": {"x": 44, "y": 12, "width": 30, "height": 17}},
            ],
            "splits": [
                {"id": "split_0_root", "direction": "right", "ratio": 0.6, "rect": {"x": 0, "y": 0, "width": 74, "height": 29}},
                {"id": "split_1_0", "direction": "down", "ratio": 0.5, "rect": {"x": 0, "y": 0, "width": 44, "height": 29}},
                {"id": "split_2_01", "direction": "right", "ratio": 0.3, "rect": {"x": 0, "y": 15, "width": 44, "height": 14}},
                {"id": "split_3_1", "direction": "down", "ratio": 0.4, "rect": {"x": 44, "y": 0, "width": 30, "height": 29}},
            ],
        }))
        .unwrap()
    }

    fn planned(
        root: &Node,
        terminal: &str,
        origin: &str,
        axis: Axis,
        size: u16,
    ) -> Result<SplitSetting, String> {
        plan(
            root,
            &Sizing {
                terminal,
                origin,
                axis,
                size,
            },
        )
    }

    fn setting(path: &[bool], first: u16, total: u16) -> Result<SplitSetting, String> {
        Ok(SplitSetting {
            path: path.to_vec(),
            ratio: f64::from(first) / f64::from(total),
        })
    }

    #[test]
    fn the_lowest_split_holding_both_gets_the_terminal_its_cells_and_its_frame() {
        let root = nested();
        // P5, right of P4 in their 44 cells: 20 and a frame of 2
        assert_eq!(
            planned(&root, "w1:p5", "w1:p4", Axis::SideBySide, 20),
            setting(&[false, true], 22, 44)
        );
        // P4, left of P5: the first part
        assert_eq!(
            planned(&root, "w1:p4", "w1:p5", Axis::SideBySide, 20),
            setting(&[false, true], 22, 44)
        );
        // P3, below P2 in 29 rows
        assert_eq!(
            planned(&root, "w1:p3", "w1:p2", Axis::Stacked, 10),
            setting(&[true], 17, 29)
        );
        // a size past the room is held inside 1..total - 1
        assert_eq!(
            planned(&root, "w1:p5", "w1:p4", Axis::SideBySide, 500),
            setting(&[false, true], 1, 44)
        );
        assert_eq!(
            planned(&root, "w1:p4", "w1:p5", Axis::SideBySide, 500),
            setting(&[false, true], 43, 44)
        );
    }

    #[test]
    fn across_a_part_of_several_panes_each_has_its_frame() {
        let root = nested();
        // P2 / P3, right of the rest: one pane across, 28 and 2
        assert_eq!(
            planned(&root, "w1:p2", "w1:p1", Axis::SideBySide, 28),
            setting(&[], 44, 74)
        );
        // P1 / (P4 | P5), left of P2: two panes across, 40 and 4
        assert_eq!(
            planned(&root, "w1:p1", "w1:p2", Axis::SideBySide, 40),
            setting(&[], 44, 74)
        );
        // stacked, P1 over P4 | P5 is one pane down each
        assert_eq!(
            planned(&root, "w1:p4", "w1:p1", Axis::Stacked, 10),
            setting(&[false], 17, 29)
        );
    }
}
