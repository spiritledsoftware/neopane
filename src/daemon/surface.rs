//! One pane's terminal.
//!
//! The terminal's buffer is a `Vec`, so nothing points into a Surface. It is
//! still handed around as a `Box<Surface>` (what `create` returns and a `Pane`
//! owns), which keeps a `Pane` small to move around in the `Panes` list.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

use super::backlog::Backlog;
use super::program_status::Wanted;
use super::program_status::relay::Written;
use super::terminal_io::{FdIo, RelayIo, TerminalIo};
use crate::attach::{End, Ending, Message, Size, Transport, UNDO_LIMIT};
use crate::nvim::forwarder::Forwarder;
use crate::screen::pane_view::PaneView;
use crate::term::modes;

/// What a frame drawn into the terminal's writer did, sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sent {
    /// The terminal took it all.
    All,
    /// Some waits for room in the terminal.
    Waiting,
}

pub(crate) struct Surface {
    /// How the terminal's bytes travel. Dropped first: under `fd`, closing
    /// the terminal before the helper socket.
    pub io: Box<dyn TerminalIo>,
    /// Closing it makes the helper exit, and Rex close the pane.
    pub helper_socket: UnixStream,
    /// What the helper sent that isn't a whole frame yet.
    pub helper_in: Vec<u8>,
    /// The frame being drawn. Write a frame, then `send_frame`.
    pub writer: Vec<u8>,
    pub view: PaneView,
    pub forwarder: Forwarder,
    /// Output the terminal hasn't taken yet.
    pub backlog: Backlog,
    /// It has a pane title (ADR 0006).
    titled: bool,
    /// The program status written to it (ADR 0021).
    program_status: Written,
    /// The undo bytes its helper was last sent, None if that `u` may have
    /// been dropped.
    undo_sent: Option<Vec<u8>>,
}

impl Surface {
    /// Takes over `helper_socket` and the terminal `tty` it handed over, of
    /// `size` as its hello says: the daemon never asks a terminal its size,
    /// nor sets its settings, which are the helper's (ADR 0013).
    pub(crate) fn create(helper_socket: UnixStream, tty: RawFd, size: Size) -> Box<Surface> {
        // SAFETY: the caller hands the fd over.
        let tty = unsafe { OwnedFd::from_raw_fd(tty) };
        Surface::with_io(helper_socket, Box::new(FdIo { tty }), size)
    }

    /// Takes over an accepted attach's `helper_socket` and its terminal of
    /// `size`, as `transport` carries it: `tty`, the terminal handed over,
    /// under `fd`, which `attach_conn::check_terminal` makes sure came.
    pub(crate) fn for_attach(
        helper_socket: UnixStream,
        transport: Transport,
        tty: Option<OwnedFd>,
        size: Size,
    ) -> Box<Surface> {
        match (transport, tty) {
            (Transport::Fd, Some(tty)) => Surface::create(helper_socket, tty.into_raw_fd(), size),
            (Transport::Fd, None) => panic!("an fd attach without its terminal was taken"),
            // a file sent along all the same is closed: the relay doesn't use it
            (Transport::Relay, _) => Surface::relayed(helper_socket, size),
        }
    }

    /// Takes over `helper_socket`, which relays a terminal of `size`.
    pub(crate) fn relayed(helper_socket: UnixStream, size: Size) -> Box<Surface> {
        Surface::with_io(helper_socket, Box::new(RelayIo), size)
    }

    fn with_io(helper_socket: UnixStream, io: Box<dyn TerminalIo>, size: Size) -> Box<Surface> {
        Box::new(Surface {
            io,
            helper_socket,
            helper_in: Vec::new(),
            writer: modes::EDITOR_ON.as_bytes().to_vec(),
            view: PaneView::init(u32::from(size.cols), u32::from(size.rows)),
            forwarder: Forwarder {
                ctrl_q_quits: false,
                send_focus: false,
                ..Forwarder::default()
            },
            backlog: Backlog::default(),
            titled: false,
            program_status: Written::default(),
            // as the accept sent them
            undo_sent: Some(modes::undo()),
        })
    }

    /// Ends the attach as `ending`, with `message` for the helper, and
    /// closes the terminal and the helper socket. What waits is dropped
    /// (see `TerminalIo::end`), and nothing more is written to the
    /// terminal. The helper then undoes what the daemon wrote and restores
    /// the terminal.
    pub(crate) fn destroy(self: Box<Surface>, ending: Ending, message: &str) {
        self.end_with(End::ending(ending, message, false));
    }

    /// `destroy`, telling the helper `end`.
    pub(crate) fn end_with(self: Box<Surface>, end: End) {
        self.io.end(&self.helper_socket, &self.backlog, end);
        // the terminal's fd and the helper socket are closed as `self` drops
    }

    /// The window that fits the pane, less the `msg_rows` at the bottom kept for
    /// Neovim's messages and command line ('cmdheight'). Never empty.
    pub(crate) fn window_size(&self, msg_rows: u32) -> [u32; 2] {
        window_fitting(self.view.cols, self.view.rows, msg_rows)
    }

    /// Sends the frame drawn into the writer, without waiting for the
    /// terminal to take it. An error means the terminal is gone.
    pub(crate) fn send_frame(&mut self) -> std::io::Result<Sent> {
        self.io.wrap(&mut self.writer);
        let fd = self.output_fd();
        self.backlog.send(fd, &mut self.writer)?;
        Ok(if self.backlog.is_empty() {
            Sent::All
        } else {
            Sent::Waiting
        })
    }

    /// Writes pane title `title` into the terminal, its own title saved
    /// first (ADR 0006), and tells the helper the undo bytes that put it
    /// back, in a new `u` sent before it (#91 decision 6). Never waits,
    /// as `send_frame`.
    pub(crate) fn write_title(&mut self, title: &str) -> std::io::Result<Sent> {
        self.titled = true;
        self.send_with_undo(&modes::set_title(title))
    }

    /// Writes the reports that bring the program status the terminal holds
    /// to `wanted` (ADR 0021), outside any frame, and a new `u` before
    /// them if the undo bytes change. None if nothing changed. Never
    /// waits, as `send_frame`.
    pub(crate) fn write_program_status(
        &mut self,
        wanted: &Wanted,
    ) -> std::io::Result<Option<Sent>> {
        let reports = self.program_status.update(wanted);
        // the undo bytes change only with what the terminal holds, which
        // changes only by a report
        if reports.is_empty() && self.undo_sent.is_some() {
            return Ok(None);
        }
        self.send_with_undo(&reports).map(Some)
    }

    /// The program status the terminal holds.
    #[cfg(test)]
    pub(crate) fn program_status_held(&self) -> &Wanted {
        self.program_status.held()
    }

    /// Frames were dropped, and with them perhaps program status reports
    /// and a `u`: both are written again in full next.
    pub(crate) fn program_status_dropped(&mut self) {
        self.program_status.forget();
        self.undo_sent = None;
    }

    /// The undo bytes for what the daemon wrote to the terminal: the modes,
    /// then the title if it has one, then the program status. A program
    /// status whose clears don't fit the `u`'s limit is cleared whole.
    fn undo(&self) -> Vec<u8> {
        let base = modes::undo_of(self.titled, b"");
        let clears = self
            .program_status
            .clears(UNDO_LIMIT.saturating_sub(base.len()));
        modes::undo_of(self.titled, &clears)
    }

    /// Writes `bytes`, after a `u` with the undo bytes if they changed.
    fn send_with_undo(&mut self, bytes: &[u8]) -> std::io::Result<Sent> {
        let undo = self.undo();
        let mut out = Vec::new();
        if self.undo_sent.as_ref() != Some(&undo) {
            let u = Message::Undo(undo.clone())
                .encode()
                .expect("the undo bytes fit a `u`");
            self.io.send_undo(&self.helper_socket, &u, &mut out);
            self.undo_sent = Some(undo);
        }
        self.writer.extend_from_slice(bytes);
        self.io.wrap(&mut self.writer);
        out.append(&mut self.writer);
        let fd = self.output_fd();
        self.backlog.send(fd, &mut out)?;
        Ok(if self.backlog.is_empty() {
            Sent::All
        } else {
            Sent::Waiting
        })
    }

    /// The helper socket's fd, for the event loop.
    pub(crate) fn helper_fd(&self) -> RawFd {
        self.helper_socket.as_raw_fd()
    }

    /// The fd output goes to, watched for room while some waits.
    pub(crate) fn output_fd(&self) -> RawFd {
        self.io.output_fd(self.helper_fd())
    }
}

/// `Surface::window_size` for a pane of `cols` x `rows`, one that may not exist yet.
/// The only place the rule is.
pub(crate) fn window_fitting(cols: u32, rows: u32, msg_rows: u32) -> [u32; 2] {
    [cols.max(1), rows.saturating_sub(msg_rows).max(1)]
}

/// `cols` x `rows`, as a hello gives a size.
#[cfg(test)]
pub(crate) fn cells(cols: u16, rows: u16) -> Size {
    Size {
        cols,
        rows,
        px: None,
    }
}

#[cfg(test)]
pub(crate) use crate::term::terminal::open_pty;

#[cfg(test)]
impl Surface {
    /// A surface over a throwaway pty of `cols` x `rows`, for tests of what
    /// holds one. Nothing reads what it draws.
    pub(crate) fn for_test(cols: u32, rows: u32) -> Box<Surface> {
        // a terminal that takes every frame, so drawing never hangs it up
        let null = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .unwrap();
        let (socket, _other) = UnixStream::pair().unwrap();
        let tty = std::os::fd::IntoRawFd::into_raw_fd(null);
        let mut surface = Surface::create(socket, tty, cells(cols as u16, rows as u16));
        surface.writer.clear();
        surface.view = PaneView::init(cols, rows);
        surface
    }
}
