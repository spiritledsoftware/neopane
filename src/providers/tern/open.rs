//! `open_beside` and `open_tab_page` for Tern (ADR 0022).
//!
//! Both preflight `ORIGIN` via `Inspect`, send `Request::Spawn` with the
//! direct UTF-8 attach argv (`keep_open: false`), fence with `Inspect` to
//! catch any id-less `Reply::Failed`, commit the new pane into `Structure`
//! via optimistic-concurrency `SwapLayout` (omitting `reveal` and keeping
//! focus unchanged), and `Kill` the spawned pane on failure.

use std::time::Duration;

use super::daemon::Daemon;
use super::proto::Spawn;
use super::structure::{
    Dir, MAX_DEPTH, PaneKind, find_pane, is_indivisible, node_depth, open_tab_after, pane_cwd,
    parse_structure, split_beside,
};
use super::{Failure, cleanup_kill, parse_pane_id, swap_cas};
use crate::providers::builtin::Given;

/// Budget for `open_beside` and `open_tab_page`, of their 5 s timeout,
/// leaving room for rollback cleanup.
const OPEN_TIME: Duration = Duration::from_millis(4000);

/// `open_beside`: spawns a pane running `ATTACH` beside `ORIGIN` in
/// `DIRECTION` with `RATIO`, clearing `tab.zoomed` and preserving focus.
pub(super) fn open_beside(given: &Given) -> Result<String, Failure> {
    let origin = parse_pane_id(&given.text("origin")?)?;
    let dir = Dir::parse(&given.text("direction")?)?;
    let ratio = given.ratio()?.unwrap_or(0.5);
    let attach = given.attach_strings("Tern")?;
    let (cols, rows) = spawn_size(given);

    let mut daemon = Daemon::of(given, OPEN_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }

    // Preflight origin before spawning so bad origins don't leak a PTY.
    let initial = daemon.inspect()?;
    let structure = parse_structure(initial.layout.as_deref())?;
    preflight_split(&structure, origin)?;
    let cwd = resolve_cwd(&structure, origin);

    let new_pane = daemon.alloc_id()?;
    let new_split = daemon.alloc_id()?;
    spawn_and_fence(&mut daemon, new_pane, &cwd, &attach, cols, rows)?;

    let commit = swap_cas(&mut daemon, |s| {
        split_beside(s, origin, new_pane, new_split, dir, ratio, &cwd)
    });
    if let Err(why) = commit {
        if let Err(kill_why) = cleanup_kill(&daemon, new_pane) {
            return Err(Failure::Failed(format!("{why}; cleanup kill: {kill_why}")));
        }
        return Err(Failure::Failed(why));
    }
    Ok(new_pane.to_string())
}

/// `open_tab_page`: spawns a pane running `ATTACH` in a new Tern tab right
/// after `ORIGIN`'s tab in `ORIGIN`'s space, keeping `active`, `space`,
/// and zoom unchanged.
pub(super) fn open_tab_page(given: &Given) -> Result<String, Failure> {
    let origin = parse_pane_id(&given.text("origin")?)?;
    let attach = given.attach_strings("Tern")?;
    let (cols, rows) = spawn_size(given);

    let mut daemon = Daemon::of(given, OPEN_TIME)?;
    if let Some(why) = daemon.below_floor() {
        return Err(Failure::Unsupported(why));
    }

    let initial = daemon.inspect()?;
    let structure = parse_structure(initial.layout.as_deref())?;
    if find_pane(&structure, origin).is_none() {
        return Err(Failure::Failed(format!(
            "Tern pane {origin} isn't in any Tern tab"
        )));
    }
    let cwd = resolve_cwd(&structure, origin);

    let new_pane = daemon.alloc_id()?;
    let new_tab = daemon.alloc_id()?;
    spawn_and_fence(&mut daemon, new_pane, &cwd, &attach, cols, rows)?;

    let commit = swap_cas(&mut daemon, |s| {
        open_tab_after(s, origin, new_tab, new_pane, &cwd)
    });
    if let Err(why) = commit {
        if let Err(kill_why) = cleanup_kill(&daemon, new_pane) {
            return Err(Failure::Failed(format!("{why}; cleanup kill: {kill_why}")));
        }
        return Err(Failure::Failed(why));
    }
    Ok(new_pane.to_string())
}

fn preflight_split(structure: &serde_json::Value, origin: u64) -> Result<(), String> {
    if is_indivisible(structure, origin) {
        return Err(format!("Tern pane {origin} is indivisible"));
    }
    let Some((tab_idx, PaneKind::Leaf)) = find_pane(structure, origin) else {
        return Err(format!(
            "Tern pane {origin} isn't a tiled pane in any Tern tab"
        ));
    };
    let depth = node_depth(&structure["tabs"][tab_idx]["root"], origin)
        .ok_or_else(|| format!("Tern pane {origin} isn't in its tab's split tree"))?;
    if depth + 1 > MAX_DEPTH {
        return Err(format!(
            "splitting Tern pane {origin} would exceed depth {MAX_DEPTH}"
        ));
    }
    Ok(())
}

fn spawn_size(given: &Given) -> (u32, u32) {
    let cols = given.cells("cols").ok().unwrap_or(80).max(2);
    let rows = given.cells("rows").ok().unwrap_or(24).max(1);
    (cols, rows)
}

fn resolve_cwd(structure: &serde_json::Value, origin: u64) -> String {
    if let Some(cwd) = pane_cwd(structure, origin) {
        return cwd.to_string();
    }
    std::env::current_dir()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_default()
}

/// Sends `Request::Spawn` and follows with an `Inspect` fence to catch any
/// id-less `Reply::Failed` for `pane`.
fn spawn_and_fence(
    daemon: &mut Daemon,
    pane: u64,
    cwd: &str,
    attach: &[String],
    cols: u32,
    rows: u32,
) -> Result<(), String> {
    let (program, args) = attach
        .split_first()
        .ok_or("attach command has no program")?;
    daemon.spawn(&Spawn {
        pane,
        cwd,
        program,
        args,
        cols,
        rows,
        keep_open: false,
    })?;
    let _ = daemon.inspect()?;
    if let Some(err) = daemon.take_failed(pane) {
        return Err(format!("Tern couldn't spawn pane {pane}: {err}"));
    }
    Ok(())
}
