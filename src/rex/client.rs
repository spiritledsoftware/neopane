//! A Rex control connection: a WebSocket on the server's Unix socket
//! carrying JSON requests, responses and events. The caller's loop reads;
//! see `read` and `next`.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;

use serde_json::{Value, json};

use super::web_socket::{self, Close, Opcode, WebSocket};

pub(crate) const PROTOCOL: &str = "rex.control.v1";
pub(crate) const API_REVISION: i64 = 7;

/// What can go wrong on the connection.
#[derive(Debug)]
pub(crate) enum ClientError {
    NotUnixUrl,
    NameTooLong,
    ResponseTooLarge,
    ConnectionClosed,
    NotWelcome,
    BadProtocol,
    BadMessage,
    MessageTooLarge,
    /// A handshake or framing error.
    WebSocket(web_socket::Error),
    Json(serde_json::Error),
    Io(std::io::Error),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::WebSocket(e) => write!(f, "{e}"),
            ClientError::Json(e) => write!(f, "{e}"),
            ClientError::Io(e) => write!(f, "{e}"),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<web_socket::Error> for ClientError {
    fn from(e: web_socket::Error) -> Self {
        ClientError::WebSocket(e)
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self {
        ClientError::Json(e)
    }
}

impl From<std::io::Error> for ClientError {
    fn from(e: std::io::Error) -> Self {
        ClientError::Io(e)
    }
}

/// A Rex control connection.
///
/// It connects without blocking (`start`): the upgrade, hello and welcome
/// are steps taken as Rex answers, in `read`. Every write goes through an
/// outgoing buffer, sent as the socket takes it (`flush`); requests made
/// before the welcome are held until it comes.
pub(crate) struct Client {
    pub stream: UnixStream,
    pub ws: WebSocket,
    /// Request ids are this counter as strings.
    pub next_id: u64,
    /// The server's `limits.max_message_bytes`.
    pub max_message: usize,
    /// The server's API revision, as its welcome said.
    pub api_revision: i64,
    /// Scratch for building outgoing JSON.
    pub out: Vec<u8>,
    /// Scratch for building outgoing frames.
    pub frame: Vec<u8>,
    /// Upgraded, and no close frame sent yet.
    pub open: bool,
    /// Bytes the socket hasn't taken yet.
    outgoing: Vec<u8>,
    /// Frames made before the welcome, sent once it comes.
    held: Vec<u8>,
    greeting: Greeting,
}

/// How far the handshake has come.
enum Greeting {
    /// The upgrade request is sent: the response's head so far.
    Upgrading {
        key: web_socket::Key,
        head: Vec<u8>,
        client_name: String,
    },
    /// The hello is sent.
    Hello,
    Welcomed,
}

/// A message from the server. (Owned, not slices of the parsed JSON, so the
/// caller can keep using the client while it handles one.)
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Message {
    Response(Response),
    Event(Event),
    /// The server closed the connection.
    Closed(Close),
}

/// A response's outcome: the value, or the error. (Not named `Result`, so it
/// doesn't hide `std::result::Result`.)
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ResponseResult {
    Ok(Value),
    Err(Error),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Response {
    pub id: u64,
    pub seq: i64,
    pub result: ResponseResult,
}

/// Rex's answer to a request that it refused.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Error {
    pub code: String,
    pub message: String,
    pub status: i64,
}

/// A server event, or a session event unwrapped from `session_event`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Event {
    pub seq: i64,
    /// Set for session events.
    pub session_id: Option<String>,
    pub name: String,
    /// `Value::Null` when the event has no fields.
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Welcome {
    pub max_message_bytes: usize,
    pub api_revision: i64,
}

/// One read from a socket, retrying when a signal interrupts it.
fn read_fd(mut stream: &UnixStream, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match stream.read(buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

impl Client {
    /// A client on a stream that has already been upgraded, welcomed
    /// with the default limits. (For tests, which talk over a socket pair.)
    pub(crate) fn from_stream(stream: UnixStream) -> Client {
        Client {
            stream,
            ws: WebSocket::default(),
            next_id: 1,
            max_message: 65536,
            api_revision: API_REVISION,
            out: Vec::new(),
            frame: Vec::new(),
            open: true,
            outgoing: Vec::new(),
            held: Vec::new(),
            greeting: Greeting::Welcomed,
        }
    }

    /// Connects to `server_url` (`REX_SERVER`), then exchanges hello and welcome,
    /// as the client `client_name`. Blocks until welcomed.
    pub(crate) fn connect(server_url: &str, client_name: &str) -> Result<Client, ClientError> {
        Client::upgrade_and_greet(connect_to(server_url)?, client_name)
    }

    /// Upgrades `stream`, a new connection to Rex, then exchanges hello and
    /// welcome as the client `client_name`. Blocks until welcomed.
    fn upgrade_and_greet(stream: UnixStream, client_name: &str) -> Result<Client, ClientError> {
        let mut me = Client::greet(stream, client_name)?;
        while !me.welcomed() {
            if !me.read()? {
                return Err(ClientError::ConnectionClosed);
            }
        }
        Ok(me)
    }

    /// Starts upgrading `stream`, a new connection to Rex, as the client
    /// `client_name`, without blocking: `read` takes the next steps as Rex
    /// answers, and requests wait for the welcome.
    pub(crate) fn start(stream: UnixStream, client_name: &str) -> Result<Client, ClientError> {
        stream.set_nonblocking(true)?;
        Client::greet(stream, client_name)
    }

    /// Sends the upgrade request on `stream`.
    fn greet(stream: UnixStream, client_name: &str) -> Result<Client, ClientError> {
        let key = web_socket::new_key();
        let mut me = Client::from_stream(stream);
        // not upgraded yet: nothing to close
        me.open = false;
        // any host works on the Unix socket
        web_socket::write_request(
            &mut me.outgoing,
            "localhost",
            "/api/control",
            PROTOCOL,
            &key,
        );
        me.greeting = Greeting::Upgrading {
            key,
            head: Vec::new(),
            client_name: client_name.to_string(),
        };
        me.flush()?;
        Ok(me)
    }

    /// Whether the welcome has come: requests go out as they're made.
    pub(crate) fn welcomed(&self) -> bool {
        matches!(self.greeting, Greeting::Welcomed)
    }

    /// The socket, for the caller's loop to watch.
    pub(crate) fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }

    /// Sends a request and returns its id. A None `payload` is left out.
    pub(crate) fn request(
        &mut self,
        method: &str,
        payload: Option<&Value>,
    ) -> Result<u64, ClientError> {
        let id = self.next_id;
        self.next_id += 1;

        // {"type":"request","id":"<id>","method":..., "payload":...}
        self.out.clear();
        self.out.extend_from_slice(
            format!("{{\"type\":\"request\",\"id\":\"{id}\",\"method\":").as_bytes(),
        );
        serde_json::to_writer(&mut self.out, method)?;
        if let Some(payload) = payload {
            self.out.extend_from_slice(b",\"payload\":");
            serde_json::to_writer(&mut self.out, payload)?;
        }
        self.out.push(b'}');

        // the server closes the connection on a request over its limit
        if self.out.len() > self.max_message {
            return Err(ClientError::MessageTooLarge);
        }
        self.frame.clear();
        web_socket::write_frame(&mut self.frame, Opcode::Text, &self.out);
        if self.welcomed() {
            self.outgoing.extend_from_slice(&self.frame);
            self.flush()?;
        } else {
            self.held.extend_from_slice(&self.frame);
        }
        Ok(id)
    }

    /// Queues a frame ahead of anything held for the welcome, and sends
    /// what the socket takes.
    fn send_now(&mut self, opcode: Opcode, payload: &[u8]) -> Result<(), ClientError> {
        self.frame.clear();
        web_socket::write_frame(&mut self.frame, opcode, payload);
        self.outgoing.extend_from_slice(&self.frame);
        self.flush()
    }

    /// Sends what the socket takes of the outgoing bytes; the rest waits
    /// for room (`wants_write`).
    pub(crate) fn flush(&mut self) -> Result<(), ClientError> {
        while !self.outgoing.is_empty() {
            match (&self.stream).write(&self.outgoing) {
                Ok(0) => return Err(ClientError::ConnectionClosed),
                Ok(n) => {
                    self.outgoing.drain(..n);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    /// Whether bytes wait for room on the socket.
    pub(crate) fn wants_write(&self) -> bool {
        !self.outgoing.is_empty()
    }

    /// One read from the socket, and the handshake's next steps, if it's
    /// still going. False when the server hung up; true, with nothing read,
    /// when there was nothing to read.
    pub(crate) fn read(&mut self) -> Result<bool, ClientError> {
        let mut buf = [0u8; 16384];
        let n = match read_fd(&self.stream, &mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if n == 0 {
            return Ok(false);
        }
        match &mut self.greeting {
            Greeting::Upgrading { head, .. } => head.extend_from_slice(&buf[..n]),
            _ => self.ws.feed(&buf[..n]),
        }
        self.advance()?;
        Ok(true)
    }

    /// Takes the handshake's next steps with what was read: the upgrade's
    /// response, then the welcome, once each is whole.
    fn advance(&mut self) -> Result<(), ClientError> {
        if let Greeting::Upgrading {
            key,
            head,
            client_name,
        } = &mut self.greeting
        {
            let Some(end) = web_socket::head_end(head) else {
                if head.len() > 4096 {
                    return Err(ClientError::ResponseTooLarge);
                }
                return Ok(());
            };
            web_socket::check_response(&head[..end], key, PROTOCOL)?;
            self.open = true;
            let rest = head.split_off(end);
            let hello = serde_json::to_vec(&json!({
                "type": "hello",
                "api_revision": API_REVISION,
                "client": { "kind": "other", "name": client_name },
            }))?;
            self.ws.feed(&rest);
            self.greeting = Greeting::Hello;
            self.send_now(Opcode::Text, &hello)?;
        }
        if !matches!(self.greeting, Greeting::Hello) {
            return Ok(());
        }
        let welcome = loop {
            match self.ws.next()? {
                None => return Ok(()),
                Some(web_socket::Message::Text(t)) => {
                    let root: Value = serde_json::from_str(t)?;
                    break parse_welcome(&root)?;
                }
                Some(web_socket::Message::Close(_)) => return Err(ClientError::ConnectionClosed),
                Some(_) => {}
            }
        };
        self.max_message = welcome.max_message_bytes;
        self.api_revision = welcome.api_revision;
        self.ws.max_message = welcome.max_message_bytes;
        self.greeting = Greeting::Welcomed;
        let held = std::mem::take(&mut self.held);
        self.outgoing.extend_from_slice(&held);
        self.flush()
    }

    /// The next message read, or None until more is read, or before the
    /// welcome. Answers pings and skips unknown types.
    #[allow(clippy::should_implement_trait)]
    pub(crate) fn next(&mut self) -> Result<Option<Message>, ClientError> {
        if !self.welcomed() {
            return Ok(None);
        }
        loop {
            let Some(m) = self.ws.next()? else {
                return Ok(None);
            };
            let pong = match m {
                web_socket::Message::Ping(p) => p.to_vec(),
                web_socket::Message::Pong(_) => continue,
                web_socket::Message::Close(c) => {
                    let c = c.clone();
                    if self.open {
                        // echo the code, as RFC 6455 asks
                        self.close_with(c.code.unwrap_or(1000));
                    }
                    return Ok(Some(Message::Closed(c)));
                }
                web_socket::Message::Text(t) => {
                    let root: Value = serde_json::from_str(t)?;
                    match parse_message(&root)? {
                        Some(msg) => return Ok(Some(msg)),
                        None => continue,
                    }
                }
            };
            self.send_now(Opcode::Pong, &pong)?;
        }
    }

    /// Sends a close frame with `code`, as far as the socket takes it now.
    fn close_with(&mut self, code: u16) {
        self.open = false;
        self.frame.clear();
        web_socket::write_close(&mut self.frame, code);
        self.outgoing.extend_from_slice(&self.frame);
        let _ = self.flush();
    }
}

/// A new connection to the server at `server_url`, a `unix://` URL.
pub(crate) fn connect_to(server_url: &str) -> Result<UnixStream, ClientError> {
    let mut path_buf = [0u8; 256];
    let path = socket_path(server_url, &mut path_buf)?;
    Ok(UnixStream::connect(Path::new(
        std::ffi::OsStr::from_bytes(path),
    ))?)
}

/// Sends a close frame, then closes the socket (as the stream drops).
impl Drop for Client {
    fn drop(&mut self) {
        if self.open {
            self.close_with(1000);
        }
    }
}

/// The path in a `unix://` URL, percent-decoded into `buf`.
pub(crate) fn socket_path<'a>(url: &str, buf: &'a mut [u8]) -> Result<&'a [u8], ClientError> {
    let scheme = "unix://";
    let Some(encoded) = url.strip_prefix(scheme) else {
        return Err(ClientError::NotUnixUrl);
    };
    let encoded = encoded.as_bytes();
    if encoded.len() > buf.len() {
        return Err(ClientError::NameTooLong);
    }
    // decode `%XX`; anything else is kept as is
    let mut n = 0;
    let mut i = 0;
    while i < encoded.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if encoded[i] == b'%'
            && i + 2 < encoded.len()
            && let (Some(hi), Some(lo)) = (hex(encoded[i + 1]), hex(encoded[i + 2]))
        {
            buf[n] = (hi * 16 + lo) as u8;
            i += 3;
        } else {
            buf[n] = encoded[i];
            i += 1;
        }
        n += 1;
    }
    Ok(&buf[..n])
}

pub(crate) fn parse_welcome(root: &Value) -> Result<Welcome, ClientError> {
    if !eql(get_str(root, "type"), "welcome") {
        return Err(ClientError::NotWelcome);
    }
    if !eql(get_str(root, "protocol"), PROTOCOL) {
        return Err(ClientError::BadProtocol);
    }
    let Some(max) = get_int(get(root, "limits"), "max_message_bytes") else {
        return Err(ClientError::NotWelcome);
    };
    if max < 65536 {
        return Err(ClientError::NotWelcome);
    }
    Ok(Welcome {
        max_message_bytes: max as usize,
        api_revision: get_int(root, "api_revision").unwrap_or(0),
    })
}

/// A response or event, or None for a type we don't know.
pub(crate) fn parse_message(root: &Value) -> Result<Option<Message>, ClientError> {
    let Some(kind) = get_str(root, "type") else {
        return Err(ClientError::BadMessage);
    };
    if kind == "response" {
        let Some(id_str) = get_str(root, "id") else {
            return Err(ClientError::BadMessage);
        };
        // not one of ours
        let Ok(id) = id_str.parse::<u64>() else {
            return Ok(None);
        };
        let seq = get_int(root, "seq").unwrap_or(0);
        if let Some(e @ Value::Object(_)) = get(root, "error") {
            return Ok(Some(Message::Response(Response {
                id,
                seq,
                result: ResponseResult::Err(Error {
                    code: get_str(e, "code").unwrap_or("").to_string(),
                    message: get_str(e, "message").unwrap_or("").to_string(),
                    status: get_int(e, "status").unwrap_or(0),
                }),
            })));
        }
        return Ok(Some(Message::Response(Response {
            id,
            seq,
            result: ResponseResult::Ok(get(root, "payload").cloned().unwrap_or(Value::Null)),
        })));
    }
    if kind == "event" {
        let seq = get_int(root, "seq").unwrap_or(0);
        let Some(mut event) = get(root, "payload") else {
            return Err(ClientError::BadMessage);
        };
        let Some(mut name) = get_str(event, "type") else {
            return Err(ClientError::BadMessage);
        };
        let mut session_id = None;
        if name == "session_event" {
            let inner = get(event, "payload");
            session_id = get_str(inner, "session_id");
            let Some(e) = get(inner, "event") else {
                return Err(ClientError::BadMessage);
            };
            event = e;
            let Some(n) = get_str(event, "type") else {
                return Err(ClientError::BadMessage);
            };
            name = n;
        }
        return Ok(Some(Message::Event(Event {
            seq,
            session_id: session_id.map(str::to_string),
            name: name.to_string(),
            payload: get(event, "payload").cloned().unwrap_or(Value::Null),
        })));
    }
    Ok(None)
}

/// A field of an object, or None.
pub(crate) fn get<'a>(v: impl Into<Option<&'a Value>>, name: &str) -> Option<&'a Value> {
    match v.into()? {
        Value::Object(obj) => obj.get(name),
        _ => None,
    }
}

pub(crate) fn str<'a>(v: impl Into<Option<&'a Value>>) -> Option<&'a str> {
    match v.into()? {
        Value::String(s) => Some(s),
        _ => None,
    }
}

pub(crate) fn int<'a>(v: impl Into<Option<&'a Value>>) -> Option<i64> {
    match v.into()? {
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

/// The integer field `name` of an object, or None.
pub(crate) fn get_int<'a>(v: impl Into<Option<&'a Value>>, name: &str) -> Option<i64> {
    int(get(v, name))
}

/// The string field `name` of an object, or None.
pub(crate) fn get_str<'a>(v: impl Into<Option<&'a Value>>, name: &str) -> Option<&'a str> {
    str(get(v, name))
}

fn eql(a: Option<&str>, b: &str) -> bool {
    a == Some(b)
}
