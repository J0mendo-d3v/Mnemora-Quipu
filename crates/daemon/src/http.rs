//! Minimal HTTP/1.1 server + request/response plumbing (hand-rolled over std,
//! no HTTP framework dependency — task T12).
//!
//! Scope of the implementation (the non-goals are explicit, not accidental):
//!
//! - **HTTP/1.1 only**, one request per connection (`Connection: close`).
//!   Keep-alive, pipelining, upgrades, chunked request bodies and TLS are not
//!   implemented; a chunked body is rejected with `400` instead of guessed.
//! - **Loopback by default** (`127.0.0.1`, PA10); `--bind` exists for tests.
//! - **Request body cap 1 MiB** and header cap 64 KiB (line framing is read
//!   through a bounded reader), both answered with `400` so an oversized
//!   request can never be buffered unbounded.
//! - **Concurrency cap 16** live connections (thread per connection, queueing
//!   in the accept loop beyond that). Every database write still serializes on
//!   the engine [`Store`](engine::Store)'s single `BEGIN IMMEDIATE` writer
//!   connection (D18 single-writer), so the cap bounds threads, not writes.
//! - JSON responses only, including error envelopes `{"error": "..."}` with
//!   `400` (bad request), `404` (unknown path/id), `405` (wrong method),
//!   `500` (internal failure).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::Slots;
use crate::api::DaemonState;

/// Maximum accepted request body (1 MiB, task contract).
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
/// Maximum accepted request header block.
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Live connections cap (task contract).
const MAX_CONNECTIONS: usize = 16;
/// Accept-loop poll cadence (non-blocking accept keeps shutdown responsive).
const ACCEPT_POLL: Duration = Duration::from_millis(10);
/// Per-connection read/write timeout so a stuck client cannot pin a slot.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounded drain window on shutdown.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// One parsed request. `path` is percent-decoded, `query` values are
/// percent-decoded (`+` → space).
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn query(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(String::as_str).filter(|value| !value.is_empty())
    }

    /// Parse the JSON body; an empty body is `{}` (GET-style calls from the
    /// T9 client always send a body on POST, but an empty one is tolerated).
    pub fn json(&self) -> Result<Value, String> {
        if self.body.iter().all(u8::is_ascii_whitespace) {
            return Ok(json!({}));
        }
        serde_json::from_slice(&self.body)
            .map_err(|error| format!("request body is not valid JSON: {error}"))
    }
}

/// One JSON response.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(status: u16, value: Value) -> Response {
        // serde_json always renders valid UTF-8; the body is never sliced.
        let body = serde_json::to_vec(&value).unwrap_or_else(|_| b"{\"error\":\"serialization failed\"}".to_vec());
        Response { status, body }
    }

    pub fn ok(value: Value) -> Response {
        Response::json(200, value)
    }

    pub fn error(status: u16, message: impl Into<String>) -> Response {
        Response::json(status, json!({ "error": message.into() }))
    }
}

/// Serve until `stop()` returns true, then drain bounded and return.
pub fn serve(
    listener: TcpListener,
    state: Arc<DaemonState>,
    stop: impl Fn() -> bool + Send + Sync + 'static,
) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    let stop: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(stop);
    let slots: Slots = Arc::new((Mutex::new(0usize), Condvar::new()));

    loop {
        if stop() {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                let Some(guard) = acquire_slot(&slots, &*stop) else {
                    break;
                };
                stream.set_nonblocking(false)?;
                let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
                let state = Arc::clone(&state);
                thread::spawn(move || {
                    let _guard = guard;
                    if let Err(error) = handle_connection(stream, &state) {
                        state
                            .logger
                            .log_at(crate::Level::Warn, "", &format!("connection error: {error}"));
                    }
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL);
            }
            Err(error) => {
                state
                    .logger
                    .log_at(crate::Level::Warn, "", &format!("accept error (retrying): {error}"));
                thread::sleep(ACCEPT_POLL);
            }
        }
    }

    // Bounded graceful drain: in-flight requests finish, a stuck one cannot
    // hold shutdown forever.
    let deadline = Instant::now() + DRAIN_TIMEOUT;
    loop {
        let active = *slots
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if active == 0 || Instant::now() >= deadline {
            break;
        }
        thread::sleep(ACCEPT_POLL);
    }
    Ok(())
}

/// RAII connection slot: decrements the live counter and wakes the accept loop.
struct ConnGuard {
    slots: Slots,
}

fn acquire_slot(slots: &Slots, stop: &dyn Fn() -> bool) -> Option<ConnGuard> {
    let (lock, condvar) = &**slots;
    let mut active = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    while *active >= MAX_CONNECTIONS {
        if stop() {
            return None;
        }
        let (guard, _timeout) = condvar
            .wait_timeout(active, ACCEPT_POLL)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        active = guard;
    }
    *active += 1;
    Some(ConnGuard { slots: Arc::clone(slots) })
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let (lock, condvar) = &*self.slots;
        let mut active = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *active = active.saturating_sub(1);
        condvar.notify_all();
    }
}

fn handle_connection(mut stream: TcpStream, state: &DaemonState) -> std::io::Result<()> {
    let response = match read_request(&stream) {
        // The peer closed before sending a request: nothing to answer.
        Ok(None) => return Ok(()),
        Ok(Some(request)) => crate::api::route(&request, state),
        Err(message) => Response::error(400, message),
    };
    write_response(&mut stream, &response)
}

/// Read one request. `Ok(None)` means the peer closed first; `Err` is a
/// client-visible `400` message (never a panic, never an unbounded read).
fn read_request(stream: &TcpStream) -> Result<Option<Request>, String> {
    let mut reader = BufReader::new(stream);
    let mut header_bytes = 0usize;

    let mut request_line = String::new();
    let read = read_line_bounded(&mut reader, &mut request_line, MAX_HEADER_BYTES)
        .map_err(|error| format!("cannot read the request line: {error}"))?;
    if read == 0 {
        return Ok(None);
    }
    header_bytes += read;
    if header_bytes > MAX_HEADER_BYTES {
        return Err("request headers exceed 64 KiB".to_owned());
    }
    let request_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "malformed request line (method missing)".to_owned())?;
    let target = parts
        .next()
        .ok_or_else(|| "malformed request line (target missing)".to_owned())?;
    let version = parts
        .next()
        .ok_or_else(|| "malformed request line (HTTP version missing)".to_owned())?;
    if !version.starts_with("HTTP/1.") {
        return Err(format!("unsupported HTTP version {version:?}"));
    }

    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let mut line = String::new();
        let read = read_line_bounded(
            &mut reader,
            &mut line,
            MAX_HEADER_BYTES.saturating_sub(header_bytes),
        )
        .map_err(|error| format!("cannot read request headers: {error}"))?;
        if read == 0 {
            return Err("unexpected end of stream inside the request headers".to_owned());
        }
        header_bytes += read;
        if header_bytes > MAX_HEADER_BYTES {
            return Err("request headers exceed 64 KiB".to_owned());
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(format!("malformed header line {line:?}"));
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
    }

    if headers.contains_key("transfer-encoding") {
        return Err("chunked request bodies are not supported (send Content-Length)".to_owned());
    }
    let length = match headers.get("content-length") {
        None => 0,
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| format!("invalid Content-Length {raw:?}"))?,
    };
    if length > MAX_BODY_BYTES {
        return Err(format!(
            "request body exceeds {MAX_BODY_BYTES} bytes (Content-Length {length})"
        ));
    }
    let mut body = vec![0u8; length];
    reader
        .read_exact(&mut body)
        .map_err(|error| format!("body shorter than Content-Length: {error}"))?;

    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    };
    let path = percent_decode(path, false)?;
    let mut parameters = BTreeMap::new();
    if let Some(query) = query {
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            parameters.insert(percent_decode(name, true)?, percent_decode(value, true)?);
        }
    }

    Ok(Some(Request {
        method: method.to_ascii_uppercase(),
        path,
        query: parameters,
        body,
    }))
}

/// `BufRead::read_line` bounded by the remaining header budget: a line that
/// would exceed it is truncated by the reader, so the cap is enforced before
/// the allocation can grow past [`MAX_HEADER_BYTES`].
fn read_line_bounded(
    reader: &mut impl BufRead,
    line: &mut String,
    budget: usize,
) -> std::io::Result<usize> {
    reader.by_ref().take(budget as u64).read_line(line)
}

fn write_response(stream: &mut TcpStream, response: &Response) -> std::io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        reason,
        response.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

/// Percent-decode `input`. `plus_is_space` is true for query components only
/// (`application/x-www-form-urlencoded`, which the T9 client's URLSearchParams
/// produces); a path `+` stays a literal plus.
fn percent_decode(input: &str, plus_is_space: bool) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let high = *bytes
                    .get(index + 1)
                    .ok_or_else(|| format!("truncated percent escape in {input:?}"))?;
                let low = *bytes
                    .get(index + 2)
                    .ok_or_else(|| format!("truncated percent escape in {input:?}"))?;
                out.push(hex_digit(high)? * 16 + hex_digit(low)?);
                index += 3;
            }
            b'+' if plus_is_space => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| format!("{input:?} is not valid UTF-8"))
}

fn hex_digit(byte: u8) -> Result<u8, String> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(format!("invalid percent escape digit {:?}", byte as char)),
    }
}
