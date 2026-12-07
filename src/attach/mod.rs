//! The attach protocol (ADR 0013): the frames a helper and a daemon speak,
//! their payloads, pane ids and the attach command. `docs/attach-protocol.md`
//! is its reference. Nothing here touches a socket.

mod command;
pub mod frame;
mod message;
mod pane_id;
mod value;

pub use command::{attach_command, attach_json, attach_line, attach_vars, posix_quote};
pub use frame::Frame;
pub use message::{
    Accept, End, Ending, Hello, Message, OpenFile, Purpose, Refusal, Reply, Size, Status, Terminal,
    Transport, UNDO_LIMIT, Wait, env_value,
};
pub use pane_id::{PaneId, PaneIdRegistry};

use crate::name::NAME;

/// The attach protocol version. A helper and a daemon must match exactly,
/// except for status and stop. It changes only when an existing message or
/// field changes meaning.
pub const ATTACH_PROTOCOL_VERSION: i64 = 1;

/// This build, as the hello's `build` and `--version`'s first line:
/// `<name> <Cargo version>`, plus ` (<short commit>[-dirty], <commit date>)`
/// when built from git.
pub fn build() -> &'static str {
    static BUILD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BUILD.get_or_init(|| {
        build_string(
            NAME,
            env!("CARGO_PKG_VERSION"),
            option_env!("BUILD_GIT_COMMIT"),
            option_env!("BUILD_GIT_DATE"),
        )
    })
}

fn build_string(name: &str, version: &str, commit: Option<&str>, date: Option<&str>) -> String {
    match (commit, date) {
        (Some(c), Some(d)) => format!("{name} {version} ({c}, {d})"),
        _ => format!("{name} {version}"),
    }
}

/// A frame or payload that breaks the protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A frame kind that isn't an ASCII letter.
    Kind(u8),
    /// A payload over its kind's limit.
    TooLong { kind: u8, len: u64 },
    /// A connection's first frame isn't a hello.
    NotHello(u8),
    /// A payload that isn't a msgpack map with `str` keys.
    Malformed(&'static str),
    /// A required field is missing.
    Missing(&'static str),
    /// A field has the wrong type or value.
    Invalid(&'static str),
    /// A hello of another attach protocol version.
    Version { v: i64, build: String },
}

impl Error {
    /// What the daemon refuses a hello that fails so with.
    pub fn refusal(&self) -> Refusal {
        match self {
            Error::Version { .. } => Refusal::Version,
            _ => Refusal::Hello,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = |k: u8| char::from(k).escape_default().to_string();
        match self {
            Error::Kind(k) => write!(f, "frame kind {} isn't a letter", kind(*k)),
            Error::TooLong { kind: k, len } => write!(
                f,
                "a {} frame of {len} bytes is over the {} allowed",
                kind(*k),
                frame::limit(*k)
            ),
            Error::NotHello(k) => write!(f, "the first frame is {}, not a hello", kind(*k)),
            Error::Malformed(why) => f.write_str(why),
            Error::Missing(field) => write!(f, "missing field {field}"),
            Error::Invalid(field) => write!(f, "invalid field {field}"),
            Error::Version { v, build } => write!(
                f,
                "{build} speaks attach protocol {v}; {} speaks {ATTACH_PROTOCOL_VERSION}",
                self::build()
            ),
        }
    }
}

impl std::error::Error for Error {}
