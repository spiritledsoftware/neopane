//! Core tests for Rex's pane provider: revision-gated focus settling and split-resize logic.

use std::io::Write;
use std::os::unix::net::UnixStream;

use serde_json::{Value, json};

use super::*;
use crate::daemon::provider::Direction;
use crate::rex::session::tests::{sent, server_frame, session};

fn rex() -> (RexProvider, UnixStream) {
    let (s, theirs) = session();
    (RexProvider::new(s), theirs)
}

fn reply(p: &mut RexProvider, theirs: &mut UnixStream, id: u64, payload: Value) {
    let text = json!({ "type": "response", "id": id.to_string(), "seq": 0, "payload": payload });
    theirs.write_all(&server_frame(&text.to_string())).unwrap();
    p.on_ready(0);
}

fn events(p: &mut RexProvider) -> Vec<ProviderEvent> {
    std::iter::from_fn(|| p.next()).collect()
}

fn answered(id: u64, outcome: Outcome) -> ProviderEvent {
    ProviderEvent::Answered {
        id: AskId(id),
        outcome,
    }
}

fn requests(p: RexProvider, theirs: UnixStream) -> Vec<(String, Value)> {
    drop(p);
    sent(theirs)
        .iter()
        .map(|t| {
            let v: Value = serde_json::from_str(t).unwrap();
            (
                v["method"].as_str().unwrap().to_string(),
                v["payload"].clone(),
            )
        })
        .collect()
}

fn focus(t: &str) -> Ask {
    Ask::Focus {
        terminal: TerminalId::from(t),
    }
}

fn window_id(n: u32) -> String {
    format!("window:00000000-0000-0000-0000-{n:0>12}")
}

fn block_id(n: u32) -> String {
    format!("block:00000000-0000-0000-0000-{n:0>12}")
}

fn view_changes(p: &mut RexProvider, theirs: &mut UnixStream, id: u64, rev: i64, windows: Value) {
    let changed = json!({ "type": "event", "seq": 0, "payload": {
        "type": "session_view_changed", "payload": { "revision": rev } } });
    theirs
        .write_all(&server_frame(&changed.to_string()))
        .unwrap();
    p.on_ready(0);
    let view = json!({ "revision": rev, "active_window_id": window_id(2),
        "windows": windows });
    reply(p, theirs, id, view);
}

fn view_focused(
    p: &mut RexProvider,
    theirs: &mut UnixStream,
    id: u64,
    rev: i64,
    block: &str,
) -> Vec<ProviderEvent> {
    let windows = json!([{ "window_id": window_id(2), "focused_block_id": block, "layers": [
        { "kind": "tiled", "layout": { "block_id": block, "rect": [0, 0, 1, 1] } } ] }]);
    view_changes(p, theirs, id, rev, windows);
    events(p)
}

fn focus_told(told: &[ProviderEvent]) -> (Option<&str>, Option<&str>) {
    let current = told.iter().find_map(|e| match e {
        ProviderEvent::Layout(l) => Some(l.current.as_ref().map(TerminalId::as_str)),
        _ => None,
    });
    let focused = told.iter().find_map(|e| match e {
        ProviderEvent::Focused(t) => Some(t.as_str()),
        _ => None,
    });
    (current.expect("a layout"), focused)
}

#[test]
fn only_the_last_of_two_focus_requests_settles() {
    let (mut p, mut theirs) = rex();
    let (a, b) = (block_id(1), block_id(2));
    p.ask(AskId(1), focus(&a));
    p.ask(AskId(2), focus(&b));
    reply(&mut p, &mut theirs, 1, json!({ "revision": 5 }));
    events(&mut p);
    // the first one's echo, while the second is still out: no focus told
    let told = view_focused(&mut p, &mut theirs, 3, 6, &a);
    assert_eq!((None, None), focus_told(&told));
    // the second answers: the view after it tells its block
    reply(&mut p, &mut theirs, 2, json!({ "revision": 7 }));
    events(&mut p);
    let told = view_focused(&mut p, &mut theirs, 4, 8, &b);
    assert_eq!((Some(b.as_str()), Some(b.as_str())), focus_told(&told));
}

#[test]
fn a_view_older_than_the_revision_our_focus_landed_at_tells_no_focus() {
    let (mut p, mut theirs) = rex();
    let (a, b) = (block_id(1), block_id(2));
    p.ask(AskId(1), focus(&a));
    reply(&mut p, &mut theirs, 1, json!({ "revision": 10 }));
    events(&mut p);
    // from before our change landed
    let told = view_focused(&mut p, &mut theirs, 2, 9, &b);
    assert_eq!((None, None), focus_told(&told));
    // at the revision it landed at, a different block is told: maybe the user's
    let told = view_focused(&mut p, &mut theirs, 3, 10, &b);
    assert_eq!((Some(b.as_str()), Some(b.as_str())), focus_told(&told));
}

fn leaf(n: u32) -> Value {
    json!({ "rect": [0, 0, 1, 1], "block_id": block_id(n) })
}

fn split(before: Value, after: Value) -> Value {
    json!({ "rect": [0, 0, 1, 1], "split": {
        "split_id": "split:x", "direction": "horizontal", "ratio": 0.5,
        "before": before, "after": after } })
}

fn tiled(p: &mut RexProvider, theirs: &mut UnixStream, id: u64, layout: Value) {
    let windows = json!([{ "window_id": window_id(2), "focused_block_id": block_id(1),
        "layers": [{ "layer_id": "layer:x", "kind": "tiled", "bounds": [0, 0, 1, 1],
                     "layout": layout, "blocks": [] }] }]);
    view_changes(p, theirs, id, 1, windows);
    events(p);
}

fn resize_of(terminal: u32, origin: u32, ratio: f64) -> Ask {
    Ask::Resize {
        terminal: TerminalId::from(block_id(terminal).as_str()),
        origin: TerminalId::from(block_id(origin).as_str()),
        dir: Direction::Right,
        size: 20,
        ratio,
    }
}

fn resize_pane(before: u32, after: u32, ratio: f64) -> (String, Value) {
    (
        "session.resize_pane".to_string(),
        json!({ "session_id": "session:s", "before_block_id": block_id(before),
                "after_block_id": block_id(after), "direction": "horizontal", "ratio": ratio }),
    )
}

#[test]
fn a_resize_of_two_blocks_side_by_side_in_rex_resizes_their_split_whichever_is_first() {
    let (mut p, mut theirs) = rex();
    // 1 | 2, as a pane left where it opened has it
    tiled(&mut p, &mut theirs, 1, split(leaf(1), leaf(2)));
    // in Rex's order: 1 has the rest
    p.ask(AskId(2), resize_of(2, 1, 0.25));
    reply(&mut p, &mut theirs, 2, json!({}));
    // the other way round, as Neovim has them after `<C-w>x`: 1 is the
    // terminal, so it gets its share
    p.ask(AskId(3), resize_of(1, 2, 0.25));
    reply(&mut p, &mut theirs, 3, json!({}));
    let done = || Outcome::Done(Answer::Nothing);
    assert_eq!(
        vec![answered(2, done()), answered(3, done())],
        events(&mut p)
    );
    assert_eq!(
        vec![resize_pane(1, 2, 0.75), resize_pane(1, 2, 0.25)],
        requests(p, theirs)[1..]
    );
}

#[test]
fn a_resize_of_a_block_rex_placed_beside_another_resizes_the_split_it_made() {
    let (mut p, mut theirs) = rex();
    // as a tab page area's panes are placed: (3 | 1) | 2
    for (n, terminal) in [(2, 2), (3, 1)] {
        p.ask(
            AskId(n),
            Ask::PlaceBeside {
                terminal: TerminalId::from(block_id(terminal).as_str()),
                origin: TerminalId::from(block_id(3).as_str()),
                dir: Direction::Right,
                size: 20,
                ratio: 0.5,
            },
        );
        reply(&mut p, &mut theirs, n, json!({}));
    }
    tiled(
        &mut p,
        &mut theirs,
        4,
        split(split(leaf(3), leaf(1)), leaf(2)),
    );
    // 2 and 3 aren't side by side, but the split between them is the one
    // `place_beside` made
    p.ask(AskId(5), resize_of(2, 3, 0.25));
    reply(&mut p, &mut theirs, 5, json!({}));
    let asked = requests(p, theirs);
    assert_eq!(resize_pane(3, 2, 0.75), asked[asked.len() - 1]);
}
