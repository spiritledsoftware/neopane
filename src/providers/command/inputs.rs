//! What a capability's command is given (#93 decisions 13–15 and 22): its
//! `<NAME>_*` variables, the same values as whole-word placeholders, and the
//! environment it runs in.

use crate::daemon::provider::{Ask, Capability, Direction};
use crate::name;

/// Every variable the daemon sets for some capability, besides the `ENV_*`
/// ones: the one list both what an act is given and what is stripped from
/// the choosing attach's environment come from (#93 decisions 14 and 22),
/// so a variable can't be set without being stripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Var {
    Capability,
    Protocol,
    Exe,
    Attach,
    AttachJson,
    Title,
    Pane,
    Terminal,
    Origin,
    Direction,
    Size,
    Ratio,
    Cols,
    Rows,
    X,
    Y,
    OriginCols,
    OriginRows,
    AreaBounds,
    Count,
    Pid,
    Tty,
}

impl Var {
    pub(super) const ALL: [Var; 22] = [
        Var::Capability,
        Var::Protocol,
        Var::Exe,
        Var::Attach,
        Var::AttachJson,
        Var::Title,
        Var::Pane,
        Var::Terminal,
        Var::Origin,
        Var::Direction,
        Var::Size,
        Var::Ratio,
        Var::Cols,
        Var::Rows,
        Var::X,
        Var::Y,
        Var::OriginCols,
        Var::OriginRows,
        Var::AreaBounds,
        Var::Count,
        Var::Pid,
        Var::Tty,
    ];

    /// Its placeholder name: the variable's name after `<NAME>_`, in lower
    /// case.
    pub(super) fn name(self) -> &'static str {
        match self {
            Var::Capability => "capability",
            Var::Protocol => "protocol",
            Var::Exe => "exe",
            Var::Attach => "attach",
            Var::AttachJson => "attach_json",
            Var::Title => "title",
            Var::Pane => "pane",
            Var::Terminal => "terminal",
            Var::Origin => "origin",
            Var::Direction => "direction",
            Var::Size => "size",
            Var::Ratio => "ratio",
            Var::Cols => "cols",
            Var::Rows => "rows",
            Var::X => "x",
            Var::Y => "y",
            Var::OriginCols => "origin_cols",
            Var::OriginRows => "origin_rows",
            Var::AreaBounds => "area_bounds",
            Var::Count => "count",
            Var::Pid => "pid",
            Var::Tty => "tty",
        }
    }

    /// The variable: `<NAME>_` and its name in upper case.
    fn var(self) -> String {
        format!("{}_{}", name::upper(), self.name().to_ascii_uppercase())
    }
}

/// One act's inputs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Inputs {
    /// `{attach}`'s words, for the opens.
    attach: Option<Vec<String>>,
    /// `{exe}`: the daemon's own binary, its path's bytes as they are; None
    /// if the daemon couldn't find it, which fails a command naming it.
    exe: Option<Vec<u8>>,
    /// Each input by its placeholder name; None for one this act doesn't
    /// have, such as `area_bounds` outside a live layout.
    vars: Vec<(Var, Option<String>)>,
    /// `find`'s `<NAME>_ENV_<VAR>`s: each of its variables the attaching
    /// terminal has, by name, raw. Variables only, never placeholders.
    env_vars: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Inputs {
    /// The inputs of a run of `cap` with none of its own, such as
    /// `report_layout` and `events`, under protocol number `protocol`.
    pub(crate) fn bare(cap: Capability, protocol: i64) -> Inputs {
        Inputs {
            attach: None,
            vars: vec![
                (Var::Capability, Some(cap.name().to_string())),
                (Var::Protocol, Some(protocol.to_string())),
            ],
            exe: None,
            env_vars: Vec::new(),
        }
    }

    /// The inputs of `ask`, run under protocol number `protocol`.
    pub(crate) fn of(ask: &Ask, protocol: i64) -> Inputs {
        let Inputs { mut vars, .. } = Inputs::bare(ask.capability(), protocol);
        let mut attach = None;
        let mut env_vars = Vec::new();
        let mut opened = |words: &[String], title: &str, pane: String| {
            attach = Some(words.to_vec());
            [
                (Var::Attach, Some(quoted(words))),
                (Var::AttachJson, Some(json(words))),
                (Var::Title, Some(title.to_string())),
                (Var::Pane, Some(pane)),
            ]
        };
        let n = |v: u32| Some(v.to_string());
        match ask {
            Ask::Open {
                pane,
                attach,
                title,
                cols,
                rows,
            } => {
                vars.extend(opened(attach, title, pane.to_string()));
                vars.extend([(Var::Cols, n(*cols)), (Var::Rows, n(*rows))]);
            }
            Ask::OpenBeside {
                pane,
                attach,
                title,
                origin,
                dir,
                size,
                ratio,
                cols,
                rows,
            } => {
                vars.extend(opened(attach, title, pane.to_string()));
                vars.extend([
                    (Var::Origin, Some(origin.to_string())),
                    (Var::Direction, Some(direction(*dir).into())),
                    (Var::Size, n(*size)),
                    (Var::Ratio, Some(fraction(*ratio))),
                    (Var::Cols, n(*cols)),
                    (Var::Rows, n(*rows)),
                ]);
            }
            Ask::OpenFloat {
                pane,
                attach,
                title,
                origin,
                x,
                y,
                cols,
                rows,
                origin_cols,
                origin_rows,
                area_bounds,
            } => {
                vars.extend(opened(attach, title, pane.to_string()));
                let bounds = area_bounds
                    .map(|b| b.iter().map(|&f| fraction(f)).collect::<Vec<_>>().join(","));
                vars.extend([
                    (Var::Origin, Some(origin.to_string())),
                    (Var::X, Some(x.to_string())),
                    (Var::Y, Some(y.to_string())),
                    (Var::Cols, n(*cols)),
                    (Var::Rows, n(*rows)),
                    (Var::OriginCols, n(*origin_cols)),
                    (Var::OriginRows, n(*origin_rows)),
                    (Var::AreaBounds, bounds),
                ]);
            }
            Ask::OpenTabPage {
                pane,
                attach,
                title,
                origin,
                cols,
                rows,
            } => {
                vars.extend(opened(attach, title, pane.to_string()));
                vars.extend([
                    (Var::Origin, Some(origin.to_string())),
                    (Var::Cols, n(*cols)),
                    (Var::Rows, n(*rows)),
                ]);
            }
            Ask::Close { terminal } | Ask::Focus { terminal } => {
                vars.push((Var::Terminal, Some(terminal.to_string())));
            }
            Ask::PlaceBeside {
                terminal,
                origin,
                dir,
                size,
                ratio,
            }
            | Ask::Resize {
                terminal,
                origin,
                dir,
                size,
                ratio,
            } => vars.extend([
                (Var::Terminal, Some(terminal.to_string())),
                (Var::Origin, Some(origin.to_string())),
                (Var::Direction, Some(direction(*dir).into())),
                (Var::Size, n(*size)),
                (Var::Ratio, Some(fraction(*ratio))),
            ]),
            Ask::FocusDirection { dir, count } => vars.extend([
                (Var::Direction, Some(direction(*dir).into())),
                (Var::Count, n(*count)),
            ]),
            Ask::Find {
                pane,
                pid,
                tty,
                title,
                env,
                ..
            } => {
                vars.extend([
                    (Var::Pane, Some(pane.to_string())),
                    (Var::Pid, Some(pid.to_string())),
                    (Var::Tty, Some(tty.clone())),
                    (Var::Title, Some(title.clone())),
                ]);
                let prefix = format!("{}_ENV_", name::upper());
                env_vars = env
                    .iter()
                    .map(|(k, v)| ([prefix.as_bytes(), k].concat(), v.clone()))
                    .collect();
            }
            Ask::ReportLayout => {}
        }
        Inputs {
            attach,
            exe: None,
            vars,
            env_vars,
        }
    }

    /// The same, with `exe` as `{exe}`.
    pub(crate) fn with_exe(self, exe: Option<&std::path::Path>) -> Inputs {
        use std::os::unix::ffi::OsStrExt;
        Inputs {
            exe: exe.map(|e| e.as_os_str().as_bytes().to_vec()),
            ..self
        }
    }

    /// `written`, an argv as the config wrote it, with its whole-word placeholders replaced: `{attach}` by
    /// its words, `{{x}}` by `{x}`, any other by its value, or one empty
    /// word if this act has none. A word that only holds a placeholder
    /// passes as written, and other braces are never looked at. Fails on
    /// `{exe}` without the daemon's binary.
    pub(crate) fn argv(&self, written: &[Vec<u8>]) -> Result<Vec<Vec<u8>>, String> {
        let mut argv = Vec::with_capacity(written.len());
        for word in written {
            if let Some(name) = crate::placeholder::whole_placeholder(word) {
                match (name, &self.attach) {
                    ("attach", Some(words)) => {
                        argv.extend(words.iter().map(|w| w.as_bytes().to_vec()))
                    }
                    ("exe", _) => argv.push(self.exe.clone().ok_or(
                        "{exe} is unknown: the daemon couldn't find its own binary as it started",
                    )?),
                    _ => argv.push(self.value(name).unwrap_or("").as_bytes().to_vec()),
                }
            } else if crate::placeholder::is_escaped(word) {
                argv.push(word[1..word.len() - 1].to_vec());
            } else {
                argv.push(word.clone());
            }
        }
        Ok(argv)
    }

    /// The value of the input placeholder `name` names, if the act has it.
    fn value(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(v, _)| v.name() == name)
            .and_then(|(_, value)| value.as_deref())
    }

    /// The command's environment: `base`, the choosing attach's already
    /// stripped by `commands_env`, plus this act's variables.
    pub(crate) fn env(&self, base: &[(Vec<u8>, Vec<u8>)]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut env = base.to_vec();
        for (var, value) in &self.vars {
            if let Some(value) = value {
                env.push((var.var().into_bytes(), value.as_bytes().to_vec()));
            }
        }
        if let Some(exe) = &self.exe {
            env.push((Var::Exe.var().into_bytes(), exe.clone()));
        }
        env.extend(self.env_vars.iter().cloned());
        env
    }
}

/// The environment every command starts from: the choosing attach's, less
/// `<NAME>` and every variable the daemon sets for any capability, so none
/// leaks from the shell that ran the attach. The rest stays, such as
/// `<NAME>_CONFIG` (#93 decision 22).
pub(crate) fn commands_env(attach_env: &[(Vec<u8>, Vec<u8>)]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let upper = name::upper();
    let ours = |k: &[u8]| {
        if k == upper.as_bytes() {
            return true;
        }
        let Some(rest) = k
            .strip_prefix(upper.as_bytes())
            .and_then(|r| r.strip_prefix(b"_"))
        else {
            return false;
        };
        rest.starts_with(b"ENV_")
            || Var::ALL
                .iter()
                .any(|v| v.name().to_ascii_uppercase().as_bytes() == rest)
    };
    attach_env
        .iter()
        .filter(|(k, _)| !ours(k))
        .cloned()
        .collect()
}

/// The executable `program` that a `PATH` of `path`, colon-separated,
/// finds first, as a path.
pub(crate) fn on_path(path: &[u8], program: &str) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    path.split(|&b| b == b':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| std::path::Path::new(std::ffi::OsStr::from_bytes(dir)).join(program))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map(|p| p.to_string_lossy().into_owned())
}

fn direction(d: Direction) -> &'static str {
    match d {
        Direction::Left => "left",
        Direction::Right => "right",
        Direction::Up => "up",
        Direction::Down => "down",
    }
}

/// A fraction as `<NAME>_RATIO` has it: at most 4 decimals, a `.`, no
/// exponent, no trailing zeros: `0.5`, `0.3333`.
fn fraction(f: f64) -> String {
    let s = format!("{f:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" {
        "0".into()
    } else {
        s.into()
    }
}

/// The attach words as one string for `sh`: each bare if it holds only
/// `[A-Za-z0-9_@%+=:,./-]`, else single-quoted (#93 decision 15).
fn quoted(words: &[String]) -> String {
    let bare = |w: &str| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    };
    words
        .iter()
        .map(|w| {
            if bare(w) {
                w.clone()
            } else {
                format!("'{}'", w.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The attach words as a compact JSON array.
fn json(words: &[String]) -> String {
    serde_json::Value::from(words.to_vec()).to_string()
}
