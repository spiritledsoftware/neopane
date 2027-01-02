//! `focus` and `focus_direction`, each one tmux call once it knows its
//! window.
//!
//! - `focus`: `select-window` and `select-pane` on the terminal, which
//!   move the session it is in: every client on that session. Never
//!   `switch-client`, which without `-c` moves the most recently active
//!   client, even one on another session. Selecting a pane hidden by a
//!   zoomed one unzooms its window, as tmux's own `select-pane` does.
//! - `focus_direction`: `COUNT` steps in the window the most recently
//!   active client shows, else in tmux's own current window, each a
//!   `select-pane -L/-R/-U/-D` guarded by `#{pane_at_left}` and the like,
//!   so it stops at the window's edge: tmux's own wraps around.

use super::is_window_id;
use super::panes::pane_id;
use super::server::Server;
use crate::providers::builtin::{Direction, Given};

/// Focuses the terminal, or says why not.
pub(super) fn focus(given: &Given) -> Result<(), String> {
    let server = Server::of(given)?;
    let pane = pane_id(given, "terminal")?;
    server.run(&[
        "select-window",
        "-t",
        &pane,
        ";",
        "select-pane",
        "-t",
        &pane,
    ])?;
    Ok(())
}

/// Moves focus `COUNT` panes `DIRECTION`, or says why not.
pub(super) fn focus_direction(given: &Given) -> Result<(), String> {
    let server = Server::of(given)?;
    let count = given.count()?;
    let clients = server.run(&["list-clients", "-F", "#{client_activity} #{window_id}"])?;
    let window = match latest_window(&clients) {
        Some(window) => window,
        None => server.window_of(None)?,
    };
    let direction = Direction::parse(&given.var("direction").unwrap_or_default())?;
    let args = steps(direction, count, &window);
    server.run(&args)?;
    Ok(())
}

/// The tmux command of `count` steps `direction` in window `window`, each
/// only if the active pane isn't at that edge.
fn steps(direction: Direction, count: u32, window: &str) -> Vec<String> {
    let (edge, flag) = match direction {
        Direction::Left => ("left", "-L"),
        Direction::Right => ("right", "-R"),
        Direction::Up => ("top", "-U"),
        Direction::Down => ("bottom", "-D"),
    };
    let mut args = Vec::new();
    for i in 0..count {
        if i > 0 {
            args.push(";".to_string());
        }
        args.extend([
            "if-shell".to_string(),
            "-F".into(),
            "-t".into(),
            window.into(),
            format!("#{{pane_at_{edge}}}"),
            String::new(),
            format!("select-pane -t {window} {flag}"),
        ]);
    }
    args
}

/// The window the most recently active client shows, from `list-clients
/// -F '#{client_activity} #{window_id}'`: the first of the latest.
fn latest_window(clients: &[u8]) -> Option<String> {
    latest_client_id(clients, is_window_id)
}

/// The id the most recently active client shows in `clients`, lines of
/// `#{client_activity} <id>`, for the ids `is_id` accepts: the first of the
/// latest.
pub(super) fn latest_client_id(clients: &[u8], is_id: impl Fn(&[u8]) -> bool) -> Option<String> {
    let clients = std::str::from_utf8(clients).ok()?;
    let mut latest: Option<(u64, &str)> = None;
    for line in clients.lines() {
        let Some((Ok(activity), id)) = line
            .split_once(' ')
            .map(|(a, w)| (a.parse::<u64>(), w.trim()))
        else {
            continue;
        };
        if is_id(id.as_bytes()) && latest.is_none_or(|(a, _)| activity > a) {
            latest = Some((activity, id));
        }
    }
    latest.map(|(_, id)| id.to_string())
}
