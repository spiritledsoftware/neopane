//! The built-in default where multiplexers nest (SPI-1135): a pane of
//! one inherits the variables of whatever started its server, so the
//! default proves which it is in by its terminal, and quietly falls through
//! when it guessed wrong. Through `provider check`, which chooses as the
//! daemon does: with no config, and with a config returning
//! `<name>.default(attach)`, which must answer the same.
//!
//! The tests that need tmux skip without it, as `tests/tmux.rs`'s do:
//! `have_tmux` panics instead when `CI` is set.

mod support;

use std::ffi::OsStr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use neopane::name::NAME;
use serde_json::Value;
use support::{TmuxServer, exe, have_tmux, scratch, text, without_provider_vars};

/// A config that prints what `<name>.inside.tmux` says, then returns
/// `<name>.default(attach)`.
const BY_DEFAULT: &str = "return { provider = function(attach) \
     print({name}.inside.tmux(attach)) \
     return {name}.default(attach) end }";

/// A directory for one test, with `BY_DEFAULT` at `config.lua`.
struct Dir {
    path: PathBuf,
}

impl Dir {
    fn new(test: &str) -> Dir {
        let path = scratch(&format!("default-{test}"));
        std::fs::write(path.join("config.lua"), BY_DEFAULT.replace("{name}", NAME)).unwrap();
        Dir { path }
    }

    fn config(&self) -> PathBuf {
        self.path.join("config.lua")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// `provider check --json` with `args`, in `dir`, with only `env` of the
/// pane provider and config variables set (`<NAME>_CONFIG` naming the
/// config, if any), no config at the default places.
fn check(dir: &Path, args: &[&str], env: &[(&str, &OsStr)]) -> Command {
    let upper = NAME.to_ascii_uppercase();
    let mut c = Command::new(exe());
    without_provider_vars(&mut c)
        .args(["provider", "check", "--json"])
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env_remove(&upper)
        .env_remove(format!("{upper}_CONFIG"))
        .env_remove(format!("{upper}_PROVIDER"))
        .envs(env.iter().copied())
        .stdin(Stdio::null());
    c
}

/// `<NAME>_CONFIG` naming `file`.
fn config_var(file: &Path) -> (String, &OsStr) {
    (
        format!("{}_CONFIG", NAME.to_ascii_uppercase()),
        file.as_os_str(),
    )
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}{}", text(&out.stdout), text(&out.stderr)))
}

/// A pseudo-terminal of no tmux server: its slave's end and path.
fn pty() -> (OwnedFd, OwnedFd, String) {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: valid out-pointers; no name, termios or size.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(0, rc);
    // SAFETY: openpty made both, and they are ours alone.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let mut name = [0u8; 256];
    // SAFETY: `name` is valid for its length.
    assert_eq!(0, unsafe {
        libc::ttyname_r(slave.as_raw_fd(), name.as_mut_ptr().cast(), name.len())
    });
    let end = name.iter().position(|&b| b == 0).unwrap();
    let path = String::from_utf8(name[..end].to_vec()).unwrap();
    (master, slave, path)
}

/// What `command` prints, its stdin `slave`, a terminal.
fn in_terminal(mut command: Command, slave: &OwnedFd) -> Output {
    command.stdin(slave.try_clone().unwrap()).output().unwrap()
}

/// The `inside.tmux` line `BY_DEFAULT` printed: `ok\twhy`.
fn printed(v: &Value) -> &str {
    v["ran"]["printed"][0].as_str().unwrap_or_default()
}

#[test]
fn tmuxs_variables_leaked_into_a_terminal_it_doesnt_run_fall_through_to_rex() {
    if !have_tmux() {
        return;
    }
    let dir = Dir::new("leaked");
    let tmux = TmuxServer::start(&dir.path, &[], &[]);
    let (_master, slave, tty) = pty();
    let tmux_var = tmux.tmux_var();
    let env = [
        ("TERM_PROGRAM", OsStr::new("tmux")),
        ("TMUX", OsStr::new(&tmux_var)),
        ("REX_SERVER", OsStr::new("unix:///nowhere/rex.sock")),
        ("REX_SESSION", OsStr::new("session:s")),
    ];
    let why = format!(
        "this terminal ({tty}) isn't a pane of the tmux server at {}",
        tmux.socket.display()
    );

    let none = json(&in_terminal(check(&dir.path, &["--no-find"], &env), &slave));
    assert_eq!(none["chose"]["how"], "default");
    assert_eq!(none["chose"]["name"], "rex", "{none}");
    assert_eq!(
        none["default"],
        serde_json::json!({
            "named": ["tmux", "rex"],
            "inside": [{ "name": "tmux", "ok": false, "why": why }],
        })
    );

    let config = dir.config();
    let (k, v) = config_var(&config);
    let with_config = [&env[..], &[(k.as_str(), v)]].concat();
    let by_config = json(&in_terminal(
        check(&dir.path, &["--no-find"], &with_config),
        &slave,
    ));
    assert_eq!(by_config["chose"]["how"], "provider");
    assert_eq!(by_config["chose"]["name"], "rex", "{by_config}");
    assert_eq!(printed(&by_config), format!("false\t{why}"));
}
