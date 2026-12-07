//! Links a pane provider's terminal to a Neovim window. The three parts arrive in any
//! order.
//!
//! A `Pane` is a plain value whose Surface is boxed (only the Surface needs a
//! stable address), and the rest of the daemon refers to a pane by its `id`,
//! a `u32` looked up in `Panes`, which a borrow of `Panes` couldn't outlive
//! anyway.

use super::dir::Address;
use super::event_loop::{self, Loop};
use super::live_layout::Area;
use super::pane_layout::PaneLayout;
use super::provider::{Ask, Direction, TerminalId};
use super::surface::Surface;
use crate::attach::{self, End, Ending, PaneId, Transport};
use crate::name::NAME;
use crate::nvim::windows::Split;
use crate::screen::float_groups::Group;

/// Never 0: Neovim's API reads 0 as the current window.
pub(crate) type NeovimWindowHandle = i64;

/// An accepted self-attach: its terminal, the pane provider's id for it if
/// known, and what its hello says of it, for choosing a pane provider and
/// its reach.
pub(crate) struct SelfAttach {
    pub surface: Box<Surface>,
    pub terminal: Option<TerminalId>,
    pub hello: Option<Box<AttachHello>>,
}

/// What an attach's hello says of its terminal, as choosing a pane
/// provider, its context variables and its `find` read it (ADRs 0006, 0007).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AttachHello {
    /// The helper's.
    pub pid: u32,
    pub tty: Vec<u8>,
    /// Why `tty` is empty, as the helper says: for the log.
    pub tty_why: Option<String>,
    /// Its terminal's device (`st_rdev`), of the terminal handed over, or of
    /// `tty` when relayed.
    pub device: Option<u64>,
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    /// Its working directory, where a config it chooses with runs.
    pub cwd: Vec<u8>,
    /// The `--provider` hint.
    pub hint: Option<String>,
}

impl AttachHello {
    /// `why`, a `find` failure, with why the hello's `tty` is empty, if the
    /// helper said: so the log names the cause, not only the symptom.
    pub(crate) fn explain(&self, why: &str) -> String {
        match &self.tty_why {
            Some(cause) if self.tty.is_empty() => format!("{why} ({cause})"),
            _ => why.to_string(),
        }
    }

    /// The `attach` a config chooses with (#93 decision 7), the daemon being
    /// named `daemon`.
    pub(crate) fn for_config(&self, daemon: &str) -> crate::config::Attach {
        crate::config::Attach {
            env: self.env.clone(),
            cwd: self.cwd.clone(),
            tty: self.tty.clone(),
            pid: self.pid,
            daemon: daemon.to_string(),
            provider: self.hint.clone(),
        }
    }
}

/// Whether a pane's terminal is in the pane provider's reach (ADR 0006):
/// a window opened from a pane out of reach is drawn in that pane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Reach {
    /// As a requested pane is, which the pane provider made.
    #[default]
    In,
    /// Its `find` is on its way: windows opened from it wait.
    Finding,
    Out,
}

impl SelfAttach {
    /// Ends the attach as failed, with `message` for its helper to print.
    pub(crate) fn fail(self, message: &str) {
        self.surface.destroy(Ending::Failed, message);
    }
}

pub(crate) struct Pane {
    /// The daemon's own number for it, for its loop tokens.
    pub id: u32,
    /// Its pane id: the one its helper's hello names, for a requested pane;
    /// minted as it attaches, for a self-attached one.
    pub attach_id: Option<PaneId>,
    /// Its terminal attached of its own accord. Placement never moves it.
    pub self_attached: bool,
    /// The file a self-attached pane asked to show, until it has a window.
    pub opening: Option<FileAt>,
    /// Its terminal's id, from the pane provider: Rex's is its block.
    pub terminal: Option<TerminalId>,
    /// None for a floating pane of floats, and a self-attached pane before
    /// it takes a window.
    /// Of a pane showing several windows, the one last current in it.
    pub neovim_window_handle: Option<NeovimWindowHandle>,
    /// The windows it shows, laid out as Neovim lays out splits, once it shows
    /// more than one: windows that had no terminal of their own (ADR 0009).
    pub layout: Option<PaneLayout>,
    /// The size each window of `layout` was last asked to be.
    pub layout_asked: Vec<(NeovimWindowHandle, LastAskedWinSize)>,
    /// Owned.
    pub terminal_surface: Option<Box<Surface>>,
    pub closing: Option<Close>,
    /// Its window's home tab page, if that tab page gets a tab page area of
    /// its own (ADR 0012), else 0. Its windows share that area.
    pub tab: i64,
    /// The tab page whose windows it shows, as the window split notes name
    /// it: 0 for the first.
    pub shown_tab: i64,
    /// The pane layouts of the other tab pages whose windows it holds,
    /// the one shown last, last (ADR 0012).
    pub held: Vec<Held>,
    /// Set for a float group pane, showing a group of floats, not a window.
    pub layer: Option<Layer>,
    /// Its layout area, as the live layout last said (ADR 0008).
    pub area: Area,
    /// When an `Unreported` pane becomes its own area: a second after its
    /// terminal attached with its id.
    pub report_due: Option<std::time::Instant>,
    /// A new split's terminal said the size the pane provider gives one it
    /// hasn't laid out yet: its window keeps the guessed size until the first
    /// size message, a second, or the pane provider is dropped.
    pub awaiting_size: bool,
    /// The size its terminal was asked to open at, cols x rows. A guess, not
    /// its size: the pane provider may have opened it at another.
    pub opened_size: Option<[u32; 2]>,
    /// Opened by `open`, for want of `open_beside`: where it is placed, with
    /// `place_beside`, once it has its terminal id and its terminal has
    /// attached (ADR 0006).
    pub placing: Option<Placing>,
    pub last_asked_win_size: LastAskedWinSize,
    /// Where Neovim split a requested pane's window off: where it is drawn
    /// if its terminal never comes (#112).
    pub split: Option<Split>,
    /// Its terminal's hello, once attached, as choosing and reach read it:
    /// a pane provider chosen again checks the reach of every pane by it.
    pub hello: Option<Box<AttachHello>>,
    pub reach: Reach,
    /// Its terminal has the pane title, written before its first `find`
    /// (ADR 0006).
    pub titled: bool,
    /// In a pair, the id the terminal provider's open printed: the one
    /// `close` takes, `terminal` being the layout provider's (ADR 0006).
    pub close_terminal: Option<TerminalId>,
    /// Its open was answered, with an id or none.
    pub open_answered: bool,
    /// When a requested pane whose terminal is open stops waiting for it to
    /// attach (#88 decision 15).
    pub attach_due: Option<std::time::Instant>,
}

/// A tab page's windows a pane holds while it shows another's (ADR 0012):
/// it shows them again once one of them becomes current.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Held {
    pub tab: i64,
    /// Its window last current in the pane.
    pub win: NeovimWindowHandle,
    /// Its windows, once there are several.
    pub layout: Option<PaneLayout>,
    pub layout_asked: Vec<(NeovimWindowHandle, LastAskedWinSize)>,
}

impl Held {
    fn holds(&self, win: NeovimWindowHandle) -> bool {
        self.win == win || self.layout.as_ref().is_some_and(|l| l.contains(win))
    }

    /// Its windows, top left first.
    pub(crate) fn windows(&self) -> Vec<NeovimWindowHandle> {
        match &self.layout {
            Some(l) => l.windows(),
            None => vec![self.win],
        }
    }
}

/// Takes the windows `gone` says closed out of a tab page's windows in a
/// pane: `layout`, if it has several, `win` the one last current there, and
/// `asked` the sizes they were asked to be. Whether any is left: then `win`
/// is one of them, and a layout of one goes; else `win` is the last that
/// went.
fn close_in(
    layout: &mut Option<PaneLayout>,
    win: &mut NeovimWindowHandle,
    asked: &mut Vec<(NeovimWindowHandle, LastAskedWinSize)>,
    gone: &impl Fn(NeovimWindowHandle) -> bool,
    opts: super::pane_layout::Options,
) -> bool {
    let Some(l) = layout else {
        return !gone(*win);
    };
    for w in l.windows() {
        if gone(w) && !l.close(w, opts) {
            *win = w;
            *layout = None;
            asked.clear();
            return false;
        }
    }
    let left = l.windows();
    if !left.contains(win) {
        *win = left[0];
    }
    asked.retain(|(w, _)| left.contains(w));
    if !l.is_split() {
        *layout = None;
        asked.clear();
    }
    true
}

/// A file a self-attach asks for, absolute, and the cursor's line in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileAt {
    pub file: Vec<u8>,
    pub line: Option<u32>,
}

/// Where a pane opened by `open` goes: beside `origin`'s terminal, as
/// `place_beside` takes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placing {
    pub origin: TerminalId,
    pub dir: Direction,
    pub size: u32,
    pub ratio: f64,
}

impl Placing {
    /// The `place_beside` that puts `terminal` there.
    pub(crate) fn ask(self, terminal: TerminalId) -> Ask {
        Ask::PlaceBeside {
            terminal,
            origin: self.origin,
            dir: self.dir,
            size: self.size,
            ratio: self.ratio,
        }
    }
}

/// What `Pane::last_asked_win_size` holds: the grid, and the window's cols x rows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LastAskedWinSize {
    pub grid: u32,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Fit {
    #[default]
    None,
    /// The request's id.
    Asked(u32),
    /// Answered: the next flush has the new layout.
    Answered,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Layer {
    pub group: Group,
    /// Its floats being refitted to its first size: not drawn until Neovim
    /// has answered and redrawn them, so the guessed size never shows.
    pub fit: Fit,
    /// Its terminal's rect in its layout area, as the live layout last said:
    /// x, y, w, h. None until it says.
    pub rect: Option<[f64; 4]>,
    /// The cells at each edge of `rect` that aren't its terminal's, such as
    /// a frame: left, top, right, bottom.
    pub inset: [u16; 4],
}

impl Layer {
    /// A layer for `group`, not yet placed.
    pub(crate) fn new(group: Group) -> Layer {
        Layer {
            group,
            fit: Fit::None,
            rect: None,
            inset: [0; 4],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Close {
    /// The terminal hung up, so its helper isn't told.
    TerminalHungUp,
    WindowClosed,
    RequestFailed,
    Shutdown,
}

/// Above Daemon's fixed tokens, so they never clash.
pub(crate) const TOKEN_BASE: usize = 32;

/// Which of a pane's fds an event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PaneFd {
    HelperSocket = 0,
    /// The terminal's input under `fd`, and the room its output waits for,
    /// on the terminal or, under `relay`, the helper socket.
    Terminal = 1,
}

/// What `decode_token` finds in a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecodedToken {
    pub id: u32,
    pub source_fd: PaneFd,
}

/// The pane may be gone; look it up by id.
pub(crate) fn decode_token(t: usize) -> DecodedToken {
    DecodedToken {
        id: u32::try_from((t - TOKEN_BASE) / 2).expect("pane token out of range"),
        source_fd: if (t - TOKEN_BASE).is_multiple_of(2) {
            PaneFd::HelperSocket
        } else {
            PaneFd::Terminal
        },
    }
}

/// The command a requested pane's terminal runs: `{attach}`, with the pane
/// id minted for it, and `--transport relay` under the relay diagnostic.
pub(crate) fn attach_words(
    exe: &std::path::Path,
    address: &Address,
    transport: Transport,
    pane: &Pane,
) -> Vec<String> {
    let id = pane
        .attach_id
        .as_ref()
        .expect("a requested pane has a pane id");
    attach::attach_command(exe.as_ref(), address.as_arg(), id, transport)
        .iter()
        .map(|w| w.to_string_lossy().into_owned())
        .collect()
}

/// The pane title of the pane with id `id` (ADR 0006): `<name>-` and its
/// token.
pub(crate) fn title(id: &PaneId) -> String {
    format!("{NAME}-{}", id.token())
}

/// The line an ending carries when nothing failed.
fn ending_message(ending: Ending) -> &'static str {
    match ending {
        Ending::Closed => "the pane closed",
        Ending::Quit => "Neovim quit",
        Ending::Stopped => "the daemon was stopped",
        Ending::Failed => "the daemon failed",
        Ending::Detached => "detached",
    }
}

impl Pane {
    /// Its size, cols x rows, as best known: its terminal's once attached,
    /// else the size it was asked to open at.
    pub(crate) fn known_size(&self) -> Option<[u32; 2]> {
        match &self.terminal_surface {
            Some(s) => Some([s.view.cols, s.view.rows]),
            None => self.opened_size,
        }
    }

    /// Whether its terminal is on its way: the daemon asked for it, and its
    /// open is neither answered nor given up.
    pub(crate) fn terminal_on_its_way(&self) -> bool {
        !self.self_attached
            && self.layer.is_none()
            && self.terminal.is_none()
            && !self.open_answered
            && self.closing.is_none()
    }

    /// Whether it holds window `win`: shows it, alone or among others, or
    /// holds it in another tab page's layout.
    pub(crate) fn holds(&self, win: NeovimWindowHandle) -> bool {
        self.shows(win) || self.held.iter().any(|h| h.holds(win))
    }

    /// Whether it shows window `win`, alone or among others.
    pub(crate) fn shows(&self, win: NeovimWindowHandle) -> bool {
        self.neovim_window_handle == Some(win)
            || self.layout.as_ref().is_some_and(|l| l.contains(win))
    }

    /// The windows it holds, those it shows first.
    pub(crate) fn windows(&self) -> Vec<NeovimWindowHandle> {
        let mut out = self.shown_windows();
        for h in &self.held {
            out.extend(h.windows());
        }
        out
    }

    /// The windows it shows.
    pub(crate) fn shown_windows(&self) -> Vec<NeovimWindowHandle> {
        match &self.layout {
            Some(l) => l.windows(),
            None => self.neovim_window_handle.into_iter().collect(),
        }
    }

    /// Shows the tab page of `win`, a window it holds there, if it shows
    /// another: what it showed is held. Whether it swapped.
    pub(crate) fn show_tab_of(&mut self, win: NeovimWindowHandle) -> bool {
        let Some(i) = self.held.iter().position(|h| h.holds(win)) else {
            return false;
        };
        let h = self.held.remove(i);
        if let Some(was) = self.neovim_window_handle {
            self.held.push(Held {
                tab: self.shown_tab,
                win: was,
                layout: self.layout.take(),
                layout_asked: std::mem::take(&mut self.layout_asked),
            });
        }
        self.show_held(h);
        self.neovim_window_handle = Some(win);
        true
    }

    /// Shows `h` in place of what it showed, which is gone.
    fn show_held(&mut self, h: Held) {
        self.shown_tab = h.tab;
        self.neovim_window_handle = Some(h.win);
        self.layout = h.layout;
        self.layout_asked = h.layout_asked;
        self.last_asked_win_size = LastAskedWinSize::default();
        if let Some(s) = &mut self.terminal_surface {
            s.view.full = true;
        }
    }

    /// Its windows that `gone` says closed come out of its layouts, the one
    /// it shows and those it holds, and a held tab page left with none goes.
    /// Whether it still shows a window: of another tab page, the one shown
    /// last, if none of its own is left. Else `neovim_window_handle` is the
    /// last window that went, and the pane ends as a pane of one does.
    pub(crate) fn close_gone(
        &mut self,
        gone: impl Fn(NeovimWindowHandle) -> bool,
        opts: super::pane_layout::Options,
    ) -> bool {
        self.held
            .retain_mut(|h| close_in(&mut h.layout, &mut h.win, &mut h.layout_asked, &gone, opts));
        let Some(mut win) = self.neovim_window_handle else {
            return false;
        };
        let was_split = self.layout.is_some();
        let left = close_in(
            &mut self.layout,
            &mut win,
            &mut self.layout_asked,
            &gone,
            opts,
        );
        self.neovim_window_handle = Some(win);
        if was_split && self.layout.is_none() {
            // one window again, or none: it fills the pane
            self.last_asked_win_size = LastAskedWinSize::default();
        }
        if left {
            return true;
        }
        let Some(h) = self.held.pop() else {
            return false;
        };
        self.show_held(h);
        true
    }

    /// Window `sp.win`, split off as `sp`, joins the layout of its tab page,
    /// `sp.tab`, beside its origin window there, else beside the window last
    /// current there. A tab page new to the pane is held, shown before any
    /// other it holds.
    pub(crate) fn join(&mut self, sp: Split, equalalways: bool) {
        let (layout, last) = if self.shown_tab == sp.tab {
            let last = self
                .neovim_window_handle
                .expect("an origin pane shows a window");
            (&mut self.layout, last)
        } else if let Some(h) = self.held.iter_mut().find(|h| h.tab == sp.tab) {
            (&mut h.layout, h.win)
        } else {
            self.held.insert(
                0,
                Held {
                    tab: sp.tab,
                    win: sp.win,
                    layout: None,
                    layout_asked: Vec::new(),
                },
            );
            return;
        };
        let layout = layout.get_or_insert_with(|| PaneLayout::new(last));
        let origin = if layout.contains(sp.from) {
            sp.from
        } else {
            last
        };
        layout.split(sp.win, origin, sp.side_by_side, sp.before, equalalways);
    }

    /// The tab page whose windows it holds `win` among, if it does.
    pub(crate) fn tab_of(&self, win: NeovimWindowHandle) -> Option<i64> {
        if self.shows(win) {
            return Some(self.shown_tab);
        }
        self.held.iter().find(|h| h.holds(win)).map(|h| h.tab)
    }

    /// Window `new` takes the place of `old`, closed, wherever it holds it,
    /// as a window reopened does.
    pub(crate) fn replace_window(&mut self, old: NeovimWindowHandle, new: NeovimWindowHandle) {
        if self.neovim_window_handle == Some(old) {
            self.neovim_window_handle = Some(new);
            self.last_asked_win_size = LastAskedWinSize::default();
        }
        if let Some(l) = &mut self.layout {
            l.replace(old, new);
        }
        for h in &mut self.held {
            if h.win == old {
                h.win = new;
            }
            if let Some(l) = &mut h.layout {
                l.replace(old, new);
            }
        }
    }

    /// When the ESC that ended the pane's last read, if one waits, is due to
    /// be the Escape key.
    pub(crate) fn escape_deadline(&self) -> Option<std::time::Instant> {
        self.terminal_surface
            .as_ref()
            .and_then(|s| s.forwarder.escape_deadline())
    }

    /// A pane with just `id`: no parts, nothing set.
    fn blank(id: u32) -> Pane {
        Pane {
            id,
            attach_id: None,
            self_attached: false,
            opening: None,
            terminal: None,
            neovim_window_handle: None,
            layout: None,
            layout_asked: Vec::new(),
            terminal_surface: None,
            closing: None,
            tab: 0,
            shown_tab: 0,
            held: Vec::new(),
            layer: None,
            area: Area::Unreported,
            report_due: None,
            awaiting_size: false,
            opened_size: None,
            placing: None,
            last_asked_win_size: LastAskedWinSize::default(),
            split: None,
            attach_due: None,
            hello: None,
            reach: Reach::In,
            titled: false,
            close_terminal: None,
            open_answered: false,
        }
    }

    /// e.g. `<C-w>v`.
    pub(crate) fn from_neovim_window(id: u32, window_handle: NeovimWindowHandle) -> Pane {
        assert!(window_handle != 0);
        Pane {
            neovim_window_handle: Some(window_handle),
            ..Pane::blank(id)
        }
    }

    /// A float group pane for a group of floats.
    pub(crate) fn from_group(id: u32, group: Group) -> Pane {
        Pane {
            layer: Some(Layer::new(group)),
            ..Pane::blank(id)
        }
    }

    /// A self-attached pane for `attach`, a terminal that attached of its
    /// own accord. It has no window yet.
    pub(crate) fn self_attached(id: u32, attach: SelfAttach) -> Pane {
        Pane {
            terminal: attach.terminal,
            terminal_surface: Some(attach.surface),
            hello: attach.hello,
            self_attached: true,
            ..Pane::blank(id)
        }
    }

    /// Whether the pane provider held now opened its terminal: in its
    /// reach whatever `find` says, which runs for it only for its id (#93
    /// decision 17's (c)). A pane rejoining after a new choice isn't.
    pub(crate) fn is_provider_made(&self) -> bool {
        !self.self_attached && self.reach == Reach::In
    }

    /// Whether its terminal attached of its own accord rather than for a
    /// pane the daemon asked for.
    pub(crate) fn is_self_attached(&self) -> bool {
        self.self_attached
    }

    /// The id of the live layout area it's in, if a live layout has it in one.
    pub(crate) fn live_area(&self) -> Option<&str> {
        match &self.area {
            Area::Live { id, .. } => Some(id),
            _ => None,
        }
    }

    /// The self-attach a self-attached pane was made for, taken back from
    /// it; None once its terminal is gone.
    pub(crate) fn into_self_attach(mut self) -> Option<SelfAttach> {
        Some(SelfAttach {
            surface: self.terminal_surface.take()?,
            terminal: self.terminal.take(),
            hello: self.hello.take(),
        })
    }

    /// A floating pane ready to draw its floats.
    pub(crate) fn layer_shown(&self) -> bool {
        self.layer.is_some_and(|l| l.fit == Fit::None)
            && self.terminal_surface.is_some()
            && self.closing.is_none()
    }

    /// A floating pane shown or on its way: its floats stay out of other panes.
    pub(crate) fn layer_hides(&self) -> bool {
        self.layer.is_some() && self.closing.is_none()
    }

    /// Holds the pane id, not a pointer, so a stale event can't reach a freed pane.
    pub(crate) fn token(&self, source_fd: PaneFd) -> usize {
        TOKEN_BASE + 2 * self.id as usize + source_fd as usize
    }

    /// Hanging up makes the helper restore its terminal and exit, and Rex
    /// close the pane. Its helper is told why its attach ends: its pane
    /// closed, or, as the daemon ends, `ending`, with Neovim's `exit` status
    /// if Neovim quit. One that is gone already is told nothing.
    pub(crate) fn deinit(self, ending: Ending, exit: Option<u8>) {
        let ending = match self.closing {
            Some(Close::TerminalHungUp) => return, // the fds close as `self` drops
            Some(Close::WindowClosed | Close::RequestFailed) => Ending::Closed,
            Some(Close::Shutdown) | None => ending,
        };
        let mut end = End::ending(ending, ending_message(ending), false);
        if ending == Ending::Quit {
            end.exit = exit;
        }
        if let Some(surface) = self.terminal_surface {
            surface.end_with(end);
        }
    }

    /// Give helper and terminal fds to the loop
    pub(crate) fn register_with(&self, event_loop: &Loop) -> event_loop::Result<()> {
        let surface = self.terminal_surface.as_ref().expect("no terminal surface");
        event_loop.add_read(surface.helper_fd(), self.token(PaneFd::HelperSocket))?;
        match surface.io.input_fd() {
            Some(fd) => event_loop.add_read(fd, self.token(PaneFd::Terminal)),
            None => Ok(()),
        }
    }

    /// Takes the helper and terminal fds off the loop. Call it before the pane
    /// is hung up: closing the terminal's fd doesn't take it off the loop on
    /// Linux, as the helper and Rex's shell hold copies of it. A pane that was
    /// never registered is fine.
    pub(crate) fn unregister_from(&self, event_loop: &Loop) {
        if let Some(surface) = &self.terminal_surface {
            let _ = event_loop.remove(surface.helper_fd());
            if let Some(fd) = surface.io.input_fd() {
                let _ = event_loop.remove(fd);
            }
        }
    }
}
