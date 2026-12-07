//! Splits a byte stream back into whole msgpack messages.

use super::msgpack::{self, Decoder, Token};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum Error {
    /// The bytes aren't msgpack.
    InvalidByte,
    /// Nested deeper than `Framer` follows.
    TooDeep,
}

impl From<msgpack::Error> for Error {
    fn from(e: msgpack::Error) -> Self {
        match e {
            msgpack::Error::InvalidByte => Error::InvalidByte,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Default)]
pub(crate) struct Framer {
    /// Bytes received: handed-out messages, then ones not yet handed out.
    pub buf: Vec<u8>,
    /// Offset of the first byte not yet handed out.
    start: usize,
}

impl Framer {
    /// Adds bytes read from the stream. Invalidates messages from `next`.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        // drop handed-out messages
        self.buf.drain(..self.start);
        self.start = 0;

        self.buf.extend_from_slice(bytes);
    }

    /// The next whole message, or None until more is fed. Valid until `feed`.
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn next(&mut self) -> Result<Option<&[u8]>, Error> {
        let rest = &self.buf[self.start..];
        if rest.is_empty() {
            return Ok(None);
        }
        let Some(end) = message_end(rest)? else {
            return Ok(None);
        };
        let start = self.start;
        self.start += end;
        Ok(Some(&self.buf[start..start + end]))
    }
}

/// Length of the first whole msgpack value in `bytes`, or None if it's cut off.
fn message_end(bytes: &[u8]) -> Result<Option<usize>, Error> {
    let mut d = Decoder::of(bytes);

    // values still owed at each open level; the message itself is one
    let mut stack = [0u64; 32];
    stack[0] = 1;
    let mut depth: usize = 1;
    // bytes still owed for the current str, bin or ext
    let mut owed: u32 = 0;

    while let Some(token) = d.next()? {
        if let Token::Chunk(c) = token {
            owed -= c.len() as u32;
        } else {
            stack[depth - 1] -= 1;
            match token {
                Token::Array(n) if n > 0 => push(&mut stack, &mut depth, n as u64)?,
                // u64 so n * 2 can't overflow
                Token::Map(n) if n > 0 => push(&mut stack, &mut depth, n as u64 * 2)?,
                Token::Str(len) | Token::Bin(len) => owed = len,
                Token::Ext(e) => owed = e.len,
                _ => {}
            }
        }
        while depth > 0 && stack[depth - 1] == 0 {
            depth -= 1;
        }
        if depth == 0 && owed == 0 {
            return Ok(Some(bytes.len() - d.input.len()));
        }
    }
    Ok(None)
}

/// Opens a level owing `n` values.
fn push(stack: &mut [u64; 32], depth: &mut usize, n: u64) -> Result<(), Error> {
    if *depth == stack.len() {
        return Err(Error::TooDeep);
    }
    stack[*depth] = n;
    *depth += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neovims_api_info_in_random_pieces() {
        let data: &[u8] = include_bytes!("testdata/nvim_get_api_info.mpack");
        // xorshift, seeded, so the pieces are the same every run
        let mut state: u64 = 1;
        let mut random = |max: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            1 + (state % max as u64) as usize
        };
        for _ in 0..50 {
            let mut f = Framer::default();
            let mut off = 0;
            while off < data.len() {
                let n = (data.len() - off).min(random(500));
                f.feed(&data[off..off + n]);
                off += n;
                if off < data.len() {
                    assert_eq!(f.next().unwrap(), None);
                }
            }
            assert_eq!(f.next().unwrap(), Some(data));
            assert_eq!(f.next().unwrap(), None);
        }
    }
}
