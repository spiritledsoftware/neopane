//! A minimal RFC 6455 WebSocket client: the handshake and framing, no I/O.
//! No extensions, so no compression.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// What can go wrong in the handshake or in framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    NotUpgraded,
    UnexpectedExtension,
    BadAccept,
    BadProtocol,
    ReservedBits,
    MaskedFrame,
    BadControlFrame,
    MessageTooLarge,
    UnfinishedMessage,
    UnexpectedContinuation,
    BinaryMessage,
    BadOpcode,
    InvalidUtf8,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

pub(crate) struct WebSocket {
    /// Bytes received: handed-out frames, then ones not yet parsed.
    pub buf: Vec<u8>,
    /// Offset of the first frame not yet parsed.
    pub pos: usize,
    /// A fragmented message being joined in place in `buf`.
    joined: Option<Joined>,
    /// Largest message accepted, in bytes.
    pub max_message: usize,
}

impl Default for WebSocket {
    fn default() -> Self {
        WebSocket {
            buf: Vec::new(),
            pos: 0,
            joined: None,
            max_message: 1 << 20,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Joined {
    start: usize,
    len: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Opcode {
    Continuation = 0,
    Text = 1,
    Binary = 2,
    Close = 8,
    Ping = 9,
    Pong = 10,
}

impl Opcode {
    /// The opcode for a 4-bit value, or `None` for one that isn't defined.
    fn from_u4(n: u8) -> Option<Opcode> {
        Some(match n {
            0 => Opcode::Continuation,
            1 => Opcode::Text,
            2 => Opcode::Binary,
            8 => Opcode::Close,
            9 => Opcode::Ping,
            10 => Opcode::Pong,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Message<'a> {
    Text(&'a str),
    Ping(&'a [u8]),
    Pong(&'a [u8]),
    Close(Close),
}

/// A close frame. (`reason` is owned, not a slice of the buffer, so a close
/// can outlive the next `feed`.)
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Close {
    /// None when the frame had no body.
    pub code: Option<u16>,
    pub reason: Vec<u8>,
}

/// A parsed frame, as ranges of `buf`; see `WebSocket::parse`.
enum Parsed {
    Text(usize, usize),
    Ping(usize, usize),
    Pong(usize, usize),
    Close(Option<u16>, usize, usize),
}

impl WebSocket {
    /// Adds bytes read from the socket. Invalidates messages from `next`.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        // drop parsed frames, keeping a message still being joined
        let drop = match self.joined {
            Some(j) => j.start,
            None => self.pos,
        };
        self.buf.drain(..drop);
        self.pos -= drop;
        if let Some(j) = &mut self.joined {
            j.start = 0;
        }

        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, or None until more is fed. Valid until `next` or `feed`.
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn next(&mut self) -> Result<Option<Message<'_>>, Error> {
        // (the parsing loop yields ranges, so the borrow handed out starts
        // only after it)
        let Some(parsed) = self.parse()? else {
            return Ok(None);
        };
        Ok(Some(match parsed {
            Parsed::Text(start, len) => Message::Text(check_utf8(&self.buf[start..][..len])?),
            Parsed::Ping(start, len) => Message::Ping(&self.buf[start..][..len]),
            Parsed::Pong(start, len) => Message::Pong(&self.buf[start..][..len]),
            Parsed::Close(code, start, len) => Message::Close(Close {
                code,
                reason: self.buf[start..][..len].to_vec(),
            }),
        }))
    }

    /// Reads frames until one is a whole message.
    fn parse(&mut self) -> Result<Option<Parsed>, Error> {
        loop {
            let rest = &self.buf[self.pos..];
            if rest.len() < 2 {
                return Ok(None);
            }
            let fin = rest[0] & 0x80 != 0;
            if rest[0] & 0x70 != 0 {
                return Err(Error::ReservedBits);
            }
            let nibble = rest[0] & 0x0f;
            let opcode = Opcode::from_u4(nibble);
            // servers never mask
            if rest[1] & 0x80 != 0 {
                return Err(Error::MaskedFrame);
            }

            let len7 = rest[1] & 0x7f;
            let header: usize = match len7 {
                126 => 4,
                127 => 10,
                _ => 2,
            };
            if rest.len() < header {
                return Ok(None);
            }
            let len: u64 = match len7 {
                126 => u16::from_be_bytes([rest[2], rest[3]]) as u64,
                127 => u64::from_be_bytes(rest[2..10].try_into().unwrap()),
                _ => len7 as u64,
            };
            let is_control = nibble >= 8;
            if is_control && (!fin || len > 125) {
                return Err(Error::BadControlFrame);
            }
            let so_far = self.joined.map_or(0, |j| j.len);
            if len > (self.max_message - so_far) as u64 {
                return Err(Error::MessageTooLarge);
            }
            let n = len as usize;
            if rest.len() - header < n {
                return Ok(None);
            }

            let start = self.pos + header;
            self.pos = start + n;

            match opcode {
                Some(Opcode::Text) => {
                    if self.joined.is_some() {
                        return Err(Error::UnfinishedMessage);
                    }
                    if fin {
                        return Ok(Some(Parsed::Text(start, n)));
                    }
                    self.joined = Some(Joined { start, len: n });
                }
                Some(Opcode::Continuation) => {
                    let Some(j) = &mut self.joined else {
                        return Err(Error::UnexpectedContinuation);
                    };
                    // joined data always sits before this frame
                    self.buf.copy_within(start..start + n, j.start + j.len);
                    j.len += n;
                    if fin {
                        let (jstart, jlen) = (j.start, j.len);
                        self.joined = None;
                        return Ok(Some(Parsed::Text(jstart, jlen)));
                    }
                }
                Some(Opcode::Ping) => return Ok(Some(Parsed::Ping(start, n))),
                Some(Opcode::Pong) => return Ok(Some(Parsed::Pong(start, n))),
                Some(Opcode::Close) => {
                    if n == 1 {
                        return Err(Error::BadControlFrame);
                    }
                    if n == 0 {
                        return Ok(Some(Parsed::Close(None, start, 0)));
                    }
                    let code = u16::from_be_bytes([self.buf[start], self.buf[start + 1]]);
                    return Ok(Some(Parsed::Close(Some(code), start + 2, n - 2)));
                }
                Some(Opcode::Binary) => return Err(Error::BinaryMessage),
                None => return Err(Error::BadOpcode),
            }
        }
    }
}

fn check_utf8(text: &[u8]) -> Result<&str, Error> {
    std::str::from_utf8(text).map_err(|_| Error::InvalidUtf8)
}

/// A `Sec-WebSocket-Key`: 16 random bytes in base64.
pub(crate) type Key = [u8; 24];

pub(crate) fn new_key() -> Key {
    let mut nonce = [0u8; 16];
    crate::util::random(&mut nonce);
    let mut key = [0u8; 24];
    STANDARD
        .encode_slice(nonce, &mut key)
        .expect("16 bytes encode to 24");
    key
}

/// The `Sec-WebSocket-Accept` a server must answer `key` with.
pub(crate) fn accept_for(key: &Key) -> [u8; 28] {
    let mut h = sha1_smol::Sha1::new();
    h.update(key);
    h.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let digest = h.digest().bytes();
    let mut accept = [0u8; 28];
    STANDARD
        .encode_slice(digest, &mut accept)
        .expect("20 bytes encode to 28");
    accept
}

/// Writes the HTTP upgrade request.
pub(crate) fn write_request(w: &mut Vec<u8>, host: &str, path: &str, protocol: &str, key: &Key) {
    let key = String::from_utf8_lossy(key);
    w.extend_from_slice(
        format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: {protocol}\r\n\
             \r\n"
        )
        .as_bytes(),
    );
}

/// Length of the response head through its blank line, or None if it's cut off.
pub(crate) fn head_end(bytes: &[u8]) -> Option<usize> {
    let i = bytes.windows(4).position(|w| w == b"\r\n\r\n")?;
    Some(i + 4)
}

/// `bytes` without leading and trailing spaces and tabs.
fn trim_blanks(mut bytes: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = bytes {
        bytes = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = bytes {
        bytes = rest;
    }
    bytes
}

/// Checks the server's response head: 101, the accept, and the subprotocol.
pub(crate) fn check_response(head: &[u8], key: &Key, protocol: &str) -> Result<(), Error> {
    // split on "\r\n"
    let mut lines = Vec::new();
    let mut from = 0;
    while let Some(i) = head[from..].windows(2).position(|w| w == b"\r\n") {
        lines.push(&head[from..from + i]);
        from += i + 2;
    }
    lines.push(&head[from..]);
    let mut lines = lines.into_iter();

    let status = lines.next().unwrap();
    if !status.starts_with(b"HTTP/1.1 101") {
        return Err(Error::NotUpgraded);
    }

    let mut upgrade = false;
    let mut accepted = false;
    let mut chosen = false;
    for line in lines {
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let name = &line[..colon];
        let value = trim_blanks(&line[colon + 1..]);
        if name.eq_ignore_ascii_case(b"upgrade") {
            upgrade = value.eq_ignore_ascii_case(b"websocket");
        } else if name.eq_ignore_ascii_case(b"sec-websocket-accept") {
            accepted = value == accept_for(key);
        } else if name.eq_ignore_ascii_case(b"sec-websocket-protocol") {
            chosen = value == protocol.as_bytes();
        } else if name.eq_ignore_ascii_case(b"sec-websocket-extensions") {
            // none were offered
            return Err(Error::UnexpectedExtension);
        }
    }
    if !upgrade {
        return Err(Error::NotUpgraded);
    }
    if !accepted {
        return Err(Error::BadAccept);
    }
    if !chosen {
        return Err(Error::BadProtocol);
    }
    Ok(())
}

/// Writes one masked frame with a random mask. Doesn't flush.
pub(crate) fn write_frame(w: &mut Vec<u8>, opcode: Opcode, payload: &[u8]) {
    let mut mask = [0u8; 4];
    crate::util::random(&mut mask);
    write_frame_masked(w, opcode, payload, mask);
}

/// Writes one final frame masked with `mask`.
pub(crate) fn write_frame_masked(w: &mut Vec<u8>, opcode: Opcode, payload: &[u8], mask: [u8; 4]) {
    w.push(0x80 | opcode as u8);
    if payload.len() < 126 {
        w.push(0x80 | payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        w.push(0x80 | 126);
        w.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        w.push(0x80 | 127);
        w.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    w.extend_from_slice(&mask);
    w.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
}

/// Writes a close frame with `code`. Doesn't flush.
pub(crate) fn write_close(w: &mut Vec<u8>, code: u16) {
    write_frame(w, Opcode::Close, &code.to_be_bytes());
}
