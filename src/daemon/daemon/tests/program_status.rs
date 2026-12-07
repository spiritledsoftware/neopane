//! Program status (ADR 0021): which panes' terminals hold which terminal
//! buffers' status records.

use super::*;
use crate::daemon::pane::Held;
use crate::nvim::windows::BufWin;

/// Pane 50 (window 1000), current, and pane 51 (window 1001), each with a
/// terminal, on a screen of 120 x 40.
fn two_panes() -> Fixture {
    let mut fx = with_provider(None);
    let d = &mut fx.d;
    d.nvim.ready = true;
    d.grids.grids.insert(1, Grid::default());
    d.grids.get_mut(1).unwrap().resize(120, 40);
    d.nvim.editor_size = [120, 40];
    for (id, win, grid) in [(50, 1000, 2), (51, 1001, 3)] {
        draw_external(d, grid, win, 60, 39);
        let mut p = Pane::from_neovim_window(id, win);
        p.terminal_surface = Some(Surface::for_test(60, 40));
        d.panes.add(p);
    }
    d.nvim.current_win = 1000;
    fx
}

/// The ids of the records pane `id`'s terminal holds, each with its body.
fn held(d: &Daemon, id: u32) -> Vec<(Option<String>, String)> {
    let s = d
        .panes
        .by_id(id)
        .unwrap()
        .terminal_surface
        .as_ref()
        .unwrap();
    s.program_status_held()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn bw(buf: i64, win: i64) -> BufWin {
    BufWin { buf, win }
}

fn root(body: &str) -> (Option<String>, String) {
    (None, body.to_string())
}

fn child(id: &str, body: &str) -> (Option<String>, String) {
    (Some(id.to_string()), body.to_string())
}

#[test]
fn a_pane_holding_several_buffers_windows_shows_each_under_its_own_segment() {
    let Fixture {
        mut d,
        nvim_end: _n,
    } = two_panes();
    // pane 50 holds window 1002 too, in a tab page it isn't showing
    d.panes.by_id_mut(50).unwrap().held.push(Held {
        tab: 2,
        win: 1002,
        layout: None,
        layout_asked: Vec::new(),
    });
    d.program_status.report(7, b"state=working");
    d.program_status.report(7, b"state=idle:id=w");
    d.program_status.report(8, b"state=blocked");
    d.program_status.set_windows(vec![bw(7, 1000)]);
    d.relay_program_status();
    assert_eq!(
        vec![root("state=working"), child("w", "state=idle:id=w")],
        held(&d, 50)
    );

    // shared: the most pressing root, and every record under its buffer
    d.program_status.set_windows(vec![bw(7, 1000), bw(8, 1002)]);
    d.relay_program_status();
    let seg = |b: i64| format!("{NAME}-{b}");
    let w = format!("{}/w", seg(7));
    assert_eq!(
        vec![
            root("state=blocked"),
            child(&seg(7), &format!("state=working:id={}", seg(7))),
            child(&w, &format!("state=idle:id={w}")),
            child(&seg(8), &format!("state=blocked:id={}", seg(8))),
        ],
        held(&d, 50)
    );
    // and one again
    d.program_status.set_windows(vec![bw(8, 1002)]);
    d.relay_program_status();
    assert_eq!(vec![root("state=blocked")], held(&d, 50));
}
