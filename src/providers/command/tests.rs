//! Core contract tests for the command runner.

use super::*;
use crate::name;

/// A runner with one command per `(capability, argv)`, each given
/// `timeout`, for an attach with `env` in `cwd`.
fn runner(
    commands: &[(Capability, &[&str])],
    timeout: Duration,
    env: &[(&str, &str)],
    cwd: &str,
) -> CommandProvider {
    let spec = Spec {
        name: "test".into(),
        commands: commands
            .iter()
            .map(|(cap, argv)| CapCommand {
                cap: *cap,
                argv: argv.iter().map(|w| w.as_bytes().to_vec()).collect(),
                timeout,
                protocol: 1,
            })
            .collect(),
        ..Spec::named("test")
    };
    let env: Vec<(Vec<u8>, Vec<u8>)> = env
        .iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
        .collect();
    CommandProvider::new(
        spec,
        &env,
        cwd.as_bytes(),
        Some(Path::new("/opt/np/bin/np")),
    )
    .unwrap()
}

fn close() -> Ask {
    Ask::Close {
        terminal: TerminalId::from("t1"),
    }
}

/// Waits up to `within` for `p` to answer, handing it its loop's
/// readiness only when its fd is ready, as the daemon does.
fn answer(p: &mut CommandProvider, within: Duration) -> Option<(AskId, Outcome)> {
    let deadline = Instant::now() + within;
    loop {
        if let Some(ProviderEvent::Answered { id, outcome }) = p.next() {
            return Some((id, outcome));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let mut fds = [libc::pollfd {
            fd: p.fd().unwrap(),
            events: libc::POLLIN,
            revents: 0,
        }];
        let ms = left.as_millis().clamp(1, 100) as libc::c_int;
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(fds.as_mut_ptr(), 1, ms) } > 0 {
            p.on_ready(RUN_TOKEN);
        }
    }
}

/// What `p` answers `ask` with, within 5 s.
fn outcome(p: &mut CommandProvider, ask: Ask) -> Outcome {
    p.ask(AskId(1), ask);
    let (id, outcome) = answer(p, Duration::from_secs(5)).expect("an answer");
    assert_eq!(AskId(1), id);
    outcome
}

/// Whether process `pid` is still there.
fn alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A directory of a test's own, named for this process and thread, removed
/// when dropped.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!(
            "{}-{tag}-{}-{}",
            name::NAME,
            std::process::id(),
            crate::util::thread_number()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn join(&self, file: &str) -> std::path::PathBuf {
        self.0.join(file)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Waits up to `most` for `p`'s loop to be ready, then hands it on.
fn wait_ready(p: &mut CommandProvider, most: Duration) {
    let mut fds = [libc::pollfd {
        fd: p.fd().unwrap(),
        events: libc::POLLIN,
        revents: 0,
    }];
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(fds.as_mut_ptr(), 1, most.as_millis() as libc::c_int) };
    p.on_ready(RUN_TOKEN);
}

fn focused(t: &str) -> ProviderEvent {
    ProviderEvent::Focused(TerminalId::from(t))
}

/// Makes a FIFO at `path`.
fn fifo(path: &std::path::Path) {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid C string.
    assert_eq!(0, unsafe { libc::mkfifo(c.as_ptr(), 0o600) });
}

/// A runner whose `events` and `report_layout` run step by step through FIFOs.
struct Stepped {
    dir: Scratch,
    p: CommandProvider,
    asked: u64,
}

impl Stepped {
    fn new(tag: &str, report_time: Duration) -> Stepped {
        let dir = Scratch::new(tag);
        for f in ["ev", "rep"] {
            fifo(&dir.join(f));
        }
        let at = |f: &str| dir.join(f).display().to_string();
        let events = format!(
            r#"exec 3<>'{}'; while read l <&3; do echo "$l"; done"#,
            at("ev")
        );
        let report = format!(
            r#"read code < '{}'; [ -n "$code" ] && exit "$code"; f=$(cat '{}')
               t='{{"rect":[0,0,1,1],"terminal":'
               echo "{{\"areas\":[{{\"id\":\"w\",\"terminals\":[$t\"a\"}},$t\"b\"}},$t\"c\"}}]}}],\"focus\":\"$f\"}}""#,
            at("rep"),
            at("focus")
        );
        let command = |cap, argv: &[&str], timeout| CapCommand {
            cap,
            argv: argv.iter().map(|w| w.as_bytes().to_vec()).collect(),
            timeout,
            protocol: 1,
        };
        let long = Duration::from_secs(5);
        let spec = Spec {
            commands: vec![
                command(
                    Capability::ReportLayout,
                    &["sh", "-c", &report],
                    report_time,
                ),
                command(Capability::Events, &["sh", "-c", &events], long),
            ],
            ..Spec::named("test")
        };
        let env = [(b"PATH".to_vec(), b"/usr/bin:/bin".to_vec())];
        let mut p = CommandProvider::new(spec, &env, b"/", None).unwrap();
        assert_eq!(Some(ProviderEvent::LayoutChanged), p.next());
        Stepped { dir, p, asked: 0 }
    }

    fn until(&mut self, enough: impl Fn(&[ProviderEvent], u64) -> bool) -> Vec<ProviderEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut told, mut answered) = (Vec::new(), 0);
        loop {
            while let Some(e) = self.p.next() {
                match e {
                    ProviderEvent::Answered { .. } => answered += 1,
                    e => told.push(e),
                }
            }
            if enough(&told, answered) {
                return told;
            }
            assert!(Instant::now() < deadline, "only told {told:?}");
            wait_ready(&mut self.p, Duration::from_millis(100));
        }
    }

    fn line(&mut self, line: &str) -> Vec<ProviderEvent> {
        std::fs::write(self.dir.join("ev"), format!("{line}\n")).unwrap();
        self.until(|t, _| t.contains(&ProviderEvent::LayoutChanged))
    }

    fn ask(&mut self, ask: Ask) {
        self.asked += 1;
        self.p.ask(AskId(self.asked), ask);
    }

    fn end_report(&mut self, focus: &str) -> Vec<ProviderEvent> {
        std::fs::write(self.dir.join("focus"), focus).unwrap();
        std::fs::write(self.dir.join("rep"), "\n").unwrap();
        self.until(|_, answered| answered == 1)
    }

    fn end_report_with(&mut self, exit_code: i32) -> Vec<ProviderEvent> {
        std::fs::write(self.dir.join("rep"), format!("{exit_code}\n")).unwrap();
        self.until(|_, answered| answered == 1)
    }
}

#[test]
fn exit_69_or_no_program_is_unsupported_and_any_other_failure_fails() {
    let mut p = runner(
        &[(Capability::Close, &["sh", "-c", "exit 69"])],
        Duration::from_secs(5),
        &[],
        "/",
    );
    assert_eq!(Outcome::Unsupported, outcome(&mut p, close()));

    let mut p = runner(
        &[(
            Capability::Close,
            &["sh", "-c", "echo 'no such pane' >&2; echo more >&2; exit 1"],
        )],
        Duration::from_secs(5),
        &[],
        "/",
    );
    assert_eq!(
        Outcome::Failed("exit 1: no such pane".into()),
        outcome(&mut p, close())
    );

    let mut p = runner(
        &[(Capability::Close, &["sh", "-c", "kill -9 $$"])],
        Duration::from_secs(5),
        &[],
        "/",
    );
    assert_eq!(
        Outcome::Failed("killed by signal 9".into()),
        outcome(&mut p, close())
    );

    let mut p = runner(
        &[(Capability::Close, &["/no/such/program"])],
        Duration::from_secs(5),
        &[],
        "/",
    );
    p.ask(AskId(1), close());
    // never inline: only once its loop says so
    assert_eq!(None, p.next());
    assert_eq!(
        Some((AskId(1), Outcome::Unsupported)),
        answer(&mut p, Duration::from_secs(5))
    );
}

#[test]
fn a_command_past_its_time_is_ended_with_its_group_and_answers_nothing() {
    let dir = std::env::temp_dir().join(format!("{}-timeout-{}", name::NAME, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pid_file = dir.join("pid");
    // a grandchild that ignores SIGTERM: only the SIGKILL a second later ends it
    let script = format!(
        "(trap '' TERM; exec sleep 30) & echo $! > {}; wait",
        pid_file.display()
    );
    let argv = ["sh", "-c", script.as_str()];
    let mut p = runner(
        &[(Capability::Close, &argv)],
        Duration::from_millis(300),
        &[],
        "/",
    );
    let started = Instant::now();
    p.ask(AskId(1), close());
    let grandchild = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<libc::pid_t>().ok())
        {
            break pid;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "no grandchild");
        std::thread::sleep(Duration::from_millis(10));
    };
    // past its time the leader goes with SIGTERM; it answers nothing, as
    // the act has timed out
    assert_eq!(None, answer(&mut p, Duration::from_millis(900)));
    assert!(alive(grandchild), "the grandchild ignores SIGTERM");
    let _ = answer(&mut p, Duration::from_millis(1500));
    let gone = Instant::now();
    while alive(grandchild) {
        // an orphan that died is reaped by init soon after
        assert!(
            gone.elapsed() < Duration::from_secs(3),
            "the grandchild lives"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(started.elapsed() >= Duration::from_millis(1300));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_report_after_the_last_line_tells_of_focus() {
    let (a, b) = (TerminalId::from("a"), TerminalId::from("b"));
    let tell = |t: &TerminalId| FocusStep::Tell(t.clone());
    // (read, line waiting, told, after the last focus act): what it does
    let rows = [
        (Some(&a), Some(&b), None, false, FocusStep::AskAgain),
        (None, Some(&b), None, false, FocusStep::AskAgain),
        (Some(&a), None, None, false, FocusStep::Nothing),
        (Some(&a), Some(&b), Some(&b), true, tell(&a)),
        (None, Some(&b), None, true, tell(&b)),
        (Some(&a), None, Some(&b), true, tell(&a)),
        (Some(&a), None, None, true, tell(&a)),
        (Some(&a), None, Some(&a), true, FocusStep::Nothing),
        (None, None, Some(&a), true, FocusStep::Nothing),
    ];
    for (read, line, told, after_acts, want) in rows {
        assert_eq!(
            want,
            focus_to_tell(read, line, told, after_acts),
            "{read:?} {line:?} {told:?} {after_acts}"
        );
    }
}

/// A line's focus, waiting for a report to tell it, is told as heard at
/// once: the daemon holds the focus acts it asks until then (SPI-1190).
#[test]
fn a_lines_focus_waiting_for_a_report_is_told_as_heard_at_once() {
    let mut s = Stepped::new("heard", Duration::from_secs(5));
    let heard = ProviderEvent::FocusHeard(TerminalId::from("c"));
    let told = s.line(r#"{"focus":"c"}"#);
    assert_eq!(vec![heard, ProviderEvent::LayoutChanged], told);
    s.ask(Ask::ReportLayout);
    assert_eq!(vec![focused("c")], s.end_report("c"));
}

#[test]
fn unsupported_report_ends_waiting_even_after_an_events_line() {
    let mut s = Stepped::new("unsupported-report", Duration::from_secs(5));

    // A stale successful report started before a newer events line still does
    // not overwrite the newer focus.
    s.ask(Ask::ReportLayout);
    let told = s.line(r#"{"focus":"b"}"#);
    assert_eq!(
        vec![
            ProviderEvent::FocusHeard(TerminalId::from("b")),
            ProviderEvent::LayoutChanged,
        ],
        told
    );
    assert!(s.end_report("a").is_empty());

    // An unsupported report (exit 69) ends waiting even when an events line
    // arrived while it was in flight, emitting that line's focus and letting
    // subsequent lines emit Focused directly.
    s.ask(Ask::ReportLayout);
    let told = s.line(r#"{"focus":"c"}"#);
    assert_eq!(
        vec![
            ProviderEvent::FocusHeard(TerminalId::from("c")),
            ProviderEvent::LayoutChanged,
        ],
        told
    );
    assert_eq!(vec![focused("c")], s.end_report_with(69));

    let told = s.line(r#"{"focus":"a"}"#);
    assert_eq!(vec![focused("a"), ProviderEvent::LayoutChanged], told);
}
