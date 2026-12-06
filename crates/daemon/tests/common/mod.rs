//! Shared integration-test harness: spawn the real `mnemora` binary on an
//! ephemeral port with a temp data dir and talk raw HTTP/1.1 to it.
//!
//! Scratch discipline: every path here is inside a `tempfile::TempDir` (system
//! temp dir, removed on drop); no test writes into the worktree and no test
//! touches a real `~/.mnemora`.

#![allow(dead_code)]

use std::io::{BufRead, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The binary under test (Cargo builds it for integration tests).
pub const BIN: &str = env!("CARGO_BIN_EXE_mnemora");

/// Local port nothing listens on: the default peer base for every spawn, so no
/// test ever reaches a real network.
pub const REFUSING_PEER: &str = "http://127.0.0.1:1";

/// Live daemon subprocess plus its ephemeral port and state paths.
pub struct Daemon {
    child: Child,
    pub port: u16,
    pub home: PathBuf,
    pub data_dir: PathBuf,
}

impl Daemon {
    /// Spawn with state files directly inside `home` (`home/data` holds the DB).
    pub fn spawn(home: &Path) -> Daemon {
        Daemon::spawn_at(home)
    }

    /// Spawn with state files directly inside `home` (`home/data` holds the DB).
    pub fn spawn_at(home: &Path) -> Daemon {
        // Zero real network: the Engram reader and the context7 job drain are
        // both pointed at a refusing local port unless a test injects its own
        // mock through `spawn_with_engram` / `spawn_with_context7`.
        Daemon::spawn_with_engram(home, REFUSING_PEER)
    }

    /// Spawn the daemon *from* `cwd`, so its canonical scope resolves from that
    /// directory exactly like a real install started there (the hook tests need
    /// the daemon and `mnemora hook commit` to describe one scope).
    pub fn spawn_in(home: &Path, cwd: &Path) -> Daemon {
        Daemon::spawn_configured(home, Some(cwd), REFUSING_PEER, REFUSING_PEER, None)
    }

    /// Spawn with `HOME` pointed at `home`, so `$HOME/.mnemora/config.toml` is
    /// the test's own file and neither the machine's real config nor an
    /// inherited `HOME` can decide what the daemon reads. State lives in
    /// `home/data`, exactly like [`Daemon::spawn`].
    pub fn spawn_with_home(home: &Path) -> Daemon {
        Daemon::spawn_configured(home, None, REFUSING_PEER, REFUSING_PEER, Some(home))
    }

    /// Spawn with an explicit Engram base URL (`ENGRAM_URL`), so the reader
    /// trigger can be pinned against a local mock instead of the installed
    /// daemon.
    pub fn spawn_with_engram(home: &Path, engram_url: &str) -> Daemon {
        Daemon::spawn_configured(home, None, engram_url, REFUSING_PEER, None)
    }

    /// Spawn with an explicit context7 base (`MNEMORA_CONTEXT7_URL`), so the
    /// startup job drain can be pinned against a local mock instead of the
    /// documented production URL.
    pub fn spawn_with_context7(home: &Path, context7_url: &str) -> Daemon {
        Daemon::spawn_configured(home, None, REFUSING_PEER, context7_url, None)
    }

    /// Shared spawn body: optional working directory, the two peer bases and an
    /// optional `HOME` override.
    fn spawn_configured(
        home: &Path,
        cwd: Option<&Path>,
        engram_url: &str,
        context7_url: &str,
        home_env: Option<&Path>,
    ) -> Daemon {
        let data_dir = home.join("data");
        let mut command = Command::new(BIN);
        command
            .arg("run")
            .arg("--port")
            .arg("0")
            .arg("--bind")
            .arg("127.0.0.1")
            .arg("--data-dir")
            .arg(&data_dir)
            .env("ENGRAM_URL", engram_url)
            .env("MNEMORA_CONTEXT7_URL", context7_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(home_env) = home_env {
            command.env("HOME", home_env);
        }
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let mut child = command
            .spawn()
            .expect("spawn the mnemora daemon");

        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (lines, ports) = mpsc::channel::<String>();
        thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = lines.send(line);
            }
        });
        let diagnostics = Arc::new(Mutex::new(String::new()));
        let stash = Arc::clone(&diagnostics);
        thread::spawn(move || {
            for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut guard = stash.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.push_str(&line);
                guard.push('\n');
            }
        });

        let deadline = Instant::now() + Duration::from_secs(20);
        let mut port = None;
        while Instant::now() < deadline {
            match ports.recv_timeout(Duration::from_millis(200)) {
                Ok(line) => {
                    if let Some(rest) = line.split("mnemora listening on ").nth(1)
                        && let Some(raw_port) = rest.rsplit(':').next()
                    {
                        port = raw_port.trim().parse::<u16>().ok();
                        if port.is_some() {
                            break;
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(status) = child.try_wait().ok().flatten() {
                        let error = diagnostics
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clone();
                        panic!("mnemora exited before listening ({status}); stderr:\n{error}");
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let port = port.unwrap_or_else(|| {
            let _ = child.kill();
            let error = diagnostics
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            panic!("mnemora never reported a listening port; stderr:\n{error}");
        });

        Daemon { child, port, home: home.to_path_buf(), data_dir }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn get(&self, path: &str) -> (u16, Value) {
        request(self.port, "GET", path, None)
    }

    pub fn post(&self, path: &str, body: Value) -> (u16, Value) {
        request(self.port, "POST", path, Some(body))
    }

    pub fn stop_cli(&self) -> Output {
        Command::new(BIN)
            .arg("stop")
            .arg("--data-dir")
            .arg(&self.data_dir)
            .output()
            .expect("run `mnemora stop`")
    }

    pub fn wait_exit(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                Ok(None) => return None,
                Err(error) => panic!("wait on the daemon failed: {error}"),
            }
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // The daemon may already have exited (stop test); kill is best effort.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One raw HTTP/1.1 request (`Connection: close`), returning status + JSON.
pub fn request(port: u16, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut stream =
        TcpStream::connect(("127.0.0.1", port)).expect("connect the daemon on 127.0.0.1");
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(20)))
        .expect("write timeout");
    let payload = body
        .map(|value| serde_json::to_vec(&value).expect("serialize request body"))
        .unwrap_or_default();
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(head.as_bytes()).expect("write request head");
    stream.write_all(&payload).expect("write request body");
    stream.flush().ok();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the response");
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or_else(|| panic!("no header terminator in {:?}", String::from_utf8_lossy(&raw)));
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("no status line in {head:?}"));
    let body = &raw[split + 4..];
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body)
            .unwrap_or_else(|error| panic!("response body is not JSON ({error}): {body:?}"))
    };
    (status, value)
}

/// Assert `200` and return the parsed body (failure prints the envelope).
pub fn expect_ok((status, body): (u16, Value)) -> Value {
    assert_eq!(status, 200, "expected HTTP 200, got {status}: {body}");
    body
}

/// Percent-encode one query component (UTF-8 safe).
pub fn urlencode(input: &str) -> String {
    let mut encoded = String::new();
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char);
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// Local tiny_http mock serving one canned JSON body (never the real network).
pub fn start_json_mock(status: u16, body: impl Into<String>) -> u16 {
    let body = body.into();
    let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind the local mock");
    let port = server
        .server_addr()
        .to_ip()
        .expect("mock listens on TCP")
        .port();
    thread::spawn(move || {
        for request in server.incoming_requests() {
            let response = tiny_http::Response::from_string(body.clone()).with_status_code(status);
            let _ = request.respond(response);
        }
    });
    port
}

/// Local tiny_http mock standing in for context7's two REST endpoints: the
/// resolve endpoint (`/v1/search`) answers `search`, every other path (the docs
/// resource) answers `docs`. Every request URL is recorded in arrival order, so
/// a test can assert the resolve-then-fetch call ORDER (zero network).
pub struct Context7Mock {
    pub port: u16,
    urls: Arc<Mutex<Vec<String>>>,
}

impl Context7Mock {
    /// `http://127.0.0.1:<port>` — the base a daemon is pointed at.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Request URLs (path + query) the mock served, in arrival order.
    pub fn urls(&self) -> Vec<String> {
        self.urls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// Serve `search` for the resolve endpoint and `docs` for the docs resource.
pub fn start_context7_mock(search: &str, docs: &str) -> Context7Mock {
    let search = search.to_string();
    let docs = docs.to_string();
    let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind the local context7 mock");
    let port = server
        .server_addr()
        .to_ip()
        .expect("mock listens on TCP")
        .port();
    let urls = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&urls);
    thread::spawn(move || {
        for request in server.incoming_requests() {
            let url = request.url().to_string();
            recorded
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(url.clone());
            let body = if url.starts_with("/v1/search") {
                search.clone()
            } else {
                docs.clone()
            };
            let _ = request.respond(tiny_http::Response::from_string(body));
        }
    });
    Context7Mock { port, urls }
}

/// Minimal fixture repo: one manifest + two TS files with a cross-file import.
pub struct MiniRepo {
    pub root: PathBuf,
}

impl MiniRepo {
    pub fn new(home: &Path) -> MiniRepo {
        let root = home.join("repo");
        std::fs::create_dir_all(root.join("src")).expect("create fixture src dir");
        std::fs::write(
            root.join("package.json"),
            r#"{"name":"fixture","version":"1.0.0","dependencies":{"left-pad":"1.3.0"},"devDependencies":{"typescript":"5.0.0"}}"#,
        )
        .expect("write package.json");
        std::fs::write(
            root.join("src/a.ts"),
            "export function alpha(x: number): number { return x + 1; }\n",
        )
        .expect("write a.ts");
        std::fs::write(
            root.join("src/b.ts"),
            "import { alpha } from \"./a\";\nexport class Beta { run(): number { return alpha(1); } }\n",
        )
        .expect("write b.ts");
        MiniRepo { root }
    }

    /// Bump the npm manifest version (test 10/13: version_drift → job queue).
    pub fn bump_version(&self, version: &str) {
        std::fs::write(
            self.root.join("package.json"),
            format!(
                r#"{{"name":"fixture","version":"{version}","dependencies":{{"left-pad":"{version}"}},"devDependencies":{{"typescript":"5.0.0"}}}}"#
            ),
        )
        .expect("rewrite package.json");
    }
}
