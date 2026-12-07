//! Where a daemon lives (ADR 0004): `$<NAME>_TMPDIR`, else `/tmp`, then
//! `/<name>-<uid>/<daemon name>/`, holding `sock`, `nvim.sock`, `log` and,
//! while it is unattached with unsaved changes, `unsaved`.
//! A daemon is live while it holds an exclusive `flock` on its directory.
//!
//! The one platform module that knows a daemon's address is a path: outside
//! it, an [`Address`] is passed whole.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crate::name::{self, NAME};

/// The longest daemon name.
pub const MAX_NAME: usize = 32;

/// The name of a daemon started where no name can be made from the
/// directory.
pub const DEFAULT_NAME: &str = "default";

/// Longest path a Unix socket takes, less one for the terminator: 103 on macOS,
/// 107 on Linux.
pub(crate) const MAX_PATH: usize = {
    // SAFETY: an all-zero sockaddr_un is valid, and only its size is read.
    let addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    std::mem::size_of_val(&addr.sun_path) - 1
};

/// The daemon's own socket, which attaches connect to.
const SOCK: &str = "sock";
/// Neovim's socket, the longest name in a daemon's directory.
const NVIM_SOCK: &str = "nvim.sock";
const LOG: &str = "log";
/// The log of the daemon that had the name before.
const OLD_LOG: &str = "log.1";
/// #106's list of unsaved files, cleaned from a stale directory.
const UNSAVED: &str = "unsaved";

/// Why a daemon's directory can't be had. Displayed without the `<name>: `
/// its printer puts first.
#[derive(Debug)]
pub enum Error {
    /// The base directory is a link, someone else's, or open to others.
    NotPrivate {
        path: PathBuf,
        owner: u32,
        mode: u32,
    },
    /// A socket in the directory for `name` would be `len` bytes.
    PathTooLong {
        name: String,
        len: usize,
    },
    /// A daemon holds `name`.
    Live(String),
    Io(PathBuf, io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let var = tmpdir_var();
        match self {
            Error::NotPrivate { path, owner, mode } => write!(
                f,
                "{} isn't a private directory (owner {owner}, mode {mode:04o}); set {var} to \
                 another place",
                path.display()
            ),
            Error::PathTooLong { name, len } => write!(
                f,
                "the socket path for {name} would be {len} bytes, over the {MAX_PATH} allowed; \
                 use a shorter --name or {var}"
            ),
            Error::Live(name) => write!(f, "{name} is already running"),
            Error::Io(path, e) => write!(f, "{}: {e}", path.display()),
        }
    }
}

impl std::error::Error for Error {}

/// `<NAME>_TMPDIR`.
pub fn tmpdir_var() -> String {
    format!("{}_TMPDIR", name::upper())
}

/// Whether `name` can name a daemon: 1 to [`MAX_NAME`] of `[A-Za-z0-9._-]`,
/// and not `.` or `..`.
pub fn valid_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    (1..=MAX_NAME).contains(&bytes.len())
        && bytes.iter().all(|&b| allowed(b))
        && bytes != b"."
        && bytes != b".."
}

fn allowed(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

/// The default name for a daemon started in a directory named `dir`: its
/// characters from `[A-Za-z0-9._-]`, cut to [`MAX_NAME`], else
/// [`DEFAULT_NAME`].
pub fn clean_name(dir: &OsStr) -> String {
    let mut name: String = dir
        .as_encoded_bytes()
        .iter()
        .filter(|&&b| allowed(b))
        .map(|&b| b as char)
        .collect();
    name.truncate(MAX_NAME);
    if valid_name(OsStr::new(&name)) {
        name
    } else {
        DEFAULT_NAME.to_string()
    }
}

/// The `n`th name `--dedup` tries for `name`, from 1: `name`, then `name-2`,
/// `name-3`, …, `name` cut so that each fits [`MAX_NAME`].
pub fn dedup(name: &str, n: u32) -> String {
    if n <= 1 {
        return name.to_string();
    }
    let suffix = format!("-{n}");
    let keep = name.len().min(MAX_NAME.saturating_sub(suffix.len()));
    format!("{}{suffix}", &name[..keep])
}

/// Refuses `name` in `base` when a socket in its directory would be too long
/// to bind.
pub fn socket_path_len_check(base: &Path, name: &str) -> Result<(), Error> {
    let len = base.join(name).join(NVIM_SOCK).as_os_str().len();
    if len > MAX_PATH {
        return Err(Error::PathTooLong {
            name: name.to_string(),
            len,
        });
    }
    Ok(())
}

/// Where base directories go: `$<NAME>_TMPDIR` (`tmpdir`), made absolute,
/// else `/tmp`.
pub fn tmp_root(tmpdir: Option<&OsStr>) -> PathBuf {
    match tmpdir.filter(|d| !d.is_empty()) {
        Some(d) => std::path::absolute(d).unwrap_or_else(|_| PathBuf::from(d)),
        None => PathBuf::from("/tmp"),
    }
}

/// The user's base directory, `<root>/<name>-<uid>`: made if it isn't there,
/// with `root` and its parents if they aren't either, then refused unless it
/// is a real directory (by `lstat`), `uid`'s, and mode 0700.
pub fn base_dir(root: &Path, uid: u32) -> Result<Base, Error> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root)
        .map_err(|e| Error::Io(root.to_path_buf(), e))?;
    let path = root.join(format!("{NAME}-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(Error::Io(path, e)),
        _ => {}
    }
    let meta = fs::symlink_metadata(&path).map_err(|e| Error::Io(path.clone(), e))?;
    let mode = meta.mode() & 0o7777;
    if !meta.file_type().is_dir() || meta.uid() != uid || mode != 0o700 {
        return Err(Error::NotPrivate {
            path,
            owner: meta.uid(),
            mode,
        });
    }
    Ok(Base(path))
}

/// This user's base directory, from the environment.
pub fn base() -> Result<Base, Error> {
    let root = tmp_root(std::env::var_os(tmpdir_var()).as_deref());
    // SAFETY: getuid can't fail.
    base_dir(&root, unsafe { libc::getuid() })
}

/// A user's base directory, which holds a directory per daemon name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base(PathBuf);

impl Base {
    /// The address of the daemon named `name`.
    pub fn address(&self, name: &str) -> Address {
        Address(self.0.join(name).join(SOCK).into_os_string())
    }

    /// The log of the daemon named `name`.
    pub fn log(&self, name: &str) -> PathBuf {
        self.0.join(name).join(LOG)
    }

    /// Whether a daemon named `name` is live: it holds the lock on its
    /// directory. Tested with a shared lock, taken and released at once, so
    /// tests at the same time don't trip each other.
    pub fn live(&self, name: &str) -> bool {
        let Ok(dir) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(self.0.join(name))
        else {
            return false;
        };
        // SAFETY: flock on an fd we own, which closing unlocks.
        let locked = unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0;
        locked && io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)
    }

    /// The names of the live daemons here, sorted. A stale directory, its
    /// daemon gone, is left out.
    pub fn running(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.0) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| valid_name(OsStr::new(n)) && self.live(n))
            .collect();
        names.sort();
        names
    }

    /// The live daemons, by name, whose `unsaved` file lists `file`: those
    /// unattached with its changes unsaved (#94 decision 19). Paths match
    /// with links resolved as far as they exist, and normalised past that.
    pub fn holding_unsaved(&self, file: &Path) -> Vec<String> {
        let file = resolved(file);
        self.running()
            .into_iter()
            .filter(|name| {
                Unsaved::lists(&self.0.join(name))
                    .iter()
                    .any(|l| resolved(l) == file)
            })
            .collect()
    }

    /// The base directory at `path`, unchecked.
    #[cfg(test)]
    pub(crate) fn at(path: &Path) -> Base {
        Base(path.to_path_buf())
    }
}

impl std::fmt::Display for Base {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.display())
    }
}

/// `path` as the OS opens it: made absolute, with links and `..` resolved
/// in the longest part of it that exists, and the rest normalised as
/// written. Two paths to one file, there or not yet, are the same.
fn resolved(path: &Path) -> PathBuf {
    use std::path::Component;
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let parts: Vec<Component> = absolute.components().collect();
    let (mut real, rest) = (0..=parts.len())
        .rev()
        .find_map(|n| {
            let prefix: PathBuf = parts[..n].iter().collect();
            prefix.canonicalize().ok().map(|real| (real, &parts[n..]))
        })
        .unwrap_or_else(|| (PathBuf::new(), &parts[..]));
    for c in rest {
        match c {
            Component::ParentDir => {
                real.pop();
            }
            Component::CurDir => {}
            c => real.push(c),
        }
    }
    real
}

/// Where attaches reach a daemon (ADR 0004). Outside this module it is
/// passed whole, never taken apart: on Unix it is a socket's path, on
/// Windows it would be a named pipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address(OsString);

impl Address {
    /// The address given on a command line, as `--address A`.
    pub fn from_arg(arg: OsString) -> Address {
        Address(arg)
    }

    /// The address as one word of a command line, such as the attach
    /// command's `--address A` or `$<NAME>`: the one place it is written out.
    pub fn as_arg(&self) -> &OsStr {
        &self.0
    }

    /// Connects to the daemon at this address.
    pub fn connect(&self) -> io::Result<UnixStream> {
        UnixStream::connect(&self.0)
    }

    /// Whether `other` is the same daemon's address: spelled the same, or
    /// another path to the same file, its device and inode.
    pub fn same_daemon(&self, other: &Address) -> bool {
        use std::os::unix::fs::MetadataExt;
        let id = |a: &Address| std::fs::metadata(&a.0).ok().map(|m| (m.dev(), m.ino()));
        self == other || id(self).is_some_and(|i| Some(i) == id(other))
    }

    /// Whether a daemon answers here: it accepts a connection, which hangs
    /// up at once, before any hello.
    pub fn answers(&self) -> bool {
        self.connect().is_ok()
    }

    /// The daemon directory this address is in, as base and name: None
    /// for an address in no daemon's directory.
    fn in_dir(&self) -> Option<(Base, String)> {
        let path = Path::new(&self.0);
        if path.file_name()? != SOCK {
            return None;
        }
        let dir = path.parent()?;
        let name = dir.file_name()?.to_str()?;
        let base = Base(dir.parent()?.to_path_buf());
        valid_name(OsStr::new(name)).then(|| (base, name.into()))
    }

    /// The name of the daemon whose directory this address is in.
    pub fn daemon_name(&self) -> Option<String> {
        self.in_dir().map(|(_, name)| name)
    }

    /// The log of the daemon whose directory this address is in.
    pub fn log(&self) -> Option<PathBuf> {
        self.in_dir().map(|(base, name)| base.log(&name))
    }

    /// Whether a live daemon holds the directory this address is in: its
    /// lock goes last as it ends. False for an address in no daemon's
    /// directory.
    pub fn dir_locked(&self) -> bool {
        self.in_dir().is_some_and(|(base, name)| base.live(&name))
    }
}

/// For messages: lossy where the path isn't Unicode.
impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.to_string_lossy())
    }
}

/// A daemon's directory, claimed: locked for as long as this lives.
#[derive(Debug)]
pub struct Claimed {
    name: String,
    dir: PathBuf,
    base: Base,
    /// The directory, open, holding the `flock`.
    lock: OwnedFd,
}

impl Claimed {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn address(&self) -> Address {
        self.base.address(&self.name)
    }

    /// Where Neovim listens.
    pub fn nvim_sock(&self) -> PathBuf {
        self.dir.join(NVIM_SOCK)
    }

    /// The log's path.
    pub fn log(&self) -> String {
        self.dir.join(LOG).to_string_lossy().into_owned()
    }

    /// The `unsaved` file's path, for tests that check it.
    #[cfg(test)]
    pub(crate) fn unsaved_path(&self) -> PathBuf {
        self.dir.join(UNSAVED)
    }

    /// The daemon's socket file, for tests that check it.
    #[cfg(test)]
    pub(crate) fn sock_path(&self) -> PathBuf {
        self.dir.join(SOCK)
    }

    /// Listens at the daemon's address, which only this user can connect
    /// to. Never over a file that's there: claiming cleaned the directory.
    pub fn bind(&self) -> io::Result<UnixListener> {
        let sock = self.dir.join(SOCK);
        let listener = UnixListener::bind(&sock)?;
        owner_only(&sock)?;
        Ok(listener)
    }

    /// Makes Neovim's socket this user's alone: Neovim makes it under its
    /// umask, which its files need.
    pub fn own_nvim_sock(&self) -> io::Result<()> {
        owner_only(&self.nvim_sock())
    }

    /// Removes Neovim's socket, then the daemon's, as the value it returns
    /// drops. The directory stays, with the log.
    pub fn remove_sockets_on_drop(&self) -> RemoveSockets<'_> {
        RemoveSockets(self)
    }

    /// The `unsaved` file, written while the daemon is unattached with
    /// unsaved changes.
    pub(crate) fn unsaved(&self) -> Unsaved {
        Unsaved(self.dir.join(UNSAVED))
    }
}

/// A daemon's `unsaved` file (ADR 0004): `unsaved 1`, then the absolute
/// path of each file with unsaved changes, one a line.
#[derive(Debug, Clone)]
pub(crate) struct Unsaved(PathBuf);

impl Unsaved {
    /// Writes the files among the buffers named `buffers` whole, mode 0600,
    /// by renaming a finished file into place, so a reader never sees half
    /// of it. Only absolute paths are files: an unnamed buffer, or one named
    /// as `oil://…`, is left out, and so is a name with a newline in it,
    /// which can't be one line.
    pub(crate) fn write(&self, buffers: &[Vec<u8>]) -> io::Result<()> {
        let mut text = b"unsaved 1\n".to_vec();
        let files = buffers
            .iter()
            .filter(|f| f.starts_with(b"/") && !f.contains(&b'\n'));
        for f in files {
            text.extend_from_slice(f);
            text.push(b'\n');
        }
        let mut tmp = self.0.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let _ = fs::remove_file(&tmp);
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .and_then(|mut f| f.write_all(&text));
        match written.and_then(|()| fs::rename(&tmp, &self.0)) {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    /// The files the `unsaved` file in daemon directory `dir` lists: none
    /// if it isn't there, or is in a format this build doesn't read, as a
    /// daemon of another version may write.
    pub(crate) fn lists(dir: &Path) -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let Ok(text) = fs::read(dir.join(UNSAVED)) else {
            return Vec::new();
        };
        let mut lines = text.split(|&b| b == b'\n');
        if lines.next() != Some(b"unsaved 1") {
            return Vec::new();
        }
        lines
            .filter(|l| l.starts_with(b"/"))
            .map(|l| PathBuf::from(OsStr::from_bytes(l)))
            .collect()
    }

    /// Removes it, if it's there.
    pub(crate) fn remove(&self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Removes a daemon's socket files left over as it drops: Neovim's, then the
/// daemon's own, and its `unsaved`. A Neovim that was stuck or killed leaves
/// its socket behind.
pub struct RemoveSockets<'a>(&'a Claimed);

impl Drop for RemoveSockets<'_> {
    fn drop(&mut self) {
        for file in [NVIM_SOCK, SOCK, UNSAVED] {
            let _ = fs::remove_file(self.0.dir.join(file));
        }
    }
}

/// Makes the socket at `path` this user's alone: mode 0600. Until then, its
/// directory, 0700, keeps others out.
fn owner_only(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

impl Drop for Claimed {
    fn drop(&mut self) {
        // unlocked outright: a child forked a moment ago shares the lock
        // until it execs
        // SAFETY: flock on an fd we own.
        unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Claims `name` in `base`: makes or reuses its directory, locks it, checks
/// nothing answers on its sockets, and cleans what a daemon before left
/// there, its `log` becoming `log.1`. A directory that is locked, or whose
/// sockets answer, is [`Error::Live`].
pub fn claim(base: &Base, name: &str) -> Result<Claimed, Error> {
    let dir = base.0.join(name);
    let io = |e| Error::Io(dir.clone(), e);
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(io(e)),
        _ => {}
    }
    let lock: OwnedFd = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&dir)
        .map_err(io)?
        .into();
    // SAFETY: flock on an fd we own.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::EWOULDBLOCK) => Error::Live(name.to_string()),
            _ => io(e),
        });
    }
    for sock in [SOCK, NVIM_SOCK] {
        if UnixStream::connect(dir.join(sock)).is_ok() {
            return Err(Error::Live(name.to_string()));
        }
    }
    // stale: a daemon ended here, cleanly or not
    for leftover in [SOCK, NVIM_SOCK, UNSAVED] {
        match fs::remove_file(dir.join(leftover)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io(e)),
            _ => {}
        }
    }
    match fs::rename(dir.join(LOG), dir.join(OLD_LOG)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io(e)),
        _ => {}
    }
    Ok(Claimed {
        name: name.to_string(),
        dir,
        base: base.clone(),
        lock,
    })
}

/// Claims `name` in `base`, or with `dedup` the first of `name`, `name-2`,
/// `name-3`, … that isn't live. Each name's path length is checked first.
pub fn claim_name(base: &Base, name: &str, dedup_it: bool) -> Result<Claimed, Error> {
    let mut n = 1;
    loop {
        let candidate = dedup(name, n);
        socket_path_len_check(&base.0, &candidate)?;
        match claim(base, &candidate) {
            Err(Error::Live(_)) if dedup_it && n < 10_000 => n += 1,
            got => return got,
        }
    }
}

/// For tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use crate::name::NAME;

    /// A new directory of a test's own, mode 0700, removed as it drops.
    pub(crate) struct Scratch(pub(crate) PathBuf);

    impl Scratch {
        pub(crate) fn new() -> Scratch {
            let template = std::env::temp_dir().join(format!("{NAME}-t.XXXXXX"));
            let mut bytes = template.into_os_string().into_encoded_bytes();
            bytes.push(0);
            // SAFETY: a writable, NUL-terminated template.
            assert!(!unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) }.is_null());
            bytes.pop();
            // SAFETY: mkdtemp keeps the bytes it was given, but the X's.
            Scratch(PathBuf::from(unsafe {
                OsString::from_encoded_bytes_unchecked(bytes)
            }))
        }

        /// Its path, left for the caller to remove.
        pub(crate) fn keep(self) -> String {
            let path = self.0.to_string_lossy().into_owned();
            std::mem::forget(self);
            path
        }

        /// It, as a base directory.
        pub(crate) fn base(&self) -> super::Base {
            super::Base::at(&self.0)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Scratch;
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn uid() -> u32 {
        // SAFETY: getuid can't fail.
        unsafe { libc::getuid() }
    }

    #[test]
    fn the_base_directory_is_made_private_and_refused_otherwise() {
        let root = Scratch::new();
        let base = base_dir(&root.0, uid()).unwrap().0;
        assert_eq!(root.0.join(format!("{NAME}-{}", uid())), base);
        let meta = fs::symlink_metadata(&base).unwrap();
        assert!(meta.is_dir());
        assert_eq!(0o700, meta.mode() & 0o7777);
        // again, as it is
        assert_eq!(base, base_dir(&root.0, uid()).unwrap().0);

        // open to others
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        let err = base_dir(&root.0, uid()).unwrap_err();
        assert_eq!(
            format!(
                "{} isn't a private directory (owner {}, mode 0755); set {}_TMPDIR to another \
                 place",
                base.display(),
                uid(),
                name::upper()
            ),
            err.to_string()
        );
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();

        // someone else's: this user's directory, checked as another's
        let other = uid() + 1;
        fs::create_dir(root.0.join(format!("{NAME}-{other}"))).unwrap();
        let err = base_dir(&root.0, other).unwrap_err();
        assert!(
            matches!(err, Error::NotPrivate { owner, .. } if owner == uid()),
            "{err}"
        );

        // a link, even to a private directory
        fs::remove_dir(root.0.join(format!("{NAME}-{other}"))).unwrap();
        std::os::unix::fs::symlink(&base, root.0.join(format!("{NAME}-{other}"))).unwrap();
        let err = base_dir(&root.0, other).unwrap_err();
        assert!(matches!(err, Error::NotPrivate { .. }), "{err}");
    }
}
