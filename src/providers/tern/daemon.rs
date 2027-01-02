//! Unix socket client for a Tern daemon (`TERN_PANE_SOCKET`, scoped to
//! `TERN_WINDOW_KEY`).
//!
//! Each frame is a 4-byte little-endian length prefix followed by a proto3
//! `Request` or `Reply`. One connection serves every request of a
//! capability under a shared deadline; [`Daemon::again`] opens a fresh
//! connection for cleanup after a timeout or error.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use super::Failure;
use super::proto::{
    self, Event, Inspect, LayoutSwapped, PROTOCOL, ProcessReply, Reply, Spawn, Welcome,
};
use crate::providers::builtin::Given;
use crate::providers::deadline::readable_by;
use crate::util::seconds;

/// Maximum frame payload accepted from the daemon (matches Tern's 256 MiB
/// cap, bounded further here since a layout inspect never needs 256 MiB).
const MAX_FRAME: usize = 32 << 20;

/// Connected `ClientKind::Cli` client to a Tern daemon for one Tern window.
pub(super) struct Daemon {
    socket: Vec<u8>,
    window: String,
    conn: UnixStream,
    next_id: u64,
    alloc_id: u64,
    time: Duration,
    due: Instant,
    welcome: Welcome,
    /// Events received while waiting for a request's reply.
    queued_events: VecDeque<Event>,
    /// `Reply::Failed` messages received before an `Inspect` fence.
    failed: Vec<(u64, String)>,
}

impl Daemon {
    /// Connects to the Tern daemon at `socket` for `window`, exchanges
    /// `Hello`/`Welcome`, and returns the connection; or why it failed.
    pub(super) fn connect(socket: &[u8], window: &str, time: Duration) -> Result<Daemon, String> {
        let due = Instant::now() + time;
        let shown = String::from_utf8_lossy(socket);
        let conn = UnixStream::connect(OsStr::from_bytes(socket))
            .map_err(|e| format!("can't reach the Tern daemon at {shown}: {e}"))?;
        let mut daemon = Daemon {
            socket: socket.to_vec(),
            window: window.to_string(),
            conn,
            next_id: 0,
            alloc_id: 0,
            time,
            due,
            welcome: Welcome {
                ids: 0,
                version: 0,
                build: None,
            },
            queued_events: VecDeque::new(),
            failed: Vec::new(),
        };
        daemon.send(&proto::encode_hello(PROTOCOL, window))?;
        loop {
            match daemon.read_reply(Some(due))? {
                Reply::Welcome(welcome) => {
                    daemon.alloc_id = welcome.ids;
                    daemon.welcome = welcome;
                    return Ok(daemon);
                }
                Reply::Error { error, .. } => return Err(error),
                Reply::Event(ev) => daemon.queued_events.push_back(ev),
                _ => {}
            }
        }
    }

    /// Connects using the choosing attach's `TERN_PANE_SOCKET` and
    /// `TERN_WINDOW_KEY`, enforcing protocol level `>= 87` (exiting 69 if
    /// below).
    pub(super) fn ready(given: &Given, time: Duration) -> Result<Daemon, Failure> {
        let daemon = Daemon::of(given, time)?;
        if let Some(why) = daemon.below_floor() {
            return Err(Failure::Unsupported(why));
        }
        Ok(daemon)
    }

    /// Connects using the choosing attach's `TERN_PANE_SOCKET` and
    /// `TERN_WINDOW_KEY`.
    pub(super) fn of(given: &Given, time: Duration) -> Result<Daemon, String> {
        let socket = match given.env("TERN_PANE_SOCKET") {
            Some(s) if !s.is_empty() => s,
            _ => {
                return Err("TERN_PANE_SOCKET isn't set: the choosing attach isn't in Tern".into());
            }
        };
        let window = match given.env("TERN_WINDOW_KEY") {
            Some(w) => {
                String::from_utf8(w).map_err(|_| "TERN_WINDOW_KEY isn't valid UTF-8".to_string())?
            }
            None => {
                return Err(
                    "TERN_WINDOW_KEY isn't set: the choosing attach isn't in a Tern window".into(),
                );
            }
        };
        Daemon::connect(&socket, &window, time)
    }

    /// Opens a fresh connection to the same daemon and window with `time`.
    pub(super) fn again(&self, time: Duration) -> Result<Daemon, String> {
        Daemon::connect(&self.socket, &self.window, time)
    }

    /// What `Reply.Welcome` reported.
    pub(super) fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Checks whether the daemon meets the [`PROTOCOL`] floor, returning
    /// why it doesn't if below.
    pub(super) fn below_floor(&self) -> Option<String> {
        if self.welcome.version >= PROTOCOL {
            return None;
        }
        match &self.welcome.build {
            Some(build) if !build.is_empty() => Some(format!(
                "Tern daemon protocol level {} (build {build}) is older than {PROTOCOL} (Tern v1.0.0)",
                self.welcome.version
            )),
            _ => Some(format!(
                "Tern daemon protocol level {} is older than {PROTOCOL} (Tern v1.0.0)",
                self.welcome.version
            )),
        }
    }

    /// When this connection's deadline expires.
    pub(super) fn due(&self) -> Instant {
        self.due
    }

    /// Allocates the next unique Tern pane/tab/split id from `Welcome.ids`.
    pub(super) fn alloc_id(&mut self) -> Result<u64, String> {
        let id = self.alloc_id;
        if id == 0 {
            return Err("the Tern daemon gave no id block in Welcome".into());
        }
        self.alloc_id = self
            .alloc_id
            .checked_add(1)
            .ok_or("Tern id block exhausted")?;
        Ok(id)
    }

    /// Sends request frame `encode(id)`, for a fresh request id, and waits
    /// until `due` for the reply `take` accepts; records `Failed` replies
    /// and queues events met meanwhile.
    fn request<T>(
        &mut self,
        due: Instant,
        encode: impl FnOnce(u64) -> Vec<u8>,
        mut take: impl FnMut(u64, Reply) -> Option<T>,
    ) -> Result<T, String> {
        let id = self.next_req_id();
        self.send(&encode(id))?;
        loop {
            match self.read_reply(Some(due))? {
                Reply::Error { id: eid, error } if eid == id => return Err(error),
                Reply::Failed { pane, error } => self.failed.push((pane, error)),
                Reply::Event(ev) => self.queued_events.push_back(ev),
                other => {
                    if let Some(value) = take(id, other) {
                        return Ok(value);
                    }
                }
            }
        }
    }

    /// Sends `Request::Inspect` and waits for its matching reply within
    /// `due` (defaults to the connection's deadline).
    pub(super) fn inspect_by(&mut self, due: Instant) -> Result<Inspect, String> {
        self.request(due, proto::encode_inspect, |id, reply| match reply {
            Reply::Inspect(insp) if insp.id == id => Some(insp),
            _ => None,
        })
    }

    /// Sends `Request::Inspect` within the connection's deadline.
    pub(super) fn inspect(&mut self) -> Result<Inspect, String> {
        self.inspect_by(self.due)
    }

    /// Sends `Request::Process` for `pane` within the connection's deadline.
    pub(super) fn process(&mut self, pane: u64) -> Result<ProcessReply, String> {
        let due = self.due;
        self.request(
            due,
            |id| proto::encode_process(id, pane),
            |id, reply| match reply {
                Reply::Process(proc) if proc.id == id => Some(proc),
                _ => None,
            },
        )
    }

    /// Sends `Request::Spawn` (no direct reply; follow with [`Self::inspect`]
    /// as a fence and call [`Self::take_failed`]).
    pub(super) fn spawn(&mut self, spawn: &Spawn<'_>) -> Result<(), String> {
        self.send(&proto::encode_spawn(spawn))
    }

    /// Takes a recorded `Reply::Failed` for `pane`, if one arrived before
    /// the last fence.
    pub(super) fn take_failed(&mut self, pane: u64) -> Option<String> {
        let pos = self.failed.iter().position(|(p, _)| *p == pane)?;
        Some(self.failed.remove(pos).1)
    }

    /// Sends `Request::SwapLayout` and waits for its matching
    /// `Reply::LayoutSwapped`.
    pub(super) fn swap_layout(&mut self, base: u64, json: &str) -> Result<LayoutSwapped, String> {
        let due = self.due;
        self.request(
            due,
            |id| proto::encode_swap_layout(id, base, json),
            |id, reply| match reply {
                Reply::LayoutSwapped(swapped) if swapped.id == id => Some(swapped),
                _ => None,
            },
        )
    }

    /// Sends idempotent `Request::Kill` for `pane`.
    pub(super) fn kill(&mut self, pane: u64) -> Result<(), String> {
        self.send(&proto::encode_kill(pane))
    }

    /// Sends `Request::Subscribe` for the event bitmask `mask`.
    pub(super) fn subscribe(&mut self, mask: u32) -> Result<(), String> {
        self.send(&proto::encode_subscribe(mask))
    }

    /// Returns the next buffered or incoming event, blocking without a
    /// deadline while waiting for the Tern daemon.
    pub(super) fn next_event(&mut self) -> Result<Event, String> {
        if let Some(ev) = self.queued_events.pop_front() {
            return Ok(ev);
        }
        loop {
            match self.read_reply(None)? {
                Reply::Event(ev) => return Ok(ev),
                Reply::Failed { pane, error } => self.failed.push((pane, error)),
                _ => {}
            }
        }
    }

    /// Peeks at the next buffered event without removing it.
    pub(super) fn peek_event(&self) -> Option<&Event> {
        self.queued_events.front()
    }

    /// Pops any event already buffered without blocking.
    pub(super) fn try_pop_event(&mut self) -> Option<Event> {
        self.queued_events.pop_front()
    }

    fn next_req_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn send(&mut self, payload: &[u8]) -> Result<(), String> {
        let len = u32::try_from(payload.len()).map_err(|_| "Tern request frame too large")?;
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(payload);
        self.conn
            .write_all(&frame)
            .map_err(|e| format!("writing to the Tern daemon failed: {e}"))
    }

    fn read_reply(&mut self, due: Option<Instant>) -> Result<Reply, String> {
        let mut header = [0u8; 4];
        self.read_exact_by(&mut header, due)?;
        let len = u32::from_le_bytes(header) as usize;
        if len > MAX_FRAME {
            return Err(format!("Tern daemon frame too large ({len} bytes)"));
        }
        let mut payload = vec![0u8; len];
        self.read_exact_by(&mut payload, due)?;
        proto::decode_reply(&payload)
    }

    fn read_exact_by(&mut self, mut dst: &mut [u8], due: Option<Instant>) -> Result<(), String> {
        while !dst.is_empty() {
            if let Some(due) = due {
                let ready = readable_by(&self.conn, due)
                    .map_err(|e| format!("waiting on the Tern daemon failed: {e}"))?;
                if !ready {
                    return Err(format!(
                        "the Tern daemon didn't answer within {} s",
                        seconds(self.time)
                    ));
                }
            }
            match self.conn.read(dst) {
                Ok(0) => return Err("the Tern daemon closed the connection".into()),
                Ok(n) => dst = &mut dst[n..],
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("reading from the Tern daemon failed: {e}")),
            }
        }
        Ok(())
    }
}
