//! Every grid Neovim draws, built from its redraw events. With ext_multigrid
//! each window has its own grid; grid 1 holds what's left (statuslines of
//! split windows, the tabline). Also tracks where windows and the message
//! grid are.

use indexmap::IndexMap;

use super::grid::{Cell, Grid};
use super::style::{self, Attr, STATUSLINE_BASE, Style};
use crate::nvim::msgpack::{Decoder, Token};
use crate::nvim::rpc;

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct Grids {
    pub grids: IndexMap<u32, Grid>,
    /// Windows by grid id.
    pub wins: IndexMap<u32, Win>,
    pub style: Style,
    /// The grid the cursor is on.
    pub cursor_grid: u32,
    /// The message grid, drawn over grid 1 from `msg_row` down.
    pub msg_grid: Option<u32>,
    pub(crate) msg_row: u32,
    /// The highlight Neovim draws WinSeparator in, as `hl_group_set` says.
    pub separator_hl: u32,
    /// The highlights of StatusLine and StatusLineNC, likewise.
    pub statusline_hl: u32,
    pub statusline_nc_hl: u32,
    /// The statuslines neopane draws windows Neovim draws none for
    /// (`'laststatus'` 0), by grid: their cells as Neovim would draw them,
    /// as last evaluated, highlighted from `STATUSLINE_BASE`.
    pub statuslines: IndexMap<u32, Vec<Cell>>,
    /// The grids whose statusline changed since the renderer last drew it.
    pub statuslines_dirty: Vec<u32>,
}

impl Default for Grids {
    fn default() -> Self {
        Grids {
            grids: IndexMap::new(),
            wins: IndexMap::new(),
            style: Style::default(),
            cursor_grid: 1,
            msg_grid: None,
            msg_row: 0,
            separator_hl: 0,
            statusline_hl: 0,
            statusline_nc_hl: 0,
            statuslines: IndexMap::new(),
            statuslines_dirty: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)]
pub struct Win {
    /// Neovim's window handle; -1 for the popup menu.
    pub win: i64,
    pub kind: WinKind,
    /// Where it floats, for `WinKind::Float`.
    pub(crate) float: Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum WinKind {
    /// In the tab's split layout, positioned on grid 1.
    Ordinary,
    /// Outside the layout, for the UI to place.
    External,
    /// Floating over another grid, such as the popup menu.
    Float,
    /// An ordinary window on another tab page.
    Hidden,
}

/// A float's position, as `win_float_pos` gives it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Float {
    /// The grid it floats over, and the corner of the float at `row`, `col`.
    pub(crate) anchor_grid: u32,
    pub(crate) anchor: Anchor,
    pub(crate) row: f64,
    pub(crate) col: f64,
    pub(crate) zindex: u32,
    /// Takes the mouse; Neovim sets this for focusable floats.
    pub(crate) focusable: bool,
    /// Neovim's drawing order among equal zindexes.
    pub(crate) compindex: u32,
    /// Where Neovim put it on grid 1, kept inside the screen.
    pub(crate) screen: Option<[i32; 2]>,
}

impl Default for Float {
    fn default() -> Self {
        Float {
            anchor_grid: 1,
            anchor: Anchor::Nw,
            row: 0.0,
            col: 0.0,
            zindex: 50,
            focusable: true,
            compindex: 0,
            screen: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchor {
    Nw,
    Ne,
    Sw,
    Se,
}

/// A float placed over a base grid, in that grid's cells.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct Placed {
    pub grid: u32,
    pub row: i32,
    pub col: i32,
    pub(crate) zindex: u32,
    pub(crate) compindex: u32,
    /// On the screen (grid 1 or the message grid), not over a window.
    pub(crate) on_screen: bool,
    /// On the message grid, which shows at the bottom.
    pub(crate) on_msg: bool,
    /// The editor-relative float it hangs from, itself included; 0 if none.
    pub(crate) top: u32,
}

/// Where a float sits on the grid under it all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) root: u32,
    pub(crate) row: i32,
    pub(crate) col: i32,
    pub(crate) top: u32,
}

/// Most floats drawn over one pane.
pub(crate) const MAX_FLOATS: usize = 16;

impl Grids {
    /// Grid `id`, if it exists. (`get_mut` is the mutable twin.)
    pub fn get(&self, id: u32) -> Option<&Grid> {
        self.grids.get(&id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Grid> {
        self.grids.get_mut(&id)
    }

    /// The grid showing window `win`.
    pub fn grid_of(&self, win: i64) -> Option<u32> {
        for (&grid, w) in &self.wins {
            if w.win == win {
                return Some(grid);
            }
        }
        None
    }

    /// Sets the statuslines neopane draws: `attrs` are their highlights, and
    /// `lines` each window's grid and cells, whose `hl` is an index into
    /// `attrs`. They're kept highlighted from `STATUSLINE_BASE`. Replaces the
    /// last ones whole, marking those that changed. Whether any did.
    #[doc(hidden)]
    pub fn set_statuslines(
        &mut self,
        attrs: Vec<Attr>,
        mut lines: IndexMap<u32, Vec<Cell>>,
    ) -> bool {
        for cells in lines.values_mut() {
            for c in cells.iter_mut() {
                c.hl = STATUSLINE_BASE + c.hl.min(attrs.len().saturating_sub(1) as u32);
            }
        }
        let all = attrs != self.style.statusline_attrs;
        let mut changed = all || lines.len() != self.statuslines.len();
        for (grid, cells) in &lines {
            if all || self.statuslines.get(grid) != Some(cells) {
                changed = true;
                if !self.statuslines_dirty.contains(grid) {
                    self.statuslines_dirty.push(*grid);
                }
            }
        }
        self.style.statusline_attrs = attrs;
        self.statuslines = lines;
        changed
    }

    /// Forgets the statuslines of all grids but `keep`.
    pub(crate) fn keep_statuslines(&mut self, keep: &[u32]) {
        self.statuslines.retain(|g, _| keep.contains(g));
        self.statuslines_dirty.retain(|g| keep.contains(g));
    }

    /// Makes grid `grid` window `win`'s, floating on the screen with its
    /// top left at `row`, `col`, as `win_float_pos` would: for tests outside
    /// the crate, such as the golden ones.
    #[doc(hidden)]
    pub fn float_on_screen(&mut self, grid: u32, win: i64, row: i32, col: i32) {
        self.wins.insert(
            grid,
            Win {
                win,
                kind: WinKind::Float,
                float: Float {
                    screen: Some([row, col]),
                    ..Float::default()
                },
            },
        );
    }

    /// The window on `grid`.
    pub(crate) fn win_on(&self, grid: u32) -> Option<Win> {
        self.wins.get(&grid).copied()
    }

    /// The floats over grid `base`, and over the screen too if `screen`
    /// (floats on grid 1 and the message grid), lowest first. Floats hanging
    /// from a screen float in `skip` are left out. At most `MAX_FLOATS`: the
    /// top-most ones.
    pub fn floats_over(&self, base: u32, screen: bool, skip: &[u32]) -> Vec<Placed> {
        self.floats_over_with(base, screen, skip, &[])
    }

    /// `floats_over`, and the floats of the screen floats in `own` even
    /// without `screen`: float groups drawn in this pane though it isn't the
    /// current one (ADR 0010).
    pub(crate) fn floats_over_with(
        &self,
        base: u32,
        screen: bool,
        skip: &[u32],
        own: &[u32],
    ) -> Vec<Placed> {
        let mut out: Vec<Placed> = Vec::new();
        for (&id, w) in &self.wins {
            if w.kind != WinKind::Float {
                continue;
            }
            let Some(p) = self.place(id) else { continue };
            if p.top != 0 && skip.contains(&p.top) {
                continue;
            }
            let on_screen = p.root == 1 || Some(p.root) == self.msg_grid;
            let owned = p.root == 1 && p.top != 0 && own.contains(&p.top);
            if p.root != base && !(screen && on_screen) && !owned {
                continue;
            }
            out.push(Placed {
                grid: id,
                row: p.row,
                col: p.col,
                zindex: w.float.zindex,
                compindex: w.float.compindex,
                on_screen,
                on_msg: Some(p.root) == self.msg_grid,
                top: p.top,
            });
        }
        keep_top_floats(&mut out);
        out
    }

    /// Where float grid `id` sits on the grid under it all: floats can float over floats.
    pub(crate) fn place(&self, id: u32) -> Option<Place> {
        let w = self.wins.get(&id)?;
        if w.kind != WinKind::Float {
            return None;
        }
        let mut row: i32 = 0;
        let mut col: i32 = 0;
        let mut grid = id;
        let mut float = w.float;
        let mut top: u32 = 0;
        for _ in 0..8 {
            let g = self.get(grid)?;
            if float.anchor_grid == 1 {
                top = grid;
                if let Some(pos) = float.screen {
                    return Some(Place {
                        root: 1,
                        row: row + pos[0],
                        col: col + pos[1],
                        top,
                    });
                }
            }
            row += float.row.floor() as i32
                - if matches!(float.anchor, Anchor::Sw | Anchor::Se) {
                    g.height as i32
                } else {
                    0
                };
            col += float.col.floor() as i32
                - if matches!(float.anchor, Anchor::Ne | Anchor::Se) {
                    g.width as i32
                } else {
                    0
                };
            grid = float.anchor_grid;
            let Some(under) = self.wins.get(&grid) else {
                // the message grid sits on grid 1 at msg_row
                if Some(grid) == self.msg_grid {
                    return Some(Place {
                        root: grid,
                        row: row + self.msg_row as i32,
                        col,
                        top,
                    });
                }
                return Some(Place {
                    root: grid,
                    row,
                    col,
                    top,
                });
            };
            if under.kind != WinKind::Float {
                return Some(Place {
                    root: grid,
                    row,
                    col,
                    top,
                });
            }
            float = under.float;
        }
        None
    }

    /// Rows the message grid covers at the bottom of grid 1: the command
    /// line, or more while a long message scrolls up.
    pub fn msg_rows(&self) -> u32 {
        let Some(id) = self.msg_grid else { return 0 };
        let Some(screen) = self.get(1) else { return 0 };
        let Some(msg) = self.get(id) else { return 0 };
        screen.height.saturating_sub(self.msg_row).min(msg.height)
    }

    /// Applies a `redraw` notification's params. True if it ended a frame
    /// with `flush`, so it's time to draw.
    pub fn apply_redraw(&mut self, params: &mut Decoder<'_>) -> rpc::Result<bool> {
        let mut flushed = false;
        // [[name, args, args, ...], ...]
        let events = rpc::expect_array(params)?;
        for _ in 0..events {
            let len = rpc::expect_array(params)?;
            if len == 0 {
                return Err(rpc::Error::BadMessage);
            }
            let name = rpc::expect_str(params)?;
            let event = Event::from_name(name);
            for _ in 1..len {
                let Some(e) = event else {
                    rpc::skip(params)?;
                    continue;
                };
                let n = rpc::expect_array(params)?;
                let used = self.apply(e, params, n)?;
                for _ in used..n {
                    rpc::skip(params)?;
                }
                if e == Event::Flush {
                    flushed = true;
                }
            }
        }
        Ok(flushed)
    }

    /// One event's args, after their array header of `len`. Returns how many
    /// args it read.
    fn apply(&mut self, event: Event, d: &mut Decoder<'_>, len: u32) -> rpc::Result<u32> {
        match event {
            Event::GridResize => {
                if len < 3 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                let w = expect_int::<u32>(d)?;
                let h = expect_int::<u32>(d)?;
                self.grids.entry(id).or_default().resize(w, h);
                Ok(3)
            }
            Event::GridClear => {
                if len < 1 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                if let Some(g) = self.get_mut(id) {
                    g.clear();
                }
                Ok(1)
            }
            Event::GridLine => {
                if len < 4 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                let r = expect_int::<u32>(d)?;
                let col = expect_int::<u32>(d)?;
                if let Some(grid) = self.get_mut(id) {
                    grid.line(d, r, col)?;
                } else {
                    rpc::skip(d)?;
                }
                Ok(4)
            }
            Event::GridScroll => {
                if len < 7 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                let top = expect_int::<u32>(d)?;
                let bot = expect_int::<u32>(d)?;
                let left = expect_int::<u32>(d)?;
                let right = expect_int::<u32>(d)?;
                let rows = expect_int::<i64>(d)?;
                expect_int::<i64>(d)?; // cols, always 0
                if let Some(grid) = self.get_mut(id) {
                    grid.scroll(top, bot, left, right, rows)?;
                }
                Ok(7)
            }
            Event::GridCursorGoto => {
                if len < 3 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                let r = expect_int::<u32>(d)?;
                let c = expect_int::<u32>(d)?;
                self.cursor_grid = id;
                if let Some(g) = self.get_mut(id) {
                    g.cursor_row = r;
                    g.cursor_col = c;
                }
                Ok(3)
            }
            Event::GridDestroy => {
                if len < 1 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                self.grids.swap_remove(&id);
                self.wins.swap_remove(&id);
                self.statuslines.swap_remove(&id);
                Ok(1)
            }
            Event::WinPos | Event::WinExternalPos | Event::WinFloatPos => {
                if len < 2 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                let win = rpc::expect_handle(d)?;
                let kind = match event {
                    Event::WinPos => WinKind::Ordinary,
                    Event::WinExternalPos => WinKind::External,
                    _ => WinKind::Float,
                };
                if event != Event::WinFloatPos {
                    self.wins.insert(
                        id,
                        Win {
                            win,
                            kind,
                            float: Float::default(),
                        },
                    );
                    return Ok(2);
                }
                if len < 8 {
                    return Err(rpc::Error::BadMessage);
                }
                let anchor = match &lower2(rpc::expect_str(d)?) {
                    b"nw" => Anchor::Nw,
                    b"ne" => Anchor::Ne,
                    b"sw" => Anchor::Sw,
                    b"se" => Anchor::Se,
                    _ => Anchor::Nw,
                };
                let mut f = Float {
                    anchor,
                    ..Float::default()
                };
                f.anchor_grid = expect_int(d)?;
                f.row = expect_number(d)?;
                f.col = expect_number(d)?;
                f.focusable = rpc::expect_bool(d)?;
                f.zindex = expect_int(d)?;
                if len < 11 {
                    self.wins.insert(
                        id,
                        Win {
                            win,
                            kind,
                            float: f,
                        },
                    );
                    return Ok(8);
                }
                f.compindex = expect_int(d)?;
                let sr = expect_int::<i32>(d)?;
                let sc = expect_int::<i32>(d)?;
                f.screen = Some([sr, sc]);
                self.wins.insert(
                    id,
                    Win {
                        win,
                        kind,
                        float: f,
                    },
                );
                Ok(11)
            }
            Event::WinHide => {
                if len < 1 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                if let Some(w) = self.wins.get_mut(&id) {
                    w.kind = WinKind::Hidden;
                }
                Ok(1)
            }
            Event::WinClose => {
                if len < 1 {
                    return Err(rpc::Error::BadMessage);
                }
                let id = expect_int::<u32>(d)?;
                self.wins.swap_remove(&id);
                Ok(1)
            }
            Event::MsgSetPos => {
                if len < 2 {
                    return Err(rpc::Error::BadMessage);
                }
                self.msg_grid = Some(expect_int(d)?);
                self.msg_row = expect_int(d)?;
                Ok(2)
            }
            Event::HlAttrDefine => self.style.apply(style::Event::HlAttrDefine, d, len),
            Event::HlGroupSet => {
                if len < 2 {
                    return Err(rpc::Error::BadMessage);
                }
                let name = rpc::expect_str(d)?;
                let which = match name {
                    b"WinSeparator" => Some(&mut self.separator_hl),
                    b"StatusLine" => Some(&mut self.statusline_hl),
                    b"StatusLineNC" => Some(&mut self.statusline_nc_hl),
                    _ => None,
                };
                let hl = expect_int::<u32>(d)?;
                if let Some(at) = which {
                    *at = hl;
                }
                Ok(2)
            }
            Event::DefaultColorsSet => self.style.apply(style::Event::DefaultColorsSet, d, len),
            Event::ModeInfoSet => self.style.apply(style::Event::ModeInfoSet, d, len),
            Event::ModeChange => self.style.apply(style::Event::ModeChange, d, len),
            Event::BusyStart => self.style.apply(style::Event::BusyStart, d, len),
            Event::BusyStop => self.style.apply(style::Event::BusyStop, d, len),
            Event::Flush => Ok(0),
        }
    }
}

/// Sorts lowest first, as Neovim stacks them, and keeps the top-most
/// `MAX_FLOATS`: with more floats than that, it's the lowest that go.
pub(crate) fn keep_top_floats(placed: &mut Vec<Placed>) {
    placed.sort_by_key(|p| (p.zindex, p.compindex));
    let extra = placed.len().saturating_sub(MAX_FLOATS);
    placed.drain(..extra);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    GridResize,
    GridClear,
    GridLine,
    GridScroll,
    GridCursorGoto,
    GridDestroy,
    WinPos,
    WinExternalPos,
    WinFloatPos,
    WinHide,
    WinClose,
    MsgSetPos,
    HlAttrDefine,
    HlGroupSet,
    DefaultColorsSet,
    ModeInfoSet,
    ModeChange,
    BusyStart,
    BusyStop,
    Flush,
}

impl Event {
    /// The event named by a redraw event's name, as `std.meta.stringToEnum`.
    fn from_name(name: &[u8]) -> Option<Event> {
        Some(match name {
            b"grid_resize" => Event::GridResize,
            b"grid_clear" => Event::GridClear,
            b"grid_line" => Event::GridLine,
            b"grid_scroll" => Event::GridScroll,
            b"grid_cursor_goto" => Event::GridCursorGoto,
            b"grid_destroy" => Event::GridDestroy,
            b"win_pos" => Event::WinPos,
            b"win_external_pos" => Event::WinExternalPos,
            b"win_float_pos" => Event::WinFloatPos,
            b"win_hide" => Event::WinHide,
            b"win_close" => Event::WinClose,
            b"msg_set_pos" => Event::MsgSetPos,
            b"hl_attr_define" => Event::HlAttrDefine,
            b"hl_group_set" => Event::HlGroupSet,
            b"default_colors_set" => Event::DefaultColorsSet,
            b"mode_info_set" => Event::ModeInfoSet,
            b"mode_change" => Event::ModeChange,
            b"busy_start" => Event::BusyStart,
            b"busy_stop" => Event::BusyStop,
            b"flush" => Event::Flush,
            _ => return None,
        })
    }
}

/// "NW" as "nw"; anything else as "??".
fn lower2(s: &[u8]) -> [u8; 2] {
    if s.len() != 2 {
        return *b"??";
    }
    [s[0].to_ascii_lowercase(), s[1].to_ascii_lowercase()]
}

/// A float or an int, as Neovim sends positions.
fn expect_number(d: &mut Decoder<'_>) -> rpc::Result<f64> {
    match rpc::next_token(d)? {
        Token::Float(f) => Ok(f),
        Token::Int(n) => Ok(n as f64),
        Token::Uint(n) => Ok(n as f64),
        _ => Err(rpc::Error::BadMessage),
    }
}

fn expect_int<T: TryFrom<i64>>(d: &mut Decoder<'_>) -> rpc::Result<T> {
    T::try_from(rpc::expect_int(d)?).map_err(|_| rpc::Error::BadMessage)
}
