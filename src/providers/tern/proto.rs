//! Minimal proto3 wire codec for the subset of Tern's `tern.daemon`
//! protocol that the built-in `tern` pane provider speaks (ADR 0022).
//!
//! Unknown fields and message variants are skipped per proto3 wire rules,
//! so additive changes in Tern daemons above level [`PROTOCOL`] decode
//! cleanly without a `prost` dependency.

/// Minimum Tern daemon protocol level (Tern v1.0.0, `wire::VERSION = 87`).
pub(super) const PROTOCOL: u32 = 87;

/// `ClientKind::CLIENT_KIND_CLI`.
pub(super) const CLIENT_KIND_CLI: u64 = 2;

/// `Subscribe.events` bitmask: `PANE_SPAWNED | PANE_RESIZED | PANE_CLOSED |
/// PANE_EXITED | LAYOUT_CHANGED`.
pub(super) const EVENTS_MASK: u32 = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);

/// Wire types defined by proto3.
const WIRE_VARINT: u64 = 0;
const WIRE_I64: u64 = 1;
const WIRE_LEN: u64 = 2;
const WIRE_I32: u64 = 5;

/// A `Request.Spawn` payload.
pub(super) struct Spawn<'a> {
    pub pane: u64,
    pub cwd: &'a str,
    pub program: &'a str,
    pub args: &'a [String],
    pub cols: u32,
    pub rows: u32,
    pub keep_open: bool,
}

/// Encodes `Request { hello }`.
pub(super) fn encode_hello(version: u32, window: &str) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, u64::from(version));
    put_varint_field(&mut inner, 3, CLIENT_KIND_CLI);
    if !window.is_empty() {
        put_bytes_field(&mut inner, 4, window.as_bytes());
    }
    wrap_submessage(1, &inner)
}

/// Encodes `Request { spawn }`.
pub(super) fn encode_spawn(spawn: &Spawn<'_>) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, spawn.pane);
    if !spawn.cwd.is_empty() {
        put_bytes_field(&mut inner, 2, spawn.cwd.as_bytes());
    }
    if !spawn.program.is_empty() {
        put_bytes_field(&mut inner, 3, spawn.program.as_bytes());
    }
    for arg in spawn.args {
        put_bytes_field(&mut inner, 4, arg.as_bytes());
    }
    put_varint_field(&mut inner, 5, u64::from(spawn.cols));
    put_varint_field(&mut inner, 6, u64::from(spawn.rows));
    if spawn.keep_open {
        put_varint_field(&mut inner, 8, 1);
    }
    wrap_submessage(2, &inner)
}

/// Encodes `Request { kill }`.
pub(super) fn encode_kill(pane: u64) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, pane);
    wrap_submessage(5, &inner)
}

/// Encodes `Request { inspect }`.
pub(super) fn encode_inspect(id: u64) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, id);
    wrap_submessage(15, &inner)
}

/// Encodes `Request { process }`.
pub(super) fn encode_process(id: u64, pane: u64) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, id);
    put_varint_field(&mut inner, 2, pane);
    wrap_submessage(16, &inner)
}

/// Encodes `Request { subscribe }`.
pub(super) fn encode_subscribe(events: u32) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, u64::from(events));
    wrap_submessage(21, &inner)
}

/// Encodes `Request { swap_layout }`.
pub(super) fn encode_swap_layout(id: u64, base: u64, json: &str) -> Vec<u8> {
    let mut inner = Vec::new();
    put_varint_field(&mut inner, 1, id);
    put_varint_field(&mut inner, 2, base);
    if !json.is_empty() {
        put_bytes_field(&mut inner, 3, json.as_bytes());
    }
    wrap_submessage(74, &inner)
}

/// What `Reply.Welcome` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Welcome {
    pub ids: u64,
    pub version: u32,
    pub build: Option<String>,
}

/// A pane listed in `Reply.Inspect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PaneInfo {
    pub pane: u64,
    pub cols: u32,
    pub rows: u32,
    pub width: u32,
    pub height: u32,
    pub exited: Option<i32>,
}

/// What `Reply.Inspect` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Inspect {
    pub id: u64,
    pub layout: Option<String>,
    pub panes: Vec<PaneInfo>,
    pub revision: u64,
}

/// What `Reply.Process` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ProcessReply {
    pub id: u64,
    pub pane: u64,
    pub child_pid: Option<u32>,
}

/// What `Reply.LayoutSwapped` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LayoutSwapped {
    pub id: u64,
    pub swapped: bool,
    pub revision: u64,
}

/// An event carried in `Reply.Event`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Event {
    PaneSpawned { pane: u64 },
    PaneResized { pane: u64 },
    PaneClosed { pane: u64 },
    PaneExited { pane: u64, status: i32 },
    LayoutChanged,
    Other,
}

/// A decoded `Reply` frame from the Tern daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Reply {
    Welcome(Welcome),
    Failed { pane: u64, error: String },
    Inspect(Inspect),
    Process(ProcessReply),
    Error { id: u64, error: String },
    Event(Event),
    LayoutSwapped(LayoutSwapped),
    Unknown,
}

/// Decodes one `Reply` payload.
pub(super) fn decode_reply(bytes: &[u8]) -> Result<Reply, String> {
    let mut r = Reader::new(bytes);
    let mut reply = Reply::Unknown;
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_LEN) => reply = Reply::Welcome(decode_welcome(r.bytes()?)?),
            (7, WIRE_LEN) => {
                let (pane, error) = decode_failed(r.bytes()?)?;
                reply = Reply::Failed { pane, error };
            }
            (11, WIRE_LEN) => reply = Reply::Inspect(decode_inspect(r.bytes()?)?),
            (12, WIRE_LEN) => reply = Reply::Process(decode_process(r.bytes()?)?),
            (15, WIRE_LEN) => {
                let (id, error) = decode_error(r.bytes()?)?;
                reply = Reply::Error { id, error };
            }
            (16, WIRE_LEN) => reply = Reply::Event(decode_event(r.bytes()?)?),
            (61, WIRE_LEN) => reply = Reply::LayoutSwapped(decode_layout_swapped(r.bytes()?)?),
            _ => r.skip(wire)?,
        }
    }
    Ok(reply)
}

fn decode_welcome(bytes: &[u8]) -> Result<Welcome, String> {
    let mut r = Reader::new(bytes);
    let mut out = Welcome {
        ids: 0,
        version: 0,
        build: None,
    };
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => out.ids = r.varint()?,
            (6, WIRE_LEN) => out.build = Some(r.string()?),
            (7, WIRE_VARINT) => out.version = r.varint()? as u32,
            _ => r.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode_failed(bytes: &[u8]) -> Result<(u64, String), String> {
    let mut r = Reader::new(bytes);
    let (mut pane, mut error) = (0, String::new());
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => pane = r.varint()?,
            (2, WIRE_LEN) => error = r.string()?,
            _ => r.skip(wire)?,
        }
    }
    Ok((pane, error))
}

fn decode_inspect(bytes: &[u8]) -> Result<Inspect, String> {
    let mut r = Reader::new(bytes);
    let mut out = Inspect {
        id: 0,
        layout: None,
        panes: Vec::new(),
        revision: 0,
    };
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => out.id = r.varint()?,
            (2, WIRE_LEN) => out.layout = Some(r.string()?),
            (3, WIRE_LEN) => out.panes.push(decode_pane_info(r.bytes()?)?),
            (5, WIRE_VARINT) => out.revision = r.varint()?,
            _ => r.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode_pane_info(bytes: &[u8]) -> Result<PaneInfo, String> {
    let mut r = Reader::new(bytes);
    let mut out = PaneInfo {
        pane: 0,
        cols: 0,
        rows: 0,
        width: 0,
        height: 0,
        exited: None,
    };
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => out.pane = r.varint()?,
            (5, WIRE_VARINT) => out.cols = r.varint()? as u32,
            (6, WIRE_VARINT) => out.rows = r.varint()? as u32,
            (7, WIRE_VARINT) => out.width = r.varint()? as u32,
            (8, WIRE_VARINT) => out.height = r.varint()? as u32,
            (9, WIRE_VARINT) => out.exited = Some(unzigzag32(r.varint()?)),
            _ => r.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode_process(bytes: &[u8]) -> Result<ProcessReply, String> {
    let mut r = Reader::new(bytes);
    let mut out = ProcessReply {
        id: 0,
        pane: 0,
        child_pid: None,
    };
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => out.id = r.varint()?,
            (2, WIRE_VARINT) => out.pane = r.varint()?,
            (3, WIRE_LEN) => {
                let pid = decode_proc_pid(r.bytes()?)?;
                if pid > 0 {
                    out.child_pid = Some(pid);
                }
            }
            _ => r.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode_proc_pid(bytes: &[u8]) -> Result<u32, String> {
    let mut r = Reader::new(bytes);
    let mut pid = 0;
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => pid = r.varint()? as u32,
            _ => r.skip(wire)?,
        }
    }
    Ok(pid)
}

fn decode_error(bytes: &[u8]) -> Result<(u64, String), String> {
    let mut r = Reader::new(bytes);
    let (mut id, mut error) = (0, String::new());
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => id = r.varint()?,
            (2, WIRE_LEN) => error = r.string()?,
            _ => r.skip(wire)?,
        }
    }
    Ok((id, error))
}

fn decode_layout_swapped(bytes: &[u8]) -> Result<LayoutSwapped, String> {
    let mut r = Reader::new(bytes);
    let mut out = LayoutSwapped {
        id: 0,
        swapped: false,
        revision: 0,
    };
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => out.id = r.varint()?,
            (2, WIRE_VARINT) => out.swapped = r.varint()? != 0,
            (3, WIRE_VARINT) => out.revision = r.varint()?,
            _ => r.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode_event(bytes: &[u8]) -> Result<Event, String> {
    let mut r = Reader::new(bytes);
    let mut out = Event::Other;
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (3, WIRE_LEN) => {
                out = Event::PaneSpawned {
                    pane: decode_pane_field(r.bytes()?)?,
                }
            }
            (4, WIRE_LEN) => {
                out = Event::PaneResized {
                    pane: decode_pane_field(r.bytes()?)?,
                }
            }
            (5, WIRE_LEN) => {
                out = Event::PaneClosed {
                    pane: decode_pane_field(r.bytes()?)?,
                }
            }
            (6, WIRE_LEN) => {
                let (pane, status) = decode_pane_exited(r.bytes()?)?;
                out = Event::PaneExited { pane, status };
            }
            (7, WIRE_LEN) => {
                let _ = r.bytes()?;
                out = Event::LayoutChanged;
            }
            _ => r.skip(wire)?,
        }
    }
    Ok(out)
}

fn decode_pane_field(bytes: &[u8]) -> Result<u64, String> {
    let mut r = Reader::new(bytes);
    let mut pane = 0;
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => pane = r.varint()?,
            _ => r.skip(wire)?,
        }
    }
    Ok(pane)
}

fn decode_pane_exited(bytes: &[u8]) -> Result<(u64, i32), String> {
    let mut r = Reader::new(bytes);
    let (mut pane, mut status) = (0, 0);
    while !r.eof() {
        let (field, wire) = r.tag()?;
        match (field, wire) {
            (1, WIRE_VARINT) => pane = r.varint()?,
            (2, WIRE_VARINT) => status = unzigzag32(r.varint()?),
            _ => r.skip(wire)?,
        }
    }
    Ok((pane, status))
}

fn unzigzag32(n: u64) -> i32 {
    let n = n as u32;
    ((n >> 1) as i32) ^ -((n & 1) as i32)
}

fn wrap_submessage(field: u32, inner: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(inner.len() + 8);
    put_bytes_field(&mut out, field, inner);
    out
}

fn put_tag(out: &mut Vec<u8>, field: u32, wire: u64) {
    put_varint(out, (u64::from(field) << 3) | wire);
}

fn put_varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
    if value == 0 {
        return;
    }
    put_tag(out, field, WIRE_VARINT);
    put_varint(out, value);
}

fn put_bytes_field(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_tag(out, field, WIRE_LEN);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn tag(&mut self) -> Result<(u32, u64), String> {
        let key = self.varint()?;
        let field = u32::try_from(key >> 3).map_err(|_| "protobuf field number overflow")?;
        if field == 0 {
            return Err("protobuf field number 0".into());
        }
        Ok((field, key & 0x7))
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = *self.buf.get(self.pos).ok_or("truncated protobuf varint")?;
            self.pos += 1;
            if shift == 63 && byte > 1 {
                return Err("protobuf varint overflow".into());
            }
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
            if shift >= 64 {
                return Err("protobuf varint too long".into());
            }
        }
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let len = usize::try_from(self.varint()?).map_err(|_| "protobuf length overflow")?;
        let end = self
            .pos
            .checked_add(len)
            .ok_or("protobuf length overflow")?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or("truncated protobuf bytes")?;
        self.pos = end;
        Ok(slice)
    }

    fn string(&mut self) -> Result<String, String> {
        let bytes = self.bytes()?;
        std::str::from_utf8(bytes)
            .map(String::from)
            .map_err(|_| "non-UTF-8 protobuf string".into())
    }

    fn skip(&mut self, wire: u64) -> Result<(), String> {
        match wire {
            WIRE_VARINT => {
                let _ = self.varint()?;
                Ok(())
            }
            WIRE_I64 => self.advance(8),
            WIRE_LEN => {
                let _ = self.bytes()?;
                Ok(())
            }
            WIRE_I32 => self.advance(4),
            other => Err(format!("unsupported protobuf wire type {other}")),
        }
    }

    fn advance(&mut self, n: usize) -> Result<(), String> {
        let end = self.pos.checked_add(n).ok_or("protobuf skip overflow")?;
        if end > self.buf.len() {
            return Err("truncated protobuf fixed field".into());
        }
        self.pos = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zigzag32(v: i32) -> u64 {
        u64::from(((v << 1) ^ (v >> 31)) as u32)
    }

    #[test]
    fn decodes_replies_with_zigzag_and_unknown_fields_skipped() {
        // Build a Reply.Inspect with unknown varint, i64, i32, and len fields
        // interspersed, plus a PaneInfo carrying negative sint32 exited = -9.
        let mut pane = Vec::new();
        put_varint_field(&mut pane, 1, 42);
        put_bytes_field(&mut pane, 2, b"/bin/zsh"); // unknown string field
        put_varint_field(&mut pane, 5, 120);
        put_varint_field(&mut pane, 6, 40);
        put_varint_field(&mut pane, 7, 1920);
        put_varint_field(&mut pane, 8, 1280);
        put_tag(&mut pane, 9, WIRE_VARINT);
        put_varint(&mut pane, zigzag32(-9));
        // unknown fixed64 (field 99) and fixed32 (field 100)
        put_tag(&mut pane, 99, WIRE_I64);
        pane.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        put_tag(&mut pane, 100, WIRE_I32);
        pane.extend_from_slice(&[9, 10, 11, 12]);

        let mut inspect = Vec::new();
        put_varint_field(&mut inspect, 1, 7);
        put_bytes_field(&mut inspect, 2, br#"{"tabs":[]}"#);
        put_bytes_field(&mut inspect, 3, &pane);
        put_varint_field(&mut inspect, 5, 19);
        put_bytes_field(&mut inspect, 77, b"future-field");

        let frame = wrap_submessage(11, &inspect);
        assert_eq!(
            decode_reply(&frame).unwrap(),
            Reply::Inspect(Inspect {
                id: 7,
                layout: Some(r#"{"tabs":[]}"#.into()),
                panes: vec![PaneInfo {
                    pane: 42,
                    cols: 120,
                    rows: 40,
                    width: 1920,
                    height: 1280,
                    exited: Some(-9),
                }],
                revision: 19,
            })
        );

        // Exited status 0 is still encoded as optional present (tag + varint 0).
        let mut pane0 = Vec::new();
        put_varint_field(&mut pane0, 1, 9);
        put_tag(&mut pane0, 9, WIRE_VARINT);
        put_varint(&mut pane0, zigzag32(0));
        let mut inspect0 = Vec::new();
        put_bytes_field(&mut inspect0, 3, &pane0);
        let Reply::Inspect(decoded) = decode_reply(&wrap_submessage(11, &inspect0)).unwrap() else {
            panic!("expected inspect");
        };
        assert_eq!(decoded.panes[0].exited, Some(0));

        // Unknown Reply oneof variant decodes as Reply::Unknown cleanly.
        let unknown = wrap_submessage(999, b"future");
        assert_eq!(decode_reply(&unknown).unwrap(), Reply::Unknown);
    }

    #[test]
    fn encodes_swap_layout_and_spawn_with_expected_wire_tags() {
        let swap = encode_swap_layout(3, 12, "{}");
        // outer tag = (74 << 3) | 2 = 594 -> varint [0xd2, 0x04]
        assert_eq!(&swap[..2], &[0xd2, 0x04]);

        let args = vec!["attach".into(), "--pane".into(), "1-abc".into()];
        let spawn = encode_spawn(&Spawn {
            pane: 100,
            cwd: "/tmp",
            program: "/usr/bin/env",
            args: &args,
            cols: 80,
            rows: 24,
            keep_open: false,
        });
        // outer tag = (2 << 3) | 2 = 0x12
        assert_eq!(spawn[0], 0x12);
    }
}
