//! Turns terminal input into Neovim API calls: keys, pastes, focus and mouse.

use std::io;
use std::time::{Duration, Instant};

use super::msgpack;
use super::nvim::Nvim;
use crate::term::input::{self, Event, MouseAction, MouseButton};

/// What can go wrong forwarding input: Neovim's pipe failing, or a paste too
/// long for a msgpack string.
#[derive(Debug)]
pub(crate) enum Error {
    Io(io::Error),
    TooLong,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::TooLong => write!(f, "TooLong"),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) type Result<T> = std::result::Result<T, Error>;

/// Room for the keys of one read.
const KEYS_CAPACITY: usize = 4096;

/// A terminal's focus report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FocusReport {
    In,
    Out,
}

/// What input does that takes focus to its pane (`Forwarder::taking`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Taking {
    Nothing,
    /// Keys, pastes, or anything else typed.
    Key,
    /// A mouse button going down, not the wheel's.
    Click,
}

pub(crate) struct Forwarder {
    pub parser: input::Parser,
    /// The next `nvim_paste` phase: 1 starts a paste, 2 continues it.
    pub paste_phase: i64,
    /// The last paste chunk ended in CR: an LF starting the next chunk is the
    /// other half of that CRLF, not a second line break.
    pub paste_ended_in_cr: bool,
    /// For the debug commands; the real editor gives Ctrl+Q to Neovim.
    pub ctrl_q_quits: bool,
    /// The grid mouse events land on; 0 without ext_multigrid.
    pub grid: u32,
    /// Rows at the top showing the screen's tabline from column `tabline_col`:
    /// mouse events there go to grid 1, and below them move up past them.
    pub tabline_rows: u16,
    pub tabline_col: u16,
    /// Floats drawn over the terminal, below the tabline, lowest first: mouse
    /// events on one go to its grid. The first `targets_len` are in use.
    pub targets: [Target; MAX_TARGETS],
    pub targets_len: u8,
    /// The windows of a pane layout as drawn, below the tabline, each without
    /// a statusline neopane draws: mouse events under the floats go to the one
    /// under them; off them (on a separator, say) nowhere, but below them all,
    /// on the messages, to `grid`. Empty for a pane showing one window, which
    /// `grid` takes them all for.
    pub windows: Vec<Target>,
    /// The float or window a button went down on: its drags and release go
    /// there too.
    pub grab: Option<Target>,
    /// Off when the caller tells Neovim about focus itself, from `focused`.
    pub send_focus: bool,
    /// The last focus report seen.
    pub focused: Option<bool>,
    /// When the read that left an ESC waiting ended, if one is waiting.
    pub escape_since: Option<Instant>,
}

impl Default for Forwarder {
    fn default() -> Self {
        Forwarder {
            parser: input::Parser::default(),
            paste_phase: 1,
            paste_ended_in_cr: false,
            ctrl_q_quits: true,
            grid: 0,
            tabline_rows: 0,
            tabline_col: 0,
            targets: [Target::default(); MAX_TARGETS],
            targets_len: 0,
            windows: Vec::new(),
            grab: None,
            send_focus: true,
            focused: None,
            escape_since: None,
        }
    }
}

/// A float, or rows of a window of a pane layout, as drawn: its grid, and
/// where it's drawn, in terminal cells below the tabline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Target {
    pub grid: u32,
    pub row: i32,
    pub col: i32,
    pub width: u32,
    pub height: u32,
    /// The grid row its top row shows: 0 but for a window's last row
    /// showing its statusline under rows cut for want of room.
    pub grid_row: u32,
}

pub(crate) const MAX_TARGETS: usize = 16;

/// The grid a mouse event lands on, and where on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Route {
    grid: u32,
    row: u16,
    col: u16,
}

/// What `feed` and `feed_key` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fed {
    /// False if the user quit.
    pub more: bool,
    /// How many bytes were read: all, unless `feed_key` stopped after a key.
    pub read: usize,
    /// `feed_key` stopped after a key, which it sent.
    pub stopped_after_key: bool,
    /// Whether keys went to Neovim with `nvim_input`.
    pub sent_input: bool,
}

impl Forwarder {
    pub(crate) fn set_targets(&mut self, targets: &[Target]) {
        let n = targets.len().min(MAX_TARGETS);
        self.targets[..n].copy_from_slice(&targets[..n]);
        self.targets_len = n as u8;
    }

    pub(crate) fn set_windows(&mut self, windows: impl IntoIterator<Item = Target>) {
        self.windows.clear();
        self.windows.extend(windows);
    }

    /// The grid a mouse event lands on, and where on it; None off every
    /// window of a pane layout.
    fn route(&mut self, event: input::Mouse) -> Option<Route> {
        let held = event.action == MouseAction::Drag || event.action == MouseAction::Release;
        if event.row < self.tabline_rows && !(held && self.grab.is_some()) {
            if event.action == MouseAction::Release {
                self.grab = None;
            }
            return Some(Route {
                grid: 1,
                row: event.row,
                col: event.col.saturating_add(self.tabline_col),
            });
        }
        let mut m = event;
        m.row = m.row.saturating_sub(self.tabline_rows);
        let hit: Option<Target> = if held && self.grab.is_some() {
            self.grab
        } else {
            let (row, col) = (m.row as i64, m.col as i64);
            let under = |t: &Target| {
                row >= t.row as i64
                    && row < t.row as i64 + t.height as i64
                    && col >= t.col as i64
                    && col < t.col as i64 + t.width as i64
            };
            (0..self.targets_len as usize)
                .map(|j| self.targets[self.targets_len as usize - 1 - j])
                .find(under)
                .or_else(|| self.windows.iter().copied().find(under))
        };
        if m.action == MouseAction::Press
            && !matches!(
                m.button,
                MouseButton::WheelUp
                    | MouseButton::WheelDown
                    | MouseButton::WheelLeft
                    | MouseButton::WheelRight
            )
        {
            self.grab = hit;
        }
        if m.action == MouseAction::Release {
            self.grab = None;
        }
        let Some(t) = hit else {
            // between windows, not below them all
            let bottom = self.windows.iter().map(|t| t.row + t.height as i32).max();
            if bottom.is_some_and(|b| i32::from(m.row) < b) {
                return None;
            }
            return Some(Route {
                grid: self.grid,
                row: m.row,
                col: m.col,
            });
        };
        Some(Route {
            grid: t.grid,
            row: (m.row as i64 - t.row as i64 + t.grid_row as i64).clamp(0, u16::MAX as i64) as u16,
            col: (m.col as i64 - t.col as i64).clamp(0, u16::MAX as i64) as u16,
        })
    }

    /// Sends the input in `bytes` to Neovim and flushes. `more` is false if
    /// the user pressed Ctrl+Q to quit and `ctrl_q_quits` is set.
    pub(crate) fn feed(&mut self, nvim: &mut Nvim, bytes: &[u8]) -> Result<Fed> {
        self.read(nvim, bytes, false)
    }

    /// Begins a paste: the next chunk starts it.
    fn start_paste(&mut self) {
        self.paste_phase = 1;
        self.paste_ended_in_cr = false;
    }

    /// Like `feed`, but stops after the first key: what follows it is left for
    /// a later `feed`. Doesn't quit.
    pub(crate) fn feed_key(&mut self, nvim: &mut Nvim, bytes: &[u8]) -> Result<Fed> {
        self.read(nvim, bytes, true)
    }

    /// Reads `bytes` as `feed` does, but sends nothing: for input whose window
    /// is gone. Keeps what the forwarder remembers of the input, such as focus,
    /// and closes a paste that was begun.
    pub(crate) fn discard(&mut self, nvim: &mut Nvim, bytes: &[u8]) -> Result<()> {
        self.parser.feed(bytes);
        while let Some(event) = self.parser.next() {
            match event {
                Event::Focus(focused) => self.focused = Some(focused),
                Event::PasteStart => self.start_paste(),
                Event::PasteEnd if self.paste_phase == 2 => paste(nvim, b"", 3)?,
                _ => {}
            }
        }
        let _ = self.parser.flush_pending();
        self.escape_since = None;
        nvim.flush()?;
        Ok(())
    }

    /// What in `bytes`, read as `feed` reads them, takes focus: a click, if
    /// any, else a key, a paste or what can't be read. Changes nothing.
    pub(crate) fn taking(&self, bytes: &[u8]) -> Taking {
        let mut parser = self.parser.clone();
        parser.feed(bytes);
        let mut taking = Taking::Nothing;
        while let Some(event) = parser.next() {
            match event {
                Event::Focus(_) => {}
                Event::Mouse(m) => match m.action {
                    MouseAction::Press => match m.button {
                        MouseButton::WheelUp
                        | MouseButton::WheelDown
                        | MouseButton::WheelLeft
                        | MouseButton::WheelRight => {}
                        _ => return Taking::Click,
                    },
                    MouseAction::Release | MouseAction::Drag | MouseAction::Motion => {}
                },
                Event::Key(_)
                | Event::PasteStart
                | Event::Paste(_)
                | Event::PasteEnd
                | Event::Unknown(_) => taking = Taking::Key,
            }
        }
        // an ESC left waiting may be the Escape key
        if parser.flush_due() {
            taking = Taking::Key;
        }
        taking
    }

    /// The last focus report in `bytes`, read as `feed` reads them. Changes
    /// nothing.
    pub(crate) fn focus_report(&self, bytes: &[u8]) -> Option<FocusReport> {
        let mut parser = self.parser.clone();
        parser.feed(bytes);
        let mut report = None;
        while let Some(event) = parser.next() {
            if let Event::Focus(f) = event {
                report = Some(if f { FocusReport::In } else { FocusReport::Out });
            }
        }
        report
    }

    /// Whether an ESC that ended a read waits for a timeout: start one, and
    /// call `flush_pending` when it fires without more input. (See
    /// `Parser::flush_due`.)
    pub(crate) fn escape_pending(&self) -> bool {
        self.parser.flush_due()
    }

    /// When the ESC waiting for a timeout is due to be the Escape key: the
    /// timeout after the read that left it. None if none waits. Each
    /// forwarder has its own, so one pane's reads don't put off another's.
    pub(crate) fn escape_deadline(&self) -> Option<Instant> {
        self.escape_since
            .map(|t| t + Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS)))
    }

    /// Notes, after a read, whether an ESC now waits and since when.
    fn note_escape(&mut self) {
        self.escape_since = if self.parser.flush_due() {
            Some(Instant::now())
        } else {
            None
        };
    }

    /// The timeout for a pending ESC: nothing followed it, so it is the Escape
    /// key. Sends it. Does nothing if no ESC is waiting.
    pub(crate) fn flush_pending(&mut self, nvim: &mut Nvim) -> Result<()> {
        let flushed = self.parser.flush_pending();
        self.escape_since = None;
        let Some(Event::Key(k)) = flushed else {
            return Ok(());
        };
        let mut keys = Vec::new();
        input::write_nvim(k, &mut keys);
        send_keys(nvim, &mut keys)?;
        nvim.flush()?;
        Ok(())
    }

    /// Whether the parser is between inputs, not partway through an escape
    /// sequence or character.
    pub(crate) fn at_boundary(&self) -> bool {
        self.parser.at_ground()
    }

    fn read(&mut self, nvim: &mut Nvim, bytes: &[u8], one_key: bool) -> Result<Fed> {
        // keys from one read go in one nvim_input
        let mut keys: Vec<u8> = Vec::with_capacity(KEYS_CAPACITY);
        let mut result = Fed {
            more: true,
            read: bytes.len(),
            stopped_after_key: false,
            sent_input: false,
        };
        self.parser.feed(bytes);
        while let Some(event) = self.parser.next() {
            match event {
                Event::Key(k) => {
                    if !one_key && self.ctrl_q_quits && is_quit(k) {
                        return Ok(Fed {
                            more: false,
                            read: bytes.len(),
                            stopped_after_key: false,
                            sent_input: result.sent_input,
                        });
                    }
                    // room for the longest key name: flush before the buffer
                    // can't hold it
                    if KEYS_CAPACITY - keys.len() < 32 {
                        result.sent_input |= send_keys(nvim, &mut keys)?;
                    }
                    input::write_nvim(k, &mut keys);
                    if one_key {
                        result = Fed {
                            more: true,
                            read: bytes.len() - self.parser.take_rest().len(),
                            stopped_after_key: true,
                            sent_input: result.sent_input,
                        };
                        break;
                    }
                }
                Event::PasteStart => self.start_paste(),
                Event::Paste(text) => {
                    // the LF of a CRLF cut between chunks
                    let text = match text {
                        [b'\n', rest @ ..] if self.paste_ended_in_cr => {
                            self.paste_ended_in_cr = false;
                            rest
                        }
                        _ => text,
                    };
                    if let Some(&last) = text.last() {
                        self.paste_ended_in_cr = last == b'\r';
                    }
                    if !text.is_empty() {
                        result.sent_input |= send_keys(nvim, &mut keys)?;
                        paste(nvim, text, self.paste_phase)?;
                        self.paste_phase = 2;
                    }
                }
                Event::PasteEnd if self.paste_phase == 2 => paste(nvim, b"", 3)?,
                Event::PasteEnd => {}
                Event::Focus(focused) => {
                    self.focused = Some(focused);
                    if self.send_focus {
                        nvim.request("nvim_ui_set_focus", 1);
                        msgpack::write_bool(nvim.writer(), focused);
                    }
                }
                Event::Mouse(m) => {
                    if let Some(mut args) = MouseArgs::from(m) {
                        // keys typed before the click go first
                        result.sent_input |= send_keys(nvim, &mut keys)?;
                        if let Some(to) = self.route(m) {
                            args.row = to.row;
                            args.col = to.col;
                            args.send(nvim, to.grid);
                        }
                    }
                }
                Event::Unknown(_) => {}
            }
        }
        self.note_escape();
        result.sent_input |= send_keys(nvim, &mut keys)?;
        nvim.flush()?;
        Ok(result)
    }
}

/// Sends buffered keys with `nvim_input`, then empties the buffer.
fn send_keys(nvim: &mut Nvim, keys: &mut Vec<u8>) -> Result<bool> {
    if keys.is_empty() {
        return Ok(false);
    }
    nvim.request("nvim_input", 1);
    msgpack::write_str(nvim.writer(), &keys[..]);
    keys.clear();
    Ok(true)
}

/// One piece of a streamed `nvim_paste`. Terminals send newlines as CR, and
/// `crlf` makes Neovim break lines at CR, LF and CRLF alike.
fn paste(nvim: &mut Nvim, text: &[u8], phase: i64) -> Result<()> {
    nvim.request("nvim_paste", 3);
    let len = u32::try_from(text.len()).map_err(|_| Error::TooLong)?;
    let w = nvim.writer();
    msgpack::write_str_header(w, len);
    w.extend_from_slice(text);
    msgpack::write_bool(w, true); // crlf
    msgpack::write_int(w, phase);
    Ok(())
}

/// `nvim_input_mouse`'s arguments for a terminal mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MouseArgs {
    button: &'static str,
    action: &'static str,
    mods: [u8; 8],
    mods_len: u8,
    row: u16,
    col: u16,
}

impl MouseArgs {
    /// None for events Neovim has no name for.
    fn from(m: input::Mouse) -> Option<MouseArgs> {
        let (button, action): (&'static str, &'static str) = match m.button {
            MouseButton::Left | MouseButton::Middle | MouseButton::Right => (
                m.button.tag_name(),
                match m.action {
                    MouseAction::Press => "press",
                    MouseAction::Drag => "drag",
                    MouseAction::Release => "release",
                    MouseAction::Motion => return None,
                },
            ),
            MouseButton::WheelUp => ("wheel", "up"),
            MouseButton::WheelDown => ("wheel", "down"),
            MouseButton::WheelLeft => ("wheel", "left"),
            MouseButton::WheelRight => ("wheel", "right"),
            MouseButton::None => {
                if m.action == MouseAction::Motion {
                    ("move", "")
                } else {
                    return None;
                }
            }
        };
        let mut a = MouseArgs {
            button,
            action,
            mods: [0; 8],
            mods_len: 0,
            row: m.row,
            col: m.col,
        };
        // as in key names: C-A-S-D-
        for (on, letter) in [
            (m.mods.ctrl, b'C'),
            (m.mods.alt, b'A'),
            (m.mods.shift, b'S'),
            (m.mods.super_, b'D'),
        ] {
            if !on {
                continue;
            }
            a.mods[a.mods_len as usize] = letter;
            a.mods[a.mods_len as usize + 1] = b'-';
            a.mods_len += 2;
        }
        Some(a)
    }

    fn send(&self, nvim: &mut Nvim, grid: u32) {
        nvim.request("nvim_input_mouse", 6);
        let w = nvim.writer();
        msgpack::write_str(w, self.button);
        msgpack::write_str(w, self.action);
        msgpack::write_str(w, &self.mods[..self.mods_len as usize]);
        msgpack::write_int(w, grid);
        msgpack::write_int(w, self.row);
        msgpack::write_int(w, self.col);
    }
}

fn is_quit(k: input::KeyEvent) -> bool {
    k.mods.ctrl && !k.mods.alt && k.key == input::Key::Codepoint('q' as u32)
}

/// Whether `k` is Ctrl-C, which interrupts what Neovim is doing.
pub(crate) fn is_interrupt(k: input::KeyEvent) -> bool {
    k.mods.ctrl && !k.mods.alt && !k.mods.shift && k.key == input::Key::Codepoint('c' as u32)
}

/// Sends Ctrl-C to Neovim and flushes, without the parser: for one read
/// whole that held nothing else.
pub(crate) fn interrupt(nvim: &mut Nvim) -> Result<()> {
    let mut keys = Vec::new();
    let ctrl = input::Mods {
        ctrl: true,
        ..input::Mods::default()
    };
    input::write_nvim(
        input::KeyEvent {
            key: input::Key::Codepoint('c' as u32),
            mods: ctrl,
        },
        &mut keys,
    );
    send_keys(nvim, &mut keys)?;
    nvim.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::nvim::framer::Framer;
    use crate::nvim::nvim::for_test_on;
    use crate::nvim::rpc;
    use crate::term::input::{Mods, Mouse};

    fn drain_requests(peer: &mut UnixStream) -> Vec<(String, Vec<u8>)> {
        let mut framer = Framer::default();
        let mut buf = [0u8; 4096];
        loop {
            match peer.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => framer.feed(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("read peer: {e}"),
            }
        }
        let mut out = Vec::new();
        while let Some(frame) = framer.next().unwrap() {
            let rpc::Message::Request {
                method, mut params, ..
            } = rpc::parse(frame).unwrap()
            else {
                panic!("expected rpc request");
            };
            let method = String::from_utf8(method.to_vec()).unwrap();
            let n = rpc::expect_array(&mut params).unwrap();
            let first = if n > 0 {
                rpc::expect_str(&mut params).unwrap().to_vec()
            } else {
                Vec::new()
            };
            out.push((method, first));
        }
        out
    }

    fn mouse(button: MouseButton, action: MouseAction, row: u16, col: u16) -> Mouse {
        Mouse {
            button,
            action,
            mods: Mods::default(),
            row,
            col,
        }
    }

    #[test]
    fn mouse_events_in_a_pane_layout_go_to_the_window_under_them_and_off_them_nowhere() {
        // two windows side by side under the tabline, a separator at column
        // 5, and the messages below: the left one's last row a statusline of
        // neopane's; the right one cut to 4 rows, its last its statusline,
        // its grid's row 7
        let mut f = Forwarder {
            grid: 2,
            tabline_rows: 1,
            ..Forwarder::default()
        };
        let left = Target {
            grid: 2,
            width: 5,
            height: 3,
            ..Target::default()
        };
        let right = Target {
            grid: 3,
            col: 6,
            width: 4,
            height: 3,
            ..Target::default()
        };
        let right_statusline = Target {
            row: 3,
            height: 1,
            grid_row: 7,
            ..right
        };
        f.set_windows([left, right, right_statusline]);
        f.set_targets(&[Target {
            grid: 9,
            row: 3,
            col: 7,
            width: 2,
            height: 1,
            ..Target::default()
        }]);
        let press = |f: &mut Forwarder, row, col| {
            let at = f.route(mouse(MouseButton::Left, MouseAction::Press, row, col));
            f.route(mouse(MouseButton::Left, MouseAction::Release, row, col));
            at.map(|r| (r.grid, r.row, r.col))
        };
        assert_eq!(Some((3, 1, 2)), press(&mut f, 2, 8));
        assert_eq!(Some((2, 0, 4)), press(&mut f, 1, 4));
        // the separator, the statusline neopane draws: no grid's
        assert_eq!(None, press(&mut f, 2, 5));
        assert_eq!(None, press(&mut f, 4, 1));
        assert_eq!(None, f.grab);
        // the statusline of the window cut short: its grid's last row
        assert_eq!(Some((3, 7, 3)), press(&mut f, 4, 9));
        // the messages, below them all: the current window's grid, as with one
        assert_eq!(Some((2, 4, 3)), press(&mut f, 5, 3));
        // a float over a window first, the tabline as ever
        assert_eq!(Some((9, 0, 1)), press(&mut f, 4, 8));
        assert_eq!(Some((1, 0, 5)), press(&mut f, 0, 5));
        // dragged across the separator: still the window pressed
        f.route(mouse(MouseButton::Left, MouseAction::Press, 1, 2));
        let drag = f.route(mouse(MouseButton::Left, MouseAction::Drag, 1, 7));
        assert_eq!(Some((2, 0, 7)), drag.map(|r| (r.grid, r.row, r.col)));
        f.route(mouse(MouseButton::Left, MouseAction::Release, 1, 7));
        assert_eq!(None, f.grab);
        // horizontal wheel scrolls route to the hit target without grabbing
        for button in [MouseButton::WheelLeft, MouseButton::WheelRight] {
            let wheel = f.route(mouse(button, MouseAction::Press, 1, 2));
            assert_eq!(Some((2, 0, 2)), wheel.map(|r| (r.grid, r.row, r.col)));
            assert_eq!(None, f.grab);
            let drag = f.route(mouse(MouseButton::Left, MouseAction::Drag, 1, 7));
            assert_eq!(Some((3, 0, 1)), drag.map(|r| (r.grid, r.row, r.col)));
            let rel = f.route(mouse(MouseButton::Left, MouseAction::Release, 0, 5));
            assert_eq!(Some((1, 0, 5)), rel.map(|r| (r.grid, r.row, r.col)));
        }
        // one window again: its grid takes them all
        f.set_windows([]);
        assert_eq!(Some((2, 1, 5)), press(&mut f, 2, 5));
    }

    #[test]
    fn each_forwarders_waiting_esc_has_its_own_deadline() {
        let Some(mut nvim) = crate::nvim::nvim::spawn_for_test() else {
            return;
        };
        let mut a = Forwarder::default();
        let mut b = Forwarder::default();
        assert_eq!(None, a.escape_deadline());
        // no key yet: the ESC waits
        assert!(!a.feed(&mut nvim, b"\x1b").unwrap().sent_input);
        let due = a.escape_deadline().expect("A's ESC waits");
        let timeout = Duration::from_millis(u64::from(input::ESCAPE_TIMEOUT_MS));
        assert!(due <= Instant::now() + timeout);
        // B keeps getting reads: A's deadline stays
        std::thread::sleep(Duration::from_millis(5));
        for _ in 0..3 {
            b.feed(&mut nvim, b"\x1b[<35;3;3M").unwrap();
            assert!(!b.feed(&mut nvim, b"\x1b[I").unwrap().sent_input);
        }
        assert_eq!(Some(due), a.escape_deadline());
        assert_eq!(None, b.escape_deadline());
        // the timeout: sent, and nothing waits
        a.flush_pending(&mut nvim).unwrap();
        assert_eq!(None, a.escape_deadline());
        // a read that leaves an ESC waiting sets a new deadline
        a.feed(&mut nvim, b"x\x1b").unwrap();
        assert!(a.escape_deadline().unwrap() > due);
        // and one that completes it clears it
        a.feed(&mut nvim, b"[A").unwrap();
        assert_eq!(None, a.escape_deadline());
    }

    #[test]
    fn discard_drops_pending_esc_and_keeps_focus_and_paste_state() {
        let (client, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut nvim = for_test_on(client);
        let mut f = Forwarder::default();

        // Discarding a bare ESC followed immediately by `j` (with no flush in
        // between) must send `j`, not `<M-j>`.
        f.discard(&mut nvim, b"\x1b").unwrap();
        assert!(!f.escape_pending());
        assert_eq!(None, f.escape_deadline());
        f.feed(&mut nvim, b"j").unwrap();
        assert_eq!(
            vec![("nvim_input".to_string(), b"j".to_vec())],
            drain_requests(&mut peer)
        );

        // Discarding a bare ESC followed by `flush_pending` sends nothing.
        f.discard(&mut nvim, b"\x1b").unwrap();
        assert!(!f.escape_pending());
        assert_eq!(None, f.escape_deadline());
        f.flush_pending(&mut nvim).unwrap();
        assert!(drain_requests(&mut peer).is_empty());

        // Focus reports are still tracked even when followed by a bare ESC.
        f.discard(&mut nvim, b"\x1b[I\x1b").unwrap();
        assert_eq!(Some(true), f.focused);
        assert!(!f.escape_pending());
        assert_eq!(None, f.escape_deadline());
        f.discard(&mut nvim, b"\x1b[O").unwrap();
        assert_eq!(Some(false), f.focused);
        assert!(drain_requests(&mut peer).is_empty());

        // An in-progress bracketed paste is still closed when its end marker is discarded.
        f.feed(&mut nvim, b"\x1b[200~hello").unwrap();
        assert_eq!(
            vec![("nvim_paste".to_string(), b"hello".to_vec())],
            drain_requests(&mut peer)
        );
        f.discard(&mut nvim, b"world\x1b[201~").unwrap();
        assert_eq!(
            vec![("nvim_paste".to_string(), Vec::new())],
            drain_requests(&mut peer)
        );
    }
}
