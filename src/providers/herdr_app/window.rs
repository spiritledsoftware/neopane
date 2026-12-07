//! The Herdr app window, through the `herdr-app` command: found on `PATH`,
//! else at `~/.local/bin/herdr-app`, where an installed Herdr.app keeps
//! it; else none, naming both places. Every run is `herdr-app ARGS…`,
//! answering one JSON object on stdout, killed at its deadline. It acts on
//! the window under `HERDR_APP_HOME` (else `~/.config/herdr-app`), as the
//! environment it runs in has it: the choosing attach's.
//!
//! A window act is `herdr-app do COMMAND JSON`, one [`Window::run`]; with
//! no window, `herdr-app` exits 2, saying so on stderr; a command it
//! refuses exits 1 with `{error}`.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::Instant;

use serde_json::{Value, json};

use crate::providers::builtin::Given;
use crate::providers::command::on_path;
use crate::providers::deadline::{Unfinished, output_by};

/// The `herdr-app` command.
#[derive(Debug, Clone)]
pub(super) struct Window {
    program: PathBuf,
    /// The environment its runs have alone, `provider check`'s and an
    /// inside proof's; None: this process's.
    env: Option<Vec<(Vec<u8>, Vec<u8>)>>,
}

/// How a run of `herdr-app` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ran {
    /// It couldn't start, or ran out of time: why.
    Failed(String),
    /// The app refused it, as `{error}`: the app's words.
    Refused(String),
    /// No window answers under its home: `herdr-app`'s stderr line.
    NoWindow(String),
    /// It exited otherwise, or printed no JSON object: why.
    Unreadable(String),
}

impl std::fmt::Display for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Ran::Failed(why) | Ran::NoWindow(why) | Ran::Unreadable(why) => f.write_str(why),
            Ran::Refused(why) => write!(f, "herdr-app: {why}"),
        }
    }
}

impl From<Ran> for String {
    fn from(ran: Ran) -> String {
        ran.to_string()
    }
}

/// How the app's refusal of a command it doesn't know starts:
/// `unknown command "no.such": see …`.
const UNKNOWN_COMMAND: &str = "unknown command \"";

/// What follows the command in the app's refusal of an argument it doesn't
/// know: `pane.split: unknown argument(s): bogus; valid arguments: …`.
const UNKNOWN_ARGUMENT: &str = ": unknown argument(s): ";

impl Ran {
    /// What the app lacks, where it refused a command or an argument it
    /// doesn't know: `herdr-app has no tab.new`, `herdr-app's pane.split
    /// takes no bogus`.
    pub(super) fn lacking(&self) -> Option<String> {
        let Ran::Refused(why) = self else {
            return None;
        };
        if let Some(rest) = why.strip_prefix(UNKNOWN_COMMAND) {
            let command = rest.split('"').next().unwrap_or_default();
            return Some(format!("herdr-app has no {command}"));
        }
        let (command, rest) = why.split_once(UNKNOWN_ARGUMENT)?;
        let arguments = rest.split(';').next().unwrap_or_default();
        Some(format!("herdr-app's {command} takes no {arguments}"))
    }
}

/// Where `herdr-app` is: on `path`, a `PATH`, else at
/// `~/.local/bin/herdr-app` under `home`; else why not, naming both.
pub(super) fn locate(path: Option<&[u8]>, home: Option<&[u8]>) -> Result<PathBuf, String> {
    if let Some(found) = on_path(path.unwrap_or_default(), "herdr-app") {
        return Ok(found.into());
    }
    let local = home
        .filter(|h| !h.is_empty())
        .map(|h| Path::new(OsStr::from_bytes(h)).join(".local/bin/herdr-app"));
    if let Some(local) = &local
        && is_executable(local)
    {
        return Ok(local.clone());
    }
    let local = local.map_or_else(
        || "~/.local/bin/herdr-app".to_string(),
        |l| l.display().to_string(),
    );
    Err(format!("no herdr-app on PATH, nor at {local}"))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

impl Window {
    /// The `herdr-app` the choosing attach's `PATH` or `HOME` finds, run in
    /// this process's environment, the attach's; or why there's none.
    pub(super) fn of(given: &Given) -> Result<Window, String> {
        let program = locate(given.env("PATH").as_deref(), given.env("HOME").as_deref())?;
        Ok(Window { program, env: None })
    }

    /// The `herdr-app` environment `env` finds, run in it alone.
    pub(super) fn within(env: Vec<(Vec<u8>, Vec<u8>)>) -> Result<Window, String> {
        let var = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name.as_bytes())
                .map(|(_, v)| v.clone())
        };
        let program = locate(var("PATH").as_deref(), var("HOME").as_deref())?;
        Ok(Window {
            program,
            env: Some(env),
        })
    }

    /// Its path.
    pub(super) fn path(&self) -> &Path {
        &self.program
    }

    /// `herdr-app ARGS…`'s one JSON object, killed at `due`; or why
    /// there's none.
    pub(super) fn run<S: AsRef<OsStr>>(&self, args: &[S], due: Instant) -> Result<Value, Ran> {
        let shown: Vec<_> = args.iter().map(|a| a.as_ref().to_string_lossy()).collect();
        let shown = format!("herdr-app {}", shown.join(" "));
        let (status, out, err) = self.exec(args, &shown, due)?;
        let first = String::from_utf8_lossy(&err)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        if status.code() == Some(2) && first.contains("no Herdr window") {
            return Err(Ran::NoWindow(first));
        }
        let reply: Option<Value> = serde_json::from_slice(&out).ok().filter(Value::is_object);
        match (status.success(), reply) {
            (_, Some(reply)) if reply["error"].is_string() => Err(Ran::Refused(
                reply["error"].as_str().unwrap_or_default().to_string(),
            )),
            (true, Some(reply)) => Ok(reply),
            (true, None) => Err(Ran::Unreadable(format!("{shown} printed no JSON object"))),
            (false, _) => Err(Ran::Unreadable(format!(
                "{shown} failed ({status}): {first}"
            ))),
        }
    }

    /// `herdr-app do COMMAND PARAMS`, a window act: its one JSON object.
    pub(super) fn act(&self, command: &str, params: &Value, due: Instant) -> Result<Value, Ran> {
        self.run(&["do", command, &params.to_string()], due)
    }

    /// `pane.split` of pane `pane`, the new pane on side `direction`
    /// (`right` or `down`), running `argv` with no shell: the new pane's
    /// terminal. It takes the tab's focus, without showing the tab.
    pub(super) fn split(
        &self,
        pane: &str,
        direction: &str,
        argv: &[String],
        due: Instant,
    ) -> Result<String, Ran> {
        let params = json!({ "direction": direction, "pane": pane, "argv": argv });
        let made = self.act("pane.split", &params, due)?;
        made["terminal"]
            .as_str()
            .filter(|t| !t.is_empty())
            .map(String::from)
            .ok_or_else(|| {
                Ran::Unreadable("herdr-app pane.split's answer names no terminal".into())
            })
    }

    /// `herdr-app status`: the window answers, with what it shows.
    pub(super) fn status(&self, due: Instant) -> Result<Value, Ran> {
        self.run(&["status"], due)
    }

    /// Its version, as `herdr-app --version` prints it after `herdr-app `,
    /// such as `0.1.16`; killed at `due`.
    pub(super) fn version(&self, due: Instant) -> Result<String, Ran> {
        let shown = "herdr-app --version";
        let (status, out, _) = self.exec(&["--version"], shown, due)?;
        let out = String::from_utf8_lossy(&out);
        let version = out.trim();
        let version = version.strip_prefix("herdr-app ").unwrap_or(version);
        if !status.success() || version.is_empty() {
            return Err(Ran::Failed(format!("{shown} failed ({status})")));
        }
        Ok(version.to_string())
    }

    /// Runs it with `args`: its status, stdout and stderr, killed if it
    /// hasn't exited by `due`, and not run past it.
    fn exec<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        shown: &str,
        due: Instant,
    ) -> Result<(ExitStatus, Vec<u8>, Vec<u8>), Ran> {
        if Instant::now() >= due {
            return Err(Ran::Failed(format!("{shown}: no time left to run it")));
        }
        let mut cmd = Command::new(&self.program);
        cmd.args(args);
        if let Some(env) = &self.env {
            cmd.env_clear().envs(
                env.iter()
                    .map(|(k, v)| (OsStr::from_bytes(k), OsStr::from_bytes(v))),
            );
        }
        match output_by(cmd, Some(due)) {
            Ok(out) => Ok((out.status, out.stdout, out.stderr)),
            Err(Unfinished::CantStart(e)) => Err(Ran::Failed(format!(
                "can't run {}: {e}",
                self.program.display()
            ))),
            Err(Unfinished::TimedOut) => Err(Ran::Failed(format!("{shown}: killed, out of time"))),
        }
    }
}
