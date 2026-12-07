//! The hc core's JSON-RPC socket, as the built-in speaks it: JSON-RPC 2.0,
//! one JSON value a line, over the Unix socket `HC_TERMINAL_SOCKET` names,
//! held open for every request of one capability, which share one
//! deadline; a cleanup after it ran out has a connection of its own
//! ([`Core::again`]). A connection starts with `hello`, whose `generation`,
//! `version` and `methods` are kept: the built-in speaks generation 1, and
//! needs only the methods it calls. A reply's fields the built-in doesn't
//! read are ignored, as are lines that answer no request of its own, such
//! as event notifications.

use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::providers::builtin::Given;
use crate::providers::deadline::readable_by;
use crate::util::seconds;

/// The protocol generation the built-in speaks.
pub(super) const GENERATION: u64 = 1;

/// The most of one line read: a doc of a big window is well under it.
const MAX_LINE: usize = 16 << 20;

/// The hc core at a socket, with a connection open and the time its
/// requests have, all together.
pub(super) struct Core {
    socket: Vec<u8>,
    conn: UnixStream,
    /// What was read past the last line taken.
    pending: Vec<u8>,
    /// The last request's id.
    id: u64,
    time: Duration,
    due: Instant,
    hello: Hello,
}

/// What the core's `hello` said of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Hello {
    /// None if it didn't say.
    pub generation: Option<u64>,
    /// Such as `0.1.21`; `?` if it didn't say.
    pub version: String,
    pub methods: Vec<String>,
}

/// Why a request got no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refused {
    /// The core's own `error.data.kind`, such as `not_found`, when it
    /// answered with one.
    pub kind: Option<String>,
    /// Why, for stderr or a proof.
    pub why: String,
}

impl From<Refused> for String {
    fn from(r: Refused) -> String {
        r.why
    }
}

impl From<String> for Refused {
    fn from(why: String) -> Refused {
        Refused { kind: None, why }
    }
}

/// Why a reply, or a field the built-in needs in one, is no use.
pub(super) const UNREADABLE: &str = "the hc core's answer can't be read";

/// An hc terminal, as `terminal.get` and `terminal.kill` answer it: the
/// fields the built-in reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Terminal {
    /// Its address, such as `t7`: its terminal id.
    pub address: String,
    /// Its `state` is `live`, not `finished`.
    pub live: bool,
    /// The process it runs; None if it has none.
    pub pid: Option<u32>,
    /// Its `cols` and `rows`, the cells it has; None if it didn't say.
    pub size: Option<[u32; 2]>,
}

impl Terminal {
    fn of(record: &Value) -> Result<Terminal, Refused> {
        let address = record["address"].as_str().ok_or(UNREADABLE.to_string())?;
        let state = record["state"].as_str().ok_or(UNREADABLE.to_string())?;
        Ok(Terminal {
            address: address.into(),
            live: state == "live",
            pid: record["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
            size: cells(&record["cols"])
                .zip(cells(&record["rows"]))
                .map(|(c, r)| [c, r]),
        })
    }
}

impl Core {
    /// Connects to the core at `socket`, its requests having `time` from
    /// now, `hello` first; or why it can't.
    pub(super) fn connect(socket: &[u8], time: Duration) -> Result<Core, String> {
        let due = Instant::now() + time;
        let shown = String::from_utf8_lossy(socket);
        let conn = UnixStream::connect(OsStr::from_bytes(socket))
            .map_err(|e| format!("can't reach the hc core at {shown}: {e}"))?;
        let mut core = Core {
            socket: socket.to_vec(),
            conn,
            pending: Vec::new(),
            id: 0,
            time,
            due,
            hello: Hello {
                generation: None,
                version: "?".into(),
                methods: Vec::new(),
            },
        };
        let hello = core.call("hello", json!({}))?;
        core.hello = Hello {
            generation: hello["generation"].as_u64(),
            version: hello["version"].as_str().unwrap_or("?").into(),
            methods: hello["methods"]
                .as_array()
                .map(|ms| {
                    ms.iter()
                        .filter_map(|m| m.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        };
        Ok(core)
    }

    /// The core the choosing attach's `HC_TERMINAL_SOCKET` names,
    /// connected; or why there's none.
    pub(super) fn of(given: &Given, time: Duration) -> Result<Core, String> {
        match given.env("HC_TERMINAL_SOCKET") {
            Some(socket) if !socket.is_empty() => Core::connect(&socket, time),
            _ => Err(
                "HC_TERMINAL_SOCKET isn't set: the choosing attach isn't in the Herdr app".into(),
            ),
        }
    }

    /// When its requests' time runs out.
    pub(super) fn due(&self) -> Instant {
        self.due
    }

    /// What its `hello` said.
    pub(super) fn hello(&self) -> &Hello {
        &self.hello
    }

    /// Why the built-in can't speak to this core for `methods`, if it
    /// can't: another generation than [`GENERATION`], or a method its
    /// `hello` doesn't list, the first such named.
    pub(super) fn lacks(&self, methods: &[&str]) -> Option<String> {
        match self.hello.generation {
            Some(GENERATION) => {}
            Some(other) => {
                return Some(format!(
                    "the hc core speaks generation {other}; the built-in herdr-app speaks \
                     {GENERATION}"
                ));
            }
            None => return Some("the hc core's hello names no generation".into()),
        }
        methods
            .iter()
            .find(|m| !self.hello.methods.iter().any(|h| h == *m))
            .map(|m| format!("the hc core has no {m}"))
    }

    /// The `result` of request `method` with `params`, or why there's
    /// none.
    pub(super) fn call(&mut self, method: &str, params: Value) -> Result<Value, Refused> {
        self.id += 1;
        let id = self.id;
        let mut line =
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        line.push('\n');
        if Instant::now() >= self.due {
            return Err(self.late().into());
        }
        (&self.conn)
            .write_all(line.as_bytes())
            .map_err(|e| self.cant_reach(&e))?;
        loop {
            let line = self.line()?;
            let Ok(reply) = serde_json::from_slice::<Value>(&line) else {
                return Err(UNREADABLE.to_string().into());
            };
            if reply.get("id").and_then(Value::as_u64) == Some(id) {
                return result_of(&reply);
            }
            // a notification, or a reply to no request of ours
        }
    }

    /// `terminal.get` of terminal `id`.
    pub(super) fn terminal(&mut self, id: &str) -> Result<Terminal, Refused> {
        Terminal::of(&self.call("terminal.get", json!({ "terminal": id }))?)
    }

    /// `terminal.list`: every live terminal.
    pub(super) fn list(&mut self) -> Result<Vec<Terminal>, Refused> {
        let listed = self.call("terminal.list", json!({}))?;
        let terminals = listed["terminals"]
            .as_array()
            .ok_or(UNREADABLE.to_string())?;
        terminals.iter().map(Terminal::of).collect()
    }

    /// `terminal.kill` of terminal `id`: its record, finished.
    pub(super) fn kill(&mut self, id: &str) -> Result<Terminal, Refused> {
        Terminal::of(&self.call("terminal.kill", json!({ "terminal": id }))?)
    }

    /// The core's `terminal.keep` of terminal `id`: whether the core gives
    /// it a shell again after it's lost. Not `herdr-app`'s `terminal.keep
    /// {terminal, place}`, which shows a terminal in the window.
    pub(super) fn keep(&mut self, id: &str, keep: bool) -> Result<Terminal, Refused> {
        Terminal::of(&self.call("terminal.keep", json!({ "terminal": id, "keep": keep }))?)
    }

    /// The same core on a new connection, its requests having `time` from
    /// now: for cleaning up after this one's time ran out.
    pub(super) fn again(&self, time: Duration) -> Result<Core, String> {
        Core::connect(&self.socket, time)
    }

    /// The Herdr app's doc, `doc.get {name: "herdr-app"}`'s `value`:
    /// null if never written.
    pub(super) fn doc(&mut self) -> Result<Value, Refused> {
        let got = self.call("doc.get", json!({ "name": "herdr-app" }))?;
        got.get("value")
            .cloned()
            .ok_or_else(|| UNREADABLE.to_string().into())
    }

    /// The next line, without its newline, before the deadline.
    fn line(&mut self) -> Result<Vec<u8>, Refused> {
        let mut buf = [0u8; 16 << 10];
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let line = self.pending[..end].to_vec();
                self.pending.drain(..=end);
                return Ok(line);
            }
            if self.pending.len() > MAX_LINE {
                return Err(UNREADABLE.to_string().into());
            }
            if !readable_by(&self.conn, self.due).map_err(|e| self.cant_reach(&e))? {
                return Err(self.late().into());
            }
            match (&self.conn).read(&mut buf) {
                Ok(0) => return Err("the hc core closed the connection".to_string().into()),
                Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(self.cant_reach(&e).into()),
            }
        }
    }

    fn late(&self) -> String {
        format!("the hc core didn't answer in {} s", seconds(self.time))
    }

    fn cant_reach(&self, e: &std::io::Error) -> String {
        format!(
            "can't reach the hc core at {}: {e}",
            String::from_utf8_lossy(&self.socket)
        )
    }
}

/// A count of cells, `v`, if it is one.
fn cells(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// The `result` of `reply`, or why there's none: the core's own error,
/// or a reply that can't be read.
fn result_of(reply: &Value) -> Result<Value, Refused> {
    if let Some(error) = reply.get("error").filter(|e| e.is_object()) {
        let kind = error["data"]["kind"].as_str().map(String::from);
        let message = error["message"]
            .as_str()
            .map(String::from)
            .or_else(|| kind.clone())
            .ok_or(UNREADABLE.to_string())?;
        return Err(Refused {
            kind,
            why: format!("hc core: {message}"),
        });
    }
    match reply.get("result") {
        Some(result) if !result.is_null() => Ok(result.clone()),
        _ => Err(UNREADABLE.to_string().into()),
    }
}
