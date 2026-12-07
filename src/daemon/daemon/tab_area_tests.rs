//! A tab page gets its tab page area when it first becomes current (ADR
//! 0012, SPI-657), with a real Neovim and a fake pane provider: the tab pages
//! Neovim started with, later windows of a tab page, pairs, and `<C-w>T`.
//!
//! Nothing asked is shown by a later act whose ask is waited for: the asks
//! before it are all there are.

use super::self_attach_tests::Rig;
use super::*;
use crate::daemon::provider::fake::FakeProvider;

/// `-p` with the first `n` files of test `tag`, `alpha`, `bravo` and
/// `charlie`, and `fake` the pane provider; once Neovim is set up and the
/// first window shows. The window on each file. None when Neovim isn't
/// installed.
pub(super) fn tabs(tag: &str, n: usize, fake: FakeProvider) -> Option<(Rig, Vec<i64>)> {
    let (mut rig, files) = Rig::tabs(tag, n, Some(Box::new(fake)))?;
    rig.pump(|r| r.d.nvim.ready);
    rig.win_of(1);
    let wins = rig.wins_on(&files);
    Some((rig, wins))
}

/// Runs Lua `code` in Neovim and waits until it has run, failing on an
/// error in it.
pub(super) fn lua(rig: &mut Rig, code: &str) {
    rig.ints(&format!("{code}\nreturn {{}}"));
}

pub(super) fn asked(rig: &Rig) -> Vec<Ask> {
    rig.d.provider.as_ref().unwrap().fake_ref().asked()
}

/// The capabilities asked, in order.
pub(super) fn capabilities(rig: &Rig) -> Vec<&'static str> {
    asked(rig).iter().map(|a| a.capability().name()).collect()
}

/// Pumps until `n` asks were asked.
pub(super) fn until_asked(rig: &mut Rig, n: usize) {
    rig.pump(|r| r.d.provider.as_ref().unwrap().fake_ref().asks.len() >= n);
}

/// Answers the last open asked with terminal `t`.
fn answer_last(rig: &mut Rig, t: &str) {
    let f = rig.d.provider.as_mut().unwrap().fake();
    let (id, _) = f
        .asks
        .iter()
        .rev()
        .find(|(_, a)| !matches!(a, Ask::Close { .. }))
        .expect("an open");
    f.opened(*id, t);
    rig.d.drain_provider().unwrap();
}

/// Pumps until `win` is Neovim's current window, as the daemon was told.
fn until_current(rig: &mut Rig, win: i64) {
    rig.pump(|r| r.d.nvim.current_win == win);
}

/// The origin of open `ask`.
fn origin(ask: &Ask) -> &str {
    match ask {
        Ask::OpenBeside { origin, .. } | Ask::OpenTabPage { origin, .. } => origin.as_str(),
        a => panic!("not an open: {a:?}"),
    }
}

#[test]
fn only_the_current_tab_pages_windows_open_at_start_and_gt_asks_open_tab_page_once() {
    let Some((mut rig, wins)) = tabs("tp-start", 3, FakeProvider::opening()) else {
        return;
    };
    lua(&mut rig, "vim.cmd('tabnext')");
    until_asked(&mut rig, 1);
    // the first ask: nothing was asked at start
    assert_eq!(vec!["open_tab_page"], capabilities(&rig));
    // from the pane current before
    assert_eq!("t0", origin(&asked(&rig)[0]));
    let p = rig.d.panes.by_win(wins[1]).expect("a pane for b's window");
    assert_ne!(0, p.tab);
    answer_last(&mut rig, "t5");

    // back, and there again: asks nothing more, as a split in the first tab
    // page, asked after, shows
    lua(&mut rig, "vim.cmd('tabprevious')");
    until_current(&mut rig, wins[0]);
    lua(&mut rig, "vim.cmd('tabnext')");
    until_current(&mut rig, wins[1]);
    lua(&mut rig, "vim.cmd('tabprevious')");
    until_current(&mut rig, wins[0]);
    lua(&mut rig, "vim.cmd('vsplit')");
    until_asked(&mut rig, 2);
    assert_eq!(vec!["open_tab_page", "open_beside"], capabilities(&rig));
    assert_eq!("t0", origin(&asked(&rig)[1]));
}
