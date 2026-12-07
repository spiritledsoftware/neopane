//! The user's config choosing the pane provider, end to end (#129,
//! ADR 0007): a real daemon in a pty, its config through `$<NAME>_CONFIG`,
//! and fake capability scripts, whose `open` attaches its terminal with
//! the relay test tool.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use neopane::name::NAME;

mod support;
use support::*;

/// A daemon named `work` started in a pty under a fresh `tmp`, its config
/// `init.lua` there. Ends it as it drops.
struct Work {
    tmp: PathBuf,
    sock: PathBuf,
    config: PathBuf,
    ending: Ending,
}

impl Work {
    /// `init_lua` as the config, with `{dir}` standing for the test's
    /// directory and `{exe}` for the binary.
    fn new(test: &str, init_lua: &str) -> Work {
        let tmp = scratch(test);
        let config = tmp.join("init.lua");
        let source = init_lua
            .replace("{dir}", tmp.to_str().unwrap())
            .replace("{exe}", exe().to_str().unwrap());
        std::fs::write(&config, source).unwrap();
        let sock = base_of(&tmp).join("work/nvim.sock");
        Work {
            ending: Ending {
                sock: sock.clone(),
                helpers: Vec::new(),
                tmp: tmp.clone(),
            },
            tmp,
            sock,
            config,
        }
    }

    /// Runs `<name> --name work` in a pty of its own: the first starts the
    /// daemon, the rest attach to it. Wide enough for a warning to show
    /// without a hit-enter prompt, which would hold Neovim's answers.
    fn attach(&mut self) {
        let (var, config) = self.config_var();
        self.attach_with(&[(&var, &config)]);
    }

    /// `<NAME>_CONFIG`, naming its config.
    fn config_var(&self) -> (String, std::ffi::OsString) {
        let var = format!("{}_CONFIG", NAME.to_ascii_uppercase());
        (var, self.config.clone().into_os_string())
    }

    /// `attach`, with only `env` set: with no config, unless it names one.
    fn attach_with(&mut self, env: &[(&str, &std::ffi::OsStr)]) {
        let helper = in_pty_with(&self.tmp, &self.tmp, &["--name", "work"], env, 160);
        self.ending.helpers.push(helper);
    }

    /// Waits for its Neovim to answer.
    fn until_up(&self) {
        if until_expr(&self.sock, "1", |_| true).is_none() {
            panic!("work's Neovim never answered: {}", self.log());
        }
    }

    /// What `status --json` says of it.
    fn status(&self) -> serde_json::Value {
        json(&under(&self.tmp, &["status", "--json", "--name", "work"]))
    }

    /// Waits up to 20 s for `status` to make `want` true, and returns what it
    /// last said.
    fn until_status(&self, want: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let due = Instant::now() + Duration::from_secs(20);
        loop {
            let s = self.status();
            if want(&s) || Instant::now() > due {
                return s;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The daemon's log, for a failure to show.
    fn log(&self) -> String {
        std::fs::read_to_string(base_of(&self.tmp).join("work/log")).unwrap_or_default()
    }

    fn path(&self, file: &str) -> PathBuf {
        self.tmp.join(file)
    }
}

/// The lines of `file`, none if it isn't there.
fn lines_of(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

/// Waits up to 20 s for `file` to have `n` lines.
fn until_lines(file: &Path, n: usize) -> Vec<String> {
    let due = Instant::now() + Duration::from_secs(20);
    loop {
        let lines = lines_of(file);
        if lines.len() >= n || Instant::now() > due {
            return lines;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A fake pane provider's `open`: attaches the terminal with the relay test
/// tool, in the background, and notes its pid in `{dir}/relays`; it prints
/// no terminal id.
const OPEN_BY_RELAY: &str = r#"return {
  provider = function(attach)
    return {
      name = "fake",
      open = { "sh", "-c",
        '"$0" debug-relay "$0" "$@" </dev/null >/dev/null 2>&1 & echo $! >> {dir}/relays',
        "{attach}" },
    }
  end,
}
"#;

#[test]
fn a_config_table_opens_a_terminal_per_window_whose_hang_up_closes_it() {
    if !have_nvim() {
        return;
    }
    let mut work = Work::new("open", OPEN_BY_RELAY);
    work.attach();
    work.until_up();
    let s = work.until_status(|s| s["provider"] == "fake");
    assert_eq!(s["provider"], "fake");
    assert_eq!(s["capabilities"], serde_json::json!(["open"]));
    assert_eq!(s["panes"], 1);
    let wins = remote_expr(&work.sock, "len(nvim_list_wins())").unwrap();

    // :vsplit gets a terminal of its own, attached through the relay
    remote_expr(&work.sock, "execute('vsplit')").unwrap();
    let relays = until_lines(&work.path("relays"), 1);
    assert_eq!(relays.len(), 1, "open never ran: {}", work.log());
    let s = work.until_status(|s| s["panes"] == 2);
    assert_eq!(s["panes"], 2, "the window's terminal never attached");

    // its terminal hangs up: its window closes
    let pid: i32 = relays[0].trim().parse().unwrap();
    // SAFETY: a plain syscall, to the relay tool this test's config started.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let s = work.until_status(|s| s["panes"] == 1);
    assert_eq!(s["panes"], 1);
    let left = until_expr(&work.sock, "len(nvim_list_wins())", |n| n == wins);
    assert_eq!(left, Some(wins));
}

#[test]
fn a_waited_file_whose_terminal_hangs_up_with_unsaved_changes_exits_1() {
    if !have_nvim() {
        return;
    }
    let mut work = Work::new("hangup", OPEN_BY_RELAY);
    work.attach();
    work.until_up();
    let s = work.until_status(|s| s["provider"] == "fake");
    assert_eq!(s["provider"], "fake");
    std::fs::write(work.path("f.txt"), "one\n").unwrap();
    // in work's :terminal, f.txt opened, waited for: its status and stderr
    // kept
    let script = work.path("open.sh");
    std::fs::write(
        &script,
        "cd \"$1\" && \"$2\" f.txt 2> \"$1/err\"; echo $? > \"$1/status\"\n",
    )
    .unwrap();
    let cmd = format!(
        "execute('terminal sh {} {} {}')",
        script.display(),
        work.tmp.display(),
        exe().display()
    );
    remote_expr(&work.sock, &cmd).expect("Neovim answers");
    // its window gets a terminal of its own
    let relays = until_lines(&work.path("relays"), 1);
    assert_eq!(relays.len(), 1, "open never ran: {}", work.log());
    let editing = until_expr(&work.sock, "expand('%:t')", |f| f == "f.txt");
    assert_eq!(editing.as_deref(), Some("f.txt"));
    work.until_status(|s| s["panes"] == 2);
    remote_expr(&work.sock, "execute('call setline(1, \"changed\")')").unwrap();
    let s = work.until_status(|s| s["unsaved"].as_array().is_some_and(|u| !u.is_empty()));
    assert_eq!(s["unsaved"].as_array().map(Vec::len), Some(1));

    // that terminal hangs up
    let pid: i32 = relays[0].trim().parse().unwrap();
    // SAFETY: a plain syscall, to the relay tool this test's config started.
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let status = until_lines(&work.path("status"), 1);
    assert_eq!(status, ["1"], "{}", work.log());
    assert_eq!(
        std::fs::read_to_string(work.path("err")).unwrap(),
        format!("{NAME}: f.txt's terminal closed with unsaved changes\n")
    );
}
