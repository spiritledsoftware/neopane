//! `open_beside` and `open_tab_page` for Tern (ADR 0022).
//!
//! Both preflight `ORIGIN` via `Inspect`, send `Request::Spawn` with the
//! direct UTF-8 attach argv (`keep_open: false`), fence with `Inspect` to
//! catch any id-less `Reply::Failed`, commit the new pane into `Structure`
//! via optimistic-concurrency `SwapLayout` (reusing the fence `Inspect`,
//! omitting `reveal`, and keeping focus unchanged), and `Kill` the spawned
//! pane on any post-spawn failure (including a fence error or timeout).

use std::time::Duration;

use serde_json::Value;

use super::daemon::Daemon;
use super::proto::Spawn;
use super::structure::{
    Dir, SplitPlacement, check_splittable, find_pane, open_tab_after, pane_cwd, parse_structure,
    split_beside,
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

    let mut daemon = Daemon::ready(given, OPEN_TIME)?;

    // Preflight origin before spawning so bad origins don't leak a PTY.
    let initial = daemon.inspect()?;
    let structure = parse_structure(initial.layout.as_deref())?;
    check_splittable(&structure, origin)?;
    let cwd = resolve_cwd(&structure, origin);

    let new_pane = daemon.alloc_id()?;
    let new_split = daemon.alloc_id()?;
    let place = SplitPlacement {
        origin,
        pane: new_pane,
        split_id: new_split,
        dir,
        ratio,
    };
    spawn_and_commit(&mut daemon, new_pane, &cwd, &attach, cols, rows, |s| {
        split_beside(s, &place, &cwd)
    })?;
    Ok(new_pane.to_string())
}

/// `open_tab_page`: spawns a pane running `ATTACH` in a new Tern tab right
/// after `ORIGIN`'s tab in `ORIGIN`'s Tern space, keeping `active`,
/// `space`, and zoom unchanged.
pub(super) fn open_tab_page(given: &Given) -> Result<String, Failure> {
    let origin = parse_pane_id(&given.text("origin")?)?;
    let attach = given.attach_strings("Tern")?;
    let (cols, rows) = spawn_size(given);

    let mut daemon = Daemon::ready(given, OPEN_TIME)?;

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
    spawn_and_commit(&mut daemon, new_pane, &cwd, &attach, cols, rows, |s| {
        open_tab_after(s, origin, new_tab, new_pane, &cwd)
    })?;
    Ok(new_pane.to_string())
}

fn spawn_size(given: &Given) -> (u32, u32) {
    let cols = given.cells("cols").ok().unwrap_or(80).max(2);
    let rows = given.cells("rows").ok().unwrap_or(24).max(1);
    (cols, rows)
}

fn resolve_cwd(structure: &Value, origin: u64) -> String {
    if let Some(cwd) = pane_cwd(structure, origin) {
        return cwd.to_string();
    }
    std::env::current_dir()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_default()
}

/// Sends `Request::Spawn`, fences with `Inspect` (catching any id-less
/// `Reply::Failed`), commits `edit` via CAS `SwapLayout` starting from the
/// fence `Inspect`, and rolls back with `cleanup_kill` on any post-spawn
/// failure.
fn spawn_and_commit(
    daemon: &mut Daemon,
    pane: u64,
    cwd: &str,
    attach: &[String],
    cols: u32,
    rows: u32,
    mut edit: impl FnMut(&mut Value) -> Result<(), String>,
) -> Result<(), Failure> {
    let (program, args) = attach
        .split_first()
        .ok_or_else(|| Failure::Failed("attach command has no program".into()))?;
    daemon.spawn(&Spawn {
        pane,
        cwd,
        program,
        args,
        cols,
        rows,
        keep_open: false,
    })?;

    let commit = (|| -> Result<(), String> {
        let fence = daemon.inspect()?;
        if let Some(err) = daemon.take_failed(pane) {
            return Err(format!("Tern couldn't spawn pane {pane}: {err}"));
        }
        swap_cas(daemon, Some(fence), |structure, _| {
            edit(structure)?;
            Ok(true)
        })
    })();

    if let Err(why) = commit {
        if let Err(kill_why) = cleanup_kill(daemon, pane) {
            return Err(Failure::Failed(format!("{why}; cleanup kill: {kill_why}")));
        }
        return Err(Failure::Failed(why));
    }
    Ok(())
}
