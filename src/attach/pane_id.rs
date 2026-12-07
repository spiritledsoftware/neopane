//! Pane ids, such as `12-k3j9x2qpa8`: a number and a random token. The
//! daemon mints them and remembers each, to answer an attach that names one.

use std::collections::HashMap;
use std::fmt;

use super::message::Refusal;

const TOKEN_LEN: usize = 10;
const ALPHABET: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// A pane's id: `^(0|[1-9][0-9]*)-[a-z0-9]{10}$`, the number fitting a
/// `u32`. The token isn't a secret: the peer check authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneId {
    pub number: u32,
    token: [u8; TOKEN_LEN],
}

impl PaneId {
    pub fn parse(s: &str) -> Option<Self> {
        let (number, token) = s.split_once('-')?;
        let digits_ok = !number.is_empty()
            && number.bytes().all(|b| b.is_ascii_digit())
            && (number == "0" || !number.starts_with('0'));
        if !digits_ok {
            return None;
        }
        let token: [u8; TOKEN_LEN] = token.as_bytes().try_into().ok()?;
        if !token.iter().all(|b| ALPHABET.contains(b)) {
            return None;
        }
        Some(PaneId {
            number: number.parse().ok()?,
            token,
        })
    }

    /// A pane id numbered 0, which no daemon mints, with a fresh token:
    /// `provider check`'s, for the attach it plays (#93 decision 30).
    pub fn unnumbered() -> PaneId {
        PaneId {
            number: 0,
            token: token(),
        }
    }

    /// The token, which the pane title uses.
    pub fn token(&self) -> &str {
        std::str::from_utf8(&self.token).expect("tokens are ASCII")
    }
}

impl fmt::Display for PaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.number, self.token())
    }
}

/// A fresh token from the OS random source.
fn token() -> [u8; TOKEN_LEN] {
    let mut out = [0u8; TOKEN_LEN];
    let mut filled = 0;
    while filled < TOKEN_LEN {
        let mut bytes = [0u8; 32];
        crate::util::random(&mut bytes);
        // 252 is the largest multiple of 36 that fits: no letter is likelier
        for b in bytes.into_iter().filter(|&b| b < 252) {
            if filled == TOKEN_LEN {
                break;
            }
            out[filled] = ALPHABET[(b % 36) as usize];
            filled += 1;
        }
    }
    out
}

/// Where a minted id stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Waiting for its attach.
    Minted,
    Taken,
    Expired,
}

/// Every id a daemon minted, numbered from 1 and never reused.
#[derive(Debug)]
pub struct PaneIdRegistry {
    last: u32,
    ids: HashMap<u32, ([u8; TOKEN_LEN], State)>,
}

impl Default for PaneIdRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl PaneIdRegistry {
    pub fn new() -> Self {
        PaneIdRegistry {
            last: 0,
            ids: HashMap::new(),
        }
    }

    /// A new id, good for one attach. Panics past `u32::MAX` ids.
    pub fn mint(&mut self) -> PaneId {
        self.last = self.last.checked_add(1).expect("pane ids ran out");
        let id = PaneId {
            number: self.last,
            token: token(),
        };
        self.ids.insert(id.number, (id.token, State::Minted));
        id
    }

    /// An attach takes `id`, or is refused: an id never minted (or with
    /// another token), one already taken, or one expired.
    pub fn take(&mut self, id: &PaneId) -> Result<(), Refusal> {
        self.check(id)?;
        if let Some((_, state)) = self.ids.get_mut(&id.number) {
            *state = State::Taken;
        }
        Ok(())
    }

    /// Whether an attach could take `id` now, without taking it.
    pub fn check(&self, id: &PaneId) -> Result<(), Refusal> {
        match self.ids.get(&id.number) {
            Some((token, state)) if *token == id.token => match *state {
                State::Minted => Ok(()),
                State::Taken => Err(Refusal::PaneTaken),
                State::Expired => Err(Refusal::PaneExpired),
            },
            _ => Err(Refusal::PaneUnknown),
        }
    }

    /// `id` is good for no attach: its timeout ran out, or nothing wants
    /// its pane. A taken id stays taken.
    pub fn expire(&mut self, id: &PaneId) {
        if let Some((token, state)) = self.ids.get_mut(&id.number)
            && *token == id.token
            && *state == State::Minted
        {
            *state = State::Expired;
        }
    }
}
