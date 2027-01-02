//! Terminal input: turns the bytes a terminal sends into events.
//!
//! Keys arrive in a few shapes:
//!
//!   a, é, 漢         the character itself (UTF-8, 1 to 4 bytes)
//!   Enter, Tab       single control bytes: 0x0d, 0x09
//!   Ctrl+A .. Ctrl+Z control bytes 0x01 .. 0x1a
//!   Escape           0x1b on its own
//!   Alt+x            0x1b then x
//!   Up, Ctrl+Right   CSI sequences: ESC [ params final, e.g. ESC [ 1 ; 5 C
//!   Delete, F5       CSI ... ~ : ESC [ 3 ~, ESC [ 1 5 ~
//!   F1 (some terms)  SS3 sequences: ESC O P
//!
//! That "legacy" encoding loses information: Ctrl+I and Tab are the same byte,
//! and a lone ESC could be the Escape key or the start of a sequence. The
//! kitty keyboard protocol fixes this. Write `kitty_push_literal!()` to turn it on and
//! `kitty_pop_literal!()` to turn it off. While it's on, any key the legacy encoding
//! would garble arrives as a "CSI u" sequence instead:
//!
//!   ESC [ code : shifted ; mods : event u
//!
//!   Escape           ESC [ 27 u
//!   Ctrl+I           ESC [ 105 ; 5 u        (Tab is still 0x09)
//!   Alt+Shift+1      ESC [ 49 : 33 ; 4 u    (33 is '!')
//!
//! Plain typing, arrows and F-keys keep their legacy forms, so the parser
//! handles both. Spec: https://sw.kovidgoyal.net/kitty/keyboard-protocol/
//!
//! A read can end anywhere, even right after an ESC. That ESC stays pending
//! into the next read. Inside a paste it always does; with the kitty flags on
//! it does too, as the Escape key is never a bare ESC
//! then. Without them it waits for a timeout the caller owns: `flush_due` says
//! when to start one, and `flush_pending` turns the ESC into the Escape key.
//! The parser finds out for itself that the kitty flags are on: the terminal's
//! answer to `kitty_query_literal!()` (`ESC [ ? flags u`) is read and not passed on.
//!
//! The parser is a small state machine fed one byte at a time, in the style of
//! Ghostty's VT parser (which follows vt100.net/emu/dec_ansi_parser). Its state
//! survives between reads, so a sequence split across two reads just carries
//! on where it left off.
//!
//! Usage:
//!
//! ```text
//! let mut parser = Parser::default();
//! parser.feed(bytes_from_read);
//! while let Some(event) = parser.next() { ... }
//! ```
//!
//! `Event::Paste` and `Event::Unknown` borrow from the parser (the borrow
//! checker enforces "only valid until the next `next` or `feed`"),
//! so `feed` copies the bytes into the parser's own buffer, and `take_rest`
//! returns an owned `Vec`.

use std::fmt;

/// Kitty keyboard push sequence as a literal, so `concat!` can use it (it can't take consts).
macro_rules! kitty_push_literal {
    () => {
        "\x1b[>5u"
    };
}
/// Kitty keyboard pop sequence as a literal, so `concat!` can use it.
macro_rules! kitty_pop_literal {
    () => {
        "\x1b[<u"
    };
}
/// Kitty keyboard query sequence as a literal, so `concat!` can use it.
macro_rules! kitty_query_literal {
    () => {
        "\x1b[?u"
    };
}
pub(crate) use kitty_pop_literal;
pub(crate) use kitty_push_literal;
pub(crate) use kitty_query_literal;

/// How long, in milliseconds, an ESC that ends a read waits for the rest of
/// its sequence before it is the Escape key, without kitty flags on. Matches
/// Neovim's default `ttimeoutlen`.
pub(crate) const ESCAPE_TIMEOUT_MS: u32 = 50;

/// Modifier keys held with a key or mouse event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub super_: bool,
}

impl Mods {
    /// From the modifier parameter in sequences like `ESC [ 1 ; 5 C`. The
    /// value minus one is a set of bits: 1 shift, 2 alt, 4 ctrl, 8 super.
    /// Higher bits (hyper, meta, caps lock, num lock) are ignored.
    pub(crate) fn from_param(param: u32) -> Mods {
        if param <= 1 {
            return Mods::default();
        }
        let bits = param - 1;
        Mods {
            shift: bits & 1 != 0,
            alt: bits & 2 != 0,
            ctrl: bits & 4 != 0,
            super_: bits & 8 != 0,
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        !self.shift && !self.alt && !self.ctrl && !self.super_
    }
}

/// Keys that aren't characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Named {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

/// Which key: a character, or a named key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    /// A character, as a Unicode codepoint (a `u32`, since a terminal can send
    /// a surrogate, which `char` can't hold). Ctrl+A is
    /// `'a'` with `ctrl` set.
    Codepoint(u32),
    Named(Named),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyEvent {
    pub key: Key,
    pub mods: Mods,
}

/// Which mouse button an event is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseButton {
    Left,
    Middle,
    Right,
    None,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

impl MouseButton {
    /// The variant's name, as logged.
    pub(crate) fn tag_name(self) -> &'static str {
        match self {
            MouseButton::Left => "left",
            MouseButton::Middle => "middle",
            MouseButton::Right => "right",
            MouseButton::None => "none",
            MouseButton::WheelUp => "wheel_up",
            MouseButton::WheelDown => "wheel_down",
            MouseButton::WheelLeft => "wheel_left",
            MouseButton::WheelRight => "wheel_right",
        }
    }
}

/// What a mouse event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseAction {
    Press,
    Release,
    Drag,
    Motion,
}

impl MouseAction {
    /// The variant's name, as logged.
    pub(crate) fn tag_name(self) -> &'static str {
        match self {
            MouseAction::Press => "press",
            MouseAction::Release => "release",
            MouseAction::Drag => "drag",
            MouseAction::Motion => "motion",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mouse {
    pub button: MouseButton,
    pub action: MouseAction,
    pub mods: Mods,
    /// The cell under the pointer, counting from 0.
    pub row: u16,
    pub col: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Event<'a> {
    Key(KeyEvent),
    /// Bracketed paste: `PasteStart`, then the text in one or more `Paste`
    /// chunks, then `PasteEnd`. Pasted text never turns into key events.
    PasteStart,
    /// Pasted text. Points into the bytes given to `feed` (or the parser's
    /// own memory), so it is only valid until the next `next` or `feed`.
    Paste(&'a [u8]),
    PasteEnd,
    /// The terminal gained (`true`) or lost (`false`) focus.
    Focus(bool),
    Mouse(Mouse),
    /// A sequence the parser doesn't know, as raw bytes. Valid until the next
    /// `next` or `feed`.
    Unknown(&'a [u8]),
}

/// Writes `bytes` with printable ASCII as is and the rest as lowercase
/// `\xNN`.
fn write_hex_escape(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    for &c in bytes {
        if (0x20..=0x7e).contains(&c) {
            write!(f, "{}", c as char)?;
        } else {
            write!(f, "\\x{c:02x}")?;
        }
    }
    Ok(())
}

/// For printing with `{}`, e.g. in `debug-keys`.
impl fmt::Display for Event<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Key(k) => {
                f.write_str("key ")?;
                let mut buf = Vec::new();
                write_nvim(*k, &mut buf);
                f.write_str(&String::from_utf8_lossy(&buf))
            }
            Event::PasteStart => f.write_str("paste start"),
            Event::Paste(text) => {
                f.write_str("paste \"")?;
                write_hex_escape(f, text)?;
                f.write_str("\"")
            }
            Event::PasteEnd => f.write_str("paste end"),
            Event::Focus(in_) => f.write_str(if *in_ { "focus in" } else { "focus out" }),
            Event::Mouse(m) => {
                write!(
                    f,
                    "mouse {} {} row={} col={}",
                    m.button.tag_name(),
                    m.action.tag_name(),
                    m.row,
                    m.col
                )?;
                if !m.mods.is_empty() {
                    let mut buf = Vec::new();
                    write_mods(m.mods, &mut buf);
                    f.write_str(&String::from_utf8_lossy(&buf))?;
                }
                Ok(())
            }
            Event::Unknown(bytes) => {
                f.write_str("unknown \"")?;
                write_hex_escape(f, bytes)?;
                f.write_str("\"")
            }
        }
    }
}

/// True if `bytes` hold nothing but focus reports (`CSI I`, `CSI O`).
pub(crate) fn only_focus_reports(bytes: &[u8]) -> bool {
    let mut rest = bytes;
    while !rest.is_empty() {
        if !rest.starts_with(b"\x1b[I") && !rest.starts_with(b"\x1b[O") {
            return false;
        }
        rest = &rest[3..];
    }
    true
}

/// Writes a key in Neovim's key notation, the form `nvim_input` takes:
/// `a`, `<lt>`, `<CR>`, `<C-Right>`, `<M-x>`, `<C-Space>`.
pub(crate) fn write_nvim(event: KeyEvent, w: &mut Vec<u8>) {
    // Keys that need a name inside <...>.
    let name: Option<&str> = match event.key {
        Key::Named(n) => Some(nvim_name(n)),
        Key::Codepoint(cp) => match cp {
            // a bare < would start a key name
            0x3c => Some("lt"),
            0x20 => {
                if event.mods.is_empty() {
                    None
                } else {
                    Some("Space")
                }
            }
            _ => None,
        },
    };
    let bracket = name.is_some() || !event.mods.is_empty();
    if bracket {
        w.push(b'<');
    }
    if event.mods.ctrl {
        w.extend_from_slice(b"C-");
    }
    if event.mods.alt {
        w.extend_from_slice(b"M-");
    }
    if event.mods.shift {
        w.extend_from_slice(b"S-");
    }
    if event.mods.super_ {
        w.extend_from_slice(b"D-");
    }
    if let Some(n) = name {
        w.extend_from_slice(n.as_bytes());
    } else {
        let Key::Codepoint(cp) = event.key else {
            unreachable!("named keys always have a name")
        };
        // Not encodable (a lone surrogate): send U+FFFD instead.
        let c = char::from_u32(cp).unwrap_or('\u{fffd}');
        let mut buf = [0u8; 4];
        w.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    }
    if bracket {
        w.push(b'>');
    }
}

fn nvim_name(n: Named) -> &'static str {
    match n {
        Named::Enter => "CR",
        Named::Tab => "Tab",
        Named::Backspace => "BS",
        Named::Escape => "Esc",
        Named::Up => "Up",
        Named::Down => "Down",
        Named::Left => "Left",
        Named::Right => "Right",
        Named::Home => "Home",
        Named::End => "End",
        Named::Insert => "Insert",
        Named::Delete => "Del",
        Named::PageUp => "PageUp",
        Named::PageDown => "PageDown",
        Named::F1 => "F1",
        Named::F2 => "F2",
        Named::F3 => "F3",
        Named::F4 => "F4",
        Named::F5 => "F5",
        Named::F6 => "F6",
        Named::F7 => "F7",
        Named::F8 => "F8",
        Named::F9 => "F9",
        Named::F10 => "F10",
        Named::F11 => "F11",
        Named::F12 => "F12",
    }
}

fn write_mods(m: Mods, w: &mut Vec<u8>) {
    w.extend_from_slice(b" (");
    let mut first = true;
    for (set, field) in [
        (m.ctrl, "ctrl"),
        (m.alt, "alt"),
        (m.shift, "shift"),
        (m.super_, "super"),
    ] {
        if set {
            if !first {
                w.push(b'+');
            }
            w.extend_from_slice(field.as_bytes());
            first = false;
        }
    }
    w.push(b')');
}

const MAX_PARAMS: usize = 16;
const MAX_SEQUENCE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Between keys.
    Ground,
    /// Partway through a multi-byte UTF-8 character.
    Utf8,
    /// Just read ESC.
    Escape,
    /// Inside ESC [ ... (a CSI sequence), reading parameters.
    Csi,
    /// Just read ESC O (an SS3 sequence); the next byte finishes it.
    Ss3,
    /// Inside ESC ] ... (an OSC string): terminal replies, not keys.
    Osc,
    /// Read ESC inside an OSC string: `\` ends it.
    OscEscape,
    /// Inside ESC P ... (a DCS string): terminal replies, discarded.
    Dcs,
    /// Read ESC inside a DCS string: `\` ends it.
    DcsEscape,
}

/// An event before its byte slices are resolved. The state machine can't
/// return `Event<'_>` borrowed from `&mut self` out of a loop (the borrow
/// would outlive the loop's later uses of `self`), so slices are named by
/// where they live and turned into slices in `Parser::resolve`.
#[derive(Debug, Clone, Copy)]
enum Raw {
    /// An event with no slice borrowed from the parser.
    Event(Event<'static>),
    /// `Paste` of `input[start..end]`.
    PasteInput(usize, usize),
    /// `Paste` of the escape sequence read so far.
    PasteSequence,
    /// `Unknown` with the escape sequence read so far.
    UnknownSequence,
}

// Clone: `Forwarder::takes_focus` reads from a copy.
#[derive(Clone)]
pub(crate) struct Parser {
    state: State,

    /// The bytes from the last `feed`, and how far through them we are.
    input: Vec<u8>,
    pos: usize,

    /// The escape sequence being read, for `Unknown` events and pastes.
    sequence: [u8; MAX_SEQUENCE],
    sequence_len: usize,

    /// CSI parameters, in order. `ESC [ 1 ; 5 C` has the values 1 and 5.
    /// Parameters can have sub-parameters after a `:`, as in kitty's
    /// `ESC [ 49 : 33 ; 4 u`: those are stored in the same list, with their
    /// bit set in `is_sub`. So that one is 49, 33 (sub), 4. Use `field` to
    /// read them.
    params: [u32; MAX_PARAMS],
    is_sub: u16,
    param_count: usize,
    /// The value being read, whether it has any digits yet, and whether a
    /// `:` came before it.
    current: u32,
    has_current: bool,
    current_is_sub: bool,
    /// A marker right after `ESC [`, such as `<` for SGR mouse reports.
    marker: u8,

    /// A UTF-8 character being collected, how many bytes it still needs, and
    /// the valid inclusive range for the next continuation byte.
    codepoint: u32,
    utf8_left: u8,
    utf8_min: u8,
    utf8_max: u8,

    /// A lone ESC was followed by a key: that key gets Alt.
    alt: bool,
    /// Inside a bracketed paste.
    in_paste: bool,
    /// The kitty keyboard flags are on: the Escape key is `CSI 27 u`, so a
    /// bare ESC at the end of a read is never the Escape key.
    kitty: bool,
}

impl Default for Parser {
    fn default() -> Parser {
        Parser {
            state: State::Ground,
            input: Vec::new(),
            pos: 0,
            sequence: [0; MAX_SEQUENCE],
            sequence_len: 0,
            params: [0; MAX_PARAMS],
            is_sub: 0,
            param_count: 0,
            current: 0,
            has_current: false,
            current_is_sub: false,
            marker: 0,
            codepoint: 0,
            utf8_left: 0,
            utf8_min: 0x80,
            utf8_max: 0xbf,
            alt: false,
            in_paste: false,
            kitty: false,
        }
    }
}

fn key_raw(key: Key, mods: Mods) -> Raw {
    Raw::Event(Event::Key(KeyEvent { key, mods }))
}

impl Parser {
    /// Give the parser the bytes from one read. Call `next` until it returns
    /// `None` before feeding more.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        debug_assert!(self.pos >= self.input.len());
        self.input.clear();
        self.input.extend_from_slice(bytes);
        self.pos = 0;
    }

    /// Gives up the fed bytes not read yet and returns them, so the caller
    /// can feed them again later. Call between events. If the event ended at
    /// an ESC that starts the next one, that ESC is given back too.
    pub(crate) fn take_rest(&mut self) -> Vec<u8> {
        // Only an ESC read from this input: one left pending by an earlier
        // read has nothing here to give back.
        if self.state == State::Escape && self.pos > 0 && self.input[self.pos - 1] == 0x1b {
            self.state = State::Ground;
            self.pos -= 1;
        }
        let rest = self.input[self.pos..].to_vec();
        self.input.clear();
        self.pos = 0;
        rest
    }

    /// Whether a read ended right after an ESC that is waiting for the next
    /// read, and `flush_pending` would turn it into the Escape key: the caller
    /// should start a short timer and call `flush_pending` when it fires, if
    /// no input came first. False inside a paste and with kitty flags on,
    /// where the ESC waits for more input however long it takes.
    pub(crate) fn flush_due(&self) -> bool {
        self.state == State::Escape && !self.in_paste && !self.kitty
    }

    /// The timeout for a pending ESC: no more input came, so it was the Escape
    /// key. Call once `next` has returned `None`. Does nothing, and returns
    /// `None`, when `flush_due` is false.
    pub(crate) fn flush_pending(&mut self) -> Option<Event<'_>> {
        if !self.flush_due() {
            return None;
        }
        self.state = State::Ground;
        let raw = self.key_event(Key::Named(Named::Escape), Mods::default());
        Some(self.resolve(raw))
    }

    /// Whether the parser is between inputs: not partway through an escape
    /// sequence or character.
    pub(crate) fn at_ground(&self) -> bool {
        self.state == State::Ground
    }

    /// The next event from the fed bytes, or `None` when they are used up.
    // Not an `Iterator`: the events borrow from the parser.
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn next(&mut self) -> Option<Event<'_>> {
        let raw = self.next_raw()?;
        Some(self.resolve(raw))
    }

    /// Turns a `Raw` into the event it stands for.
    fn resolve(&self, raw: Raw) -> Event<'_> {
        match raw {
            Raw::Event(event) => event,
            Raw::PasteInput(start, end) => Event::Paste(&self.input[start..end]),
            Raw::PasteSequence => Event::Paste(&self.sequence[..self.sequence_len]),
            Raw::UnknownSequence => Event::Unknown(&self.sequence[..self.sequence_len]),
        }
    }

    fn next_raw(&mut self) -> Option<Raw> {
        while self.pos < self.input.len() {
            // Inside a paste, plain bytes pass through in runs; only ESC
            // (which might start the end-of-paste marker) needs a closer look.
            if self.in_paste && self.state == State::Ground {
                let rest = &self.input[self.pos..];
                let run = rest.iter().position(|&b| b == 0x1b).unwrap_or(rest.len());
                if run > 0 {
                    let start = self.pos;
                    self.pos += run;
                    return Some(Raw::PasteInput(start, start + run));
                }
            }
            let byte = self.input[self.pos];
            self.pos += 1;
            if let Some(event) = self.step(byte) {
                return Some(event);
            }
        }
        // A read that ends right after an ESC leaves it pending: the rest of
        // the sequence may be in the next read. If nothing comes, the caller
        // times out with `flush_pending`.
        None
    }

    /// Advance the state machine by one byte; returns an event if one
    /// finished.
    fn step(&mut self, byte: u8) -> Option<Raw> {
        match self.state {
            State::Ground => self.ground(byte),
            State::Utf8 => {
                if !(self.utf8_min..=self.utf8_max).contains(&byte) {
                    // Not a valid continuation byte: the character was cut
                    // short or ill-formed. Report that, then read this byte
                    // again from `ground` (RFC 3629 maximal subpart).
                    self.state = State::Ground;
                    self.pos -= 1;
                    return Some(self.key_event(Key::Codepoint(0xfffd), Mods::default()));
                }
                self.utf8_min = 0x80;
                self.utf8_max = 0xbf;
                self.codepoint = (self.codepoint << 6) | u32::from(byte & 0x3f);
                self.utf8_left -= 1;
                if self.utf8_left > 0 {
                    return None;
                }
                self.state = State::Ground;
                Some(self.key_event(Key::Codepoint(self.codepoint), Mods::default()))
            }
            State::Escape => {
                match byte {
                    b'[' => {
                        self.record(byte);
                        self.state = State::Csi;
                        self.param_count = 0;
                        self.is_sub = 0;
                        self.current = 0;
                        self.has_current = false;
                        self.current_is_sub = false;
                        self.marker = 0;
                    }
                    b'O' => {
                        self.record(byte);
                        self.state = State::Ss3;
                    }
                    b']' => {
                        self.record(byte);
                        self.state = State::Osc;
                    }
                    b'P' if !self.in_paste => {
                        self.state = State::Dcs;
                    }
                    0x1b => {
                        // Two ESCs: the first was the Escape key; the second
                        // starts something new.
                        self.start_sequence();
                        if self.in_paste {
                            return Some(Raw::Event(Event::Paste(b"\x1b")));
                        }
                        return Some(self.key_event(Key::Named(Named::Escape), Mods::default()));
                    }
                    _ => {
                        // ESC followed by a key is Alt + that key. Read the
                        // key again from `ground`, with Alt pending.
                        self.state = State::Ground;
                        self.pos -= 1;
                        if self.in_paste {
                            return Some(Raw::Event(Event::Paste(b"\x1b")));
                        }
                        self.alt = true;
                    }
                }
                None
            }
            State::Csi => {
                self.record(byte);
                match byte {
                    b'0'..=b'9' => {
                        // Saturating maths: a silly long number can't overflow.
                        self.current = self
                            .current
                            .saturating_mul(10)
                            .saturating_add(u32::from(byte - b'0'));
                        self.has_current = true;
                    }
                    b':' => {
                        self.push_param();
                        self.current_is_sub = true;
                    }
                    b';' => {
                        self.push_param();
                        self.current_is_sub = false;
                    }
                    // A marker straight after `ESC [`, like the `<` of mouse
                    // reports or the `?` of terminal replies.
                    b'<' | b'=' | b'>' | b'?' => {
                        if self.sequence_len == 3 {
                            self.marker = byte;
                        }
                    }
                    // Intermediate bytes: none of the keys we handle use them.
                    0x20..=0x2f => {}
                    // The final byte ends the sequence and says what it is.
                    0x40..=0x7e => {
                        if self.has_current || self.param_count > 0 {
                            self.push_param();
                        }
                        self.state = State::Ground;
                        return self.dispatch_csi(byte);
                    }
                    // A new ESC means this sequence was broken; start again.
                    0x1b => self.start_sequence(),
                    _ => {} // other control bytes are ignored
                }
                None
            }
            State::Ss3 => {
                self.record(byte);
                self.state = State::Ground;
                if self.in_paste {
                    return Some(Raw::PasteSequence);
                }
                let named = match byte {
                    b'A' => Some(Named::Up),
                    b'B' => Some(Named::Down),
                    b'C' => Some(Named::Right),
                    b'D' => Some(Named::Left),
                    b'H' => Some(Named::Home),
                    b'F' => Some(Named::End),
                    b'P' => Some(Named::F1),
                    b'Q' => Some(Named::F2),
                    b'R' => Some(Named::F3),
                    b'S' => Some(Named::F4),
                    _ => None,
                };
                if let Some(n) = named {
                    return Some(self.key_event(Key::Named(n), Mods::default()));
                }
                Some(Raw::UnknownSequence)
            }
            State::Osc => {
                self.record(byte);
                match byte {
                    0x07 => return Some(self.end_osc()), // BEL ends it
                    0x1b => self.state = State::OscEscape,
                    _ => {}
                }
                None
            }
            State::OscEscape => {
                self.record(byte);
                if byte == b'\\' {
                    return Some(self.end_osc()); // ESC \ ends it
                }
                self.state = State::Osc;
                None
            }
            State::Dcs => {
                match byte {
                    0x1b => self.state = State::DcsEscape,
                    0x18 | 0x1a => self.state = State::Ground,
                    _ => {}
                }
                None
            }
            State::DcsEscape => {
                match byte {
                    // Silently discard DCS replies: emitting `Event::Unknown`
                    // would trigger focus-theft via `Forwarder::taking()`.
                    b'\\' => self.state = State::Ground,
                    0x1b => {}
                    0x18 | 0x1a => self.state = State::Ground,
                    _ => {
                        self.start_sequence();
                        self.pos -= 1;
                    }
                }
                None
            }
        }
    }

    fn ground(&mut self, byte: u8) -> Option<Raw> {
        let none = Mods::default();
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        match byte {
            0x1b => {
                self.start_sequence();
                None
            }
            0x0d => Some(self.key_event(Key::Named(Named::Enter), none)),
            0x09 => Some(self.key_event(Key::Named(Named::Tab), none)),
            0x7f => Some(self.key_event(Key::Named(Named::Backspace), none)),
            0x00 => Some(self.key_event(Key::Codepoint(u32::from(b' ')), ctrl)),
            // Ctrl+A .. Ctrl+Z (Tab and Enter, 0x09 and 0x0d, are above).
            0x01..=0x08 | 0x0a..=0x0c | 0x0e..=0x1a => {
                Some(self.key_event(Key::Codepoint(u32::from(b'a' + byte - 1)), ctrl))
            }
            // Ctrl+\ ] ^ _
            0x1c..=0x1f => Some(self.key_event(
                Key::Codepoint(u32::from(b"\\]^_"[usize::from(byte - 0x1c)])),
                ctrl,
            )),
            0x20..=0x7e => Some(self.key_event(Key::Codepoint(u32::from(byte)), none)),
            // Valid multi-byte UTF-8 lead bytes (RFC 3629) and their 2nd-byte bounds.
            0xc2..=0xdf => {
                self.codepoint = u32::from(byte & 0x1f);
                self.utf8_left = 1;
                self.utf8_min = 0x80;
                self.utf8_max = 0xbf;
                self.state = State::Utf8;
                None
            }
            0xe0..=0xef => {
                self.codepoint = u32::from(byte & 0x0f);
                self.utf8_left = 2;
                (self.utf8_min, self.utf8_max) = match byte {
                    0xe0 => (0xa0, 0xbf),
                    0xed => (0x80, 0x9f),
                    _ => (0x80, 0xbf),
                };
                self.state = State::Utf8;
                None
            }
            0xf0..=0xf4 => {
                self.codepoint = u32::from(byte & 0x07);
                self.utf8_left = 3;
                (self.utf8_min, self.utf8_max) = match byte {
                    0xf0 => (0x90, 0xbf),
                    0xf4 => (0x80, 0x8f),
                    _ => (0x80, 0xbf),
                };
                self.state = State::Utf8;
                None
            }
            // Stray continuation bytes, overlong leads (0xc0..=0xc1), and 0xf5..=0xff.
            0x80..=0xc1 | 0xf5..=0xff => Some(self.key_event(Key::Codepoint(0xfffd), none)),
        }
    }

    fn dispatch_csi(&mut self, final_: u8) -> Option<Raw> {
        // Inside a paste, only the end-of-paste marker means anything; any
        // other sequence is part of the pasted text.
        if self.in_paste {
            if self.marker == 0 && final_ == b'~' && self.param(0, 0) == 201 {
                self.in_paste = false;
                return Some(Raw::Event(Event::PasteEnd));
            }
            return Some(Raw::PasteSequence);
        }

        if self.marker == b'<' && (final_ == b'M' || final_ == b'm') {
            return self.mouse(final_ == b'm');
        }
        // The answer to `kitty_query_literal!()`. Bit 1 of its flags is "disambiguate",
        // which makes Escape a CSI sequence. A reply without it (`0`) is from
        // something that knows the query but didn't take the push, such as tmux.
        if self.marker == b'?' && final_ == b'u' {
            self.kitty = self.param(0, 0) & 1 != 0;
            return None;
        }
        if self.marker != 0 {
            return Some(Raw::UnknownSequence);
        }

        let mods = Mods::from_param(self.param(1, 1));
        let named = match final_ {
            b'A' => Some(Named::Up),
            b'B' => Some(Named::Down),
            b'C' => Some(Named::Right),
            b'D' => Some(Named::Left),
            b'H' => Some(Named::Home),
            b'F' => Some(Named::End),
            b'P' => Some(Named::F1),
            b'Q' => Some(Named::F2),
            b'R' => Some(Named::F3),
            b'S' => Some(Named::F4),
            b'~' => match self.param(0, 0) {
                1 | 7 => Some(Named::Home),
                2 => Some(Named::Insert),
                3 => Some(Named::Delete),
                4 | 8 => Some(Named::End),
                5 => Some(Named::PageUp),
                6 => Some(Named::PageDown),
                11 => Some(Named::F1),
                12 => Some(Named::F2),
                13 => Some(Named::F3),
                14 => Some(Named::F4),
                15 => Some(Named::F5),
                17 => Some(Named::F6),
                18 => Some(Named::F7),
                19 => Some(Named::F8),
                20 => Some(Named::F9),
                21 => Some(Named::F10),
                23 => Some(Named::F11),
                24 => Some(Named::F12),
                200 => {
                    self.in_paste = true;
                    return Some(Raw::Event(Event::PasteStart));
                }
                _ => None,
            },
            b'Z' => {
                if self.field(1, 1, 1) == 3 {
                    return None;
                }
                return Some(self.key_event(
                    Key::Named(Named::Tab),
                    Mods {
                        shift: true,
                        ..Mods::default()
                    },
                ));
            }
            b'I' => return Some(Raw::Event(Event::Focus(true))),
            b'O' => return Some(Raw::Event(Event::Focus(false))),
            b'u' => return self.csi_u(),
            _ => None,
        };
        if let Some(n) = named {
            if self.field(1, 1, 1) == 3 {
                return None;
            }
            return Some(self.key_event(Key::Named(n), mods));
        }
        Some(Raw::UnknownSequence)
    }

    /// A kitty keyboard protocol key: `ESC [ code : shifted ; mods : event u`.
    /// `code` is the key without Shift (`a`, `1`); `shifted` is what Shift
    /// makes it (`A`, `!`), sent only when Shift is held.
    fn csi_u(&mut self) -> Option<Raw> {
        let code = self.field(0, 0, 0);
        let shifted = self.field(0, 1, 0);
        let mut mods = Mods::from_param(self.field(1, 0, 1));

        // Event type: 1 press, 2 repeat, 3 release. We only ask for presses,
        // but drop a release if one turns up rather than act on it twice.
        if self.field(1, 1, 1) == 3 {
            return None;
        }

        if let Some(key) = kitty_key(code) {
            return Some(self.key_event(key, mods));
        }
        // Other codes in Unicode's private use area are keys we don't
        // handle: F13 and up, media keys, the modifier keys themselves.
        if (0xe000..=0xf8ff).contains(&code) {
            return Some(Raw::UnknownSequence);
        }
        if code > 0x10ffff {
            return Some(Raw::UnknownSequence);
        }

        // Shift+key without Ctrl or Super is just the shifted character:
        // Alt+Shift+1 is `<M-!>`, as Neovim expects. With Ctrl, keep the
        // base key and Shift, so Ctrl+Shift+A stays `<C-S-a>` and doesn't
        // collapse into Ctrl+A.
        let mut cp = code;
        if mods.shift && !mods.ctrl && !mods.super_ && shifted != 0 && shifted <= 0x10ffff {
            cp = shifted;
            mods.shift = false;
        }
        Some(self.key_event(Key::Codepoint(cp), mods))
    }

    /// SGR mouse report: `ESC [ < button ; col ; row M` (press) or `m`
    /// (release). Columns and rows count from 1.
    ///
    /// None for buttons 8 to 11 (back and forward, bit 128): Neovim has no
    /// use for them here, and they mustn't pass for left, middle or right.
    fn mouse(&self, release: bool) -> Option<Raw> {
        let cb = self.param(0, 0);
        if cb & 128 != 0 {
            return None;
        }
        let col = (self.param(1, 1) - 1).min(u32::from(u16::MAX)) as u16;
        let row = (self.param(2, 1) - 1).min(u32::from(u16::MAX)) as u16;
        // Bits 4, 8 and 16 of the button number are the modifiers.
        let mods = Mods {
            shift: cb & 4 != 0,
            alt: cb & 8 != 0,
            ctrl: cb & 16 != 0,
            super_: false,
        };
        let low = (cb & 3) as usize;
        // Bit 64: a wheel, not a button.
        if cb & 64 != 0 {
            let wheels = [
                MouseButton::WheelUp,
                MouseButton::WheelDown,
                MouseButton::WheelLeft,
                MouseButton::WheelRight,
            ];
            return Some(Raw::Event(Event::Mouse(Mouse {
                button: wheels[low],
                action: MouseAction::Press,
                mods,
                row,
                col,
            })));
        }
        let buttons = [
            MouseButton::Left,
            MouseButton::Middle,
            MouseButton::Right,
            MouseButton::None,
        ];
        let button = buttons[low];
        // Bit 32: the pointer moved (with a button held, that's a drag).
        let action = if release {
            MouseAction::Release
        } else if cb & 32 != 0 {
            if button == MouseButton::None {
                MouseAction::Motion
            } else {
                MouseAction::Drag
            }
        } else {
            MouseAction::Press
        };
        Some(Raw::Event(Event::Mouse(Mouse {
            button,
            action,
            mods,
            row,
            col,
        })))
    }

    fn end_osc(&mut self) -> Raw {
        self.state = State::Ground;
        if self.in_paste {
            return Raw::PasteSequence;
        }
        Raw::UnknownSequence
    }

    /// CSI parameter `i` (ignoring sub-parameters), or `default` when it is
    /// missing or 0.
    fn param(&self, i: usize, default: u32) -> u32 {
        self.field(i, 0, default)
    }

    fn is_sub_set(&self, i: usize) -> bool {
        self.is_sub & (1 << i) != 0
    }

    /// Sub-parameter `sub` of parameter `group`, or `default` when it is
    /// missing or 0. In `ESC [ 49 : 33 ; 4 u`, field(0, 0) is 49,
    /// field(0, 1) is 33 and field(1, 0) is 4.
    fn field(&self, group: usize, sub: usize, default: u32) -> u32 {
        // Find where the group starts: every value that isn't a
        // sub-parameter starts a new group.
        let mut g = 0;
        let mut start = 0;
        let mut found = false;
        while start < self.param_count {
            if start > 0 && !self.is_sub_set(start) {
                g += 1;
            }
            if g == group {
                found = true;
                break;
            }
            start += 1;
        }
        if !found {
            return default;
        }

        // Each value up to the one we want must belong to this group.
        let i = start + sub;
        if i >= self.param_count {
            return default;
        }
        for j in start + 1..i + 1 {
            if !self.is_sub_set(j) {
                return default;
            }
        }
        if self.params[i] == 0 {
            default
        } else {
            self.params[i]
        }
    }

    fn push_param(&mut self) {
        if self.param_count < MAX_PARAMS {
            self.params[self.param_count] = self.current;
            if self.current_is_sub {
                self.is_sub |= 1 << self.param_count;
            } else {
                self.is_sub &= !(1 << self.param_count);
            }
            self.param_count += 1;
        }
        self.current = 0;
        self.has_current = false;
    }

    /// A new escape sequence starts with this ESC.
    fn start_sequence(&mut self) {
        self.state = State::Escape;
        self.sequence[0] = 0x1b;
        self.sequence_len = 1;
    }

    /// Keep a sequence byte, for `Unknown` events. Very long sequences are
    /// cut short; they are never keys.
    fn record(&mut self, byte: u8) {
        if self.sequence_len < MAX_SEQUENCE {
            self.sequence[self.sequence_len] = byte;
            self.sequence_len += 1;
        }
    }

    /// A key event, with Alt added if a lone ESC came just before.
    fn key_event(&mut self, key: Key, mods: Mods) -> Raw {
        let mut m = mods;
        if self.alt {
            m.alt = true;
            self.alt = false;
        }
        key_raw(key, m)
    }
}

/// Kitty key codes that aren't plain characters. Codes from 57344 up
/// are in Unicode's private use area; the keypad ones become the
/// character or key they type.
fn kitty_key(code: u32) -> Option<Key> {
    Some(match code {
        13 | 57414 => Key::Named(Named::Enter),
        9 => Key::Named(Named::Tab),
        27 => Key::Named(Named::Escape),
        127 => Key::Named(Named::Backspace),
        57399..=57408 => Key::Codepoint(u32::from(b'0') + (code - 57399)), // keypad 0-9
        57409 => Key::Codepoint(u32::from(b'.')),
        57410 => Key::Codepoint(u32::from(b'/')),
        57411 => Key::Codepoint(u32::from(b'*')),
        57412 => Key::Codepoint(u32::from(b'-')),
        57413 => Key::Codepoint(u32::from(b'+')),
        57415 => Key::Codepoint(u32::from(b'=')),
        57416 => Key::Codepoint(u32::from(b',')),
        57417 => Key::Named(Named::Left),
        57418 => Key::Named(Named::Right),
        57419 => Key::Named(Named::Up),
        57420 => Key::Named(Named::Down),
        57421 => Key::Named(Named::PageUp),
        57422 => Key::Named(Named::PageDown),
        57423 => Key::Named(Named::Home),
        57424 => Key::Named(Named::End),
        57425 => Key::Named(Named::Insert),
        57426 => Key::Named(Named::Delete),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed each of `feeds` in turn (as separate reads) and check the events.
    fn expect_events(feeds: &[&[u8]], want: &[Event]) {
        let mut parser = Parser::default();
        let mut i = 0;
        for bytes in feeds {
            parser.feed(bytes);
            while let Some(event) = parser.next() {
                assert!(i < want.len(), "unexpected extra event: {event}");
                // Compare straight away: events can point into parser memory
                // that the next event reuses.
                assert_eq!(want[i], event);
                i += 1;
            }
        }
        assert_eq!(want.len(), i);
    }

    fn test_key(cp: char, mods: Mods) -> Event<'static> {
        Event::Key(KeyEvent {
            key: Key::Codepoint(cp as u32),
            mods,
        })
    }

    fn test_named(n: Named, mods: Mods) -> Event<'static> {
        Event::Key(KeyEvent {
            key: Key::Named(n),
            mods,
        })
    }

    const NONE: Mods = Mods {
        shift: false,
        alt: false,
        ctrl: false,
        super_: false,
    };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };

    /// Like `expect_events`, then the timeout for a pending ESC runs.
    fn expect_events_after_timeout(feeds: &[&[u8]], want: &[Event]) {
        let mut parser = Parser::default();
        let mut i = 0;
        for bytes in feeds {
            parser.feed(bytes);
            while let Some(event) = parser.next() {
                assert!(i < want.len(), "unexpected extra event: {event}");
                assert_eq!(want[i], event);
                i += 1;
            }
        }
        if let Some(event) = parser.flush_pending() {
            assert!(i < want.len(), "unexpected extra event: {event}");
            assert_eq!(want[i], event);
            i += 1;
        }
        assert_eq!(want.len(), i);
    }

    #[test]
    fn a_paste_end_marker_split_after_its_esc_ends_the_paste() {
        let want = [
            Event::PasteStart,
            Event::Paste(b"hello"),
            Event::PasteEnd,
            test_key('x', NONE),
        ];
        expect_events(&[b"\x1b[200~hello\x1b", b"[201~", b"x"], &want);
        // split at every other point of the marker too
        expect_events(&[b"\x1b[200~hello\x1b[", b"201~x"], &want);
        expect_events(&[b"\x1b[200~hello\x1b[20", b"1~x"], &want);
        expect_events(&[b"\x1b[200~hello", b"\x1b", b"[201~x"], &want);
        // the start marker split after its ESC
        expect_events(&[b"\x1b", b"[200~hello\x1b[201~", b"x"], &want);
    }

    #[test]
    fn a_lone_esc_waits_for_the_timeout() {
        let mut parser = Parser::default();
        parser.feed(b"\x1b");
        assert!(parser.next().is_none());
        assert!(parser.flush_due());
        assert_eq!(
            Some(test_named(Named::Escape, NONE)),
            parser.flush_pending()
        );
        assert!(!parser.flush_due());
        assert!(parser.flush_pending().is_none());
        // the next key isn't Alt
        parser.feed(b"x");
        assert_eq!(Some(test_key('x', NONE)), parser.next());
        expect_events_after_timeout(&[b"\x1b"], &[test_named(Named::Escape, NONE)]);
        expect_events_after_timeout(
            &[b"a\x1b"],
            &[test_key('a', NONE), test_named(Named::Escape, NONE)],
        );
        // two ESCs: the first is Escape at once, the second waits
        expect_events_after_timeout(
            &[b"\x1b\x1b"],
            &[
                test_named(Named::Escape, NONE),
                test_named(Named::Escape, NONE),
            ],
        );
        // a timeout between two reads
        let mut parser = Parser::default();
        parser.feed(b"\x1b");
        assert!(parser.next().is_none());
        assert_eq!(
            Some(test_named(Named::Escape, NONE)),
            parser.flush_pending()
        );
        parser.feed(b"[A");
        assert_eq!(Some(test_key('[', NONE)), parser.next()); // plain keys now
    }

    #[test]
    fn the_answer_to_the_kitty_query_turns_kitty_on_and_is_not_an_event() {
        let mut parser = Parser::default();
        parser.feed(b"\x1b[?1u");
        assert!(parser.next().is_none());
        parser.feed(b"\x1b");
        assert!(parser.next().is_none());
        assert!(!parser.flush_due());
        parser.feed(b"[A");
        assert_eq!(Some(test_named(Named::Up, NONE)), parser.next());
        // split across reads, and with other flags
        let mut parser = Parser::default();
        parser.feed(b"\x1b[?");
        assert!(parser.next().is_none());
        parser.feed(b"1u\x1b");
        assert!(parser.next().is_none());
        assert!(!parser.flush_due());
        let mut parser = Parser::default();
        parser.feed(b"\x1b[?5u\x1b");
        assert!(parser.next().is_none());
        assert!(!parser.flush_due());
        // flags without disambiguate, or none: the push wasn't taken
        for reply in [&b"\x1b[?0u\x1b"[..], b"\x1b[?u\x1b", b"\x1b[?4u\x1b"] {
            let mut parser = Parser::default();
            parser.feed(reply);
            assert!(parser.next().is_none());
            assert!(parser.flush_due());
        }
        // each answer says it: a later one without the bit turns it off again
        let mut parser = Parser::default();
        parser.feed(b"\x1b[?5u\x1b[?0u\x1b");
        assert!(parser.next().is_none());
        assert!(parser.flush_due());
        parser.feed(b"[?1u");
        assert!(parser.next().is_none());
        assert!(!parser.flush_due());
        // no answer, no kitty
        let mut parser = Parser::default();
        parser.feed(b"\x1b");
        assert!(parser.next().is_none());
        assert!(parser.flush_due());
    }

    #[test]
    fn kitty_keyboard_protocol() {
        // Keys the legacy encoding can't tell apart.
        expect_events(&[b"\x1b[27u"], &[test_named(Named::Escape, NONE)]);
        expect_events(&[b"\x1b[105;5u"], &[test_key('i', CTRL)]);
        expect_events(&[b"\x1b[104;5u"], &[test_key('h', CTRL)]);
        expect_events(&[b"\x1b[120;3u"], &[test_key('x', ALT)]);
        expect_events(&[b"\x1b[13;5u"], &[test_named(Named::Enter, CTRL)]);
        // Shift: use the shifted key, unless Ctrl is held too.
        expect_events(&[b"\x1b[49:33;4u"], &[test_key('!', ALT)]);
        expect_events(
            &[b"\x1b[97:65;6u"],
            &[test_key(
                'a',
                Mods {
                    ctrl: true,
                    shift: true,
                    ..NONE
                },
            )],
        );
        // Caps lock (64) and num lock (128) bits are ignored: 1 + 4 + 64.
        expect_events(&[b"\x1b[97;69u"], &[test_key('a', CTRL)]);
        // A release (event type 3) makes no event.
        expect_events(&[b"\x1b[97;5:3u"], &[]);
        // Keypad keys, and keys we don't handle.
        expect_events(
            &[b"\x1b[57399u\x1b[57414u"],
            &[test_key('0', NONE), test_named(Named::Enter, NONE)],
        );
        expect_events(&[b"\x1b[57441;2u"], &[Event::Unknown(b"\x1b[57441;2u")]);
        // Legacy sequences can carry an event type too.
        expect_events(&[b"\x1b[1;5:1C"], &[test_named(Named::Right, CTRL)]);
        // Functional CSI release events (:3) are dropped; repeats (:2) still emit.
        expect_events(
            &[b"\x1b[1;1:3A\x1b[1;5:3F\x1b[3;1:3~\x1b[1;2:3Z\x1b[1:1;1:3A\x1b[1;:3A"],
            &[],
        );
        expect_events(
            &[b"\x1b[1;1:2A\x1b[1;5:2F\x1b[3;1:2~\x1b[1;2:2Z\x1b[1;5;3A"],
            &[
                test_named(Named::Up, NONE),
                test_named(Named::End, CTRL),
                test_named(Named::Delete, NONE),
                test_named(
                    Named::Tab,
                    Mods {
                        shift: true,
                        ..NONE
                    },
                ),
                test_named(Named::Up, CTRL),
            ],
        );
    }

    #[test]
    fn dcs_sequences_are_discarded_and_recover() {
        // Normal DCS terminated by ST, split across reads, and with embedded BEL / 0x9c.
        expect_events(&[b"\x1bP1+r544e=787465726d\x1b\\a"], &[test_key('a', NONE)]);
        expect_events(
            &[b"\x1b", b"P1+r", b"544e\x07\xc2\x9c", b"\x1b", b"\\b"],
            &[test_key('b', NONE)],
        );
        // CAN (0x18) and SUB (0x1a) abort a DCS sequence.
        expect_events(
            &[b"\x1bPpayload\x18a\x1bPpayload\x1ab"],
            &[test_key('a', NONE), test_key('b', NONE)],
        );
        // Truncated DCS followed by CSI recovers into the CSI key.
        expect_events(&[b"\x1bPtruncated\x1b[A"], &[test_named(Named::Up, NONE)]);
        expect_events(
            &[b"\x1bPtruncated\x1b\x1b[A"],
            &[test_named(Named::Up, NONE)],
        );
        // Inside bracketed paste, a large DCS (> MAX_SEQUENCE) streams as paste
        // and still terminates on ESC [ 201 ~.
        let mut payload = Vec::new();
        payload.extend_from_slice(b"\x1b[200~\x1bP");
        payload.extend_from_slice(&[b'x'; 80]);
        payload.extend_from_slice(b"\x1b\\\x1b[201~z");
        let mut parser = Parser::default();
        parser.feed(&payload);
        assert_eq!(Some(Event::PasteStart), parser.next());
        let mut pasted = Vec::new();
        loop {
            match parser.next() {
                Some(Event::Paste(chunk)) => pasted.extend_from_slice(chunk),
                Some(Event::PasteEnd) => break,
                other => panic!("unexpected event in paste: {other:?}"),
            }
        }
        let mut expected_paste = Vec::new();
        expected_paste.extend_from_slice(b"\x1bP");
        expected_paste.extend_from_slice(&[b'x'; 80]);
        expected_paste.extend_from_slice(b"\x1b\\");
        assert_eq!(expected_paste, pasted);
        assert_eq!(Some(test_key('z', NONE)), parser.next());
        assert_eq!(None, parser.next());
        assert!(parser.at_ground());
    }

    #[test]
    fn utf8_maximal_subpart_validation() {
        let fffd = test_key('\u{fffd}', NONE);
        // Overlong 2-byte sequence (\xc0\x80): each byte is an ill-formed subpart.
        expect_events(&[b"\xc0\x80"], &[fffd, fffd]);
        // Overlong 3-byte sequence (\xe0\x80a): 0xe0 rejected on 0x80, 0x80 rejected, then 'a'.
        expect_events(&[b"\xe0\x80a"], &[fffd, fffd, test_key('a', NONE)]);
        // Valid 2nd byte then non-continuation (\xe0\xa0a): 2-byte maximal subpart, then 'a'.
        expect_events(&[b"\xe0\xa0a"], &[fffd, test_key('a', NONE)]);
        // UTF-8 surrogate (\xed\xa0\x80): three maximal subparts.
        expect_events(&[b"\xed\xa0\x80"], &[fffd, fffd, fffd]);
        // Above U+10FFFF (\xf4\x90\x80\x80): four maximal subparts.
        expect_events(&[b"\xf4\x90\x80\x80"], &[fffd, fffd, fffd, fffd]);
        // ESC before invalid lead byte consumes Alt on the first U+FFFD only.
        expect_events(&[b"\x1b\xc0\x80"], &[test_key('\u{fffd}', ALT), fffd]);
        // Valid boundary codepoints still decode cleanly.
        expect_events(
            &["\u{0080}\u{0800}\u{d7ff}\u{e000}\u{10000}\u{10ffff}".as_bytes()],
            &[
                test_key('\u{0080}', NONE),
                test_key('\u{0800}', NONE),
                test_key('\u{d7ff}', NONE),
                test_key('\u{e000}', NONE),
                test_key('\u{10000}', NONE),
                test_key('\u{10ffff}', NONE),
            ],
        );
        // `at_ground()` accurately reflects UTF-8 state.
        let mut parser = Parser::default();
        parser.feed(b"\xc0");
        assert_eq!(Some(fffd), parser.next());
        assert!(parser.at_ground());
        parser.feed(b"\xe0");
        assert_eq!(None, parser.next());
        assert!(!parser.at_ground());
        parser.feed(b"\x80");
        assert_eq!(Some(fffd), parser.next());
        assert_eq!(Some(fffd), parser.next());
        assert_eq!(None, parser.next());
        assert!(parser.at_ground());
    }
}
