//! Drawing a window in its origin pane when it gets no terminal of its own
//! (#112).

use super::*;
use crate::attach::Refusal;
use crate::daemon::pane::SelfAttach;

/// The other ends of a pane's terminal and helper socket, held open so it
/// can be drawn.
pub(super) struct Live {
    pub(super) pty: Pty,
    _helper: UnixStream,
}

/// A terminal of `cols` x `rows` handed over on a helper's socket, as an
/// attach brings it, and its other ends.
fn attached_surface(cols: u16, rows: u16) -> (Box<Surface>, Live) {
    let pty = Pty::new(cols, rows);
    let (socket, _helper) = UnixStream::pair().unwrap();
    // SAFETY: a copy of the pty's slave, for the surface to own.
    let slave = unsafe { libc::dup(pty.slave) };
    let cells = crate::daemon::surface::cells(cols, rows);
    (Surface::create(socket, slave, cells), Live { pty, _helper })
}

/// Pane `id` of window `win`, drawn, its terminal `terminal`, attached and
/// drawn into. Its id, and its terminal's other ends.
fn live_pane(fx: &mut Fixture, id: u32, win: i64, terminal: Option<&str>) -> (u32, Live) {
    draw_external(&mut fx.d, id + 2, win, 80, 23);
    let (surface, live) = attached_surface(80, 24);
    let mut p = Pane::from_neovim_window(id, win);
    p.terminal_surface = Some(surface);
    p.terminal = terminal.map(TerminalId::from);
    p.area = Area::Own;
    // attached by hand
    p.self_attached = true;
    (fx.d.panes.add(p).id, live)
}

/// Window `win` split off below window 1000, the window of pane 50 in
/// terminal t1, drawn and ready, and entered. Pane 50's id, and its ends.
fn split_off_origin(fx: &mut Fixture, win: i64) -> (u32, Live) {
    fx.d.nvim.ready = true;
    let origin = live_pane(fx, 50, 1000, Some("t1"));
    split_from(fx, win, 1000);
    origin
}

/// Window `win`, drawn, split off below `from`, and entered.
fn split_from(fx: &mut Fixture, win: i64, from: i64) {
    draw_external(&mut fx.d, win as u32 - 900, win, 80, 11);
    note_split_from(&mut fx.d, win, from, false, false);
    fx.d.nvim.current_win = win;
}

/// Window `win` is drawn in pane `origin`, below window 1000, and is the
/// window it shows.
fn assert_in_origin(d: &Daemon, origin: u32, win: i64) {
    let p = d.panes.by_win(win).unwrap();
    assert_eq!(origin, p.id);
    assert_eq!(Some(win), p.neovim_window_handle);
    let layout = p.layout.as_ref().unwrap();
    let laid = layout.lay_out([80, 23], win);
    let [above, below] = [1000, win].map(|w| laid.of(w).unwrap());
    assert!(above.row < below.row && above.col == below.col, "{laid:?}");
}

/// The open last asked fails with `outcome`.
fn open_ends(fx: &mut Fixture, outcome: Outcome) {
    let f = fake(&mut fx.d);
    f.answer(f.last_id(), outcome);
    fx.d.drain_provider().unwrap();
}

#[test]
fn a_failed_open_draws_its_window_in_its_origin_pane_and_warns() {
    let mut fx = fixture();
    let (origin, _live) = split_off_origin(&mut fx, 1002);
    fx.d.new_pane(1002).unwrap();
    let asked = fx.d.panes.by_win(1002).unwrap();
    let (asked, pane) = (asked.id, asked.attach_id.unwrap());
    assert_ne!(origin, asked);

    open_ends(&mut fx, Outcome::Failed("refused: no".into()));
    assert_in_origin(&fx.d, origin, 1002);
    assert_eq!(vec![origin], pane_ids(&fx.d));
    assert_eq!(Err(Refusal::PaneExpired), fx.d.panes.ids.check(&pane));
    assert_eq!(None, fx.d.stopped);
    let sent = sent_by(fx);
    assert_eq!(vec!["open_beside"], sent.capabilities());
    let warning = format!("{NAME}: fake: open_beside failed: refused: no");
    assert_eq!(1, sent.nvim.matches(&warning).count());
}

/// Runs `d`'s loop, as `run` does, until `done`. Panics after 20 s.
pub(super) fn pump(d: &mut Daemon, done: impl Fn(&Daemon) -> bool) {
    const PUMP_TIMER: usize = usize::MAX;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = [Event::default(); 16];
    while !done(d) {
        assert!(Instant::now() < deadline, "timed out");
        d.event_loop.add_timer(100, 50, PUMP_TIMER).unwrap();
        let n = d.event_loop.wait(&mut events).unwrap().len();
        for &e in &events[..n] {
            if e.token != PUMP_TIMER {
                d.handle(e).unwrap();
            }
        }
        assert_eq!(None, d.stopped);
        d.after_batch().unwrap();
    }
}

/// A daemon over a real Neovim started with `flags`, such as `-o3`, and
/// `provider`, its first pane attached in terminal t0 and read: the daemon,
/// the terminal's other ends, and its reader. None without Neovim.
pub(super) fn started_with(
    flags: &[&str],
    provider: Option<Box<dyn PaneProvider>>,
) -> Option<(Daemon, Live, std::thread::JoinHandle<()>)> {
    use crate::nvim::nvim::spawn_for_test_with;
    let argv = [&["nvim", "--clean", "--embed", "-n"][..], flags].concat();
    let nvim = spawn_for_test_with(&argv)?;
    let event_loop = Loop::init().unwrap();
    event_loop
        .add_read(nvim.read_fd(), Token::NvimChannel as usize)
        .unwrap();
    let mut d = Daemon::new(
        event_loop,
        NvimSession::new(nvim),
        provider,
        std::path::PathBuf::new(),
        crate::daemon::dir::Address::from_arg(Default::default()),
    );
    let (surface, live) = attached_surface(120, 40);
    // what the daemon draws, read so it never waits
    // SAFETY: a copy of the pty's master, for the reader to own.
    let master = unsafe { libc::dup(live.pty.master) };
    let reader = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        // SAFETY: `buf` is valid for its length.
        while unsafe { libc::read(master, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        // SAFETY: the reader's copy.
        unsafe { libc::close(master) };
    });
    let terminal = Some(TerminalId::from("t0"));
    d.start(&mut Some(SelfAttach {
        surface,
        terminal,
        hello: None,
    }))
    .unwrap();
    Some((d, live, reader))
}

#[test]
fn with_no_pane_provider_windows_opened_with_o_or_capital_o_are_laid_out_in_the_first_pane_as_neovim_had_them()
 {
    for (flag, across) in [("-o3", false), ("-O3", true)] {
        let Some((mut d, live, reader)) = started_with(&[flag], None) else {
            return;
        };
        pump(&mut d, |d| {
            d.nvim.ready
                && d.panes
                    .list
                    .iter()
                    .map(|p| p.windows().len())
                    .sum::<usize>()
                    == 3
        });
        assert_eq!(1, d.panes.list.len(), "{flag}");
        let p = &d.panes.list[0];
        let laid = p.layout.as_ref().unwrap().lay_out([120, 39], 1002);
        // in Neovim's order: it makes them last first, and enters the first
        let at = [1002, 1001, 1000].map(|w| laid.of(w).unwrap());
        for pair in at.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            if across {
                assert!(a.col < b.col && a.row == b.row, "{flag}: {laid:?}");
            } else {
                assert!(a.row < b.row && a.col == b.col, "{flag}: {laid:?}");
            }
        }
        drop(d);
        drop(live);
        reader.join().unwrap();
    }
}
