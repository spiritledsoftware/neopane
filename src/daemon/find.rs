//! Finding the daemon a self-attach is to (#94 decision 23): `--address`,
//! then `--name`, then `$<NAME>`, then the only one running. It never offers
//! to start one.

use std::ffi::OsStr;
use std::time::{Duration, Instant};

use super::dir::{self, Address, Base};
use crate::name::{self, NAME};

/// How long a live daemon has to answer at its address: one that has just
/// claimed its name binds a moment later.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(1);

/// The daemon a self-attach is to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `--address A`.
    Address(Address),
    /// `--name N`.
    Name(String),
    /// Neither: `$<NAME>`, else the only one running.
    Found,
}

/// Why no daemon was found. Displayed without the `<name>: ` its printer
/// puts first.
#[derive(Debug)]
pub enum NotFound {
    NoneRunning,
    /// More than one, and nothing chose: their names, sorted.
    Several(Vec<String>),
    /// None by the name asked for: the names of those running.
    NoSuchName {
        name: String,
        running: Vec<String>,
    },
    NoAnswer(Address),
    /// The base directory can't be had.
    Dir(dir::Error),
}

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotFound::NoneRunning => {
                write!(f, "no daemon is running; start one with {NAME} [FILE]")
            }
            NotFound::Several(names) => write!(
                f,
                "{} daemons are running ({}); choose one with --name",
                names.len(),
                names.join(", ")
            ),
            NotFound::NoSuchName { name, running } if running.is_empty() => {
                write!(f, "no daemon named {name} is running")
            }
            NotFound::NoSuchName { name, running } => write!(
                f,
                "no daemon named {name} is running (running: {})",
                running.join(", ")
            ),
            NotFound::NoAnswer(address) => write!(f, "no daemon answers at {address}"),
            NotFound::Dir(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for NotFound {}

/// `<NAME>`, which a daemon sets in its Neovim's environment to its address.
pub fn inside_var() -> String {
    name::upper()
}

/// The daemon whose own Neovim this process runs in, proven (#94 decision
/// 17).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inside {
    pub address: Address,
    /// Its name, as it answered.
    pub name: String,
    /// This process's terminal, one of its Neovim's `:terminal`s; None
    /// if it has none.
    pub tty: Option<Vec<u8>>,
}

/// Proves `inside`, `$<NAME>`, names the daemon whose own Neovim this
/// process runs in (#94 decision 17): a daemon of this attach protocol
/// version answers there, and `tty`, this process's terminal, is one of its
/// Neovim's `:terminal`s. A process with no terminal is trusted on the
/// address alone. Unproven, `$<NAME>` is ignored, and `warn` told why.
pub fn prove_inside(
    inside: Option<&OsStr>,
    tty: Option<&[u8]>,
    warn: &mut dyn FnMut(String),
) -> Option<Inside> {
    let address = Address::from_arg(inside.filter(|a| !a.is_empty())?.to_os_string());
    let var = inside_var();
    let reply = match super::control::ask(
        &address,
        super::control::status_purpose(),
        super::control::STATUS_WITHIN,
    ) {
        Ok(r) => r,
        Err(_) => {
            warn(format!("ignoring ${var}: nothing answers at {address}"));
            return None;
        }
    };
    let name = reply.name;
    let Some(status) = reply
        .status
        .filter(|_| reply.v == crate::attach::ATTACH_PROTOCOL_VERSION)
    else {
        warn(format!(
            "ignoring ${var}: {name} runs another version, so this terminal can't be proven to be \
             its own"
        ));
        return None;
    };
    let ours = match tty {
        None => true,
        Some(tty) => status
            .terminals
            .unwrap_or_default()
            .iter()
            .any(|t| t == tty),
    };
    if !ours {
        warn(format!(
            "ignoring ${var}: this terminal isn't one of {name}'s (unset {var} to stop this \
             warning)"
        ));
        return None;
    }
    Some(Inside {
        address,
        name,
        tty: tty.map(<[u8]>::to_vec),
    })
}

/// This process's terminal: the first of fds 0, 1 and 2 that is one, by
/// its device path.
pub fn this_tty() -> Option<Vec<u8>> {
    (0..3).find_map(|fd| {
        // SAFETY: isatty and ttyname only inspect the fd; ttyname's result
        // is copied at once.
        unsafe {
            if libc::isatty(fd) != 1 {
                return None;
            }
            let name = libc::ttyname(fd);
            (!name.is_null()).then(|| std::ffi::CStr::from_ptr(name).to_bytes().to_vec())
        }
    })
}

/// Finds the daemon `target` asks for, in the base directory `base` gives,
/// which only a name or none needs: its address. `inside` is the daemon
/// whose own Neovim this runs in, proven, which comes before the only one
/// running.
pub fn find_daemon(
    base: impl FnOnce() -> Result<Base, dir::Error>,
    target: &Target,
    inside: Option<&Inside>,
) -> Result<Address, NotFound> {
    if let Target::Address(address) = target {
        return match address.answers() {
            true => Ok(address.clone()),
            false => Err(NotFound::NoAnswer(address.clone())),
        };
    }
    if *target == Target::Found
        && let Some(inside) = inside
    {
        return Ok(inside.address.clone());
    }
    let base = base().map_err(NotFound::Dir)?;
    let name = match target {
        Target::Name(name) if base.live(name) => name.clone(),
        Target::Name(name) => {
            return Err(NotFound::NoSuchName {
                name: name.clone(),
                running: base.running(),
            });
        }
        _ => {
            let mut running = base.running();
            match running.len() {
                0 => return Err(NotFound::NoneRunning),
                1 => running.remove(0),
                _ => return Err(NotFound::Several(running)),
            }
        }
    };
    answering(base.address(&name), ANSWER_WITHIN)
}

/// `address`, once a daemon answers there, within `within`.
fn answering(address: Address, within: Duration) -> Result<Address, NotFound> {
    let due = Instant::now() + within;
    while !address.answers() {
        if Instant::now() >= due {
            return Err(NotFound::NoAnswer(address));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(address)
}
