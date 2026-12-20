//! Live end-to-end tests for the built-in `tern` pane provider against a
//! real headless `tern daemon --socket ...` (ADR 0022).
//!
//! Skips locally when `tern` isn't on `PATH`; panics under `CI` (CI installs
//! pinned Tern v1.0.0 with `scripts/install-tern.sh`).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use neopane::name::upper;
use serde_json::Value;

mod support;
use support::*;

fn have_tern() -> bool {
    let ran = Command::new("tern")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    assert!(
        ran || std::env::var_os("CI").is_none(),
        "tern isn't installed"
    );
    ran
}

/// Private headless `tern daemon --socket ...` with isolated config/state
/// directories so the user's Tern daemon and settings are never touched.
struct TernDaemon {
    dir: PathBuf,
    socket: PathBuf,
    config_dir: PathBuf,
    child: Child,
}

impl TernDaemon {
    fn start(tag: &str) -> Self {
        let dir = PathBuf::from(format!("/tmp/np-tern-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let config_dir = dir.join("config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let socket = dir.join("daemon.sock");

        let mut cmd = Command::new("tern");
        without_provider_vars(&mut cmd);
        cmd.args(["daemon", "--socket"])
            .arg(&socket)
            .env("TERN_DAEMON_SOCKET", &socket)
            .env("TERN_CONFIG_DIR", &config_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().expect("spawn tern daemon");

        // Poll until the socket accepts connections.
        let due = Instant::now() + Duration::from_secs(10);
        loop {
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                break;
            }
            assert!(
                Instant::now() < due,
                "tern daemon never bound {}",
                socket.display()
            );
            std::thread::sleep(Duration::from_millis(25));
        }

        Self {
            dir,
            socket,
            config_dir,
            child,
        }
    }

    /// Runs a `tern` CLI command against this private daemon.
    fn cli(&self, args: &[&str]) -> Value {
        let mut cmd = Command::new("tern");
        without_provider_vars(&mut cmd);
        let out = cmd
            .args(args)
            .env("TERN_DAEMON_SOCKET", &self.socket)
            .env("TERN_CONFIG_DIR", &self.config_dir)
            .output()
            .expect("run tern cli");
        assert!(
            out.status.success(),
            "tern {} failed ({:?}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "tern {} invalid json ({e}): {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    /// Runs `neopane provider builtin tern <cap>` against this daemon for
    /// window key `window`.
    fn builtin(
        &self,
        cap: &str,
        window: &str,
        extra_vars: &[(&str, &str)],
    ) -> std::process::Output {
        let pfx = upper();
        let mut cmd = provider_builtin(&["tern", cap]);
        cmd.env("TERN_PANE_SOCKET", &self.socket)
            .env("TERN_WINDOW_KEY", window)
            .env(format!("{pfx}_PROTOCOL"), "1")
            .env(format!("{pfx}_CAPABILITY"), cap);
        for (k, v) in extra_vars {
            cmd.env(format!("{pfx}_{k}"), v);
        }
        cmd.output().expect("run provider builtin tern")
    }
}

impl Drop for TernDaemon {
    fn drop(&mut self) {
        let pid = self.child.id() as libc::pid_t;
        // SAFETY: sending SIGTERM to the daemon child this test spawned.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let due = Instant::now() + Duration::from_secs(5);
        while Instant::now() < due {
            if self.child.try_wait().ok().flatten().is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn json_out(out: &std::process::Output) -> Value {
    assert!(
        out.status.success(),
        "command failed ({:?}): stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "invalid json ({e}): stdout={}",
            String::from_utf8_lossy(&out.stdout)
        )
    })
}

fn find_terminal_rect(layout: &Value, terminal: &str) -> Option<[f64; 4]> {
    for area in layout["areas"].as_array()? {
        for t in area["terminals"].as_array()? {
            if t["terminal"].as_str() == Some(terminal) {
                let r = t["rect"].as_array()?;
                return Some([
                    r[0].as_f64()?,
                    r[1].as_f64()?,
                    r[2].as_f64()?,
                    r[3].as_f64()?,
                ]);
            }
        }
    }
    None
}

fn read_line_within(rx: &std::sync::mpsc::Receiver<String>, timeout: Duration) -> String {
    rx.recv_timeout(timeout)
        .expect("timed out waiting for tern events line")
}

#[test]
fn headless_tern_daemon_exercises_all_capabilities_and_events() {
    if !have_tern() {
        return;
    }
    let daemon = TernDaemon::start("caps");

    // Seed initial session + tab + pane in window "" via tern CLI.
    let created = daemon.cli(&["new", "session", "main", "--json", "--", "sleep", "60"]);
    let origin = created["block"].as_u64().unwrap().to_string();

    // Wait briefly for child process PID and read its real TTY.
    let mut origin_tty = None;
    let due = Instant::now() + Duration::from_secs(5);
    while Instant::now() < due {
        let proc = daemon.cli(&["process", &origin, "--json"]);
        if let Some(pid) = proc["child"]["pid"].as_u64()
            && let Some(tty) = tty_of_pid(pid)
        {
            origin_tty = Some(tty);
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let origin_tty = origin_tty.expect("origin pane never got a live tty");

    // 1. find: accepts real pane tty, refuses wrong tty, refuses missing TERN_WINDOW_KEY.
    let found = daemon.builtin(
        "find",
        "",
        &[("ENV_TERN_PANE", &origin), ("TTY", &origin_tty)],
    );
    assert!(
        found.status.success(),
        "find failed: {}",
        String::from_utf8_lossy(&found.stderr)
    );
    assert_eq!(text(&found.stdout).trim(), origin);

    let wrong_tty = daemon.builtin(
        "find",
        "",
        &[("ENV_TERN_PANE", &origin), ("TTY", "/dev/null")],
    );
    assert_eq!(wrong_tty.status.code(), Some(1));

    // 2. open_beside: left of origin with RATIO=0.3 running direct argv (no shell).
    let attach = "/bin/sleep 60";
    let opened = daemon.builtin(
        "open_beside",
        "",
        &[
            ("ORIGIN", &origin),
            ("DIRECTION", "left"),
            ("RATIO", "0.3"),
            ("ATTACH", attach),
            ("COLS", "80"),
            ("ROWS", "24"),
        ],
    );
    assert!(
        opened.status.success(),
        "open_beside failed: {}",
        String::from_utf8_lossy(&opened.stderr)
    );
    let left_pane = text(&opened.stdout).trim().to_string();
    assert_ne!(left_pane, origin);

    // Verify direct argv (no login shell wrapper) via `tern process`.
    let due = Instant::now() + Duration::from_secs(5);
    let mut child_name = String::new();
    while Instant::now() < due {
        let proc = daemon.cli(&["process", &left_pane, "--json"]);
        if let Some(name) = proc["child"]["name"].as_str() {
            child_name = name.to_string();
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        child_name.contains("sleep"),
        "expected direct sleep argv without shell, got {child_name:?}"
    );

    // Verify report_layout reflects 0.3 / 0.7 split and focus stayed on origin.
    let layout = json_out(&daemon.builtin("report_layout", "", &[]));
    assert_eq!(layout["focus"], origin);
    let left_rect = find_terminal_rect(&layout, &left_pane).expect("left pane in layout");
    let orig_rect = find_terminal_rect(&layout, &origin).expect("origin pane in layout");
    assert!((left_rect[0] - 0.0).abs() < 1e-4 && (left_rect[2] - 0.3).abs() < 1e-4);
    assert!((orig_rect[0] - 0.3).abs() < 1e-4 && (orig_rect[2] - 0.7).abs() < 1e-4);

    // 3. resize: headless panes have width=0 so falls back cleanly to RATIO=0.6.
    let resized = daemon.builtin(
        "resize",
        "",
        &[
            ("TERMINAL", &left_pane),
            ("ORIGIN", &origin),
            ("DIRECTION", "left"),
            ("SIZE", "60"),
            ("RATIO", "0.6"),
        ],
    );
    assert!(
        resized.status.success(),
        "resize failed: {}",
        String::from_utf8_lossy(&resized.stderr)
    );
    let layout = json_out(&daemon.builtin("report_layout", "", &[]));
    let left_rect = find_terminal_rect(&layout, &left_pane).unwrap();
    assert!((left_rect[2] - 0.6).abs() < 1e-4, "got {left_rect:?}");

    // 4. focus & focus_direction (including edge stop).
    let focused = daemon.builtin("focus", "", &[("TERMINAL", &left_pane)]);
    assert!(
        focused.status.success(),
        "focus failed: {}",
        String::from_utf8_lossy(&focused.stderr)
    );
    assert_eq!(
        json_out(&daemon.builtin("report_layout", "", &[]))["focus"],
        left_pane
    );

    // Step left at left edge -> stays on left_pane.
    let edge = daemon.builtin(
        "focus_direction",
        "",
        &[("DIRECTION", "left"), ("COUNT", "1")],
    );
    assert!(edge.status.success());
    assert_eq!(
        json_out(&daemon.builtin("report_layout", "", &[]))["focus"],
        left_pane
    );

    // Step right -> moves to origin.
    let right = daemon.builtin(
        "focus_direction",
        "",
        &[("DIRECTION", "right"), ("COUNT", "1")],
    );
    assert!(
        right.status.success(),
        "focus_direction right failed: {}",
        String::from_utf8_lossy(&right.stderr)
    );
    assert_eq!(
        json_out(&daemon.builtin("report_layout", "", &[]))["focus"],
        origin
    );

    // 5. open_tab_page: opens a second tab without stealing focus.
    let tab_opened = daemon.builtin(
        "open_tab_page",
        "",
        &[
            ("ORIGIN", &origin),
            ("ATTACH", attach),
            ("COLS", "80"),
            ("ROWS", "24"),
        ],
    );
    assert!(
        tab_opened.status.success(),
        "open_tab_page failed: {}",
        String::from_utf8_lossy(&tab_opened.stderr)
    );
    let tab_pane = text(&tab_opened.stdout).trim().to_string();
    let layout = json_out(&daemon.builtin("report_layout", "", &[]));
    assert_eq!(layout["areas"].as_array().unwrap().len(), 2);
    assert_eq!(layout["focus"], origin);

    // 6. place_beside: moves tab_pane below origin (removing the sole-leaf tab) preserving id.
    let placed = daemon.builtin(
        "place_beside",
        "",
        &[
            ("TERMINAL", &tab_pane),
            ("ORIGIN", &origin),
            ("DIRECTION", "down"),
            ("RATIO", "0.4"),
        ],
    );
    assert!(
        placed.status.success(),
        "place_beside failed: {}",
        String::from_utf8_lossy(&placed.stderr)
    );
    let layout = json_out(&daemon.builtin("report_layout", "", &[]));
    assert_eq!(layout["areas"].as_array().unwrap().len(), 1);
    let tab_rect = find_terminal_rect(&layout, &tab_pane).expect("tab_pane moved beside origin");
    assert!((tab_rect[1] - 0.6).abs() < 1e-4 && (tab_rect[3] - 0.4).abs() < 1e-4);

    // 7. events: initial focus line, focus move, and close.
    let pfx = upper();
    let mut ev_cmd = provider_builtin(&["tern", "events"]);
    ev_cmd
        .env("TERN_PANE_SOCKET", &daemon.socket)
        .env("TERN_WINDOW_KEY", "")
        .env(format!("{pfx}_PROTOCOL"), "1")
        .env(format!("{pfx}_CAPABILITY"), "events")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut ev_child = ev_cmd.spawn().expect("spawn tern events");
    let ev_stdout = ev_child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(ev_stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let first: Value =
        serde_json::from_str(&read_line_within(&rx, Duration::from_secs(5))).unwrap();
    assert_eq!(first["focus"], origin);

    // Focus left_pane -> events reports focus change.
    assert!(
        daemon
            .builtin("focus", "", &[("TERMINAL", &left_pane)])
            .status
            .success()
    );
    let mut saw_focus = false;
    for _ in 0..5 {
        let line = read_line_within(&rx, Duration::from_secs(5));
        if let Ok(v) = serde_json::from_str::<Value>(&line)
            && v["focus"] == left_pane
        {
            saw_focus = true;
            break;
        }
    }
    assert!(saw_focus, "events never reported focus move to {left_pane}");

    // 8. close on focused pane: events must emit `closed` on the SAME line
    //    as (or before) any fallback `focus`, never `focus` before `closed`.
    assert!(
        daemon
            .builtin("focus", "", &[("TERMINAL", &tab_pane)])
            .status
            .success()
    );
    let mut saw_tab_focus = false;
    for _ in 0..5 {
        let line = read_line_within(&rx, Duration::from_secs(5));
        if let Ok(v) = serde_json::from_str::<Value>(&line)
            && v["focus"] == tab_pane
        {
            saw_tab_focus = true;
            break;
        }
    }
    assert!(saw_tab_focus, "events never reported focus on {tab_pane}");

    let closed = daemon.builtin("close", "", &[("TERMINAL", &tab_pane)]);
    assert!(
        closed.status.success(),
        "close failed: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
    let mut saw_closed = false;
    for _ in 0..5 {
        let line = read_line_within(&rx, Duration::from_secs(5));
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if v["closed"] == tab_pane {
                saw_closed = true;
                break;
            }
            assert!(
                v.get("focus").is_none(),
                "events emitted fallback focus before closed: {line}"
            );
        }
    }
    assert!(saw_closed, "events never reported closed {tab_pane}");

    // Repeat close on already-gone pane -> still exits 0.
    let closed_again = daemon.builtin("close", "", &[("TERMINAL", &tab_pane)]);
    assert!(closed_again.status.success());

    let _ = ev_child.kill();
    let _ = ev_child.wait();
}

#[test]
fn provider_show_and_check_report_tern_and_default_chooses_it() {
    if !have_tern() {
        return;
    }
    let daemon = TernDaemon::start("check");
    let created = daemon.cli(&["new", "session", "main", "--json", "--", "sleep", "60"]);
    let pane = created["block"].as_u64().unwrap().to_string();

    // `provider show tern` lists the built-in table.
    let mut show = Command::new(exe());
    without_provider_vars(&mut show);
    let show_out = show.args(["provider", "show", "tern"]).output().unwrap();
    assert!(show_out.status.success());
    let lua = text(&show_out.stdout);
    assert!(lua.contains("TERN_PANE_SOCKET") && lua.contains("TERN_WINDOW_KEY"));
    assert!(lua.contains("TERN_PANE"));
    assert!(lua.contains("events"));
    assert!(!lua.contains("open_float"));

    // `provider check --no-find --json` chooses tern by default and reports protocol >= 87.
    let tmp = Path::new(&daemon.dir).join("xdg");
    std::fs::create_dir_all(&tmp).unwrap();
    let pfx = upper();
    let mut check = Command::new(exe());
    without_provider_vars(&mut check);
    without_prefixed(&mut check, &format!("{pfx}_"));
    let check_out = check
        .env_remove(&pfx)
        .args(["provider", "check", "--no-find", "--json"])
        .env("HOME", &tmp)
        .env("XDG_CONFIG_HOME", &tmp)
        .env("TERM_PROGRAM", "tern")
        .env("TERN_PANE", &pane)
        .env("TERN_PANE_SOCKET", &daemon.socket)
        .env("TERN_WINDOW_KEY", "")
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "provider check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let report: Value = serde_json::from_slice(&check_out.stdout).unwrap();
    assert_eq!(report["chose"]["name"], "tern");
    assert_eq!(report["chose"]["how"], "default");
    assert_eq!(report["tern"]["answers"], true);
    assert_eq!(report["tern"]["window"], "");
    assert_eq!(report["tern"]["pane"], pane);
    assert!(report["tern"]["protocol"].as_u64().unwrap() >= 87);
}
