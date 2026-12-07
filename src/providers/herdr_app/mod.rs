//! The built-in Herdr app pane provider's command (ADR 0019): `provider
//! builtin herdr-app CAPABILITY`, which its table runs for each
//! capability. Its reach is an hc core, by the socket the choosing
//! attach's `HC_TERMINAL_SOCKET` names, and the Herdr app window under
//! that attach's `HERDR_APP_HOME`; the app's spaces are no boundary.
//! Terminal ids are hc terminal addresses, such as `t7`; the core's doc is
//! the only map from a terminal to its Herdr app pane.
//!
//! - `core.rs`: the hc core's JSON-RPC socket: `hello`, `terminal.get`,
//!   `terminal.list`, `terminal.kill`, the core's `terminal.keep`, `doc.get
//!   herdr-app`; a connection of its own for a cleanup.
//! - `window.rs`: the `herdr-app` command, for the window: found on `PATH`,
//!   else at `~/.local/bin/herdr-app`.
//! - `doc.rs`: the blocks of the core's doc, by terminal.
//! - `find` (`proof.rs`): `hello` generation 1; the attaching terminal's
//!   `HC_TERMINAL_ID`, live, its process on the attach's tty; one block in
//!   the doc showing it; `herdr-app status` answering. A remote terminal,
//!   `machine/t7`, is refused. `inside.herdr_app` runs the same proof.
//! - `close`: `terminal.kill`, done for a terminal finished or not found.
//! - `open_beside` (`beside.rs`, ADR 0020): `pane.split` beside the
//!   origin's pane, running the attach, keep off, and `pane.swap` for left
//!   and up; then `RATIO` in weights.
//! - `open_tab_page` (`tab_page.rs`): a bare `tab.new` in `ORIGIN`'s space,
//!   the attach split into it, its shell killed.
//! - `report_layout` (`layout.rs`): an area per tab, rects from the doc's
//!   weights, insets the pane chrome, focus from `herdr-app status`.
//! - `focus` and `focus_direction` (`focus.rs`): `pane.focus` of the
//!   terminal's pane; `COUNT` times `pane.go`.
//! - `resize` (`sizes.rs`): weights on the two children of the lowest
//!   split holding `TERMINAL` and `ORIGIN`, by `layout.resize`, in
//!   `report_layout`'s model and with its measure of the window.
//! - `check.rs`, no capability: what `provider check`'s herdr-app section
//!   shows: both versions, and whether the core and window answer.
//!
//! Each capability gives the line it prints, or why it failed or is
//! unsupported; `run` prints it, or the failure as one `herdr-app
//! CAPABILITY: why` line on stderr, and gives the exit status: 1, or 69
//! where the core or `herdr-app` lacks what the capability needs, naming
//! it and both versions, or there is no `herdr-app`.

mod beside;
pub(crate) mod check;
mod core;
mod doc;
mod focus;
mod layout;
mod proof;
mod sizes;
mod tab_page;
mod window;

pub(crate) use proof::inside;

use std::time::{Duration, Instant};

use self::core::Core;
use self::doc::{pane_of, panes_of};
use self::window::{Ran, Window};
use super::builtin::{DONE, FAILED, Given, UNSUPPORTED, print_line};
use crate::config::Capability;

/// Why a capability did nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Failure {
    /// It failed: exit 1.
    Failed(String),
    /// The core or `herdr-app` lacks what it needs, or there is no
    /// `herdr-app`: exit 69.
    Unsupported(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Failed(why)
    }
}

impl From<core::Refused> for Failure {
    fn from(refused: core::Refused) -> Failure {
        Failure::Failed(refused.why)
    }
}

/// Runs capability `cap` with `given`: prints what it came to, its
/// failure as one `herdr-app CAPABILITY: why` line on stderr, and gives
/// its exit status.
pub(crate) fn run(cap: Capability, given: &Given) -> u8 {
    let done = match cap {
        Capability::Find => proof::find(given).map(Some).map_err(Failure::Failed),
        Capability::Close => close(given).map(|()| None),
        Capability::OpenBeside => beside::open_beside(given).map(Some),
        Capability::OpenTabPage => tab_page::open_tab_page(given).map(Some),
        Capability::ReportLayout => layout::report_layout(given).map(Some),
        Capability::Focus => focus::focus(given).map(|()| None),
        Capability::FocusDirection => focus::focus_direction(given).map(|()| None),
        Capability::Resize => sizes::resize(given).map(|()| None),
        _ => return UNSUPPORTED,
    };
    let (why, code) = match done {
        Ok(Some(line)) => return print_line(line.as_bytes()),
        Ok(None) => return DONE,
        Err(Failure::Failed(why)) => (why, FAILED),
        Err(Failure::Unsupported(why)) => (why, UNSUPPORTED),
    };
    eprintln!("herdr-app {}: {why}", cap.name());
    code
}

/// What `close` has, of its 2 s.
const CLOSE_TIME: Duration = Duration::from_millis(1500);

/// `close`: `terminal.kill` of `TERMINAL`; done for one already finished
/// or not found.
fn close(given: &Given) -> Result<(), Failure> {
    close_within(given, CLOSE_TIME)
}

/// `close`, its requests, and a version for a message, having `time`.
fn close_within(given: &Given, time: Duration) -> Result<(), Failure> {
    let terminal = given.text("terminal")?;
    let mut core = Core::of(given, time)?;
    needs(&core, methods(Capability::Close), || Window::of(given))?;
    kill(&mut core, &terminal).map_err(Failure::from)
}

/// `terminal.kill` of `terminal`: done for one finished or not found.
fn kill(core: &mut Core, terminal: &str) -> Result<(), core::Refused> {
    match core.kill(terminal) {
        Ok(_) => Ok(()),
        Err(refused) if refused.kind.as_deref() == Some("not_found") => Ok(()),
        Err(refused) => Err(refused),
    }
}

/// The hc core methods capability `cap` calls, besides `hello`.
pub(super) fn methods(cap: Capability) -> &'static [&'static str] {
    match cap {
        Capability::Find => &["terminal.get", "doc.get"],
        Capability::Close => &["terminal.kill"],
        Capability::OpenBeside => &["doc.get", "terminal.keep", "terminal.kill"],
        Capability::OpenTabPage => &["doc.get", "terminal.kill", "terminal.keep"],
        Capability::ReportLayout => &["doc.get", "terminal.list"],
        Capability::Focus => &["doc.get"],
        Capability::Resize => &["doc.get", "terminal.list"],
        _ => &[],
    }
}

/// What an open has after a failure, for killing what it made.
const CLEANUP_TIME: Duration = Duration::from_millis(500);

/// Kills terminal `terminal`, which an open made, on a connection of its
/// own to `core` having `time`: the open's may have run out. Done for one
/// finished or not found.
fn cleanup_kill(core: &Core, terminal: &str, time: Duration) -> Result<(), String> {
    let mut again = core.again(time)?;
    kill(&mut again, terminal).map_err(String::from)
}

/// The most an open waits for the doc to show a new terminal's block.
const BLOCK_TIME: Duration = Duration::from_millis(1000);

/// How often it reads the doc meanwhile.
const BLOCK_POLL: Duration = Duration::from_millis(25);

/// The pane of terminal `terminal`, and the doc that showed it, once the
/// doc shows it, within `wait` and the core's time; or why not. A doc
/// without it is read again, as the app writes a new terminal's block only
/// once the core has started it, and may answer an act before; one
/// showing it in several blocks is no better later. A read again that
/// fails, as when the core answers too late, leaves the last doc read to
/// say why.
fn block_of(
    core: &mut Core,
    terminal: &str,
    wait: Duration,
) -> Result<(String, serde_json::Value), String> {
    let until = core.due().min(Instant::now() + wait);
    let mut doc = core.doc()?;
    loop {
        if !panes_of(&doc, terminal).is_empty() || Instant::now() + BLOCK_POLL >= until {
            break;
        }
        std::thread::sleep(BLOCK_POLL);
        match core.doc() {
            Ok(again) => doc = again,
            Err(_) => break,
        }
    }
    Ok((pane_of(&doc, terminal)?, doc))
}

/// An open done: the terminal it made, and what to warn of on stderr.
#[derive(Debug, PartialEq, Eq)]
struct Opened {
    terminal: String,
    warnings: Vec<String>,
}

/// `failure`, `notes` after its own words.
fn noted(failure: Failure, notes: &[String]) -> Failure {
    let note = |why: String| notes.iter().fold(why, |why, note| format!("{why}; {note}"));
    match failure {
        Failure::Failed(why) => Failure::Failed(note(why)),
        Failure::Unsupported(why) => Failure::Unsupported(note(why)),
    }
}

/// Whether `core` has `methods` in the generation the built-in speaks,
/// else unsupported, naming what it lacks and both versions: the core's,
/// and the app's, from the `herdr-app` `window` finds, within the core's
/// deadline.
fn needs(
    core: &Core,
    methods: &[&str],
    window: impl FnOnce() -> Result<Window, String>,
) -> Result<(), Failure> {
    match core.lacks(methods) {
        None => Ok(()),
        Some(why) => Err(Failure::Unsupported(format!(
            "{why} ({})",
            versions(&core.hello().version, window, core.due())
        ))),
    }
}

/// Why a window act failed, `ran`: unsupported where the app lacks its
/// command or an argument, naming it and both versions.
fn refused(ran: Ran, core: &Core, window: &Window) -> Failure {
    match ran.lacking() {
        Some(what) => Failure::Unsupported(format!(
            "{what} ({})",
            versions(&core.hello().version, || Ok(window.clone()), core.due())
        )),
        None => Failure::Failed(ran.into()),
    }
}

/// The `herdr-app` the choosing attach finds, for a window act; else
/// unsupported, naming where it looked.
fn window_of(given: &Given) -> Result<Window, Failure> {
    Window::of(given).map_err(Failure::Unsupported)
}

/// Window act `command` with `args`, by the core's deadline: the app's
/// answer, or why not, as [`refused`] tells it.
fn act(
    window: &Window,
    core: &Core,
    command: &str,
    args: &serde_json::Value,
) -> Result<serde_json::Value, Failure> {
    window
        .act(command, args, core.due())
        .map_err(|ran| refused(ran, core, window))
}

/// Both versions, for a message: `hc core 0.1.21, herdr-app 0.1.16`; the
/// app's `unknown` if it can't be told by `due`.
fn versions(core: &str, window: impl FnOnce() -> Result<Window, String>, due: Instant) -> String {
    let app = window()
        .and_then(|w| w.version(due).map_err(String::from))
        .unwrap_or_else(|_| "unknown".into());
    format!("hc core {core}, herdr-app {app}")
}
