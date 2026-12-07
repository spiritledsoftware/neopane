//! Float groups with no float group pane, drawn in a window pane, and the
//! screen shrunk to fit one (ADR 0010).

use super::*;

/// Pane 50 (window 1000, terminal t1), current, and pane 51 (window 1001,
/// t2), side by side in one live layout area: 60 x 40 each, on a screen of
/// 120 x 40. `provider` is the pane provider, if any.
fn two_panes(provider: Option<FakeProvider>) -> Fixture {
    let mut fx = with_provider(provider.map(|f| Box::new(f) as Box<dyn PaneProvider>));
    let d = &mut fx.d;
    d.nvim.ready = true;
    d.grids.grids.insert(1, Grid::default());
    d.grids.get_mut(1).unwrap().resize(120, 40);
    d.nvim.editor_size = [120, 40];
    for (id, win, grid, x, t) in [(50, 1000, 2, 0.0, "t1"), (51, 1001, 3, 0.5, "t2")] {
        draw_external(d, grid, win, 60, 39);
        let mut p = Pane::from_neovim_window(id, win);
        p.terminal_surface = Some(Surface::for_test(60, 40));
        p.terminal = Some(TerminalId::from(t));
        p.area = Area::Live {
            id: "w".into(),
            rect: [x, 0.0, 0.5, 1.0],
            floating: false,
            inset: [0; 4],
        };
        d.panes.add(p);
    }
    d.nvim.current_win = 1000;
    fx
}

/// Sets float `win` on grid `grid` to `w` x `h` at `at` on the screen, as
/// Neovim draws it.
fn put_float(d: &mut Daemon, grid: u32, win: i64, at: [i32; 2], w: u32, h: u32) {
    d.grids.grids.entry(grid).or_default().resize(w, h);
    d.grids.wins.insert(
        grid,
        Win {
            win,
            kind: WinKind::Float,
            float: Float {
                screen: Some(at),
                zindex: 50 + grid,
                ..Float::default()
            },
        },
    );
}

/// Float `win`, as `put_float`, entered and made current.
fn enter_float(d: &mut Daemon, grid: u32, win: i64, at: [i32; 2], w: u32, h: u32) {
    put_float(d, grid, win, at, w, h);
    d.on_entered_float(win).unwrap();
    d.on_current_float(win).unwrap();
}

/// The floats pane `id` drew last, by grid, row and column.
fn drawn(d: &Daemon, id: u32) -> Vec<(u32, i32, i32)> {
    let s = d
        .panes
        .by_id(id)
        .unwrap()
        .terminal_surface
        .as_ref()
        .unwrap();
    s.view
        .drawn_floats()
        .iter()
        .map(|r| (r.grid, r.row, r.col))
        .collect()
}

/// How many `open_float`s were asked.
fn open_floats(d: &mut Daemon) -> usize {
    fake(d)
        .asked()
        .iter()
        .filter(|a| matches!(a, Ask::OpenFloat { .. }))
        .count()
}

/// A pane provider that can open and close, but not `open_float`.
fn no_open_float() -> Option<FakeProvider> {
    Some(FakeProvider::with(&[
        Capability::OpenBeside,
        Capability::OpenTabPage,
        Capability::Close,
    ]))
}

#[test]
fn without_open_float_a_picker_is_drawn_in_the_pane_it_was_last_current_in_cut() {
    let Fixture {
        mut d,
        nvim_end: _nvim,
    } = two_panes(no_open_float());
    // over the right pane's part of the screen, current from the left: too
    // wide for it, so the screen shrinks while it's current
    enter_float(&mut d, 10, 2000, [5, 40], 80, 10);
    assert_eq!(Shrink::Shrunk(2000), d.nvim.shrink);

    // the user goes to the other pane: the screen grows back, the picker
    // stays, moved in and cut at the pane's 60 columns
    d.on_current(1001).unwrap();
    assert_eq!([120, 40], d.nvim.editor_size);
    d.draw().unwrap();
    assert_eq!(vec![(10, 5, 0)], drawn(&d, 50));
    assert_eq!(80, d.grids.get(10).unwrap().width);
    assert_eq!(
        60,
        d.panes
            .by_id(50)
            .unwrap()
            .terminal_surface
            .as_ref()
            .unwrap()
            .view
            .cols
    );
    assert!(drawn(&d, 51).is_empty());

    // one of its floats becomes current from there: it moves, the screen
    // shrinking to that pane
    d.on_current_float(2000).unwrap();
    assert_eq!([60, 40], d.nvim.editor_size);
    d.grids.get_mut(1).unwrap().resize(60, 40);
    put_float(&mut d, 10, 2000, [5, 5], 50, 10);
    d.draw().unwrap();
    assert!(drawn(&d, 50).is_empty());
    assert_eq!(vec![(10, 5, 5)], drawn(&d, 51));
    assert_eq!(0, open_floats(&mut d));
    assert!(d.panes.list.iter().all(|p| p.layer.is_none()));
}
