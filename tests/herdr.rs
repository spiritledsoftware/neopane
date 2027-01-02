//! The built-in herdr pane provider, live (ADR 0016, ADR 0017): a daemon
//! started in a pane of a private `herdr server`, with no config, gives
//! each Neovim window a herdr pane of its own. A herdr client in a pty of
//! fixed size gives the server its size, as a user's would.

use std::ops::Deref;
use std::time::Duration;

use serde_json::{Value, json};

mod support;
use support::*;

/// The variables a daemon started in `tmp` keeps its files by.
fn daemon_env(tmp: &std::path::Path) -> Vec<(String, std::ffi::OsString)> {
    vec![
        (neopane::daemon::dir::tmpdir_var(), tmp.into()),
        ("XDG_CONFIG_HOME".into(), tmp.into()),
        ("XDG_STATE_HOME".into(), tmp.into()),
    ]
}

/// A workspace of `herdr`'s, its one tab's one pane running `command`, or
/// a shell; that pane's id.
fn workspace(herdr: &HerdrServer, cwd: &std::path::Path, command: Option<&[&str]>) -> String {
    let made = herdr.call("workspace.create", json!({ "cwd": cwd, "focus": true }));
    let shell = made["root_pane"]["pane_id"].as_str().unwrap().to_string();
    let Some(command) = command else {
        return shell;
    };
    let workspace = made["workspace"]["workspace_id"].as_str().unwrap();
    let applied = herdr.call(
        "layout.apply",
        json!({
            "workspace_id": workspace,
            "focus": true,
            "root": { "type": "pane", "command": command },
        }),
    );
    // its tab goes with it
    herdr.call("pane.close", json!({ "pane_id": shell }));
    applied["layout"]["root"]["pane_id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The layout of the tab pane `pane` is in.
fn tab_of(herdr: &HerdrServer, pane: &str) -> Value {
    herdr.call("pane.layout", json!({ "pane_id": pane }))["layout"].clone()
}

/// Whether herdr pane `pane` shows `text` on its screen now.
fn shows(herdr: &HerdrServer, pane: &str, text: &str) -> bool {
    let read = herdr.call("pane.read", json!({ "pane_id": pane, "source": "visible" }));
    read["read"]["text"]
        .as_str()
        .is_some_and(|t| t.contains(text))
}

/// Panes, each its id and the pty size its rect gives, rows and columns.
type Framed = Vec<(String, (u16, u16))>;

/// Each pane of `layout`, left to right then top to bottom: its id, and
/// the pty size its rect gives an alternate-screen program, rows and
/// columns, in a tab with a split.
fn framed(layout: &Value) -> Framed {
    let cells = |p: &Value, k: &str| p["rect"][k].as_u64().unwrap();
    let mut panes = layout["panes"].as_array().unwrap().clone();
    panes.sort_by_key(|p| (cells(p, "x"), cells(p, "y")));
    panes
        .iter()
        .map(|p| {
            let rows = (cells(p, "height") - 2) as u16;
            let cols = (cells(p, "width") - 2) as u16;
            (p["pane_id"].as_str().unwrap().to_string(), (rows, cols))
        })
        .collect()
}

#[test]
fn in_a_herdr_pane_a_split_opens_a_herdr_pane_beside_it_at_its_size_and_close_removes_it() {
    let Some(mut live) = Live::start("hd-live") else {
        return;
    };
    let panes = || {
        tab_of(&live.herdr, &live.origin)["panes"]
            .as_array()
            .map_or(0, Vec::len)
    };
    assert_eq!(panes(), 1);
    let tabs = || {
        live.herdr.call("tab.list", json!({}))["tabs"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(tabs(), 1);

    // :vsplit opens a pane on its left, a swap away; :belowright split
    // one below, none: each running the attach, in its tab, both at their
    // sizes, and :close removes it
    for (split, new_at) in [("vsplit", 0), ("belowright split", 1)] {
        // the daemon asks for half its origin, along the split, as a share
        let (rows, cols) = live
            .herdr
            .pty_size(&live.origin)
            .expect("the origin's size");
        let (along, axis, extent) = match new_at {
            0 => (cols, "x", "width"),
            _ => (rows, "y", "height"),
        };
        let asked = f64::from(along / 2) / f64::from(along);
        remote_expr(&live.ending.sock, &format!("execute('{split}')"))
            .unwrap_or_else(|| panic!("{split}: no answer from Neovim: {}", live.log()));
        assert_eq!(until(|n| *n == 2, panes), 2, "{split}: {}", live.log());
        // moved beside the origin before it is swapped to its left: wait
        // for the origin to be where it ends up
        let placed = |l: &Value| framed(l).get(1 - new_at).map(|p| &p.0) == Some(&live.origin);
        let layout = until(placed, || tab_of(&live.herdr, &live.origin));
        let share = share_of(&layout, new_at, axis, extent);
        assert!(
            (share - asked).abs() <= cell(&layout, extent),
            "{split}: a share of {share}, asked {asked}: {layout}"
        );
        let sizes = framed(&layout);
        assert_eq!(sizes[1 - new_at].0, live.origin, "{split}: {layout}");
        let new = sizes[new_at].0.clone();
        let info = live
            .herdr
            .call("pane.process_info", json!({ "pane_id": new }));
        let argv = info["process_info"]["foreground_processes"][0]["argv"].to_string();
        assert!(argv.contains("\"attach\""), "{new} runs {argv}");
        let s = until(|s: &Value| s["panes"] == 2, || live.status());
        assert_eq!(
            s["panes"],
            2,
            "{split}: its attach never came: {}",
            live.log()
        );
        // no tab left behind
        assert_eq!(tabs(), 1);
        // both ptys at their panes' sizes: the tab was laid out again
        for (pane, want) in sizes {
            let got = until(|got| *got == Some(want), || live.herdr.pty_size(&pane));
            let alive = live.client.alive();
            assert_eq!(
                got,
                Some(want),
                "{split}: {pane} in {layout} (client alive: {alive}): {}",
                live.log()
            );
        }
        remote_expr(&live.ending.sock, "execute('close')")
            .unwrap_or_else(|| panic!("{split}: no answer from Neovim to :close: {}", live.log()));
        assert_eq!(until(|n| *n == 1, panes), 1, "{split}: {}", live.log());
        let s = until(|s: &Value| s["panes"] == 1, || live.status());
        assert_eq!(s["panes"], 1, "{split}: {}", live.log());
    }
}

/// The share of `layout`'s area along `axis` (`x` or `y`, `extent` being
/// `width` or `height`) that its pane at index `at` takes, panes in order
/// along that axis.
fn share_of(layout: &Value, at: usize, axis: &str, extent: &str) -> f64 {
    let mut panes = layout["panes"].as_array().unwrap().clone();
    panes.sort_by_key(|p| p["rect"][axis].as_u64().unwrap());
    let cells = panes[at]["rect"][extent].as_f64().unwrap();
    cells / layout["area"][extent].as_f64().unwrap()
}

/// One cell of `layout`'s area along `extent`, as a share.
fn cell(layout: &Value, extent: &str) -> f64 {
    1.0 / layout["area"][extent].as_f64().unwrap()
}

/// A daemon in a pane of a private herdr server, with no config, and a
/// user's client attached, 100x30: everything ends as it drops, the
/// server before its directory goes.
struct Live {
    base: support::LiveBase,
    client: PtyClient,
    herdr: HerdrServer,
    /// The daemon's own pane.
    origin: String,
}

impl Deref for Live {
    type Target = support::LiveBase;

    fn deref(&self) -> &support::LiveBase {
        &self.base
    }
}

impl Live {
    /// None without `nvim` or `herdr`.
    fn start(test: &str) -> Option<Live> {
        if !have_nvim() || !have_herdr() {
            return None;
        }
        let tmp = scratch(test);
        let exe = exe();
        let env = daemon_env(&tmp);
        let env: Vec<(&str, &std::ffi::OsStr)> = env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_os_str()))
            .collect();
        let herdr = HerdrServer::start(&tmp, &env);
        let origin = workspace(
            &herdr,
            &tmp,
            Some(&[exe.to_str().unwrap(), "--name", "work"]),
        );
        let client = herdr.attach(100, 30);
        let area = || tab_of(&herdr, &origin)["area"].clone();
        let sized = until(|a: &Value| a["width"] != 120, area);
        assert_ne!(sized["width"], 120, "the client never gave its size");
        let sock = base_of(&tmp).join("work/nvim.sock");
        let live = Live {
            base: support::LiveBase::new(sock, tmp),
            client,
            herdr,
            origin,
        };
        let answered = until_expr(&live.ending.sock, "1", |_| true);
        assert!(
            answered.is_some(),
            "work's Neovim never answered: {}",
            live.log()
        );
        let s = until(|s: &Value| s["provider"] == "herdr", || live.status());
        assert_eq!(s["provider"], "herdr", "{}", live.log());
        Some(live)
    }

    /// Neovim's current window.
    fn win(&self) -> String {
        remote_expr(&self.ending.sock, "win_getid()").unwrap()
    }

    /// Waits for Neovim's current window to be `win`; what it last was.
    fn until_win(&self, win: &str) -> Option<String> {
        until_expr(&self.ending.sock, "win_getid()", |w| w == win)
    }

    /// The herdr server's focused pane.
    fn focused(&self) -> String {
        let snapshot = self.herdr.call("session.snapshot", json!({}));
        snapshot["snapshot"]["focused_pane_id"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    /// Waits for `pane` to be herdr's focus; what it last was.
    fn until_focused(&self, pane: &str) -> String {
        until(|f: &String| f == pane, || self.focused())
    }

    /// Waits for Neovim's tab page `n` and herdr's focus on `pane`, then
    /// runs a roundtrip barrier across the daemon, herdr, and Neovim so
    /// any reports after the focus act have come back: a report read
    /// before the act landed mustn't send either back.
    fn stays_on(&self, n: u32, pane: &str) {
        let want = (n.to_string(), pane.to_string());
        let now = || (self.tab(), self.focused());
        self.base.stays_on(want, now, || {
            let _ = self.status();
            let _ = tab_of(&self.herdr, pane);
        });
    }

    /// `:vsplit`, once its pane has attached, been placed, sized, and
    /// focused, and Neovim's new window has resized to match: the new
    /// window's pane, left of the origin, which herdr's own keys then
    /// move from.
    fn vsplit(&self) -> String {
        self.ex("vsplit");
        let s = until(|s: &Value| s["panes"] == 2, || self.status());
        assert_eq!(s["panes"], 2, "its attach never came: {}", self.log());
        // it may attach before it is moved beside the origin, then
        // swapped to its left
        let tab = || tab_of(&self.herdr, &self.origin);
        let placed = |l: &Value| {
            let sizes = framed(l);
            sizes.len() == 2 && sizes[1].0 == self.origin
        };
        let layout = until(placed, tab);
        let sizes = framed(&layout);
        assert_eq!(sizes.len(), 2, "{layout}");
        assert_eq!(sizes[1].0, self.origin, "{layout}");
        let left = sizes[0].0.clone();
        assert_eq!(self.until_focused(&left), left, "{}", self.log());
        for (pane, want) in &sizes {
            let got = until(|got| *got == Some(*want), || self.herdr.pty_size(pane));
            assert_eq!(got, Some(*want), "{pane} in {layout}: {}", self.log());
        }
        let want_width = sizes[0].1.1.to_string();
        let width = until_expr(&self.ending.sock, "winwidth(0)", |w| w == want_width);
        assert_eq!(
            width.as_deref(),
            Some(want_width.as_str()),
            "{}",
            self.log()
        );
        let _ = self.status();
        left
    }

    /// Presses herdr's prefix, then `key`, in the user's client.
    fn herdr_keys(&mut self, key: &[u8]) {
        use std::io::Write;
        self.client.keys.write_all(b"\x02").unwrap();
        std::thread::sleep(Duration::from_millis(100));
        self.client.keys.write_all(key).unwrap();
    }
}

impl Drop for Live {
    /// Quits Neovim and stops the server, waiting for each to go, before
    /// their directory does: Neovim writes its shada as it quits, and
    /// after a live handoff the server is a process the test didn't start,
    /// which writes its session as it stops.
    fn drop(&mut self) {
        let sock = &self.ending.sock;
        let _ = remote_expr(sock, "execute('qa!')");
        let left = until(|there: &bool| !there, || sock.exists());
        if left {
            eprintln!("Neovim at {} didn't quit", sock.display());
        }
        let _ = self.herdr.try_call("server.stop", json!({}));
        let left = until(|there: &bool| !there, || self.herdr.socket.exists());
        if left {
            eprintln!("herdr at {} didn't stop", self.herdr.socket.display());
        }
    }
}

/// With herdr's own keys, focus moves from pane to pane, and Neovim's
/// current window with it, through `events`.
#[test]
fn focusing_a_pane_with_herdrs_keys_moves_neovims_current_window() {
    let Some(mut live) = Live::start("hd-keys") else {
        return;
    };
    let first = live.win();
    let left = live.vsplit();
    let second = live.win();
    assert_ne!(first, second);
    let origin = live.origin.clone();
    for (key, pane, win) in [
        (b"l", &origin, &first),
        (b"h", &left, &second),
        (b"l", &origin, &first),
    ] {
        live.herdr_keys(key);
        assert_eq!(live.until_focused(pane), *pane, "{}", live.log());
        let now = live.until_win(win);
        assert_eq!(now.as_deref(), Some(win.as_str()), "{pane}: {}", live.log());
    }
}

#[test]
fn ctrl_w_l_moves_herdr_focus_right_and_not_past_the_edge() {
    let Some(live) = Live::start("hd-cw") else {
        return;
    };
    let first = live.win();
    let left = live.vsplit();
    live.normal("\\<C-w>h");
    assert_eq!(live.until_focused(&left), left, "{}", live.log());
    live.normal("\\<C-w>l");
    assert_eq!(
        live.until_focused(&live.origin),
        live.origin,
        "{}",
        live.log()
    );
    // Neovim's current window follows: the first, right of the new one
    assert_eq!(
        live.until_win(&first),
        Some(first.clone()),
        "{}",
        live.log()
    );
    // at the right edge it goes nowhere, not round to the left
    live.normal("\\<C-w>l");
    let _ = live.status();
    let _ = tab_of(&live.herdr, &live.origin);
    assert_eq!(live.focused(), live.origin, "{}", live.log());
    assert_eq!(live.win(), first);
}

#[test]
fn tabnew_opens_a_herdr_tab_and_gt_focuses_it() {
    let Some(live) = Live::start("hd-tab") else {
        return;
    };
    let tabs = || {
        live.herdr.call("tab.list", json!({}))["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["tab_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let origin_tab = tab_of(&live.herdr, &live.origin)["tab_id"].clone();
    live.ex("tabnew");
    let now = until(|t: &Vec<String>| t.len() == 2, tabs);
    assert_eq!(now.len(), 2, "no herdr tab opened: {}", live.log());
    let tab = now.iter().find(|t| **t != origin_tab).unwrap().clone();
    let s = until(|s: &Value| s["panes"] == 2, || live.status());
    assert_eq!(s["panes"], 2, "its attach never came: {}", live.log());
    let snapshot = live.herdr.call("session.snapshot", json!({}));
    let pane = snapshot["snapshot"]["panes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["tab_id"] == tab.as_str())
        .unwrap()["pane_id"]
        .as_str()
        .unwrap()
        .to_string();
    let info = live
        .herdr
        .call("pane.process_info", json!({ "pane_id": pane }));
    let argv = info["process_info"]["foreground_processes"][0]["argv"].to_string();
    assert!(argv.contains("\"attach\""), "{pane} runs {argv}");
    // :tabnew focuses its tab, and stays there
    live.stays_on(2, &pane);
    live.ex("tabnext 1");
    live.stays_on(1, &live.origin);
    live.normal("gt");
    live.stays_on(2, &pane);
    // :tabclose closes its tab
    live.ex("tabclose");
    let now = until(|t: &Vec<String>| t.len() == 1, tabs);
    assert_eq!(now.len(), 1, "{}", live.log());
}

impl Live {
    /// The herdr panes of `pane`'s tab, left to right, as `framed` has
    /// them; whether each pty is at its rect's size less its frame, and
    /// each window of `wins`, in tab page `tab`, as wide as its pane's
    /// pty; and what was seen, to show.
    fn fitted(&self, pane: &str, tab: u32, wins: &[&str]) -> (Framed, bool, String) {
        let sizes = framed(&tab_of(&self.herdr, pane));
        let ids: Vec<&str> = sizes.iter().map(|s| s.0.as_str()).collect();
        let ptys: Vec<_> = sizes.iter().map(|s| self.herdr.pty_size(&s.0)).collect();
        let widths: Vec<String> = wins
            .iter()
            .map(|w| {
                let expr = format!("execute('{tab}tabnext') .. winwidth({w})");
                remote_expr(&self.ending.sock, &expr).unwrap_or_default()
            })
            .collect();
        let fitted = sizes.len() == wins.len()
            && sizes.iter().zip(&ptys).all(|(s, p)| Some(s.1) == *p)
            && sizes
                .iter()
                .zip(&widths)
                .all(|(s, w)| w.parse::<u16>().ok() == Some(s.1.1));
        let shown = format!("{ids:?} {sizes:?} ptys {ptys:?} windows {widths:?}");
        (sizes, fitted, shown)
    }
}

/// The line the split's window shows, so its pane is known by sight.
const SPLIT_MARK: &str = "SPLIT-MARK";

/// A tab page whose windows Neovim lays out in one flush, before they are
/// external, in another order than their panes open in: the daemon moves
/// a pane within its herdr tab (`place_beside`, out to a tab of its own
/// and back), and every pane and window comes out at its size. (`<C-w>L`
/// on a window already in its pane is undone, as a layout plugin's move
/// is: the window goes back to its pane, where it was.)
///
/// The end is waited for in one look at herdr. On the way herdr passes
/// through states with part of it: the split's pane focused in the tab
/// before it moves, on the wrong side, then out in a tab of its own; the
/// first window's pane focused a moment. A look at part of the end takes
/// one of them for it (SPI-1205). The split's pane is known by sight, its
/// window showing `SPLIT_MARK`, not by the focus: before the move, with
/// both panes as wide, the first window's pane is focused on the far side
/// a moment.
#[test]
fn a_window_neovim_moves_to_the_far_side_moves_its_herdr_pane_within_its_tab() {
    let Some(live) = Live::start("hd-move") else {
        return;
    };
    // the split made left of the first window, then moved right of it;
    // then in another tab page, made right of it, then moved left
    let mut seen = vec![live.origin.clone()];
    for (n, split, wincmd) in [(2, "vsplit", "L"), (3, "belowright vsplit", "H")] {
        let made = format!(
            "execute('tabnew') .. win_getid() .. ' ' .. execute('{split}') .. \
             win_getid() .. execute('enew | call setline(1, \"{SPLIT_MARK}\")') .. \
             execute('wincmd {wincmd}')"
        );
        let made = remote_expr(&live.ending.sock, &made).unwrap();
        let (first, split) = made.split_once(' ').unwrap();
        // the daemon's, and two a tab page
        let panes = 2 * n - 1;
        let s = until(|s: &Value| s["panes"] == panes, || live.status());
        assert_eq!(s["panes"], panes, "its attach never came: {}", live.log());
        // the split's window is current, so its pane has the focus, in a
        // new tab of two, on the side the split went to; no tab of the
        // move's own is left; and each pane and window is at its size
        let (wins, far) = match wincmd {
            "L" => ([first, split], 1),
            _ => ([split, first], 0),
        };
        let end = || {
            let focused = live.focused();
            let tabs = live.herdr.call("tab.list", json!({}))["tabs"]
                .as_array()
                .map(Vec::len);
            let (sizes, fitted, panes) = live.fitted(&focused, n, &wins);
            let ids: Vec<String> = sizes.into_iter().map(|s| s.0).collect();
            let marked: Vec<bool> = ids
                .iter()
                .map(|p| shows(&live.herdr, p, SPLIT_MARK))
                .collect();
            let ok = !seen.contains(&focused)
                && ids.get(far) == Some(&focused)
                && marked.iter().enumerate().all(|(i, &m)| m == (i == far))
                && tabs == Some(n as usize)
                && fitted;
            let shown = format!("focus {focused} tabs {tabs:?} marked {marked:?} {panes}");
            (ok, shown, ids)
        };
        let (ok, shown, ids) = until(|e: &(bool, String, _)| e.0, end);
        assert!(ok, "{shown}: {}", live.log());
        // still so: a state on the way would have moved on
        assert_eq!(live.focused(), ids[far], "{}", live.log());
        seen.extend(ids);
    }
}
