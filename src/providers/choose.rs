//! Choosing a pane provider for a self-attach (ADR 0007, #87 decisions
//! D5–D7, #92 decisions 24 and 25). The user's config, if there is
//! one, chooses: it runs in the config child, on a thread of its own so the
//! daemon's loop never waits for it (`ConfigRun`), and what it returned is
//! checked by the daemon (`by_config`). With no file, the built-in
//! `<name>.default` chooses, run in the daemon itself (`config::default_of`):
//! the one built-in the attach's environment names, tmux's, herdr's,
//! zellij's, the Herdr app's or Tern's table or Rex, else none; naming several, the
//! multiplexers' `inside` proofs decide, run on a thread of their own
//! (`DefaultRun`). The hint `none` skips both.
//!
//! Choosing Rex only starts connecting to it, which never blocks: the
//! daemon's loop takes the steps, and its `find` confirms the choice.

use std::ffi::OsString;
use std::io::PipeReader;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use super::command::{CommandProvider, Spec, commands_env};
use super::rex::RexProvider;
use crate::attach::env_value;
use crate::config::check::Severity;
use crate::config::{self, Builtin, BuiltinTable, Choice, Problems, Proof};
use crate::daemon::pane::AttachHello;
use crate::daemon::provider::PaneProvider;
use crate::log::{log_info, log_warn};
use crate::name::NAME;

/// An attach's environment: names and values, raw.
pub(crate) type Env = [(Vec<u8>, Vec<u8>)];

/// The hint that skips choosing: `--provider none`, `$<NAME>_PROVIDER=none`.
pub(crate) const HINT_NONE: &str = "none";

/// Opens a connection to the Rex server at a `unix://` URL. Tests fake it.
pub(crate) type Connect = Box<dyn FnMut(&str) -> std::io::Result<UnixStream>>;

/// The `Connect` the daemon runs with.
pub(crate) fn connect() -> Connect {
    Box::new(|url| {
        crate::rex::client::connect_to(url).map_err(|e| match e {
            crate::rex::client::ClientError::Io(e) => e,
            e => std::io::Error::other(e.to_string()),
        })
    })
}

/// What came of choosing.
pub(crate) enum Chosen {
    /// A pane provider, which its `find` still has to confirm, and the time
    /// choosing it took, connecting: the choice's 3 s count it.
    Provider {
        held: Box<dyn PaneProvider>,
        spent: Duration,
    },
    /// None, by design, and why.
    None { why: String },
    /// None: the pane provider chosen can't be started or reached, and why.
    /// A warning in Neovim, unless the built-in default chose it with no
    /// config: a guess, only logged.
    CantStart { why: String },
    /// None: the config failed, or returned something malformed.
    ConfigError,
}

/// A multiplexer's `inside` proof for an attach: the real one is
/// [`builtin::inside`](super::builtin::inside). Tests fake it.
pub(crate) type Prove = Arc<dyn Fn(BuiltinTable, &config::Attach) -> Proof + Send + Sync>;

/// The `Prove` the daemon runs with.
pub(crate) fn prove() -> Prove {
    Arc::new(super::builtin::inside)
}

/// What the built-in default came to for a self-attach.
pub(crate) enum ByDefault {
    /// Chosen at once, from the environment alone.
    Now(Chosen),
    /// Proving, off the daemon's loop: the environment names several
    /// built-ins.
    Proving(DefaultRun),
}

/// Chooses with the built-in default for self-attach `attach` with
/// `hint` (`config::default_of`, the config's own `<name>.default`, so the
/// two never differ). One built-in named, or none, is chosen at once,
/// connecting to Rex through `connect` if that's the choice; several are
/// proved through `prove` on a thread of its own, whose outcome
/// `by_proofs` takes. A table's `{exe}` is `exe`, the daemon's own binary.
pub(crate) fn choose(
    attach: &config::Attach,
    hint: Option<&str>,
    exe: &Path,
    connect: &mut Connect,
    prove: &Prove,
) -> ByDefault {
    if hint == Some(HINT_NONE) {
        return ByDefault::Now(Chosen::None {
            why: format!("the hint is {HINT_NONE}"),
        });
    }
    if config::proves(config::env_of(attach)) {
        return match DefaultRun::start(attach.clone(), prove.clone()) {
            Ok(run) => ByDefault::Proving(run),
            Err(e) => ByDefault::Now(Chosen::None {
                why: format!("the default can't prove which built-in: {e}"),
            }),
        };
    }
    let defaulted = config::default_of(config::env_of(attach), |table| {
        unreachable!("proved {table:?} naming one built-in")
    });
    ByDefault::Now(by_proofs(
        &defaulted,
        &attach.env,
        &attach.cwd,
        exe,
        connect,
    ))
}

/// What the default came to, `defaulted`, for the choosing attach, whose
/// environment is `env` and working directory `cwd`; its proofs go to the
/// log.
pub(crate) fn by_proofs(
    defaulted: &config::Defaulted,
    env: &Env,
    cwd: &[u8],
    exe: &Path,
    connect: &mut Connect,
) -> Chosen {
    for (table, proof) in &defaulted.proofs {
        let said = if proof.ok { "yes" } else { "no" };
        log_info!(
            "{NAME} daemon: the default: inside.{}: {said}, {}",
            table.name(),
            proof.why
        );
    }
    match defaulted.choice() {
        Choice::None if defaulted.named.is_empty() => Chosen::None {
            why: "none of tmux's variables (TERM_PROGRAM=tmux, TMUX), herdr's \
                  (TERM_PROGRAM=herdr, HERDR_SOCKET_PATH), zellij's (ZELLIJ, ZELLIJ_PANE_ID), \
                  the Herdr app's (HC_TERMINAL_ID, HC_TERMINAL_SOCKET), Tern's \
                  (TERM_PROGRAM=tern, TERN_PANE, TERN_PANE_SOCKET, TERN_WINDOW_KEY) or Rex's \
                  (REX_SERVER and REX_BLOCK or REX_SESSION) are set"
                .into(),
        },
        Choice::None => Chosen::None {
            why: "no multiplexer the environment names proved this terminal its pane".into(),
        },
        choice => of_choice(&choice, env, cwd, exe, connect),
    }
}

/// The built-in default proving which built-in a self-attach is in, on a
/// thread of its own, so the daemon's loop never waits for it. Its `fd`
/// turns readable once the outcome is in.
pub(crate) struct DefaultRun {
    /// Its end comes when the thread is done.
    done: PipeReader,
    outcome: mpsc::Receiver<config::Defaulted>,
}

impl DefaultRun {
    /// Starts the default for `attach`, its proofs through `prove`.
    pub(crate) fn start(attach: config::Attach, prove: Prove) -> std::io::Result<Self> {
        let (done, tell_done) = std::io::pipe()?;
        let (tell, outcome) = mpsc::channel();
        std::thread::Builder::new()
            .name("default".into())
            .spawn(move || {
                let defaulted =
                    config::default_of(config::env_of(&attach), |table| prove(table, &attach));
                let _ = tell.send(defaulted);
                // closing it wakes the loop
                drop(tell_done);
            })?;
        Ok(DefaultRun { done, outcome })
    }

    /// What the loop watches: readable once the outcome is in.
    pub(crate) fn fd(&self) -> RawFd {
        self.done.as_raw_fd()
    }

    /// The outcome, once it is in; a thread that failed proved nothing.
    pub(crate) fn outcome(&self) -> Option<config::Defaulted> {
        match self.outcome.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(config::Defaulted {
                named: Vec::new(),
                proofs: Vec::new(),
                chose: None,
            }),
        }
    }
}

/// Starts connecting to the Rex server and Rex session (or Rex block) `env`
/// names. One that can't be reached, as when the variables are stale, means
/// none.
fn start_rex(env: &Env, connect: &mut Connect, since: Instant) -> Chosen {
    let server =
        String::from_utf8_lossy(env_value(env, "REX_SERVER").unwrap_or_default()).into_owned();
    let started = connect(&server).and_then(|stream| {
        let target = crate::providers::rex::target_in(env).map_err(std::io::Error::other)?;
        RexProvider::connecting(stream, target).map_err(|e| std::io::Error::other(e.to_string()))
    });
    match started {
        Ok(rex) => Chosen::Provider {
            held: Box::new(rex),
            spent: since.elapsed(),
        },
        Err(e) => {
            // where, for the log: a warning that long would wait at a prompt
            log_warn!("{NAME} daemon: rex: can't reach Rex at {server}: {e}");
            Chosen::CantStart {
                why: format!("rex: can't reach Rex: {e}"),
            }
        }
    }
}

/// The config file a daemon reads, from its start environment `env` and
/// working directory `cwd` (#94 decisions 33 and 39): `$<NAME>_CONFIG`,
/// made absolute against `cwd`, else `$XDG_CONFIG_HOME/<name>/init.lua`,
/// else `~/.config/<name>/init.lua`. None without `HOME`.
pub(crate) fn config_path(env: &[(OsString, OsString)], cwd: &Path) -> Option<ConfigFile> {
    let var = |name: &str| {
        env.iter()
            .find(|(k, _)| k.as_bytes() == name.as_bytes())
            .map(|(_, v)| v.clone())
    };
    let named = var(&config::config_var()).is_some_and(|v| !v.is_empty());
    config::default_file(var, cwd).map(|path| ConfigFile { path, named })
}

/// The config file a daemon reads, and whether `$<NAME>_CONFIG` named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigFile {
    pub path: PathBuf,
    pub named: bool,
}

/// How a self-attach chooses.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ChooseBy<'a> {
    /// The built-in default, in the daemon: there's no config file, or the
    /// hint is `none`.
    Default,
    /// The config file, which is there.
    Config(&'a Path),
    /// The file `$<NAME>_CONFIG` names, which isn't there: a config error.
    Missing(&'a Path),
}

/// How a self-attach with `hint` chooses, the daemon's config file being
/// `file`: only the default places being empty means the default chooses.
pub(crate) fn choose_by<'a>(file: Option<&'a ConfigFile>, hint: Option<&str>) -> ChooseBy<'a> {
    match file {
        _ if hint == Some(HINT_NONE) => ChooseBy::Default,
        Some(f) if f.path.exists() => ChooseBy::Config(&f.path),
        Some(f) if f.named => ChooseBy::Missing(&f.path),
        _ => ChooseBy::Default,
    }
}

/// The config child's environment, from the attach's environment `env`.
pub(crate) fn child_env(env: &Env) -> Vec<(OsString, OsString)> {
    commands_env(env)
        .into_iter()
        .map(|(k, v)| (OsString::from_vec(k), OsString::from_vec(v)))
        .collect()
}

/// The request that runs config `file` for `attach`.
pub(crate) fn config_request(file: &Path, attach: config::Attach) -> config::Request {
    config::Request {
        file: file.as_os_str().as_bytes().to_vec(),
        version: env!("CARGO_PKG_VERSION").into(),
        attach,
        time: config::TIME,
    }
}

/// `file`'s name, for messages, or the default config file's.
pub(crate) fn config_file_name(file: &Path) -> std::borrow::Cow<'_, str> {
    file.file_name()
        .map_or_else(|| config::FILE_NAME.into(), |n| n.to_string_lossy())
}

/// What the log and the Neovim warning say of a config file
/// `$<NAME>_CONFIG` names that isn't there.
pub(crate) fn missing_line(file: &Path) -> String {
    missing_line_named_by(file, &config::config_var())
}

/// The same, for a config file `by` named: `provider check`'s `--config`
/// names one too.
pub(crate) fn missing_line_named_by(file: &Path, by: &str) -> String {
    format!(
        "config: {} isn't there ({by} names it); no pane provider",
        file.display()
    )
}

/// The config running for a choice: the blocking runner, on a thread of
/// its own. Its `fd` turns readable once the outcome is in.
pub(crate) struct ConfigRun {
    /// Its end comes when the thread is done.
    done: PipeReader,
    outcome: mpsc::Receiver<config::Outcome>,
    /// The child's process group while it runs, else 0.
    group: Arc<AtomicI32>,
    /// The config file.
    pub file: PathBuf,
}

impl ConfigRun {
    /// Runs config `file` for `attach`, in a child of executable `exe`, in
    /// the attach's working directory and the commands' environment, with
    /// the config's time (#93 decision 3).
    pub(crate) fn start(exe: &Path, file: &Path, attach: config::Attach) -> std::io::Result<Self> {
        let (done, tell_done) = std::io::pipe()?;
        let (tell, outcome) = mpsc::channel();
        let env = child_env(&attach.env);
        let request = config_request(file, attach);
        let exe = exe.to_path_buf();
        let group = Arc::new(AtomicI32::new(0));
        let its_group = group.clone();
        std::thread::Builder::new()
            .name("config".into())
            .spawn(move || {
                let spawn = config::Spawn {
                    exe: &exe,
                    env: &env,
                    group: Some(&its_group),
                };
                let _ = tell.send(config::run(spawn, &request));
                // closing it wakes the loop
                drop(tell_done);
            })?;
        Ok(ConfigRun {
            done,
            outcome,
            group,
            file: file.to_path_buf(),
        })
    }

    /// What the loop watches: readable once the outcome is in.
    pub(crate) fn fd(&self) -> RawFd {
        self.done.as_raw_fd()
    }

    /// The outcome, once it is in.
    pub(crate) fn outcome(&self) -> Option<config::Outcome> {
        match self.outcome.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(config::Outcome {
                printed: Vec::new(),
                printed_cut: false,
                answer: Err(config::Failure::CantStart("its thread failed".into())),
                took: Duration::ZERO,
            }),
        }
    }
}

impl Drop for ConfigRun {
    /// The daemon ends mid-choice: nothing the config started outlives it.
    fn drop(&mut self) {
        let group = self.group.swap(0, Ordering::SeqCst);
        if group > 0 {
            // SAFETY: a plain syscall. The runner clears `group` before it
            // kills and reaps the group, but may do both between the swap
            // and this kill: then the group is gone, and the kill is ESRCH,
            // unless the pid was reused in those microseconds.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    }
}

/// What the config's `outcome` chooses for the choosing attach, whose
/// hello is `hello`, connecting to Rex through `connect` if that's the
/// choice; and the Neovim warning its problems make, if any
/// (#93 decision 20). Any error means none, never the default. What it
/// printed and its problems go to the log. A table's `{exe}` is `exe`, the
/// daemon's own binary.
pub(crate) fn by_config(
    outcome: &config::Outcome,
    file: &Path,
    hello: &AttachHello,
    exe: &Path,
    connect: &mut Connect,
) -> (Chosen, Option<String>) {
    let file_name = config_file_name(file);
    outcome.log();
    log_info!(
        "{NAME} daemon: config: ran {} in {:.1} ms",
        file.display(),
        outcome.took.as_secs_f64() * 1000.0
    );
    match config::choose(outcome, &file_name) {
        Err(problems) => {
            log_problems(&problems);
            (Chosen::ConfigError, problems.message())
        }
        Ok(chosen) => {
            log_problems(&chosen.warnings);
            let warning = chosen.warnings.message();
            let chosen = of_choice(&chosen.choice, &hello.env, &hello.cwd, exe, connect);
            (chosen, warning)
        }
    }
}

/// Logs each of `problems`.
fn log_problems(problems: &Problems) {
    for p in &problems.0 {
        match p.severity {
            Severity::Error | Severity::Warning => log_warn!("{NAME} daemon: config: {}", p.text),
            Severity::CheckOnly => log_info!("{NAME} daemon: config: {}", p.text),
        }
    }
}

/// The pane provider for `choice`, for the choosing attach, whose
/// environment is `env` and working directory `cwd`, `{exe}` being `exe`.
fn of_choice(choice: &Choice, env: &Env, cwd: &[u8], exe: &Path, connect: &mut Connect) -> Chosen {
    let started = Instant::now();
    match choice {
        Choice::None => Chosen::None {
            why: "the config chose none".into(),
        },
        Choice::Builtin(Builtin::Rex) => start_rex(env, connect, started),
        Choice::Whole(_) | Choice::Pair(_) => {
            let spec = Spec::of(choice).expect("a table or a pair has a spec");
            let name = spec.name.clone();
            match CommandProvider::new(spec, env, cwd, Some(exe)) {
                Ok(p) => Chosen::Provider {
                    held: Box::new(p),
                    spent: started.elapsed(),
                },
                Err(e) => Chosen::CantStart {
                    why: format!("{name}: can't start: {e}"),
                },
            }
        }
    }
}
