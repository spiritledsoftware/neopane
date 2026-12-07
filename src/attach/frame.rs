//! Frames: a kind byte, a big-endian `u32` payload length, then the payload.

use super::Error;

/// Bytes before a frame's payload.
pub const HEADER_LEN: usize = 5;

/// The most a hello's payload may hold: it carries a whole environment.
pub const HELLO_LIMIT: u32 = 4 << 20;

/// The most any other frame's payload may hold. Senders split `i` and `o`
/// to fit.
pub const FRAME_LIMIT: u32 = 64 << 10;

/// One frame. Its kind is an ASCII letter, known or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: u8,
    pub payload: Vec<u8>,
}

/// The most a frame of `kind` may carry.
pub fn limit(kind: u8) -> u32 {
    if kind == b'h' {
        HELLO_LIMIT
    } else {
        FRAME_LIMIT
    }
}

fn check(kind: u8, len: usize) -> Result<(), Error> {
    if !kind.is_ascii_alphabetic() {
        return Err(Error::Kind(kind));
    }
    match u32::try_from(len) {
        Ok(n) if n <= limit(kind) => Ok(()),
        _ => Err(Error::TooLong {
            kind,
            len: len as u64,
        }),
    }
}

impl Frame {
    /// Appends the frame to `out`. Over the limit, nothing is written.
    pub fn encode_into(kind: u8, payload: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        check(kind, payload.len())?;
        out.reserve(HEADER_LEN + payload.len());
        out.push(kind);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        Ok(())
    }

    /// The frame's bytes.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        Self::encode_into(self.kind, &self.payload, &mut out)?;
        Ok(out)
    }

    /// The first frame in `buf` and the bytes it took, or None until all of
    /// it has arrived. A bad kind or an over-long length is an error as soon
    /// as the header is in, so a reader never buffers past the limit.
    pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, Error> {
        let Some(header) = buf.get(..HEADER_LEN) else {
            if let Some(&kind) = buf.first() {
                check(kind, 0)?;
            }
            return Ok(None);
        };
        let kind = header[0];
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        check(kind, len)?;
        let Some(payload) = buf.get(HEADER_LEN..HEADER_LEN + len) else {
            return Ok(None);
        };
        let frame = Frame {
            kind,
            payload: payload.to_vec(),
        };
        Ok(Some((frame, HEADER_LEN + len)))
    }
}

/// Splits `bytes` into `i` or `o` frames of at most `FRAME_LIMIT` each,
/// appended to `out`. Empty `bytes` sends nothing.
pub fn encode_split(kind: u8, bytes: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
    for chunk in bytes.chunks(FRAME_LIMIT as usize) {
        Frame::encode_into(kind, chunk, out)?;
    }
    Ok(())
}
