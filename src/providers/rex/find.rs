//! Rex's `find` (#92 decision 26, ADR 0006): whether a self-attached
//! terminal is the Rex block its `REX_BLOCK` names.
//!
//! Rex has no tty for a block, only its processes: `terminal.process` gives
//! the block's `child`, `login`'s on macOS. Its controlling terminal is the
//! block's, so it is compared with the attaching terminal's device, which
//! the daemon reads as it accepts the attach. Equal is in reach, with the
//! block as its id; another terminal, or a block not in Rex's session, is
//! out of reach. Where Rex or the system can't say, `REX_BLOCK` is trusted.

use crate::rex::client::{self, ResponseResult};
use crate::rex::ids;

/// The variable naming the attaching terminal's block: `find`'s only one.
pub(crate) const BLOCK_VAR: &str = "REX_BLOCK";

/// The device of process `pid`'s controlling terminal, as `st_rdev` has
/// one, if it has one and the system says.
pub(crate) type TtyOfPid = fn(u32) -> Option<u64>;

/// What a `find` came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The block's terminal is the attach's.
    Proven,
    /// Out of reach, and why.
    Disproved(String),
    /// Rex or the system couldn't say, and why: `REX_BLOCK` is trusted.
    Unprovable(String),
}

/// What a `find` came to, and the terminal of the Rex block's child, if
/// the system says: `provider check` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub verdict: Verdict,
    pub theirs: Option<u64>,
}

/// The device of the controlling terminal of the Rex block's child, in
/// Rex's answer to `terminal.process`, if the system says.
pub(crate) fn child_tty(result: &ResponseResult, tty_of_pid: TtyOfPid) -> Option<u64> {
    let ResponseResult::Ok(ok) = result else {
        return None;
    };
    let pid = client::get_int(client::get(ok, "child"), "pid")?;
    tty_of_pid(u32::try_from(pid).ok()?)
}

/// The block `REX_BLOCK` names in `env`, the `find` variables' values, or
/// why it names none: out of reach.
pub(crate) fn block_in(env: &[(Vec<u8>, Vec<u8>)]) -> Result<String, String> {
    let Some(b) = crate::attach::env_value(env, BLOCK_VAR) else {
        return Err(format!("{BLOCK_VAR} is unset"));
    };
    match ids::block(b) {
        Ok(_) => Ok(String::from_utf8_lossy(b).into_owned()),
        Err(_) => Err(format!(
            "{BLOCK_VAR} isn't a block id: {}",
            String::from_utf8_lossy(b)
        )),
    }
}

/// The verdict on Rex's answer to `terminal.process` for the block, given
/// the attaching terminal's `device`.
pub(crate) fn verdict(
    result: &ResponseResult,
    device: Option<u64>,
    tty_of_pid: TtyOfPid,
) -> Verdict {
    let ok = match result {
        ResponseResult::Err(e) if e.code == "not_found" => {
            return Verdict::Disproved(format!("{BLOCK_VAR} names no block of this Rex session"));
        }
        ResponseResult::Err(e) => {
            return Verdict::Unprovable(format!(
                "Rex's terminal.process failed: {}: {}",
                e.code, e.message
            ));
        }
        ResponseResult::Ok(ok) => ok,
    };
    let Some(pid) = client::get_int(client::get(ok, "child"), "pid") else {
        return Verdict::Unprovable("Rex's terminal.process gave no child".into());
    };
    let Some(theirs) = u32::try_from(pid).ok().and_then(tty_of_pid) else {
        return Verdict::Unprovable(format!("no controlling terminal for pid {pid}"));
    };
    let Some(ours) = device else {
        return Verdict::Unprovable("the attaching terminal's device is unknown".into());
    };
    if ours == theirs {
        Verdict::Proven
    } else {
        Verdict::Disproved(format!("{BLOCK_VAR} names another terminal"))
    }
}
