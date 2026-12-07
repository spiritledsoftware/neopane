//! Our side of the Neovim connection: setup requests, the current window,
//! and what Neovim was last told about focus.
//!
//! The session owns its `Nvim` (as `rex::session::Session` owns its `Client`),
//! and the daemon reaches it as `session.client`.

use std::io;

use super::focus_gate::{AimForwarder, FocusGate};
use super::pane::Pane;
use crate::nvim::forwarder::{self, Taking};
use crate::nvim::msgpack::Decoder;
use crate::nvim::nvim::{Nvim, UiOptions};
use crate::nvim::windows;

/// How many float windows that have been current are remembered.
const MAX_ENTERED: usize = 32;

/// Whether Neovim's screen is shrunk to the current pane, to fit a float
/// group with no float group pane that is too big for it (ADR 0010).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Shrink {
    /// The screen is the current pane's layout area's size.
    #[default]
    No,
    /// Float `win` became current from a window: whether its group shrinks
    /// the screen is decided once, when the group is drawn.
    Deciding(i64),
    /// The screen is the current pane's own size, for the group of float
    /// `win`, while a float is current.
    Shrunk(i64),
}

impl Shrink {
    pub(crate) fn is_shrunk(self) -> bool {
        matches!(self, Shrink::Shrunk(_))
    }
}

pub(crate) struct NvimSession {
    pub client: Nvim,
    /// Neovim's current window, as the Lua last said; 0 before setup.
    pub current_win: i64,
    /// Our window switches, and the input typed after them.
    pub gate: FocusGate,
    /// The switch the timer is for, see `watch_switch`.
    pub watched_switch: Option<u32>,
    pub channel_req: u32,
    pub setup_req: u32,
    /// Setup answered: windows can be adopted and given panes.
    pub ready: bool,
    /// Whether some pane's terminal has focus, as Neovim was last told.
    pub ui_focused: bool,
    /// Neovim's current window when it's a float, else 0.
    pub current_float: i64,
    /// The editor size last asked for.
    pub editor_size: [u32; 2],
    /// Whether the screen is shrunk to fit a float group.
    pub shrink: Shrink,
    /// The tabline width Neovim was last told (see `Geometry::tabline_width`);
    /// None, as it starts, while the tabline hides nothing.
    pub tabline_width: Option<u32>,
    /// Float windows that have been current, newest last; the oldest drop
    /// off. Neovim never reuses a handle, so closed ones do no harm.
    pub entered_floats: [i64; MAX_ENTERED],
    pub entered_len: u8,
    /// The screen floats of the float group panes' groups, a list per
    /// group, as Neovim was last told: they move into whichever tab page is
    /// current.
    pub carried: Vec<Vec<i64>>,
    /// The windows panes show, sorted, as Neovim was last told, and room for
    /// the next list.
    pub shown: Vec<i64>,
    shown_next: Vec<i64>,
    /// The windows of each pane holding several tab pages, as Neovim was
    /// last told.
    pub held: Vec<Vec<i64>>,
}

impl NvimSession {
    /// A session on `client`, before setup.
    pub(crate) fn new(client: Nvim) -> NvimSession {
        NvimSession {
            client,
            current_win: 0,
            gate: FocusGate::default(),
            watched_switch: None,
            channel_req: 0,
            setup_req: 0,
            ready: false,
            ui_focused: true,
            current_float: 0,
            editor_size: [0, 0],
            shrink: Shrink::No,
            tabline_width: None,
            entered_floats: [0; MAX_ENTERED],
            entered_len: 0,
            carried: Vec::new(),
            shown: Vec::new(),
            shown_next: Vec::new(),
            held: Vec::new(),
        }
    }

    /// Float `win` became current: its group may go native.
    pub(crate) fn note_entered(&mut self, win: i64) {
        if self.entered_floats().contains(&win) {
            return;
        }
        if self.entered_len as usize == self.entered_floats.len() {
            let len = self.entered_len as usize;
            self.entered_floats.copy_within(1..len, 0);
            self.entered_len -= 1;
        }
        self.entered_floats[self.entered_len as usize] = win;
        self.entered_len += 1;
    }

    pub(crate) fn entered_floats(&self) -> &[i64] {
        &self.entered_floats[0..self.entered_len as usize]
    }

    /// Makes `win`, the window of pane `pane`, Neovim's current window: the
    /// pane has focus. Input sent from here on goes to it, once Neovim has
    /// switched.
    pub(crate) fn make_current(&mut self, pane: u32, win: i64) -> io::Result<()> {
        self.current_win = win;
        self.gate.switch_to(&mut self.client, win, pane)
    }

    /// Makes `win`, a float in floating pane `pane`, current. Doesn't touch
    /// `current_win`, which floats don't change. Input waits as for `make_current`.
    pub(crate) fn switch_to_float(&mut self, pane: u32, win: i64) -> io::Result<()> {
        self.gate.switch_to(&mut self.client, win, pane)
    }

    /// What in `bytes`, read from pane `pane`, whose window is `win`, would
    /// make it current, and have the pane provider focus it: nothing if it
    /// already is, or the pane provider has focused it there
    /// (`focused_there`), else what was typed or clicked into it. Scrolling
    /// it, or moving the pointer over it, doesn't: those reach its window
    /// through `type_into` all the same, by its grid, without a switch.
    /// `panes` is as for `type_into`. (`&mut`: aiming a forwarder sets its
    /// grid.)
    pub(crate) fn takes_focus(
        &self,
        panes: &mut impl AimForwarder,
        pane: u32,
        win: Option<i64>,
        focused_there: bool,
        bytes: &[u8],
    ) -> Taking {
        let Some(w) = win else {
            return Taking::Nothing;
        };
        if w == self.current_win || focused_there {
            return Taking::Nothing;
        }
        let Some(fwd) = panes.aim_forwarder(pane) else {
            return Taking::Nothing;
        };
        fwd.taking(bytes)
    }

    /// As `type_into_at`, for a read that came now.
    #[cfg(test)]
    pub(crate) fn type_into(
        &mut self,
        panes: &mut impl AimForwarder,
        pane: u32,
        bytes: &[u8],
    ) -> forwarder::Result<()> {
        self.gate.send(&mut self.client, panes, pane, bytes)
    }

    /// Sends `bytes`, typed into pane `pane` and read at `at`, to Neovim
    /// after the window switches before it. `panes.aim_forwarder(pane)` finds
    /// the pane's `Forwarder`.
    pub(crate) fn type_into_at(
        &mut self,
        panes: &mut impl AimForwarder,
        pane: u32,
        bytes: &[u8],
        at: std::time::Instant,
    ) -> forwarder::Result<()> {
        self.gate.send_at(&mut self.client, panes, pane, bytes, at)
    }

    /// The timeout for an ESC pane `pane` read last: sends it as the Escape
    /// key (see `Forwarder::flush_pending`). False, doing nothing, while a
    /// window switch is in flight: the ESC may still begin a sequence that is
    /// held behind it, so try again later.
    pub(crate) fn flush_pending(
        &mut self,
        panes: &mut impl AimForwarder,
        pane: u32,
    ) -> forwarder::Result<bool> {
        if self.gate.in_flight().is_some() {
            return Ok(false);
        }
        if let Some(fwd) = panes.aim_forwarder(pane) {
            fwd.flush_pending(&mut self.client)?;
        }
        Ok(true)
    }

    /// Neovim answered request `id`, with error `err` or else `result`: ours
    /// may let held input go on. (See
    /// `FocusGate::answered`.)
    pub(crate) fn answered(
        &mut self,
        panes: &mut impl AimForwarder,
        id: u32,
        err: Option<&[u8]>,
        result: Decoder<'_>,
    ) -> forwarder::Result<()> {
        self.gate.answered(&mut self.client, panes, id, err, result)
    }

    /// The window switch Neovim hasn't answered yet, if any. Until it does,
    /// what Neovim says about its current window is out of date.
    pub(crate) fn switch_in_flight(&self) -> Option<u32> {
        self.gate.in_flight()
    }

    /// Whether to start the timer for the switch in flight: it's a new one.
    /// Then `recheck_switch` is due after a while.
    pub(crate) fn watch_switch(&mut self) -> bool {
        let Some(id) = self.gate.in_flight() else {
            return false;
        };
        if self.watched_switch == Some(id) {
            return false;
        }
        self.watched_switch = Some(id);
        true
    }

    /// The timer fired. A switch still unanswered may be stuck behind a command
    /// waiting for a key, so asks Neovim whether it is, which a busy one won't
    /// answer, and lets held Ctrl-Cs go if it looks busy. A newer switch than
    /// the one watched only starts its wait. True to start the timer again.
    /// `panes` is as for `type_into`.
    pub(crate) fn recheck_switch(
        &mut self,
        panes: &mut impl AimForwarder,
    ) -> forwarder::Result<bool> {
        let Some(id) = self.gate.in_flight() else {
            return Ok(false);
        };
        if self.watched_switch != Some(id) {
            self.watched_switch = Some(id);
            return Ok(true);
        }
        self.gate.probe_again(&mut self.client, panes)?;
        Ok(true)
    }

    /// Attaches as Neovim's UI at `cols` x `rows` and asks for our channel.
    pub(crate) fn attach_ui(&mut self, cols: u32, rows: u32) -> io::Result<()> {
        self.client.ui_attach(
            cols,
            rows,
            UiOptions {
                ext_termcolors: true,
                ext_multigrid: true,
            },
        )?;
        self.channel_req = windows::ask_channel(&mut self.client);
        self.client.flush()
    }

    /// Sizes Neovim's screen to current pane `p`'s layout area, in `p`'s
    /// cells (ADR 0008), so screen floats such as pickers can span it, or
    /// while it's `Shrunk`, to `p` alone (ADR 0010); only
    /// when that size changes, and not while `p` is in no layout area. The
    /// command line and messages show in `p`. Not before setup: the first
    /// window still fills the screen, and growing the screen to the layout
    /// area then shrinking the window to its pane leaves it scrolled, as a
    /// dashboard drawn for the bigger size would be.
    pub(crate) fn fit_ui_to(&mut self, p: &Pane) -> io::Result<()> {
        if !self.ready {
            return Ok(());
        }
        // while it's in no layout area, the screen keeps its size
        let size = match self.shrink {
            Shrink::Shrunk(_) => p
                .terminal_surface
                .as_ref()
                .map(|s| [s.view.cols, s.view.rows]),
            _ => super::geometry::area_size(p),
        };
        let Some(size) = size else {
            return Ok(());
        };
        if size == self.editor_size {
            return Ok(());
        }
        self.editor_size = size;
        self.client.ui_try_resize(size[0], size[1])
    }

    /// Tells Neovim `groups`, the screen floats of each float group pane's
    /// group, if they changed: each, with the floats hanging from it, moves
    /// into whichever tab page is current. The caller flushes.
    pub(crate) fn tell_carried(&mut self, groups: Vec<Vec<i64>>) {
        if !self.ready || groups == self.carried {
            return;
        }
        windows::carry(&mut self.client, &groups);
        self.carried = groups;
    }

    /// Tells Neovim `held`, the windows of each pane holding several tab
    /// pages, if they changed: `gt` goes to a tab page's window last current
    /// in the current pane. The caller flushes.
    pub(crate) fn tell_panes_hold(&mut self, held: Vec<Vec<i64>>) {
        if !self.ready || held == self.held {
            return;
        }
        windows::panes_hold(&mut self.client, &held);
        self.held = held;
    }

    /// Tells Neovim the windows panes show, which `fill` adds to a list, if
    /// they changed: `<C-w>w` steps only through those. The caller flushes.
    pub(crate) fn tell_panes_show(&mut self, fill: impl FnOnce(&mut Vec<i64>)) {
        let mut next = std::mem::take(&mut self.shown_next);
        next.clear();
        fill(&mut next);
        next.sort_unstable();
        next.dedup();
        if !self.ready || next == self.shown {
            self.shown_next = next;
            return;
        }
        windows::panes_show(&mut self.client, &next);
        self.shown_next = std::mem::replace(&mut self.shown, next);
    }

    /// Tells Neovim the tabline width `cols` if it changed, so its tabline
    /// fits the tabline panes. The caller flushes.
    pub(crate) fn tell_tabline_width(&mut self, cols: Option<u32>) {
        if !self.ready || cols == self.tabline_width {
            return;
        }
        self.tabline_width = cols;
        windows::set_tabline_width(&mut self.client, cols);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::focus_gate::is_blocking;
    use crate::name::NAME;
    use crate::nvim::forwarder::Forwarder;
    use crate::nvim::msgpack;
    use crate::nvim::nvim::spawn_for_test_with;
    use crate::nvim::rpc;
    use std::time::Duration;

    /// The rig's two forwarders, the panes' with ids 0, for the first window,
    /// and 1. (A field of their own, so the session can be borrowed beside
    /// them.)
    struct Fwds([Forwarder; 2]);

    impl AimForwarder for Fwds {
        fn aim_forwarder(&mut self, id: u32) -> Option<&mut Forwarder> {
            self.0.get_mut(id as usize)
        }
    }

    /// Neovim with two side-by-side windows, and a session on it as the daemon
    /// has: typing and focus changes go through its methods.
    struct Rig {
        session: NvimSession,
        fwds: Fwds,
        /// Each showing its own buffer: `one` and `two`. The second is current.
        wins: [i64; 2],
    }

    #[derive(Default)]
    struct Reply {
        /// An owned copy of a string result.
        text: Option<String>,
        blocking: bool,
    }

    impl Rig {
        /// None when Neovim isn't installed.
        fn start() -> Option<Rig> {
            let nvim = spawn_for_test_with(&[
                "nvim",
                "--clean",
                "--embed",
                "-n",
                "--cmd",
                "set noswapfile",
            ])?;
            let fwd = || Forwarder {
                ctrl_q_quits: false,
                send_focus: false,
                ..Forwarder::default()
            };
            let mut r = Rig {
                session: NvimSession::new(nvim),
                fwds: Fwds([fwd(), fwd()]),
                wins: [0, 0],
            };
            r.session
                .client
                .ui_attach(40, 10, UiOptions::default())
                .unwrap();
            // windows.lua's go, which the session's switches call: these
            // windows have no tab pages to switch
            let _ = r.lua(&format!(
                "_G.{NAME} = {{ go = vim.api.nvim_set_current_win }} return ''"
            ));
            let ids = r.lua(
                "vim.bo.swapfile = false -- killed with changes, Neovim leaves swap files behind\n\
                 vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'one' })\n\
                 local first = vim.api.nvim_get_current_win()\n\
                 vim.cmd('vsplit | enew')\n\
                 vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'two' })\n\
                 return first .. ',' .. vim.api.nvim_get_current_win()",
            );
            let mut it = ids.split(',');
            for w in r.wins.iter_mut() {
                *w = it.next().unwrap().parse().unwrap();
            }
            r.session.current_win = r.wins[1];
            Some(r)
        }

        /// Reads what Neovim has sent, giving every answer to the session.
        /// Returns the reply to `id`, if it's among them.
        fn step(&mut self, id: Option<u32>) -> Option<Reply> {
            let mut fds = [libc::pollfd {
                fd: self.session.client.read_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            // SAFETY: one valid pollfd.
            if unsafe { libc::poll(fds.as_mut_ptr(), 1, 3000) } <= 0 {
                panic!("TestTimedOut");
            }
            assert!(self.session.client.read().unwrap(), "NvimExited");
            let mut reply = None;
            while let Some(frame) = self.session.client.next().unwrap() {
                match frame.message().unwrap() {
                    rpc::Message::Response {
                        id: got,
                        err,
                        result,
                    } => {
                        self.session
                            .answered(&mut self.fwds, got, err, result)
                            .unwrap();
                        if Some(got) != id {
                            continue;
                        }
                        let mut text = result;
                        let mut map = result;
                        reply = Some(Reply {
                            text: rpc::expect_str(&mut text)
                                .ok()
                                .map(|s| String::from_utf8_lossy(s).into_owned()),
                            blocking: is_blocking(&mut map).unwrap_or(false),
                        });
                    }
                    rpc::Message::Request { id: req, .. } => {
                        self.session.client.respond_error(req, "test").unwrap()
                    }
                    rpc::Message::Notification { .. } => {}
                }
            }
            reply
        }

        /// Reads until `id` is answered.
        fn wait(&mut self, id: u32) -> Reply {
            for _ in 0..200 {
                if let Some(reply) = self.step(Some(id)) {
                    return reply;
                }
            }
            panic!("TestTimedOut");
        }

        /// The timer, as the Daemon has it, firing for the switch in flight.
        fn tick(&mut self) {
            let _ = self.session.watch_switch();
            let _ = self.session.recheck_switch(&mut self.fwds).unwrap();
        }

        /// Reads until the probe asked, if any, is answered.
        fn probe_answered(&mut self) {
            if let Some(id) = self.session.gate.probe {
                let _ = self.wait(id);
            }
        }

        /// Runs Lua and returns the string it returns.
        fn lua(&mut self, code: &str) -> String {
            let id = self.session.client.exec_lua(code, 0);
            self.session.client.flush().unwrap();
            self.wait(id).text.expect("NotAString")
        }

        /// Reads until every switch is answered, and what waited for them sent.
        fn settle(&mut self) {
            while let Some(id) = self.session.switch_in_flight() {
                let _ = self.wait(id);
            }
        }

        /// Whether Neovim is waiting for a key to finish a command. Answered
        /// at once even then, which `lua` isn't.
        fn blocking(&mut self) -> bool {
            let id = self.session.client.request("nvim_get_mode", 0);
            self.session.client.flush().unwrap();
            self.wait(id).blocking
        }

        /// A tick's worth of time, for Neovim to read what it was sent.
        fn pause(&self) {
            std::thread::sleep(Duration::from_millis(100));
        }

        /// Reads until Neovim is waiting for a key.
        fn until_blocking(&mut self) {
            for _ in 0..500 {
                if self.blocking() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("NeverBlocked");
        }

        /// The text of the windows' buffers, as `first|second`, after all that was typed.
        fn texts(&mut self) -> String {
            self.settle();
            let code = format!(
                "local t = {{}}\n\
                 for _, w in ipairs({{ {}, {} }}) do\n\
                 \x20 table.insert(t, table.concat(vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(w), 0, -1, false), '/'))\n\
                 end\n\
                 return table.concat(t, '|')",
                self.wins[0], self.wins[1]
            );
            self.lua(&code)
        }

        fn expect_texts(&mut self, want: &str) {
            assert_eq!(want, self.texts());
        }

        fn expect_nothing_held(&self) {
            assert_eq!(0, self.session.gate.queue.len());
            assert_eq!(None, self.session.switch_in_flight());
        }

        /// Makes Neovim busy until it's interrupted, without waiting: it
        /// reads only `nvim_input` meanwhile. The request to wait on.
        fn busy_until_interrupted(&mut self) -> u32 {
            let id = self.session.client.request("nvim_command", 1);
            msgpack::write_str(self.session.client.writer(), "while 1 | endwhile");
            self.session.client.flush().unwrap();
            id
        }

        /// The window Neovim has as current.
        fn current_win(&mut self) -> i64 {
            self.lua("return tostring(vim.api.nvim_get_current_win())")
                .parse()
                .unwrap()
        }

        fn make_current(&mut self, pane: u32, win: i64) {
            self.session.make_current(pane, win).unwrap();
        }

        fn type_into(&mut self, pane: u32, bytes: &[u8]) {
            self.session.type_into(&mut self.fwds, pane, bytes).unwrap();
        }

        /// `type_into` for a read that came `ms` after `t0`.
        fn type_into_at(&mut self, pane: u32, bytes: &[u8], t0: std::time::Instant, ms: u64) {
            let at = t0 + std::time::Duration::from_millis(ms);
            self.session
                .type_into_at(&mut self.fwds, pane, bytes, at)
                .unwrap();
        }
    }

    #[test]
    fn held_keys_keep_their_order_across_switches_and_reads() {
        let Some(mut r) = Rig::start() else { return };
        // the first window in three reads, then the second, then the first again
        r.make_current(0, r.wins[0]);
        r.type_into(0, b"A");
        r.type_into(0, b"x");
        r.type_into(0, b"y");
        r.make_current(1, r.wins[1]);
        // Escape and the key after it, a timeout later, are two reads, not Alt
        let t0 = std::time::Instant::now();
        r.type_into_at(1, b"\x1b", t0, 0);
        r.type_into_at(1, b"A", t0, 60);
        r.type_into_at(1, b"z", t0, 60);
        r.make_current(0, r.wins[0]);
        r.type_into(0, b"z");
        r.expect_texts("onexyz|twoz");
    }

    #[test]
    fn a_command_waiting_for_a_key_gets_one_then_the_switch_happens() {
        let Some(mut r) = Rig::start() else { return };
        // `f` waits for a character, and Neovim answers no switch until it has one
        r.type_into(1, b"f");
        r.until_blocking();
        r.make_current(0, r.wins[0]);
        r.type_into(0, b"x");
        r.type_into(0, b"x");
        // nothing asks the moment the switch is sent, which a key sent just before may not have been read for
        assert_eq!(None, r.session.gate.probe);
        r.tick();
        r.probe_answered();
        r.expect_texts("ne|two");
        // the first `x` finished the `f` in the window it was in; the second
        // went to the window switched to
        r.expect_nothing_held();
        let cur = r.current_win();
        assert_eq!(r.wins[0], cur);
    }

    #[test]
    fn a_held_ctrl_c_interrupts_a_busy_neovim_once_a_tick_finds_it_busy() {
        let Some(mut r) = Rig::start() else { return };
        let busy = r.busy_until_interrupted();
        r.make_current(0, r.wins[0]);
        r.type_into(0, b"\x03");
        r.type_into(0, b"x");
        // the first tick asks, the next finds no answer
        r.pause();
        r.tick();
        assert_eq!(2, r.session.gate.queue.len());
        r.pause();
        r.tick();
        let _ = r.wait(busy);
        // the `x` typed after it waited for the switch
        r.expect_texts("ne|two");
        r.expect_nothing_held();
        let cur = r.current_win();
        assert_eq!(r.wins[0], cur);
    }
}
