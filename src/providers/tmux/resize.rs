//! `resize` and `place_beside`: sizing a terminal against the terminal
//! across its split, from tmux's layout tree (`window_layout.rs`).
//!
//! `resize-pane -x/-y` on a pane resizes the cell holding it in its
//! nearest split of that kind, against the next cell, or the one before if
//! it is the last. So to move the border between two cells of a split,
//! resize a pane of the first one that has no split of that kind between
//! it and the split, to the first cell's new size; failing that, one of
//! the second, if it is the last, to its own. Where neither has such a
//! pane, no single `resize-pane` moves that border: `resize` fails. A
//! `select-layout` of the whole window is the way past it, not taken yet.
//!
//! - `resize`: the terminal's cell in the deepest split holding it and
//!   `ORIGIN` gets `SIZE` cells, by the border it shares with the cell
//!   toward `ORIGIN`: the one `ORIGIN` is in, when they are next to each
//!   other.
//! - `place_beside`: `join-pane -d`, `-h` or `-v` and `-b` from
//!   `DIRECTION`, `-l SIZE`, the terminal from where it is to beside
//!   `ORIGIN`, without focusing it; then the `resize`, since within one
//!   window the room the terminal leaves goes to its neighbour, which may
//!   be itself.
//!
//! Both unzoom the window, as tmux's own commands do; the layout read is
//! the unzoomed one either way.

use super::panes::pane_id;
use super::server::Server;
use super::window_layout::{Cell, Kind, Split, parse};
use crate::providers::builtin::Given;

/// Sizes the terminal, or says why it can't.
pub(super) fn resize(given: &Given) -> Result<(), String> {
    let server = Server::of(given)?;
    let ask = Asked::of(given)?;
    ask.resize(&server)
}

/// Moves the terminal beside the origin and sizes it, or says why not.
pub(super) fn place_beside(given: &Given) -> Result<(), String> {
    let server = Server::of(given)?;
    let ask = Asked::of(given)?;
    let axis = match ask.split {
        Split::SideBySide => "-h",
        Split::Stacked => "-v",
    };
    let size = ask.size.to_string();
    let mut args = vec!["join-pane", "-d", axis];
    if ask.before {
        args.push("-b");
    }
    args.extend(["-l", &size, "-s", &ask.terminal, "-t", &ask.origin]);
    server.run(&args)?;
    ask.resize(&server)
}

/// What `resize` and `place_beside` are given.
struct Asked {
    terminal: String,
    origin: String,
    split: Split,
    /// The terminal goes left of or above `origin`.
    before: bool,
    size: u32,
}

impl Asked {
    fn of(given: &Given) -> Result<Asked, String> {
        let terminal = pane_id(given, "terminal")?;
        let origin = pane_id(given, "origin")?;
        let direction = given.var("direction").unwrap_or_default();
        let (split, before) = match direction.as_slice() {
            b"left" => (Split::SideBySide, true),
            b"right" => (Split::SideBySide, false),
            b"up" => (Split::Stacked, true),
            b"down" => (Split::Stacked, false),
            other => {
                return Err(format!(
                    "DIRECTION {:?} isn't left, right, up or down",
                    String::from_utf8_lossy(other)
                ));
            }
        };
        let size = given.cells("size")?;
        Ok(Asked {
            terminal,
            origin,
            split,
            before,
            size,
        })
    }

    fn resize(&self, server: &Server) -> Result<(), String> {
        let layout = server.run(&[
            "display-message",
            "-p",
            "-t",
            &self.terminal,
            "#{window_layout}",
        ])?;
        let tree = parse(&String::from_utf8_lossy(&layout))?;
        let step = plan(&tree, &self.terminal, &self.origin, self.split, self.size)?;
        let flag = match self.split {
            Split::SideBySide => "-x",
            Split::Stacked => "-y",
        };
        server.run(&[
            "resize-pane",
            "-t",
            &step.pane,
            flag,
            &step.cells.to_string(),
        ])?;
        Ok(())
    }
}

/// The `resize-pane` that sizes a terminal: pane `pane` to `cells` along
/// the split.
#[derive(Debug, PartialEq)]
struct Step {
    pane: String,
    cells: u32,
}

/// The step that gives `terminal`'s cell `size` cells along `split`, in
/// the deepest split of `root` holding it and `origin`, by the border
/// toward `origin`; or why there's none.
fn plan(
    root: &Cell,
    terminal: &str,
    origin: &str,
    split: Split,
    size: u32,
) -> Result<Step, String> {
    let (Some(to_terminal), Some(to_origin)) = (path(root, terminal), path(root, origin)) else {
        return Err(format!("{terminal} and {origin} aren't in one window"));
    };
    let depth = to_terminal
        .iter()
        .zip(&to_origin)
        .take_while(|(a, b)| a == b)
        .count();
    if depth == to_terminal.len() || depth == to_origin.len() {
        return Err(format!("{terminal} is {origin}"));
    }
    let mut shared = root;
    for &i in &to_terminal[..depth] {
        let Kind::Split(_, cells) = &shared.kind else {
            unreachable!("a path goes through splits")
        };
        shared = &cells[i];
    }
    let Kind::Split(kind, cells) = &shared.kind else {
        unreachable!("two panes share a split")
    };
    if *kind != split {
        let way = match split {
            Split::SideBySide => "side by side",
            Split::Stacked => "stacked",
        };
        return Err(format!("{terminal} and {origin} aren't split {way}"));
    }
    let tiled: Vec<&Cell> = cells.iter().filter(|c| !c.floating).collect();
    let at = |i: usize| tiled.iter().position(|c| std::ptr::eq(*c, &cells[i]));
    let (Some(t), Some(o)) = (at(to_terminal[depth]), at(to_origin[depth])) else {
        return Err(format!("{terminal} or {origin} floats"));
    };
    // the border between `before` and the cell after it
    let (before, terminal_first) = if o < t { (t - 1, false) } else { (t, true) };
    let (first, second) = (tiled[before], tiled[before + 1]);
    let total = first.size(split) + second.size(split);
    if total < 2 {
        return Err(format!("{terminal} and {origin} have no room to share"));
    }
    let size = size.clamp(1, total - 1);
    let (first_size, second_size) = if terminal_first {
        (size, total - size)
    } else {
        (total - size, size)
    };
    if let Some(pane) = reachable(first, split) {
        return Ok(Step {
            pane: pane.into(),
            cells: first_size,
        });
    }
    let last = before + 2 == tiled.len();
    if let Some(pane) = reachable(second, split).filter(|_| last) {
        return Ok(Step {
            pane: pane.into(),
            cells: second_size,
        });
    }
    Err(format!(
        "no pane's resize moves the border between {terminal} and {origin}: \
         each has a split of the same kind of its own"
    ))
}

/// The indices from `cell` down to pane `id`.
fn path(cell: &Cell, id: &str) -> Option<Vec<usize>> {
    match &cell.kind {
        Kind::Pane(p) => (p == id).then(Vec::new),
        Kind::Split(_, cells) => cells.iter().enumerate().find_map(|(i, c)| {
            let mut rest = path(c, id)?;
            rest.insert(0, i);
            Some(rest)
        }),
    }
}

/// A tiled pane of `cell` with no split of kind `split` between it and
/// `cell`'s parent, so its `resize-pane` resizes `cell`.
fn reachable(cell: &Cell, split: Split) -> Option<&str> {
    match &cell.kind {
        Kind::Pane(id) => Some(id),
        Kind::Split(kind, _) if *kind == split => None,
        Kind::Split(_, cells) => cells
            .iter()
            .filter(|c| !c.floating)
            .find_map(|c| reachable(c, split)),
    }
}
