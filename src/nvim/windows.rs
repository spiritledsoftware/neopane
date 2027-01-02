//! Windows as panes, Neovim's side: `windows.lua` keeps every window except
//! a hidden anchor external and reports the current window. These calls
//! write requests; the caller flushes.

use super::msgpack::{self, Decoder};
use super::nvim::Nvim;
use super::rpc;
use crate::attach::OpenFile;
use crate::name::{self, NAME};
use crate::screen::grid::Cell;
use crate::screen::style::{self, Attr};

const LUA: &str = include_str!("windows.lua");

/// Installs the Lua on our channel `chan` and makes the current window
/// external at `cols` x `rows`; when a float is current, the window under it
/// instead. Its response is `[first window, anchor, throwaway]`.
#[doc(hidden)]
pub fn setup(nvim: &mut Nvim, chan: i64, cols: u32, rows: u32) -> u32 {
    let id = nvim.exec_lua(LUA, 5);
    msgpack::write_str(nvim.writer(), NAME);
    msgpack::write_str(nvim.writer(), name::title());
    msgpack::write_int(nvim.writer(), chan);
    msgpack::write_int(nvim.writer(), cols);
    msgpack::write_int(nvim.writer(), rows);
    id
}

/// Makes ordinary window `win` external at `cols` x `rows`; anchors stay.
#[doc(hidden)]
pub fn adopt(nvim: &mut Nvim, win: i64, cols: u32, rows: u32) {
    nvim.exec_lua(&format!("{NAME}.adopt(...)"), 3);
    msgpack::write_int(nvim.writer(), win);
    msgpack::write_int(nvim.writer(), cols.max(1));
    msgpack::write_int(nvim.writer(), rows.max(1));
}

/// Sizes external window `win` to fill `cols` x `rows`, its statusline included.
#[doc(hidden)]
pub fn size(nvim: &mut Nvim, win: i64, cols: u32, rows: u32) {
    nvim.exec_lua(&format!("{NAME}.size(...)"), 3);
    msgpack::write_int(nvim.writer(), win);
    msgpack::write_int(nvim.writer(), cols.max(1));
    msgpack::write_int(nvim.writer(), rows.max(1));
}

/// Fits every `'tabline'` to the tabline width `cols`, the tabline panes'
/// columns, while that's narrower than Neovim's screen; None while it isn't.
/// An empty one is neopane's copy of the built-in tabline, laid out to it.
pub(crate) fn set_tabline_width(nvim: &mut Nvim, cols: Option<u32>) {
    nvim.exec_lua(&format!("{NAME}.set_tabline_width(...)"), 1);
    match cols {
        Some(c) => msgpack::write_int(nvim.writer(), c),
        None => msgpack::write_nil(nvim.writer()),
    }
}

/// Fits the floats hanging from editor floats `tops` to `w` x `h` at `row`,
/// `col`; `cur` is where they are now: row, col, width, height.
/// Returns the request's id.
pub(crate) fn place_group(
    nvim: &mut Nvim,
    tops: &[i64],
    row: i32,
    col: i32,
    w: u32,
    h: u32,
    cur: [i64; 4],
) -> u32 {
    let id = nvim.exec_lua(&format!("{NAME}.place_group(...)"), 6);
    let wr = nvim.writer();
    msgpack::write_array_header(wr, tops.len() as u32);
    for &t in tops {
        msgpack::write_int(wr, t);
    }
    msgpack::write_int(wr, row);
    msgpack::write_int(wr, col);
    msgpack::write_int(wr, w.max(1));
    msgpack::write_int(wr, h.max(1));
    msgpack::write_array_header(wr, 4);
    for v in cur {
        msgpack::write_int(wr, v);
    }
    id
}

/// Closes `win`, keeping unsaved changes in its buffer.
pub(crate) fn close(nvim: &mut Nvim, win: i64) {
    nvim.exec_lua(&format!("{NAME}.close(...)"), 1);
    msgpack::write_int(nvim.writer(), win);
}

/// Makes `win` Neovim's current window, its home tab page first if that
/// isn't current, in one request. Returns the request's id.
pub(crate) fn go_to(nvim: &mut Nvim, win: i64) -> u32 {
    let id = nvim.exec_lua(&format!("{NAME}.go(...)"), 1);
    msgpack::write_int(nvim.writer(), win);
    id
}

/// Asks for the windows a self-attached pane could take; `parse_windows`
/// reads the response.
pub(crate) fn list_windows(nvim: &mut Nvim) -> u32 {
    nvim.exec_lua(&format!("return {NAME}.windows()"), 0)
}

/// A self-attached pane takes unshown window `win` at `cols` x `rows`,
/// which becomes current. The response is `win`, or 0 if it's gone.
pub(crate) fn show(nvim: &mut Nvim, win: i64, cols: u32, rows: u32) -> u32 {
    let id = nvim.exec_lua(&format!("return {NAME}.show(...)"), 3);
    msgpack::write_int(nvim.writer(), win);
    msgpack::write_int(nvim.writer(), cols.max(1));
    msgpack::write_int(nvim.writer(), rows.max(1));
    id
}

/// Opens a self-attached pane's new window at `cols` x `rows`, current, in
/// the current tab page: on `file`, with the cursor on its line if given,
/// else as `:split` would. It notes the window (`Note::Opened`) as it makes
/// it; the response is the window too.
pub(crate) fn open(
    nvim: &mut Nvim,
    file: Option<(&[u8], Option<u32>)>,
    cols: u32,
    rows: u32,
) -> u32 {
    let id = nvim.exec_lua(&format!("return {NAME}.open(...)"), 4);
    let w = nvim.writer();
    let (file, line) = match file {
        Some((f, l)) => (Some(f), l),
        None => (None, None),
    };
    match file {
        Some(f) => msgpack::write_str(w, f),
        None => msgpack::write_nil(w),
    }
    match line {
        Some(l) => msgpack::write_int(w, l),
        None => msgpack::write_nil(w),
    }
    msgpack::write_int(w, cols.max(1));
    msgpack::write_int(w, rows.max(1));
    id
}

/// `list_windows`' response: the current window, then the windows a pane
/// could show, by tab page and window order.
pub(crate) fn parse_windows(result: &mut Decoder<'_>) -> rpc::Result<(i64, Vec<i64>)> {
    let n = rpc::expect_array(result)?;
    if n == 0 {
        return Err(rpc::Error::BadMessage);
    }
    let current = rpc::expect_int(result)?;
    let mut wins = Vec::with_capacity(n as usize - 1);
    for _ in 1..n {
        wins.push(rpc::expect_int(result)?);
    }
    Ok((current, wins))
}

/// Tells Neovim the windows panes show: `<C-w>w`, `<C-w>W` and `<C-w>p`
/// step only through those, and floats.
pub(crate) fn panes_show(nvim: &mut Nvim, wins: &[i64]) {
    nvim.exec_lua(&format!("{NAME}.panes_show(...)"), 1);
    write_wins(nvim, wins);
}

/// Runs the buffer-local `VimResized` autocommands of each of floats `wins`
/// again, with its window current: Neovim's screen grew back to its layout
/// area's size while another window was current, and pickers such as
/// Telescope's listen only on their own buffers (ADR 0010). Global ones,
/// which Neovim ran, aren't. A window that closed is skipped.
pub(crate) fn resized_again(nvim: &mut Nvim, wins: &[i64]) {
    nvim.exec_lua(&format!("{NAME}.resized_again(...)"), 1);
    write_wins(nvim, wins);
}

/// Asks for the statuslines Neovim would draw windows `wins`, which at
/// `'laststatus'` 0 it draws none for: their text and highlights, as wide as
/// each window. `parse_statuslines` reads the response.
pub(crate) fn statuslines(nvim: &mut Nvim, wins: &[i64]) -> u32 {
    let id = nvim.exec_lua(&format!("return {NAME}.statuslines(...)"), 1);
    write_wins(nvim, wins);
    id
}

/// The statuslines `statuslines` answers: their highlights, and each window's
/// cells, as many as it is wide, whose `hl` is an index into `attrs`. A
/// window that's gone has none.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Statuslines {
    pub(crate) attrs: Vec<Attr>,
    pub(crate) lines: Vec<(i64, Vec<Cell>)>,
}

/// `statuslines`' response.
pub(crate) fn parse_statuslines(result: &mut Decoder<'_>) -> rpc::Result<Statuslines> {
    // [attrs, [[win, [[text, attr], ...]], ...]]
    if rpc::expect_array(result)? < 2 {
        return Err(rpc::Error::BadMessage);
    }
    let n = rpc::expect_array(result)?;
    let mut attrs = Vec::with_capacity(n as usize);
    for _ in 0..n {
        attrs.push(style::read_attr(result)?);
    }
    let n = rpc::expect_array(result)?;
    let mut lines = Vec::with_capacity(n as usize);
    for _ in 0..n {
        if rpc::expect_array(result)? < 2 {
            return Err(rpc::Error::BadMessage);
        }
        let win = rpc::expect_handle(result)?;
        let n = rpc::expect_array(result)?;
        let mut cells = Vec::with_capacity(n as usize);
        for _ in 0..n {
            if rpc::expect_array(result)? < 2 {
                return Err(rpc::Error::BadMessage);
            }
            let text = rpc::expect_str(result)?;
            let hl = rpc::expect_int(result)?;
            if hl < 0 || hl as usize >= attrs.len() {
                return Err(rpc::Error::BadMessage);
            }
            cells.push(Cell::init(text, hl as u32));
        }
        lines.push((win, cells));
    }
    Ok(Statuslines { attrs, lines })
}

fn write_wins(nvim: &mut Nvim, wins: &[i64]) {
    let wr = nvim.writer();
    msgpack::write_array_header(wr, wins.len() as u32);
    for &w in wins {
        msgpack::write_int(wr, w);
    }
}

/// Tells Neovim the screen floats of the float groups with float group
/// panes, a list per group: each, with the floats hanging from it, moves into
/// whichever tab page is current, and still belongs to the one its group
/// opened in.
pub(crate) fn carry(nvim: &mut Nvim, groups: &[Vec<i64>]) {
    nvim.exec_lua(&format!("{NAME}.carry(...)"), 1);
    msgpack::write_array_header(nvim.writer(), groups.len() as u32);
    for g in groups {
        write_wins(nvim, g);
    }
}

/// Tells Neovim the windows of each pane holding several tab pages: `gt` and
/// the like go to the tab page's window last current in the current pane
/// (ADR 0011).
pub(crate) fn panes_hold(nvim: &mut Nvim, panes: &[Vec<i64>]) {
    nvim.exec_lua(&format!("{NAME}.panes_hold(...)"), 1);
    msgpack::write_array_header(nvim.writer(), panes.len() as u32);
    for p in panes {
        write_wins(nvim, p);
    }
}

/// Asks for our channel id: the response to the returned id starts with it.
#[doc(hidden)]
pub fn ask_channel(nvim: &mut Nvim) -> u32 {
    nvim.request("nvim_get_api_info", 0)
}

/// What the Lua tells the daemon.
// A layout is held inline; see `Layout`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub enum Note {
    /// The current window is now this one.
    Current(i64),
    /// This window is closing and reopening; keep its pane for the new one.
    Reopen(i64),
    /// The window that reopened `old`, which gets its pane.
    Reopened { old: i64, new: i64 },
    /// A new window, and where Neovim put it.
    Split(Split),
    /// The current window is now this float.
    Float(i64),
    /// The window `open` made, sent before anything can flush a redraw that
    /// shows it: the self-attached pane that asked shows it.
    Opened(i64),
    /// This float was just entered; sent before the redraw that shows it.
    Entered(i64),
    /// The tabline's rows at the top of the screen.
    Tabline(i64),
    /// Neovim's 'cmdheight' in the current tab page: the rows at the bottom of
    /// the screen it keeps for messages and the command line. Never negative.
    Cmdheight(i64),
    /// `<C-w>h/j/k/l` was typed: Rex knows where the panes sit, not Neovim.
    Direction(Move),
    /// Where the windows of a tab page sit in it.
    Layout(Layout),
    /// The options a pane layout splits and closes windows by.
    Options(SplitOptions),
    /// Neovim sized window `win` itself, as `:resize` does, to `cols` x
    /// `rows`, its statusline included; 0 for a way it didn't size it. Told
    /// as it's made external too, for a size asked before.
    Resized { win: i64, cols: u32, rows: u32 },
    /// The unsaved changes: the full names of the buffers `:qa` would refuse
    /// to quit over, empty for an unnamed one. Told when they change, and at
    /// the SafeState after `unsaved_at_safe_state` as answer `ask`, else 0.
    Unsaved { files: Vec<Vec<u8>>, ask: u32 },
    /// Neovim's global working directory, `getcwd(-1, -1)`: told at start
    /// and when it changes.
    Cwd(Vec<u8>),
    /// The ptys of Neovim's running `:terminal` jobs, sorted: told as they
    /// open and close.
    Terminals(Vec<Vec<u8>>),
    /// Waited file buffer `buf` is done with: no window shows it, or it
    /// was unloaded or deleted. `by_pane` if its last window went because
    /// its pane did.
    Done { buf: i64, by_pane: bool },
    /// The statuslines neopane draws for Neovim may have changed with no
    /// redraw to show it: `'statusline'`, `'fillchars'`, `'laststatus'` or
    /// the mode, the current window or buffer, or a buffer's modified flag
    /// changed, with `'laststatus'` 0.
    Statuslines,
    /// Terminal buffer `buf`'s program reported program status `body`, what
    /// follows `OSC 7501 ;`, its whole sequence 4096 bytes at most. The
    /// buffer has a program status from then on (ADR 0021).
    ProgramStatus { buf: i64, body: Vec<u8> },
    /// The program status of terminal buffer `buf` ends, as `end` says.
    ProgramStatusEnd { buf: i64, end: ProgramStatusEnd },
    /// The windows of the terminal buffers with a program status, sorted:
    /// told whole as they change.
    ProgramStatusWindows(Vec<BufWin>),
}

/// A window of a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct BufWin {
    pub buf: i64,
    pub win: i64,
}

/// Why the program status of a terminal buffer ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProgramStatusEnd {
    /// An OSC 133 `A` prompt began in it.
    Prompt,
    /// Its program exited.
    Exit,
    /// It was deleted or wiped out: it no longer has a program status.
    Gone,
}

/// `'equalalways'`, `'splitbelow'` and `'splitright'`, and what `'fillchars'`
/// draws separators with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct SplitOptions {
    pub(crate) equalalways: bool,
    pub(crate) splitbelow: bool,
    pub(crate) splitright: bool,
    pub(crate) separator: char,
    /// `'laststatus'` isn't 0: Neovim draws windows their statuslines.
    pub(crate) statuslines: bool,
}

impl Default for SplitOptions {
    /// Neovim's defaults.
    fn default() -> SplitOptions {
        SplitOptions {
            equalalways: true,
            splitbelow: false,
            splitright: false,
            separator: '│',
            statuslines: true,
        }
    }
}

/// The layout of a tab page's windows: nested rows, columns and windows,
/// each with the size Neovim gave it, in cells. Empty if the tab page has
/// none the daemon can place, or has closed.
///
/// A note holds it inline, about 1.5 KB: `parse_note` has no allocator, a
/// note is used and dropped at once, and the daemon keeps one per tab page.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct Layout {
    pub(crate) tab: i64,
    pub(crate) len: usize,
    /// Parents before their kids.
    pub(crate) nodes: [Node; Layout::MAX_NODES],
}

impl std::fmt::Debug for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layout")
            .field("tab", &self.tab)
            .field("len", &self.len)
            .field("nodes", &self.items())
            .finish()
    }
}

/// Two layouts are equal if they have the same tab page and nodes in use.
impl PartialEq for Layout {
    fn eq(&self, other: &Layout) -> bool {
        self.tab == other.tab && self.items() == other.items()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Node {
    pub(crate) kind: Kind,
    /// A window's handle.
    pub(crate) win: i64,
    pub(crate) w: u32,
    pub(crate) h: u32,
    /// The index after this node and everything in it.
    pub(crate) end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Kind {
    #[default]
    Window,
    Row,
    Column,
}

impl Layout {
    /// The most nodes there are room for. The same as `MAX_LAYOUT_NODES` in
    /// windows.lua, which sends none for a bigger layout.
    pub(crate) const MAX_NODES: usize = 63;

    /// An empty layout of tab page `tab`.
    pub(crate) fn new(tab: i64) -> Layout {
        Layout {
            tab,
            len: 0,
            nodes: [Node::default(); Layout::MAX_NODES],
        }
    }

    /// The nodes in use.
    pub(crate) fn items(&self) -> &[Node] {
        &self.nodes[0..self.len]
    }

    /// The indices of the kids of the node at `at`, in order.
    pub(crate) fn kids(&self, at: usize) -> Kids<'_> {
        Kids {
            layout: self,
            next_at: at + 1,
            end: self.nodes[at].end,
        }
    }

    /// Reads one node and what's in it, from `[kind, win or kids, w, h]`.
    fn read(&mut self, d: &mut Decoder<'_>) -> rpc::Result<()> {
        if self.len == Layout::MAX_NODES {
            return Err(rpc::Error::BadMessage);
        }
        let at = self.len;
        self.len += 1;
        let kind = match rpc::expect_int(d)? {
            0 => Kind::Window,
            1 => Kind::Row,
            2 => Kind::Column,
            _ => return Err(rpc::Error::BadMessage),
        };
        let win_or_kids = rpc::expect_int(d)?;
        let w = u32::try_from(rpc::expect_int(d)?).map_err(|_| rpc::Error::BadMessage)?;
        let h = u32::try_from(rpc::expect_int(d)?).map_err(|_| rpc::Error::BadMessage)?;
        self.nodes[at] = Node {
            kind,
            w,
            h,
            ..Node::default()
        };
        if kind == Kind::Window {
            self.nodes[at].win = win_or_kids;
        } else {
            let kid_count = u32::try_from(win_or_kids).map_err(|_| rpc::Error::BadMessage)?;
            // a row or column of one is no row
            if kid_count < 2 {
                return Err(rpc::Error::BadMessage);
            }
            for _ in 0..kid_count {
                self.read(d)?;
            }
        }
        self.nodes[at].end = self.len;
        Ok(())
    }
}

/// The indices of a node's kids; see `Layout::kids`.
pub(crate) struct Kids<'a> {
    layout: &'a Layout,
    next_at: usize,
    end: usize,
}

impl Iterator for Kids<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.next_at >= self.end {
            return None;
        }
        let at = self.next_at;
        self.next_at = self.layout.nodes[at].end;
        Some(at)
    }
}

/// Which way a window command goes: `h`, `j`, `k` or `l`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Left,
    Down,
    Up,
    Right,
}

/// A directional window command, `count` times as typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub struct Move {
    pub(crate) dir: Direction,
    pub(crate) count: u32,
}

/// Where a new window sits in Neovim's layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[doc(hidden)]
pub struct Split {
    pub(crate) win: i64,
    /// Side by side (`:vsplit`), else one above the other.
    pub(crate) side_by_side: bool,
    /// Left of or above the window beside it.
    pub(crate) before: bool,
    /// The window it was split from, or 0.
    pub(crate) from: i64,
    /// The tab page it belongs to, if that gets a place of its own: one
    /// made after setup, or one Neovim started with, as `-p` opens them,
    /// once it first became current (ADR 0012). Else 0.
    pub(crate) tab: i64,
}

/// Asks for Neovim's channels; `parse_chan_ptys` reads the response.
pub(crate) fn list_chans(nvim: &mut Nvim) -> u32 {
    nvim.request("nvim_list_chans", 0)
}

/// The ptys of the channels in `nvim_list_chans`' response: its terminals,
/// `:terminal` and any other job on a pty.
pub(crate) fn parse_chan_ptys(result: &mut Decoder<'_>) -> rpc::Result<Vec<Vec<u8>>> {
    let mut ptys = Vec::new();
    for _ in 0..rpc::expect_array(result)? {
        for _ in 0..rpc::expect_map(result)? {
            if rpc::expect_str(result)? != b"pty" {
                rpc::skip(result)?;
                continue;
            }
            let pty = rpc::expect_str(result)?;
            if !pty.is_empty() {
                ptys.push(pty.to_vec());
            }
        }
    }
    Ok(ptys)
}

/// A notification from the Lua, or None for any other.
#[doc(hidden)]
pub fn parse_note(method: &[u8], params: &mut Decoder<'_>) -> rpc::Result<Option<Note>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Tag {
        Current,
        Reopen,
        Reopened,
        Split,
        Float,
        Opened,
        Entered,
        Tabline,
        Cmdheight,
        Layout,
        Resized,
    }
    // `<name>_<method>`
    let Some(method) = method
        .strip_prefix(NAME.as_bytes())
        .and_then(|m| m.strip_prefix(b"_"))
    else {
        return Ok(None);
    };
    if method == b"direction" {
        return parse_direction(params).map(Some);
    }
    if method == b"options" {
        return parse_options(params).map(Some);
    }
    if method == b"unsaved" {
        return parse_unsaved(params).map(Some);
    }
    if method == b"cwd" {
        expect_args(params, 1)?;
        return Ok(Some(Note::Cwd(rpc::expect_str(params)?.to_vec())));
    }
    if method == b"statuslines" {
        return Ok(Some(Note::Statuslines));
    }
    if method == b"done" {
        expect_args(params, 2)?;
        let buf = rpc::expect_handle(params)?;
        let by_pane = rpc::expect_bool(params)?;
        return Ok(Some(Note::Done { buf, by_pane }));
    }
    if method == b"program_status" {
        expect_args(params, 2)?;
        let buf = rpc::expect_handle(params)?;
        let body = match rpc::next_token(params)? {
            msgpack::Token::Str(n) | msgpack::Token::Bin(n) => rpc::expect_bytes(params, n)?,
            _ => return Err(rpc::Error::BadMessage),
        };
        return Ok(Some(Note::ProgramStatus {
            buf,
            body: body.to_vec(),
        }));
    }
    if method == b"program_status_end" {
        expect_args(params, 2)?;
        let buf = rpc::expect_handle(params)?;
        let end = match rpc::expect_str(params)? {
            b"prompt" => ProgramStatusEnd::Prompt,
            b"exit" => ProgramStatusEnd::Exit,
            b"gone" => ProgramStatusEnd::Gone,
            _ => return Err(rpc::Error::BadMessage),
        };
        return Ok(Some(Note::ProgramStatusEnd { buf, end }));
    }
    if method == b"program_status_windows" {
        expect_args(params, 1)?;
        let n = rpc::expect_array(params)?;
        let mut shown = Vec::with_capacity(n.min(64) as usize);
        for _ in 0..n {
            if rpc::expect_array(params)? != 2 {
                return Err(rpc::Error::BadMessage);
            }
            let buf = rpc::expect_handle(params)?;
            let win = rpc::expect_handle(params)?;
            shown.push(BufWin { buf, win });
        }
        return Ok(Some(Note::ProgramStatusWindows(shown)));
    }
    if method == b"terminals" {
        expect_args(params, 1)?;
        return parse_strs(params).map(|ptys| Some(Note::Terminals(ptys)));
    }
    let tag = match method {
        b"win" => Tag::Current,
        b"reopen" => Tag::Reopen,
        b"reopened" => Tag::Reopened,
        b"split" => Tag::Split,
        b"float" => Tag::Float,
        b"opened" => Tag::Opened,
        b"entered" => Tag::Entered,
        b"tabline" => Tag::Tabline,
        b"cmdheight" => Tag::Cmdheight,
        b"layout" => Tag::Layout,
        b"resized" => Tag::Resized,
        _ => return Ok(None),
    };
    let want: u32 = match tag {
        Tag::Split => 5,
        Tag::Resized => 3,
        Tag::Reopened | Tag::Layout => 2,
        _ => 1,
    };
    if rpc::expect_array(params)? < want {
        return Err(rpc::Error::BadMessage);
    }
    let win = rpc::expect_handle(params)?;
    Ok(Some(match tag {
        Tag::Current => Note::Current(win),
        Tag::Reopen => Note::Reopen(win),
        Tag::Reopened => Note::Reopened {
            old: win,
            new: rpc::expect_handle(params)?,
        },
        Tag::Float => Note::Float(win),
        Tag::Opened => Note::Opened(win),
        Tag::Entered => Note::Entered(win),
        Tag::Tabline => Note::Tabline(win),
        Tag::Cmdheight => {
            if win < 0 {
                return Err(rpc::Error::BadMessage);
            }
            Note::Cmdheight(win)
        }
        Tag::Layout => {
            let mut layout = Layout::new(win);
            // the nodes are flattened into one array, four numbers each
            let count = rpc::expect_array(params)?;
            if count > 0 {
                layout.read(params)?;
            }
            if count as usize != layout.len * 4 {
                return Err(rpc::Error::BadMessage);
            }
            Note::Layout(layout)
        }
        Tag::Resized => {
            let mut size =
                || u32::try_from(rpc::expect_int(params)?).map_err(|_| rpc::Error::BadMessage);
            Note::Resized {
                win,
                cols: size()?,
                rows: size()?,
            }
        }
        Tag::Split => Note::Split(Split {
            win,
            side_by_side: rpc::expect_bool(params)?,
            before: rpc::expect_bool(params)?,
            from: rpc::expect_handle(params)?,
            tab: rpc::expect_handle(params)?,
        }),
    }))
}

/// `[equalalways, splitbelow, splitright, vert, laststatus]`: three booleans,
/// the one character separators are drawn with, and a number.
fn parse_options(params: &mut Decoder<'_>) -> rpc::Result<Note> {
    expect_args(params, 5)?;
    let equalalways = rpc::expect_bool(params)?;
    let splitbelow = rpc::expect_bool(params)?;
    let splitright = rpc::expect_bool(params)?;
    let vert = std::str::from_utf8(rpc::expect_str(params)?).map_err(|_| rpc::Error::BadMessage)?;
    let mut chars = vert.chars();
    let (Some(separator), None) = (chars.next(), chars.next()) else {
        return Err(rpc::Error::BadMessage);
    };
    let laststatus = rpc::expect_int(params)?;
    Ok(Note::Options(SplitOptions {
        equalalways,
        splitbelow,
        splitright,
        separator,
        statuslines: laststatus != 0,
    }))
}

/// `[key, count]`: the `wincmd` key, one of `hjkl`, and how many times.
fn parse_direction(params: &mut Decoder<'_>) -> rpc::Result<Note> {
    expect_args(params, 2)?;
    let key = rpc::expect_str(params)?;
    let count = rpc::expect_int(params)?;
    if key.len() != 1 || count < 1 {
        return Err(rpc::Error::BadMessage);
    }
    let dir = match key[0] {
        b'h' => Direction::Left,
        b'j' => Direction::Down,
        b'k' => Direction::Up,
        b'l' => Direction::Right,
        _ => return Err(rpc::Error::BadMessage),
    };
    Ok(Note::Direction(Move {
        dir,
        count: count.min(u32::MAX as i64) as u32,
    }))
}

/// `[files, ask]`, as `Note::Unsaved` has them.
fn parse_unsaved(params: &mut Decoder<'_>) -> rpc::Result<Note> {
    expect_args(params, 2)?;
    let files = parse_strs(params)?;
    let ask = u32::try_from(rpc::expect_int(params)?).map_err(|_| rpc::Error::BadMessage)?;
    Ok(Note::Unsaved { files, ask })
}

/// A note's arguments: an array of `n` at least, the first next.
fn expect_args(params: &mut Decoder<'_>, n: u32) -> rpc::Result<()> {
    if rpc::expect_array(params)? < n {
        return Err(rpc::Error::BadMessage);
    }
    Ok(())
}

/// An array of strings, each as bytes.
fn parse_strs(params: &mut Decoder<'_>) -> rpc::Result<Vec<Vec<u8>>> {
    let n = rpc::expect_array(params)?;
    let mut strs = Vec::with_capacity(n.min(64) as usize);
    for _ in 0..n {
        strs.push(rpc::expect_str(params)?.to_vec());
    }
    Ok(strs)
}

/// Opens `open`'s file, absolute, a control request's, in a new window split
/// off one showing the `:terminal` on `tty`, else off the current one, the
/// cursor on its line if given. A waited file is watched until it's done
/// (`Note::Done`). `parse_edit` reads the response.
pub(crate) fn edit(nvim: &mut Nvim, open: &OpenFile, tty: Option<&[u8]>) -> u32 {
    let id = nvim.exec_lua(&format!("return {NAME}.edit(...)"), 4);
    let w = nvim.writer();
    msgpack::write_str(w, &open.file);
    match open.line {
        Some(l) => msgpack::write_int(w, l),
        None => msgpack::write_nil(w),
    }
    msgpack::write_bool(w, open.wait.until_done());
    match tty {
        Some(t) => msgpack::write_str(w, t),
        None => msgpack::write_nil(w),
    }
    id
}

/// What `edit` opened: its buffer, the buffer's full name, and whether
/// it's still watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edited {
    pub(crate) buf: i64,
    pub(crate) name: Vec<u8>,
    pub(crate) watched: bool,
}

/// `edit`'s response: `[buf, name, watched]`.
pub(crate) fn parse_edit(result: &mut Decoder<'_>) -> rpc::Result<Edited> {
    if rpc::expect_array(result)? < 3 {
        return Err(rpc::Error::BadMessage);
    }
    Ok(Edited {
        buf: rpc::expect_handle(result)?,
        name: rpc::expect_str(result)?.to_vec(),
        watched: rpc::expect_bool(result)?,
    })
}

/// At Neovim's next SafeState, the Lua tells the unsaved changes as answer
/// `ask`, changed or not.
pub(crate) fn unsaved_at_safe_state(nvim: &mut Nvim, ask: u32) {
    nvim.exec_lua(&format!("{NAME}.unsaved_at_safe_state(...)"), 1);
    msgpack::write_int(nvim.writer(), ask);
}

/// What `setup` answers.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setup {
    /// `[first, anchor]`.
    pub wins: [i64; 2],
    /// Whether the first window shows the buffer Neovim starts with when it
    /// is given no file: unnamed, empty and unmodified.
    pub throwaway: bool,
}

/// `setup`'s response.
#[doc(hidden)]
pub fn parse_setup(result: &mut Decoder<'_>) -> rpc::Result<Setup> {
    if rpc::expect_array(result)? < 3 {
        return Err(rpc::Error::BadMessage);
    }
    let wins = [rpc::expect_handle(result)?, rpc::expect_handle(result)?];
    let throwaway = rpc::expect_bool(result)?;
    Ok(Setup { wins, throwaway })
}

/// Our channel id from `ask_channel`'s response.
#[doc(hidden)]
pub fn parse_channel(result: &mut Decoder<'_>) -> rpc::Result<i64> {
    if rpc::expect_array(result)? < 1 {
        return Err(rpc::Error::BadMessage);
    }
    rpc::expect_int(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nvim::nvim::{UiOptions, spawn_for_test_with};
    use crate::screen::grid::Grid;
    use crate::screen::grids::{Grids, WinKind};

    /// Made-up reports the tests wait for: a real window handle is never this big.
    const PING_BASE: i64 = 4000;

    const CLEAN: [&str; 4] = ["nvim", "--clean", "--embed", "-n"];

    /// The notes but the layouts, which every tab page tells as its windows
    /// change and which would drown the rest.
    fn notes_but_layouts(notes: &[Note]) -> impl DoubleEndedIterator<Item = &Note> + '_ {
        notes.iter().filter(|n| !matches!(n, Note::Layout(_)))
    }

    /// A note as a timed-out `until` prints it: byte strings read as text
    /// rather than number arrays, and no note runs past 240 characters, so
    /// one large note cannot bury the rest of the dump.
    fn timeout_note(note: &Note) -> String {
        let text = match note {
            Note::Cwd(path) => format!("Cwd({:?})", String::from_utf8_lossy(path)),
            Note::Unsaved { files, ask } => format!(
                "Unsaved {{ files: {:?}, ask: {ask} }}",
                files
                    .iter()
                    .map(|f| String::from_utf8_lossy(f))
                    .collect::<Vec<_>>()
            ),
            Note::Terminals(ptys) => format!(
                "Terminals({:?})",
                ptys.iter()
                    .map(|p| String::from_utf8_lossy(p))
                    .collect::<Vec<_>>()
            ),
            Note::ProgramStatus { buf, body } => format!(
                "ProgramStatus {{ buf: {buf}, body: {:?} }}",
                String::from_utf8_lossy(body)
            ),
            _ => format!("{note:?}"),
        };
        if text.chars().count() > 240 {
            format!("{}...", text.chars().take(237).collect::<String>())
        } else {
            text
        }
    }

    /// What a timed-out `until` prints before it panics: the last dozen
    /// notes but the layouts, and grid 1's rows, trailing blanks trimmed.
    /// `(no non-layout notes)` and `(no grid 1)` when there is nothing to
    /// show yet, as can happen early in boot.
    fn timeout_dump(notes: &[Note], grid: Option<&Grid>) -> String {
        let mut notes: Vec<&Note> = notes_but_layouts(notes).rev().take(12).collect();
        notes.reverse();
        let mut dump = String::from("last 12 notes but layouts:\n");
        if notes.is_empty() {
            dump.push_str("  (no non-layout notes)\n");
        }
        for note in notes {
            dump.push_str(&format!("  {}\n", timeout_note(note)));
        }
        dump.push_str("grid 1:\n");
        match grid {
            Some(grid) if grid.height > 0 => {
                for r in 0..grid.height {
                    dump.push_str(&format!("  |{}|\n", grid.row_text(r).trim_end_matches(' ')));
                }
            }
            _ => dump.push_str("  (no grid 1)\n"),
        }
        dump
    }

    /// A Neovim running windows.lua, and what it has said.
    struct Harness {
        nvim: Nvim,
        grids: Grids,
        notes: Vec<Note>,
        setup_id: u32,
        chan_id: u32,
        wins: [i64; 2],
        /// The windows a check waits for.
        want: i64,
        gone: i64,
        /// Made-up reports so far, to know Neovim got that far.
        pings: i64,

        /// A tab page and its windows, for checks that wait on them.
        tab: i64,
        watch: [i64; 3],

        /// The request id `eval_str` waits an answer to, and the string it got.
        awaiting: Option<u32>,
        reply: Option<String>,
    }

    impl Drop for Harness {
        /// Neovim exits as its stdin closes. One that doesn't, stuck at a
        /// prompt as it exits, fails the test rather than hanging it.
        fn drop(&mut self) {
            let exited = self.nvim.close_within(std::time::Duration::from_secs(10));
            if !exited && !std::thread::panicking() {
                panic!("Neovim didn't exit within 10 s of its stdin closing");
            }
        }
    }

    impl Harness {
        /// Spawns Neovim with `argv`, attaches the UI and asks for our
        /// channel. None (the test skips) without `nvim`.
        fn spawn(argv: &[&str], cols: u32, rows: u32) -> Option<Harness> {
            let nvim = spawn_for_test_with(argv)?;
            let mut h = Harness {
                nvim,
                grids: Grids::default(),
                notes: Vec::new(),
                setup_id: 0,
                chan_id: 0,
                wins: [0, 0],
                want: 0,
                gone: 0,
                pings: 0,
                tab: 0,
                watch: [0; 3],
                awaiting: None,
                reply: None,
            };
            h.nvim
                .ui_attach(
                    cols,
                    rows,
                    UiOptions {
                        ext_multigrid: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            h.chan_id = ask_channel(&mut h.nvim);
            h.nvim.flush().unwrap();
            Some(h)
        }

        /// Spawns a clean Neovim and boots it (`boot`). None (the test
        /// skips) without `nvim`.
        fn start() -> Option<Harness> {
            Harness::start_sized(40, 10)
        }

        /// `start`, with a screen of `cols` x `rows`.
        fn start_sized(cols: u32, rows: u32) -> Option<Harness> {
            let mut h = Harness::spawn(&CLEAN, cols, rows)?;
            h.boot();
            Some(h)
        }

        /// Waits until the first window is external, windows.lua having started.
        fn boot(&mut self) {
            assert!(self.until(|x| {
                x.wins[0] != 0
                    && x.last_current() == x.wins[0]
                    && x.kind(x.wins[0]) == Some(WinKind::External)
            }));
        }

        /// Reads until `done`, or false if Neovim exits.
        fn until(&mut self, done: impl Fn(&Harness) -> bool) -> bool {
            for _ in 0..200 {
                if done(self) {
                    return true;
                }
                let mut fds = [libc::pollfd {
                    fd: self.nvim.read_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                }];
                // SAFETY: `fds` is one valid pollfd.
                if unsafe { libc::poll(fds.as_mut_ptr(), 1, 3000) } <= 0 {
                    self.timeout("3s poll");
                }
                if !self.nvim.read().unwrap() {
                    return false;
                }
                while let Some(frame) = self.nvim.next().unwrap() {
                    match frame.message().unwrap() {
                        rpc::Message::Notification { method, mut params } => {
                            if method == b"redraw" {
                                self.grids.apply_redraw(&mut params).unwrap();
                            } else if let Some(note) = parse_note(method, &mut params).unwrap() {
                                self.notes.push(note);
                            }
                        }
                        rpc::Message::Response {
                            id,
                            err,
                            mut result,
                        } => {
                            if let Some(e) = err {
                                eprintln!("neovim: {}", String::from_utf8_lossy(e));
                                panic!("NvimError");
                            }
                            if id == self.chan_id {
                                let chan = parse_channel(&mut result).unwrap();
                                self.setup_id = setup(&mut self.nvim, chan, 40, 9);
                                self.nvim.flush().unwrap();
                            } else if id == self.setup_id {
                                self.wins = parse_setup(&mut result).unwrap().wins;
                            } else if self.awaiting == Some(id) {
                                self.reply = rpc::expect_str(&mut result)
                                    .ok()
                                    .map(|s| String::from_utf8_lossy(s).into_owned());
                                self.awaiting = None;
                            }
                        }
                        rpc::Message::Request { id, .. } => {
                            self.nvim.respond_error(id, "test").unwrap();
                        }
                    }
                }
            }
            self.timeout("200-read cap");
        }

        /// `until` gave up: print which wait it was, what Neovim last said
        /// and showed, then panic as before, so a blind timeout names its
        /// own cause.
        fn timeout(&self, wait: &str) -> ! {
            eprint!(
                "until gave up ({wait}):\n{}",
                timeout_dump(&self.notes, self.grids.get(1))
            );
            panic!("TestTimedOut");
        }

        fn input(&mut self, keys: &str) {
            self.nvim.request("nvim_input", 1);
            msgpack::write_str(self.nvim.writer(), keys);
            self.nvim.flush().unwrap();
        }

        /// Splits the current window and makes the split external at 20 x 9,
        /// as the daemon does. Returns it.
        fn adopt_split(&mut self) -> i64 {
            self.input(":split<CR>");
            assert!(self.until(|x| {
                let cur = x.last_current();
                cur != 0 && x.kind(cur) == Some(WinKind::Ordinary)
            }));
            let split = self.last_current();
            adopt(&mut self.nvim, split, 20, 9);
            self.nvim.flush().unwrap();
            assert!(self.until_external(split));
            split
        }

        fn until_external(&mut self, win: i64) -> bool {
            self.want = win;
            self.until(|x| x.kind(x.want) == Some(WinKind::External))
        }

        /// Runs Lua `code` in Neovim, as a plugin would, and waits until it has
        /// run. An error in it fails the test.
        fn sync(&mut self, code: &str) {
            let ping = self.next_ping();
            self.lua(&format!("{code}\nvim.rpcnotify(0, '{NAME}_win', {ping})"));
            self.until_ping(ping);
        }

        /// A new made-up report to wait for.
        fn next_ping(&mut self) -> i64 {
            self.pings += 1;
            PING_BASE + self.pings
        }

        /// Waits until made-up report `ping` comes, among the notes anywhere:
        /// reports scheduled before it was sent may follow it in the same read.
        fn until_ping(&mut self, ping: i64) {
            self.want = ping;
            assert!(self.until(|x| x.notes.iter().rev().any(|n| *n == Note::Current(x.want))));
        }

        /// Waits until a `Current(win)` note comes among `notes[from..]`, not
        /// only as the last `Current`: windows.lua schedules reports, some
        /// from inside other scheduled callbacks, and Neovim runs those and
        /// the typed keys in no set order, so one may follow the note waited
        /// for, and a wait on the last would then never end (SPI-1277).
        fn until_current_since(&mut self, from: usize, win: i64) {
            assert!(self.until(|x| x.notes[from..].contains(&Note::Current(win))));
        }

        /// Waits for `win`, which a plugin moved back, to be external again.
        fn expect_external(&mut self, win: i64) {
            self.sync(&format!(
                "assert(vim.wait(2500, function() return vim.api.nvim_win_get_config({win}).external end), 'not external')"
            ));
            assert!(self.until_external(win));
        }

        /// Runs `code` in Neovim.
        fn lua(&mut self, code: &str) {
            self.nvim.exec_lua(code, 0);
            self.nvim.flush().unwrap();
        }

        /// Runs the Ex command `cmd` through `nvim_command`.
        fn command(&mut self, cmd: &str) {
            self.nvim.request("nvim_command", 1);
            msgpack::write_str(self.nvim.writer(), cmd);
            self.nvim.flush().unwrap();
        }

        fn last_current(&self) -> i64 {
            for n in self.notes.iter().rev() {
                if let Note::Current(w) = n {
                    return *w;
                }
            }
            0
        }

        /// The layout last reported for tab page `tab`.
        fn last_layout(&self, tab: i64) -> Option<&Layout> {
            for n in self.notes.iter().rev() {
                if let Note::Layout(l) = n
                    && l.tab == tab
                {
                    return Some(l);
                }
            }
            None
        }

        fn watched_external(&self) -> bool {
            self.watch
                .iter()
                .all(|&win| self.kind(win) == Some(WinKind::External))
        }

        fn split_note(&self, win: i64) -> Option<Split> {
            self.notes.iter().find_map(|n| match n {
                Note::Split(s) if s.win == win => Some(*s),
                _ => None,
            })
        }

        fn is_current(&self) -> bool {
            self.last_current() == self.want
        }

        fn kind(&self, win: i64) -> Option<WinKind> {
            let grid = self.grids.grid_of(win)?;
            Some(self.grids.win_on(grid).unwrap().kind)
        }

        fn grid_of_win(&self, win: i64) -> Option<&Grid> {
            self.grids.get(self.grids.grid_of(win)?)
        }

        fn grid_height(&self, win: i64) -> u32 {
            self.grid_of_win(win).map_or(0, |g| g.height)
        }

        /// Grid row `r` of window `win` starts with `want`.
        fn row_starts(&self, win: i64, r: u32, want: &str) -> bool {
            let Some(g) = self.grid_of_win(win) else {
                return false;
            };
            if r >= g.height {
                return false;
            }
            g.row_text(r).starts_with(want)
        }

        /// Waits until Neovim runs a command that says `neopane_win` 4242, after
        /// everything typed before it. Looks for it among every note since,
        /// not only the last: Neovim may run the typed command before
        /// callbacks windows.lua scheduled, as a :tabclose's, as the keys
        /// arrive, and their reports then follow it (SPI-1251).
        fn barrier(&mut self) {
            let from = self.notes.len();
            self.input(&format!(":call rpcnotify(0, '{NAME}_win', 4242)<CR>"));
            assert!(self.until(|x| x.notes[from..].contains(&Note::Current(4242))));
        }

        /// The notes since the last clear but the layouts.
        fn notes_but_layouts(&self) -> Vec<&Note> {
            notes_but_layouts(&self.notes).collect()
        }

        /// `want` is what the notes since the last clear say, but the
        /// layouts, in order, then the barrier's, and nothing after it: a
        /// report that follows the barrier's note fails it.
        fn expect_notes(&self, want: &[Note]) {
            let notes = self.notes_but_layouts();
            assert_eq!(want.len() + 1, notes.len());
            for (w, got) in want.iter().zip(&notes[0..want.len()]) {
                assert_eq!(w, *got);
            }
            assert_eq!(&Note::Current(4242), notes[want.len()]);
        }

        /// Splits the current window, which is already set up, and adopts the
        /// new one as a 20 x 9 pane. Returns it.
        fn split_and_adopt(&mut self) -> i64 {
            self.notes.clear();
            self.input(":vsplit<CR>");
            assert!(self.until(|x| {
                let cur = x.last_current();
                cur != 0 && x.kind(cur) == Some(WinKind::Ordinary)
            }));
            let split = self.last_current();
            adopt(&mut self.nvim, split, 20, 9);
            self.nvim.flush().unwrap();
            self.want = split;
            assert!(self.until(|x| {
                x.kind(x.want) == Some(WinKind::External) && x.grid_height(x.want) == 9
            }));
            split
        }

        /// Waits until both panes `a` and `b` show `want` in their last row.
        fn both_show(&mut self, a: i64, b: i64, want: &str) {
            assert!(self.until(|x| x.row_starts(a, 8, want) && x.row_starts(b, 8, want)));
        }

        /// Waits for `want` among the notes, then clears them.
        fn until_note(&mut self, want: Note) {
            for _ in 0..100 {
                if self.notes.contains(&want) {
                    break;
                }
                self.sync("vim.wait(10)");
            }
            assert!(self.notes.contains(&want), "{want:?}: {:?}", self.notes);
            self.notes.clear();
        }

        /// Grid 1's top row, the tabline.
        fn tabline_text(&self) -> String {
            self.grids.get(1).map_or(String::new(), |g| {
                if g.height == 0 {
                    String::new()
                } else {
                    g.row_text(0)
                }
            })
        }

        /// Runs Lua `code`, which returns a string, in Neovim and gives that string.
        fn eval_str(&mut self, code: &str) -> String {
            let id = self.nvim.exec_lua(code, 0);
            self.nvim.flush().unwrap();
            self.awaiting = Some(id);
            assert!(self.until(|x| x.awaiting.is_none()));
            self.reply.take().expect("a string")
        }

        /// Waits until the tabline starts with `want`.
        fn until_tabline_starts_with(&mut self, want: &str) {
            let ok = self.until(|x| x.tabline_text().starts_with(want));
            assert!(ok, "tabline: {:?}", self.tabline_text());
        }

        /// Waits until the tabline reads `want`, then blanks to the screen's edge.
        fn until_tabline(&mut self, want: &str) {
            let want = want.to_string();
            let ok = self.until(|x| {
                let t = x.tabline_text();
                t.starts_with(&want) && t[want.len()..].trim().is_empty()
            });
            assert!(ok, "tabline: {:?}", self.tabline_text());
        }

        /// Waits until a tabline such as `LUA_TABLINE`, `left` then `right` and
        /// the width it read, right-aligned, shows laid out to `cols` columns.
        fn until_laid_out_to(&mut self, cols: usize, left: char, right: char) {
            let label = format!("{right}{cols}");
            let gap = cols - 1 - label.len();
            self.until_tabline(&format!("{left}{}{label}", " ".repeat(gap)));
        }

        fn set_tabline_width(&mut self, cols: Option<u32>) {
            set_tabline_width(&mut self.nvim, cols);
            self.nvim.flush().unwrap();
        }

        /// Records every autocommand of `events` as it fires, in
        /// `_G.fired`, from now on.
        fn record(&mut self, events: &[&str]) {
            let list: Vec<String> = events.iter().map(|e| format!("'{e}'")).collect();
            self.sync(&format!(
                "_G.fired = {{}}\n\
                 vim.api.nvim_create_autocmd({{ {} }}, {{ callback = function(ev) table.insert(_G.fired, ev.event) end }})",
                list.join(", ")
            ));
        }

        /// What `record` recorded since it was last asked, space-separated.
        fn fired(&mut self) -> String {
            self.eval_str("local s = table.concat(_G.fired, ' ')\n_G.fired = {}\nreturn s")
        }

        /// Makes `win` current as the daemon does when its pane is focused,
        /// and waits until it's reported.
        fn focus_pane(&mut self, win: i64) {
            go_to(&mut self.nvim, win);
            self.nvim.flush().unwrap();
            self.want = win;
            assert!(self.until(Harness::is_current));
        }

        fn tabpagenr(&mut self) -> String {
            self.eval_str("return tostring(vim.fn.tabpagenr())")
        }

        /// Opens a picker in the current tab page, a screen float with one
        /// hanging from it, and one more float that takes no focus. Returns
        /// them.
        fn open_picker(&mut self) -> [i64; 3] {
            let ids = self.eval_str(
                "local buf = vim.api.nvim_create_buf(false, true)\n\
                 local top = vim.api.nvim_open_win(buf, false, { relative = 'editor', row = 1, col = 1, width = 10, height = 3 })\n\
                 local kid = vim.api.nvim_open_win(buf, false, { relative = 'win', win = top, row = 1, col = 1, width = 4, height = 1 })\n\
                 local other = vim.api.nvim_open_win(buf, false, { relative = 'editor', row = 6, col = 1, width = 4, height = 1, focusable = false })\n\
                 return top .. ' ' .. kid .. ' ' .. other",
            );
            let ids: Vec<i64> = ids.split(' ').map(|s| s.parse().unwrap()).collect();
            [ids[0], ids[1], ids[2]]
        }

        /// The tab page number each of `wins` sits in, space-separated; 0 for
        /// one that closed.
        fn tab_numbers(&mut self, wins: &[i64]) -> String {
            let list: Vec<String> = wins.iter().map(i64::to_string).collect();
            self.eval_str(&format!(
                "local out = {{}}\n\
                 for _, w in ipairs({{ {} }}) do\n\
                 \x20 out[#out + 1] = vim.api.nvim_win_is_valid(w) and vim.api.nvim_tabpage_get_number(vim.api.nvim_win_get_tabpage(w)) or 0\n\
                 end\n\
                 return table.concat(out, ' ')",
                list.join(", ")
            ))
        }

        /// Gives window `win` a buffer of its own with unsaved changes, and
        /// sets 'nohidden', so its last window can't close without !.
        fn give_unsaved_changes(&mut self, win: i64) {
            self.sync(&format!(
                "vim.o.hidden = false\n\
                 local buf = vim.api.nvim_create_buf(true, false)\n\
                 vim.api.nvim_win_set_buf({win}, buf)\n\
                 vim.api.nvim_buf_set_lines(buf, 0, -1, false, {{ 'changed' }})"
            ));
        }

        /// Runs the Ex command `cmd` from Lua: `ok`, or the error it
        /// gives.
        fn try_command(&mut self, cmd: &str) -> String {
            self.eval_str(&format!(
                "local ok, err = pcall(vim.cmd, '{cmd}')\n\
                 return ok and 'ok' or tostring(err):match('E%d+') or tostring(err)"
            ))
        }

        fn tab_count(&mut self) -> String {
            self.eval_str("return tostring(vim.fn.tabpagenr('$'))")
        }

        /// Neovim's current window.
        fn current(&mut self) -> i64 {
            self.eval_str("return tostring(vim.api.nvim_get_current_win())")
                .parse()
                .unwrap()
        }
    }

    #[test]
    fn a_watched_buffer_is_done_once_no_window_shows_it_or_it_goes() {
        let Some(mut h) = Harness::start() else {
            return;
        };
        let file = three_lines("done");
        let edit = |h: &mut Harness, line: &str| -> i64 {
            h.sync(&format!("_G.e = {NAME}.edit({file:?}, {line}, true, nil)"));
            h.eval_str("return tostring(_G.e[1])").parse().unwrap()
        };
        // opened split off the current window, at its line, and watched
        let buf = edit(&mut h, "2");
        let opened = h.eval_str(
            "return table.concat({ _G.e[2], tostring(_G.e[3]), vim.fn.line('.'), \
             #vim.fn.win_findbuf(_G.e[1]), vim.fn.winnr('$') }, ' ')",
        );
        assert_eq!(format!("{file} true 2 1 3"), opened);
        // :w alone isn't done, nor a second window on it closing
        h.sync("vim.cmd('write') vim.cmd('split') vim.cmd('close')");
        h.sync("vim.wait(10)");
        assert!(
            !h.notes.iter().any(|n| matches!(n, Note::Done { .. })),
            "{:?}",
            h.notes
        );
        // its last window closing is, once
        h.sync("vim.cmd('close')");
        h.until_note(Note::Done {
            buf,
            by_pane: false,
        });
        h.sync("vim.cmd('split') vim.cmd('close') vim.wait(10)");
        assert!(!h.notes.iter().any(|n| matches!(n, Note::Done { .. })));
        // its window switching to another buffer
        let buf = edit(&mut h, "nil");
        h.sync("vim.cmd('enew')");
        h.until_note(Note::Done {
            buf,
            by_pane: false,
        });
        h.sync("vim.cmd('close')");
        // :bdelete
        let buf = edit(&mut h, "nil");
        h.sync("vim.cmd('bdelete')");
        h.until_note(Note::Done {
            buf,
            by_pane: false,
        });
        // its window closed because its pane went, with unsaved changes
        let buf = edit(&mut h, "nil");
        h.sync(&format!(
            "vim.api.nvim_buf_set_lines(0, 0, 1, false, {{ 'changed' }}) \
             {NAME}.close(vim.api.nvim_get_current_win())"
        ));
        h.until_note(Note::Done { buf, by_pane: true });
        let _ = std::fs::remove_file(&file);
    }

    /// A file of three lines for test `tag`, as Neovim names it: macOS's
    /// /var is /private/var.
    fn three_lines(tag: &str) -> String {
        let tmp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let file = tmp.join(format!("{NAME}-{tag}-{}", std::process::id()));
        std::fs::write(&file, "1\n2\n3\n").unwrap();
        file.to_str().unwrap().to_string()
    }

    #[test]
    fn windows_become_external_the_anchor_stays_hidden() {
        let Some(mut h) = Harness::spawn(&CLEAN, 40, 10) else {
            return;
        };
        h.boot();
        let [first, anchor] = h.wins;
        assert_eq!(Some(WinKind::Ordinary), h.kind(anchor));

        // a split is ordinary until the daemon adopts it
        h.notes.clear();
        h.input(":split<CR>");
        assert!(h.until(|x| {
            let cur = x.last_current();
            cur != 0 && x.kind(cur) == Some(WinKind::Ordinary)
        }));
        let split = h.last_current();
        assert!(split != first && split != anchor);
        assert_eq!(
            Split {
                win: split,
                side_by_side: false,
                before: true,
                from: first,
                tab: 0
            },
            h.split_note(split).unwrap()
        );
        adopt(&mut h.nvim, split, 20, 9);
        // the anchor never becomes external
        adopt(&mut h.nvim, anchor, 20, 9);
        h.nvim.flush().unwrap();
        h.want = split;
        assert!(h.until(|x| x.kind(x.want) == Some(WinKind::External)));

        // <C-w>w wraps through the anchor to the first window, <C-w>W back
        h.notes.clear();
        h.input("<C-w>w");
        h.want = first;
        assert!(h.until(Harness::is_current));
        h.notes.clear();
        h.input("<C-w>W");
        h.want = split;
        assert!(h.until(Harness::is_current));
        assert_eq!(Some(WinKind::Ordinary), h.kind(anchor));

        // :vsplit with splitright: beside, after
        h.notes.clear();
        h.input(":set splitright | vsplit<CR>");
        assert!(h.until(|x| {
            let cur = x.last_current();
            cur != 0 && x.kind(cur) == Some(WinKind::Ordinary)
        }));
        let vsplit = h.last_current();
        assert_eq!(
            Split {
                win: vsplit,
                side_by_side: true,
                before: false,
                from: split,
                tab: 0
            },
            h.split_note(vsplit).unwrap()
        );
        close(&mut h.nvim, vsplit);
        h.nvim.flush().unwrap();
        h.gone = vsplit;
        assert!(h.until(|x| x.kind(x.gone).is_none()));
        // back to `split`, wherever Neovim went
        h.notes.clear();
        go_to(&mut h.nvim, first);
        go_to(&mut h.nvim, split);
        h.nvim.flush().unwrap();
        h.want = split;
        assert!(h.until(Harness::is_current));

        // its pane went away
        h.notes.clear();
        close(&mut h.nvim, split);
        h.nvim.flush().unwrap();
        h.want = first;
        h.gone = split;
        assert!(h.until(|x| x.is_current() && x.kind(x.gone).is_none()));

        // :close on the last window reopens it
        h.notes.clear();
        h.input(":close<CR>");
        assert!(h.until(|x| {
            let cur = x.last_current();
            cur != 0
                && cur != x.want
                && x.kind(cur) == Some(WinKind::External)
                && x.kind(x.want).is_none()
        }));
        assert_eq!(&Note::Reopen(first), h.notes_but_layouts()[0]);

        // :q on the last window quits
        h.input(":q<CR>");
        assert!(!h.until(|_| false));
    }

    /// Starts Neovim with `cmds` as its `-c` commands, which leave a focused
    /// float current as startup ends, as a plugin's picker does: `vim.g.float`
    /// names it, and `vim.g.base` the window setup should adopt. Checks that
    /// setup adopts that window, gives its tab page an anchor, and leaves the
    /// float open, current and told as the current float, the adopted window
    /// told current before it (SPI-1442).
    fn setup_adopts_the_window_under_a_current_float(cmds: &[&str]) {
        let mut argv = CLEAN.to_vec();
        for cmd in cmds {
            argv.extend(["-c", cmd]);
        }
        let Some(mut h) = Harness::spawn(&argv, 40, 10) else {
            return;
        };
        assert!(h.until(|x| x.wins[0] != 0));
        let [first, anchor] = h.wins;
        assert!(h.until_external(first));
        assert_eq!(Some(WinKind::Ordinary), h.kind(anchor));
        h.sync(&format!(
            "local api = vim.api
            assert({first} == vim.g.base, 'setup adopted {first}, not ' .. vim.g.base)
            assert(api.nvim_win_get_config({first}).external, 'the first window is not external')
            local a = api.nvim_win_get_config({anchor})
            assert(a.relative == '' and not a.external, 'the anchor is not ordinary')
            assert(api.nvim_win_is_valid(vim.g.float), 'the float closed')
            assert(api.nvim_get_current_win() == vim.g.float, 'the float is not current')"
        ));
        let float: i64 = h.eval_str("return tostring(vim.g.float)").parse().unwrap();
        // told as any current float is: it shows in the pane under it, and
        // the window it floats on is told current before it, as if the float
        // opened from it, so the daemon knows Neovim's current window
        h.want = float;
        assert!(h.until(|x| x.notes.contains(&Note::Float(x.want))));
        let at = |n: Note| h.notes.iter().position(|m| *m == n);
        let (told_first, told_float) = (at(Note::Current(first)), at(Note::Float(float)));
        assert!(
            told_first.is_some() && told_first < told_float,
            "{first} not told current before float {float}: {:?}",
            h.notes_but_layouts()
        );
    }

    #[test]
    fn a_float_on_a_window_current_as_startup_ends_has_that_window_adopted() {
        // the float is on the second window, not the first in the layout
        setup_adopts_the_window_under_a_current_float(&[
            "split",
            "lua vim.g.base = vim.fn.win_getid(2)
            vim.g.float = vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), true,
              { relative = 'win', win = vim.g.base, row = 0, col = 0, width = 10, height = 2 })",
        ]);
    }

    #[test]
    fn a_buffer_opened_in_the_anchor_goes_to_the_pane() {
        let Some(mut h) = Harness::spawn(&CLEAN, 40, 10) else {
            return;
        };
        h.boot();
        let anchor = h.wins[1];
        // two panes, so a move on from the anchor could go either way
        let pane = h.adopt_split();
        // where the pane shows no file, as with oil, snacks.nvim's picker
        // takes the anchor for the last ordinary window and opens the file
        // there, cursor and all
        h.sync(
            "vim.bo.buftype = 'nofile'\n\
             _G.pick = function()\n\
             \x20 local b = vim.api.nvim_create_buf(true, false)\n\
             \x20 vim.api.nvim_buf_set_lines(b, 0, -1, false, { 'a', 'b', 'c' })\n\
             \x20 _G.picked = b\n\
             \x20 return b\n\
             end",
        );
        let got = |h: &mut Harness| {
            h.eval_str(&format!(
                "local a = vim.api.nvim_win_get_buf({anchor})\n\
                 return string.format('%s %d %s', vim.api.nvim_win_get_buf({pane}) == picked, \
                 vim.api.nvim_win_get_cursor({pane})[1], vim.b[a].{NAME}_anchor)"
            ))
        };
        h.notes.clear();
        h.lua(&format!(
            "vim.api.nvim_set_current_win({anchor})\n\
             vim.cmd('buffer ' .. pick())\n\
             vim.api.nvim_win_set_cursor(0, {{ 3, 0 }})"
        ));
        h.want = pane;
        assert!(h.until(Harness::is_current));
        assert_eq!("true 3 true", got(&mut h));

        // put there before it's entered: focus still goes with it
        h.notes.clear();
        h.lua(&format!(
            "vim.api.nvim_win_set_buf({anchor}, pick())\n\
             vim.api.nvim_win_set_cursor({anchor}, {{ 3, 0 }})\n\
             vim.api.nvim_set_current_win({anchor})"
        ));
        h.want = pane;
        assert!(h.until(Harness::is_current));
        assert_eq!("true 3 true", got(&mut h));

        // put there without entering it, over a modified buffer with
        // 'nohidden': it goes too, and the changes stay
        h.sync(&format!(
            "_G.edited = vim.api.nvim_create_buf(true, false)\n\
             vim.api.nvim_win_set_buf({pane}, edited)\n\
             vim.o.hidden = false\n\
             vim.api.nvim_buf_set_lines(edited, 0, -1, false, {{ 'changed' }})\n\
             vim.api.nvim_win_set_buf({anchor}, pick())\n\
             vim.api.nvim_win_set_cursor({anchor}, {{ 3, 0 }})\n\
             assert(vim.wait(2500, function() return vim.api.nvim_win_get_buf({pane}) == picked end), 'not moved')\n\
             assert(vim.bo[edited].modified and vim.api.nvim_buf_is_loaded(edited), 'changes lost')"
        ));
        assert_eq!("true 3 true", got(&mut h));
        assert_eq!(Some(WinKind::Ordinary), h.kind(anchor));
    }

    #[test]
    fn a_window_a_plugin_moved_back_into_the_layout_is_external_again_and_keeps_focus() {
        let Some(mut h) = Harness::spawn(&CLEAN, 40, 10) else {
            return;
        };
        h.boot();
        let anchor = h.wins[1];
        let split = h.adopt_split();

        // as edgy.nvim does on WinResized: back into the layout. Nothing told the
        // daemon, so only Neovim can put it back.
        h.sync(&format!(
            "vim.api.nvim_win_set_config({split}, {{ split = 'left', win = {anchor} }})"
        ));
        h.expect_external(split);
        h.sync(&format!(
            "local win = {split}\n\
             assert(vim.api.nvim_get_current_win() == win, 'lost focus')\n\
             assert(vim.w[win].edgy_disable, 'edgy.nvim would move it again')"
        ));
        assert!(h.until_external(split));
    }

    fn mv(dir: Direction, count: u32) -> Note {
        Note::Direction(Move { dir, count })
    }

    #[test]
    fn c_w_hjkl_send_a_direction_and_leave_the_current_window_c_w_w_still_cycles() {
        let Some(mut h) = Harness::start() else {
            return;
        };
        let first = h.wins[0];
        let split = h.split_and_adopt();

        // Neovim can't tell where the panes sit: it only says which way
        h.notes.clear();
        h.input("<C-w>l<C-w><C-k>3<C-w>j");
        // the other spellings: <C-h> arrives as <BS> from a terminal
        h.input("<C-w><BS><C-w><Left><C-w><Down><C-w><Up><C-w><Right>");
        // from Visual mode too
        h.input("v<C-w>h<Esc>");
        // a mapping built on them, as LazyVim's
        h.input(":nmap <lt>C-h> <lt>C-w>h<CR><C-h>");
        h.barrier();
        h.expect_notes(&[
            mv(Direction::Right, 1),
            mv(Direction::Up, 1),
            mv(Direction::Down, 3),
            mv(Direction::Left, 1),
            mv(Direction::Left, 1),
            mv(Direction::Down, 1),
            mv(Direction::Up, 1),
            mv(Direction::Right, 1),
            mv(Direction::Left, 1),
            mv(Direction::Left, 1),
        ]);

        // <C-w>w and <C-w>W cycle as before: through the anchor to the first window
        h.notes.clear();
        h.input("<C-w>w");
        h.want = first;
        assert!(h.until(Harness::is_current));
        h.notes.clear();
        h.input("<C-w>W");
        h.want = split;
        assert!(h.until(Harness::is_current));
    }

    #[test]
    fn a_new_tab_pages_window_is_marked_and_closing_it_closes_the_tab_page() {
        let Some(mut h) = Harness::spawn(&CLEAN, 40, 10) else {
            return;
        };
        h.boot();
        let first = h.wins[0];

        h.notes.clear();
        h.input(":tabnew<CR>");
        assert!(h.until(|x| {
            let cur = x.last_current();
            cur != 0 && x.kind(cur) == Some(WinKind::Ordinary)
        }));
        let tab = h.last_current();
        let tab_note = h.split_note(tab).unwrap();
        assert!(tab_note.tab != 0);
        // from the window current before, whose pane it opens in when it
        // gets no tab page area
        assert_eq!(
            Split {
                win: tab,
                side_by_side: false,
                before: false,
                from: first,
                tab: tab_note.tab
            },
            tab_note
        );
        adopt(&mut h.nvim, tab, 30, 8);
        h.nvim.flush().unwrap();
        h.want = tab;
        assert!(h.until(|x| x.kind(x.want) == Some(WinKind::External)));

        h.notes.clear();
        h.input(":vsplit<CR>");
        assert!(h.until(|x| {
            let cur = x.last_current();
            cur != 0 && cur != x.want && x.kind(cur) == Some(WinKind::Ordinary)
        }));
        let split = h.last_current();
        // a split in it belongs to it
        assert_eq!(tab_note.tab, h.split_note(split).unwrap().tab);
        // its first window closing leaves the tab page to its other windows, as
        // Diffview replaces it
        close(&mut h.nvim, tab);
        h.nvim.flush().unwrap();
        h.gone = tab;
        assert!(h.until(|x| x.kind(x.gone).is_none()));
        h.command(&format!(
            "if tabpagenr('$') != 2 || !nvim_win_is_valid({split}) | throw 'tab page closed' | endif | call rpcnotify(0, '{NAME}_win', 4242)"
        ));
        h.want = 4242;
        assert!(h.until(Harness::is_current));

        // the last pane went away: the tab page goes with its anchor, back to the first
        h.notes.clear();
        close(&mut h.nvim, split);
        h.nvim.flush().unwrap();
        h.want = first;
        h.gone = split;
        assert!(h.until(|x| x.is_current() && x.kind(x.gone).is_none()));
        // an error fails the wait; else a made-up report ends it
        h.command(&format!(
            "if tabpagenr('$') != 1 || win_getid() != {first} | throw 'tab page left' | endif | call rpcnotify(0, '{NAME}_win', 4242)"
        ));
        h.want = 4242;
        assert!(h.until(Harness::is_current));
    }

    #[test]
    fn tabclose_reopens_a_floating_tab_pages_windows_that_followed_in_and_keeps_it() {
        let Some(mut h) = Harness::spawn(&CLEAN, 40, 10) else {
            return;
        };
        h.boot();
        let first = h.wins[0];

        // floating tab pages 2 and 3, each with a window; 3 is current, so
        // every external window sits in it
        let mut wins = Vec::new();
        for _ in 0..2 {
            h.input(":tabnew<CR>");
            assert!(h.until(|x| {
                let cur = x.last_current();
                cur != 0 && cur != x.want && x.kind(cur) == Some(WinKind::Ordinary)
            }));
            let win = h.last_current();
            adopt(&mut h.nvim, win, 30, 8);
            h.nvim.flush().unwrap();
            h.want = win;
            assert!(h.until(|x| x.kind(x.want) == Some(WinKind::External)));
            wins.push(win);
        }
        let tab = h.split_note(wins[0]).unwrap().tab;

        h.notes.clear();
        h.input(":tabclose<CR>");
        h.gone = wins[1];
        assert!(h.until(|x| {
            let reopened = x.notes.iter().filter(|n| {
                matches!(n, Note::Reopened { new, .. } if x.kind(*new) == Some(WinKind::External))
            });
            reopened.count() == 2 && x.kind(x.gone).is_none()
        }));
        let mut olds = Vec::new();
        let mut new = 0;
        for note in &h.notes {
            if let Note::Reopened { old, new: n } = note {
                olds.push(*old);
                if *old == wins[0] {
                    new = *n;
                }
            }
        }
        olds.sort();
        assert_eq!(vec![first, wins[0]], olds);
        // tab page 2 stays, with its window in its layout again. Checked
        // after what's scheduled, as closing a tab page is.
        let from = h.notes.len();
        h.lua(&format!(
            "vim.schedule(function() if vim.fn.tabpagenr('$') == 2 and vim.api.nvim_tabpage_is_valid({tab}) then vim.rpcnotify(0, '{NAME}_win', 4242) end end)"
        ));
        h.until_current_since(from, 4242);
        h.want = new;
        assert!(h.until(|x| {
            x.last_layout(tab)
                .is_some_and(|l| l.items().len() == 1 && l.items()[0].win == x.want)
        }));

        // still floating: it closes with its last window
        close(&mut h.nvim, new);
        h.nvim.flush().unwrap();
        h.gone = new;
        assert!(h.until(|x| x.kind(x.gone).is_none()));
        let from = h.notes.len();
        h.lua(&format!(
            "vim.schedule(function() if vim.fn.tabpagenr('$') == 1 and not vim.api.nvim_tabpage_is_valid({tab}) then vim.rpcnotify(0, '{NAME}_win', 4343) end end)"
        ));
        h.until_current_since(from, 4343);
    }

    /// A Lua tabline, as bufferline's: tabs from the left, then `R` and the
    /// width it laid out to, right-aligned. Shown with `showtabline=2`.
    const LUA_TABLINE: &str = "_G.tl = function() return 'L%=R' .. vim.o.columns end\n\
         vim.o.tabline = '%!v:lua.tl()'\n\
         vim.o.showtabline = 2";

    #[test]
    fn a_lua_tabline_lays_out_to_the_tabline_width_and_blanks_the_rest() {
        let Some(mut h) = Harness::start_sized(60, 10) else {
            return;
        };
        h.sync(LUA_TABLINE);
        h.until_laid_out_to(60, 'L', 'R');

        h.set_tabline_width(Some(30));
        h.until_laid_out_to(30, 'L', 'R');
        h.sync(&format!("assert(vim.g.{NAME}_tabline_width == 30)"));
        // the screen is as wide as before
        h.sync("assert(vim.o.columns == 60)");
    }

    /// Adopts every window that isn't external yet, as the daemon gives each
    /// new window a pane.
    fn adopt_all() -> String {
        format!("for _, w in ipairs(vim.api.nvim_list_wins()) do {NAME}.adopt(w, 20, 5) end")
    }

    #[test]
    fn laststatus_3_shows_the_statusline_in_every_windows_pane() {
        let argv = [
            "nvim",
            "--clean",
            "--embed",
            "-n",
            "--cmd",
            "set laststatus=3 statusline=GLOBAL",
        ];
        let Some(mut h) = Harness::spawn(&argv, 40, 10) else {
            return;
        };

        // set before neopane started: Neovim alone would draw no statusline here
        assert!(h.until(|x| {
            x.wins[0] != 0 && x.grid_height(x.wins[0]) == 9 && x.row_starts(x.wins[0], 8, "GLOBAL")
        }));
        let first = h.wins[0];
        let split = h.split_and_adopt();
        h.both_show(first, split, "GLOBAL");

        // set after it started: the value changes from 2, so OptionSet fires
        h.input(":set laststatus=3 statusline=LATER<CR>");
        h.both_show(first, split, "LATER");

        // set in an autocommand, as LazyVim does for lualine: no OptionSet
        h.input(":set laststatus=2<CR>:autocmd User Later ++once set laststatus=3 statusline=INAUTO<CR>:doautocmd User Later<CR>");
        h.both_show(first, split, "INAUTO");

        // From here no pane's statusline may go blank. A global statusline plugin
        // keeps only the current window's 'statusline' up to date: the other
        // panes show that line, whichever window is current.
        h.input(":lua vim.api.nvim_create_autocmd('OptionSet', { pattern = 'statusline', callback = function() if vim.v.option_new == '' then vim.g.blanked = 1 end end })<CR>");
        h.input(":setlocal statusline=CURRENT<CR>");
        h.both_show(first, split, "CURRENT");
        // the other window current: its own line, set for that window only
        h.input(&format!(
            ":lua vim.api.nvim_set_current_win({first}); vim.wo[0][0].statusline = 'OTHER'<CR>"
        ));
        h.both_show(first, split, "OTHER");
        // and back: the pane that showed a copy has its own line again
        h.input(&format!(":call nvim_set_current_win({split})<CR>"));
        h.both_show(first, split, "CURRENT");
        // changed in an autocommand: no OptionSet
        h.input(
            ":autocmd User Chg ++once setlocal statusline=INAUTOCMD<CR>:doautocmd User Chg<CR>",
        );
        h.both_show(first, split, "INAUTOCMD");

        // a focused float: the panes keep their line
        h.input(":lua vim.api.nvim_open_win(vim.api.nvim_create_buf(false, true), true, { relative = 'editor', row = 1, col = 1, width = 8, height = 2 })<CR>");
        h.input(":set laststatus=3<CR>");
        h.both_show(first, split, "INAUTOCMD");
        h.input(":close<CR>:setlocal statusline=AFTER<CR>");
        h.both_show(first, split, "AFTER");

        h.command(&format!(
            "if get(g:, 'blanked') | throw 'a pane lost its statusline' | endif | call rpcnotify(0, '{NAME}_win', 4242)",
        ));
        h.want = 4242;
        assert!(h.until(Harness::is_current));
    }

    /// The windows of `layout`, left to right, if it's one row of them: into `out`.
    fn layout_row(layout: &Layout, out: &mut [Node]) {
        let nodes = layout.items();
        assert_eq!(Kind::Row, nodes[0].kind);
        let mut n: usize = 0;
        for kid in layout.kids(0) {
            assert_eq!(Kind::Window, nodes[kid].kind);
            if n < out.len() {
                out[n] = nodes[kid];
            }
            n += 1;
        }
        assert_eq!(out.len(), n);
    }

    #[test]
    fn a_tab_page_built_as_diffview_does_reports_its_layout_final_order_and_sizes() {
        let Some(mut h) = Harness::start_sized(120, 30) else {
            return;
        };
        let first = h.wins[0];

        // a tab page with a pivot window; two windows left of it, the pivot
        // closed, then a narrow file panel left of all: made in the order
        // old, new, panel, shown as panel, old, new
        h.notes.clear();
        h.lua(&format!(
            "local api = vim.api\n\
             vim.cmd('tabnew')\n\
             local pivot = api.nvim_get_current_win()\n\
             for _ = 1, 2 do\n\
             \x20 api.nvim_win_call(pivot, function() vim.cmd('aboveleft vsplit') end)\n\
             end\n\
             api.nvim_win_close(pivot, true)\n\
             vim.cmd('topleft vsplit')\n\
             vim.cmd('vertical resize 20')\n\
             vim.rpcnotify(0, '{NAME}_win', 4242)",
        ));
        // the layout comes once the command is done
        assert!(h.until(|x| x.notes.iter().any(|n| matches!(n, Note::Layout(_)))));
        let mut made: Vec<i64> = Vec::new();
        let mut tab: i64 = 0;
        for note in &h.notes {
            if let Note::Split(s) = note {
                made.push(s.win);
                if s.tab != 0 {
                    tab = s.tab;
                }
            }
        }
        // the pivot, old, new, panel: the layout names the three left, by size
        assert_eq!(4, made.len());
        let mut shown = [Node::default(); 3];
        let layout = *h.last_layout(tab).expect("NoLayout");
        layout_row(&layout, &mut shown);
        assert_eq!(made[3], shown[0].win);
        assert_eq!(made[1], shown[1].win);
        assert_eq!(made[2], shown[2].win);
        assert!(shown[0].w >= 15 && shown[0].w <= 25);
        assert!(shown[1].w > 30 && shown[2].w > 30);

        // once external, they're out of Neovim's own layout: it's still told
        h.tab = tab;
        h.watch = [made[1], made[2], made[3]];
        for win in h.watch {
            adopt(&mut h.nvim, win, 30, 8);
        }
        h.nvim.flush().unwrap();
        assert!(h.until(Harness::watched_external));
        layout_row(h.last_layout(tab).unwrap(), &mut shown);
        assert_eq!(made[3], shown[0].win);
        assert_eq!(made[1], shown[1].win);
        assert_eq!(made[2], shown[2].win);
        assert!(shown[0].w < shown[1].w && shown[0].w < shown[2].w);

        // the panel closing leaves the other two
        h.notes.clear();
        close(&mut h.nvim, made[3]);
        h.nvim.flush().unwrap();
        assert!(h.until(|x| x.last_layout(x.tab).is_some_and(|l| l.len == 3)));
        let mut two = [Node::default(); 2];
        layout_row(h.last_layout(tab).unwrap(), &mut two);
        assert_eq!(made[1], two[0].win);
        assert_eq!(made[2], two[1].win);

        // a file panel again, toggled back on: leftmost again, the others keeping their shares
        h.notes.clear();
        h.lua("vim.cmd('topleft vsplit')\nvim.cmd('vertical resize 20')");
        assert!(h.until(|x| x.last_layout(x.tab).is_some_and(|l| l.len == 4)));
        layout_row(h.last_layout(tab).unwrap(), &mut shown);
        assert_eq!(made[1], shown[1].win);
        assert_eq!(made[2], shown[2].win);
        assert!(shown[0].w >= 15 && shown[0].w <= 25);
        // 59 and 39 cells before
        assert!(shown[1].w > shown[2].w + 10);

        // Diffview's Panel:resize, on a window that's external: Neovim's size
        // for it is the layout's, not what its pane fits it to
        h.notes.clear();
        h.lua(&format!("vim.api.nvim_win_set_width({}, 45)", made[1]));
        assert!(h.until(|x| {
            let Some(l) = x.last_layout(x.tab) else {
                return false;
            };
            l.items()
                .iter()
                .any(|node| node.kind == Kind::Window && node.w == 45)
        }));

        // a window as wide as the editor leaves the layout's windows a cell
        // for all of them: every size is still at least one
        h.notes.clear();
        h.lua("vim.cmd('vnew')\nvim.cmd('vertical resize 999')");
        assert!(h.until(|x| x.last_layout(x.tab).is_some_and(|l| l.len == 5)));
        for node in h.last_layout(tab).unwrap().items() {
            assert!(node.w >= 1 && node.h >= 1);
        }

        // :tabclose, as :DiffviewClose does: the windows go, and the window
        // current before comes back, reopened as it was
        h.notes.clear();
        h.input(":tabclose<CR>");
        assert!(h.until(|x| {
            for note in &x.notes {
                if let Note::Reopened { new, .. } = note
                    && x.kind(*new) == Some(WinKind::External)
                {
                    return x.last_current() == *new
                        && x.kind(x.watch[0]).is_none()
                        && x.kind(x.watch[1]).is_none();
                }
            }
            false
        }));
        for note in &h.notes {
            if let Note::Reopened { old, .. } = note {
                assert_eq!(first, *old);
            }
        }
        h.command(&format!(
            "if tabpagenr('$') != 1 | throw 'tab page left' | endif | call rpcnotify(0, '{NAME}_win', 4242)",
        ));
        h.want = 4242;
        assert!(h.until(Harness::is_current));
    }

    /// Two tab pages, every window in a pane: the first holds `a` and `b`,
    /// the second `c`, current. Returns them.
    fn two_tab_pages(h: &mut Harness) -> [i64; 3] {
        let a = h.wins[0];
        h.sync(&format!("vim.cmd('vsplit')\n{}", adopt_all()));
        let b = h.eval_str("return tostring(vim.api.nvim_get_current_win())");
        h.sync(&format!("vim.cmd('tabnew')\n{}", adopt_all()));
        let c = h.eval_str("return tostring(vim.api.nvim_get_current_win())");
        [a, b.parse().unwrap(), c.parse().unwrap()]
    }

    #[test]
    fn going_to_an_invalid_window_leaves_the_current_one_alone() {
        let Some(mut h) = Harness::start() else {
            return;
        };
        let current = h.current();
        h.sync(&format!("{NAME}.go(999999)"));
        assert_eq!(current, h.current());
    }

    #[test]
    fn focusing_a_pane_of_another_tab_page_makes_that_tab_page_current() {
        let Some(mut h) = Harness::start() else {
            return;
        };
        let [a, b, c] = two_tab_pages(&mut h);
        // the second tab page has a directory of its own
        h.sync("vim.cmd('tcd /')");
        h.record(&["TabLeave", "TabEnter", "DirChanged"]);

        h.focus_pane(b);
        assert_eq!("1", h.tabpagenr());
        assert_eq!("TabLeave DirChanged TabEnter", h.fired());

        h.focus_pane(a);
        assert_eq!("1", h.tabpagenr());
        assert_eq!("", h.fired());

        h.focus_pane(c);
        assert_eq!("2", h.tabpagenr());
        assert_eq!("TabLeave DirChanged TabEnter", h.fired());
    }

    #[test]
    fn a_float_group_panes_floats_move_into_the_tab_page_entered_and_belong_to_their_own() {
        let Some(mut h) = Harness::start_sized(60, 10) else {
            return;
        };
        let [a, _, c] = two_tab_pages(&mut h);
        h.sync("vim.o.showtabline = 2");
        h.focus_pane(a);
        let [top, kid, other] = h.open_picker();
        carry(&mut h.nvim, &[vec![top]]);
        h.record(&["WinClosed", "WinNew"]);

        // the picker's floats come along, still drawn; the other float stays
        // hidden in its tab page
        h.focus_pane(c);
        assert_eq!("2 2 1", h.tab_numbers(&[top, kid, other]));
        assert_eq!("", h.fired());
        h.barrier();
        assert_eq!(Some(WinKind::Float), h.kind(top));
        assert_eq!(Some(WinKind::Float), h.kind(kid));
        // the first tab page's label still counts them: its two windows and
        // the picker's two
        h.until_tabline_starts_with(" 4 ");

        // and back
        h.focus_pane(a);
        assert_eq!("1 1 1", h.tab_numbers(&[top, kid, other]));

        // the tab page they sit in closes: they go back to their own first
        h.focus_pane(c);
        h.input(":tabclose<CR>");
        h.barrier();
        assert_eq!("1 1 1", h.tab_numbers(&[top, kid, other]));
    }

    #[test]
    fn a_float_group_panes_floats_close_with_their_tab_page_wherever_they_sit() {
        let Some(mut h) = Harness::start_sized(60, 10) else {
            return;
        };
        let [a, _, _] = two_tab_pages(&mut h);
        let [top, kid, _] = h.open_picker();
        carry(&mut h.nvim, &[vec![top]]);
        h.focus_pane(a);
        assert_eq!("1 1", h.tab_numbers(&[top, kid]));
        h.input(":tabclose 2<CR>");
        h.barrier();
        h.sync("");
        assert_eq!("0 0", h.tab_numbers(&[top, kid]));
    }

    // Neovim 0.12's :tabclose loops forever on a current float it can't close
    // for its unsaved changes (SPI-1112); every window here floats, external
    // ones too.

    #[test]
    fn tabclose_with_unsaved_changes_in_the_current_window_fails_as_for_a_split() {
        let Some(mut h) = Harness::start() else {
            return;
        };
        let [_, _, c] = two_tab_pages(&mut h);
        h.give_unsaved_changes(c);
        assert_eq!("E445", h.try_command("tabclose"));
        h.barrier();
        assert_eq!("2", h.tab_count());
        assert_eq!("2", h.tabpagenr());
        // back in the window it was in, never the hidden anchor
        assert_eq!(c, h.current());
        assert_eq!(Some(WinKind::External), h.kind(c));
    }

    #[test]
    fn gt_goes_to_the_tab_pages_last_current_window_its_own_even_if_that_closed() {
        let Some(mut h) = Harness::start() else {
            return;
        };
        let [a, b, c] = two_tab_pages(&mut h);
        h.focus_pane(a);
        h.focus_pane(c);
        h.notes.clear();
        h.input("gt");
        h.until_current_since(0, a);
        assert_eq!("1", h.tabpagenr());

        // the first tab page's last current window closes while it's left:
        // Neovim would go to its hidden anchor, and on to the window current
        // before, the second's
        h.focus_pane(b);
        h.focus_pane(c);
        close(&mut h.nvim, b);
        h.nvim.flush().unwrap();
        h.gone = b;
        assert!(h.until(|x| x.kind(x.gone).is_none()));
        h.notes.clear();
        h.input("gt");
        h.until_current_since(0, a);
        h.barrier();
        assert_eq!("1", h.tabpagenr());
        assert_eq!(
            a,
            h.eval_str("return tostring(vim.api.nvim_get_current_win())")
                .parse::<i64>()
                .unwrap()
        );
    }
}
