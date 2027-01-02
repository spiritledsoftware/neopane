//! The config child through the built binary: Lua fixtures run by the
//! blocking runner and checked by the daemon's checker (#93 decisions 1-13
//! and 23-29).

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use neopane::config::check::Command;
use neopane::config::{
    self, Attach, Builtin, Capability, Choice, Chosen, Outcome, Problems, Request, Spawn,
};
use neopane::name::NAME;

/// The binary Cargo built for this test. Cargo names it, as Rust 1.100's
/// build directory no longer has it beside the test's own binary.
fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_neopane"))
}

/// A fresh directory for one fixture.
fn fresh_dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "{NAME}-config-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("lua")).unwrap();
    dir
}

/// A fixture: `init.lua` in a directory of its own, run with its own
/// attach, environment and time.
struct Fixture {
    dir: PathBuf,
    attach: Attach,
    env: Vec<(OsString, OsString)>,
    time: Duration,
}

impl Fixture {
    /// `source` as `init.lua`, with `{name}` standing for the name.
    fn new(source: &str) -> Fixture {
        let dir = fresh_dir();
        std::fs::write(dir.join("init.lua"), source.replace("{name}", NAME)).unwrap();
        Fixture {
            attach: Attach {
                env: vec![(b"HOME".to_vec(), b"/home/u".to_vec())],
                cwd: dir.as_os_str().as_bytes().to_vec(),
                tty: b"/dev/ttys014".to_vec(),
                pid: 4242,
                daemon: "work".into(),
                provider: None,
            },
            env: std::env::vars_os().collect(),
            time: config::TIME,
            dir,
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("init.lua")
    }

    fn run(&self) -> Outcome {
        let request = Request {
            file: self.file().as_os_str().as_bytes().to_vec(),
            version: "9.8.7".into(),
            attach: self.attach.clone(),
            time: self.time,
        };
        let spawn = Spawn {
            exe: &exe(),
            env: &self.env,
            group: None,
        };
        config::run(spawn, &request)
    }

    fn choose(&self) -> Result<Chosen, Problems> {
        config::choose(&self.run(), "init.lua")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What `provider` returns, in a file around it.
fn returning(value: &str) -> String {
    format!("return {{ provider = function(attach) return {value} end }}")
}

/// The choice `source` makes, and its warnings.
fn chosen(source: &str) -> (Choice, Vec<String>) {
    let chosen = Fixture::new(source).choose().expect("a choice");
    let warnings = chosen
        .warnings
        .warnings()
        .into_iter()
        .map(String::from)
        .collect();
    (chosen.choice, warnings)
}

fn whole(choice: Choice) -> config::Provider {
    match choice {
        Choice::Whole(p) => p,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_whole_table_gets_its_defaults() {
    let (choice, warnings) = chosen(&returning(
        "{ open = { 'sh', '-c', 'x', '{attach}' }, find = { 'f', '{title}' }, \
         timeouts = { find = 2.5 } }",
    ));
    assert_eq!(warnings, Vec::<String>::new());
    let p = whole(choice);
    assert_eq!(
        p.capabilities,
        vec![
            (
                Capability::Open,
                Command {
                    argv: vec![
                        b"sh".to_vec(),
                        b"-c".to_vec(),
                        b"x".to_vec(),
                        b"{attach}".to_vec()
                    ],
                    timeout: Some(Duration::from_secs(5)),
                }
            ),
            (
                Capability::Find,
                Command {
                    argv: vec![b"f".to_vec(), b"{title}".to_vec()],
                    timeout: Some(Duration::from_millis(2500)),
                }
            ),
        ]
    );
}

#[test]
fn a_pair_takes_each_half_its_own() {
    let (choice, warnings) = chosen(&returning(
        "{ terminal = { name = 'ghostty', open = { 'g' }, close = { 'c', '{terminal}' }, \
           find = { 'ignored' } }, \
           layout = { name = 'aerospace', find = { 'a' }, focus = { 'f', '{terminal}' }, \
           open = { 'ignored' }, context_vars = { 'AEROSPACE' } } }",
    ));
    assert_eq!(warnings, Vec::<String>::new());
    let Choice::Pair(pair) = choice else {
        panic!("{choice:?}")
    };
    assert_eq!(pair.name, "ghostty+aerospace");
    let terminal = pair.terminal.unwrap();
    let caps = |p: &config::Provider| p.capabilities.iter().map(|(c, _)| *c).collect::<Vec<_>>();
    assert_eq!(caps(&terminal), [Capability::Open, Capability::Close]);
    assert_eq!(terminal.path, "provider().terminal");
    let layout = pair.layout.unwrap();
    assert_eq!(caps(&layout), [Capability::Find, Capability::Focus]);
    assert_eq!(layout.context_vars, ["AEROSPACE"]);
}

#[test]
fn the_file_ends_without_answering() {
    assert_eq!(
        Fixture::new("os.exit(0)")
            .choose()
            .unwrap_err()
            .errors()
            .len(),
        1
    );
    assert_eq!(
        Fixture::new("os.execute('kill -TERM $PPID') while true do end")
            .choose()
            .unwrap_err()
            .errors()
            .len(),
        1
    );
}

#[test]
fn require_reads_only_the_configs_lua_directory() {
    let mut f = Fixture::new(
        "print(require('mine').x, require('pkg').y, (pcall(require, 'elsewhere'))) return {}",
    );
    std::fs::write(f.dir.join("lua/mine.lua"), "return { x = 1 }").unwrap();
    std::fs::create_dir_all(f.dir.join("lua/pkg")).unwrap();
    std::fs::write(f.dir.join("lua/pkg/init.lua"), "return { y = 2 }").unwrap();
    let other = fresh_dir();
    std::fs::write(other.join("elsewhere.lua"), "return true").unwrap();
    let lua_path = format!("{}/?.lua;;", other.display());
    f.env.push(("LUA_PATH".into(), lua_path.into()));
    let lines = f.run().printed;
    std::fs::remove_dir_all(&other).unwrap();
    assert_eq!(lines, ["1\t2\tfalse"]);
}

#[test]
fn default_agrees_with_the_daemons() {
    let source = "return { provider = function(attach) return {name}.default(attach) end }";
    let cases: [(&[(&str, &str)], Choice); 3] = [
        (&[("REX_SERVER", "ws://x")], Choice::None),
        (
            &[("TERM_PROGRAM", "tmux"), ("TMUX", "/tmp/t,1,0")],
            Choice::Whole(config::BuiltinTable::Tmux.provider()),
        ),
        (
            &[
                ("TERM_PROGRAM", "tmux"),
                ("TMUX", "/tmp/t,1,0"),
                ("REX_SERVER", "ws://x"),
                ("REX_SESSION", "s"),
            ],
            Choice::Builtin(Builtin::Rex),
        ),
    ];
    for (env, want) in cases {
        let mut f = Fixture::new(source);
        f.attach.env = env
            .iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect();
        let daemons = config::default(&f.attach).choice();
        assert_eq!(f.choose().unwrap().choice, daemons, "{env:?}");
        assert_eq!(daemons, want, "{env:?}");
    }
}

/// Whether `pid` runs: killed, it may stay a zombie until init reaps it.
fn running(pid: i32) -> bool {
    let ps = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&ps.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

#[test]
fn a_config_that_exits_before_answering_keeps_its_status_and_ends_what_it_started() {
    let f = Fixture::new("os.execute('sleep 30 4>&- >/dev/null 2>&1 & echo $! > pid') os.exit(7)");
    let outcome = f.run();
    assert_eq!(outcome.answer, Err(config::Failure::Exited(7)));
    let pid: i32 = std::fs::read_to_string(f.dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut alive = running(pid);
    for _ in 0..100 {
        if !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        alive = running(pid);
    }
    assert!(!alive, "sleep {pid} outlived the config");
}

#[test]
fn nothing_the_config_starts_outlives_it() {
    let f = Fixture::new(
        "os.execute('sleep 30 & echo $! > pid') \
         print(os.execute('kill -0 $(cat pid)')) \
         return { provider = function() return 'rex' end }",
    );
    let outcome = f.run();
    assert!(outcome.answer.is_ok());
    // it ran while the config did
    assert_eq!(outcome.printed, ["0"]);
    let pid: i32 = std::fs::read_to_string(f.dir.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut alive = running(pid);
    for _ in 0..100 {
        if !alive {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        alive = running(pid);
    }
    assert!(!alive, "sleep {pid} outlived the config");
}
