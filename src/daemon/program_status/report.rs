//! One Program Status Protocol report (OSC 7501, spec rev 0.4), read from
//! the body a terminal buffer's program sent, checked against the spec's
//! rules and limits, and written back in a fixed order: never the bytes
//! the program sent.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// The most bytes a whole sequence holds, `OSC` through `ST`.
pub(crate) const SEQUENCE_LIMIT: usize = 4096;
/// `ESC ] 7501 ;`.
const INTRO: &[u8] = b"\x1b]7501;";
/// `ESC \`, the `ST` a status record is written with.
const ST: &[u8] = b"\x1b\\";

const KEY_LIMIT: usize = 16;
const ID_LIMIT: usize = 128;
const ID_DEPTH: usize = 8;
const SEGMENT_LIMIT: usize = 32;
/// Encoded, then decoded.
const TITLE_LIMITS: (usize, usize) = (256, 192);
const MSG_LIMITS: (usize, usize) = (2732, 2048);

/// A status record's state; `clear` isn't one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Working => "working",
            State::Done => "done",
            State::Blocked => "blocked",
            State::Error => "error",
        }
    }

    /// How pressing it is, for a Neovim pane's root record: blocked, then
    /// working, error, done, idle.
    pub(crate) fn rank(self) -> u8 {
        match self {
            State::Blocked => 4,
            State::Working => 3,
            State::Error => 2,
            State::Done => 1,
            State::Idle => 0,
        }
    }

    /// Whether the program's exit or a new prompt drops it: all but done
    /// and error.
    pub(crate) fn ends_with_program(self) -> bool {
        !matches!(self, State::Done | State::Error)
    }
}

/// One status record: the keys of the last report for its id, those the
/// spec's rules keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Record {
    pub state: State,
    pub kind: Option<&'static str>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    /// Base64, as sent.
    pub title: Option<String>,
    pub msg: Option<String>,
    /// Keys the spec doesn't name, well formed, sorted.
    pub other: BTreeMap<String, String>,
}

/// What one report does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// Replaces its record.
    Set(Record),
    /// Removes its record and every record beneath it; with no id, every
    /// record.
    Clear,
}

/// One report, as the spec reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Report {
    /// None for the root record.
    pub id: Option<String>,
    pub change: Change,
}

/// Reads `body`, what follows `OSC 7501 ;`. None for a report the spec
/// ignores or discards whole.
pub(crate) fn parse(body: &[u8]) -> Option<Report> {
    // the shortest `ST` is BEL, one byte
    if INTRO.len() + body.len() + 1 > SEQUENCE_LIMIT {
        return None;
    }
    let mut pairs: BTreeMap<&str, &str> = BTreeMap::new();
    for pair in body.split(|&b| b == b':') {
        let Some(eq) = pair.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = pair[..eq].trim_ascii();
        let value = pair[eq + 1..].trim_ascii();
        if key.len() > KEY_LIMIT {
            return None;
        }
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            continue;
        }
        if !value.iter().all(|&b| is_value_byte(b)) {
            // a bad id, even outside the value set, ignores the report: a
            // clear never falls back to clearing everything
            if key == b"id" {
                return None;
            }
            continue;
        }
        // all ASCII, checked above
        let key = std::str::from_utf8(key).unwrap();
        let value = std::str::from_utf8(value).unwrap();
        pairs.insert(key, value);
    }
    let state = match pairs.remove("state")? {
        "idle" => Some(State::Idle),
        "working" => Some(State::Working),
        "done" => Some(State::Done),
        "blocked" => Some(State::Blocked),
        "error" => Some(State::Error),
        "clear" => None,
        _ => return None,
    };
    let id = match pairs.remove("id") {
        Some(id) if is_id(id) => Some(id.to_string()),
        Some(_) => return None,
        None => None,
    };
    let title = text(pairs.remove("title"), TITLE_LIMITS)?;
    let msg = text(pairs.remove("msg"), MSG_LIMITS)?;
    let kind = pairs.remove("kind");
    let progress = pairs.remove("progress");
    let app = pairs.remove("app");
    let Some(state) = state else {
        return Some(Report {
            id,
            change: Change::Clear,
        });
    };
    let kind = kind.filter(|_| state == State::Blocked).and_then(|k| {
        ["permission", "question", "auth"]
            .into_iter()
            .find(|&n| n == k)
    });
    let progress = progress
        .filter(|_| matches!(state, State::Working | State::Blocked))
        .filter(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|p| p.parse::<u8>().ok())
        .filter(|&p| p <= 100);
    let app = app.filter(|a| is_segment(a)).map(str::to_string);
    let other = pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    Some(Report {
        id,
        change: Change::Set(Record {
            state,
            kind,
            progress,
            app,
            title,
            msg,
            other,
        }),
    })
}

/// A byte of the spec's value set, `[A-Za-z0-9_.,+/=-]`.
fn is_value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b)
}

/// `[A-Za-z0-9_.+-]{1,32}`: an id's segment, or an `app`.
fn is_segment(s: &str) -> bool {
    (1..=SEGMENT_LIMIT).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
}

/// Whether `id` is an id the spec takes: segments joined by `/`, 128 bytes
/// at most, 8 deep at most.
pub(crate) fn is_id(id: &str) -> bool {
    id.len() <= ID_LIMIT && id.split('/').count() <= ID_DEPTH && id.split('/').all(is_segment)
}

/// A `title` or `msg` value checked against `limits`, encoded then
/// decoded: Some(None) if absent, None to discard the report.
fn text(value: Option<&str>, limits: (usize, usize)) -> Option<Option<String>> {
    let Some(v) = value else {
        return Some(None);
    };
    if v.len() > limits.0 {
        return None;
    }
    const BASE64: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let decoded = BASE64.decode(v).ok()?;
    if decoded.len() > limits.1 {
        return None;
    }
    let text = std::str::from_utf8(&decoded).ok()?;
    if text
        .chars()
        .any(|c| matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
    {
        return None;
    }
    Some(Some(v.to_string()))
}

impl Record {
    /// Its report's body, under `id` (None for the root record): its keys
    /// in a fixed order, those the spec doesn't name last, sorted.
    pub(crate) fn body(&self, id: Option<&str>) -> String {
        let mut out = format!("state={}", self.state.name());
        let mut add = |k: &str, v: &str| {
            out.push(':');
            out.push_str(k);
            out.push('=');
            out.push_str(v);
        };
        if let Some(id) = id {
            add("id", id);
        }
        if let Some(k) = self.kind {
            add("kind", k);
        }
        if let Some(p) = self.progress {
            add("progress", &p.to_string());
        }
        if let Some(a) = &self.app {
            add("app", a);
        }
        if let Some(t) = &self.title {
            add("title", t);
        }
        if let Some(m) = &self.msg {
            add("msg", m);
        }
        for (k, v) in &self.other {
            add(k, v);
        }
        out
    }
}

/// The report of `body`, a whole sequence, `ST` being `ESC \`.
pub(crate) fn sequence(body: &str) -> Vec<u8> {
    [INTRO, body.as_bytes(), ST].concat()
}

/// The body that clears record `id` and every record beneath it; with no
/// id, every record.
pub(crate) fn clear_body(id: Option<&str>) -> String {
    match id {
        Some(id) => format!("state=clear:id={id}"),
        None => "state=clear".to_string(),
    }
}

/// Whether `body`'s whole sequence fits the spec's limit.
pub(crate) fn fits(body: &str) -> bool {
    INTRO.len() + body.len() + ST.len() <= SEQUENCE_LIMIT
}
