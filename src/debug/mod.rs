pub mod events;
pub mod keys;
pub mod latency;
pub(crate) mod pane_host;
pub mod panes;
pub mod relay;
pub mod rex;
pub mod tui;

use std::io;
use std::os::fd::RawFd;

/// The debug commands are a top layer: any error will do.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// What reading terminal `fd` into a buffer came to.
pub(crate) enum Input {
    /// `0` at end of input; `n` bytes read otherwise.
    Read(usize),
    /// A signal interrupted the read: look again at what else is ready.
    Interrupted,
}

/// Reads from terminal `fd` into `buf`, catching a signal's interruption.
pub(crate) fn read_input(fd: RawFd, buf: &mut [u8]) -> Result<Input> {
    // SAFETY: `buf` is valid for `buf.len()` bytes.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if n < 0 {
        if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            return Ok(Input::Interrupted);
        }
        return Err(io::Error::other("ReadFailed").into());
    }
    Ok(Input::Read(n as usize))
}
