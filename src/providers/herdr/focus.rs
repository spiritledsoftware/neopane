//! `focus` and `focus_direction`. herdr has one focus per server, not per
//! client: moving it moves every client attached, as herdr's own keys do.
//!
//! - `focus`: `pane.focus` on the terminal, which goes to its tab and
//!   workspace; then, for a pane alone in its tab, the scrollbar's column
//!   given back if herdr kept it from the pty (`fit`, SPI-1207).
//! - `focus_direction`: `COUNT` steps of `pane.focus_direction`, the first
//!   from the server's focused pane, as `session.snapshot` has it, and
//!   each after from where the last landed. herdr's own stop at the tab's
//!   edge, answering `no_neighbor`: there it stops, done. Any other step
//!   that moves nothing fails, with herdr's reason.

use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use serde_json::json;

use super::client::{Herdr, UNREADABLE};
use crate::providers::builtin::Given;
use crate::providers::tty;

/// What `focus` and `focus_direction` have, of their 2 s.
const FOCUS_TIME: Duration = Duration::from_millis(1500);

/// What `fit` has, after the focus: herdr gives the column back as it
/// next lays the tab out once it has read the pane's switch to the
/// alternate screen, a few ms after the switch is written.
const FIT_TIME: Duration = Duration::from_millis(300);

/// Between a `pane.resize` that lays the tab out and the next look.
const FIT_LOOK: Duration = Duration::from_millis(10);

/// Focuses the terminal, or says why not.
pub(super) fn focus(given: &Given) -> Result<(), String> {
    focus_by(given, columns_of_process)
}

/// [`focus`], reading the columns of a process's terminal through
/// `columns_of`.
fn focus_by(given: &Given, columns_of: impl Fn(u32) -> Option<u16>) -> Result<(), String> {
    let pane = given.text("terminal")?;
    let herdr = Herdr::of(given, FOCUS_TIME)?;
    herdr.call("pane.focus", json!({ "pane_id": pane }))?;
    let due = Instant::now() + FIT_TIME;
    fit(&herdr.again(FIT_TIME), &pane, columns_of, || {
        wait_for_a_look(due)
    });
    Ok(())
}

/// Gives `pane`'s pty, if one column narrower than the pane, alone in its
/// tab, the scrollbar's column (SPI-1207); anything it can't read leaves
/// it as it is, the focus done.
///
/// herdr starts a pane's pty a column narrow, for a scrollbar on the
/// primary screen, and sizes a tab's ptys only as a request lays the tab
/// out, such as `pane.focus` going to it, or as it draws a pane it drew
/// before on the other screen. A pane whose switch to the alternate
/// screen herdr reads after the focus has laid its tab out, but before it
/// first draws the tab, is drawn as it is from then on: on the alternate
/// screen, its pty still a column narrow. A tab of one pane is never laid
/// out again, so the pane and Neovim's screen in it stay a column short.
///
/// `pane.resize` lays out the tabs clients show, as the focus did,
/// and by `amount` 0 moves no split; so while the pty is a column narrow
/// it is asked, and the pty looked at again, until it fits or
/// `look_again` says there's no time for another look, waiting for it
/// if there is: a pane herdr hasn't yet seen switch fits once it has, and
/// one on the primary screen for good never does.
fn fit(
    herdr: &Herdr,
    pane: &str,
    columns_of: impl Fn(u32) -> Option<u16>,
    mut look_again: impl FnMut() -> bool,
) {
    while one_column_short(herdr, pane, &columns_of) == Some(true) {
        let resize = json!({ "pane_id": pane, "direction": "right", "amount": 0 });
        if herdr.call("pane.resize", resize).is_err() || !look_again() {
            return;
        }
    }
}

/// Waits [`FIT_LOOK`] for `fit`'s next look if there's time for it before
/// `due`: whether there was.
fn wait_for_a_look(due: Instant) -> bool {
    if Instant::now() + FIT_LOOK > due {
        return false;
    }
    std::thread::sleep(FIT_LOOK);
    true
}

/// Whether `pane`, alone in its unzoomed tab, has a pty one column
/// narrower than its rect, which has no frame; None if it isn't alone or
/// either can't be read.
fn one_column_short(
    herdr: &Herdr,
    pane: &str,
    columns_of: impl Fn(u32) -> Option<u16>,
) -> Option<bool> {
    let layout = herdr.call("pane.layout", json!({ "pane_id": pane })).ok()?;
    let layout = &layout["layout"];
    let [alone] = layout["panes"].as_array()?.as_slice() else {
        return None;
    };
    if layout["zoomed"] != false || alone["pane_id"] != pane {
        return None;
    }
    let width = alone["rect"]["width"].as_u64()?;
    let info = herdr
        .call("pane.process_info", json!({ "pane_id": pane }))
        .ok()?;
    let pid = info["process_info"]["shell_pid"].as_u64()?;
    let columns = columns_of(u32::try_from(pid).ok()?)?;
    Some(u64::from(columns) + 1 == width)
}

/// The columns of process `pid`'s controlling terminal, as `TIOCGWINSZ`
/// has them.
fn columns_of_process(pid: u32) -> Option<u16> {
    let path = tty::path_of_device(tty::of_pid(pid)?)?;
    let tty = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    // SAFETY: a zeroed winsize is valid for TIOCGWINSZ to fill.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ writes a winsize through the pointer.
    let r = unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
    (r == 0).then_some(size.ws_col)
}

/// Moves focus `COUNT` panes `DIRECTION`, or says why not.
pub(super) fn focus_direction(given: &Given) -> Result<(), String> {
    let direction = given.var("direction").unwrap_or_default();
    let direction = match direction.as_slice() {
        b"left" => "left",
        b"right" => "right",
        b"up" => "up",
        b"down" => "down",
        other => {
            return Err(format!(
                "DIRECTION {:?} isn't left, right, up or down",
                String::from_utf8_lossy(other)
            ));
        }
    };
    let count = given.var("count").unwrap_or_default();
    let count = std::str::from_utf8(&count)
        .ok()
        .and_then(|c| c.parse::<u32>().ok())
        .filter(|c| (1..=20).contains(c))
        .ok_or_else(|| format!("COUNT {:?} isn't 1 to 20", String::from_utf8_lossy(&count)))?;
    let herdr = Herdr::of(given, FOCUS_TIME)?;
    let snapshot = herdr.call("session.snapshot", json!({}))?;
    let mut from = snapshot["snapshot"]["focused_pane_id"]
        .as_str()
        .ok_or("herdr has no focused pane")?
        .to_string();
    for _ in 0..count {
        let stepped = herdr.call(
            "pane.focus_direction",
            json!({ "pane_id": from, "direction": direction }),
        )?;
        let stepped = &stepped["focus"];
        if stepped["changed"] != true {
            return match stepped["reason"].as_str() {
                // at the tab's edge: done
                Some("no_neighbor") => Ok(()),
                Some(reason) => Err(format!(
                    "herdr didn't move focus {direction} from {from}: {reason}"
                )),
                None => Err(UNREADABLE.into()),
            };
        }
        from = stepped["focused_pane_id"]
            .as_str()
            .ok_or(UNREADABLE)?
            .to_string();
    }
    Ok(())
}
