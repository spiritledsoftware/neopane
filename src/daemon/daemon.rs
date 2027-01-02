//! The running daemon: Neovim, its grids, the pane provider, a pane per
//! window and a floating pane per group of floats that took focus. After
//! each Neovim flush, `reconcile` gives new windows and float groups panes
//! and hangs up panes whose windows closed; then every pane is drawn.
//
// Ownership notes:
// - The daemon owns the loop, the Neovim client and the pane provider
//   (`event_loop`, `nvim.client`, `provider`), and drops them after its panes
//   (see `Drop`).
// - A pane is passed around by its id, looked up again after anything that
//   may add or remove panes (see `Panes`).
// - `NvimSession` aims forwarders through `PaneForwarders`, which borrows just
//   the panes and grids: the daemon itself can't be borrowed whole while
//   `self.nvim` is.

use std::os::fd::RawFd;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

use super::asks::{self, Asks, Step};
use super::attach_conn::Pending;
use super::event_loop::{Event, Kind, Loop};
use super::exe_stamp::VersionRefused;
use super::float_homes::FloatHomes;
use super::floating_panes::{self, FloatingPanes};
use super::focus_gate::AimForwarder;
use super::geometry::{self, Geometry};
use super::live_layout::{Area, LiveLayout};
use super::nvim_session::{NvimSession, Shrink};
use super::pane::{self, Close, Fit, LastAskedWinSize, Pane, PaneFd, Placing, SelfAttach};
use super::pane_layout::{self, Axis};
use super::panes::Panes;
use super::provider::{
    Answer, Ask, Capability, Direction, PaneProvider, ProviderEvent, TerminalId,
};
use super::provider_focus::ProviderFocus;
use super::surface::{self, Sent, Surface};
use super::tab_placement::{self, Action, PaneMove, Tab, TabPlacement, WindowState};
use super::window_changes::WindowChanges;
use crate::attach::{Ending, Size, Transport};
use crate::log::{self, Point, log_info, log_warn};
use crate::name::NAME;
use crate::nvim::forwarder::{self, FocusReport, Forwarder, Taking};
use crate::nvim::msgpack::{self, Decoder};
use crate::nvim::rpc;
use crate::nvim::windows::{self, Layout};
use crate::screen::float_groups;
use crate::screen::grid::Cell;
use crate::screen::grids::{Grids, WinKind};
use crate::screen::pane_view::{self, LaidOut, Opts, Rect, Separator, Shown, tabline_slice};
use crate::term::input;
use indexmap::IndexMap;

mod attaches;
mod choosing;
pub(crate) mod control;
mod lifetime;
mod open;
mod program_status;
mod self_attach;
mod statuslines;
use attaches::PENDING_BASE;

/// The daemon is a top layer: any error will do.
pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(crate) struct Daemon {
    /// Our executable and the helpers' socket, for new panes' command.
    pub exe: std::path::PathBuf,
    pub sock: super::dir::Address,
    /// How requested panes' helpers attach: `<NAME>_TRANSPORT` as the
    /// daemon started (ADR 0013).
    pub transport: Transport,
    /// The daemon's name and its log's path, as an accepted attach is told.
    pub name: String,
    pub log: String,
    /// Connections waiting for their hello, by loop token.
    pending: Vec<(usize, Pending)>,
    /// The next pending connection's token, past `PENDING_BASE`: never
    /// reused, so a stale event can't reach a newer connection.
    next_pending: usize,
    /// When the hello timer is set to fire, if it is.
    hello_timer_due: Option<Instant>,
    /// What a self-attached pane asked of Neovim for its window, while
    /// unanswered: one at a time, in the order they attached.
    window_ask: Option<self_attach::WindowAsk>,
    /// Self-attaches that may come from Neovim's own terminals, waiting for
    /// it to list them.
    nested_checks: Vec<attaches::NestedCheck>,
    /// The `open` control requests not yet answered.
    opens: open::Opens,
    /// The user a connection's peer must run as: ours.
    uid: u32,
    pub grids: Grids,
    pub panes: Panes,
    pub changes: WindowChanges,
    /// Rows the screen's tabline takes, as Neovim last said. Drawn over the
    /// panes along the top of the Rex window, as it would be over the screen.
    pub tabline_rows: u32,
    /// Rows at the bottom of every pane kept for Neovim's messages and command
    /// line: its 'cmdheight', as last said. One until it says. Each tab page has
    /// its own 'cmdheight', and this follows the current one, for every pane:
    /// those of other tab pages, and of a tab page's floating pane, too. Messages
    /// that show beyond them are drawn over the window, in the focused pane.
    pub msg_rows: u32,
    /// The options panes laying out several windows split and close them by.
    pub split_options: windows::SplitOptions,
    /// The ask for the statuslines neopane draws (`ask_statuslines`).
    pub statuslines_ask: statuslines::OneAsk,
    /// Sizes Neovim gave windows not yet in a pane: window, cols, rows, as a
    /// `Resized` note has them. A window that joins a pane layout takes its.
    pub pending_sizes: Vec<(i64, u32, u32)>,
    /// Where Neovim has the windows of each tab page with a tab page area, as it
    /// last said, and what was done to place their panes to match.
    pub tab_layouts: IndexMap<i64, Tab>,
    /// The live layout last applied to the panes.
    pub live_layout: Option<LiveLayout>,
    /// When the area timer is set to fire, if it is.
    area_timer_due: Option<Instant>,
    /// When the escape timer is set to fire, if it is.
    escape_timer_due: Option<Instant>,
    /// Set by `stop`; `run` returns it.
    pub stopped: Option<StopReason>,
    /// Whether the daemon has a pane, or is past its last (ADR 0003).
    pub(crate) lifetime: lifetime::Lifetime,
    /// What Neovim told of itself that `status` shows, never asking it.
    pub(crate) told: control::Told,
    /// The program status of the terminal buffers (ADR 0021).
    pub(crate) program_status: super::program_status::ProgramStatus,
    /// Ending, as a `stop` asked: attaches are refused, and it stops once
    /// the terminals it requested are closed.
    stopping: bool,
    /// What `status` shows while there's no pane provider: `none`, and why
    /// if it was refused or skipped.
    no_provider: control::NoProvider,
    /// Neovim's exit status, once it has quit and exited: the self-attached
    /// panes' helpers exit with it.
    pub quit_status: Option<u8>,
    /// The acts asked of the pane provider, or waiting to be.
    pub asks: Asks,
    /// When the ask timer is set to fire, if it is.
    ask_timer_due: Option<Instant>,
    /// When the attach timer is set to fire, if it is.
    attach_timer_due: Option<Instant>,
    /// Set once a requested pane's terminal was refused for its version:
    /// while it holds, new windows are drawn in their origin panes (#91
    /// decision 24).
    version_refused: Option<VersionRefused>,
    /// Unshown windows of the first tab page whose terminal won't come,
    /// each waiting for a pane that can draw it, and how it was split off.
    unshown_awaiting_origin: Vec<(i64, windows::Split)>,
    /// Where float groups with no float group pane are drawn (ADR 0010).
    float_homes: FloatHomes,
    /// The tab pages with no tab page area that would get one, each drawn
    /// whole in the pane it opened in, for its life (ADR 0012).
    tabs_in_panes: Vec<i64>,
    /// Which terminal the pane provider has focused, as last said or asked.
    pub focus: ProviderFocus,
    /// A pane with no terminal id whose terminal reported a focus-in, and
    /// when: it becomes current if the report stands `FOCUS_IN_SETTLE_MS`.
    focus_in: Option<(u32, Instant)>,
    /// Terminals just opened whose windows weren't current, until their first
    /// focus report or a deadline: one that took focus gives it back (#86 D8).
    just_opened: Vec<(TerminalId, Instant)>,
    /// The choice running, while its `find` hasn't confirmed it.
    choosing: Option<choosing::Choosing>,
    /// The config file, as found at start: the config chooses if it is
    /// there at a choice (ADR 0007).
    pub config_file: Option<crate::providers::choose::ConfigFile>,
    /// The config running for a choice, and the pane of the choosing
    /// attach, until it answers.
    config_run: Option<(u32, crate::providers::choose::ConfigRun)>,
    /// The built-in default proving which built-in a choice is in, and
    /// the pane of the choosing attach, until it is done.
    default_run: Option<(u32, crate::providers::choose::DefaultRun)>,
    /// The built-in default's `inside` proofs: the real ones, but in tests.
    pub prove: crate::providers::choose::Prove,
    /// Self-attaches that came while a choice ran, waiting their turn.
    waiting_choice: Vec<u32>,
    /// The choosing attach's values of the pane provider's context
    /// variables, in its order: a later self-attach's must match.
    context: Vec<Option<Vec<u8>>>,
    /// Whether the loop watches the pane provider's fd for room to write.
    provider_writes: bool,
    /// What tests have a self-attach choose, given its hello, in place of
    /// the built-in default.
    #[cfg(test)]
    pub test_choose: Option<TestChoose>,
    /// What the first self-attach chose, before Neovim started, for `start`.
    pub first_choice: Option<crate::providers::choose::Chosen>,
    /// The config the first self-attach started running, before Neovim
    /// started, for `start` to wait for.
    pub first_config: Option<crate::providers::choose::ConfigRun>,
    /// The built-in default the first self-attach started proving, before
    /// Neovim started, for `start` to wait for.
    pub first_default: Option<crate::providers::choose::DefaultRun>,
    /// Warnings for Neovim held until it is set up (`warn_when_ready`).
    held_warnings: Vec<String>,
    // Dropped last, in this order: the loop, then the pane provider, then
    // Neovim.
    pub event_loop: Loop,
    /// The pane provider, one at a time: None before a self-attach chooses
    /// one, or once it is dropped, gone or with no terminal in its reach.
    pub provider: Option<Box<dyn PaneProvider>>,
    pub nvim: NvimSession,
}

/// What a test has a self-attach choose, given its hello.
#[cfg(test)]
pub(crate) type TestChoose = Box<dyn FnMut(&pane::AttachHello) -> crate::providers::choose::Chosen>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    NvimExited,
    PaneGone,
    Signal,
    /// A `stop` control request.
    Stopped,
}

impl StopReason {
    /// The reason's name, as logged.
    pub(crate) fn tag_name(self) -> &'static str {
        match self {
            StopReason::NvimExited => "nvim_exited",
            StopReason::PaneGone => "pane_gone",
            StopReason::Signal => "signal",
            StopReason::Stopped => "stopped",
        }
    }
}

/// What a loop event's token names; pane tokens are the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Token {
    Signal,
    NvimChannel,
    HelperListener,
    /// The pane provider's sources.
    Provider,
    FocusTimer,
    LayoutTimer,
    SwitchTimer,
    EscapeTimer,
    HelloTimer,
    AskTimer,
    AreaTimer,
    FocusInTimer,
    AttachTimer,
    ChoiceTimer,
    UnattachTimer,
    StopTimer,
    /// The config's run for a choice is done.
    Config,
    /// The built-in default's proofs for a choice are done.
    Default,
    /// A move heard holds focus acts no longer.
    FocusHoldTimer,
}

impl Token {
    /// The fixed token `token` is, or None for a pane's.
    pub(crate) fn of(token: usize) -> Option<Token> {
        Some(match token {
            0 => Token::Signal,
            1 => Token::NvimChannel,
            2 => Token::HelperListener,
            3 => Token::Provider,
            4 => Token::FocusTimer,
            5 => Token::LayoutTimer,
            6 => Token::SwitchTimer,
            7 => Token::EscapeTimer,
            8 => Token::HelloTimer,
            9 => Token::AskTimer,
            10 => Token::AreaTimer,
            11 => Token::FocusInTimer,
            12 => Token::AttachTimer,
            13 => Token::ChoiceTimer,
            14 => Token::UnattachTimer,
            15 => Token::StopTimer,
            16 => Token::Config,
            17 => Token::Default,
            18 => Token::FocusHoldTimer,
            _ => return None,
        })
    }
}

// the fixed tokens must stay below the pane tokens
const _: () = assert!((Token::FocusHoldTimer as usize) < pane::TOKEN_BASE);

/// How long losing focus waits before Neovim hears of it: focus moving
/// from one pane to another, such as into a floating pane, arrives as an
/// out then an in, and shouldn't fire FocusLost and FocusGained.
const FOCUS_OUT_DELAY_MS: u32 = 80;

/// How long a focus-in report from a pane the pane provider has no id for
/// must stand before the pane becomes current: one that a focus-out follows
/// sooner was focus passing through (#92 decision 19).
const FOCUS_IN_SETTLE_MS: u32 = 80;

/// How long after its open is done a terminal's first focus report may still
/// be the focus it took as it was made (#86 D8).
const JUST_OPENED_MS: u64 = 1000;

/// How often a window switch still unanswered is checked for waiting behind
/// a command that needs a key.
const SWITCH_RECHECK_MS: u32 = 100;

/// How long a new split waits for the app to size it before trusting its
/// terminal's size.
const SPLIT_SIZE_WAIT_MS: u32 = 1000;

/// How long a requested pane whose terminal attached with its id waits for
/// the live layout to report it, before it is its own layout area.
const LAYOUT_WAIT_MS: u32 = 1000;

/// A count on a directional window command repeats the move this many times
/// at most: a window has few panes to cross, and a stray `9999<C-w>l` must not
/// send Rex thousands of requests.
const MAX_DIRECTION_COUNT: u32 = 20;

/// More rows than any terminal has: a 'cmdheight' past it is as good.
const MAX_MSG_ROWS: u32 = 1000;

/// Neovim's screen in a kept daemon before its first attach: a terminal's
/// usual size.
const KEPT_SIZE: [u32; 2] = [80, 24];

/// Most sizes kept for windows not yet in a pane.
const MAX_PENDING_SIZES: usize = 16;

/// Most grids kept out of the panes that aren't floating panes.
const SKIP_MAX: usize = float_groups::MAX_GROUPS * 16;

/// What a pane draws of the screen's tabline, and the column it starts at.
struct Tabline {
    cells: Option<Vec<Cell>>,
    col: u32,
}

/// The terminals of the panes a move is between: the one placed, and the
/// one it is placed beside.
struct Terminals {
    moved: TerminalId,
    origin: TerminalId,
}

/// The moves `plan` of a tab page, to ask as `capability`; the tab page has
/// no tab page area if `no_area`.
struct TabPlan {
    plan: TabPlacement,
    capability: Capability,
    no_area: bool,
}

/// The panes, as `NvimSession` needs them to send input: borrowed apart from the daemon's `nvim`.
pub(crate) struct PaneForwarders<'a> {
    pub panes: &'a mut Panes,
    pub grids: &'a Grids,
}

impl AimForwarder for PaneForwarders<'_> {
    /// Pane `id`'s forwarder, aimed at the grid of its window; None once the
    /// pane is gone.
    fn aim_forwarder(&mut self, id: u32) -> Option<&mut Forwarder> {
        let pane = self.panes.by_id_mut(id)?;
        let grid = geometry::grid_of_pane(self.grids, pane);
        let floating = pane.layer.is_some();
        let surface = pane.terminal_surface.as_mut()?;
        // a floating pane's default grid is set as it draws
        if !floating {
            surface.forwarder.grid = grid.unwrap_or(0);
        }
        Some(&mut surface.forwarder)
    }
}

/// Hangs up the panes first; the loop and the clients go after, as their
/// fields drop.
impl Drop for Daemon {
    fn drop(&mut self) {
        self.panes.unregister_all(&self.event_loop);
        let ending = match self.stopped {
            Some(StopReason::NvimExited) => Ending::Quit,
            Some(StopReason::Signal | StopReason::Stopped) => Ending::Stopped,
            Some(StopReason::PaneGone) => Ending::Closed,
            None => Ending::Failed,
        };
        self.panes.deinit(ending, self.quit_status);
        log::flush_traces();
    }
}

impl Daemon {
    /// A daemon on `event_loop`, Neovim and `provider`, with no panes yet.
    pub(crate) fn new(
        event_loop: Loop,
        nvim: NvimSession,
        provider: Option<Box<dyn PaneProvider>>,
        exe: std::path::PathBuf,
        sock: super::dir::Address,
    ) -> Daemon {
        Daemon {
            exe,
            sock,
            transport: Transport::Fd,
            name: String::new(),
            log: String::new(),
            pending: Vec::new(),
            next_pending: 0,
            hello_timer_due: None,
            window_ask: None,
            nested_checks: Vec::new(),
            opens: open::Opens::default(),
            uid: super::attach_conn::euid(),
            grids: Grids::default(),
            panes: Panes::default(),
            changes: WindowChanges::default(),
            tabline_rows: 0,
            msg_rows: 1,
            split_options: windows::SplitOptions::default(),
            statuslines_ask: statuslines::OneAsk::default(),
            pending_sizes: Vec::new(),
            tab_layouts: IndexMap::new(),
            live_layout: None,
            area_timer_due: None,
            escape_timer_due: None,
            stopped: None,
            lifetime: lifetime::Lifetime::default(),
            told: control::Told::default(),
            program_status: Default::default(),
            stopping: false,
            no_provider: control::NoProvider::None,
            quit_status: None,
            asks: Asks::default(),
            ask_timer_due: None,
            attach_timer_due: None,
            version_refused: None,
            unshown_awaiting_origin: Vec::new(),
            tabs_in_panes: Vec::new(),
            focus: ProviderFocus::default(),
            float_homes: FloatHomes::default(),
            focus_in: None,
            just_opened: Vec::new(),
            choosing: None,
            config_file: None,
            config_run: None,
            default_run: None,
            prove: crate::providers::choose::prove(),
            waiting_choice: Vec::new(),
            context: Vec::new(),
            provider_writes: false,
            #[cfg(test)]
            test_choose: None,
            first_choice: None,
            first_config: None,
            first_default: None,
            held_warnings: Vec::new(),
            event_loop,
            provider,
            nvim,
        }
    }

    /// Takes the `first` self-attach, already accepted, as a pane, and
    /// starts talking to Neovim, sized to it. It takes what it chose
    /// (`first_choice`), or chooses now. On a failure, `first` is given back,
    /// for its attach to end with why.
    pub(crate) fn start(&mut self, first: &mut Option<SelfAttach>) -> Result<()> {
        // only ever called on startup
        debug_assert!(self.panes.list.is_empty());

        let attach = first.take().expect("the first self-attach is taken once");
        let id = self.panes.add_self_attached(attach).id;
        let started = self.start_with(id);
        if started.is_err() {
            let pane = self.panes.list.pop().expect("the pane just added");
            pane.unregister_from(&self.event_loop);
            *first = pane.into_self_attach();
        }
        started
    }

    /// Starts a kept daemon (`--detach`): talking to Neovim at `KEPT_SIZE`,
    /// unattached and asked to stay, with no pane. The first attach takes
    /// the current window, and the rest of its tab page follows it.
    pub(crate) fn start_kept(&mut self) -> Result<()> {
        debug_assert!(self.panes.list.is_empty());
        self.lifetime.asked_to_stay = true;
        self.lifetime.stage = lifetime::Stage::Staying;
        let [cols, rows] = KEPT_SIZE;
        self.nvim
            .attach_ui(cols, rows)
            .map_err(|e| format!("couldn't talk to Neovim: {e}"))?;
        Ok(())
    }

    /// `start`, once pane `id` is added.
    fn start_with(&mut self, id: u32) -> Result<()> {
        let pane = self.panes.by_id_mut(id).unwrap();
        pane.register_with(&self.event_loop)?;
        // no requested pane: its own area until a live layout places it,
        // drawn and fitted as before there was any
        pane.area = Area::Own;
        let view = &pane.terminal_surface.as_ref().unwrap().view;
        let (cols, rows) = (view.cols, view.rows);
        self.nvim
            .attach_ui(cols, rows)
            .map_err(|e| format!("couldn't talk to Neovim: {e}"))?;
        let first = (
            self.first_choice.take(),
            self.first_config.take(),
            self.first_default.take(),
        );
        match first {
            // only the default chooses before Neovim starts
            (Some(chosen), _, _) => self.take_default(id, chosen)?,
            (None, Some(run), _) => self.wait_for_config(id, run)?,
            (None, None, Some(run)) => self.wait_for_default(id, run)?,
            (None, None, None) => self.choose_or_reach(id)?,
        }
        self.nvim.client.flush()?;
        Ok(())
    }

    /// Runs the loop until something calls `stop`, returns why.
    pub(crate) fn run(&mut self, server: &UnixListener) -> Result<StopReason> {
        let mut events = [Event::default(); 16];
        while self.stopped.is_none() {
            let mut helper_waiting = false;
            let n = self.event_loop.wait(&mut events)?.len();
            for &e in &events[..n] {
                if Token::of(e.token) == Some(Token::HelperListener) {
                    helper_waiting = true;
                }
                let handled = self.handle(e);
                self.unless_nvim_gone(handled)?;
                if self.stopped.is_some() {
                    break;
                }
            }
            // between batches, so no stale event reaches a new pane
            if helper_waiting
                && self.stopped.is_none()
                && let Err(err) = self.accept(server)
            {
                log_warn!("{NAME} daemon: a pane failed: {err}");
            }
            if self.stopped.is_none() {
                let done = self.after_batch();
                self.unless_nvim_gone(done)?;
            }
        }
        Ok(self.stopped.unwrap())
    }

    /// `result`, unless it failed as Neovim's stdin had closed: Neovim is
    /// gone, or going, as when `:q` exits after its last redraw and the
    /// answer to that can't be written. That ends the loop as Neovim
    /// exiting, for its status to be waited for, rather than as a failure.
    fn unless_nvim_gone(&mut self, result: Result<()>) -> Result<()> {
        match result {
            Err(_) if self.nvim.client.is_closed() => {
                log_info!("{NAME} daemon: Neovim closed its stdin");
                self.stop(StopReason::NvimExited);
                Ok(())
            }
            r => r,
        }
    }

    /// Ends `run` once the current event is handled.
    fn stop(&mut self, reason: StopReason) {
        self.stopped = Some(reason);
    }

    /// Starts, or restarts, one of our timers.
    fn add_timer(&self, t: Token, ms: u32) -> Result<()> {
        Ok(self.event_loop.add_timer(t as usize, ms, t as usize)?)
    }

    /// Handles one loop event.
    fn handle(&mut self, e: Event) -> Result<()> {
        if e.token >= PENDING_BASE {
            return self.on_pending(e.token);
        }
        match Token::of(e.token) {
            Some(Token::Signal) => self.stop(StopReason::Signal),
            Some(Token::NvimChannel) => self.on_nvim()?,
            Some(Token::Provider) => self.on_provider(e.token)?,
            Some(Token::FocusTimer) => self.send_focus(true)?,
            Some(Token::LayoutTimer) => self.layout_wait_over()?,
            Some(Token::SwitchTimer) => self.recheck_switch()?,
            Some(Token::EscapeTimer) => self.flush_pending_escapes()?,
            Some(Token::HelloTimer) => self.time_out_hellos(Instant::now())?,
            Some(Token::AskTimer) => self.time_out_asks()?,
            Some(Token::AreaTimer) => self.time_out_reports(Instant::now())?,
            Some(Token::FocusInTimer) => self.focus_in_stood(Instant::now())?,
            Some(Token::AttachTimer) => self.time_out_attaches(Instant::now())?,
            Some(Token::ChoiceTimer) => self.time_out_choice(Instant::now())?,
            Some(Token::UnattachTimer) => self.unattach_wait_over()?,
            Some(Token::StopTimer) => self.stop_wait_over(),
            Some(Token::Config) => self.on_config()?,
            Some(Token::Default) => self.on_default()?,
            Some(Token::FocusHoldTimer) => self.focus_hold_over(Instant::now())?,
            Some(Token::HelperListener) => {}
            None => self.on_pane(e)?,
        }
        Ok(())
    }

    /// After each batch of events: tells Neovim whether any pane has focus,
    /// and the tabline width, and writes each pane's terminal the program
    /// status it is to hold. Losing focus waits a moment, in case another
    /// pane gains it.
    fn after_batch(&mut self) -> Result<()> {
        self.send_focus(false)?;
        self.sync_tabline_width()?;
        self.tell_panes_show()?;
        self.relay_program_status();
        // what was asked in the batch, and anything a write that failed left
        self.drain_provider()?;
        if self.stopping_done() {
            return Ok(());
        }
        self.drop_provider_out_of_reach()?;
        if self.nvim.watch_switch() {
            self.add_timer(Token::SwitchTimer, SWITCH_RECHECK_MS)?;
        }
        Ok(())
    }

    /// Starts the escape timer for the earliest deadline among the panes' waiting
    /// ESCs, unless it already runs for one that early: reads of other panes
    /// don't put an ESC's deadline back.
    fn arm_escape_timer(&mut self) -> Result<()> {
        let Some(due) = self
            .panes
            .list
            .iter()
            .filter_map(Pane::escape_deadline)
            .min()
        else {
            return Ok(());
        };
        if self.escape_timer_due.is_some_and(|armed| armed <= due) {
            return Ok(());
        }
        let now = Instant::now();
        // round up, so the timer doesn't fire before the deadline
        let ms = due
            .saturating_duration_since(now)
            .as_micros()
            .div_ceil(1000);
        self.escape_timer_due = Some(due);
        self.add_timer(Token::EscapeTimer, u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// The escape timer fired: an ESC still waiting in a pane whose deadline
    /// has passed is the Escape key. Tries again later for one held up by a
    /// window switch, and starts the timer again for ESCs not yet due.
    fn flush_pending_escapes(&mut self) -> Result<()> {
        self.escape_timer_due = None;
        let now = Instant::now();
        let ids: Vec<u32> = self
            .panes
            .list
            .iter()
            .filter(|p| p.escape_deadline().is_some_and(|d| d <= now))
            .map(|p| p.id)
            .collect();
        for id in ids {
            let mut fwds = PaneForwarders {
                panes: &mut self.panes,
                grids: &self.grids,
            };
            if !self.nvim.flush_pending(&mut fwds, id)? {
                self.escape_timer_due =
                    Some(now + Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS)));
                return self.add_timer(Token::EscapeTimer, input::ESCAPE_TIMEOUT_MS);
            }
        }
        self.arm_escape_timer()
    }

    fn recheck_switch(&mut self) -> Result<()> {
        let mut fwds = PaneForwarders {
            panes: &mut self.panes,
            grids: &self.grids,
        };
        if self.nvim.recheck_switch(&mut fwds)? {
            self.add_timer(Token::SwitchTimer, SWITCH_RECHECK_MS)?;
        }
        Ok(())
    }

    /// Tells Neovim the windows panes show, when they changed.
    fn tell_panes_show(&mut self) -> Result<()> {
        let panes = &self.panes;
        self.nvim.tell_panes_show(|wins| {
            for p in &panes.list {
                if p.layer.is_some() || p.closing.is_some() {
                    continue;
                }
                match &p.layout {
                    Some(l) => l.add_windows(wins),
                    None => wins.extend(p.neovim_window_handle),
                }
            }
        });
        // `gt` goes to a tab page's window last current in the current pane
        let held = panes
            .list
            .iter()
            .filter(|p| !p.held.is_empty() && p.closing.is_none())
            .map(Pane::windows)
            .collect();
        self.nvim.tell_panes_hold(held);
        Ok(self.nvim.client.flush()?)
    }

    /// Tells Neovim the tabline width when it changed. While the current
    /// pane is in no layout area, it stays.
    fn sync_tabline_width(&mut self) -> Result<()> {
        let Some(current) = self.current_pane() else {
            return Ok(());
        };
        if current.area == Area::Unreported {
            return Ok(());
        }
        let cols = self.geometry().tabline_width(current);
        self.nvim.tell_tabline_width(cols);
        self.nvim.client.flush()?;
        Ok(())
    }

    fn send_focus(&mut self, waited: bool) -> Result<()> {
        let mut known = false;
        let mut any = false;
        for p in &self.panes.list {
            if let Some(f) = p
                .terminal_surface
                .as_ref()
                .and_then(|s| s.forwarder.focused)
            {
                known = true;
                any = any || f;
            }
        }
        if !known || any == self.nvim.ui_focused {
            return Ok(());
        }
        if !any && !waited {
            return self.add_timer(Token::FocusTimer, FOCUS_OUT_DELAY_MS);
        }
        self.nvim.ui_focused = any;
        let _ = self.nvim.client.request("nvim_ui_set_focus", 1);
        msgpack::write_bool(self.nvim.client.writer(), any);
        self.nvim.client.flush()?;
        Ok(())
    }

    // panes

    /// The pane provider never laid a new split out, in a second, or is gone:
    /// its terminal's size is the real one.
    fn layout_wait_over(&mut self) -> Result<()> {
        let mut any = false;
        for i in 0..self.panes.list.len() {
            let p = &mut self.panes.list[i];
            if p.awaiting_size && p.terminal_surface.is_some() {
                p.awaiting_size = false;
                any = true;
                let id = p.id;
                self.size_window(id);
            }
        }
        if !any {
            return Ok(());
        }
        self.nvim.client.flush()?;
        self.draw()
    }

    // Decode pane info from token, get the pane object, forward to
    // terminal or helper_socket handler depending on which fd the event came from
    fn on_pane(&mut self, e: Event) -> Result<()> {
        let decoded = pane::decode_token(e.token);
        // pane might be gone
        if self.panes.by_id(decoded.id).is_none() {
            return Ok(());
        }
        match decoded.source_fd {
            PaneFd::HelperSocket => self.on_helper(decoded.id),
            PaneFd::Terminal if e.kind == Kind::Write => self.on_writable(decoded.id),
            PaneFd::Terminal => self.on_input(decoded.id),
        }
    }

    /// Pane `id`'s terminal has room for the output waiting for it. Once it
    /// has taken it all, a pane that had frames dropped is drawn in full.
    fn on_writable(&mut self, id: u32) -> Result<()> {
        let s = self
            .panes
            .by_id_mut(id)
            .and_then(|p| p.terminal_surface.as_deref_mut())
            .expect("a pane with events has a terminal");
        let fd = s.output_fd();
        let Ok(finished) = s.backlog.drain(fd) else {
            return self.pane_gone(id);
        };
        if !s.backlog.is_empty() {
            return Ok(());
        }
        // the rest of the frame went out here, not in a draw's send since
        if finished {
            log::trace(Point::Frame, u64::from(id));
        }
        let repaint = s.backlog.take_dropped();
        if repaint {
            s.view.full = true;
            s.program_status_dropped();
        }
        self.event_loop.remove_write(fd)?;
        if repaint {
            self.draw()?;
        }
        Ok(())
    }

    /// Pane `id`'s terminal is `size` now, as its helper says.
    fn handle_resize(&mut self, id: u32, size: Size) -> Result<()> {
        log::trace(Point::Resize, u64::from(id));
        self.read_layout_again();
        let pane = self.panes.by_id_mut(id).unwrap();
        pane.awaiting_size = false;
        let surface = pane.terminal_surface.as_mut().unwrap();
        surface
            .view
            .resize(u32::from(size.cols), u32::from(size.rows));
        let asked = self.size_window(id);
        let _ = self.floating().follow_layer(id);
        if self.current_pane_id() == Some(id) {
            self.nvim.fit_ui_to(self.panes.by_id(id).unwrap())?;
        }
        self.nvim.client.flush()?;
        if asked {
            log::trace(Point::ResizeSent, u64::from(id));
        }
        self.draw()
    }

    /// Pane `id`'s terminal, handed over, has input.
    fn on_input(&mut self, id: u32) -> Result<()> {
        let mut buf = [0u8; 4096];
        let Some(fd) = self.surface_of(id).io.input_fd() else {
            return Ok(());
        };
        let n = read_fd(fd, &mut buf);
        if n == 0 {
            return self.pane_gone(id);
        }
        self.on_keys(id, &buf[..n])
    }

    /// What was typed in pane `id`'s terminal, read or relayed.
    fn on_keys(&mut self, id: u32, bytes: &[u8]) -> Result<()> {
        // the key's latency is timed from here
        let at = Instant::now();
        self.on_read(id, bytes, at)
    }

    /// `bytes`, read or relayed from pane `id`'s terminal at `at`. Keys and
    /// clicks make the pane current at once, and have the pane provider focus
    /// it, except keys typed while a focus asked is unanswered (and `ECHO_MS`
    /// after): typed into the terminal focus is leaving, they go to Neovim's
    /// current window. A pane with no terminal id becomes current from a focus-in
    /// that stands (`FOCUS_IN_SETTLE_MS`).
    fn on_read(&mut self, id: u32, bytes: &[u8], at: Instant) -> Result<()> {
        let pane = self.panes.by_id(id).unwrap();
        let (win, terminal) = (pane.neovim_window_handle, pane.terminal.clone());
        // looked for only where it's used: not on every key Rex's panes read
        let report = pane
            .terminal_surface
            .as_ref()
            .filter(|_| terminal.is_none() || self.reads_after_changes())
            .and_then(|s| s.forwarder.focus_report(bytes));
        if report == Some(FocusReport::In) {
            self.read_layout_again();
        }
        if terminal.is_none() {
            self.watch_focus_in(id, report, at)?;
        }
        let focused_there = terminal.as_ref().is_some_and(|t| self.focus.has_focused(t));
        let mut fwds = PaneForwarders {
            panes: &mut self.panes,
            grids: &self.grids,
        };
        let taking = self
            .nvim
            .takes_focus(&mut fwds, id, win, focused_there, bytes);
        let rerouted = taking == Taking::Key && self.focus.unanswered(at);
        if taking != Taking::Nothing && !rerouted {
            self.make_current(id)?;
            self.focus_terminal(terminal.as_ref());
        }
        // a key or click in a float group pane goes into its floats
        let pane = self.panes.by_id(id).unwrap();
        if pane.layer.is_some()
            && pane
                .terminal_surface
                .as_ref()
                .is_some_and(|s| s.forwarder.taking(bytes) != Taking::Nothing)
        {
            self.enter_float_group_pane(id)?;
        }
        // behind the switch above, if any: sent straight, the keys would reach the old window
        let mut fwds = PaneForwarders {
            panes: &mut self.panes,
            grids: &self.grids,
        };
        self.nvim.type_into_at(&mut fwds, id, bytes, at)?;
        self.arm_escape_timer()
    }

    /// Pane `id`, with no terminal id, reported focus `report` at `at`: a
    /// focus-in starts the wait for it to stand, unless its window is current
    /// or it may be the echo of a focus asked; a focus-out ends the wait.
    ///
    /// A focus-in before the pane has a window, or before Neovim has a
    /// current one, only says where focus starts. A terminal sends one as
    /// the daemon starts: tmux as its client attaches to a pane with focus
    /// reports on, zellij as its client lands and again as they are turned
    /// on. The pane's window becomes current as it gets it, and the user
    /// may have moved on by the time the report stands (SPI-1192).
    fn watch_focus_in(&mut self, id: u32, report: Option<FocusReport>, at: Instant) -> Result<()> {
        match report {
            Some(FocusReport::In) => {
                let win = self.panes.by_id(id).and_then(|p| p.neovim_window_handle);
                let Some(win) = win else {
                    return Ok(());
                };
                if !self.neovim_has_current_win() {
                    return Ok(());
                }
                if self.is_current_win(win) || self.focus.unanswered(at) {
                    return Ok(());
                }
                self.focus_in = Some((id, at));
                self.add_timer(Token::FocusInTimer, FOCUS_IN_SETTLE_MS)
            }
            Some(FocusReport::Out) => {
                if self.focus_in.is_some_and(|(p, _)| p == id) {
                    self.focus_in = None;
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// The focus-in timer fired, at `now`: a pane whose focus-in has stood
    /// long enough becomes current, unless the pane provider found it
    /// meanwhile. Then the focus-in is dropped, as for any pane the pane
    /// provider knows, and its later moves are followed. A move it told
    /// before `find` answered is lost: no pane had its terminal then, and
    /// nothing tells it again. The pane becomes current at its next key or
    /// click.
    fn focus_in_stood(&mut self, now: Instant) -> Result<()> {
        let Some((id, since)) = self.focus_in else {
            return Ok(());
        };
        let settle = Duration::from_millis(u64::from(FOCUS_IN_SETTLE_MS));
        if now < since + settle {
            return Ok(());
        }
        self.focus_in = None;
        let Some(p) = self.panes.by_id(id) else {
            return Ok(());
        };
        let Some(win) = p.neovim_window_handle else {
            return Ok(());
        };
        if p.terminal.is_some() || p.layer.is_some() || self.is_current_win(win) {
            return Ok(());
        }
        let from_tab = self.current_pane().map(|p| p.tab);
        self.nvim.current_float = 0;
        self.make_current(id)?;
        self.trace_tab_move(from_tab, id);
        self.nvim.client.flush()?;
        self.draw()
    }

    /// Whether Neovim has said which window is current: not yet as the
    /// daemon starts.
    fn neovim_has_current_win(&self) -> bool {
        self.nvim.current_win != 0
    }

    /// Whether `win` is Neovim's current window, no float over it current.
    fn is_current_win(&self, win: i64) -> bool {
        win == self.nvim.current_win && self.nvim.current_float == 0
    }

    /// Whether pane `id` shows what is current in Neovim: its window, or
    /// the current float, in a float group pane.
    fn shows_current(&self, id: u32) -> bool {
        let Some(p) = self.panes.by_id(id) else {
            return false;
        };
        if p.neovim_window_handle == Some(self.nvim.current_win) {
            return true;
        }
        self.nvim.current_float != 0
            && floating_panes::layer_of_win(&self.grids, &self.panes, self.nvim.current_float)
                .is_some_and(|q| q.id == id)
    }

    /// Pane `id`'s surface, which a pane that gets fd events has.
    fn surface_of(&self, id: u32) -> &Surface {
        self.panes
            .by_id(id)
            .and_then(|p| p.terminal_surface.as_deref())
            .expect("a pane with events has a terminal")
    }

    fn new_pane(&mut self, win: i64) -> Result<()> {
        let sp = self.changes.split_of(win);
        // unshown until there's a pane provider to open it, or none
        if self.waits_for_reach(sp) {
            return Ok(());
        }
        // a size asked of it before it was external counts only in a pane
        // layout; a pane of its own is its size
        let size = self.pending_sizes.iter().copied().find(|&(w, ..)| w == win);
        if self.provider.is_none()
            || (sp.tab == 0 && !self.opens_terminal(sp))
            || self.tab_page_in_pane(sp)
        {
            // drawn in its origin pane (#112), a tab page's whole (ADR 0012)
            self.lay_out_in_origin(win, sp, size);
            return Ok(());
        }
        // split off a window of its tab page made in the same flush: it opens
        // beside that one's terminal once it's answered
        if self.split_origin_on_its_way(sp) {
            return Ok(());
        }
        // a window opens beside its origin pane's terminal: the pane it came
        // from, else any with a terminal. A tab page's first window opens its
        // Rex floating pane (`open_tab_page`) from the pane it came from.
        let (origin, beside) = if sp.tab != 0 {
            match self.tab_page_origin(sp) {
                Some(t) => (Some(t), true),
                None => {
                    // its tab page's Rex floating pane is on its way: open
                    // beside that once it's made, or ask for its own if the
                    // open failed
                    if self.tab_floating_pane_pending(sp.tab) {
                        return Ok(());
                    }
                    let from = self.split_from(sp).and_then(|f| f.terminal.clone());
                    (from.or_else(|| self.any_terminal(|_| true)), false)
                }
            }
        } else {
            let from = self
                .split_from(sp)
                .filter(|f| f.tab == 0)
                .and_then(|f| f.terminal.clone());
            let any = || self.any_terminal(|q| q.layer.is_none() && q.tab == 0);
            (from.or_else(any), true)
        };
        let p = self.provider.as_deref();
        let open_beside = self.asks.may_ask(p, Capability::OpenBeside);
        let opens = self.asks.may_ask(p, Capability::Open);
        let places = self.asks.may_ask(p, Capability::PlaceBeside);
        // a terminal opened and never placed needs no origin
        let unplaced = beside && !open_beside && !places;
        if origin.is_none() && !unplaced {
            return Ok(()); // no origin yet: next flush
        }
        // starts at the guess, not Rex's default
        let size = self.new_pane_size(win);
        let [cols, rows] = size;
        let origin_size = origin
            .as_ref()
            .and_then(|o| self.panes.by_terminal(o.as_str()))
            .and_then(|f| f.terminal_surface.as_ref())
            .map(|s| [s.view.cols, s.view.rows]);
        // a pane of its own is its size
        self.pending_sizes.retain(|&(w, ..)| w != win);
        let pane = self.panes.add_for_window(win);
        pane.tab = sp.tab;
        pane.shown_tab = sp.tab;
        pane.split = Some(sp);
        pane.opened_size = Some(size);
        let (pane_id, id) = (pane.id, pane.attach_id.expect("a requested pane"));
        let attach = pane::attach_words(&self.exe, &self.sock, self.transport, pane);
        let title = pane::title(&id);
        self.changes.forget_split(win);

        if !beside {
            self.act(Ask::OpenTabPage {
                pane: id,
                attach,
                title,
                origin: origin.expect("a tab page's origin"),
                cols,
                rows,
            });
            return Ok(());
        }
        // its terminal waits for its layout while it says the unlaid size,
        // whether opened beside its origin or opened and then placed
        self.panes.by_id_mut(pane_id).unwrap().awaiting_size = true;
        let dir = Direction::of_split(sp.side_by_side, sp.before);
        let axis = usize::from(!dir.across());
        let along = size[axis];
        // its share of the room it splits with its origin
        let ratio = match origin_size {
            Some(o) if o[axis] > 0 => (f64::from(along) / f64::from(o[axis])).clamp(0.0, 1.0),
            _ => 0.5,
        };
        if !open_beside && opens {
            // opened, then placed once it attaches (ADR 0006), if it can be
            if let Some(origin) = origin.filter(|_| places) {
                self.panes.by_id_mut(pane_id).unwrap().placing = Some(Placing {
                    origin,
                    dir,
                    size: along,
                    ratio,
                });
            }
            self.act(Ask::Open {
                pane: id,
                attach,
                title,
                cols,
                rows,
            });
            log::trace(Point::Split, u64::from(pane_id));
            return Ok(());
        }
        self.act(Ask::OpenBeside {
            pane: id,
            attach,
            title,
            origin: origin.expect("an origin to open beside"),
            dir,
            size: along,
            ratio,
            cols,
            rows,
        });
        log::trace(Point::Split, u64::from(pane_id));
        Ok(())
    }

    /// Whether a window of the first tab page, split off as `sp`, gets a
    /// terminal of its own (#112). It does when:
    /// - the pane provider can open one, beside its origin pane or to be
    ///   placed there, and that pane is in reach;
    /// - opened without being entered, focus can be given back to the
    ///   current pane's terminal (#86 D5);
    /// - no version refusal holds (#91 decision 24).
    fn opens_terminal(&mut self, sp: windows::Split) -> bool {
        let p = self.provider.as_deref();
        let opens =
            self.asks.may_ask(p, Capability::OpenBeside) || self.asks.may_ask(p, Capability::Open);
        if !opens || !self.in_reach(sp) {
            return false;
        }
        if sp.win != self.nvim.current_win && !self.can_give_focus_back() {
            return false;
        }
        let Some(refused) = self.version_refused else {
            return true;
        };
        if refused.holds(&self.exe) {
            return false;
        }
        log_info!(
            "{NAME} daemon: {} changed: new windows get terminals again",
            self.exe.display()
        );
        self.version_refused = None;
        true
    }

    /// Whether a window of a tab page that gets a place of its own (a
    /// split's `tab`), split off as `sp`, is drawn in a pane with the rest of
    /// its tab page (ADR 0012): its tab page already is, or has no tab page
    /// area and can't ask for one, the pane provider having no
    /// `open_tab_page` or the origin pane being out of its reach.
    fn tab_page_in_pane(&self, sp: windows::Split) -> bool {
        if sp.tab == 0 {
            return false;
        }
        if self.tabs_in_panes.contains(&sp.tab) {
            return true;
        }
        let p = self.provider.as_deref();
        !self.has_area_pane(sp.tab)
            && (!self.asks.may_ask(p, Capability::OpenTabPage) || !self.in_reach(sp))
    }

    /// Whether `give_focus_back` can have the pane provider focus the
    /// current pane's terminal: it can focus, and has an id for it, or will
    /// have. A current window made in the same flush, as `:vsplit | vsplit`
    /// or a session load make them, may have no pane yet, or one whose open
    /// is still on its way: its id comes with the open.
    fn can_give_focus_back(&self) -> bool {
        let p = self.provider.as_deref();
        if !self.asks.may_ask(p, Capability::Focus) {
            return false;
        }
        match self.current_pane() {
            Some(q) => q.terminal.is_some() || (!q.is_self_attached() && q.closing.is_none()),
            None => true,
        }
    }

    /// Whether the origin pane of a window split off as `sp` is in the pane
    /// provider's reach (#86 D9).
    fn in_reach(&self, sp: windows::Split) -> bool {
        self.split_from(sp)
            .is_none_or(|f| f.reach != pane::Reach::Out)
    }

    /// The pane a window split off as `sp` is drawn in when it has no
    /// terminal of its own: its origin window's, else the current one's, else
    /// the first that can take it. Only a window pane in no tab page area,
    /// whatever tab pages it holds, already showing a window, and not one
    /// still waiting for a terminal of its own.
    fn origin_pane(&self, sp: windows::Split) -> Option<u32> {
        let takes = |p: &&Pane| {
            p.layer.is_none()
                && p.tab == 0
                && p.closing.is_none()
                && p.neovim_window_handle.is_some()
                && (p.is_self_attached() || p.terminal_surface.is_some())
        };
        self.panes
            .by_win(sp.from)
            .filter(takes)
            .or_else(|| self.current_pane().filter(takes))
            .or_else(|| self.panes.list.iter().find(takes))
            .map(|p| p.id)
    }

    /// Window `win` had no pane of its own: it joins its origin pane's layout,
    /// beside its origin window as Neovim put it (`sp`), at `size` if Neovim
    /// gave it one. A window of another tab page than the pane shows joins
    /// that tab page's layout there, held, or starts one: the pane shows it
    /// once one of its windows is current (ADR 0012). One with no pane to
    /// join stays unshown. Whether it joined one.
    fn lay_out_in_origin(
        &mut self,
        win: i64,
        sp: windows::Split,
        size: Option<(i64, u32, u32)>,
    ) -> bool {
        let Some(id) = self.origin_pane(sp) else {
            return false;
        };
        if sp.tab != 0 && !self.tabs_in_panes.contains(&sp.tab) {
            self.tabs_in_panes.push(sp.tab);
        }
        let equalalways = self.split_options.equalalways;
        let p = self.panes.by_id_mut(id).unwrap();
        p.join(windows::Split { win, ..sp }, equalalways);
        // Neovim said it was current before it was drawn
        if self.nvim.current_win == win {
            p.show_tab_of(win);
            p.neovim_window_handle = Some(win);
        }
        self.changes.forget_split(win);
        if let Some((_, cols, rows)) = size
            && self.panes.by_id(id).unwrap().shows(win)
        {
            self.resize_in_layout(id, win, cols, rows);
            self.pending_sizes.retain(|&(w, ..)| w != win);
        }
        true
    }

    /// The origin pane's terminal for a window of a tab page with a tab page
    /// area: the pane it came from if that's in the same area, else any
    /// requested pane of the area. None for the area's first, or while its
    /// terminal is on its way.
    fn tab_page_origin(&self, sp: windows::Split) -> Option<TerminalId> {
        if let Some(f) = self.panes.by_win(sp.from)
            && f.tab == sp.tab
            && let Some(t) = &f.terminal
        {
            return Some(t.clone());
        }
        self.any_terminal(|q| q.tab == sp.tab && q.layer.is_none() && !q.is_self_attached())
    }

    /// Whether a window split off as `sp` waits for the window it was split
    /// off, of the same tab page, as if the two were made one at a time:
    /// - for its pane, while it has none and is to get one, as after
    ///   `:tabnew | vsplit`, where that one opens the tab page area;
    /// - for its pane's terminal, while that is on its way, as after
    ///   `:vsplit | split`.
    ///
    /// It waits no more once that window closes, or its open fails.
    fn split_origin_on_its_way(&self, sp: windows::Split) -> bool {
        if sp.from == 0 {
            return false;
        }
        match self.split_origin(sp) {
            Some(p) => p.tab == sp.tab && p.terminal_on_its_way(),
            None => {
                self.is_external(sp.from)
                    && !self.gets_no_pane(sp.from)
                    && self.changes.split_of(sp.from).tab == sp.tab
            }
        }
    }

    /// Whether window `win` is drawn, and external.
    fn is_external(&self, win: i64) -> bool {
        self.grids
            .wins
            .values()
            .any(|w| w.win == win && w.kind == WinKind::External)
    }

    /// Whether external window `win`, with no pane, gets none for now: it is
    /// the window kept for the next attach, is closing, or waits unshown for
    /// a pane to take it.
    fn gets_no_pane(&self, win: i64) -> bool {
        self.lifetime.kept.is_some_and(|k| k.win == win)
            || self.changes.is_closing(win)
            || self.unshown_awaiting_origin.iter().any(|&(a, _)| a == win)
    }

    /// The terminal of the first pane `keep` keeps that has one.
    fn any_terminal(&self, keep: impl Fn(&Pane) -> bool) -> Option<TerminalId> {
        self.panes
            .list
            .iter()
            .filter(|q| keep(q))
            .find_map(|q| q.terminal.clone())
    }

    /// True while a pane of tab page `tab` asked for its Rex floating pane
    /// and has no answer: a refused request is no longer on its way.
    fn tab_floating_pane_pending(&self, tab: i64) -> bool {
        self.panes
            .list
            .iter()
            .any(|q| q.tab == tab && q.layer.is_none() && q.closing != Some(Close::RequestFailed))
    }

    /// The helper or terminal went away: its terminal hung up. Close its
    /// window, or end if it was the last pane.
    fn pane_gone(&mut self, id: u32) -> Result<()> {
        self.read_layout_again();
        // the pane provider may move focus as the terminal goes
        self.focus.pane_closed(Instant::now());
        let i = self.panes.index_of(id).unwrap();
        let focused = self.panes.list[i].terminal.clone();
        self.terminal_closes(focused.as_ref());
        let p = &mut self.panes.list[i];
        p.closing = Some(Close::TerminalHungUp);
        if let Some(l) = p.layer {
            // closed in Rex: close its floats, which the plugin notices
            self.panes.remove(i, &self.event_loop);
            for &top in l.group.top_grids() {
                if let Some(w) = self.grids.win_on(top) {
                    windows::close(&mut self.nvim.client, w.win);
                }
            }
            self.nvim.client.flush()?;
            return Ok(());
        }
        if !self.panes_count_but(Some(id)) && self.lifetime.is_attached() {
            return self.go_unattached(Some(id));
        }
        let wins = self.panes.list[i].windows();
        self.panes.remove(i, &self.event_loop);
        for &win in &wins {
            self.changes.mark_closing(win);
            windows::close(&mut self.nvim.client, win);
        }
        if !wins.is_empty() {
            self.nvim.client.flush()?;
        }
        Ok(())
    }

    // Neovim

    fn on_nvim(&mut self) -> Result<()> {
        if !self.nvim.client.read()? {
            self.stop(StopReason::NvimExited);
            return Ok(());
        }
        while let Some(frame) = self.nvim.client.next()? {
            match frame.message()? {
                rpc::Message::Notification { method, mut params } => {
                    if method == b"redraw" {
                        if self.grids.apply_redraw(&mut params)? {
                            self.reconcile()?;
                            self.draw()?;
                            self.ask_statuslines()?;
                            // once Neovim has drawn its start: before, it
                            // would wait at a hit-enter prompt
                            if self.nvim.ready && !self.held_warnings.is_empty() {
                                self.warn_held();
                                self.nvim.client.flush()?;
                            }
                        }
                    } else if let Some(note) = parse_note_or_log(method, &mut params) {
                        self.on_note(note)?;
                    }
                }
                rpc::Message::Request { id, .. } => {
                    self.nvim
                        .client
                        .respond_error(id, &format!("{NAME} serves no requests"))?;
                }
                rpc::Message::Response { id, err, result } => {
                    self.on_response(id, err, result)?;
                }
            }
        }
        Ok(())
    }

    /// One of the Lua's notes.
    fn on_note(&mut self, note: windows::Note) -> Result<()> {
        match note {
            windows::Note::Current(win) => self.on_current(win)?,
            windows::Note::Float(win) => self.on_current_float(win)?,
            windows::Note::Entered(win) => self.on_entered_float(win)?,
            windows::Note::Tabline(rows) => self.on_tabline(rows.clamp(0, 1) as u32)?,
            windows::Note::Cmdheight(rows) => {
                self.on_cmdheight(rows.min(i64::from(MAX_MSG_ROWS)) as u32)?
            }
            windows::Note::Direction(m) => self.on_direction(m)?,
            windows::Note::Reopen(win) => {
                if self.panes.by_win(win).is_some() {
                    self.changes.mark_reopening(win);
                }
            }
            windows::Note::Reopened { old, new } => self.on_reopened(old, new),
            windows::Note::Opened(win) => self.on_window_opened(win)?,
            windows::Note::Split(sp) => {
                if self.panes.by_win(sp.win).is_none() {
                    self.changes.note_split(sp);
                }
            }
            windows::Note::Layout(l) => self.on_tab_layout(l)?,
            windows::Note::Options(o) => self.on_split_options(o)?,
            windows::Note::Resized { win, cols, rows } => self.on_resized(win, cols, rows)?,
            windows::Note::Unsaved { files, ask } => self.on_unsaved(files, ask)?,
            windows::Note::Cwd(dir) => self.told.dir = Some(dir),
            windows::Note::Terminals(ptys) => self.told.terminals = ptys,
            windows::Note::Done { buf, by_pane } => self.on_done(buf, by_pane),
            windows::Note::Statuslines => self.ask_statuslines()?,
            windows::Note::ProgramStatus { buf, body } => self.program_status.report(buf, &body),
            windows::Note::ProgramStatusEnd { buf, end } => self.program_status.end(buf, end),
            windows::Note::ProgramStatusWindows(w) => self.program_status.set_windows(w),
        }
        Ok(())
    }

    /// Neovim answered request `id`.
    fn on_response(&mut self, id: u32, err: Option<&[u8]>, result: Decoder<'_>) -> Result<()> {
        let mut fwds = PaneForwarders {
            panes: &mut self.panes,
            grids: &self.grids,
        };
        self.nvim.answered(&mut fwds, id, err, result)?;
        // held input may have gone through and left an ESC waiting
        self.arm_escape_timer()?;
        let mut show_now = false;
        for p in self.panes.list.iter_mut() {
            if let Some(l) = &mut p.layer
                && l.fit == Fit::Asked(id)
            {
                // nothing moved, so no redraw is coming: show it now
                let mut res = result;
                let moved = err.is_none() && rpc::expect_bool(&mut res).unwrap_or(false);
                l.fit = if moved { Fit::Answered } else { Fit::None };
                show_now = !moved;
            }
        }
        if show_now {
            self.draw()?;
        }
        if self.on_statuslines_answer(id, err, result)?
            || self.on_window_answer(id, err, result)?
            || self.on_nested_answer(id, err, result)?
            || self.on_open_answer(id, err, result)?
        {
            return Ok(());
        }
        if let Some(e) = err {
            log_warn!("neovim error: {}", String::from_utf8_lossy(e));
        } else if id == self.nvim.channel_req {
            // the first window is the self-attached pane's (#83); a daemon
            // started with --detach sets it up at the screen's size but its
            // last row, and an attach that came meanwhile is served after
            let size = match self.panes.self_attached_awaiting_window() {
                _ if self.lifetime.asked_to_stay => [KEPT_SIZE[0], KEPT_SIZE[1] - self.msg_rows],
                Some(first) => self.geometry().window_size(first),
                None => return Ok(()),
            };
            let mut result = result;
            let chan = windows::parse_channel(&mut result)?;
            self.nvim.setup_req = windows::setup(&mut self.nvim.client, chan, size[0], size[1]);
            self.nvim.client.flush()?;
        } else if id == self.nvim.setup_req {
            let mut result = result;
            let setup = windows::parse_setup(&mut result)?;
            let first_win = setup.wins[0];
            if self.lifetime.asked_to_stay {
                // a daemon started with --detach on no file: its first window
                // becomes the window kept for the next attach, as one a last
                // pane leaves, so a file attach closes it. Windows its
                // arguments opened stay, for the first attach to show.
                if setup.throwaway {
                    self.lifetime.kept = Some(lifetime::Kept {
                        win: first_win,
                        tab: 0,
                    });
                }
            } else if let Some(first) = self.panes.self_attached_awaiting_window_mut() {
                first.neovim_window_handle = Some(first_win);
            }
            self.nvim.ready = true;
            // its window is in its pane now: the editor can span the Rex window
            if let Some(f) = self.current_pane_id() {
                self.nvim.fit_ui_to(self.panes.by_id(f).unwrap())?;
            }
            // self-attaches that came meanwhile, in the order they came
            self.give_windows()?;
            self.reconcile()?;
            self.draw()?;
        }
        Ok(())
    }

    /// Neovim's current window changed: the pane provider focuses its pane.
    fn on_current(&mut self, win: i64) -> Result<()> {
        // sent before our own change ran; the report after it is coming
        if self.nvim.switch_in_flight().is_some() {
            return Ok(());
        }
        let from_tab = self.current_pane().map(|p| p.tab);
        self.nvim.current_float = 0;
        self.nvim.current_win = win;
        self.end_shrink()?;
        let Some(p) = self.panes.by_win_mut(win) else {
            return Ok(());
        };
        let id = p.id;
        self.trace_tab_move(from_tab, id);
        self.show_in_pane(id, win)?;
        self.draw()?;
        // (looked up again: drawing can remove a pane whose terminal is gone)
        let terminal = self.panes.by_id(id).and_then(|p| p.terminal.clone());
        self.focus_terminal(terminal.as_ref());
        Ok(())
    }

    /// The options a split or close goes by changed. A new separator is drawn
    /// in every pane laying out several windows.
    fn on_split_options(&mut self, o: windows::SplitOptions) -> Result<()> {
        let redraw = o.separator != self.split_options.separator;
        let refit = o.statuslines != self.split_options.statuslines;
        self.split_options = o;
        if !redraw && !refit {
            return Ok(());
        }
        for p in self.panes.list.iter_mut() {
            if p.layout.is_some()
                && let Some(s) = &mut p.terminal_surface
            {
                s.view.full = true;
            }
        }
        if refit {
            // statuslines of ours came or went: windows above others resize
            self.size_windows();
            self.nvim.client.flush()?;
        }
        self.draw()
    }

    /// Neovim sized window `win` itself, `cols` x `rows` with its statusline,
    /// as `:resize` does: in a pane laying out several windows, it takes that
    /// size there, and every window is fitted again. Elsewhere its pane's size
    /// is its size.
    fn on_resized(&mut self, win: i64, cols: u32, rows: u32) -> Result<()> {
        let Some(p) = self.panes.by_win(win) else {
            // not in a pane yet: for when it joins one
            self.pending_sizes.retain(|&(w, ..)| w != win);
            if self.pending_sizes.len() < MAX_PENDING_SIZES {
                self.pending_sizes.push((win, cols, rows));
            }
            return Ok(());
        };
        // a window held for another tab page keeps its share there
        if p.layout.is_none() || !p.shows(win) {
            return Ok(());
        }
        let id = p.id;
        self.resize_in_layout(id, win, cols, rows);
        self.size_window(id);
        self.nvim.client.flush()?;
        self.draw()
    }

    /// Window `win` of pane `id`'s layout takes `cols` x `rows` there, a
    /// way given as 0 left as it is. Its windows are asked their sizes again.
    fn resize_in_layout(&mut self, id: u32, win: i64, cols: u32, rows: u32) {
        let p = self.panes.by_id(id).unwrap();
        let Some(layout) = &p.layout else {
            return;
        };
        let area = self.geometry().window_size(p);
        let current = p.neovim_window_handle.unwrap_or(win);
        let was = layout.lay_out(area, current).of(win);
        // told without the statusline neopane draws it
        let rows = match was {
            Some(w) if rows != 0 && self.draws_statusline(&w, area) => rows + 1,
            _ => rows,
        };
        let p = self.panes.by_id_mut(id).unwrap();
        let layout = p.layout.as_mut().unwrap();
        if cols != 0 && was.is_none_or(|w| w.cols != cols) {
            layout.resize(win, Axis::Cols, cols, area, current);
        }
        if rows != 0 && was.is_none_or(|w| w.rows != rows) {
            layout.resize(win, Axis::Rows, rows, area, current);
        }
        // asked again, at least the window Neovim sized
        p.layout_asked.clear();
    }

    /// `<C-w>h/j/k/l`: in a pane laying out several windows, the move steps
    /// across them first. The pane provider moves focus the rest of the way,
    /// to the pane that way, if any. It tells the new focus as the user's, and
    /// Neovim's current window follows. Without `focus_direction`, a move
    /// stops at the pane's edge.
    fn on_direction(&mut self, m: windows::Move) -> Result<()> {
        let dir = match m.dir {
            windows::Direction::Left => Direction::Left,
            windows::Direction::Down => Direction::Down,
            windows::Direction::Up => Direction::Up,
            windows::Direction::Right => Direction::Right,
        };
        let count = self.step_in_layout(dir, m.count.max(1))?;
        let p = self.provider.as_deref();
        if count == 0 || !self.asks.may_ask(p, Capability::FocusDirection) {
            return Ok(());
        }
        self.act(Ask::FocusDirection {
            dir,
            count: count.min(MAX_DIRECTION_COUNT),
        });
        Ok(())
    }

    /// Moves Neovim's current window `count` windows `dir` across its pane's
    /// layout, as far as it goes. The moves left at the pane's edge.
    fn step_in_layout(&mut self, dir: Direction, count: u32) -> Result<u32> {
        let win = self.nvim.current_win;
        let Some(p) = self.panes.by_win(win) else {
            return Ok(count);
        };
        let Some(layout) = &p.layout else {
            return Ok(count);
        };
        let area = self.geometry().window_size(p);
        // the cursor's cell in the pane, where Neovim last put it in the
        // window, on a row it shows
        let grid = self.grids.grid_of(win);
        let (shown, _) = self.laid_out_view(p);
        let at = match (shown.iter().find(|s| Some(s.grid) == grid), grid) {
            (Some(s), Some(grid)) => {
                let g = self.grids.get(grid).unwrap();
                let row = pane_view::rect_row(g, s, g.cursor_row);
                [s.col + g.cursor_col.min(s.cols), s.row + row]
            }
            _ => [0, 0],
        };
        let (to, left) = layout.step(win, dir, count, area, at);
        if to != win {
            let id = p.id;
            self.nvim.make_current(id, to)?;
            self.show_in_pane(id, to)?;
            self.nvim.client.flush()?;
            self.draw()?;
        }
        Ok(left)
    }

    /// A float became current: if it's in a floating pane, focus that.
    /// Its group, if drawn in a pane, is drawn in the current pane from now
    /// on; from a window, whether it shrinks the screen is decided.
    fn on_current_float(&mut self, win: i64) -> Result<()> {
        self.nvim.current_float = win;
        if let Some(id) = self.current_pane_id() {
            self.float_homes.became_current(win, id);
        }
        if !self.nvim.shrink.is_shrunk() {
            self.nvim.shrink = Shrink::Deciding(win);
        }
        self.decide_shrink()?;
        if let Some(p) = floating_panes::layer_of_win(&self.grids, &self.panes, win) {
            let terminal = p.terminal.clone();
            self.focus_terminal(terminal.as_ref());
        }
        self.nvim.client.flush()?;
        self.draw()
    }

    /// Decides, once its group is drawn, whether the float that became
    /// current shrinks the screen (ADR 0010): its group has no float group
    /// pane, ready or on its way, and is bigger than the current pane's
    /// room, its width and its rows below its tabline row and above
    /// `'cmdheight'`. Then Neovim's screen takes the current pane's size
    /// until a window is current again (`end_shrink`).
    fn decide_shrink(&mut self) -> Result<()> {
        let Shrink::Deciding(win) = self.nvim.shrink else {
            return Ok(());
        };
        if self.nvim.current_float != win {
            self.nvim.shrink = Shrink::No;
            return Ok(());
        }
        let Some(g) = float_groups::group_of_win(&self.grids, self.nvim.entered_floats(), win)
        else {
            // not drawn yet
            return Ok(());
        };
        self.nvim.shrink = Shrink::No;
        if self
            .panes
            .by_layer_key(g.key)
            .is_some_and(|p| p.layer_hides())
        {
            return Ok(());
        }
        let Some(p) = self.current_pane() else {
            return Ok(());
        };
        let Some(s) = &p.terminal_surface else {
            return Ok(());
        };
        let kept = self.geometry().tabline_rows_of(p) + self.msg_rows;
        let room = [s.view.cols, s.view.rows.saturating_sub(kept)];
        if g.width <= room[0] && g.height <= room[1] {
            return Ok(());
        }
        let id = p.id;
        self.nvim.shrink = Shrink::Shrunk(win);
        self.nvim.fit_ui_to(self.panes.by_id(id).unwrap())?;
        Ok(())
    }

    /// A window is current again: a decision on a shrink is dropped, and
    /// Neovim's screen fits the current pane's layout area, growing back if
    /// it was shrunk. The floats of the group it shrank for, if still open,
    /// then run their buffer-local `VimResized` autocommands again, as
    /// pickers listen only there.
    fn end_shrink(&mut self) -> Result<()> {
        let shrink = std::mem::take(&mut self.nvim.shrink);
        if let Some(id) = self.current_pane_id() {
            self.nvim.fit_ui_to(self.panes.by_id(id).unwrap())?;
        }
        let Shrink::Shrunk(win) = shrink else {
            return Ok(());
        };
        if let Some(g) = float_groups::group_of_win(&self.grids, self.nvim.entered_floats(), win) {
            let wins = float_groups::wins(&self.grids, &g);
            windows::resized_again(&mut self.nvim.client, &wins);
        }
        Ok(self.nvim.client.flush()?)
    }

    /// A float took focus. Usually before it's drawn, so the next flush gives
    /// its group a floating pane; if it's already showing in a pane, now.
    fn on_entered_float(&mut self, win: i64) -> Result<()> {
        self.nvim.note_entered(win);
        if !self.nvim.ready
            || self.grids.grid_of(win).is_none()
            || floating_panes::layer_of_win(&self.grids, &self.panes, win).is_some()
        {
            return Ok(());
        }
        self.reconcile_layers();
        self.decide_shrink()?;
        self.nvim.client.flush()?;
        self.draw()
    }

    /// Matches panes to windows: new external windows get panes, ordinary ones
    /// are made external, and panes whose windows closed hang up.
    fn reconcile(&mut self) -> Result<()> {
        // stopping, its panes are gone already, and it gets no more
        if !self.nvim.ready || self.stopping {
            return Ok(());
        }
        // this flush has the refitted floats
        for p in self.panes.list.iter_mut() {
            if let Some(l) = &mut p.layer
                && l.fit == Fit::Answered
            {
                l.fit = Fit::None;
            }
        }
        let mut i = self.panes.list.len();
        while i > 0 {
            i -= 1;
            if self.close_laid_out_windows(i) {
                continue;
            }
            let close = self.close_id(&self.panes.list[i]);
            let p = &mut self.panes.list[i];
            let Some(win) = p.neovim_window_handle else {
                continue;
            };
            if self.grids.grid_of(win).is_some() {
                continue;
            }
            // its pane waits for the window that reopens it to be drawn
            if self.changes.awaits_drawing(win) {
                continue;
            }
            p.closing = Some(Close::WindowClosed);
            // a requested terminal is closed, whether or not its helper
            // connected; a self-attached one goes back to its shell (#86 D10)
            let focused = p.terminal.clone().filter(|_| !p.is_self_attached());
            if !p.is_self_attached()
                && let Some(t) = close
            {
                self.act(asks::close(t));
            }
            self.terminal_closes(focused.as_ref());
            self.panes.remove(i, &self.event_loop);
        }
        if self.lifetime.is_attached() && !self.panes_count_but(None) {
            return self.go_unattached(None);
        }
        self.forget_kept_if_gone();
        if !self.lifetime.is_attached() {
            // unattached: no window gets a pane until an attach comes
            return Ok(self.nvim.client.flush()?);
        }
        self.changes.forget_gone(&self.grids);
        let grids = &self.grids;
        self.pending_sizes
            .retain(|&(w, ..)| grids.grid_of(w).is_some());
        self.home_unshown()?;

        // a copy: making panes below doesn't touch the grids, but borrows all of `self`
        let wins: Vec<_> = self.grids.wins.values().copied().collect();
        for w in wins {
            match w.kind {
                WinKind::Ordinary => {
                    if !self.changes.should_adopt(w.win) {
                        continue;
                    }
                    let size = match self.panes.by_win(w.win) {
                        Some(p) => self.geometry().window_size(p),
                        None => self.new_window_size(w.win),
                    };
                    windows::adopt(&mut self.nvim.client, w.win, size[0], size[1]);
                }
                WinKind::External => {
                    self.changes.became_external(w.win);
                    if self.panes.by_win(w.win).is_some() || self.gets_no_pane(w.win) {
                        continue;
                    }
                    self.new_pane(w.win)?;
                }
                WinKind::Float | WinKind::Hidden => {}
            }
        }
        self.size_windows();
        self.reconcile_layers();
        self.decide_shrink()?;
        self.place_tab_pages()?;
        self.nvim.client.flush()?;
        Ok(())
    }

    /// Takes the windows that closed out of pane `i`'s layouts, the one it
    /// shows and those it holds. True if it still shows a window, of another
    /// tab page if none of the one it showed is left; else its last window is
    /// `neovim_window_handle` and it is left to end as a pane of one does.
    fn close_laid_out_windows(&mut self, i: usize) -> bool {
        let opts = pane_layout::Options {
            equalalways: self.split_options.equalalways,
            splitbelow: self.split_options.splitbelow,
            splitright: self.split_options.splitright,
        };
        let gone = |w: i64| self.grids.grid_of(w).is_none() && !self.changes.awaits_drawing(w);
        self.panes.list[i].close_gone(gone, opts)
    }

    /// Neovim has a new layout for a tab page's windows, or none. Neovim
    /// tells them all; a tab page drawn whole in a pane has none of its own
    /// to place.
    fn on_tab_layout(&mut self, layout: Layout) -> Result<()> {
        if layout.len == 0 || layout.tab == 0 || self.tabs_in_panes.contains(&layout.tab) {
            self.tab_layouts.swap_remove(&layout.tab);
            return Ok(());
        }
        match self.tab_layouts.get_mut(&layout.tab) {
            Some(tab) => tab.replace(layout),
            None => {
                self.tab_layouts.insert(layout.tab, Tab::new(layout));
            }
        }
        self.place_tab_pages()
    }

    /// Puts the panes of each tab page's windows where its layout has them,
    /// once they all have a terminal, and again when the windows, their order
    /// or their sizes change: the pane provider has them in the order their
    /// windows were made, which isn't where Neovim ends up putting them. Each
    /// move is a `place_beside` and each new size a `resize`, through the
    /// layout queue. Without `place_beside` nothing is placed; without
    /// `resize`, a change of sizes alone is left.
    ///
    /// A tab page without a tab page area, as the first, keeps its panes
    /// where they opened, beside their origin panes, among self-attached
    /// ones that may be anywhere: it is only resized, needing no
    /// `place_beside`, its self-attached panes too, against panes the live
    /// layout has in their layout area.
    fn place_tab_pages(&mut self) -> Result<()> {
        let p = self.provider.as_deref();
        let places = self.asks.may_ask(p, Capability::PlaceBeside);
        let resizes = self.asks.may_ask(p, Capability::Resize);
        if !places && !resizes {
            return Ok(());
        }
        let mut plans = Vec::new();
        let mut i = self.tab_layouts.len();
        while i > 0 {
            i -= 1;
            let tab_page = self.tab_layouts[i].layout.tab;
            if self.tabs_in_panes.contains(&tab_page) {
                self.tab_layouts.swap_remove_index(i);
                continue;
            }
            let no_area = !self.has_tab_page_area(tab_page);
            if !no_area && !places {
                continue;
            }
            let tab = &mut self.tab_layouts[i];
            if tab.no_area != no_area {
                tab.no_area = no_area;
                tab.placed = None;
            }
            let mut states = [WindowState::Skipped; Layout::MAX_NODES];
            let layout = tab.layout;
            for (at, node) in layout.items().iter().enumerate() {
                states[at] = if node.kind == windows::Kind::Window {
                    observe_window(&self.grids, &self.panes, &self.changes, tab, at, node.win)
                } else {
                    WindowState::Skipped
                };
            }
            let action =
                tab_placement::decide(&tab.layout, &states[..tab.layout.len], tab.placed.as_ref());
            match action {
                Action::Wait | Action::Nothing => {}
                Action::Forget => {
                    self.tab_layouts.swap_remove_index(i);
                }
                // left where they opened: only sizes are applied from here
                Action::Rearrange(plan) if no_area => tab.placed = Some(plan),
                Action::Rearrange(plan) => {
                    tab.placed = Some(plan);
                    log::trace(Point::Place, layout.tab as u64);
                    plans.push(TabPlan {
                        plan,
                        capability: Capability::PlaceBeside,
                        no_area,
                    });
                }
                // whether a pane the live layout hasn't reported shares its
                // area isn't known: placed once it's reported
                Action::Resize(plan) if no_area && awaits_report(&self.panes, &plan) => {}
                Action::Resize(plan) => {
                    tab.placed = Some(plan);
                    if resizes {
                        log::trace(Point::Place, layout.tab as u64);
                        plans.push(TabPlan {
                            plan,
                            capability: Capability::Resize,
                            no_area,
                        });
                    }
                }
            }
        }
        for placing in plans {
            for m in placing.plan.items() {
                if let Some(ask) = self.placement_ask(m, placing.capability, placing.no_area) {
                    self.act(ask);
                }
            }
        }
        Ok(())
    }

    /// The ask of `capability` for move `m`, of a tab page with no tab page
    /// area if `no_area`: the `place_beside` that makes it, or the `resize`
    /// that sizes its split. None for any other capability, or for a pair of
    /// panes `takes_part` leaves out. The ask's ratio is the moved terminal's
    /// share, `m.ratio` that of the pane it goes beside.
    fn placement_ask(&self, m: &PaneMove, capability: Capability, no_area: bool) -> Option<Ask> {
        let moved = self.panes.by_win(m.win)?;
        let beside = self.panes.by_win(m.beside)?;
        let Terminals { moved, origin } = terminals_to_place(moved, beside, no_area)?;
        let dir = Direction::of_split(m.side_by_side, false);
        let (size, ratio) = (m.size, 1.0 - m.ratio);
        Some(match capability {
            Capability::PlaceBeside => Ask::PlaceBeside {
                terminal: moved,
                origin,
                dir,
                size,
                ratio,
            },
            Capability::Resize => Ask::Resize {
                terminal: moved,
                origin,
                dir,
                size,
                ratio,
            },
            _ => return None,
        })
    }

    /// Whether tab page `tab` has a tab page area: a pane of its windows
    /// opened by `open_tab_page` or beside one, still wanted, or a window of
    /// it waiting for its pane.
    fn has_tab_page_area(&self, tab: i64) -> bool {
        if tab == 0 || self.tabs_in_panes.contains(&tab) {
            return false;
        }
        self.has_area_pane(tab) || self.changes.splits.values().any(|s| s.split.tab == tab)
    }

    /// Whether a window pane of tab page `tab`'s tab page area is there or
    /// on its way, and not closing. Only one whose request failed stays
    /// closing: any other is removed in the call that marks it, and float
    /// group panes don't count.
    fn has_area_pane(&self, tab: i64) -> bool {
        self.panes
            .list
            .iter()
            .any(|p| p.tab == tab && p.layer.is_none() && p.closing.is_none())
    }

    /// Window `new` reopened `old`, closing: it takes `old`'s pane, which
    /// waits for it to be drawn, then sizes it to the pane.
    fn on_reopened(&mut self, old: i64, new: i64) {
        if !self.changes.take_reopening(old) {
            return;
        }
        self.changes.mark_reopened(new);
        let Some(p) = self.panes.by_win_mut(old) else {
            return;
        };
        p.replace_window(old, new);
        if self.nvim.current_win == old {
            self.nvim.current_win = new;
        }
    }

    /// A guess until the new pane says its size: half the pane it splits.
    fn new_window_size(&self, win: i64) -> [u32; 2] {
        let size = self.new_pane_size(win);
        surface::window_fitting(size[0], size[1], self.msg_rows)
    }

    /// A guess at a new split's terminal size, cols x rows: half the pane it splits.
    fn new_pane_size(&self, win: i64) -> [u32; 2] {
        let sp = self.changes.split_of(win);
        // a tab page's first opens its tab page area: Neovim's screen's size
        let first_of_tab = sp.tab != 0 && self.tab_page_origin(sp).is_none();
        self.geometry()
            .new_pane_size(sp, self.split_from(sp), first_of_tab)
    }

    /// The pane a new window splits: its origin's, else the focused one.
    fn split_from(&self, sp: windows::Split) -> Option<&Pane> {
        self.split_origin(sp).or_else(|| self.current_pane())
    }

    /// The pane of the window a window was split off as `sp`, if it has one.
    fn split_origin(&self, sp: windows::Split) -> Option<&Pane> {
        if sp.from == 0 {
            return None;
        }
        self.panes.by_win(sp.from)
    }

    // The pane provider

    /// Asks the pane provider to focus terminal `t`, unless it has or will
    /// once a focus asked lands, or can't. While a move it heard isn't
    /// told, it is parked instead (`provider_focus.rs`).
    fn focus_terminal(&mut self, t: Option<&TerminalId>) {
        let Some(t) = t else {
            return;
        };
        let p = self.provider.as_deref();
        if !self.asks.may_ask(p, Capability::Focus) {
            return;
        }
        let now = Instant::now();
        self.restart_hold_in_the_way(now);
        if self.focus.park(t, now) {
            return;
        }
        if self.focus.has_focused(t) {
            return;
        }
        self.focus.asked(t.clone());
        self.act(Ask::Focus {
            terminal: t.clone(),
        });
    }

    /// Terminal `t` closes, or its pane does: no focus of it is asked any
    /// more, and one asked that fails warns of nothing (SPI-1259).
    fn terminal_closes(&mut self, t: Option<&TerminalId>) {
        if let Some(t) = t {
            self.asks.terminal_closes(t);
            self.focus.terminal_closes(t);
        }
    }

    /// Asks the pane provider for `ask`, or falls back without it. What
    /// became of it, `run_steps` acts on.
    pub(crate) fn act(&mut self, ask: Ask) {
        // the pane provider may move focus as it closes a terminal
        if let Ask::Close { .. } = ask {
            self.focus.pane_closed(Instant::now());
        }
        let p = self
            .provider
            .as_mut()
            .map(|p| &mut **p as &mut dyn PaneProvider);
        self.asks.act(p, ask, Instant::now());
    }

    /// Matches float group panes to groups of floats (see `floating_panes`).
    fn reconcile_layers(&mut self) {
        let p = self.provider.as_deref();
        let open_float = self.asks.may_ask(p, Capability::OpenFloat);
        let origin = self
            .current_pane()
            .and_then(|f| f.terminal.clone())
            .or_else(|| self.any_terminal(|_| true));
        let shrunk = self.nvim.shrink.is_shrunk();
        for ask in self.floating().reconcile_layers(open_float, origin, shrunk) {
            self.act(ask);
        }
        // their floats move into whichever tab page is current
        let mut groups = Vec::new();
        for p in &self.panes.list {
            if let Some(l) = &p.layer {
                let wins = l.group.top_grids().iter();
                groups.push(
                    wins.filter_map(|&g| self.grids.win_on(g))
                        .map(|w| w.win)
                        .collect(),
                );
            }
        }
        self.nvim.tell_carried(groups);
    }

    fn on_provider(&mut self, token: usize) -> Result<()> {
        if let Some(p) = &mut self.provider {
            p.on_ready(token);
        }
        self.drain_provider()
    }

    /// Handles what the pane provider has to tell, then what became of the
    /// acts.
    pub(crate) fn drain_provider(&mut self) -> Result<()> {
        while let Some(e) = self.provider.as_mut().and_then(|p| p.next()) {
            match e {
                ProviderEvent::Answered { id, outcome } => {
                    if let Some(p) = &mut self.provider {
                        self.asks.answered(p.as_mut(), id, outcome, Instant::now());
                    }
                    if self.asks.take_closed_late() {
                        self.focus.pane_closed(Instant::now());
                    }
                }
                ProviderEvent::Layout(l) => self.on_live_layout(l)?,
                ProviderEvent::LayoutChanged => self.ask_for_report(),
                ProviderEvent::Focused(t) => self.on_focused(&t, Instant::now())?,
                ProviderEvent::FocusHeard(t) => self.on_focus_heard(&t, Instant::now())?,
                // its pane hangs up by itself; no focus of it is asked any
                // more; ending a requested pane's wait on it is for later
                ProviderEvent::Closed(t) => {
                    log_info!("{NAME} daemon: {t} closed");
                    self.terminal_closes(Some(&t));
                    self.focus.pane_closed(Instant::now());
                }
                ProviderEvent::Gone { reason } => self.gone_choosing_or_after(&reason)?,
            }
        }
        self.run_steps()?;
        self.watch_provider_writes()?;
        self.arm_ask_timer()
    }

    /// The pane provider failed as a whole (`Gone`), for `reason`: it's
    /// dropped at once, with one warning, and every act asked of it or
    /// waiting falls back (#92 decision 27).
    pub(super) fn provider_gone(&mut self, reason: &str) -> Result<()> {
        let line = format!("{}: {reason}; no pane provider", self.provider_name());
        self.tell_no_provider(&line, false);
        self.nvim.client.flush()?;
        self.drop_provider()
    }

    /// Drops the pane provider once no terminal in its reach is attached or
    /// on its way, and nothing asked of it is unanswered, as when the
    /// daemon goes unattached: the next self-attach chooses again.
    fn drop_provider_out_of_reach(&mut self) -> Result<()> {
        let ending = self.stopped.is_some();
        if self.provider.is_none() || self.choosing.is_some() || self.asks.busy() || ending {
            return Ok(());
        }
        if self.reaches(None) {
            return Ok(());
        }
        log_info!(
            "{NAME} daemon: dropping {}: no terminal in its reach",
            self.provider_name()
        );
        self.drop_provider()?;
        self.run_steps()
    }

    /// Drops the pane provider, ending what it runs, such as its connection
    /// or its `events`. Every act asked of it or
    /// waiting falls back, and what it was found not to support is
    /// forgotten. Its terminal ids and live layout go: a pane it hadn't
    /// reported is its own area, and the rest stay as they are. Every pane
    /// is out of reach until the next choice checks it again.
    fn drop_provider(&mut self) -> Result<()> {
        if let Some(fd) = self.provider.as_ref().and_then(|p| p.fd()) {
            let _ = self.event_loop.remove(fd);
        }
        self.provider = None;
        self.no_provider = control::NoProvider::None;
        self.provider_writes = false;
        self.context.clear();
        // dropped before it was confirmed: none was chosen after all
        if let Some(c) = self.choosing.take() {
            log_info!(
                "{NAME} daemon: pane {} chose no pane provider after all",
                c.id
            );
        }
        for p in &mut self.panes.list {
            p.terminal = None;
            p.close_terminal = None;
        }
        self.out_of_reach_but(None);
        self.focus = ProviderFocus::default();
        self.just_opened.clear();
        self.asks.gone();
        self.live_layout = None;
        // nothing will lay a new split out now: its size is its own
        self.layout_wait_over()?;
        self.make_own(|p| p.area == Area::Unreported)
    }

    /// The ask timer fired: the acts whose time is up fail.
    fn time_out_asks(&mut self) -> Result<()> {
        self.ask_timer_due = None;
        if let Some(p) = &mut self.provider {
            self.asks.time_out(p.as_mut(), Instant::now());
        }
        self.run_steps()?;
        self.arm_ask_timer()
    }

    /// Starts the ask timer for the soonest act's deadline, unless it
    /// already runs for one that soon.
    fn arm_ask_timer(&mut self) -> Result<()> {
        let Some(due) = self.asks.deadline() else {
            return Ok(());
        };
        if self.ask_timer_due.is_some_and(|armed| armed <= due) {
            return Ok(());
        }
        // round up, so the timer doesn't fire before the deadline
        let ms = due
            .saturating_duration_since(Instant::now())
            .as_micros()
            .div_ceil(1000);
        self.ask_timer_due = Some(due);
        self.add_timer(Token::AskTimer, u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// Does what became of the acts.
    fn run_steps(&mut self) -> Result<()> {
        // what an act of its own that ran did, or may have done if it
        // failed, is read back; a report asked once a layout act ended, as
        // they go one at a time, sees it already. One that timed out is
        // read back once its command is gone, as the command runner tells.
        for cap in self.asks.take_ran() {
            if cap != Capability::ReportLayout
                && !(cap.is_layout() && self.asks.asked(Capability::ReportLayout))
            {
                self.read_layout_again();
            }
        }
        while let Some(step) = self.asks.next_step() {
            if self.asks.settles_placement(&step) {
                log::trace(Point::Placed, 0);
            }
            // answered or timed out, it may have been in the way of the
            // report the hold waits for
            if let Step::Done(ask, _) | Step::FallBack(ask) = &step
                && ask.capability().is_layout()
                && ask.capability() != Capability::ReportLayout
            {
                self.focus.restart_hold(Instant::now());
            }
            match step {
                Step::Done(ask @ Ask::Find { .. }, answer) => self.found(&ask, answer)?,
                Step::NotFound(ask, why) => self.not_found(&ask, &why)?,
                Step::FallBack(ask @ Ask::Find { .. }) => self.find_fell_back(&ask)?,
                Step::Done(ask, Answer::Terminal(t)) => self.on_opened(ask, t)?,
                Step::Done(ask, Answer::Nothing) if opened_pane(&ask).is_some() => {
                    self.opened_without_id(&ask)?
                }
                Step::Done(Ask::ReportLayout, Answer::Layout(l)) => self.on_reported(l)?,
                Step::Done(Ask::Focus { terminal }, _) => self.focus_ended(&terminal, true),
                Step::Done(..) => {}
                Step::FallBack(Ask::Focus { terminal })
                | Step::Replaced(Ask::Focus { terminal }) => self.focus_ended(&terminal, false),
                Step::Replaced(_) => {}
                Step::FallBack(ask) => self.fall_back(ask)?,
                Step::Warn(line) => {
                    self.warn_in_nvim(&line);
                    self.nvim.client.flush()?;
                }
            }
        }
        Ok(())
    }

    /// A focus act for `t` ended, and worked if `done`. Once none lands, the
    /// user's move told meanwhile is asked again, and a report ignored as
    /// one landed after a move was heard has focus read again.
    fn focus_ended(&mut self, t: &TerminalId, done: bool) {
        self.focus.ended(t, done, Instant::now());
        let reask = self.focus.take_reask();
        self.focus_terminal(reask.as_ref());
        if self.focus.take_recheck() {
            self.ask_for_report();
        }
    }

    /// Pane `id`, opened by `open`, is placed beside its origin once it has
    /// its terminal id and its terminal has attached, whichever comes last.
    pub(crate) fn place_opened(&mut self, id: u32) {
        let Some(p) = self.panes.by_id_mut(id) else {
            return;
        };
        if p.terminal_surface.is_none() {
            return;
        }
        let Some(t) = p.terminal.clone() else {
            return;
        };
        if let Some(placing) = p.placing.take() {
            self.act(placing.ask(t));
        }
    }

    /// The pane provider opened the terminal `ask` asked for, as `t`: link
    /// it to its pane, and focus it if its window is current.
    fn on_opened(&mut self, ask: Ask, t: TerminalId) -> Result<()> {
        let Some(attach_id) = opened_pane(&ask) else {
            return Ok(());
        };
        // its window or floats closed while it opened: nothing will draw there
        let Some(pane_id) = self.panes.by_attach_id(&attach_id).map(|p| p.id) else {
            self.act(asks::close(t));
            return Ok(());
        };
        let wait = self.attach_timeout();
        let pair = self.is_pair();
        let p = self.panes.by_id_mut(pane_id).unwrap();
        p.open_answered = true;
        let handle = p.neovim_window_handle;
        let attaching = p.terminal_surface.is_none();
        if attaching {
            p.attach_due = Some(Instant::now() + wait);
        }
        if pair {
            // its id serves only `close`: the layout provider's `find`, as
            // its terminal attaches, gives the one that places it
            p.close_terminal = Some(t);
            if attaching {
                self.arm_attach_timer()?;
            }
            self.wake_splits_of(pane_id)?;
            return self.place_tab_pages();
        }
        p.terminal = Some(t.clone());
        self.place_opened(pane_id);
        if attaching {
            self.arm_attach_timer()?;
        }
        // a layout that came before the terminal's id placed it already
        if let Some(l) = self.live_layout.clone() {
            self.on_live_layout(l)?;
        }
        self.wait_for_report(pane_id, Instant::now())?;
        // made, it may take focus from the current window's: given back,
        // whether its focus was told before this or comes after (#86 D8)
        if !self.shows_current(pane_id) {
            if self.focus.settled_on(&t) {
                self.give_focus_back();
            } else {
                let due = Instant::now() + Duration::from_millis(JUST_OPENED_MS);
                self.just_opened.push((t.clone(), due));
            }
        }
        match ask {
            Ask::Open { .. } | Ask::OpenBeside { .. } => {
                if handle == Some(self.nvim.current_win) {
                    self.focus_terminal(Some(&t));
                }
                self.wake_splits_of(pane_id)?;
                self.place_tab_pages()
            }
            Ask::OpenTabPage { .. } => {
                if handle == Some(self.nvim.current_win) {
                    self.focus_terminal(Some(&t));
                }
                // its tab page's other windows split it
                self.reconcile()?;
                self.draw()
            }
            Ask::OpenFloat { .. } => {
                if self.nvim.current_float != 0
                    && floating_panes::layer_of_win(
                        &self.grids,
                        &self.panes,
                        self.nvim.current_float,
                    )
                    .map(|p| p.id)
                        == Some(pane_id)
                {
                    self.focus_terminal(Some(&t));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The pane provider opened the terminal `ask` asked for, but printed
    /// no id for it: a whole table's `find` is asked for one once it has
    /// attached too.
    fn opened_without_id(&mut self, ask: &Ask) -> Result<()> {
        let Some(attach_id) = opened_pane(ask) else {
            return Ok(());
        };
        let Some(p) = self.panes.by_attach_id_mut(&attach_id) else {
            return Ok(());
        };
        p.open_answered = true;
        let (id, attached) = (p.id, p.terminal_surface.is_some());
        if attached && !self.is_pair() {
            self.find_requested(id)?;
        }
        self.wake_splits_of(id)
    }

    /// Pane `id`'s open was answered: a window split off one it holds,
    /// waiting with no pane for its terminal, gets its pane now, without
    /// waiting for Neovim's next flush.
    fn wake_splits_of(&mut self, id: u32) -> Result<()> {
        let Some(p) = self.panes.by_id(id) else {
            return Ok(());
        };
        let waits = self.grids.wins.values().any(|w| {
            let from = self.changes.split_of(w.win).from;
            from != 0
                && p.holds(from)
                && self.is_external(w.win)
                && self.panes.by_win(w.win).is_none()
        });
        if waits {
            self.reconcile()?;
        }
        Ok(())
    }

    /// Whether the pane provider is a pair (ADR 0006).
    pub(super) fn is_pair(&self) -> bool {
        self.provider.as_ref().is_some_and(|p| p.is_pair())
    }

    /// The id `close` takes for pane `p`'s terminal: in a pair, the one
    /// the terminal provider's open printed, if any; else its terminal's.
    pub(super) fn close_id(&self, p: &Pane) -> Option<TerminalId> {
        if self.is_pair() {
            p.close_terminal.clone()
        } else {
            p.terminal.clone()
        }
    }

    /// An act that couldn't be done. A pane whose open failed is given up.
    fn fall_back(&mut self, ask: Ask) -> Result<()> {
        if ask == Ask::ReportLayout {
            return self.report_failed();
        }
        let Some(attach_id) = opened_pane(&ask) else {
            return Ok(());
        };
        let Some(pane_id) = self.panes.by_attach_id(&attach_id).map(|p| p.id) else {
            return Ok(());
        };
        self.give_up(pane_id)
    }

    /// Gives up requested pane `id`, whose terminal won't come: its id
    /// expires, and a terminal it has is closed. The pane of a window of the
    /// first tab page goes, and its window is drawn in its origin pane, or
    /// once a pane can take it (#112). So does the pane `open_tab_page` asked
    /// for, and its tab page is drawn whole in a pane for its life (ADR
    /// 0012). Any other pane stays given up: a float group pane's floats are
    /// drawn in the pane, and a tab page area's other windows ask for their
    /// own.
    pub(super) fn give_up(&mut self, id: u32) -> Result<()> {
        let terminal = self.close_id(self.panes.by_id(id).unwrap());
        let p = self.panes.by_id_mut(id).unwrap();
        p.closing = Some(Close::RequestFailed);
        p.attach_due = None;
        let attach_id = p.attach_id;
        if let Some(a) = attach_id {
            self.panes.ids.expire(&a);
        }
        if let Some(t) = terminal {
            self.act(asks::close(t));
        }
        // a float group pane that won't come while one of its floats is
        // current: its group, now drawn in a pane, may shrink the screen
        let float = self.nvim.current_float;
        if let Some(l) = self.panes.by_id(id).unwrap().layer
            && float != 0
            && !self.nvim.shrink.is_shrunk()
            && float_groups::has_win(&self.grids, &l.group, float)
        {
            self.nvim.shrink = Shrink::Deciding(float);
            self.decide_shrink()?;
        }
        let p = self.panes.by_id(id).unwrap();
        // given up as closing, it's no pane of its tab page area
        if p.layer.is_none()
            && p.tab != 0
            && !self.has_area_pane(p.tab)
            && !self.tabs_in_panes.contains(&p.tab)
        {
            self.tabs_in_panes.push(p.tab);
        }
        let alone = p.layer.is_none()
            && (p.tab == 0 || self.tabs_in_panes.contains(&p.tab))
            && p.layout.is_none();
        if let Some(win) = p.neovim_window_handle.filter(|_| alone) {
            let sp = p.split.unwrap_or_else(|| self.changes.split_of(win));
            let i = self.panes.index_of(id).unwrap();
            self.panes.remove(i, &self.event_loop);
            if self.lay_out_in_origin(win, sp, None) {
                self.show_current_in_origin(win)?;
            } else {
                // no pane can take it yet: unshown, it waits for one, unasked
                self.unshown_awaiting_origin.push((win, sp));
            }
        }
        self.reconcile()?;
        self.draw()
    }

    /// Draws each unshown window waiting for a pane to join in one that can
    /// take it now, and forgets those that closed.
    fn home_unshown(&mut self) -> Result<()> {
        let grids = &self.grids;
        self.unshown_awaiting_origin
            .retain(|&(w, _)| grids.grid_of(w).is_some());
        for (win, sp) in std::mem::take(&mut self.unshown_awaiting_origin) {
            if self.lay_out_in_origin(win, sp, None) {
                self.show_current_in_origin(win)?;
            } else {
                self.unshown_awaiting_origin.push((win, sp));
            }
        }
        Ok(())
    }

    /// Window `win` was just drawn in its origin pane: if it's current, Neovim's
    /// screen fits that pane, and the pane provider focuses its terminal.
    fn show_current_in_origin(&mut self, win: i64) -> Result<()> {
        if !self.is_current_win(win) {
            return Ok(());
        }
        let Some(p) = self.panes.by_win(win) else {
            return Ok(());
        };
        let (id, terminal) = (p.id, p.terminal.clone());
        self.show_in_pane(id, win)?;
        self.focus_terminal(terminal.as_ref());
        Ok(())
    }

    /// Window `win`, current, is the one pane `id` shows: of several there,
    /// it keeps a row and isn't cut; of another tab page's, held there, the
    /// pane shows that tab page now. Neovim's screen fits the pane.
    fn show_in_pane(&mut self, id: u32, win: i64) -> Result<()> {
        let p = self.panes.by_id_mut(id).unwrap();
        let swapped = p.show_tab_of(win);
        p.neovim_window_handle = Some(win);
        // asks only what changed
        if swapped || p.layout.is_some() {
            self.size_window(id);
        }
        self.nvim.fit_ui_to(self.panes.by_id(id).unwrap())?;
        Ok(())
    }

    /// How long a terminal just opened has to attach.
    fn attach_timeout(&self) -> Duration {
        let wait = self
            .provider
            .as_ref()
            .map_or(super::provider::default_attach_timeout(), |p| {
                p.attach_timeout()
            });
        wait.min(crate::config::check::MAX_TIMEOUT)
    }

    /// The attach timer fired, at `now`: a requested pane whose terminal is
    /// open and hasn't attached in time is given up, with a warning. Its id
    /// expires, so a helper that attaches later is refused `pane-expired`.
    pub(super) fn time_out_attaches(&mut self, now: Instant) -> Result<()> {
        self.attach_timer_due = None;
        let late: Vec<u32> = self
            .panes
            .list
            .iter()
            .filter(|p| p.terminal_surface.is_none() && p.attach_due.is_some_and(|d| d <= now))
            .map(|p| p.id)
            .collect();
        for id in late {
            let Some(p) = self.panes.by_id(id) else {
                continue;
            };
            let t = p.terminal.as_ref().map_or("?", TerminalId::as_str);
            let line = format!("terminal {t} didn't attach in time");
            log_warn!("{NAME} daemon: {line}");
            self.warn_in_nvim(&format!("{NAME}: {line}"));
            self.give_up(id)?;
        }
        self.nvim.client.flush()?;
        self.arm_attach_timer()
    }

    /// Starts the attach timer for the soonest wait for an attach, unless it
    /// already runs for one that soon.
    fn arm_attach_timer(&mut self) -> Result<()> {
        let Some(due) = self.panes.list.iter().filter_map(|p| p.attach_due).min() else {
            return Ok(());
        };
        if self.attach_timer_due.is_some_and(|armed| armed <= due) {
            return Ok(());
        }
        // round up, so the timer doesn't fire before the deadline
        let ms = due
            .saturating_duration_since(Instant::now())
            .as_micros()
            .div_ceil(1000);
        self.attach_timer_due = Some(due);
        self.add_timer(Token::AttachTimer, u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// The pane provider says it has focused `t`, at `now`. The user's move
    /// is followed; a terminal just opened that took focus gives it back.
    fn on_focused(&mut self, t: &TerminalId, now: Instant) -> Result<()> {
        self.just_opened.retain(|(_, due)| now < *due);
        let fresh = match self.just_opened.iter().position(|(o, _)| o == t) {
            Some(i) => {
                self.just_opened.swap_remove(i);
                true
            }
            None => false,
        };
        let user = self.focus.reported(t);
        self.release_parked(now);
        if !user {
            return Ok(());
        }
        let shown = self.panes.by_terminal(t.as_str()).map(|p| p.id);
        if fresh && shown.is_some_and(|id| !self.shows_current(id)) {
            self.give_focus_back();
            return Ok(());
        }
        // told as ours lands, which may undo it: one of our panes' is
        // asked again once none does
        if !fresh {
            self.ask_again_once_none_lands(t);
        }
        self.on_provider_focus(t)
    }

    /// The user moved focus to `t` as a focus act of ours lands, which may
    /// undo it: one of our panes' is asked again once none does.
    fn ask_again_once_none_lands(&mut self, t: &TerminalId) {
        if self.panes.by_terminal(t.as_str()).is_some() {
            self.focus.ask_again(t.clone());
        }
    }

    /// The pane provider heard focus move to `t`, at `now`, to tell once
    /// read: focus acts asked meanwhile are parked for it, while what the
    /// report waits behind runs, then 1 s at most.
    fn on_focus_heard(&mut self, t: &TerminalId, now: Instant) -> Result<()> {
        let user = self.focus.heard(t, now);
        self.restart_hold_in_the_way(now);
        self.arm_focus_hold_timer(now)?;
        // a terminal just opened that took focus isn't the user's move
        if !user || self.just_opened.iter().any(|(o, _)| o == t) {
            return Ok(());
        }
        self.ask_again_once_none_lands(t);
        self.on_provider_focus(t)
    }

    /// While a layout act other than a report runs, the report that ends
    /// the hold waits behind it: the hold's time starts again at `now`.
    fn restart_hold_in_the_way(&mut self, now: Instant) {
        if self.asks.runs_layout_act() {
            self.focus.restart_hold(now);
        }
    }

    /// Asks the focus parked, once the hold has ended at `now`.
    fn release_parked(&mut self, now: Instant) {
        let parked = self.focus.take_parked(now);
        self.focus_terminal(parked.as_ref());
    }

    /// Starts the hold timer for the hold's end, if a move heard holds.
    fn arm_focus_hold_timer(&self, now: Instant) -> Result<()> {
        let Some(due) = self.focus.hold_due() else {
            return Ok(());
        };
        // round up, so the timer doesn't fire before the hold ends
        let ms = due
            .saturating_duration_since(now)
            .as_micros()
            .div_ceil(1000);
        self.add_timer(Token::FocusHoldTimer, u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// The hold timer fired, at `now`: the focus parked, its move never
    /// told, is asked once the hold's time is up.
    fn focus_hold_over(&mut self, now: Instant) -> Result<()> {
        self.restart_hold_in_the_way(now);
        if self.focus.is_holding(now) {
            return self.arm_focus_hold_timer(now);
        }
        self.release_parked(now);
        Ok(())
    }

    /// Asks the pane provider to focus the current pane's terminal again.
    fn give_focus_back(&mut self) {
        let current = self.current_pane().and_then(|p| p.terminal.clone());
        self.focus_terminal(current.as_ref());
    }

    /// The user went into float group pane `id`, focusing it or typing or
    /// clicking there: into one of its floats, if not there already, the
    /// one that takes focus (#89 decision 15).
    fn enter_float_group_pane(&mut self, id: u32) -> Result<()> {
        let Some(l) = self.panes.by_id(id).and_then(|p| p.layer) else {
            return Ok(());
        };
        if self.nvim.current_float != 0
            && floating_panes::layer_of_win(&self.grids, &self.panes, self.nvim.current_float)
                .map(|q| q.id)
                == Some(id)
        {
            return Ok(());
        }
        // hidden in another tab page: Neovim goes there, to the float
        // in it that takes focus
        let hidden = float_groups::hidden(&self.grids, &l.group);
        let top = l
            .group
            .top_grids()
            .first()
            .and_then(|&t| self.grids.win_on(t));
        let found = match top {
            Some(w) if hidden => Some(w.win),
            _ => floating_panes::focusable_in(&self.grids, &l.group),
        };
        let Some(win) = found else {
            return Ok(());
        };
        self.nvim.current_float = win;
        self.nvim.switch_to_float(id, win)?;
        Ok(())
    }

    /// The user focused one of our panes's terminals: make its window current.
    fn on_provider_focus(&mut self, t: &TerminalId) -> Result<()> {
        let Some(p) = self.panes.by_terminal(t.as_str()) else {
            return Ok(());
        };
        let id = p.id;
        if p.layer.is_some() {
            return self.enter_float_group_pane(id);
        }
        let Some(win) = p.neovim_window_handle else {
            return Ok(());
        };
        // back from a float to the window under it counts as a move
        if self.is_current_win(win) {
            return Ok(());
        }
        let from_tab = self.current_pane().map(|p| p.tab);
        self.nvim.current_float = 0;
        self.make_current(id)?;
        self.trace_tab_move(from_tab, id);
        self.nvim.client.flush()?;
        self.draw()
    }

    /// Traces pane `id` becoming the current pane after a pane of tab page
    /// `from_tab`, if that's another tab page's: its panes are to be drawn. Not from a pane
    /// that's gone.
    fn trace_tab_move(&self, from_tab: Option<i64>, id: u32) {
        if log::tracing() && self.moves_tab_page(from_tab, id) {
            log::trace(Point::TabMove, u64::from(id));
        }
    }

    /// Whether pane `id` is of another tab page than `from_tab`, a pane's
    /// that's still there.
    fn moves_tab_page(&self, from_tab: Option<i64>, id: u32) -> bool {
        from_tab.is_some_and(|from| self.panes.by_id(id).is_some_and(|p| p.tab != from))
    }

    /// A live layout came: the panes it names join their areas (ADR 0008).
    /// One that says what the last did, to panes that are as it left them,
    /// changes nothing to size or draw. No terminal is moved, but a tab
    /// page's panes are placed again once areas changed: a resize may have
    /// waited for a pane's report.
    fn on_live_layout(&mut self, l: LiveLayout) -> Result<()> {
        let changed = self.apply_live_layout(&l);
        if !changed && self.live_layout.as_ref() == Some(&l) {
            return Ok(());
        }
        self.live_layout = Some(l);
        self.arm_area_timer()?;
        self.refit_to_areas()?;
        if changed {
            self.place_tab_pages()?;
        }
        Ok(())
    }

    /// Gives the panes `l` names their areas, and has the floats of a float
    /// group pane the user moved follow it. A pane it doesn't name keeps its
    /// area. Whether any pane's area changed.
    fn apply_live_layout(&mut self, l: &LiveLayout) -> bool {
        let mut changed = false;
        for i in 0..self.panes.list.len() {
            let p = &mut self.panes.list[i];
            let Some(area) = p.terminal.as_ref().and_then(|t| l.area_of(t)) else {
                continue;
            };
            p.report_due = None;
            if p.area == area {
                continue;
            }
            let (id, layer, rect) = (p.id, p.layer.is_some(), area.rect());
            let inset = p
                .terminal
                .as_ref()
                .and_then(|t| l.placed(t))
                .map_or([0; 4], |(_, t)| t.inset);
            p.area = area;
            changed = true;
            if layer && let Some(rect) = rect {
                self.floating().follow_moved_terminal(id, rect, inset);
            }
        }
        changed
    }

    /// The panes' areas changed: windows fit their panes again, with or
    /// without the tabline, Neovim's screen fits the current pane's area, and
    /// everything is drawn.
    fn refit_to_areas(&mut self) -> Result<()> {
        self.size_windows();
        if let Some(f) = self.current_pane_id() {
            self.nvim.fit_ui_to(self.panes.by_id(f).unwrap())?;
        }
        self.nvim.client.flush()?;
        self.draw()
    }

    /// Whether the pane provider can give a live layout.
    fn reports_layouts(&self) -> bool {
        let p = self.provider.as_deref();
        self.asks.may_ask(p, Capability::ReportLayout)
    }

    /// Whether the pane provider has `events`: it tells focus moves, and
    /// its live layouts or when they changed, unasked.
    fn has_events(&self) -> bool {
        self.provider
            .as_ref()
            .is_some_and(|p| p.capabilities().has(Capability::Events))
    }

    /// Something may have moved the terminals or focus: a pane provider
    /// that reports layouts but doesn't tell them is asked for one, unless
    /// one waits its turn already, which will see it (#86 decision D5).
    /// Never on a timer.
    fn read_layout_again(&mut self) {
        if self.reads_after_changes() {
            self.ask_for_report();
        }
    }

    /// Asks for a report through the layout queue, unless one waits its
    /// turn already: as `events` says, or for `read_layout_again`.
    fn ask_for_report(&mut self) {
        if self.reports_layouts() && !self.asks.waits(Capability::ReportLayout) {
            self.act(Ask::ReportLayout);
        }
    }

    /// Whether the pane provider reports layouts but doesn't tell them: it is
    /// asked again after what may move terminals or focus.
    fn reads_after_changes(&self) -> bool {
        self.reports_layouts() && !self.has_events()
    }

    /// A report came: the live layout, and, from a pane provider that
    /// doesn't tell focus unasked, where focus is.
    fn on_reported(&mut self, l: LiveLayout) -> Result<()> {
        let current = l.current.clone().filter(|_| !self.has_events());
        self.on_live_layout(l)?;
        match current {
            Some(t) => self.on_focused(&t, Instant::now()),
            None => Ok(()),
        }
    }

    /// Pane `id` may have just got the last of its terminal and its terminal
    /// id: an `Unreported` one then waits a second for the live layout to
    /// report it. (What got it there, its attach or its open, has the
    /// layout read again.) With no live layout to come, or no id to be found
    /// by, it is its own layout area at once.
    fn wait_for_report(&mut self, id: u32, now: Instant) -> Result<()> {
        let reports = self.reports_layouts();
        let Some(p) = self.panes.by_id_mut(id) else {
            return Ok(());
        };
        if p.area != Area::Unreported || p.terminal_surface.is_none() || p.report_due.is_some() {
            return Ok(());
        }
        // a requested pane's id is on its way
        if p.terminal.is_none() && !p.is_self_attached() && reports {
            return Ok(());
        }
        if !reports || p.terminal.is_none() {
            p.area = Area::Own;
            // before setup, setup fits everything
            if !self.nvim.ready {
                return Ok(());
            }
            return self.refit_to_areas();
        }
        p.report_due = Some(now + Duration::from_millis(u64::from(LAYOUT_WAIT_MS)));
        self.arm_area_timer()
    }

    /// The area timer fired: a pane still unreported a second after its
    /// terminal attached with its id is its own layout area.
    fn time_out_reports(&mut self, now: Instant) -> Result<()> {
        self.area_timer_due = None;
        self.make_own(|p| p.area == Area::Unreported && p.report_due.is_some_and(|d| d <= now))?;
        self.arm_area_timer()
    }

    /// Makes each pane `pick` picks its own layout area, waiting for no
    /// report, and fits everything again if any changed.
    fn make_own(&mut self, pick: impl Fn(&Pane) -> bool) -> Result<()> {
        let mut any = false;
        for p in self.panes.list.iter_mut().filter(|p| pick(p)) {
            p.report_due = None;
            if p.area != Area::Own {
                p.area = Area::Own;
                any = true;
            }
        }
        if any {
            self.refit_to_areas()?;
        }
        Ok(())
    }

    /// Starts the area timer for the soonest pane's wait for its report,
    /// unless it already runs for one that soon.
    fn arm_area_timer(&mut self) -> Result<()> {
        let Some(due) = self.panes.list.iter().filter_map(|p| p.report_due).min() else {
            return Ok(());
        };
        if self.area_timer_due.is_some_and(|armed| armed <= due) {
            return Ok(());
        }
        // round up, so the timer doesn't fire before the deadline
        let ms = due
            .saturating_duration_since(Instant::now())
            .as_micros()
            .div_ceil(1000);
        self.area_timer_due = Some(due);
        self.add_timer(Token::AreaTimer, u32::try_from(ms).unwrap_or(u32::MAX))
    }

    /// A `report_layout` couldn't be done. A failed one keeps the last
    /// layout; one found unsupported makes every pane its own area.
    fn report_failed(&mut self) -> Result<()> {
        if self.provider.is_none() || self.reports_layouts() {
            return Ok(());
        }
        self.live_layout = None;
        self.make_own(|_| true)
    }

    /// The borrows of the floating panes' lifecycle (see `floating_panes`).
    fn floating(&mut self) -> FloatingPanes<'_> {
        FloatingPanes {
            exe: &self.exe,
            sock: &self.sock,
            transport: self.transport,
            grids: &self.grids,
            panes: &mut self.panes,
            event_loop: &self.event_loop,
            nvim: &mut self.nvim,
            homes: &mut self.float_homes,
        }
    }

    // shared

    /// Draws every pane that changed.
    fn draw(&mut self) -> Result<()> {
        self.forget_unneeded_statuslines();
        let focused = self.current_pane_id();
        // floats in floating panes stay out of the others
        let mut skip: Vec<u32> = Vec::with_capacity(SKIP_MAX);
        for p in &self.panes.list {
            if !p.layer_hides() {
                continue;
            }
            for &t in p.layer.as_ref().unwrap().group.top_grids() {
                if skip.len() == SKIP_MAX {
                    break;
                }
                skip.push(t);
            }
        }
        // float groups with no float group pane: each in its own pane, and
        // while the screen shrinks for one, in none until Neovim has redrawn
        // at that size
        let homed = self.float_homes.in_panes(
            &self.grids,
            &self.panes,
            self.nvim.entered_floats(),
            focused,
        );
        let shrunk = self.nvim.shrink.is_shrunk();
        let redrawing = shrunk
            && self
                .grids
                .get(1)
                .is_some_and(|g| [g.width, g.height] != self.nvim.editor_size);
        let mut pane_skip: Vec<u32> = Vec::with_capacity(SKIP_MAX);
        let mut own: Vec<u32> = Vec::new();
        // the screen's tabline: grid 1's top row
        let tabline_dirty = self
            .grids
            .get(1)
            .is_some_and(|g| g.height > 0 && (g.dirty.is_set(0) || g.scrolls_len > 0));
        let mut i = self.panes.list.len();
        while i > 0 {
            i -= 1;
            // backwards, so removing this pane leaves the ones still to draw in place
            let p = &self.panes.list[i];
            if p.terminal_surface.is_none() {
                continue;
            }
            let id = p.id;
            pane_skip.clear();
            pane_skip.extend_from_slice(&skip);
            own.clear();
            for (home, g) in &homed {
                if *home == id && !redrawing {
                    own.extend_from_slice(g.top_grids());
                } else {
                    pane_skip.extend_from_slice(g.top_grids());
                }
            }
            // a pane that closes in this loop leaves the panes drawn before it, to its right, on their old columns for this frame: the next draw finds their start moved and redraws the row
            let tabline = self.prepare_tabline(id);
            let p = &self.panes.list[i];
            // a floating pane waiting on its refit shows nothing yet, and one
            // whose floats hide in another tab page keeps its last frame
            if let Some(l) = &p.layer
                && (!p.layer_shown() || float_groups::hidden(&self.grids, &l.group))
            {
                continue;
            }
            // frames were dropped for a terminal that wasn't reading: no frame
            // until it has caught up, when it's drawn in full; where its input
            // goes is kept current all the same
            let caught_up = !p.terminal_surface.as_ref().unwrap().backlog.dropped();
            // its top left on grid 1; shrunk, the screen is the current pane
            let origin = if shrunk && focused == Some(id) {
                [0, 0]
            } else {
                self.geometry().pane_origin(p)
            };
            let drawn = if let Some(l) = p.layer {
                let members = float_groups::members(&self.grids, &l.group);
                let s: &mut Surface = self.panes.list[i].terminal_surface.as_deref_mut().unwrap();
                // the group's own screen float, even when the cap on members dropped it
                s.forwarder.grid = l.group.top_grids().first().copied().unwrap_or(1);
                caught_up
                    && s.view.frame_floats(
                        &mut self.grids,
                        &members,
                        [l.group.row, l.group.col],
                        &mut s.writer,
                    )
            } else if caught_up && p.layout.is_some() {
                let (wins, separators) = self.laid_out_view(p);
                let mut buf = [0u8; 4];
                let separator = Cell::init(
                    self.split_options.separator.encode_utf8(&mut buf),
                    self.grids.separator_hl,
                );
                let s: &mut Surface = self.panes.list[i].terminal_surface.as_deref_mut().unwrap();
                s.view.frame_laid_out(
                    &mut self.grids,
                    LaidOut {
                        wins: &wins,
                        separators: &separators,
                        separator,
                    },
                    Opts {
                        focused: focused == Some(id),
                        origin,
                        skip: &pane_skip,
                        own: &own,
                        tabline: tabline.cells.as_deref(),
                        tabline_col: tabline.col,
                        tabline_dirty,
                    },
                    &mut s.writer,
                )
            } else if caught_up {
                let grid = geometry::grid_of_pane(&self.grids, p);
                let s: &mut Surface = self.panes.list[i].terminal_surface.as_deref_mut().unwrap();
                s.view.frame(
                    &mut self.grids,
                    grid,
                    Opts {
                        focused: focused == Some(id),
                        origin,
                        skip: &pane_skip,
                        own: &own,
                        tabline: tabline.cells.as_deref(),
                        tabline_col: tabline.col,
                        tabline_dirty,
                    },
                    &mut s.writer,
                )
            } else {
                false
            };
            let p = &mut self.panes.list[i];
            let token = p.token(PaneFd::Terminal);
            let s: &mut Surface = p.terminal_surface.as_deref_mut().unwrap();
            // the floats of the frame last drawn: unchanged while frames are
            // held back, as no frame is built
            set_targets(&mut s.forwarder, s.view.drawn_floats());
            set_windows(&mut s.forwarder, &self.grids, s.view.drawn_windows());
            if !drawn {
                continue;
            }
            // never waits: what the terminal can't take yet waits until it has room
            match s.send_frame() {
                Err(_) => self.pane_gone(id)?,
                // traced once the rest goes out (see `on_writable`)
                Ok(Sent::Waiting) => self.event_loop.add_write(s.output_fd(), token)?,
                Ok(Sent::All) => log::trace(Point::Frame, u64::from(id)),
            }
        }
        // the panes along the top drew the tabline
        if tabline_dirty && let Some(g) = self.grids.get_mut(1) {
            g.dirty.unset(0);
            g.scrolls_len = 0;
        }
        // drawn into one pane at most; done with them
        if let Some(id) = self.grids.msg_grid
            && let Some(m) = self.grids.get_mut(id)
        {
            m.dirty.unset_all();
            m.scrolls_len = 0;
        }
        for (id, w) in &self.grids.wins {
            if w.kind == WinKind::Float
                && let Some(f) = self.grids.grids.get_mut(id)
            {
                f.dirty.unset_all();
                f.scrolls_len = 0;
            }
        }
        Ok(())
    }

    /// Asks Neovim for the window to fit the pane, unless it already was.
    /// Whether it asked.
    fn size_window(&mut self, id: u32) -> bool {
        let Some(p) = self.panes.by_id(id) else {
            return false;
        };
        if p.terminal_surface.is_none() || p.awaiting_size {
            return false;
        }
        if p.layout.is_some() {
            return self.size_laid_out_windows(id);
        }
        let Some(win) = p.neovim_window_handle else {
            return false;
        };
        let Some(grid) = self.grids.grid_of(win) else {
            return false;
        };
        let size = self.geometry().window_size(p);
        let last = p.last_asked_win_size;
        if last.grid == grid && last.cols == size[0] && last.rows == size[1] {
            return false;
        }
        self.panes.by_id_mut(id).unwrap().last_asked_win_size = LastAskedWinSize {
            grid,
            cols: size[0],
            rows: size[1],
        };
        windows::size(&mut self.nvim.client, win, size[0], size[1]);
        true
    }

    /// Asks Neovim for each window of pane `id`'s layout to fit its place,
    /// unless it already was. A window cut for want of room keeps its size.
    /// Whether it asked for any.
    fn size_laid_out_windows(&mut self, id: u32) -> bool {
        let p = self.panes.by_id(id).unwrap();
        let area = self.geometry().window_size(p);
        let laid = p
            .layout
            .as_ref()
            .unwrap()
            .lay_out(area, p.neovim_window_handle.unwrap_or(0));
        let mut asks = Vec::new();
        for w in &laid.wins {
            let Some(grid) = self.grids.grid_of(w.win) else {
                continue;
            };
            // a statusline of ours takes the last row
            let ours = u32::from(self.draws_statusline(w, area));
            let want = LastAskedWinSize {
                grid,
                cols: w.cols,
                rows: (w.rows - ours).max(1),
            };
            if !p.layout_asked.contains(&(w.win, want)) {
                asks.push((w.win, want));
            }
        }
        let p = self.panes.by_id_mut(id).unwrap();
        for &(win, want) in &asks {
            p.layout_asked.retain(|(w, _)| *w != win);
            p.layout_asked.push((win, want));
            windows::size(&mut self.nvim.client, win, want.cols, want.rows);
        }
        !asks.is_empty()
    }

    /// The windows of pane `p`'s layout as drawn, and the separators between.
    fn laid_out_view(&self, p: &Pane) -> (Vec<Shown>, Vec<Separator>) {
        let (laid, separators) = self.laid_out_wins(p);
        let wins = laid
            .iter()
            .filter_map(|&(w, ours)| {
                let hl = if w.win == self.nvim.current_win {
                    self.grids.statusline_hl
                } else {
                    self.grids.statusline_nc_hl
                };
                Some(Shown {
                    grid: self.grids.grid_of(w.win)?,
                    row: w.row,
                    col: w.col,
                    cols: w.cols,
                    rows: w.rows,
                    statusline: ours.then_some(hl),
                })
            })
            .collect();
        (wins, separators)
    }

    /// The windows of pane `p`'s layout, laid out in its window area, each
    /// with whether neopane draws its statusline (`draws_statusline`), and
    /// the separators between.
    fn laid_out_wins(&self, p: &Pane) -> (Vec<(pane_layout::Placed, bool)>, Vec<Separator>) {
        let Some(layout) = &p.layout else {
            return (Vec::new(), Vec::new());
        };
        let area = self.geometry().window_size(p);
        let laid = layout.lay_out(area, p.neovim_window_handle.unwrap_or(0));
        let wins = laid
            .wins
            .iter()
            .map(|w| (*w, self.draws_statusline(w, area)))
            .collect();
        (wins, laid.separators)
    }

    /// Whether neopane draws window `w`, laid out in `area`, its statusline: a
    /// window with another below it always has one, and with `'laststatus'`
    /// 0 Neovim draws it none.
    fn draws_statusline(&self, w: &pane_layout::Placed, area: [u32; 2]) -> bool {
        !self.split_options.statuslines && w.row + w.rows < area[1]
    }

    /// `size_window` for every pane.
    fn size_windows(&mut self) {
        for i in 0..self.panes.list.len() {
            let id = self.panes.list[i].id;
            self.size_window(id);
        }
    }

    /// Makes the pane's window Neovim's current one, sized to the pane.
    fn make_current(&mut self, id: u32) -> Result<()> {
        let win = self.panes.by_id(id).unwrap().neovim_window_handle.unwrap();
        self.nvim.make_current(id, win)?;
        // the screen fits the pane, growing back from a shrink
        self.end_shrink()?;
        Ok(())
    }

    /// The screen and pane geometry, read off the daemon's parts.
    fn geometry(&self) -> Geometry<'_> {
        Geometry {
            grids: &self.grids,
            panes: &self.panes,
            tabline_rows: self.tabline_rows,
            msg_rows: self.msg_rows,
        }
    }

    /// The pane showing Neovim's current window; until Neovim says which
    /// that is, the first self-attached pane, which takes the first window.
    fn current_pane(&self) -> Option<&Pane> {
        if self.nvim.current_win == 0 {
            return self.panes.first_self_attached();
        }
        self.panes.by_win(self.nvim.current_win)
    }

    fn current_pane_id(&self) -> Option<u32> {
        self.current_pane().map(|p| p.id)
    }

    /// What pane `id` draws of the screen's tabline: its slice of grid 1's top
    /// row, and the column it starts at. Also points the pane's mouse events on
    /// that row at the same cells.
    fn prepare_tabline(&mut self, id: u32) -> Tabline {
        let Some(p) = self.panes.by_id(id) else {
            return Tabline {
                cells: None,
                col: 0,
            };
        };
        let Some(s) = &p.terminal_surface else {
            return Tabline {
                cells: None,
                col: 0,
            };
        };
        let found = self.geometry().tabline_start(p);
        let col = found.unwrap_or(0);
        let cells = match found {
            Some(_) => self
                .grids
                .get(1)
                .map(|g| tabline_slice(g, col, s.view.cols)),
            None => None,
        };
        let s = self
            .panes
            .by_id_mut(id)
            .unwrap()
            .terminal_surface
            .as_mut()
            .unwrap();
        s.forwarder.tabline_rows = if cells.is_some() { 1 } else { 0 };
        s.forwarder.tabline_col = col.min(u32::from(u16::MAX)) as u16;
        Tabline { cells, col }
    }

    /// The tabline came or went: the panes under it fit their windows again.
    fn on_tabline(&mut self, rows: u32) -> Result<()> {
        if rows == self.tabline_rows {
            return Ok(());
        }
        self.tabline_rows = rows;
        self.refit_windows()
    }

    /// 'cmdheight' changed: every window fits its pane again, now that the rows
    /// kept for messages are others.
    fn on_cmdheight(&mut self, rows: u32) -> Result<()> {
        if rows == self.msg_rows {
            return Ok(());
        }
        self.msg_rows = rows;
        self.refit_windows()
    }

    /// Every window is sized to its pane again, and drawn.
    fn refit_windows(&mut self) -> Result<()> {
        self.size_windows();
        self.nvim.client.flush()?;
        self.draw()
    }
}

/// Whether pane `p` takes part in placing its tab page's panes, the tab page
/// having no tab page area if `no_area`. A closing one doesn't. A
/// self-attached pane's terminal may be anywhere, so it is never moved, nor
/// what another is placed beside. But a tab page without a tab page area, as
/// the first, is never moved, only resized, its panes left where they
/// opened: there a self-attached pane is resized too, once it has a
/// terminal, and only against a pane the live layout has in its layout area
/// (see `terminals_to_place`).
fn takes_part(p: &Pane, no_area: bool) -> bool {
    p.closing.is_none() && (!p.is_self_attached() || (no_area && p.terminal.is_some()))
}

/// Whether a move of `plan`, of a tab page without a tab page area, has a
/// pane the live layout hasn't reported yet: whether the two share a layout
/// area, so that it can be asked, isn't known (see `terminals_to_place`).
fn awaits_report(panes: &Panes, plan: &TabPlacement) -> bool {
    let unreported = |win| {
        panes
            .by_win(win)
            .is_some_and(|p| p.area == Area::Unreported)
    };
    plan.items()
        .iter()
        .any(|m| unreported(m.win) || unreported(m.beside))
}

/// The terminals of panes `moved` and `beside`, if they take part together
/// in placing their tab page's panes (see `takes_part`): each has a terminal
/// of its own, and without a tab page area, the live layout has both in one
/// layout area.
fn terminals_to_place(moved: &Pane, beside: &Pane, no_area: bool) -> Option<Terminals> {
    let (a, b) = (moved.terminal.clone()?, beside.terminal.clone()?);
    if a == b
        || (no_area
            && moved
                .live_area()
                .is_none_or(|l| beside.live_area() != Some(l)))
    {
        return None;
    }
    Some(Terminals {
        moved: a,
        origin: b,
    })
}

/// How far window `win`, node `at` of `tab`'s layout, has got toward a pane;
/// notes down in `tab` that it was drawn. A window that's undrawn keeps its
/// tab page waiting, with no time limit: Neovim draws a window it made, or
/// tells us the layout without it once it's gone. (It takes the daemon's fields
/// it reads, since `tab` is borrowed from it.)
fn observe_window(
    grids: &Grids,
    panes: &Panes,
    changes: &WindowChanges,
    tab: &mut Tab,
    at: usize,
    win: i64,
) -> WindowState {
    if grids.grid_of(win).is_none() {
        return if tab.seen.is_set(at) {
            WindowState::Gone
        } else {
            WindowState::Undrawn
        };
    }
    tab.seen.set(at);
    let Some(p) = panes.by_win(win) else {
        return if changes.is_closing(win) || changes.is_reopening(win) {
            WindowState::Skipped
        } else {
            WindowState::Pending
        };
    };
    if !takes_part(p, tab.no_area) {
        return WindowState::Skipped;
    }
    if p.terminal.is_none() {
        WindowState::Pending
    } else {
        WindowState::Ready
    }
}

/// The pane an open asked a terminal for.
fn opened_pane(ask: &Ask) -> Option<crate::attach::PaneId> {
    match ask {
        Ask::Open { pane, .. }
        | Ask::OpenBeside { pane, .. }
        | Ask::OpenFloat { pane, .. }
        | Ask::OpenTabPage { pane, .. } => Some(*pane),
        _ => None,
    }
}

/// A note, or None for one that's no note of ours or we can't read: a
/// message we don't understand shouldn't end the daemon.
fn parse_note_or_log(method: &[u8], params: &mut Decoder<'_>) -> Option<windows::Note> {
    match windows::parse_note(method, params) {
        Ok(note) => note,
        Err(err) => {
            log_warn!(
                "{NAME} daemon: unreadable {} note: {err}",
                String::from_utf8_lossy(method)
            );
            None
        }
    }
}

/// Reads what's there from `fd`; 0 at its end, or if the read failed.
fn read_fd(fd: RawFd, buf: &mut [u8]) -> usize {
    loop {
        // SAFETY: `buf` is valid for `buf.len()` bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return n as usize;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return 0;
        }
    }
}

/// Mouse events on the floats drawn go to their grids.
fn set_targets(f: &mut Forwarder, rects: &[Rect]) {
    let n = rects.len().min(forwarder::MAX_TARGETS);
    let targets: Vec<forwarder::Target> = rects[..n]
        .iter()
        .map(|r| forwarder::Target {
            grid: r.grid,
            row: r.row,
            col: r.col,
            width: r.width,
            height: r.height,
            grid_row: 0,
        })
        .collect();
    f.set_targets(&targets);
}

/// Mouse events on the windows of a pane layout drawn go to the rows of
/// their grids they show there, a statusline neopane draws no grid's.
fn set_windows(f: &mut Forwarder, grids: &Grids, shown: &[Shown]) {
    f.set_windows(shown.iter().flat_map(|s| {
        let runs = grids
            .get(s.grid)
            .into_iter()
            .flat_map(|g| pane_view::runs(g, s));
        runs.map(|r| forwarder::Target {
            grid: s.grid,
            row: (s.row + r.row) as i32,
            col: s.col as i32,
            width: s.cols,
            height: r.rows,
            grid_row: r.grid_row,
        })
    }));
}

#[cfg(test)]
mod self_attach_tests;
#[cfg(test)]
mod slow_terminal_tests;
#[cfg(test)]
mod tab_area_tests;

#[cfg(test)]
mod tests {
    use super::super::live_layout::{LayoutArea, PlacedTerminal};
    use super::super::provider::Outcome;
    use super::super::provider::fake::FakeProvider;
    use super::*;
    use crate::nvim::nvim::for_test_on;
    use crate::nvim::windows::{Kind, Node};
    use crate::screen::grid::Grid;
    use crate::screen::grids::{Float, Win};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    mod choosing;
    mod fallback;
    mod floats_in_panes;
    mod in_layout;
    mod program_status;
    mod tab_layouts;

    /// A daemon with no Neovim behind it, only a socket that nothing
    /// answers, and a fake pane provider that can open and close.
    struct Fixture {
        d: Daemon,
        nvim_end: UnixStream,
    }

    fn fixture() -> Fixture {
        with_provider(Some(Box::new(FakeProvider::opening())))
    }

    fn with_provider(provider: Option<Box<dyn PaneProvider>>) -> Fixture {
        let (nvim_ours, nvim_end) = UnixStream::pair().unwrap();
        let d = Daemon::new(
            Loop::init().unwrap(),
            NvimSession::new(for_test_on(nvim_ours)),
            provider,
            std::path::PathBuf::new(),
            crate::daemon::dir::Address::from_arg(Default::default()),
        );
        Fixture { d, nvim_end }
    }

    /// The fake pane provider of `d`.
    fn fake(d: &mut Daemon) -> &mut FakeProvider {
        d.provider.as_mut().unwrap().fake()
    }

    /// A daemon address for one test, listening.
    struct Address {
        path: std::path::PathBuf,
        server: UnixListener,
    }

    impl Address {
        fn new(tag: &str) -> Address {
            let path =
                std::env::temp_dir().join(format!("{NAME}-{tag}-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let server = UnixListener::bind(&path).unwrap();
            Address { path, server }
        }

        /// A helper's connection that sends `hello`, `tty` riding on it.
        fn send(&self, hello: &[u8], tty: Option<i32>) -> UnixStream {
            let helper = UnixStream::connect(&self.path).unwrap();
            match tty {
                Some(fd) => crate::daemon::fdpass::send(&helper, hello, fd).unwrap(),
                None => (&helper).write_all(hello).unwrap(),
            }
            helper
        }
    }

    impl Drop for Address {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// A pty of `cols` x `rows`, closed as it drops.
    struct Pty {
        master: i32,
        slave: i32,
    }

    impl Pty {
        fn new(cols: u16, rows: u16) -> Pty {
            let (master, slave) = surface::open_pty(cols, rows);
            Pty { master, slave }
        }
    }

    impl Drop for Pty {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.master);
                libc::close(self.slave);
            }
        }
    }

    /// The first frame `helper` is sent, within a second.
    fn answer(helper: &UnixStream) -> crate::attach::Message {
        helper
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if let Some(m) = crate::daemon::attach_conn::next_message(&mut got).unwrap() {
                return m;
            }
            let n = (&*helper).read(&mut buf).unwrap();
            assert!(n > 0, "hung up without an answer");
            got.extend_from_slice(&buf[..n]);
        }
    }

    /// What the daemon has sent Neovim and Neovim hasn't read, as text.
    fn sent_to_nvim(fx: &mut Fixture) -> String {
        fx.nvim_end.set_nonblocking(true).unwrap();
        let mut sent = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = fx.nvim_end.read(&mut buf) {
            sent.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&sent).into_owned()
    }

    /// A window's pane waiting for its terminal, its window drawn at 80 x 23:
    /// its id and pane id.
    fn requested_pane(fx: &mut Fixture) -> (u32, crate::attach::PaneId) {
        draw_external(&mut fx.d, 2, 1000, 80, 23);
        let p = fx.d.panes.add_for_window(1000);
        (p.id, p.attach_id.unwrap())
    }

    fn hello_for(pane: crate::attach::PaneId, cols: u16, rows: u16) -> Vec<u8> {
        use crate::daemon::attach_conn::{requested_hello, test_terminal};
        requested_hello(pane, test_terminal(cols, rows))
    }

    /// Pane `pane`'s terminal of `size`, attached over the relay by the
    /// relay test tool, with no pty; its hello is read as it comes.
    fn attach_relayed(
        fx: &mut Fixture,
        at: &Address,
        pane: crate::attach::PaneId,
        size: crate::attach::Size,
    ) -> crate::debug::relay::RelayPane {
        let stream = UnixStream::connect(&at.path).unwrap();
        let mut term = crate::debug::relay::RelayPane::on(stream, pane, size).unwrap();
        fx.d.accept(&at.server).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Some(&(token, _)) = fx.d.pending.first() {
            assert!(Instant::now() < deadline, "no hello");
            term.flush().unwrap();
            fx.d.on_pending(token).unwrap();
        }
        term
    }

    /// A pane attached over the relay, by the relay test tool: no pty.
    #[test]
    fn a_pane_attached_over_the_relay_round_trips_typing_and_drawing() {
        use crate::debug::relay::RelayPane;
        let mut fx = fixture();
        fx.d.nvim.ready = true;
        fx.d.nvim.current_win = 1000;
        let (id, pane) = requested_pane(&mut fx);
        let g = fx.d.grids.get_mut(2).unwrap();
        for (i, c) in "drawn".chars().enumerate() {
            g.cells[i] = Cell::init(c.to_string(), 0);
        }
        let at = Address::new("relay");
        let mut term = attach_relayed(&mut fx, &at, pane, surface::cells(80, 24));

        // drawn, in `o` frames
        let shown = |t: &RelayPane| String::from_utf8_lossy(t.output()).contains("drawn");
        assert!(term.read_until(Duration::from_secs(2), shown).unwrap());
        assert!(term.accepted().is_some());
        assert_eq!(&crate::term::modes::undo(), term.undo());
        let p = fx.d.panes.by_id(id).unwrap();
        let v = &p.terminal_surface.as_ref().unwrap().view;
        assert_eq!((80, 24), (v.cols, v.rows));

        // typed, in `i` frames, and sized, in an `s` frame
        let _ = sent_to_nvim(&mut fx);
        term.type_bytes(b"typed").unwrap();
        term.resize(surface::cells(100, 30)).unwrap();
        fx.d.on_helper(id).unwrap();
        let sent = sent_to_nvim(&mut fx);
        assert!(sent.contains("typed"), "{sent:?}");
        let v = &fx.d.surface_of(id).view;
        assert_eq!((100, 30), (v.cols, v.rows));

        // the end: a `z`, after the last `o`
        fx.d.stop(StopReason::PaneGone);
        drop(fx);
        let ended = |t: &RelayPane| t.end().is_some();
        assert!(term.read_until(Duration::from_secs(2), ended).unwrap());
        let z = term.end().unwrap();
        assert_eq!(
            (crate::attach::Ending::Closed, false),
            (z.as_ending(), z.cut)
        );
    }

    #[test]
    fn an_s_frame_resizes_the_window() {
        let mut fx = fixture();
        let (id, pane) = requested_pane(&mut fx);
        let at = Address::new("resize");
        let pty = Pty::new(80, 24);
        let mut helper = at.send(&hello_for(pane, 80, 24), Some(pty.slave));
        fx.d.accept(&at.server).unwrap();
        assert!(matches!(answer(&helper), crate::attach::Message::Accept(_)));

        let size = crate::attach::Size {
            cols: 100,
            rows: 40,
            px: Some((1000, 800)),
        };
        helper
            .write_all(&crate::attach::Message::Size(size).encode().unwrap())
            .unwrap();
        fx.d.on_helper(id).unwrap();
        let p = fx.d.panes.by_id(id).unwrap();
        let v = &p.terminal_surface.as_ref().unwrap().view;
        assert_eq!((100, 40), (v.cols, v.rows));
        assert_eq!(
            (100, 39),
            (p.last_asked_win_size.cols, p.last_asked_win_size.rows)
        );
        // the pty kept its size: only the frame said
        let ws = crate::daemon::pane_helper::size_of(pty.slave).unwrap();
        assert_eq!((80, 24), (ws.cols, ws.rows));
    }

    /// Sends `hello` to `fx`'s daemon, a pty handed over: the helper's end,
    /// and the pty, kept open while the answer waits. (On Linux, a pty whose
    /// master has closed is no terminal.)
    fn self_attach_with(fx: &mut Fixture, tag: &str, hello: &[u8]) -> (UnixStream, Pty) {
        // an address of its own: the tests run side by side
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let at = Address::new(&format!("{tag}-{n}"));
        let pty = Pty::new(80, 24);
        let helper = at.send(hello, Some(pty.slave));
        fx.d.accept(&at.server).unwrap();
        (helper, pty)
    }

    /// A daemon with a 200 x 50 screen and the tabline on, and panes to place
    /// in layout areas. Its pane provider tells its live layouts unasked.
    /// Only its panes and grids are set up.
    struct TablineFixture {
        /// The other ends of the panes' terminals, so drawing into them
        /// works. Closed first, so the daemon needn't wait for them as it ends.
        terminals: Vec<TerminalEnd>,
        fx: Fixture,
    }

    /// A pty's master and a helper's socket, held open while a test runs.
    struct TerminalEnd {
        master: i32,
        _helper: UnixStream,
    }

    impl Drop for TerminalEnd {
        fn drop(&mut self) {
            // SAFETY: the master is ours, and nothing else closes it.
            unsafe { libc::close(self.master) };
        }
    }

    impl TablineFixture {
        fn init() -> TablineFixture {
            TablineFixture::on(with_provider(Some(Box::new(FakeProvider::telling()))))
        }

        fn on(mut fx: Fixture) -> TablineFixture {
            fx.d.tabline_rows = 1;
            fx.d.grids.grids.insert(1, Grid::default());
            fx.d.grids.get_mut(1).unwrap().resize(200, 50);
            TablineFixture {
                fx,
                terminals: Vec::new(),
            }
        }

        /// A surface of `cols` x `rows` over a terminal that takes what is
        /// drawn.
        fn surface(&mut self, cols: u32, rows: u32) -> Box<Surface> {
            let (master, slave) = surface::open_pty(cols as u16, rows as u16);
            let (socket, helper) = UnixStream::pair().unwrap();
            let mut s = Surface::create(socket, slave, surface::cells(cols as u16, rows as u16));
            s.writer.clear();
            self.terminals.push(TerminalEnd {
                master,
                _helper: helper,
            });
            s
        }

        fn d(&mut self) -> &mut Daemon {
            &mut self.fx.d
        }

        /// A window's pane, for slot `slot`, of `cols` x 20 cells, in `area`.
        /// Its id.
        fn add(&mut self, slot: u32, cols: u32, area: Area) -> u32 {
            let mut p = Pane::from_neovim_window(slot + 1, 1000 + i64::from(slot));
            p.terminal_surface = Some(self.surface(cols, 20));
            p.area = area;
            self.fx.d.panes.add(p).id
        }

        fn start(&self, at: usize) -> Option<u32> {
            self.fx
                .d
                .geometry()
                .tabline_start(&self.fx.d.panes.list[at])
        }
    }

    /// Area `id` of a live layout, at `rect` in it, tiled.
    fn live(id: &str, rect: [f64; 4]) -> Area {
        Area::Live {
            id: id.into(),
            rect,
            floating: false,
            inset: [0; 4],
        }
    }

    /// The tabline widths a daemon sent Neovim, in order; None for nil.
    fn tabline_widths_sent(fx: TablineFixture) -> Vec<Option<i64>> {
        let TablineFixture { terminals, fx } = fx;
        drop(terminals);
        let Fixture {
            d, mut nvim_end, ..
        } = fx;
        drop(d);
        let mut all = Vec::new();
        nvim_end.read_to_end(&mut all).unwrap();
        let call = format!("{NAME}.set_tabline_width(...)");
        let call = call.as_bytes();
        let mut sent = Vec::new();
        let mut at = 0;
        while let Some(i) = all[at..].windows(call.len()).position(|w| w == call) {
            at += i + call.len();
            let mut args = msgpack::Decoder::of(&all[at..]);
            assert_eq!(Some(msgpack::Token::Array(1)), args.next().unwrap());
            sent.push(match args.next().unwrap() {
                Some(msgpack::Token::Int(n)) => Some(n),
                Some(msgpack::Token::Nil) => None,
                t => panic!("not a width: {t:?}"),
            });
        }
        sent
    }

    /// A terminal of a live layout: its id, rect, and whether it floats.
    type Placing<'a> = (&'a str, [f64; 4], bool);

    /// A live layout of `areas`: each its id, and its terminals.
    fn layout_of(areas: &[(&str, &[Placing<'_>])]) -> LiveLayout {
        LiveLayout {
            areas: areas
                .iter()
                .map(|(id, ts)| LayoutArea {
                    id: id.to_string(),
                    terminals: ts
                        .iter()
                        .map(|&(t, rect, floating)| PlacedTerminal {
                            terminal: TerminalId::from(t),
                            rect,
                            floating,
                            inset: [0; 4],
                        })
                        .collect(),
                })
                .collect(),
            current: None,
        }
    }

    #[test]
    fn a_layout_of_two_areas_makes_tabline_panes_per_area_and_the_screen_follows_the_current_pane()
    {
        let mut fx = TablineFixture::init();
        fx.d().nvim.ready = true;
        let a = fx.add(0, 100, Area::Unreported);
        let b = fx.add(1, 100, Area::Unreported);
        let c = fx.add(2, 60, Area::Unreported);
        for (id, n) in [(a, 1), (b, 2), (c, 3)] {
            set_block(fx.d(), id, n);
        }
        fx.d().nvim.current_win = 1000;
        // two layout areas: a and b side by side; c over a foreign pane
        let l = layout_of(&[
            (
                "w1",
                &[
                    (block_id(1).as_str(), [0.0, 0.0, 0.5, 1.0], false),
                    (block_id(2).as_str(), [0.5, 0.0, 0.5, 1.0], false),
                ],
            ),
            (
                "w2",
                &[
                    (block_id(3).as_str(), [0.0, 0.0, 0.5, 0.5], false),
                    (block_id(9).as_str(), [0.0, 0.5, 1.0, 0.5], false),
                ],
            ),
        ]);
        fake(fx.d()).push(ProviderEvent::Layout(l));
        fx.d().drain_provider().unwrap();
        fx.d().after_batch().unwrap();
        assert_eq!(
            live("w2", [0.0, 0.0, 0.5, 0.5]),
            fx.d().panes.by_id(c).unwrap().area
        );
        // each area's tabline starts at its left
        let starts: Vec<Option<u32>> = (0..3).map(|i| fx.start(i)).collect();
        assert_eq!(vec![Some(0), Some(100), Some(0)], starts);
        // the screen is a's area, in its cells; its tabline panes fill it
        assert_eq!([200, 20], fx.d().nvim.editor_size);

        // into c: its area, measured in its cells; its tabline fitted to it
        fx.d().on_current(1002).unwrap();
        fx.d().after_batch().unwrap();
        assert_eq!([120, 40], fx.d().nvim.editor_size);
        // back into b
        fx.d().on_current(1001).unwrap();
        fx.d().after_batch().unwrap();
        assert_eq!([200, 20], fx.d().nvim.editor_size);
        // no terminal was moved for it
        assert!(fake(fx.d()).asks.is_empty());
        assert_eq!(vec![Some(60), None], tabline_widths_sent(fx));
    }

    /// A layout of one row of windows 1 to `n`, `widths` wide, in tab page 2.
    fn window_row(widths: &[u32]) -> Layout {
        let mut layout = Layout::new(2);
        let total: u32 = widths.iter().sum();
        layout.nodes[0] = Node {
            kind: Kind::Row,
            w: total,
            h: 10,
            ..Node::default()
        };
        for (i, &w) in widths.iter().enumerate() {
            let at = i + 1;
            layout.nodes[at] = Node {
                kind: Kind::Window,
                win: at as i64,
                w,
                h: 10,
                end: at + 1,
            };
        }
        layout.len = widths.len() + 1;
        layout.nodes[0].end = layout.len;
        layout
    }

    fn block_id(n: u32) -> String {
        let id = format!("block:00000000-0000-0000-0000-{n:0>12}");
        assert_eq!(42, id.len());
        id
    }

    /// A daemon whose fake pane provider can open, close and `caps`, with
    /// windows 1, 2 and 3 drawn in tab page 2, each in a requested pane of
    /// its own, all but window 3's with the terminal `block_id(n)`.
    fn tab_page_of_three(caps: &[Capability]) -> Fixture {
        let mut f = FakeProvider::opening();
        for &c in caps {
            f.caps.insert(c);
        }
        let mut fx = with_provider(Some(Box::new(f)));
        for n in [1u32, 2, 3] {
            fx.d.grids.wins.insert(
                n + 10,
                Win {
                    win: i64::from(n),
                    kind: WinKind::External,
                    float: Float::default(),
                },
            );
            let p = fx.d.panes.add_for_window(i64::from(n));
            p.tab = 2;
            if n < 3 {
                p.terminal = Some(TerminalId::from(block_id(n).as_str()));
            }
        }
        fx
    }

    /// Windows 3, 2 and 1 in a row, `widths` wide: 3, made last, first.
    fn three_reversed(widths: &[u32]) -> Layout {
        let mut layout = window_row(widths);
        layout.nodes[1].win = 3;
        layout.nodes[3].win = 1;
        layout
    }

    fn place(terminal: u32, origin: u32, size: u32, ratio: f64) -> Ask {
        Ask::PlaceBeside {
            terminal: TerminalId::from(block_id(terminal).as_str()),
            origin: TerminalId::from(block_id(origin).as_str()),
            dir: Direction::Right,
            size,
            ratio,
        }
    }

    fn resize(terminal: u32, origin: u32, size: u32, ratio: f64) -> Ask {
        Ask::Resize {
            terminal: TerminalId::from(block_id(terminal).as_str()),
            origin: TerminalId::from(block_id(origin).as_str()),
            dir: Direction::Right,
            size,
            ratio,
        }
    }

    /// `asks` with their ratios to nine places, to compare.
    fn ratios_rounded(asks: &[Ask]) -> Vec<Ask> {
        let round = |r: f64| (r * 1e9).round() / 1e9;
        asks.iter()
            .cloned()
            .map(|mut a| {
                if let Ask::PlaceBeside { ratio, .. } | Ask::Resize { ratio, .. } = &mut a {
                    *ratio = round(*ratio);
                }
                a
            })
            .collect()
    }

    /// Answers the fake's last ask as done, and drains it.
    fn done(d: &mut Daemon) {
        let f = fake(d);
        f.answer(f.last_id(), Outcome::Done(Answer::Nothing));
        d.drain_provider().unwrap();
    }

    #[test]
    fn a_tab_pages_panes_are_placed_one_at_a_time_once_all_have_terminals_and_resized_when_sizes_change()
     {
        let mut fx = tab_page_of_three(&[Capability::PlaceBeside, Capability::Resize]);
        let d = &mut fx.d;
        let layout = three_reversed(&[20, 40, 40]);
        d.on_tab_layout(layout).unwrap();
        // a subset placed would only be moved again
        assert!(fake(d).asks.is_empty());
        d.panes.by_win_mut(3).unwrap().terminal = Some(TerminalId::from(block_id(3).as_str()));
        d.place_tab_pages().unwrap();
        // the last of the layout goes beside the first, at its share: the
        // second waits for the first's answer
        assert_eq!(
            ratios_rounded(&[place(1, 3, 40, 0.4)]),
            ratios_rounded(&fake(d).asked())
        );
        done(d);
        assert_eq!(
            ratios_rounded(&[place(1, 3, 40, 0.4), place(2, 3, 40, 40.0 / 60.0)]),
            ratios_rounded(&fake(d).asked())
        );
        done(d);
        // nothing changed: nothing asked
        d.place_tab_pages().unwrap();
        assert_eq!(2, fake(d).asks.len());
        // sizes only: the same splits, resized, one at a time
        d.on_tab_layout(three_reversed(&[30, 40, 40])).unwrap();
        assert_eq!(
            ratios_rounded(&[resize(1, 3, 40, 40.0 / 110.0)]),
            ratios_rounded(&fake(d).asked()[2..])
        );
        done(d);
        assert_eq!(
            ratios_rounded(&[resize(2, 3, 40, 40.0 / 70.0)]),
            ratios_rounded(&fake(d).asked()[3..])
        );
    }

    /// Gives pane `id` the Rex block `block_id(n)`.
    fn set_block(d: &mut Daemon, id: u32, n: u32) {
        d.panes.by_id_mut(id).unwrap().terminal = Some(TerminalId::from(block_id(n).as_str()));
    }

    /// Where the live layout last had float group pane `id`'s terminal.
    fn layer_rect_of(d: &Daemon, id: u32) -> Option<[f64; 4]> {
        d.panes.by_id(id).unwrap().layer.as_ref().unwrap().rect
    }

    /// Grid 1 of 200 x 50, and an entered picker float, as one group, on top.
    fn show_picker(d: &mut Daemon) {
        d.grids.grids.insert(1, Grid::default());
        d.grids.get_mut(1).unwrap().resize(200, 50);
        d.grids.grids.insert(3, Grid::default());
        d.grids.get_mut(3).unwrap().resize(60, 20);
        d.grids.wins.insert(
            3,
            Win {
                win: 1002,
                kind: WinKind::Float,
                float: Float {
                    screen: Some([4, 10]),
                    ..Float::default()
                },
            },
        );
        d.nvim.note_entered(1002);
        // the current pane, whose terminal a float group pane opens from
        if d.panes.by_win(999).is_none() {
            let p = d.panes.add(Pane::from_neovim_window(90, 999));
            p.terminal = Some(TerminalId::from("block:o"));
            d.nvim.current_win = 999;
        }
    }

    /// The float group pane's id.
    fn picker_pane(d: &Daemon) -> u32 {
        d.panes.list.iter().find(|p| p.layer.is_some()).unwrap().id
    }

    #[test]
    fn a_float_group_asks_for_a_float_group_pane_at_its_bounds_and_its_close_closes_it() {
        let Fixture { mut d, .. } = fixture();
        show_picker(&mut d);
        d.reconcile_layers();
        // already has one
        d.reconcile_layers();
        assert_eq!(2, d.panes.list.len());
        let id = picker_pane(&d);
        // nowhere until the live layout says
        assert_eq!(None, layer_rect_of(&d, id));
        let asked = fake(&mut d).asked();
        assert_eq!(1, asked.len());
        let Ask::OpenFloat {
            pane,
            attach,
            title,
            origin,
            x,
            y,
            cols,
            rows,
            origin_cols,
            origin_rows,
            area_bounds,
        } = &asked[0]
        else {
            panic!("{asked:?}");
        };
        // its group's cells from the current pane, in no live area: from the
        // 200 x 50 screen's top left, the screen its size
        assert_eq!(
            (10, 4, 60, 20, 200, 50, None),
            (
                *x,
                *y,
                *cols,
                *rows,
                *origin_cols,
                *origin_rows,
                *area_bounds
            )
        );
        assert_eq!("block:o", origin.as_str());
        // `{attach}`, with the pane id minted for it
        assert_eq!(1, pane.number);
        assert_eq!(&format!("{NAME}-{}", pane.token()), title);
        assert_eq!(
            vec!["attach", "--address", "", "--pane"],
            attach[1..5].to_vec()
        );
        assert_eq!(pane.to_string(), attach[5]);

        // it opens
        let f = fake(&mut d);
        f.opened(f.last_id(), "block:5");
        d.drain_provider().unwrap();
        assert_eq!(
            Some("block:5"),
            d.panes
                .by_id(id)
                .unwrap()
                .terminal
                .as_ref()
                .map(TerminalId::as_str)
        );
        // the float closes
        d.grids.wins.swap_remove(&3);
        d.reconcile_layers();
        assert_eq!(1, d.panes.list.len());
        assert_eq!(
            asks::close(TerminalId::from("block:5")),
            fake(&mut d).asked()[1]
        );
    }

    /// A pane of window 1001 waiting on the open asked for it. Its id.
    fn opening(d: &mut Daemon) -> u32 {
        opening_for(d, 1001)
    }

    /// Pane `win` asked for, its `open_beside` asked: its id.
    fn opening_for(d: &mut Daemon, win: i64) -> u32 {
        let p = d.panes.add_for_window(win);
        let (id, pane) = (p.id, p.attach_id.unwrap());
        p.awaiting_size = true;
        d.act(Ask::OpenBeside {
            pane,
            attach: Vec::new(),
            title: String::new(),
            origin: TerminalId::from(block_id(1).as_str()),
            dir: Direction::Right,
            size: 40,
            ratio: 0.5,
            cols: 40,
            rows: 24,
        });
        id
    }

    /// A daemon whose fake pane provider can also focus, its panes drawn.
    fn focusing() -> Fixture {
        let mut f = FakeProvider::opening();
        f.caps.insert(Capability::Focus);
        f.caps.insert(Capability::FocusDirection);
        let mut fx = with_provider(Some(Box::new(f)));
        fx.d.nvim.ready = true;
        fx
    }

    /// A pane of window `win`, its terminal `terminal` if it has an id. Its id.
    fn focus_pane(fx: &mut Fixture, id: u32, win: i64, terminal: Option<&str>) -> u32 {
        draw_external(&mut fx.d, id + 2, win, 80, 23);
        let mut p = Pane::from_neovim_window(id, win);
        p.terminal_surface = Some(Surface::for_test(80, 24));
        p.terminal = terminal.map(TerminalId::from);
        p.area = Area::Own;
        fx.d.panes.add(p).id
    }

    fn focus_ask(t: &str) -> Ask {
        Ask::Focus {
            terminal: TerminalId::from(t),
        }
    }

    /// The pane provider says it has focused `t`.
    fn provider_focused(fx: &mut Fixture, t: &str) {
        fake(&mut fx.d).push(ProviderEvent::Focused(TerminalId::from(t)));
        fx.d.drain_provider().unwrap();
    }

    /// The focus ask running is answered.
    fn focus_done(fx: &mut Fixture) {
        let f = fake(&mut fx.d);
        f.answer(f.last_id(), Outcome::Done(Answer::Nothing));
        fx.d.drain_provider().unwrap();
    }

    #[test]
    fn another_terminal_reported_while_our_focus_lands_is_ignored_and_a_user_move_just_after_followed()
     {
        let mut fx = focusing();
        let a = focus_pane(&mut fx, 1, 1000, Some("t1"));
        focus_pane(&mut fx, 2, 1001, Some("t2"));
        fx.d.nvim.current_win = 1000;
        provider_focused(&mut fx, "t1");
        // Neovim moved to t2's window: the pane provider is asked to follow
        fx.d.nvim.current_win = 1001;
        fx.d.focus_terminal(Some(&TerminalId::from("t2")));
        // from before ours landed
        provider_focused(&mut fx, "t1");
        assert_eq!(1001, fx.d.nvim.current_win);
        focus_done(&mut fx);
        provider_focused(&mut fx, "t2");
        // the user moves back in the pane provider, within 250 ms: followed
        provider_focused(&mut fx, "t1");
        assert_eq!(1000, fx.d.nvim.current_win);
        assert_eq!(Some(a), fx.d.current_pane_id());
    }

    #[test]
    fn closing_a_queued_focus_target_keeps_the_in_flight_target_focused() {
        let mut fx = focusing();
        focus_pane(&mut fx, 1, 1000, Some("t0"));
        focus_pane(&mut fx, 2, 1001, Some("t1"));
        focus_pane(&mut fx, 3, 1002, Some("t2"));
        let c = focus_pane(&mut fx, 4, 1003, Some("t3"));
        fx.d.nvim.current_win = 1000;
        provider_focused(&mut fx, "t0");

        // t1 is in flight, t2 is queued behind it
        let t1 = TerminalId::from("t1");
        let t2 = TerminalId::from("t2");
        fx.d.nvim.current_win = 1001;
        fx.d.focus_terminal(Some(&t1));
        fx.d.focus_terminal(Some(&t2));

        // t2 closes before t1 finishes: its waiting focus is dropped, then t1 lands
        fake(&mut fx.d).push(ProviderEvent::Closed(t2.clone()));
        fx.d.drain_provider().unwrap();
        focus_done(&mut fx);

        // t1 is already recognized as focused (not re-asked); t2 is not
        fx.d.focus_terminal(Some(&t1));
        assert_eq!(1, asked_focus(&mut fx, "t1"));

        // t1 reported after landing is our own focus, not a user move
        fx.d.nvim.current_win = 1000;
        provider_focused(&mut fx, "t1");
        assert_eq!(1000, fx.d.nvim.current_win);

        // a third terminal reported next is a user move
        provider_focused(&mut fx, "t3");
        assert_eq!(1003, fx.d.nvim.current_win);
        assert_eq!(Some(c), fx.d.current_pane_id());
    }

    /// `:vsplit` from t1's window: the new window, current, waits on its
    /// open, and t3's pane is beside them, in a daemon whose fake pane
    /// provider can focus and report. The open's id.
    fn splitting_beside_t3(fx: &mut Fixture) -> super::super::provider::AskId {
        focus_pane(fx, 50, 1000, Some("t1"));
        focus_pane(fx, 51, 1002, Some("t3"));
        fx.d.nvim.current_win = 1000;
        provider_focused(fx, "t1");
        opening(&mut fx.d);
        fx.d.nvim.current_win = 1001;
        fake(&mut fx.d).last_id()
    }

    /// A daemon whose fake pane provider can open, focus and report, with
    /// `events`: it may hear moves.
    fn hearing() -> Fixture {
        let mut f = FakeProvider::telling();
        f.caps.insert(Capability::Focus);
        let mut fx = with_provider(Some(Box::new(f)));
        fx.d.nvim.ready = true;
        fx
    }

    /// The pane provider heard focus move to `t`, to tell once read.
    fn provider_heard(fx: &mut Fixture, t: &str) {
        fake(&mut fx.d).push(ProviderEvent::FocusHeard(TerminalId::from(t)));
        fx.d.drain_provider().unwrap();
    }

    /// The open `open` is done, as `block:n`.
    fn opened_as_n(fx: &mut Fixture, open: super::super::provider::AskId) {
        fake(&mut fx.d).opened(open, "block:n");
        fx.d.drain_provider().unwrap();
    }

    /// Whether the daemon asked to focus `t`, how many times.
    fn asked_focus(fx: &mut Fixture, t: &str) -> usize {
        let want = focus_ask(t);
        fake(&mut fx.d)
            .asked()
            .iter()
            .filter(|a| **a == want)
            .count()
    }

    #[test]
    fn a_users_move_heard_while_a_window_opens_stands_and_its_focus_never_runs() {
        let mut fx = hearing();
        let open = splitting_beside_t3(&mut fx);
        // the user moves to t3 as it opens: heard, told once read again
        provider_heard(&mut fx, "t3");
        opened_as_n(&mut fx, open);
        assert_eq!(0, asked_focus(&mut fx, "block:n"));
        provider_focused(&mut fx, "t3");
        assert_eq!(1002, fx.d.nvim.current_win);
        // nor later, the hold over
        let later = Instant::now() + super::super::provider_focus::HOLD * 2;
        fx.d.focus_hold_over(later).unwrap();
        assert_eq!(0, asked_focus(&mut fx, "block:n"));
        assert_eq!(1002, fx.d.nvim.current_win);
    }

    /// A pane of window `win`, tab page `tab` (0 for none), in Rex block
    /// `block_id(n)`. Its id.
    fn pane_in_block(d: &mut Daemon, win: i64, tab: i64, n: u32) -> u32 {
        let p = d.panes.add_for_window(win);
        p.tab = tab;
        let id = p.id;
        set_block(d, id, n);
        id
    }

    /// An ordinary window `win` that came from `from`, side by side or not.
    fn note_split_from(d: &mut Daemon, win: i64, from: i64, side_by_side: bool, before: bool) {
        d.changes.note_split(windows::Split {
            win,
            side_by_side,
            before,
            from,
            tab: 0,
        });
    }

    /// Everything a daemon asked of its pane provider, and wrote to Neovim.
    struct Sent {
        asks: Vec<Ask>,
        nvim: String,
        nvim_bytes: Vec<u8>,
    }

    impl Sent {
        /// The capabilities asked, in order.
        fn capabilities(&self) -> Vec<&'static str> {
            self.asks.iter().map(|a| a.capability().name()).collect()
        }

        /// How many windows it asked Neovim to close.
        fn name_closes(&self) -> usize {
            self.nvim.matches(&format!("{NAME}.close")).count()
        }
    }

    /// Drops the daemon, ending what it sent, and reads that.
    fn sent_by(fx: Fixture) -> Sent {
        let Fixture {
            mut d,
            mut nvim_end,
        } = fx;
        let asks = d
            .provider
            .as_mut()
            .map(|p| p.fake().asked())
            .unwrap_or_default();
        drop(d);
        let mut nvim = Vec::new();
        nvim_end.read_to_end(&mut nvim).unwrap();
        Sent {
            asks,
            nvim: String::from_utf8_lossy(&nvim).into_owned(),
            nvim_bytes: nvim,
        }
    }

    /// Whether `d` went unattached, and waits for Neovim's word on its
    /// unsaved changes.
    fn deciding(d: &Daemon) -> bool {
        d.stopped.is_none() && matches!(d.lifetime.stage, lifetime::Stage::Deciding { .. })
    }

    fn pane_ids(d: &Daemon) -> Vec<u32> {
        d.panes.list.iter().map(|p| p.id).collect()
    }

    /// The sizes a daemon asked Neovim to give windows, in order: window,
    /// cols, rows.
    fn sizes_sent(all: &[u8]) -> Vec<[i64; 3]> {
        let call = format!("{NAME}.size(...)");
        let call = call.as_bytes();
        let mut sent = Vec::new();
        let mut at = 0;
        while let Some(i) = all[at..].windows(call.len()).position(|w| w == call) {
            at += i + call.len();
            let mut args = msgpack::Decoder::of(&all[at..]);
            assert_eq!(Some(msgpack::Token::Array(3)), args.next().unwrap());
            let mut n = || match args.next().unwrap() {
                Some(msgpack::Token::Int(n)) => n,
                t => panic!("not a size: {t:?}"),
            };
            sent.push([n(), n(), n()]);
        }
        sent
    }

    /// Window `win`, external, drawn on grid `grid` of `cols` x `rows`.
    fn draw_external(d: &mut Daemon, grid: u32, win: i64, cols: u32, rows: u32) {
        d.grids.wins.insert(
            grid,
            Win {
                win,
                kind: WinKind::External,
                float: Float::default(),
            },
        );
        d.grids.grids.insert(grid, Grid::default());
        d.grids.get_mut(grid).unwrap().resize(cols, rows);
    }

    #[test]
    fn with_rex_closed_vsplit_draws_both_windows_side_by_side_in_one_pane_and_q_gives_the_space_back()
     {
        let mut fx = fixture();
        fx.d.provider = None;
        fx.d.nvim.ready = true;
        // the pane neopane was run in, 81 x 24: its window 81 x 23, over the
        // command line
        let mut p = Pane::from_neovim_window(1, 1000);
        p.terminal_surface = Some(Surface::for_test(81, 24));
        let id = fx.d.panes.add(p).id;
        fx.d.nvim.current_win = 1000;
        draw_external(&mut fx.d, 2, 1000, 81, 23);
        fx.d.reconcile().unwrap();

        // :vsplit, without 'splitright': the new window on the left, current
        // before it's drawn
        note_split_from(&mut fx.d, 1001, 1000, true, true);
        fx.d.on_note(windows::Note::Current(1001)).unwrap();
        draw_external(&mut fx.d, 3, 1001, 40, 23);
        fx.d.reconcile().unwrap();
        assert_eq!(vec![id], pane_ids(&fx.d));
        let pane = fx.d.panes.by_id(id).unwrap();
        assert_eq!(vec![1001, 1000], pane.windows());
        // keys typed in the pane go to it, not back to the window it came from
        assert_eq!(Some(1001), pane.neovim_window_handle);
        // 40 columns each, the separator between
        let (wins, separators) = fx.d.laid_out_view(pane);
        assert_eq!(
            vec![
                Shown {
                    grid: 3,
                    row: 0,
                    col: 0,
                    cols: 40,
                    rows: 23,
                    statusline: None
                },
                Shown {
                    grid: 2,
                    row: 0,
                    col: 41,
                    cols: 40,
                    rows: 23,
                    statusline: None
                },
            ],
            wins
        );
        assert_eq!(
            vec![Separator {
                row: 0,
                col: 40,
                rows: 23
            }],
            separators
        );

        // :q in the new window: the other gets the pane back
        fx.d.grids.wins.swap_remove(&3);
        fx.d.reconcile().unwrap();
        assert_eq!(vec![id], pane_ids(&fx.d));
        let pane = fx.d.panes.by_id(id).unwrap();
        assert_eq!(vec![1000], pane.windows());
        assert!(pane.layout.is_none());
        assert_eq!(None, fx.d.stopped);

        // and :q in the last ends the pane
        fx.d.grids.wins.swap_remove(&2);
        fx.d.reconcile().unwrap();
        assert!(fx.d.panes.list.is_empty());
        assert!(deciding(&fx.d));

        let sent = sent_by(fx);
        assert!(sent.asks.is_empty());
        assert_eq!(
            vec![
                [1000, 81, 23],
                [1001, 40, 23],
                [1000, 40, 23],
                [1000, 81, 23]
            ],
            sizes_sent(&sent.nvim_bytes)
        );
    }

    /// A ready daemon with panes in blocks for windows 1 and 2, only window 2
    /// still drawn. Their pane ids.
    fn window_1_gone_from_two_panes() -> (Fixture, [u32; 2]) {
        let mut fx = fixture();
        fx.d.nvim.ready = true;
        let ids = [
            pane_in_block(&mut fx.d, 1, 0, 1),
            pane_in_block(&mut fx.d, 2, 0, 2),
        ];
        fx.d.grids.wins.insert(
            12,
            Win {
                win: 2,
                kind: WinKind::External,
                float: Float::default(),
            },
        );
        (fx, ids)
    }

    #[test]
    fn after_a_flush_a_pane_whose_window_is_gone_is_removed_and_its_terminal_closed() {
        let (mut fx, [_, kept]) = window_1_gone_from_two_panes();
        fx.d.reconcile().unwrap();
        assert_eq!(None, fx.d.stopped);
        assert_eq!(vec![kept], pane_ids(&fx.d));
        let sent = sent_by(fx);
        assert_eq!(vec!["close"], sent.capabilities());
        assert_eq!(
            asks::close(TerminalId::from(block_id(1).as_str())),
            sent.asks[0]
        );
        // the window is already gone
        assert_eq!(0, sent.name_closes());
    }

    #[test]
    fn a_pending_size_waits_for_a_later_pane() {
        // no origin pane to join yet: the size is kept for one that can
        let mut fx = fixture();
        fx.d.provider = None;
        fx.d.nvim.ready = true;
        note_split_from(&mut fx.d, 1001, 1000, false, true);
        draw_external(&mut fx.d, 3, 1001, 80, 4);
        fx.d.on_note(windows::Note::Resized {
            win: 1001,
            cols: 0,
            rows: 5,
        })
        .unwrap();
        fx.d.new_pane(1001).unwrap();
        assert_eq!(1, fx.d.pending_sizes.len());

        // an origin pane appears: the window joins it at its pending size
        let mut p = Pane::from_neovim_window(1, 1000);
        p.terminal_surface = Some(Surface::for_test(80, 21));
        let id = fx.d.panes.add(p).id;
        fx.d.nvim.current_win = 1000;
        draw_external(&mut fx.d, 2, 1000, 80, 20);
        fx.d.new_pane(1001).unwrap();
        assert!(fx.d.pending_sizes.is_empty());
        let pane = fx.d.panes.by_id(id).unwrap();
        let (wins, _) = fx.d.laid_out_view(pane);
        assert_eq!(
            vec![(3, 0, 80, 5), (2, 5, 80, 15)],
            wins.iter()
                .map(|w| (w.grid, w.row, w.cols, w.rows))
                .collect::<Vec<_>>()
        );

        // an own pane deferred while its origin's terminal is on its way
        // keeps it until the pane is made, which then drops it
        let mut fx = fixture();
        fx.d.nvim.ready = true;
        fx.d.nvim.current_win = 1001;
        fx.d.panes.add_for_window(1000);
        note_split_from(&mut fx.d, 1001, 1000, false, true);
        fx.d.on_note(windows::Note::Resized {
            win: 1001,
            cols: 0,
            rows: 5,
        })
        .unwrap();
        fx.d.new_pane(1001).unwrap();
        assert_eq!(1, fx.d.pending_sizes.len());
        fx.d.panes.by_win_mut(1000).unwrap().terminal = Some(TerminalId::from("t"));
        fx.d.new_pane(1001).unwrap();
        assert!(fx.d.pending_sizes.is_empty());
        assert!(fx.d.panes.by_win(1001).is_some());
    }
}
