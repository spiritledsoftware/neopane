//! The payloads of the eight frame kinds: msgpack maps with `str` keys for
//! control messages, raw bytes for `i` and `o`. `docs/attach-protocol.md`
//! is the reference.

use super::frame::Frame;
use super::value::{Fields, MapWriter, Value};
use super::{ATTACH_PROTOCOL_VERSION, Error, PaneId, build};

/// The most the undo bytes in a `u` frame may hold.
pub const UNDO_LIMIT: usize = 4 << 10;

/// One frame's meaning.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    /// `h`: the helper's first frame.
    Hello(Hello),
    /// `s`: the terminal's size changed.
    Size(Size),
    /// `i`: input bytes, relay only.
    Input(Vec<u8>),
    /// `a`: the daemon accepts the hello.
    Accept(Accept),
    /// `u`: the bytes that undo what the daemon writes.
    Undo(Vec<u8>),
    /// `o`: output bytes, relay only.
    Output(Vec<u8>),
    /// `r`: the answer to a control request.
    Reply(Reply),
    /// `z`: the last frame: a refusal before `a`, an ending after it.
    End(End),
}

impl Message {
    pub fn kind(&self) -> u8 {
        match self {
            Message::Hello(_) => b'h',
            Message::Size(_) => b's',
            Message::Input(_) => b'i',
            Message::Accept(_) => b'a',
            Message::Undo(_) => b'u',
            Message::Output(_) => b'o',
            Message::Reply(_) => b'r',
            Message::End(_) => b'z',
        }
    }

    /// The frame's payload.
    pub fn payload(&self) -> Result<Vec<u8>, Error> {
        Ok(match self {
            Message::Hello(h) => h.payload(),
            Message::Size(s) => s.writer().finish(),
            Message::Input(b) | Message::Output(b) => b.clone(),
            Message::Accept(a) => a.payload(),
            Message::Undo(b) => {
                if b.len() > UNDO_LIMIT {
                    return Err(Error::Invalid("undo"));
                }
                let mut w = MapWriter::default();
                w.bin("undo", b);
                w.finish()
            }
            Message::Reply(r) => r.payload(),
            Message::End(z) => z.payload(),
        })
    }

    /// The whole frame's bytes. Over a limit is an error: `i` and `o` must
    /// be split first (`frame::encode_split`).
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        Frame::encode_into(self.kind(), &self.payload()?, &mut out)?;
        Ok(out)
    }

    /// Reads any frame after the hello. None is a kind this build doesn't
    /// know, which the reader skips.
    pub fn decode(frame: &Frame) -> Result<Option<Message>, Error> {
        let p = &frame.payload[..];
        Ok(Some(match frame.kind {
            b'h' => Message::Hello(Hello::decode(p)?),
            b's' => Message::Size(Size::read(&Fields::decode(p)?)?),
            b'i' => Message::Input(p.to_vec()),
            b'a' => Message::Accept(Accept::decode(p)?),
            b'u' => {
                let undo = Fields::decode(p)?.bin("undo")?;
                if undo.len() > UNDO_LIMIT {
                    return Err(Error::Invalid("undo"));
                }
                Message::Undo(undo)
            }
            b'o' => Message::Output(p.to_vec()),
            b'r' => Message::Reply(Reply::decode(p)?),
            b'z' => Message::End(End::decode(p)?),
            _ => return Ok(None),
        }))
    }

    /// Reads a connection's first frame, which must be a hello.
    pub fn decode_hello(frame: &Frame) -> Result<Hello, Error> {
        if frame.kind != b'h' {
            return Err(Error::NotHello(frame.kind));
        }
        Hello::decode(&frame.payload)
    }
}

/// How an attach's terminal reaches the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// Handed over with SCM_RIGHTS on the hello's first byte.
    Fd,
    /// Copied in `i` and `o` frames.
    Relay,
}

impl Transport {
    pub const ALL: [Transport; 2] = [Transport::Fd, Transport::Relay];

    pub fn name(self) -> &'static str {
        match self {
            Transport::Fd => "fd",
            Transport::Relay => "relay",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == s)
    }

    /// The variable that picks a helper's transport, and the daemon's
    /// requested panes': `<NAME>_TRANSPORT`.
    pub fn env_var() -> String {
        format!("{}_TRANSPORT", crate::name::upper())
    }

    /// The transport `<NAME>_TRANSPORT`'s `value` picks: `fd` when it's
    /// unset or empty. Any other value is `fd` too, with a warning to show.
    pub fn from_env_value(value: Option<&std::ffi::OsStr>) -> (Transport, Option<String>) {
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            return (Transport::Fd, None);
        };
        match value.to_str().and_then(Transport::from_name) {
            Some(t) => (t, None),
            None => {
                let var = Transport::env_var();
                let shown = value.to_string_lossy();
                let warning = format!("ignoring {var}={shown} (use fd or relay)");
                (Transport::Fd, Some(warning))
            }
        }
    }

    /// The transport this process's `<NAME>_TRANSPORT` picks, giving `warn`
    /// the line for a value it can't take: helpers print it, the daemon
    /// logs it.
    pub fn from_env(warn: impl FnOnce(&str)) -> Transport {
        let value = std::env::var_os(Transport::env_var());
        let (transport, warning) = Transport::from_env_value(value.as_deref());
        if let Some(w) = warning {
            warn(&w);
        }
        transport
    }
}

/// A terminal's size: in cells, and its text area in pixels when known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    /// Width and height; None when the terminal reports zero.
    pub px: Option<(u32, u32)>,
}

impl Size {
    /// What a helper says of a terminal that still has no size: Neovim takes
    /// none with a 0.
    pub const STAND_IN: Size = Size {
        cols: 80,
        rows: 24,
        px: None,
    };

    /// Whether it has room for Neovim: no 0 in `cols` or `rows`.
    pub fn has_room(&self) -> bool {
        self.cols > 0 && self.rows > 0
    }

    fn writer(&self) -> MapWriter {
        let mut w = MapWriter::default();
        w.int("cols", self.cols).int("rows", self.rows);
        if let Some((pw, ph)) = self.px {
            w.int_pair("px", pw, ph);
        }
        w
    }

    fn read(f: &Fields) -> Result<Self, Error> {
        let px = match f.get("px") {
            None | Some(Value::Nil) => None,
            Some(Value::Array(a)) => match a[..] {
                [Value::Int(w), Value::Int(h)] => Some((
                    u32::try_from(w).map_err(|_| Error::Invalid("px"))?,
                    u32::try_from(h).map_err(|_| Error::Invalid("px"))?,
                )),
                _ => return Err(Error::Invalid("px")),
            },
            Some(_) => return Err(Error::Invalid("px")),
        };
        Ok(Size {
            cols: f.int_in("cols")?,
            rows: f.int_in("rows")?,
            px,
        })
    }
}

/// The value of variable `name` in `env`, an environment as a hello carries
/// it, if set.
pub fn env_value<'a>(env: &'a [(Vec<u8>, Vec<u8>)], name: &str) -> Option<&'a [u8]> {
    env.iter()
        .find(|(k, _)| k == name.as_bytes())
        .map(|(_, v)| v.as_slice())
}

/// What an attaching terminal brings: requested and self-attaches alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub transport: Transport,
    pub size: Size,
    /// The helper's pid.
    pub pid: u32,
    /// The terminal's device path; empty where the platform has none.
    pub tty: Vec<u8>,
    /// Why `tty` is empty, if the helper knows: a diagnostic for the
    /// daemon's log, never read for a decision.
    pub tty_why: Option<String>,
    /// The helper's whole environment, in order, each name once.
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    pub cwd: Vec<u8>,
}

impl Terminal {
    fn write(&self, w: &mut MapWriter) {
        w.str("transport", self.transport.name())
            .map("size", self.size.writer())
            .int("pid", self.pid)
            .bin("tty", &self.tty)
            .bin_map("env", &self.env)
            .bin("cwd", &self.cwd);
        if let Some(why) = &self.tty_why {
            w.str("tty_why", why);
        }
    }

    fn read(f: &Fields) -> Result<Self, Error> {
        let transport = f.str("transport")?;
        Ok(Terminal {
            transport: Transport::from_name(&transport).ok_or(Error::Invalid("transport"))?,
            size: Size::read(&f.map("size")?)?,
            pid: f.int_in("pid")?,
            tty: f.bin("tty")?,
            tty_why: f.opt_str("tty_why")?,
            env: f.bin_map("env")?,
            cwd: f.bin("cwd")?,
        })
    }
}

/// Why a hello was sent, with the fields that purpose carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// A requested pane's terminal: one the daemon asked the terminal
    /// provider for, for a window or a float group, with its pane id.
    Requested { pane: PaneId, terminal: Terminal },
    /// A terminal attaching of its own accord.
    SelfAttach {
        terminal: Terminal,
        /// `--provider`, else `$<NAME>_PROVIDER`.
        provider: Option<String>,
        /// Absolute, links not resolved.
        file: Option<Vec<u8>>,
        /// The cursor's line in `file`, from 1.
        line: Option<u32>,
    },
    /// A control request for the daemon's state.
    Status { pid: Option<u32> },
    /// A control request to end the daemon; `force` ends it with unsaved
    /// changes.
    Stop { pid: Option<u32>, force: bool },
    /// A control request to open a file in Neovim, answering once Neovim
    /// has it, or once it is done if waited for.
    Open {
        pid: Option<u32>,
        cwd: Vec<u8>,
        /// The caller's terminal, if it has one: the new window splits off
        /// one showing the `:terminal` on it.
        tty: Option<Vec<u8>>,
        open: OpenFile,
    },
}

/// How long an `open` waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// Until Neovim has the window.
    ForWindow,
    /// Until the file is done: a waited file (ADR 0015).
    UntilDone,
}

impl Wait {
    /// `--no-wait`, given or not.
    pub fn unless(no_wait: bool) -> Wait {
        if no_wait {
            Wait::ForWindow
        } else {
            Wait::UntilDone
        }
    }

    pub fn until_done(self) -> bool {
        self == Wait::UntilDone
    }
}

/// A file an `open` opens: `[+LINE] FILE`, and how long it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFile {
    pub file: Vec<u8>,
    /// The cursor's line in `file`, from 1.
    pub line: Option<u32>,
    pub wait: Wait,
}

impl Purpose {
    pub const NAMES: [&str; 5] = ["requested", "self", "status", "stop", "open"];

    pub fn name(&self) -> &'static str {
        Self::NAMES[match self {
            Purpose::Requested { .. } => 0,
            Purpose::SelfAttach { .. } => 1,
            Purpose::Status { .. } => 2,
            Purpose::Stop { .. } => 3,
            Purpose::Open { .. } => 4,
        }]
    }

    /// Status and stop work across versions.
    fn frozen(name: &str) -> bool {
        matches!(name, "status" | "stop")
    }
}

/// `h`: the helper's first frame, once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub v: i64,
    pub build: String,
    pub purpose: Purpose,
}

impl Hello {
    /// A hello of this build.
    pub fn new(purpose: Purpose) -> Self {
        Hello {
            v: ATTACH_PROTOCOL_VERSION,
            build: build().to_string(),
            purpose,
        }
    }

    fn payload(&self) -> Vec<u8> {
        let mut w = MapWriter::default();
        w.int("v", self.v)
            .str("build", &self.build)
            .str("purpose", self.purpose.name());
        match &self.purpose {
            Purpose::Requested { pane, terminal } => {
                w.str("pane", &pane.to_string());
                terminal.write(&mut w);
            }
            Purpose::SelfAttach {
                terminal,
                provider,
                file,
                line,
            } => {
                terminal.write(&mut w);
                if let Some(p) = provider {
                    w.str("provider", p);
                }
                if let Some(f) = file {
                    w.bin("file", f);
                }
                if let Some(l) = line {
                    w.int("line", *l);
                }
            }
            Purpose::Status { pid } => {
                if let Some(p) = pid {
                    w.int("pid", *p);
                }
            }
            Purpose::Stop { pid, force } => {
                if let Some(p) = pid {
                    w.int("pid", *p);
                }
                if *force {
                    w.bool("force", true);
                }
            }
            Purpose::Open {
                pid,
                cwd,
                tty,
                open,
            } => {
                if let Some(p) = pid {
                    w.int("pid", *p);
                }
                w.bin("cwd", cwd).bin("file", &open.file);
                if let Some(t) = tty {
                    w.bin("tty", t);
                }
                if let Some(l) = open.line {
                    w.int("line", l);
                }
                if open.wait.until_done() {
                    w.bool("wait", true);
                }
            }
        }
        w.finish()
    }

    /// Reads a hello. A hello of another attach protocol version is
    /// `Error::Version`, unless it's a status or stop, whose frozen fields
    /// are read whatever the version.
    pub fn decode(payload: &[u8]) -> Result<Self, Error> {
        let f = Fields::decode(payload)?;
        let v = f.int("v")?;
        let build = f.str("build")?;
        let purpose = f.str("purpose")?;
        // the version first: another version's purposes may be unknown here
        let same = v == ATTACH_PROTOCOL_VERSION;
        if !same && !Purpose::frozen(&purpose) {
            return Err(Error::Version { v, build });
        }
        // pid isn't frozen: another version's is ignored
        let pid = if same { f.opt_int_in("pid")? } else { None };
        let purpose = match purpose.as_str() {
            "requested" => {
                let pane = f.str("pane")?;
                Purpose::Requested {
                    pane: PaneId::parse(&pane).ok_or(Error::Invalid("pane"))?,
                    terminal: Terminal::read(&f)?,
                }
            }
            "self" => {
                let file = f.opt_bin("file")?;
                let line = line(&f, file.is_some())?;
                Purpose::SelfAttach {
                    terminal: Terminal::read(&f)?,
                    provider: f.opt_str("provider")?,
                    file,
                    line,
                }
            }
            "status" => Purpose::Status { pid },
            "stop" => Purpose::Stop {
                pid,
                force: f.opt_bool("force")?.unwrap_or(false),
            },
            "open" => Purpose::Open {
                pid,
                cwd: f.bin("cwd")?,
                tty: f.opt_bin("tty")?,
                open: OpenFile {
                    file: f.bin("file")?,
                    line: line(&f, true)?,
                    wait: match f.opt_bool("wait")? {
                        Some(true) => Wait::UntilDone,
                        _ => Wait::ForWindow,
                    },
                },
            },
            _ => return Err(Error::Invalid("purpose")),
        };
        Ok(Hello { v, build, purpose })
    }

    /// Whether a hello that can't be read says it is a requested pane's.
    pub fn reads_requested(payload: &[u8]) -> bool {
        Fields::decode(payload)
            .and_then(|f| f.str("purpose"))
            .is_ok_and(|p| p == "requested")
    }

    /// The pane a hello that can't be read names, if it reads as a
    /// requested pane's: so the daemon can give up that pane, whatever else
    /// is wrong with the hello.
    pub fn requested_pane(payload: &[u8]) -> Option<PaneId> {
        if !Self::reads_requested(payload) {
            return None;
        }
        let f = Fields::decode(payload).ok()?;
        PaneId::parse(&f.str("pane").ok()?)
    }
}

/// `line`: from 1, and only with a file.
fn line(f: &Fields, has_file: bool) -> Result<Option<u32>, Error> {
    match f.opt_int_in::<u32>("line")? {
        Some(0) => Err(Error::Invalid("line")),
        Some(_) if !has_file => Err(Error::Invalid("line")),
        l => Ok(l),
    }
}

/// `a`: the daemon accepts an attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accept {
    pub v: i64,
    pub build: String,
    /// The daemon's name.
    pub daemon: String,
    /// The daemon's log, which the helper names when the daemon vanishes.
    pub log: Vec<u8>,
    /// The messages needing an answer this daemon understands.
    pub features: Vec<String>,
}

impl Accept {
    fn payload(&self) -> Vec<u8> {
        let mut w = MapWriter::default();
        w.int("v", self.v)
            .str("build", &self.build)
            .str("daemon", &self.daemon)
            .bin("log", &self.log)
            .strs("features", &self.features);
        w.finish()
    }

    fn decode(payload: &[u8]) -> Result<Self, Error> {
        let f = Fields::decode(payload)?;
        Ok(Accept {
            v: f.int("v")?,
            build: f.str("build")?,
            daemon: f.str("daemon")?,
            log: f.bin("log")?,
            features: f.strs("features")?,
        })
    }
}

/// `r`: the answer to a control request; the daemon closes after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub ok: bool,
    pub message: Option<String>,
    pub v: i64,
    pub build: String,
    /// The daemon's name.
    pub name: String,
    /// The daemon's pid.
    pub pid: u32,
    /// What `status` adds while versions agree.
    pub status: Option<Status>,
    /// On the answer to a waited `open`.
    pub waited: Option<bool>,
}

/// What a `status` reply adds while versions agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub address: Vec<u8>,
    /// Attached Neovim panes.
    pub panes: u32,
    /// Files with unsaved changes, empty for an unnamed buffer.
    pub unsaved: Vec<Vec<u8>>,
    /// The pane provider's shown name, `(choosing)`, or `none …`.
    pub provider: String,
    /// Neovim's global working directory.
    pub dir: Option<Vec<u8>>,
    /// Started with `--detach`.
    pub kept: Option<bool>,
    pub capabilities: Option<Vec<String>>,
    /// Capabilities found unsupported since the choice.
    pub unsupported: Option<Vec<String>>,
    pub log: Option<Vec<u8>>,
    /// The ptys of Neovim's running `:terminal` jobs.
    pub terminals: Option<Vec<Vec<u8>>>,
}

impl Reply {
    fn payload(&self) -> Vec<u8> {
        let mut w = MapWriter::default();
        w.bool("ok", self.ok);
        if let Some(m) = &self.message {
            w.str("message", m);
        }
        w.int("v", self.v)
            .str("build", &self.build)
            .str("name", &self.name)
            .int("pid", self.pid);
        if let Some(s) = &self.status {
            w.bin("address", &s.address)
                .int("panes", s.panes)
                .bins("unsaved", &s.unsaved)
                .str("provider", &s.provider);
            if let Some(d) = &s.dir {
                w.bin("dir", d);
            }
            if let Some(k) = s.kept {
                w.bool("kept", k);
            }
            if let Some(c) = &s.capabilities {
                w.strs("capabilities", c);
            }
            if let Some(u) = &s.unsupported {
                w.strs("unsupported", u);
            }
            if let Some(l) = &s.log {
                w.bin("log", l);
            }
            if let Some(t) = &s.terminals {
                w.bins("terminals", t);
            }
        }
        if let Some(waited) = self.waited {
            w.bool("waited", waited);
        }
        w.finish()
    }

    /// Reads a reply. The frozen fields are read whatever the version; the
    /// status fields only when versions agree and `address` is there.
    fn decode(payload: &[u8]) -> Result<Self, Error> {
        let f = Fields::decode(payload)?;
        let v = f.int("v")?;
        let same = v == ATTACH_PROTOCOL_VERSION;
        let status = if same && f.get("address").is_some() {
            Some(Status {
                address: f.bin("address")?,
                panes: f.int_in("panes")?,
                unsaved: f.bins("unsaved")?,
                provider: f.str("provider")?,
                dir: f.opt_bin("dir")?,
                kept: f.opt_bool("kept")?,
                capabilities: f.opt_strs("capabilities")?,
                unsupported: f.opt_strs("unsupported")?,
                log: f.opt_bin("log")?,
                terminals: f.opt_bins("terminals")?,
            })
        } else {
            None
        };
        Ok(Reply {
            ok: f.bool("ok")?,
            message: f.opt_str("message")?,
            v,
            build: f.str("build")?,
            name: f.str("name")?,
            pid: f.int_in("pid")?,
            status,
            waited: if same { f.opt_bool("waited")? } else { None },
        })
    }
}

/// Why the daemon refused a hello.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Another attach protocol version.
    Version,
    /// A hello that couldn't be read, or lacks a field.
    Hello,
    /// A transport the daemon doesn't take.
    Transport,
    /// The peer runs as another user.
    User,
    /// Under `fd`, the handed-over file isn't a terminal.
    Terminal,
    /// From a `:terminal` of the daemon's own Neovim.
    Nested,
    /// Ending Neovim has begun.
    Stopping,
    PaneUnknown,
    PaneExpired,
    PaneTaken,
}

impl Refusal {
    pub const ALL: [Refusal; 10] = [
        Refusal::Version,
        Refusal::Hello,
        Refusal::Transport,
        Refusal::User,
        Refusal::Terminal,
        Refusal::Nested,
        Refusal::Stopping,
        Refusal::PaneUnknown,
        Refusal::PaneExpired,
        Refusal::PaneTaken,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Refusal::Version => "version",
            Refusal::Hello => "hello",
            Refusal::Transport => "transport",
            Refusal::User => "user",
            Refusal::Terminal => "terminal",
            Refusal::Nested => "nested",
            Refusal::Stopping => "stopping",
            Refusal::PaneUnknown => "pane-unknown",
            Refusal::PaneExpired => "pane-expired",
            Refusal::PaneTaken => "pane-taken",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.name() == s)
    }
}

/// Why an accepted attach ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// Its pane closed.
    Closed,
    /// Neovim quit.
    Quit,
    /// The daemon was stopped.
    Stopped,
    Failed,
    /// Reserved.
    Detached,
}

impl Ending {
    pub const ALL: [Ending; 5] = [
        Ending::Closed,
        Ending::Quit,
        Ending::Stopped,
        Ending::Failed,
        Ending::Detached,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Ending::Closed => "closed",
            Ending::Quit => "quit",
            Ending::Stopped => "stopped",
            Ending::Failed => "failed",
            Ending::Detached => "detached",
        }
    }

    /// An unknown reason counts as a failure.
    pub fn from_name(s: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|e| e.name() == s)
            .unwrap_or(Ending::Failed)
    }
}

/// `z`: the last frame. Its `reason` is a `Refusal` before `a` and an
/// `Ending` after it, so it is kept as sent and read by the side that knows
/// which.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct End {
    pub v: i64,
    pub build: String,
    pub reason: String,
    /// One human-readable line.
    pub message: String,
    /// The daemon cut a frame short: the helper writes CAN and `ESC \`.
    pub cut: bool,
    /// Neovim's exit status, only with `quit`.
    pub exit: Option<u8>,
}

impl End {
    /// A refusal from this build.
    pub fn refusal(reason: Refusal, message: impl Into<String>) -> Self {
        Self::new(reason.name(), message.into(), false)
    }

    /// An ending from this build; add `exit` to a `quit`.
    pub fn ending(reason: Ending, message: impl Into<String>, cut: bool) -> Self {
        Self::new(reason.name(), message.into(), cut)
    }

    fn new(reason: &str, message: String, cut: bool) -> Self {
        End {
            v: ATTACH_PROTOCOL_VERSION,
            build: build().to_string(),
            reason: reason.to_string(),
            message,
            cut,
            exit: None,
        }
    }

    /// The refusal, read before `a`. None for a reason this build doesn't
    /// know.
    pub fn as_refusal(&self) -> Option<Refusal> {
        Refusal::from_name(&self.reason)
    }

    /// The ending, read after `a`.
    pub fn as_ending(&self) -> Ending {
        Ending::from_name(&self.reason)
    }

    fn payload(&self) -> Vec<u8> {
        let mut w = MapWriter::default();
        w.int("v", self.v)
            .str("build", &self.build)
            .str("reason", &self.reason)
            .str("message", &self.message);
        if self.cut {
            w.bool("cut", true);
        }
        if let Some(e) = self.exit {
            w.int("exit", e);
        }
        w.finish()
    }

    /// Reads an end. The frozen fields are read whatever the version; a bad
    /// optional field counts as absent, so the reason and message still
    /// reach the helper.
    fn decode(payload: &[u8]) -> Result<Self, Error> {
        let f = Fields::decode(payload)?;
        let v = f.int("v")?;
        let same = v == ATTACH_PROTOCOL_VERSION;
        Ok(End {
            v,
            build: f.str("build")?,
            reason: f.str("reason")?,
            message: f.str("message")?,
            cut: same && f.opt_bool("cut").ok().flatten().unwrap_or(false),
            exit: if same {
                f.opt_int_in("exit").ok().flatten()
            } else {
                None
            },
        })
    }
}
