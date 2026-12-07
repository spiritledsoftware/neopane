//! `provider check`'s Rex section (#94 decision 33): the Rex server the
//! attach's `REX_SERVER` names, its version and API revision, whether it is
//! too old for this build, and what Rex's `find` proves of this terminal,
//! all on one connection, within the choice's 3 s. It is the way to check
//! Rex's connection; `debug-rex` stays a developer's tool.
//!
//! `server.version` is asked first, on the bare connection; then Rex's own
//! pane provider takes the connection, attaches to the Rex session and is
//! asked `find`, as the daemon asks it.

use std::time::{Duration, Instant};

use super::find::{self, Asked, Find, Tty};
use crate::attach::{PaneId, env_value};
use crate::config::Attach;
use crate::daemon::provider::{Answer, Outcome};
use crate::name::NAME;
use crate::providers::rex::RexProvider;
use crate::providers::rex::find::BLOCK_VAR;
use crate::providers::tty;
use crate::rex::client::{self, API_REVISION, Client, Message, ResponseResult};
use crate::util::wait_readable;

/// What `provider check` learned of Rex.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RexReport {
    /// `REX_SERVER`.
    pub server: String,
    /// `server.version`'s `rex_version`.
    pub version: Option<String>,
    /// `server.version`'s, else the welcome's.
    pub api_revision: Option<i64>,
    /// The API revision this build needs, when the server's is older: every
    /// capability is missing. Rex doesn't say which revision each method
    /// came in, so it isn't told capability by capability.
    pub missing: Option<i64>,
    /// Why Rex can't be the pane provider, if it can't: no pane provider.
    pub error: Option<String>,
}

/// The time Rex has to answer: the choice's.
const TIME: Duration = crate::config::TIME;

/// Asks the Rex server and Rex session `attach`'s environment names what
/// it is, and, with `finding`, whether this terminal is the Rex block
/// `REX_BLOCK` names.
pub(super) fn probe(attach: &Attach, finding: Option<&Tty>) -> (RexReport, Option<Find>) {
    let var = |name: &str| {
        String::from_utf8_lossy(env_value(&attach.env, name).unwrap_or_default()).into_owned()
    };
    let server = var("REX_SERVER");
    let due = Instant::now() + TIME;
    let mut report = RexReport {
        server,
        version: None,
        api_revision: None,
        missing: None,
        error: None,
    };
    let client = client::connect_to(&report.server).and_then(|s| Client::start(s, NAME));
    let mut client = match client {
        Ok(c) => c,
        Err(e) => {
            report.error = Some(format!("can't reach Rex: {}", unwrapped(e)));
            return (report, None);
        }
    };
    if let Err(why) = ask_version(&mut client, &mut report, due) {
        report.error = Some(why);
        return (report, None);
    }
    report.missing = report
        .api_revision
        .filter(|&rev| rev < API_REVISION)
        .map(|_| API_REVISION);
    let Some(tty) = finding else {
        return (report, None);
    };
    let target = match crate::providers::rex::target_in(&attach.env) {
        Ok(t) => t,
        Err(why) => {
            report.error = Some(why);
            return (report, None);
        }
    };
    let mut rex = match RexProvider::attaching(client, target) {
        Ok(p) => p,
        Err(e) => {
            report.error = Some(format!("can't ask Rex: {e}"));
            return (report, None);
        }
    };
    let started = Instant::now();
    let asked = find::ask(&mut rex, attach, tty, PaneId::unnumbered(), due);
    let took = started.elapsed();
    let block = match &asked {
        Asked::Answered(Outcome::Done(Answer::Terminal(id))) => id.to_string(),
        _ => var(BLOCK_VAR),
    };
    match (asked, rex.last_find.take()) {
        (Asked::Answered(_), Some(found)) => {
            let found = Find::Rex {
                took,
                block,
                verdict: found.verdict,
                theirs: found.theirs.and_then(tty::path_of_device),
            };
            (report, Some(found))
        }
        (Asked::Answered(outcome), None) => {
            report.error = Some(format!("Rex answered find with {outcome:?}"));
            (report, None)
        }
        (Asked::Gone(reason), _) => {
            report.error = Some(reason);
            (report, None)
        }
        (Asked::TimedOut, _) => {
            report.error = Some(format!("no answer within {} s", TIME.as_secs()));
            (report, None)
        }
    }
}

/// A connection error as the daemon words it: an I/O error's own text.
fn unwrapped(e: client::ClientError) -> String {
    match e {
        client::ClientError::Io(e) => e.to_string(),
        e => e.to_string(),
    }
}

/// Asks Rex on `client` for `server.version`, waiting until `due`: its
/// version and API revision go in `report`, the welcome's revision where
/// it gives none. Why it couldn't, if it couldn't.
fn ask_version(client: &mut Client, report: &mut RexReport, due: Instant) -> Result<(), String> {
    let id = client
        .request("server.version", None)
        .map_err(|e| format!("can't ask Rex: {e}"))?;
    loop {
        match client.read() {
            Ok(true) => {}
            Ok(false) => return Err("Rex hung up".into()),
            Err(e) => return Err(format!("Rex failed: {e}")),
        }
        while let Some(m) = client.next().map_err(|e| format!("Rex failed: {e}"))? {
            let r = match m {
                Message::Response(r) if r.id == id => r,
                Message::Response(_) | Message::Event(_) => continue,
                Message::Closed(_) => return Err("Rex closed the connection".into()),
            };
            report.api_revision = Some(client.api_revision);
            report.version = Some(match &r.result {
                ResponseResult::Ok(v) => {
                    // the server's own; the welcome's is the one agreed
                    if let Some(rev) = client::get_int(v, "api_revision") {
                        report.api_revision = Some(rev);
                    }
                    client::get_str(v, "rex_version")
                        .unwrap_or("unknown")
                        .to_string()
                }
                ResponseResult::Err(e) => format!("unknown ({}: {})", e.code, e.message),
            });
            return Ok(());
        }
        if !wait_readable(client.fd(), due) {
            return Err(format!("no answer within {} s", TIME.as_secs()));
        }
    }
}
