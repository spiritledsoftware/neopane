//! `provider check` through the built binary (#93 decision 30, #94
//! decision 33): the config found and run as the daemon would, the choice's
//! report, and `find` run as a self-attach here would.

mod support;

use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use neopane::name::NAME;
use support::{exe, scratch, without_provider_vars};

/// A home of its own for one test, with `work/` to run in and the config,
/// if any, at `~/.config/<name>/init.lua`.
struct Home {
    dir: PathBuf,
}

impl Home {
    fn new(test: &str) -> Home {
        let dir = scratch(&format!("check-{test}"));
        std::fs::create_dir_all(dir.join("work")).unwrap();
        Home { dir }
    }

    /// `source` as the config, `{name}` standing for the name.
    fn with_config(self, source: &str) -> Home {
        let at = self.config();
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, source.replace("{name}", NAME)).unwrap();
        self
    }

    fn config(&self) -> PathBuf {
        self.dir.join(".config").join(NAME).join("init.lua")
    }

    /// `provider check` with `args`, in `work/`, stdin not a terminal, with
    /// no pane provider or config variables around it.
    fn command(&self, args: &[&str]) -> Command {
        let upper = NAME.to_ascii_uppercase();
        let mut c = Command::new(exe());
        without_provider_vars(&mut c)
            .args(["provider", "check"])
            .args(args)
            .current_dir(self.dir.join("work"))
            .env("HOME", &self.dir)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove(&upper)
            .env_remove(format!("{upper}_CONFIG"))
            .env_remove(format!("{upper}_PROVIDER"))
            .stdin(Stdio::null());
        c
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A pseudo-terminal of a test's own.
struct Pty {
    master: OwnedFd,
    slave: OwnedFd,
}

impl Pty {
    fn open() -> Pty {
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
        unsafe {
            Pty {
                master: OwnedFd::from_raw_fd(master),
                slave: OwnedFd::from_raw_fd(slave),
            }
        }
    }

    /// Runs `command` in this terminal: its exit status and everything it
    /// wrote.
    fn run(self, mut command: Command) -> (Option<i32>, String) {
        let mut child = command
            .stdin(self.slave.try_clone().unwrap())
            .stdout(self.slave.try_clone().unwrap())
            .stderr(self.slave)
            .spawn()
            .unwrap();
        // its copy of the terminal goes, or the reader never sees the end
        drop(command);
        let master = self.master;
        let reader = std::thread::spawn(move || {
            let mut master = std::fs::File::from(master);
            let mut all = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = master.read(&mut buf) {
                if n == 0 {
                    break;
                }
                all.extend_from_slice(&buf[..n]);
            }
            String::from_utf8_lossy(&all).into_owned()
        });
        let status = child.wait().unwrap();
        // the slave's copies are all gone: the reader sees EIO
        (status.code(), reader.join().unwrap())
    }
}

/// `provider check` with `args` in a pseudo-terminal of its own: its exit
/// status and everything written to the terminal.
fn in_pty(home: &Home, args: &[&str]) -> (Option<i32>, String) {
    Pty::open().run(home.command(args))
}

/// The pane title a report's find line names.
fn title_in(report: &str) -> String {
    let at = report.find(&format!("title {NAME}-")).expect("no title") + "title ".len();
    report[at..]
        .split([',', ' ', ')'])
        .next()
        .unwrap()
        .to_string()
}

/// `line` with the time before its title, `, 4.2 ms` or `, 1.5 s`, taken
/// out.
fn strip_time(line: &str) -> String {
    let Some(at) = line.find(", title") else {
        return line.to_string();
    };
    let start = line[..at].rfind(", ").unwrap();
    format!("{}{}", &line[..start], &line[at..])
}

#[test]
fn find_runs_with_the_pane_title_written_then_restored() {
    // find prints the title it was given, and the pane id
    let home = Home::new("find").with_config(&format!(
        r#"return {{ provider = function()
          return {{ name = "t", find = {{ "sh", "-c", 'echo "${upper}_TITLE ${upper}_PANE"' }} }}
        end }}"#,
        upper = NAME.to_ascii_uppercase()
    ));
    let (code, written) = in_pty(&home, &[]);
    assert_eq!(Some(0), code, "{written}");
    let title = title_in(&written);
    let token = title.strip_prefix(&format!("{NAME}-")).unwrap();
    assert_eq!(10, token.len(), "{title}");
    let find = written.lines().find(|l| l.starts_with("find  ")).unwrap();
    assert_eq!(
        format!(
            "find  accepted: id {title} 0-{token} (exit 0, title {title} written, then restored)"
        ),
        strip_time(find.trim_end())
    );
    // pushed and set before the report, then cleared and popped
    let set = format!("\x1b[22;2t\x1b]2;{title}\x1b\\");
    let put_back = "\x1b]2;\x1b\\\x1b[23;2t";
    let at = written.find(&set).expect("no title written");
    assert!(written[at..].contains(put_back), "{written:?}");
    assert!(written.contains("result  ok"), "{written}");
}

#[test]
fn find_refusing_this_terminal_exits_1() {
    let home = Home::new("find-refused").with_config(
        r#"return { provider = function()
          return { name = "t", find = { "sh", "-c", "echo nope >&2; exit 1" } }
        end }"#,
    );
    let (code, written) = in_pty(&home, &[]);
    assert_eq!(Some(1), code, "{written}");
    assert!(
        written.contains(&format!(
            "result  error: {NAME}: t: find didn't confirm this terminal (exit 1: nope); no pane provider"
        )),
        "{written}"
    );
}
