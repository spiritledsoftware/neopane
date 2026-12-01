//! Rex's `find` (#92 decision 26, ADR 0006): whether a self-attached
//! terminal is the Rex block its `REX_BLOCK` names.
//!
//! Rex has no tty for a block, only its processes: `terminal.process` gives
//! the block's `child`, `login`'s on macOS. Its controlling terminal is the
//! block's, so it is compared with the attaching terminal's device, which
//! the daemon reads as it accepts the attach. Equal is in reach, with the
//! block as its id; another terminal, or a block not in Rex's session, is
//! out of reach. Where Rex or the system can't say, `REX_BLOCK` is trusted.

use crate::rex::client::{self, ResponseResult};
use crate::rex::ids;

/// The variable naming the attaching terminal's block: `find`'s only one.
pub(crate) const BLOCK_VAR: &str = "REX_BLOCK";

/// The device of process `pid`'s controlling terminal, as `st_rdev` has
/// one, if it has one and the system says.
pub(crate) type TtyOfPid = fn(u32) -> Option<u64>;

/// What a `find` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The block's terminal is the attach's.
    Proven,
    /// Out of reach, and why.
    Disproved(String),
    /// Rex or the system couldn't say, and why: `REX_BLOCK` is trusted.
    Unprovable(String),
}

/// What a `find` came to, and the terminal of the Rex block's child, if
/// the system says: `provider check` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub verdict: Verdict,
    pub theirs: Option<u64>,
}

/// The device of the controlling terminal of the Rex block's child, in
/// Rex's answer to `terminal.process`, if the system says.
pub(crate) fn child_tty(result: &ResponseResult, tty_of_pid: TtyOfPid) -> Option<u64> {
    let ResponseResult::Ok(ok) = result else {
        return None;
    };
    let pid = client::get_int(client::get(ok, "child"), "pid")?;
    tty_of_pid(u32::try_from(pid).ok()?)
}

/// The block `REX_BLOCK` names in `env`, the `find` variables' values, or
/// why it names none: out of reach.
pub(crate) fn block_in(env: &[(Vec<u8>, Vec<u8>)]) -> Result<String, String> {
    let Some(b) = crate::attach::env_value(env, BLOCK_VAR) else {
        return Err(format!("{BLOCK_VAR} is unset"));
    };
    match ids::block(b) {
        Ok(_) => Ok(String::from_utf8_lossy(b).into_owned()),
        Err(_) => Err(format!(
            "{BLOCK_VAR} isn't a block id: {}",
            String::from_utf8_lossy(b)
        )),
    }
}

/// The verdict on Rex's answer to `terminal.process` for the block, given
/// the attaching terminal's `device`.
pub(crate) fn verdict(
    result: &ResponseResult,
    device: Option<u64>,
    tty_of_pid: TtyOfPid,
) -> Verdict {
    let ok = match result {
        ResponseResult::Err(e) if e.code == "not_found" => {
            return Verdict::Disproved(format!("{BLOCK_VAR} names no block of this Rex session"));
        }
        ResponseResult::Err(e) => {
            return Verdict::Unprovable(format!(
                "Rex's terminal.process failed: {}: {}",
                e.code, e.message
            ));
        }
        ResponseResult::Ok(ok) => ok,
    };
    let Some(pid) = client::get_int(client::get(ok, "child"), "pid") else {
        return Verdict::Unprovable("Rex's terminal.process gave no child".into());
    };
    let Some(theirs) = u32::try_from(pid).ok().and_then(tty_of_pid) else {
        return Verdict::Unprovable(format!("no controlling terminal for pid {pid}"));
    };
    let Some(ours) = device else {
        return Verdict::Unprovable("the attaching terminal's device is unknown".into());
    };
    if ours == theirs {
        Verdict::Proven
    } else {
        Verdict::Disproved(format!("{BLOCK_VAR} names another terminal"))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use serde_json::{Value, json};

    use super::*;
    use crate::attach::PaneId;
    use crate::daemon::provider::{Answer, Ask, AskId, Outcome, PaneProvider, ProviderEvent};
    use crate::providers::rex::RexProvider;
    use crate::rex::session::tests::{sent, server_frame, session};

    const BLOCK: &str = "block:01a17fb6-c5b4-7d9c-8e1e-9fd2a65e8a50";

    /// The device the fake gives process 42's terminal; every other process
    /// has none.
    const LOGIN_TTY: u64 = 0x1000_0006;

    fn fake_tty_of_pid(pid: u32) -> Option<u64> {
        (pid == 42).then_some(LOGIN_TTY)
    }

    /// Rex's pane provider on a socket, the fake telling terminals, and
    /// Rex's end.
    fn rex() -> (RexProvider, UnixStream) {
        let (s, theirs) = session();
        let mut p = RexProvider::new(s);
        p.tty_of_pid = fake_tty_of_pid;
        (p, theirs)
    }

    /// A `find` for an attach with `REX_BLOCK` `block`, if any, on terminal
    /// `device`.
    fn find(block: Option<&str>, device: Option<u64>) -> Ask {
        Ask::Find {
            pane: PaneId::parse("1-abcdefghij").unwrap(),
            pid: 7,
            tty: "/dev/ttys006".into(),
            device,
            title: String::new(),
            env: block
                .map(|b| (BLOCK_VAR.as_bytes().to_vec(), b.as_bytes().to_vec()))
                .into_iter()
                .collect(),
        }
    }

    /// Rex sends `frame` as an answer to request 1, which the provider reads:
    /// what it then tells.
    fn rex_says(p: &mut RexProvider, theirs: &mut UnixStream, frame: Value) -> Vec<ProviderEvent> {
        let mut frame = frame;
        frame["type"] = json!("response");
        frame["id"] = json!("1");
        frame["seq"] = json!(0);
        theirs.write_all(&server_frame(&frame.to_string())).unwrap();
        p.on_ready(0);
        std::iter::from_fn(|| p.next()).collect()
    }

    fn child(pid: i64) -> Value {
        json!({ "payload": { "child": { "pid": pid, "user_id": 0, "name": "login" } } })
    }

    fn refused(code: &str) -> Value {
        json!({ "error": { "code": code, "message": "no", "status": 404 } })
    }

    fn outcome(events: &[ProviderEvent]) -> &Outcome {
        match events {
            [
                ProviderEvent::Answered {
                    id: AskId(9),
                    outcome,
                },
            ] => outcome,
            _ => panic!("{events:?}"),
        }
    }

    fn found() -> Outcome {
        Outcome::Done(Answer::Terminal(BLOCK.into()))
    }

    /// The requests Rex read, as method and payload, once `p` is dropped.
    fn requests(p: RexProvider, theirs: UnixStream) -> Vec<(String, Value)> {
        drop(p);
        sent(theirs)
            .iter()
            .map(|t| {
                let v: Value = serde_json::from_str(t).unwrap();
                (v["method"].as_str().unwrap().into(), v["payload"].clone())
            })
            .collect()
    }

    #[test]
    fn find_proves_the_block_whose_childs_terminal_is_the_attachs() {
        let (mut p, mut theirs) = rex();
        p.ask(AskId(9), find(Some(BLOCK), Some(LOGIN_TTY)));
        let told = rex_says(&mut p, &mut theirs, child(42));
        assert_eq!(&found(), outcome(&told));
        assert_eq!(
            vec![(
                "com.superlogical.terminal.process".to_string(),
                json!({ "session_id": "session:s", "block_id": BLOCK })
            )],
            requests(p, theirs)
        );
    }

    #[test]
    fn find_disproves_a_block_on_another_terminal_or_not_in_the_session() {
        // REX_BLOCK leaked into a terminal Rex doesn't run
        let (mut p, mut theirs) = rex();
        p.ask(AskId(9), find(Some(BLOCK), Some(LOGIN_TTY + 1)));
        let told = rex_says(&mut p, &mut theirs, child(42));
        assert!(
            matches!(outcome(&told), Outcome::Failed(why) if why == "REX_BLOCK names another terminal"),
            "{told:?}"
        );

        let (mut p, mut theirs) = rex();
        p.ask(AskId(9), find(Some(BLOCK), Some(LOGIN_TTY)));
        let told = rex_says(&mut p, &mut theirs, refused("not_found"));
        assert!(matches!(outcome(&told), Outcome::Failed(_)), "{told:?}");
    }

    #[test]
    fn find_without_a_rex_block_is_out_of_reach_unasked() {
        for block in [None, Some("block:short")] {
            let (mut p, theirs) = rex();
            p.ask(AskId(9), find(block, Some(LOGIN_TTY)));
            let told: Vec<_> = std::iter::from_fn(|| p.next()).collect();
            assert!(matches!(outcome(&told), Outcome::Failed(_)), "{told:?}");
            assert!(requests(p, theirs).is_empty());
        }
    }

    #[test]
    fn find_trusts_the_block_where_it_cant_be_proved() {
        let cases = [
            // the system won't say for this pid
            (child(43), Some(LOGIN_TTY)),
            // the attach's terminal is relayed, with no tty
            (child(42), None),
            // Rex can't say
            (refused("method_not_found"), Some(LOGIN_TTY)),
            (json!({ "payload": {} }), Some(LOGIN_TTY)),
        ];
        for (answer, device) in cases {
            let (mut p, mut theirs) = rex();
            p.ask(AskId(9), find(Some(BLOCK), device));
            let told = rex_says(&mut p, &mut theirs, answer.clone());
            assert_eq!(&found(), outcome(&told), "{answer}");
        }
    }

    /// In a Rex pane, its own block, as a self-attach from it finds it, on
    /// macOS (and on Linux, #133). Skips elsewhere.
    #[test]
    fn live_find_proves_its_own_block() {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let (Some(url), Some(block)) = (var("REX_SERVER"), var("REX_BLOCK")) else {
            eprintln!("skipping: not in a Rex pane");
            return;
        };
        let env: Vec<(Vec<u8>, Vec<u8>)> = std::env::vars_os()
            .map(|(k, v)| (k.into_encoded_bytes(), v.into_encoded_bytes()))
            .collect();
        let target = crate::providers::rex::target_in(&env).unwrap();
        // stdin, the block's terminal: as a helper hands it over (/dev/tty
        // is a device of its own)
        use std::os::fd::AsFd;
        // SAFETY: isatty only inspects the fd.
        if unsafe { libc::isatty(libc::STDIN_FILENO) } == 0 {
            eprintln!("skipping: stdin isn't a terminal");
            return;
        }
        let tty = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
        let device = crate::daemon::attach_conn::tty_device(Some(&tty), b"");
        assert!(device.is_some());
        let stream = crate::rex::client::connect_to(&url).unwrap();
        let mut p = RexProvider::connecting(stream, target).unwrap();
        let mut ask = find(Some(&block), device);
        if let Ask::Find { pid, .. } = &mut ask {
            *pid = std::process::id();
        }
        p.ask(AskId(9), ask);
        let fd = p.session.client.fd();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            assert!(std::time::Instant::now() < deadline, "no answer from Rex");
            let mut fds = [libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            }];
            // SAFETY: one valid pollfd.
            unsafe { libc::poll(fds.as_mut_ptr(), 1, 100) };
            p.on_ready(0);
            while let Some(e) = p.next() {
                if let ProviderEvent::Answered { outcome, .. } = e {
                    assert_eq!(
                        Outcome::Done(Answer::Terminal(block.as_str().into())),
                        outcome
                    );
                    // proven, not trusted
                    assert!(!p.trusted, "REX_BLOCK was trusted unproved");
                    return;
                }
            }
        }
    }
}
