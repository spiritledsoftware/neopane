//! Opening and closing panes: `open_beside` splits the origin's pane with
//! `split-window -d`, leaving the active pane alone, and runs the attach
//! command in the new one, which tmux `execvp`s, as it is two words or
//! more; `close` kills a pane, done if it is already gone.

use std::ffi::OsString;

use super::is_pane_id;
use super::server::Server;
use crate::providers::builtin::{Direction, Given};

/// The new pane's id, or why there's none.
pub(super) fn open_beside(given: &Given) -> Result<String, String> {
    let server = Server::of(given)?;
    let origin = pane_id(given, "origin")?;
    let words = attach_words(given)?;
    let mut args: Vec<OsString> = vec!["split-window".into(), "-d".into()];
    let (axis, before) = match given.direction()? {
        Direction::Left => ("-h", true),
        Direction::Right => ("-h", false),
        Direction::Up => ("-v", true),
        Direction::Down => ("-v", false),
    };
    args.push(axis.into());
    if before {
        args.push("-b".into());
    }
    if given.var("size").is_some_and(|s| !s.is_empty()) {
        let size = given.cells("size")?;
        args.extend(["-l".into(), size.to_string().into()]);
    }
    args.extend(["-t".into(), origin.into()]);
    args.extend(["-P".into(), "-F".into(), "#{pane_id}".into()]);
    args.extend(words);
    printed_pane(&server.run(&args)?, "split-window")
}

/// The attach command's words, from `ATTACH`, for tmux to `execvp`: two
/// or more, or tmux would run it with a shell.
pub(super) fn attach_words(given: &Given) -> Result<Vec<OsString>, String> {
    let words = given.attach_words()?;
    if words.len() < 2 {
        return Err("the attach command is under two words".into());
    }
    Ok(words)
}

/// The pane id `-P -F '#{pane_id}'` had `command` print, `out`, or why
/// it isn't one.
pub(super) fn printed_pane(out: &[u8], command: &str) -> Result<String, String> {
    let id = String::from_utf8_lossy(out);
    let id = id.lines().next().unwrap_or_default().trim();
    if !is_pane_id(id.as_bytes()) {
        return Err(format!("{command} printed {id:?}, not a pane id"));
    }
    Ok(id.to_string())
}

/// Kills the pane, or says why it's still there.
pub(super) fn close(given: &Given) -> Result<(), String> {
    let server = Server::of(given)?;
    let pane = pane_id(given, "terminal")?;
    let Err(why) = server.run(&["kill-pane", "-t", &pane]) else {
        return Ok(());
    };
    // gone already, or its server with it
    match server.run(&["list-panes", "-a", "-F", "#{pane_id}"]) {
        Ok(out) if out.split(|&b| b == b'\n').any(|l| l == pane.as_bytes()) => Err(why),
        _ => Ok(()),
    }
}

/// Input `name`, a pane id `%N`, or why not: anything else could name a
/// session or window to tmux.
pub(super) fn pane_id(given: &Given, name: &str) -> Result<String, String> {
    let id = given.var(name).unwrap_or_default();
    if !is_pane_id(&id) {
        return Err(format!(
            "{} {:?} isn't a tmux pane id",
            name.to_ascii_uppercase(),
            String::from_utf8_lossy(&id)
        ));
    }
    Ok(String::from_utf8_lossy(&id).into_owned())
}
