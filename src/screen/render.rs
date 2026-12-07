//! Draws a `Grid`'s dirty rows to a terminal as escape sequences.
//! Follows Neovim's own TUI (`tui_flush` in src/nvim/tui/tui.c): trailing
//! blanks are cleared with EL instead of printed, and scrolls are repeated
//! with a scroll region (DECSTBM) instead of redrawing every moved row.

use std::io::Write;

use super::grid::{Cell, Grid};
use super::style::{Attr, CursorMode, Shape, Style, Underline};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct Cursor {
    pub row: u32,
    pub col: u32,
}

/// One frame of `grid` filling the terminal: the dirty rows, then the
/// cursor, inside synchronized output so the terminal shows it all at once.
/// Clears `grid.dirty`.
#[doc(hidden)]
pub fn frame(grid: &mut Grid, style: &Style, w: &mut Vec<u8>) {
    begin(w);
    replay_scrolls(grid, 0, w);
    let mut current: Option<u32> = None;
    for r in grid.dirty.iter() {
        draw_row(
            grid.row(r as u32),
            style,
            r as u32,
            grid.width,
            w,
            &mut current,
        );
    }
    grid.dirty.unset_all();
    end(
        style,
        Some(Cursor {
            row: grid.cursor_row,
            col: grid.cursor_col,
        }),
        w,
    );
}

/// Starts a frame: synchronized output on, cursor hidden while drawing.
pub(crate) fn begin(w: &mut Vec<u8>) {
    w.extend_from_slice(b"\x1b[?2026h\x1b[?25l");
}

/// Repeats the grid's pending scrolls with scroll regions, then forgets them.
/// The grid must sit at the terminal's top left.
pub(crate) fn replay_scrolls(grid: &mut Grid, offset: u32, w: &mut Vec<u8>) {
    let scrolls = grid.pending_scrolls();
    if scrolls.is_empty() {
        return;
    }
    // SU and SD fill with the current background
    w.extend_from_slice(b"\x1b[0m");
    for s in scrolls {
        write!(w, "\x1b[{};{}r", s.top + 1 + offset, s.bot + offset).unwrap();
        if s.rows > 0 {
            write!(w, "\x1b[{}S", s.rows).unwrap();
        } else {
            write!(w, "\x1b[{}T", -s.rows).unwrap();
        }
    }
    w.extend_from_slice(b"\x1b[r");
    grid.scrolls_len = 0;
}

/// Ends a frame: the cursor where it belongs, or left hidden if None.
pub(crate) fn end(style: &Style, cursor: Option<Cursor>, w: &mut Vec<u8>) {
    if let Some(c) = cursor {
        if let Some(m) = style.cursor_mode() {
            write_cursor_style(m, w);
        }
        write!(w, "\x1b[0m\x1b[{};{}H", c.row + 1, c.col + 1).unwrap();
        if !style.busy {
            w.extend_from_slice(b"\x1b[?25h");
        }
    } else {
        w.extend_from_slice(b"\x1b[0m");
    }
    w.extend_from_slice(b"\x1b[?2026l");
}

/// DECSCUSR: 1 block, 3 underline, 5 bar; one more for steady.
fn write_cursor_style(m: CursorMode, w: &mut Vec<u8>) {
    let shape: u8 = match m.shape {
        Shape::Block => 1,
        Shape::Horizontal => 3,
        Shape::Vertical => 5,
    };
    write!(w, "\x1b[{} q", shape + u8::from(!m.blink)).unwrap();
}

/// Draws `row` at terminal row `r`, cut at `cols` columns. `current` is the
/// SGR the terminal has, None if unknown.
pub(crate) fn draw_row(
    row: &[Cell],
    style: &Style,
    r: u32,
    cols: u32,
    w: &mut Vec<u8>,
    current: &mut Option<u32>,
) {
    let cells = &row[0..row.len().min(cols as usize)];
    write!(w, "\x1b[{};1H", r + 1).unwrap();
    if cells.is_empty() {
        return clear_to_end(style, w, current);
    }

    // trailing blanks in the last cell's highlight are cleared, not printed
    let clear_hl = cells[cells.len() - 1].hl;
    let mut clear_col = cells.len();
    if can_clear(style, clear_hl) {
        while clear_col > 0 && is_blank(&cells[clear_col - 1], clear_hl) {
            clear_col -= 1;
        }
    }

    for (c, cell) in cells[0..clear_col].iter().enumerate() {
        // the right half of a wide char: the terminal already moved past it
        if cell.len == 0 {
            continue;
        }
        set_hl(style, cell.hl, w, current);
        // a wide char cut in half at the edge would wrap
        let cut = c + 1 == cells.len() && cells.len() < row.len() && row[c + 1].len == 0;
        w.extend_from_slice(if cut { b" " } else { cell.str() });
    }
    if clear_col < cells.len() {
        // EL fills with the current background
        set_hl(style, clear_hl, w, current);
        w.extend_from_slice(b"\x1b[K");
    } else if (cells.len() as u32) < cols {
        // past a grid narrower than the terminal
        clear_to_end(style, w, current);
    }
}

/// Blanks terminal row `r` in the default colors.
pub(crate) fn clear_row(style: &Style, r: u32, w: &mut Vec<u8>, current: &mut Option<u32>) {
    write!(w, "\x1b[{};1H", r + 1).unwrap();
    clear_to_end(style, w, current);
}

fn clear_to_end(style: &Style, w: &mut Vec<u8>, current: &mut Option<u32>) {
    set_hl(style, 0, w, current);
    w.extend_from_slice(b"\x1b[K");
}

/// EL keeps only the background, so nothing else may show on a blank.
fn can_clear(style: &Style, hl: u32) -> bool {
    let a = style.attr(hl);
    !a.reverse && !a.strikethrough && !a.overline && a.underline == Underline::None
}

fn is_blank(cell: &Cell, hl: u32) -> bool {
    cell.hl == hl && cell.str() == b" "
}

pub(crate) fn set_hl(style: &Style, hl: u32, w: &mut Vec<u8>, current: &mut Option<u32>) {
    if *current == Some(hl) {
        return;
    }
    *current = Some(hl);
    write_sgr(&style.attr(hl), style, w);
}

/// One SGR sequence that resets, then sets everything in `attr`. Colors an
/// `attr` leaves null use the style's defaults; if those are null too, the
/// terminal's own (from ext_termcolors).
pub(crate) fn write_sgr(attr: &Attr, style: &Style, w: &mut Vec<u8>) {
    w.extend_from_slice(b"\x1b[0");
    if attr.bold {
        w.extend_from_slice(b";1");
    }
    if attr.dim {
        w.extend_from_slice(b";2");
    }
    if attr.italic {
        w.extend_from_slice(b";3");
    }
    if attr.blink {
        w.extend_from_slice(b";5");
    }
    if attr.reverse {
        w.extend_from_slice(b";7");
    }
    if attr.conceal {
        w.extend_from_slice(b";8");
    }
    if attr.strikethrough {
        w.extend_from_slice(b";9");
    }
    if attr.overline {
        w.extend_from_slice(b";53");
    }
    w.extend_from_slice(match attr.underline {
        Underline::None => b"",
        Underline::Single => b";4",
        Underline::Double => b";4:2",
        Underline::Curl => b";4:3",
        Underline::Dotted => b";4:4",
        Underline::Dashed => b";4:5",
    });
    write_color(w, 38, attr.fg.or(style.default_fg));
    write_color(w, 48, attr.bg.or(style.default_bg));
    if attr.underline != Underline::None {
        write_color(w, 58, attr.sp.or(style.default_sp));
    }
    w.push(b'm');
}

/// `;38;2;r;g;b` and friends; nothing for None, which the reset covers.
fn write_color(w: &mut Vec<u8>, prefix: u8, color: Option<u32>) {
    let Some(c) = color else { return };
    write!(
        w,
        ";{};2;{};{};{}",
        prefix,
        c >> 16,
        (c >> 8) & 0xff,
        c & 0xff
    )
    .unwrap();
}
