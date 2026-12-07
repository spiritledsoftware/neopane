//! Choosing a pane provider at a self-attach (#114), dropping it and choosing
//! again (#115). Rex's own side of this is its provider's tests: here, the
//! fake is chosen.

use std::cell::RefCell;
use std::collections::VecDeque;

use super::*;
use crate::daemon::pane::Reach;
use crate::daemon::provider::AskId;
use crate::providers::choose::Chosen;

const BLOCK: &str = "block:01a17fb6-c5b4-7d9c-8e1e-9fd2a65e8a50";
const BLOCK_2: &str = "block:01a17fb6-c5b4-7d9c-8e1e-9fd2a65e8a52";
const BLOCK_3: &str = "block:01a17fb6-c5b4-7d9c-8e1e-9fd2a65e8a53";

/// A self-attach's hello from a pane of Rex session `session`, with
/// `REX_BLOCK` `block`.
fn rex_hello(session: &str, block: &str) -> Vec<u8> {
    use crate::daemon::attach_conn::{self_hello, test_terminal};
    let mut t = test_terminal(80, 24);
    t.env = env_of(session, block);
    self_hello(t)
}

/// A requested pane's hello from a pane of Rex session `session`, with
/// `REX_BLOCK` `block`.
fn requested_rex_hello(pane: crate::attach::PaneId, session: &str, block: &str) -> Vec<u8> {
    use crate::daemon::attach_conn::{requested_hello, test_terminal};
    let mut t = test_terminal(80, 24);
    t.env = env_of(session, block);
    requested_hello(pane, t)
}

fn env_of(session: &str, block: &str) -> Vec<(Vec<u8>, Vec<u8>)> {
    [
        ("REX_SERVER", "unix:///fake/rex.sock"),
        ("REX_SESSION", session),
        ("REX_BLOCK", block),
    ]
    .iter()
    .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
    .collect()
}

/// A fake as the built-in default chooses Rex: it can open, close and
/// `find`, with Rex's context variables.
fn finding() -> FakeProvider {
    let mut f = FakeProvider::opening();
    f.caps.insert(Capability::Find);
    f.caps.insert(Capability::Focus);
    f.context = &["REX_SERVER", "REX_SESSION"];
    f
}

/// A daemon with no pane provider, Neovim set up, whose self-attaches
/// choose each of `fakes` in turn.
fn fixture_choosing(fakes: Vec<FakeProvider>) -> Fixture {
    let mut fx = with_provider(None);
    fx.d.nvim.ready = true;
    let choices: RefCell<VecDeque<Chosen>> = RefCell::new(
        fakes
            .into_iter()
            .map(|f| Chosen::Provider {
                held: Box::new(f),
                spent: Duration::ZERO,
            })
            .collect(),
    );
    fx.d.test_choose = Some(Box::new(move |_| {
        choices.borrow_mut().pop_front().unwrap_or(Chosen::None {
            why: "none left".into(),
        })
    }));
    fx
}

/// Self-attaches `hello` to `fx`'s daemon, its pane still without a
/// window: its id, its helper's end, and its pty.
fn attach_later(fx: &mut Fixture, hello: &[u8]) -> (u32, UnixStream, Pty) {
    let (helper, pty) = self_attach_with(fx, "later", hello);
    fx.d.window_ask = None;
    (fx.d.panes.list.last().unwrap().id, helper, pty)
}

fn choosing_id(d: &Daemon) -> Option<u32> {
    d.choosing.as_ref().map(|c| c.id)
}

/// Self-attaches `hello` to `fx`'s daemon, its pane showing window 1000:
/// its id, its helper's end, and its pty.
fn attach_showing_1000(fx: &mut Fixture, hello: &[u8]) -> (u32, UnixStream, Pty) {
    draw_external(&mut fx.d, 2, 1000, 80, 23);
    let (helper, pty) = self_attach_with(fx, "choose", hello);
    let p = fx.d.panes.list.last_mut().unwrap();
    p.neovim_window_handle = Some(1000);
    fx.d.window_ask = None;
    fx.d.nvim.current_win = 1000;
    let id = p.id;
    (id, helper, pty)
}

/// The id of the last `find` asked, and its pane id.
fn last_find(d: &mut Daemon) -> (AskId, crate::attach::PaneId) {
    let (id, ask) = last_ask(d);
    let Ask::Find { pane, .. } = ask else {
        panic!("not a find: {ask:?}");
    };
    (id, pane)
}

/// The id of the last `open_beside` asked, and its ask.
fn last_open_beside(d: &mut Daemon) -> (AskId, Ask) {
    let (id, ask) = last_ask(d);
    assert!(
        matches!(ask, Ask::OpenBeside { .. }),
        "not an open_beside: {ask:?}"
    );
    (id, ask)
}

/// The last ask, and its id.
fn last_ask(d: &mut Daemon) -> (AskId, Ask) {
    fake(d).asks.last().expect("an ask").clone()
}

/// The pane provider finds the terminal of the last `find`: `block`.
fn found(d: &mut Daemon, block: &str) {
    let (id, _) = last_find(d);
    fake(d).opened(id, block);
    d.drain_provider().unwrap();
}

fn finds_asked(d: &mut Daemon) -> usize {
    fake(d)
        .asked()
        .iter()
        .filter(|a| matches!(a, Ask::Find { .. }))
        .count()
}

/// Neovim's second window, split off the first to its right, as `-O a b`
/// makes it.
fn split_1001_off_1000(fx: &mut Fixture) {
    draw_external(&mut fx.d, 3, 1001, 40, 23);
    fx.d.changes.note_split(windows::Split {
        win: 1001,
        side_by_side: true,
        before: false,
        from: 1000,
        tab: 0,
    });
    fx.d.reconcile().unwrap();
}

/// A daemon that chose a fake from a pane showing window 1000, in reach as
/// `BLOCK`, with a requested pane for window 1001 attached as `BLOCK_2`;
/// its next choice is a second fake. The two panes' ids, and what keeps
/// their terminals open.
fn chosen_with_a_requested_pane() -> (Fixture, [u32; 2], Vec<(UnixStream, Pty)>) {
    let (mut fx, first, h1, p1, pane) = chosen_with_a_requested_pane_opened();
    let h2 = attach_requested(&mut fx, pane);
    let requested = fx.d.panes.by_win(1001).unwrap().id;
    assert!(
        fx.d.panes
            .by_id(requested)
            .unwrap()
            .terminal_surface
            .is_some()
    );
    let _ = sent_to_nvim(&mut fx);
    (fx, [first, requested], vec![(h1, p1), h2])
}

/// As `chosen_with_a_requested_pane`, its terminal opened as `BLOCK_2` but
/// not attached yet: the choosing pane's id, what keeps it open, and the
/// requested pane's pane id.
fn chosen_with_a_requested_pane_opened() -> (Fixture, u32, UnixStream, Pty, crate::attach::PaneId) {
    let mut fx = fixture_choosing(vec![finding(), finding()]);
    let (first, h1, p1) = attach_showing_1000(&mut fx, &rex_hello("session:s", BLOCK));
    found(&mut fx.d, BLOCK);
    split_1001_off_1000(&mut fx);
    let (ask, Ask::OpenBeside { pane, .. }) = last_open_beside(&mut fx.d) else {
        unreachable!()
    };
    fake(&mut fx.d).opened(ask, BLOCK_2);
    fx.d.drain_provider().unwrap();
    (fx, first, h1, p1, pane)
}

/// The terminal of requested pane `pane` attaches, from Rex block `BLOCK_2`.
fn attach_requested(fx: &mut Fixture, pane: crate::attach::PaneId) -> (UnixStream, Pty) {
    let at = Address::new(&format!("rejoin-{}-{}", fx.d.panes.list.len(), pane));
    let pty = Pty::new(40, 23);
    let h = at.send(
        &requested_rex_hello(pane, "session:s", BLOCK_2),
        Some(pty.slave),
    );
    fx.d.accept(&at.server).unwrap();
    (h, pty)
}

#[test]
fn a_self_attach_after_a_pane_provider_gone_chooses_again_and_the_attached_panes_rejoin() {
    let (mut fx, [first, requested], _keep) = chosen_with_a_requested_pane();
    // what the first found unsupported isn't the next one's
    fake(&mut fx.d).caps.insert(Capability::Focus);
    fx.d.act(Ask::Focus {
        terminal: TerminalId::from(BLOCK),
    });
    let id = fake(&mut fx.d).last_id();
    fake(&mut fx.d).answer(id, Outcome::Unsupported);
    fx.d.drain_provider().unwrap();
    assert!(fx.d.asks.unsupported(Capability::Focus));
    fake(&mut fx.d).push(ProviderEvent::Gone {
        reason: "Rex hung up".into(),
    });
    fx.d.drain_provider().unwrap();
    assert!(fx.d.provider.is_none());
    assert!(!fx.d.asks.unsupported(Capability::Focus));

    // a new self-attach chooses again
    let (third, _h3, _p3) = attach_later(&mut fx, &rex_hello("session:s", BLOCK_3));
    assert_eq!(Some(third), choosing_id(&fx.d));
    assert_eq!(1, finds_asked(&mut fx.d));
    // the panes attached before wait for the choice, out of reach
    assert_eq!(Reach::Out, fx.d.panes.by_id(first).unwrap().reach);
    found(&mut fx.d, BLOCK_3);
    assert_eq!(None, choosing_id(&fx.d));

    // confirmed: each pane attached before is asked for in turn, and
    // rejoins
    for _ in 0..2 {
        let (_, pane) = last_find(&mut fx.d);
        let id = fx.d.panes.by_attach_id(&pane).unwrap().id;
        assert!([first, requested].contains(&id), "{id}");
        assert_eq!(Reach::Finding, fx.d.panes.by_id(id).unwrap().reach);
        found(&mut fx.d, if id == first { BLOCK } else { BLOCK_2 });
    }
    assert_eq!(3, finds_asked(&mut fx.d));
    let p = fx.d.panes.by_id(first).unwrap();
    assert_eq!(
        (Reach::In, Some(TerminalId::from(BLOCK))),
        (p.reach, p.terminal.clone())
    );
    let p = fx.d.panes.by_id(requested).unwrap();
    assert_eq!(
        (Reach::In, Some(TerminalId::from(BLOCK_2))),
        (p.reach, p.terminal.clone())
    );
}
