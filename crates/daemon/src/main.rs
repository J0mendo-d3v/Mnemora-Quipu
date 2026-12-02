//! `mnemora` daemon binary — launcher + lifecycle (task T12, PA10; decisions
//! D18/D20). Contracts: `docs/plan.md` §3 runtime layout, `odd/tasks/plan-v1.md`
//! T12, and the frozen T9 endpoint map in `tools/typescript/src/daemon.js`.
//!
//! Subcommands (std argument parsing, no CLI framework dependency):
//!
//! - `run [--port 7461] [--bind 127.0.0.1] [--data-dir ~/.mnemora/data]
//!   [--mnemora-url URL]` — daemon mode (HTTP API, single writer, pidfile).
//! - `ps [--data-dir DIR]` — pidfile + `/health` probe.
//! - `stop [--data-dir DIR]` — graceful stop (flag file polled by the
//!   daemon; the daemon also handles SIGTERM/SIGINT and removes its pidfile).
//! - `logs [-f] [--data-dir DIR]` — print the log (`-f` follows).
//! - `--version` / `-V` / `version` — print the crate version.
//!
//! Durable layout (D20, PA10): data under `--data-dir` (default
//! `~/.mnemora/data`), pidfile/log/stop-flag in the data directory's parent
//! (`~/.mnemora/mnemora.pid`, `~/.mnemora/mnemora.log`,
//! `~/.mnemora/mnemora.stop`). Passing `--data-dir <tmp>/data` therefore keeps
//! every state file in `<tmp>` and never touches the real `~/.mnemora`.
//!
//! Single instance enforcement: if the pidfile exists, the daemon health-probes
//! the recorded URL; a healthy answer refuses the start, an unhealthy answer is
//! treated as a stale pidfile (removed) and the pidfile is then taken with an
//! exclusive `create_new` attempt.
//!
//! Privacy (JD-B-002): the pidfile records pid, port, self URL and database
//! path, and the log repeats those paths, so on Unix the pidfile, log and stop
//! flag are created owner-only (`0o600`) and a runtime directory this process
//! creates is `0o700`. A runtime directory that already exists keeps its mode —
//! the daemon never chmods a directory it did not create (the rule the store
//! follows for its data directory, JD-A-001). Other platforms keep their own
//! default ACL model and are left alone.
//!
//! Non-goals (documented): no TLS, no process supervision, no daemonization by
//! fork (the process runs in the foreground; callers background it), no
//! `--bind` default other than loopback.

mod api;
mod http;
mod pipeline;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use engine::scope::ConfigBindings;
use engine::store::Store;
use serde_json::{Value, json};

/// Contract default port (PA10).
const DEFAULT_PORT: u16 = 7461;
/// Contract default bind: loopback only (the API is local-first).
const DEFAULT_BIND: &str = "127.0.0.1";
/// Health-probe window used by `ps`, `stop` and the single-instance check.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// `stop` waits this long for the daemon to remove its pidfile.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Process-wide graceful-shutdown flag set by SIGTERM/SIGINT.
static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

/// Buffered append-only log (`~/.mnemora/mnemora.log`). One handle behind a
/// mutex: every daemon thread appends a whole line and flushes it, so `logs`
/// sees it immediately while the file handle stays buffered.
pub struct Logger {
    file: Mutex<std::fs::File>,
}

impl Logger {
    pub fn new(path: &Path) -> io::Result<Logger> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        let file = open_runtime_file(path, &mut options)?;
        Ok(Logger { file: Mutex::new(file) })
    }

    pub fn log(&self, message: &str) {
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(*file, "[{}] {message}", epoch_secs());
            let _ = file.flush();
        }
    }
}

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Resolved layout of one data directory (D20).
#[derive(Debug, Clone)]
struct Paths {
    data_dir: PathBuf,
    db_path: PathBuf,
    home: PathBuf,
    pid_path: PathBuf,
    log_path: PathBuf,
    stop_path: PathBuf,
}

fn paths_for(data_dir: PathBuf) -> Paths {
    // State files live in the data directory's parent: `~/.mnemora/data` →
    // `~/.mnemora/*`; a relative `data` keeps them in the current directory.
    let home = match data_dir.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    Paths {
        db_path: data_dir.join("mnemora.db"),
        pid_path: home.join("mnemora.pid"),
        log_path: home.join("mnemora.log"),
        stop_path: home.join("mnemora.stop"),
        home,
        data_dir,
    }
}

fn default_data_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| "HOME is not set; pass --data-dir <path>".to_owned())?;
    Ok(PathBuf::from(home).join(".mnemora").join("data"))
}

/// Create the runtime directory (the data directory's parent) when missing,
/// restricting it to owner-only `0o700` only then.
///
/// A directory that already exists keeps its mode: it belongs to the caller
/// (`$HOME`, a shared or root-provisioned location) and narrowing it would
/// break or surprise whoever provisioned it — the rule the store applies to its
/// data directory (JD-A-001).
#[cfg(unix)]
fn ensure_runtime_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if dir.exists() {
        return Ok(());
    }
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// Non-Unix: create the directory and leave its mode to the platform's ACL /
/// default inheritable permissions.
#[cfg(not(unix))]
fn ensure_runtime_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

/// Open one of the daemon's runtime files (pidfile, log, stop flag) owner-only.
///
/// The mode is requested at creation and then enforced on the path, so a log
/// left by an earlier run is restricted too. Non-Unix keeps the platform
/// default through [`restrict_runtime_file`].
fn open_runtime_file(path: &Path, options: &mut OpenOptions) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    restrict_runtime_file(path)?;
    Ok(file)
}

/// Unix: restrict one runtime file to owner-only access (`0o600`), whatever
/// mode it was created or left with.
#[cfg(unix)]
fn restrict_runtime_file(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

/// Non-Unix: no-op, see [`ensure_runtime_dir`].
#[cfg(not(unix))]
fn restrict_runtime_file(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn usage() -> &'static str {
    "mnemora — graph second brain daemon (Mnemora-Quipu)\n\
     \n\
     usage:\n\
     \x20 mnemora run [--port N] [--bind ADDR] [--data-dir DIR] [--mnemora-url URL]\n\
     \x20 mnemora ps [--data-dir DIR]\n\
     \x20 mnemora stop [--data-dir DIR]\n\
     \x20 mnemora logs [-f] [--data-dir DIR]\n\
     \x20 mnemora --version\n\
     \n\
     run flags:\n\
     \x20 --port N        HTTP port (default 7461; 0 binds an ephemeral port)\n\
     \x20 --bind ADDR     bind address (default 127.0.0.1, loopback only)\n\
     \x20 --data-dir DIR  data directory (default ~/.mnemora/data)\n\
     \x20 --mnemora-url U self URL recorded in the pidfile (default from --bind/--port)\n\
     logs flags:\n\
     \x20 -f              follow the log file\n"
}

fn parse_flags(args: &[String]) -> Result<BTreeMap<String, String>, String> {
    let mut flags = BTreeMap::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        match name.as_str() {
            "--port" | "--bind" | "--data-dir" | "--mnemora-url" => {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index)
                            .cloned()
                            .ok_or_else(|| format!("{name} needs a value"))?
                    }
                };
                flags.insert(name, value);
            }
            "-f" | "--follow" => {
                flags.insert("follow".to_owned(), "1".to_owned());
            }
            other => return Err(format!("unknown argument {other:?} (see mnemora --help)")),
        }
        index += 1;
    }
    Ok(flags)
}

fn main() {
    let code = match dispatch(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("mnemora: {error}");
            1
        }
    };
    std::process::exit(code);
}

fn dispatch(args: Vec<String>) -> Result<i32, String> {
    match args.first().map(String::as_str) {
        Some("run") => cmd_run(parse_flags(&args[1..])?),
        Some("ps") => cmd_ps(parse_flags(&args[1..])?),
        Some("stop") => cmd_stop(parse_flags(&args[1..])?),
        Some("logs") => cmd_logs(parse_flags(&args[1..])?),
        Some("--version") | Some("-V") | Some("version") => {
            println!("mnemora {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        Some("--help") | Some("-h") | Some("help") => {
            print!("{}", usage());
            Ok(0)
        }
        Some(other) => {
            eprintln!("mnemora: unknown subcommand {other:?}\n");
            print!("{}", usage());
            Ok(2)
        }
        None => {
            print!("{}", usage());
            Ok(2)
        }
    }
}

fn data_dir_flag(flags: &BTreeMap<String, String>) -> Result<PathBuf, String> {
    match flags.get("--data-dir") {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => default_data_dir(),
    }
}

fn cmd_run(flags: BTreeMap<String, String>) -> Result<i32, String> {
    let data_dir = data_dir_flag(&flags)?;
    let paths = paths_for(data_dir);
    let port: u16 = match flags.get("--port") {
        Some(raw) => raw
            .parse()
            .map_err(|_| format!("--port must be a TCP port (0..=65535), got {raw:?}"))?,
        None => DEFAULT_PORT,
    };
    let bind = flags.get("--bind").cloned().unwrap_or_else(|| DEFAULT_BIND.to_owned());

    // The runtime directory first: creating it through the data directory
    // below would hide whether this process created it (and would leave it at
    // the umask mode instead of `0o700`).
    ensure_runtime_dir(&paths.home)
        .map_err(|error| format!("cannot create state directory {}: {error}", paths.home.display()))?;
    fs::create_dir_all(&paths.data_dir)
        .map_err(|error| format!("cannot create data directory {}: {error}", paths.data_dir.display()))?;
    let logger = Logger::new(&paths.log_path)
        .map_err(|error| format!("cannot open log {}: {error}", paths.log_path.display()))?;
    logger.log(&format!(
        "run: pid={} data_dir={} db={}",
        std::process::id(),
        paths.data_dir.display(),
        paths.db_path.display()
    ));

    // Single instance: a healthy recorded instance refuses the start; a stale
    // pidfile is replaced by the exclusive create below.
    check_single_instance(&paths.pid_path, &logger)?;

    let listener = TcpListener::bind(format!("{bind}:{port}"))
        .map_err(|error| format!("cannot bind {bind}:{port}: {error}"))?;
    let actual_port = listener
        .local_addr()
        .map_err(|error| format!("cannot read the bound address: {error}"))?
        .port();
    let advertised_host = if bind.starts_with("0.0.0.0") || bind.starts_with("[::]") {
        "127.0.0.1"
    } else {
        &bind
    };
    let url = flags
        .get("--mnemora-url")
        .cloned()
        .unwrap_or_else(|| format!("http://{advertised_host}:{actual_port}"));

    let store = Store::open(&paths.db_path)
        .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;
    let cwd = std::env::current_dir().map_err(|error| format!("cannot read cwd: {error}"))?;
    let scope = engine::scope::resolve(&cwd, &ConfigBindings::load(), None)
        .map_err(|error| format!("cannot resolve the canonical scope: {error}"))?;

    write_pidfile(&paths.pid_path, std::process::id(), actual_port, &url, &paths.db_path)?;
    install_signal_handlers();

    let state = Arc::new(api::DaemonState {
        store: Arc::new(store),
        scope,
        started: Instant::now(),
        db_path: paths.db_path.clone(),
        port: actual_port,
        root: cwd,
        engram: engine::engram_reader::ReaderConfig::new(),
        logger,
    });

    println!("mnemora pid {}", std::process::id());
    println!("mnemora listening on {url}");
    let _ = io::stdout().flush();
    state.logger.log(&format!("listening on {url}"));

    let stop_path = Arc::new(paths.stop_path.clone());
    let stop = {
        let stop_path = Arc::clone(&stop_path);
        move || shutdown_requested(&stop_path)
    };
    let result = http::serve(listener, Arc::clone(&state), stop);
    let _ = fs::remove_file(&paths.stop_path);
    let _ = fs::remove_file(&paths.pid_path);
    state.logger.log("stopped");
    result.map_err(|error| format!("HTTP server stopped: {error}"))?;
    Ok(0)
}

fn shutdown_requested(stop_path: &Path) -> bool {
    if SIGNAL_STOP.load(Ordering::SeqCst) {
        return true;
    }
    if stop_path.exists() {
        // The stop CLI only ever creates this flag; removing it here makes a
        // restarted daemon start clean.
        let _ = fs::remove_file(stop_path);
        return true;
    }
    false
}

/// One-time check before binding: is the pidfile's process alive and healthy?
fn check_single_instance(pid_path: &Path, logger: &Logger) -> Result<(), String> {
    let Some(info) = read_pidfile(pid_path) else {
        // A malformed pidfile cannot describe a live instance; clear it so the
        // exclusive create below can take the lock.
        if pid_path.exists() {
            logger.log(&format!(
                "malformed pidfile {}; replacing it",
                pid_path.display()
            ));
            fs::remove_file(pid_path).map_err(|error| {
                format!("cannot remove malformed pidfile {}: {error}", pid_path.display())
            })?;
        }
        return Ok(());
    };
    if probe_health(&info.url) {
        return Err(format!(
            "mnemora already running (pid {}, {})",
            info.pid, info.url
        ));
    }
    logger.log(&format!(
        "stale pidfile {} (pid {}, unreachable); replacing it",
        pid_path.display(),
        info.pid
    ));
    fs::remove_file(pid_path)
        .map_err(|error| format!("cannot remove stale pidfile {}: {error}", pid_path.display()))?;
    Ok(())
}

fn write_pidfile(
    path: &Path,
    pid: u32,
    port: u16,
    url: &str,
    db_path: &Path,
) -> Result<(), String> {
    let payload = json!({
        "pid": pid,
        "port": port,
        "url": url,
        "db": db_path.to_string_lossy(),
        "started_at": epoch_secs(),
    });
    // `create_new` is the lock attempt: two racing starts cannot both win.
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = match open_runtime_file(path, &mut options) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(format!(
                "another mnemora instance is starting (pidfile {} exists)",
                path.display()
            ));
        }
        Err(error) => return Err(format!("cannot write pidfile {}: {error}", path.display())),
    };
    writeln!(file, "{payload}")
        .map_err(|error| format!("cannot write pidfile {}: {error}", path.display()))?;
    Ok(())
}

struct PidInfo {
    pid: u32,
    port: u16,
    url: String,
}

fn read_pidfile(path: &Path) -> Option<PidInfo> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    Some(PidInfo {
        pid: u32::try_from(value.get("pid")?.as_u64()?).ok()?,
        port: u16::try_from(value.get("port")?.as_u64()?).ok()?,
        url: value.get("url")?.as_str()?.to_owned(),
    })
}

/// `GET /health` probe over std; `true` only on a real `200` + `"ok":true`.
fn probe_health(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or(rest);
    let Ok(mut addresses) = host_port.to_socket_addrs() else {
        return false;
    };
    let Some(address) = addresses.next() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&address, PROBE_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    let request = format!(
        "GET /health HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = String::new();
    let mut buffer = [0u8; 512];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                response.push_str(&String::from_utf8_lossy(&buffer[..read]));
                if response.len() > 4096 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    response.starts_with("HTTP/1.1 200") && response.contains("\"ok\":true")
}

fn cmd_ps(flags: BTreeMap<String, String>) -> Result<i32, String> {
    let paths = paths_for(data_dir_flag(&flags)?);
    let Some(info) = read_pidfile(&paths.pid_path) else {
        println!("mnemora not running");
        return Ok(1);
    };
    if probe_health(&info.url) {
        println!(
            "mnemora running pid {} port {} ({})",
            info.pid, info.port, info.url
        );
        Ok(0)
    } else {
        println!(
            "mnemora unreachable pid {} ({}) — stale pidfile {}",
            info.pid,
            info.url,
            paths.pid_path.display()
        );
        Ok(1)
    }
}

fn cmd_stop(flags: BTreeMap<String, String>) -> Result<i32, String> {
    let paths = paths_for(data_dir_flag(&flags)?);
    if !paths.pid_path.exists() {
        println!("mnemora not running");
        return Ok(0);
    }
    fs::create_dir_all(&paths.home)
        .map_err(|error| format!("cannot create state directory {}: {error}", paths.home.display()))?;
    // The stop flag goes through the same owner-only creation as the pidfile
    // and the log (JD-B-002).
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    open_runtime_file(&paths.stop_path, &mut options)
        .and_then(|mut flag| flag.write_all(b"stop"))
        .map_err(|error| format!("cannot write stop flag {}: {error}", paths.stop_path.display()))?;
    let deadline = Instant::now() + STOP_TIMEOUT;
    while paths.pid_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    if paths.pid_path.exists() {
        return Err(format!(
            "mnemora did not stop within {}s (pidfile {} still exists)",
            STOP_TIMEOUT.as_secs(),
            paths.pid_path.display()
        ));
    }
    println!("mnemora stopped");
    Ok(0)
}

fn cmd_logs(flags: BTreeMap<String, String>) -> Result<i32, String> {
    let paths = paths_for(data_dir_flag(&flags)?);
    let mut file = match std::fs::File::open(&paths.log_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            println!("mnemora has no log yet ({})", paths.log_path.display());
            return Ok(0);
        }
        Err(error) => {
            return Err(format!("cannot open log {}: {error}", paths.log_path.display()));
        }
    };
    let mut buffer = Vec::new();
    file.read_to_end(&mut buffer)
        .map_err(|error| format!("cannot read log: {error}"))?;
    io::stdout()
        .write_all(&buffer)
        .and_then(|()| io::stdout().flush())
        .map_err(|error| format!("cannot print log: {error}"))?;
    if !flags.contains_key("follow") {
        return Ok(0);
    }
    let mut position = buffer.len() as u64;
    loop {
        std::thread::sleep(Duration::from_millis(200));
        let length = fs::metadata(&paths.log_path).map(|meta| meta.len()).unwrap_or(0);
        if length > position {
            file.seek(SeekFrom::Start(position))
                .map_err(|error| format!("cannot seek log: {error}"))?;
            buffer.clear();
            file.read_to_end(&mut buffer)
                .map_err(|error| format!("cannot read log: {error}"))?;
            position += buffer.len() as u64;
            io::stdout()
                .write_all(&buffer)
                .and_then(|()| io::stdout().flush())
                .map_err(|error| format!("cannot print log: {error}"))?;
        }
    }
}

/// SIGTERM/SIGINT → graceful shutdown (pidfile removal, bounded drain).
extern "C" fn on_signal(_signal: libc::c_int) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    // SAFETY: the handler only stores into an AtomicBool (async-signal-safe);
    // `signal(2)` is installed once at startup, before any worker thread.
    unsafe {
        libc::signal(
            libc::SIGTERM,
            on_signal as *const () as usize as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            on_signal as *const () as usize as libc::sighandler_t,
        );
    }
}

/// Shared connection-slot state used by `http::serve` to cap live connections.
pub type Slots = Arc<(Mutex<usize>, Condvar)>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_paths_live_in_the_data_dir_parent() {
        let paths = paths_for(PathBuf::from("/home/u/.mnemora/data"));
        assert_eq!(paths.pid_path, PathBuf::from("/home/u/.mnemora/mnemora.pid"));
        assert_eq!(paths.log_path, PathBuf::from("/home/u/.mnemora/mnemora.log"));
        assert_eq!(paths.db_path, PathBuf::from("/home/u/.mnemora/data/mnemora.db"));
    }

    #[test]
    fn relative_data_dir_keeps_state_in_the_current_dir() {
        let paths = paths_for(PathBuf::from("data"));
        assert_eq!(paths.pid_path, PathBuf::from("./mnemora.pid"));
    }

    #[test]
    fn flags_accept_inline_and_separate_values() {
        let flags = parse_flags(&[
            "--port".to_owned(),
            "0".to_owned(),
            "--data-dir=/tmp/x".to_owned(),
        ])
        .expect("flags parse");
        assert_eq!(flags.get("--port").map(String::as_str), Some("0"));
        assert_eq!(flags.get("--data-dir").map(String::as_str), Some("/tmp/x"));
    }
}
