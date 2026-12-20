//! The config: the user's `init.lua`, run in a child process of the daemon's
//! own binary, and what it returned, checked by the daemon (ADR 0007, #93).
//!
//! [`run`] starts the child and waits for its answer; [`check`] reads the
//! answer with the daemon's own rules; [`choose`] does both. The child's
//! side is [`child::main`], behind the hidden `config-child` command.

mod api;
pub mod builtin;
pub mod check;
pub mod child;
mod runner;
pub mod show;
pub mod tree;
pub mod types;
pub mod wire;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use builtin::BuiltinTable;
pub use check::{Builtin, Capability, Choice, Chosen, Pair, Problem, Problems, Provider, check};
pub use runner::{Failure, MAX_PRINTED, Outcome, Spawn, run};
pub use wire::{Answer, Attach, Request};

use crate::name::{NAME, upper};

/// The time a config has to answer.
pub const TIME: Duration = Duration::from_secs(3);

/// What running the config and checking its answer came to, for the file
/// named `file`, such as `init.lua`.
pub fn choose(outcome: &Outcome, file: &str) -> Result<Chosen, Problems> {
    match &outcome.answer {
        Ok(answer) => check(answer, file),
        Err(failure) => Err(check::failed(failure.message(file))),
    }
}

/// What the built-in default names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultName {
    /// Rex's, by its name.
    Rex,
    /// A built-in table.
    Table(BuiltinTable),
}

impl DefaultName {
    /// Its name, as `provider()` would return it.
    pub fn name(self) -> &'static str {
        match self {
            DefaultName::Rex => Builtin::Rex.name(),
            DefaultName::Table(table) => table.name(),
        }
    }

    /// What choosing it is.
    pub fn choice(name: Option<DefaultName>) -> Choice {
        match name {
            Some(DefaultName::Rex) => Choice::Builtin(Builtin::Rex),
            Some(DefaultName::Table(table)) => Choice::Whole(table.provider()),
            None => Choice::None,
        }
    }
}

/// What a multiplexer's `inside` proof said of an attach: whether its
/// terminal is directly one of the multiplexer's panes, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proof {
    pub ok: bool,
    pub why: String,
}

/// What the built-in default came to: the built-ins the environment
/// names, in order, the `inside` proofs it ran, and what it chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defaulted {
    pub named: Vec<DefaultName>,
    pub proofs: Vec<(BuiltinTable, Proof)>,
    pub chose: Option<DefaultName>,
}

impl Defaulted {
    /// What it chose.
    pub fn choice(&self) -> Choice {
        DefaultName::choice(self.chose)
    }
}

/// The built-ins an environment names, from its variables only, the
/// multiplexers in proving order, then Rex: tmux when `TERM_PROGRAM` is
/// `tmux` and `TMUX` is set and not empty, herdr when `TERM_PROGRAM` is
/// `herdr` and `HERDR_SOCKET_PATH` is set and not empty, zellij when
/// `ZELLIJ` is set and `ZELLIJ_PANE_ID` set and not empty, the Herdr app
/// when `HC_TERMINAL_ID` and `HC_TERMINAL_SOCKET` are set and not empty
/// (never by `TERM_PROGRAM`, which its terminals set to `ghostty`), Tern
/// when `TERM_PROGRAM` is `tern`, `TERN_PANE` and `TERN_PANE_SOCKET` are
/// set and not empty, and `TERN_WINDOW_KEY` is set (empty string allowed
/// for the first Tern window), Rex when `REX_SERVER` and either
/// `REX_BLOCK` or `REX_SESSION` are set, even if empty. A multiplexer's
/// panes inherit whatever started its server, so several may be named.
pub fn named(var: impl Fn(&str) -> Option<Vec<u8>>) -> Vec<DefaultName> {
    let mut named = Vec::new();
    if var("TERM_PROGRAM").as_deref() == Some(b"tmux") && var("TMUX").is_some_and(|t| !t.is_empty())
    {
        named.push(DefaultName::Table(BuiltinTable::Tmux));
    }
    if var("TERM_PROGRAM").as_deref() == Some(b"herdr")
        && var("HERDR_SOCKET_PATH").is_some_and(|s| !s.is_empty())
    {
        named.push(DefaultName::Table(BuiltinTable::Herdr));
    }
    if var("ZELLIJ").is_some() && var("ZELLIJ_PANE_ID").is_some_and(|p| !p.is_empty()) {
        named.push(DefaultName::Table(BuiltinTable::Zellij));
    }
    let set = |name: &str| var(name).is_some_and(|v| !v.is_empty());
    if set("HC_TERMINAL_ID") && set("HC_TERMINAL_SOCKET") {
        named.push(DefaultName::Table(BuiltinTable::HerdrApp));
    }
    if var("TERM_PROGRAM").as_deref() == Some(b"tern")
        && set("TERN_PANE")
        && set("TERN_PANE_SOCKET")
        && var("TERN_WINDOW_KEY").is_some()
    {
        named.push(DefaultName::Table(BuiltinTable::Tern));
    }
    if var("REX_SERVER").is_some() && (var("REX_BLOCK").is_some() || var("REX_SESSION").is_some()) {
        named.push(DefaultName::Rex);
    }
    named
}

/// Whether the default, on environment `var`, runs any `inside` proof:
/// only when it names several built-ins.
pub fn proves(var: impl Fn(&str) -> Option<Vec<u8>>) -> bool {
    named(var).len() > 1
}

/// The built-in default (#93 decision 27, as SPI-1126 and SPI-1135 amend
/// it), on an environment `var`: the one built-in it names, running
/// nothing; when it names several, the first multiplexer whose `inside`
/// proof, asked through `prove` in order, proves, else Rex if named, else
/// none. Rex is never proven here: its `find` proves it. The daemon's own
/// default and the config's `<name>.default` both use it.
pub fn default_of(
    var: impl Fn(&str) -> Option<Vec<u8>>,
    mut prove: impl FnMut(BuiltinTable) -> Proof,
) -> Defaulted {
    let named = named(var);
    let mut proofs = Vec::new();
    let chose = match named.as_slice() {
        [] => None,
        [one] => Some(*one),
        several => {
            let mut proven = None;
            for name in several {
                let DefaultName::Table(table) = *name else {
                    continue;
                };
                let proof = prove(table);
                let ok = proof.ok;
                proofs.push((table, proof));
                if ok {
                    proven = Some(*name);
                    break;
                }
            }
            proven.or_else(|| {
                several
                    .contains(&DefaultName::Rex)
                    .then_some(DefaultName::Rex)
            })
        }
    };
    Defaulted {
        named,
        proofs,
        chose,
    }
}

/// `attach`'s environment, as a lookup.
pub fn env_of(attach: &Attach) -> impl Fn(&str) -> Option<Vec<u8>> + '_ {
    |name: &str| {
        attach
            .env
            .iter()
            .find(|(k, _)| k == name.as_bytes())
            .map(|(_, v)| v.clone())
    }
}

/// The built-in default for `attach`, its proofs the real ones, each cut
/// at [`INSIDE_TIME`]: as the config's `<name>.default` and the daemon's
/// default with no config file run it.
pub fn default(attach: &Attach) -> Defaulted {
    default_of(env_of(attach), |table| {
        crate::providers::builtin::inside(table, attach)
    })
}

/// The time an `inside` proof has to answer.
pub const INSIDE_TIME: Duration = Duration::from_millis(500);

/// The config file's name, unless `$<NAME>_CONFIG` names another.
pub const FILE_NAME: &str = "init.lua";

/// `$<NAME>_CONFIG`'s name.
pub fn config_var() -> String {
    format!("{}_CONFIG", upper())
}

/// The config file, as the daemon finds it (#94 decisions 33 and 39):
/// `$<NAME>_CONFIG`, made absolute against `cwd`, else
/// `$XDG_CONFIG_HOME/<name>/init.lua`, else `~/.config/<name>/init.lua`.
/// Empty variables count as unset, and a relative `XDG_CONFIG_HOME` is
/// ignored. None without `HOME`.
pub fn default_file(var: impl Fn(&str) -> Option<OsString>, cwd: &Path) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|v| !v.is_empty());
    if let Some(file) = set(&config_var()) {
        return Some(cwd.join(file));
    }
    let base = match set("XDG_CONFIG_HOME").map(PathBuf::from) {
        Some(xdg) if xdg.is_absolute() => xdg,
        _ => PathBuf::from(set("HOME")?).join(".config"),
    };
    Some(base.join(NAME).join(FILE_NAME))
}
