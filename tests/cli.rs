//! The command line through the built binary: what goes to stdout and
//! stderr, and the exit statuses (#94 decisions 41-43).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use neopane::name::NAME;

mod support;
use support::*;

/// `daemon` with `args`, left running: it says `ok` once it listens, Rex or
/// not, then waits for the launcher's pane. With the line it said.
fn listening_daemon(tmpdir: &Path, args: &[&str]) -> (std::process::Child, String) {
    use std::io::BufRead;
    let mut cmd = Command::new(exe());
    let mut child = without_provider_vars(&mut cmd)
        .arg("daemon")
        .args(args)
        .env(neopane::daemon::dir::tmpdir_var(), tmpdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    (child, line)
}

#[test]
fn a_name_started_twice_attaches_and_attach_opens_a_file_at_its_line() {
    if !have_nvim() {
        return;
    }
    let tmp = scratch("at");
    let lines: String = (1..=20).map(|n| format!("{n}\n")).collect();
    std::fs::write(tmp.join("f.txt"), lines).unwrap();
    // SAFETY: getuid can't fail.
    let base = tmp.join(format!("{NAME}-{}", unsafe { libc::getuid() }));
    let sock = base.join("work/nvim.sock");
    let mut ending = Ending {
        sock: sock.clone(),
        helpers: Vec::new(),
        tmp: tmp.clone(),
    };
    let start = ["--name", "work", "--provider", "none"];

    // started, named exactly work
    ending.helpers.push(in_pty(&tmp, &tmp, &start));
    let wins = until_expr(&sock, "len(nvim_list_wins())", |_| true);
    let wins: usize = wins.expect("work's Neovim never answered").parse().unwrap();

    // a second time, it attaches: a new window, and no work-2
    ending.helpers.push(in_pty(&tmp, &tmp, &start));
    let more = until_expr(&sock, "len(nvim_list_wins())", |n| n != wins.to_string());
    assert_eq!(more, Some((wins + 1).to_string()));
    assert!(!base.join("work-2").exists());
    assert!(ending.helpers[1].try_wait().unwrap().is_none(), "it ended");

    // attach finds the only daemon running, and opens the file at its line
    ending
        .helpers
        .push(in_pty(&tmp, &tmp, &["attach", "+12", "f.txt"]));
    let at = until_expr(&sock, "expand('%:t') .. ':' .. line('.')", |at| {
        at == "f.txt:12"
    });
    assert_eq!(at.as_deref(), Some("f.txt:12"));
    let file = remote_expr(&sock, "expand('%:p')").unwrap();
    assert_eq!(
        Path::new(&file).canonicalize().unwrap(),
        tmp.join("f.txt").canonicalize().unwrap()
    );
}

/// `$HOME`, as `list` shortens paths by it.
fn home() -> Option<Vec<u8>> {
    std::env::var_os("HOME").map(std::ffi::OsString::into_encoded_bytes)
}

#[test]
fn list_asks_every_daemon_skips_stale_ones_and_kill_all_ends_them() {
    let tmp = scratch("list2");
    // two live, each waiting for its launcher's attach, and one gone
    let mut daemons: Vec<_> = ["work", "notes", "gone"]
        .into_iter()
        .map(|name| {
            let (child, said) = listening_daemon(&tmp, &[name, "--"]);
            assert_eq!(said, format!("ok {name}\n"));
            child
        })
        .collect();
    let mut gone = daemons.pop().unwrap();
    gone.kill().unwrap();
    gone.wait().unwrap();
    // they start in this test's directory, as Neovim would
    let cwd = std::env::current_dir()
        .unwrap()
        .into_os_string()
        .into_encoded_bytes();
    let dir = neopane::daemon::control::shown_dir(&cwd, home().as_deref());
    let out = under(&tmp, &["list"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "NAME   PANES  UNSAVED  PROVIDER  DIRECTORY\n\
             notes  0      0        none      {dir}\n\
             work   0      0        none      {dir}\n"
        )
    );
    // the JSON's shape: README.md documents it
    let out = under(&tmp, &["list", "--json"]);
    let listed = json(&out);
    let daemons_json = listed["daemons"].as_array().unwrap();
    assert_eq!(2, daemons_json.len());
    let work = &daemons_json[1];
    let keys: Vec<&str> = work
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "name",
            "address",
            "pid",
            "build",
            "v",
            "same_version",
            "dir",
            "panes",
            "unsaved",
            "provider",
            "capabilities",
            "unsupported",
            "kept",
            "log",
            "terminals"
        ]
    );
    let base = base_of(&tmp);
    assert_eq!(work["name"], "work");
    assert_eq!(work["address"], base.join("work/sock").to_str().unwrap());
    assert_eq!(work["pid"], daemons[0].id());
    assert_eq!(work["build"], neopane::attach::build());
    assert_eq!(work["v"], neopane::attach::ATTACH_PROTOCOL_VERSION);
    assert_eq!(work["same_version"], true);
    assert_eq!(work["dir"], String::from_utf8_lossy(&cwd).as_ref());
    assert_eq!(work["panes"], 0);
    assert_eq!(work["unsaved"], serde_json::json!([]));
    assert_eq!(work["provider"], "none");
    assert_eq!(work["kept"], false);
    assert_eq!(work["log"], base.join("work/log").to_str().unwrap());

    let out = under(&tmp, &["kill"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        format!(
            "{NAME}: 2 daemons are running (notes, work); choose one with --name, or use --all\n"
        )
    );
    let out = under(&tmp, &["kill", "--all"]);
    assert_eq!((out.status.code(), text(&out.stderr)), (Some(0), ""));
    for d in &mut daemons {
        // ended by request, never a signal
        let status = d.wait().unwrap();
        assert_eq!(None, std::os::unix::process::ExitStatusExt::signal(&status));
    }
    let out = under(&tmp, &["list", "--json"]);
    assert_eq!(text(&out.stdout), "{\"daemons\":[]}\n");
    std::fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn status_shows_unsaved_files_the_directory_and_terminals_and_kill_keeps_them_in_swap() {
    if !have_nvim() {
        return;
    }
    let tmp = scratch("kill");
    // as Neovim names it: macOS's /var is /private/var
    let real = tmp.canonicalize().unwrap();
    std::fs::write(tmp.join("f.txt"), "one\n").unwrap();
    std::fs::create_dir(tmp.join("sub")).unwrap();
    let sock = base_of(&tmp).join("work/nvim.sock");
    let mut ending = Ending {
        sock: sock.clone(),
        helpers: Vec::new(),
        tmp: tmp.clone(),
    };
    ending.helpers.push(in_pty(
        &tmp,
        &tmp,
        &["--name", "work", "--provider", "none", "f.txt"],
    ));
    until_expr(&sock, "1", |_| true).expect("work's Neovim never answered");
    let changed = "execute('cd sub | call setline(1, \"two\") | hide terminal sleep 30')";
    remote_expr(&sock, changed).expect("Neovim answers");
    let status = || under(&tmp, &["status", "--json"]);
    // told at its next SafeState
    let due = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let work = loop {
        let work = json(&status());
        let told = work["terminals"].as_array().is_some_and(|t| !t.is_empty())
            && work["unsaved"].as_array().is_some_and(|u| !u.is_empty())
            && work["dir"] == real.join("sub").to_str().unwrap();
        if told || std::time::Instant::now() > due {
            break work;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert_eq!(
        work["unsaved"],
        serde_json::json!([real.join("f.txt").to_str().unwrap()])
    );
    assert_eq!(work["dir"], real.join("sub").to_str().unwrap());
    let ptys = "join(map(filter(nvim_list_chans(), 'get(v:val, \"pty\", \"\") != \"\"'), \
                'v:val.pty'))";
    let pty = remote_expr(&sock, ptys);
    assert_eq!(work["terminals"], serde_json::json!([pty.unwrap()]));
    assert_eq!(work["panes"], 1);
    assert_eq!(work["provider"], "none (hint none)");
    let out = under(&tmp, &["status"]);
    let shown = text(&out.stdout);
    assert!(shown.starts_with("work\n  directory  "), "{shown}");
    let unsaved = format!("\n  unsaved    {}\n", real.join("f.txt").display());
    assert!(shown.contains(&unsaved), "{shown}");

    // refused while something is unsaved
    let out = under(&tmp, &["kill"]);
    assert_eq!(out.status.code(), Some(1));
    let refusal = text(&out.stderr);
    assert!(
        refusal.starts_with(&format!("{NAME}: work has unsaved changes: ")),
        "{refusal}"
    );
    assert!(
        refusal.ends_with(" (save them, or kill --force to keep them only in swap files)\n"),
        "{refusal}"
    );
    assert!(remote_expr(&sock, "1").is_some(), "it ended");

    // forced, it ends, and the changes are in a swap file
    let out = under(&tmp, &["kill", "--force", "--name", "work"]);
    assert_eq!((out.status.code(), text(&out.stderr)), (Some(0), ""));
    assert!(!base_of(&tmp).join("work/sock").exists());
    let swap = std::fs::read_dir(tmp.join("nvim/swap")).map(|d| {
        d.flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with("f.txt.swp"))
    });
    assert!(swap.unwrap_or(false), "no swap file for f.txt");
    // the attach ended `stopped`: 0
    let helper = ending.helpers.pop().unwrap();
    let status = helper.wait_with_output().unwrap().status;
    assert_eq!(status.code(), Some(0));
}

/// Sends Neovim at `sock` the keys `keys`, from Normal mode.
fn remote_send(sock: &Path, keys: &str) {
    let _ = Command::new("nvim")
        .args(["--clean", "--headless", "--server"])
        .arg(sock)
        .args(["--remote-send", &format!("<C-\\><C-N>{keys}")])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Waits up to 20 s for `file` to hold something, and gives it.
fn until_file(file: &Path) -> Option<String> {
    let due = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match std::fs::read_to_string(file) {
            Ok(s) if !s.is_empty() => return Some(s.trim().to_string()),
            _ if std::time::Instant::now() > due => return None,
            _ => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
}

/// `git` with no config of the user's, in `repo`.
fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
    text(&out.stdout).trim().to_string()
}

/// Whether `git` runs; with `CI` set, it must.
fn have_git() -> bool {
    let ran = Command::new("git").arg("--version").output().is_ok();
    assert!(
        ran || std::env::var_os("CI").is_none(),
        "git isn't installed"
    );
    ran
}

/// Scripts for Neovim's `:terminal`, in `tmp`, each run as `sh SCRIPT REPO
/// EXE OUT`. `commit.sh` runs `git commit` in REPO with EXE as its editor,
/// through `editor.sh`, which keeps EXE's status in `OUT.status` and its
/// stderr in `OUT.err`; git's own status goes to `OUT.git`. Hang-ups are
/// ignored, so they outlive Neovim. `attach.sh` and `no-wait.sh` open
/// `f.txt` in REPO, keeping status and stderr the same way.
fn terminal_scripts(tmp: &Path) {
    let editor = tmp.join("editor.sh");
    std::fs::write(
        &editor,
        "\"$ED_EXE\" \"$@\" 2> \"$ED_OUT.err\"; s=$?; echo $s > \"$ED_OUT.status\"; exit $s\n",
    )
    .unwrap();
    let commit = format!(
        "trap '' HUP\n\
         cd \"$1\" && export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 ED_EXE=\"$2\" \
         ED_OUT=\"$3\"\n\
         git -c user.name=t -c user.email=t@t -c commit.gpgsign=false \
         -c core.editor=\"sh {}\" commit -q; echo $? > \"$3.git\"\n",
        editor.display()
    );
    std::fs::write(tmp.join("commit.sh"), commit).unwrap();
    for (script, args) in [
        ("attach.sh", "attach --name work +2 f.txt"),
        ("no-wait.sh", "--no-wait f.txt"),
    ] {
        std::fs::write(
            tmp.join(script),
            format!("cd \"$1\" && \"$2\" {args} 2> \"$3.err\"; echo $? > \"$3.status\"\n"),
        )
        .unwrap();
    }
}

#[test]
fn as_git_s_editor_in_a_daemons_terminal_a_file_is_waited_for() {
    if !have_nvim() || !have_git() {
        return;
    }
    let tmp = scratch("waited");
    let repo = tmp.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("f.txt"), "one\ntwo\nthree\n").unwrap();
    git(&repo, &["add", "f.txt"]);
    terminal_scripts(&tmp);
    let sock = base_of(&tmp).join("work/nvim.sock");
    let mut ending = Ending {
        sock: sock.clone(),
        helpers: Vec::new(),
        tmp: tmp.clone(),
    };
    ending.helpers.push(in_pty(
        &tmp,
        &repo,
        &["--name", "work", "--provider", "none"],
    ));
    until_expr(&sock, "1", |_| true).expect("work's Neovim never answered");
    let exe = exe();
    // runs `script` in a :terminal, its output named `out`
    let in_terminal = |script: &str, out: &str| -> PathBuf {
        let out = tmp.join(out);
        let cmd = format!(
            "execute('terminal sh {} {} {} {}')",
            tmp.join(script).display(),
            repo.display(),
            exe.display(),
            out.display()
        );
        remote_expr(&sock, &cmd).expect("Neovim answers");
        out
    };
    let with = |out: &Path, ext: &str| PathBuf::from(format!("{}.{ext}", out.display()));
    let editing = |what: &str| until_expr(&sock, "expand('%:t')", |f| f == what);
    let log = base_of(&tmp).join("work/log");
    let dones = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches(" is done")
            .count()
    };
    // Neovim has run `keys`, and the daemon has read what it noted meanwhile
    let barrier = |keys: &str| {
        remote_send(
            &sock,
            &format!("{keys}:let g:barrier = {}<CR>", dones() + 100),
        );
        let want = format!("{}", dones() + 100);
        until_expr(&sock, "get(g:, 'barrier', 0)", |b| b == want).expect("Neovim answers");
        let out = under(&tmp, &["status", "--name", "work"]);
        assert_eq!(out.status.code(), Some(0));
    };

    // :wq: done, 0, and committed
    let out = in_terminal("commit.sh", "wq");
    assert_eq!(editing("COMMIT_EDITMSG").as_deref(), Some("COMMIT_EDITMSG"));
    remote_send(&sock, ":call setline(1, 'first')<CR>:wq<CR>");
    assert_eq!(until_file(&with(&out, "status")).as_deref(), Some("0"));
    assert_eq!(until_file(&with(&out, "git")).as_deref(), Some("0"));
    assert_eq!(git(&repo, &["log", "--format=%s"]), "first");

    // :w alone isn't done; :bd is
    std::fs::write(repo.join("f.txt"), "1\n2\n3\n").unwrap();
    git(&repo, &["add", "f.txt"]);
    let out = in_terminal("commit.sh", "bd");
    assert_eq!(editing("COMMIT_EDITMSG").as_deref(), Some("COMMIT_EDITMSG"));
    let before = dones();
    barrier(":call setline(1, 'second')<CR>:w<CR>");
    assert_eq!(before, dones(), "done at :w");
    assert!(!with(&out, "status").exists(), "done at :w");
    remote_send(&sock, ":bd<CR>");
    assert_eq!(until_file(&with(&out, "status")).as_deref(), Some("0"));
    assert_eq!(git(&repo, &["log", "-1", "--format=%s"]), "second");

    // attach naming the daemon it runs in opens its file there, waited
    // (#94 decision 24)
    let out = in_terminal("attach.sh", "attach");
    let at = until_expr(&sock, "expand('%:t') .. ':' .. line('.')", |a| {
        a == "f.txt:2"
    });
    assert_eq!(at.as_deref(), Some("f.txt:2"));
    let before = dones();
    barrier("");
    assert_eq!(before, dones());
    assert!(!with(&out, "status").exists(), "attach didn't wait");
    remote_send(&sock, ":q<CR>");
    assert_eq!(until_file(&with(&out, "status")).as_deref(), Some("0"));
    assert_eq!(std::fs::read_to_string(with(&out, "err")).unwrap(), "");

    // --no-wait returns once Neovim has the window
    let out = in_terminal("no-wait.sh", "no-wait");
    assert_eq!(until_file(&with(&out, "status")).as_deref(), Some("0"));
    let shown = remote_expr(&sock, "bufwinnr('f.txt') > 0");
    assert_eq!(shown.as_deref(), Some("1"));

    // $NEOPANE from a terminal not Neovim's, or naming no daemon: ignored,
    // with a warning, and a new daemon starts
    let work = base_of(&tmp).join("work/sock");
    let gone = tmp.join("gone.sock");
    let var = NAME.to_ascii_uppercase();
    for (dir, inside, why) in [
        (
            // short: a socket path has room for few bytes
            "e",
            work.to_str().unwrap(),
            format!("this terminal isn't one of work's (unset {var} to stop this warning)"),
        ),
        (
            "s",
            gone.to_str().unwrap(),
            format!("nothing answers at {}", gone.display()),
        ),
    ] {
        let cwd = tmp.join(dir);
        std::fs::create_dir(&cwd).unwrap();
        let env = [(var.as_str(), std::ffi::OsStr::new(inside))];
        let (helper, drawn) = in_pty_drawn(&tmp, &cwd, &[], &env, 80);
        let other = base_of(&tmp).join(dir).join("nvim.sock");
        let _other = Ending {
            sock: other.clone(),
            helpers: vec![helper],
            tmp: tmp.join("kept"),
        };
        let answered = until_expr(&other, "1", |_| true);
        let drawn = String::from_utf8_lossy(&drawn.lock().unwrap()).into_owned();
        let log = std::fs::read_to_string(base_of(&tmp).join(dir).join("log"));
        assert!(
            answered.is_some(),
            "no new daemon answered: {drawn:?} {log:?}"
        );
        let warning = format!("{NAME}: ignoring ${var}: {why}");
        assert!(drawn.contains(&warning), "{warning}: {drawn:?}");
    }

    // :cq quits Neovim and ends the daemon: the waited file is never done,
    // and git commits nothing
    std::fs::write(repo.join("f.txt"), "three\n").unwrap();
    git(&repo, &["add", "f.txt"]);
    let out = in_terminal("commit.sh", "cq");
    assert_eq!(editing("COMMIT_EDITMSG").as_deref(), Some("COMMIT_EDITMSG"));
    remote_send(&sock, ":call setline(1, 'third')<CR>:w<CR>:cq<CR>");
    let launcher = ending.helpers.pop().unwrap();
    let ended = launcher.wait_with_output().unwrap();
    assert_eq!(ended.status.code(), Some(1));
    assert_eq!(until_file(&with(&out, "status")).as_deref(), Some("1"));
    let err = std::fs::read_to_string(with(&out, "err")).unwrap();
    assert!(
        err.starts_with(&format!("{NAME}: work ended before ")) && err.ends_with(" was done\n"),
        "{err:?}"
    );
    assert_ne!(until_file(&with(&out, "git")).as_deref(), Some("0"));
    assert_eq!(git(&repo, &["log", "-1", "--format=%s"]), "second");
}

/// `neopane` with `args`, from no terminal, in `cwd`, its daemons under
/// `tmpdir` with nothing around them, as `in_pty` has them.
fn detached(tmpdir: &Path, cwd: &Path, args: &[&str]) -> Output {
    let upper = NAME.to_ascii_uppercase();
    let mut command = Command::new(exe());
    without_provider_vars(&mut command)
        .args(args)
        .current_dir(cwd)
        .env(neopane::daemon::dir::tmpdir_var(), tmpdir)
        .env("XDG_CONFIG_HOME", tmpdir)
        .env("XDG_STATE_HOME", tmpdir)
        .env_remove(&upper)
        .env_remove(format!("{upper}_CONFIG"))
        .env_remove(format!("{upper}_PROVIDER"))
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Waits up to 10 s for `done`.
fn within_10s(mut done: impl FnMut() -> bool) -> bool {
    let due = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < due {
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    false
}

/// What `drawn` shows so far, lossily.
fn shown(drawn: &Drawn) -> String {
    String::from_utf8_lossy(&drawn.lock().unwrap()).into_owned()
}

#[test]
fn detach_starts_a_kept_daemon_that_attach_shows_and_kill_ends() {
    if !have_nvim() {
        return;
    }
    let tmp = scratch("detach");
    std::fs::write(tmp.join("f.txt"), "detached text\n").unwrap();
    let cwd = tmp.join("work");
    std::fs::create_dir(&cwd).unwrap();
    let sock = base_of(&tmp).join("work/nvim.sock");
    let mut ending = Ending {
        sock: sock.clone(),
        helpers: Vec::new(),
        tmp: tmp.clone(),
    };

    // named after its directory, its name printed once Neovim answers
    let out = detached(&tmp, &cwd, &["--detach", "../f.txt"]);
    assert_eq!(
        (out.status.code(), text(&out.stdout), text(&out.stderr)),
        (Some(0), "work\n", "")
    );
    assert_eq!(
        remote_expr(&sock, "expand('%:t')").as_deref(),
        Some("f.txt")
    );
    let work = || json(&under(&tmp, &["status", "--json", "--name", "work"]));
    assert_eq!(
        (work()["panes"].clone(), work()["kept"].clone()),
        (0.into(), true.into())
    );
    let status = text(&under(&tmp, &["status"]).stdout).to_string();
    assert!(
        status.contains("\n  stays      until killed, started with --detach\n"),
        "{status}"
    );

    // a name running can't be started again
    let out = detached(&tmp, &cwd, &["--detach", "--name", "work"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        text(&out.stderr),
        format!("{NAME}: work is already running; attach with {NAME} attach --name work\n")
    );

    // attach shows its window
    let (helper, drawn, _keys) = in_pty_typed(&tmp, &tmp, &["attach"], &[], 80);
    ending.helpers.push(helper);
    assert!(
        within_10s(|| shown(&drawn).contains("detached text")),
        "{:?}",
        shown(&drawn)
    );
    assert!(within_10s(|| work()["panes"] == 1));

    // its last pane gone with nothing unsaved, it stays
    let mut helper = ending.helpers.pop().unwrap();
    helper.kill().unwrap();
    helper.wait().unwrap();
    assert!(within_10s(|| work()["panes"] == 0));
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(remote_expr(&sock, "1").as_deref(), Some("1"));
    let listed = text(&under(&tmp, &["list"]).stdout).to_string();
    assert!(listed.contains("\nwork  0 kept "), "{listed}");

    // kill ends it
    let out = under(&tmp, &["kill"]);
    assert_eq!((out.status.code(), text(&out.stderr)), (Some(0), ""));
    assert!(!base_of(&tmp).join("work/sock").exists());
}
