//! `mnemora` daemon binary — launcher + lifecycle (task T12, PA10; decisions
//! D18/D20). Contracts: `docs/plan.md` §3 runtime layout, `odd/tasks/plan-v1.md`
//! T12, and the frozen T9 endpoint map in `tools/typescript/src/daemon.js`.
//!
//! Subcommands (std argument parsing, no CLI framework dependency):
//!
//! - `run [--port 7461] [--bind 127.0.0.1] [--data-dir ~/.mnemora/data]
//!   [--mnemora-url URL] [--log-level LEVEL]` — daemon mode (HTTP API, single
//!   writer, pidfile).
//! - `ps [--data-dir DIR]` — pidfile + `/health` probe.
//! - `stop [--data-dir DIR]` — graceful stop (flag file polled by the
//!   daemon; the daemon also handles SIGTERM/SIGINT and removes its pidfile).
//! - `logs [-f] [--data-dir DIR]` — print the log (`-f` follows, including
//!   across a size-based rotation).
//! - `backup <path> [--force] [--data-dir DIR]` — write a `VACUUM INTO` copy of
//!   the data directory's database and print the bytes written; `--force`
//!   replaces an existing backup file.
//! - `restore <path> [--verify-only] [--yes] [--data-dir DIR]` — verify a
//!   backup read-only (integrity + canonical tables; `--verify-only` stops at
//!   the report), then install it over the database and drop the journal
//!   sidecars of the file it replaced. Refused when the data directory holds no
//!   database, without `--yes`, and while the daemon recorded in that data
//!   directory's pidfile answers (`stop` it first). The refusal is scoped to
//!   that pidfile, not to the contract port: the pidfile names exactly the
//!   process that owns this data directory's database, which is the file a
//!   restore replaces, so a daemon serving another data dir on any port never
//!   blocks a restore and one on another port is never missed.
//! - `bind-scope <scope> --project <engram-project> [--force] [--data-dir DIR]
//!   — the human-curated writer for `mq_scope_bindings` (D15/S17): it maps a
//!   canonical scope id to the Engram project the promotion pipeline looks up,
//!   so promotion stops returning nothing for a scope nobody bound. A project
//!   already bound to another scope needs `--force` (an accidental second scope
//!   would move every promoted ref), and the write is refused while the daemon
//!   recorded in that data directory's pidfile answers (`stop` it first — the
//!   store is single-writer SQLite). `--show <scope>` is the read half: it
//!   prints the scope's active bindings and writes nothing.
//! - `hook commit [--root DIR] [--data-dir DIR]` — the deterministic
//!   post-commit trigger (S2): resolve the repository's canonical scope, read
//!   HEAD's changed paths (locale-independent git), map them to bridged code
//!   symbols and queue one typed `fact_revalidation` review candidate per
//!   affected fact — one write transaction, no LLM, no job, no watcher. The
//!   summary line names the count, the affected fact ids and the commit; a
//!   replay of the same commit queues nothing new.
//! - `incident [\"text\" [--category bug|gap|confusion|perf]] [--data-dir DIR]` —
//!   the first-party incident ledger (round v1.5.x, T2 [S4]): the human records
//!   what failed, was missing or was confusing in their OWN workflow, so the
//!   product's developer can improve it. Deliberate by construction — nothing is
//!   captured automatically and nothing is sent anywhere (not telemetry): one
//!   local row in the user's own database. `--list` prints the waiting incidents
//!   (id, category, when it was filed, truncated text), and `--resolve <id>` /
//!   `--dismiss <id>` close one; the category is echoed back, a declared-private
//!   span is stored as `[REDACTED]`, and an id that is not a waiting incident of
//!   this scope is refused by id with the remedy named.
//! - `doctor [--data-dir DIR] [--json]` — the same diagnostic payload as
//!   `GET /doctor`; exit 0 when no check fails, 1 otherwise.
//! - `service [--port N] [--bind ADDR] [--data-dir DIR] [--log-level L]
//!   [--unit-path FILE]` — print a systemd --user unit whose `ExecStart` is
//!   this binary's `run` with the flags as given (`--unit-path` writes the unit
//!   to that file instead). `service start` / `service stop` print the
//!   `systemctl --user` copy-paste lines for that unit; they run no process
//!   management behind systemd's back. The install is the caller's redirect:
//!   `mnemora service > ~/.config/systemd/user/mnemora.service`.
//! - `install [--port N] [--bind ADDR] [--data-dir DIR] [--log-level L]
//!   [--check]` — the automated form of the manual deployment in
//!   `docs/install.md` §9: it renders the same unit `service` prints (always
//!   with the absolute `--data-dir`), writes it to the standard per-user unit
//!   directory (`$XDG_CONFIG_HOME/systemd/user`, else
//!   `$HOME/.config/systemd/user` — never a system path, so no sudo), and
//!   prints the `systemctl --user` lines and the extension's `pnpm install` /
//!   `pi install` commands instead of running them: zero network, no process
//!   management. It owns the file it writes ([`install::UNIT_MARKER`] is its
//!   first line), so a re-run leaves a current unit untouched (`unchanged`)
//!   and rewrites a stale one (`updated`); a unit it did not write, a relative
//!   `--data-dir` and a missing user home are refused with one legible line
//!   and nothing written. `--check` reports and prints the unit it would
//!   write, writing nothing.
//! - `--version` / `-V` / `version` — print the crate version.
//!
//! Observability (T12 hardening): every log line is
//! `<rfc3339> <LEVEL> <request_id> <message>` (the request id is the empty
//! string for lines that do not belong to one HTTP request, which renders as
//! two consecutive spaces), filtered by `--log-level` (`error|warn|info|debug`,
//! default `info`, `MNEMORA_LOG_LEVEL` accepted, flag wins) and rotated by size:
//! before a write the log is renamed to `<name>.1` when it already passed
//! `LOG_ROTATE_BYTES` (8 MiB; `MNEMORA_LOG_MAX_BYTES` operator override). One
//! previous file is kept, a second rotation replaces it.
//!
//! Startup job drain (S2, D27-PA3): `run` drains the post-commit job queue
//! once before it announces its listening URL — at most [`DRAIN_JOB_CAP`] jobs,
//! the network outside every transaction, and a refused fetch left `queued` for
//! the next drain or a manual `POST /jobs/run`.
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
mod install;
mod pipeline;
mod telemetry;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use engine::scope::ConfigBindings;
use engine::store::{Store, backup as store_backup, scope_bindings};
use serde_json::{Value, json};

/// Contract default port (PA10).
const DEFAULT_PORT: u16 = 7461;
/// Contract default bind: loopback only (the API is local-first).
const DEFAULT_BIND: &str = "127.0.0.1";
/// Health-probe window used by `ps`, `stop` and the single-instance check.
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// `stop` waits this long for the daemon to remove its pidfile.
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Default log level: `info` (spec default; the flag and the env override it).
const DEFAULT_LOG_LEVEL: Level = Level::Info;
/// Environment override of the log level (`--log-level` wins when both are set).
const LOG_LEVEL_ENV: &str = "MNEMORA_LOG_LEVEL";
/// Rotate the log before appending past this size (8 MiB).
const LOG_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
/// Operator override of the rotation threshold (keeps rotation tests small).
const LOG_ROTATE_BYTES_ENV: &str = "MNEMORA_LOG_MAX_BYTES";
/// Suffix of the single kept previous log file (`<name>.1`).
const LOG_ROTATE_SUFFIX: &str = ".1";
/// systemd --user unit name the copy-paste blocks name.
const SERVICE_UNIT_NAME: &str = "mnemora.service";
/// Unit description (F1: fixed text, not derived from the flags).
const SERVICE_DESCRIPTION: &str = "Mnemora Quipu — graph second brain daemon";
/// Upper bound of one automatic startup job drain, in jobs (S2).
const DRAIN_JOB_CAP: usize = 8;

/// Process-wide graceful-shutdown flag set by SIGTERM/SIGINT.
static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

/// Severity of one log line.
///
/// Declaration order is the filter order (`Error < Warn < Info < Debug`), so
/// `--log-level warn` keeps errors and warnings and drops the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

impl Level {
    /// Literal used in the log line (`ERROR`..`DEBUG`).
    fn label(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    /// Parse an operator-supplied name, case-insensitively.
    fn from_name(name: &str) -> Option<Level> {
        match name.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Level::Error),
            "warn" | "warning" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            _ => None,
        }
    }
}

/// Buffered append-only log (`~/.mnemora/mnemora.log`). One handle behind a
/// mutex: every daemon thread appends a whole line and flushes it, so `logs`
/// sees it immediately while the file handle stays buffered.
///
/// Line format is `<rfc3339> <LEVEL> <request_id> <message>`; the rotation
/// size is tracked in memory (no `stat` per line) and reset when the file is
/// renamed away.
pub struct Logger {
    path: PathBuf,
    level: Level,
    max_bytes: u64,
    sink: Mutex<LogSink>,
}

struct LogSink {
    file: std::fs::File,
    /// Bytes already in `file`, used only to decide the rotation point.
    written: u64,
}

impl Logger {
    pub fn new(path: &Path) -> io::Result<Logger> {
        Logger::with_options(path, DEFAULT_LOG_LEVEL, LOG_ROTATE_BYTES)
    }

    /// Logger with an explicit level and rotation threshold (the daemon passes
    /// the resolved flag/env values; tests pass a tiny threshold).
    pub fn with_options(path: &Path, level: Level, max_bytes: u64) -> io::Result<Logger> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = open_log_file(path)?;
        let written = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        Ok(Logger {
            path: path.to_owned(),
            level,
            max_bytes,
            sink: Mutex::new(LogSink { file, written }),
        })
    }

    /// Info line with no request id (lifecycle and connection messages).
    pub fn log(&self, message: &str) {
        self.log_at(Level::Info, "", message);
    }

    /// Append one line when `level` passes the configured filter.
    ///
    /// Control characters are flattened to spaces first: an error message can
    /// carry caller-supplied text (a request path, a query value), and one log
    /// line must stay one line.
    pub fn log_at(&self, level: Level, request_id: &str, message: &str) {
        if level > self.level {
            return;
        }
        let Ok(mut sink) = self.sink.lock() else {
            return;
        };
        // Rotation is decided before the write: a line never lands in a file
        // past the threshold, and a failed rotation keeps appending instead of
        // losing the line.
        if sink.written > self.max_bytes {
            let _ = self.rotate(&mut sink);
        }
        let message = sanitize_log_message(message);
        let line = format!(
            "{} {} {} {message}\n",
            rfc3339_now(),
            level.label(),
            request_id
        );
        let _ = sink.file.write_all(line.as_bytes());
        let _ = sink.file.flush();
        sink.written = sink.written.saturating_add(line.len() as u64);
    }

    /// Move the current file to `<name>.1` and continue on a fresh one.
    ///
    /// Unix `rename` replaces the previous `.1` atomically; the fallback covers
    /// platforms whose `rename` refuses an existing target (Windows).
    fn rotate(&self, sink: &mut LogSink) -> io::Result<()> {
        let rotated = rotated_log_path(&self.path);
        if let Err(error) = fs::rename(&self.path, &rotated) {
            fs::remove_file(&rotated)?;
            fs::rename(&self.path, &rotated).map_err(|retry| {
                io::Error::new(
                    retry.kind(),
                    format!("rename {} to {}: {retry} (after {error})", self.path.display(), rotated.display()),
                )
            })?;
        }
        sink.file = open_log_file(&self.path)?;
        sink.written = 0;
        Ok(())
    }
}

/// `<name>.1` next to the log file (one previous file is kept).
fn rotated_log_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(LOG_ROTATE_SUFFIX);
    PathBuf::from(name)
}

/// Open the log for appending, owner-only like every other runtime file.
fn open_log_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    open_runtime_file(path, &mut options)
}

/// Flatten CR/LF so caller-supplied text cannot forge a second log line.
fn sanitize_log_message(message: &str) -> String {
    if message.contains(['\n', '\r']) {
        message.replace(['\n', '\r'], " ")
    } else {
        message.to_owned()
    }
}

/// Effective log level: flag wins over the environment, else the default.
fn resolve_log_level(flag: Option<&str>, env: Option<&str>) -> Result<Level, String> {
    if let Some(raw) = flag {
        return Level::from_name(raw).ok_or_else(|| invalid_log_level("--log-level", raw));
    }
    match env.map(str::trim).filter(|raw| !raw.is_empty()) {
        Some(raw) => Level::from_name(raw).ok_or_else(|| invalid_log_level(LOG_LEVEL_ENV, raw)),
        None => Ok(DEFAULT_LOG_LEVEL),
    }
}

fn invalid_log_level(source: &str, raw: &str) -> String {
    format!("{source} must be one of error|warn|info|debug, got {raw:?}")
}

/// Rotation threshold: `MNEMORA_LOG_MAX_BYTES` when set to a positive integer.
fn log_max_bytes() -> u64 {
    match std::env::var(LOG_ROTATE_BYTES_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
    {
        Some(bytes) if bytes > 0 => bytes,
        _ => LOG_ROTATE_BYTES,
    }
}

/// RFC3339 UTC with milliseconds, the format every timestamp in this project
/// uses (`strftime('%Y-%m-%dT%H:%M:%fZ','now')` in SQL, this in Rust).
fn rfc3339_now() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_rfc3339(now.as_secs(), now.subsec_millis())
}

fn format_rfc3339(unix_secs: u64, millis: u32) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 → (year, month,
/// day). Pure integer arithmetic, no chrono dependency.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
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
     \x20 mnemora run [--port N] [--bind ADDR] [--data-dir DIR] [--mnemora-url URL] [--log-level LEVEL]\n\
     \x20 mnemora ps [--data-dir DIR]\n\
     \x20 mnemora stop [--data-dir DIR]\n\
     \x20 mnemora logs [-f] [--data-dir DIR]\n\
     \x20 mnemora backup <path> [--force] [--data-dir DIR]\n\
     \x20 mnemora restore <path> [--verify-only] [--yes] [--data-dir DIR]\n\
     \x20 mnemora bind-scope <scope> --project <engram-project> [--force] [--data-dir DIR]\n\
     \x20 mnemora bind-scope --show <scope> [--data-dir DIR]\n\
     \x20 mnemora doctor [--data-dir DIR] [--json]\n\
     \x20 mnemora hook commit [--root DIR] [--data-dir DIR]\n\
     \x20 mnemora incident \"text\" [--category bug|gap|confusion|perf] [--data-dir DIR]\n\
     \x20 mnemora incident --list [--data-dir DIR]\n\
     \x20 mnemora incident --resolve <id>|--dismiss <id> [--data-dir DIR]\n\
     \x20 mnemora service [--port N] [--bind ADDR] [--data-dir DIR] [--log-level LEVEL] [--unit-path FILE]\n\
     \x20 mnemora service start|stop [--port N] [--bind ADDR] [--data-dir DIR] [--log-level LEVEL]\n\
     \x20 mnemora install [--port N] [--bind ADDR] [--data-dir DIR] [--log-level LEVEL] [--check]\n\
     \x20 mnemora --version\n\
     \n\
     run flags:\n\
     \x20 --port N        HTTP port (default 7461; 0 binds an ephemeral port)\n\
     \x20 --bind ADDR     bind address (default 127.0.0.1, loopback only)\n\
     \x20 --data-dir DIR  data directory (default ~/.mnemora/data)\n\
     \x20 --mnemora-url U self URL recorded in the pidfile (default from --bind/--port)\n\
     \x20 --log-level L   error|warn|info|debug (default info; env MNEMORA_LOG_LEVEL)\n\
     logs flags:\n\
     \x20 -f              follow the log file\n\
     backup/restore flags:\n\
     \x20 --force         replace an existing backup file (backup)\n\
     \x20 --verify-only   print the verification report and install nothing (restore)\n\
     \x20 --yes           replace the installed database (restore)\n\
     bind-scope flags:\n\
     \x20 --project P     Engram project this scope is bound to (required to write)\n\
     \x20 --force         rebind a project that is already bound to another scope\n\
     \x20 --show SCOPE    print the active bindings of SCOPE and write nothing\n\
     doctor flags:\n\
     \x20 --json          print the raw `GET /doctor` payload instead of a summary\n\
     hook (deterministic post-commit trigger, S2):\n\
     \x20 commit          queue fact_revalidation review candidates for the facts whose\n\
     \x20                 bridge points at code the last commit touched\n\
     \x20 --root DIR      repository to read HEAD from (default: the current directory)\n\
     \x20                 positional arguments after commit are ignored (git hook\n\
     \x20                 conventions); no job is enqueued or executed\n\
     \x20 nothing watches the filesystem: mnemora hook commit runs only when it is\n\
     \x20 invoked (e.g. from a git post-commit hook)\n\
     incident (your own record of what failed, was missing or was confusing):\n\
     \x20 \"text\"          what happened, in your words (one quoted argument)\n\
     \x20 --category C    bug|gap|confusion|perf (default bug; printed back)\n\
     \x20 --list          print the waiting incidents: id, category, filed at, text\n\
     \x20 --resolve ID    close incident ID as resolved\n\
     \x20 --dismiss ID    close incident ID as dismissed\n\
     \x20 text marked <private>...</private> is stored as [REDACTED]; nothing is sent\n\
     \x20 anywhere (no telemetry, no auto-capture): the ledger is local rows in your\n\
     \x20 own database, and closing an incident keeps its text\n\
     service (systemd --user):\n\
     \x20 no verb         print the unit; redirect it into ~/.config/systemd/user/mnemora.service\n\
     \x20 start|stop      print the systemctl --user lines that install/remove that unit\n\
     \x20 --unit-path F   write the unit to F instead of stdout (absolute; parent must exist)\n\
     install (systemd --user, no sudo: one file, then commands to copy):\n\
     \x20 no verb         write the unit `service` renders (this binary + the absolute\n\
     \x20                 --data-dir) to $XDG_CONFIG_HOME/systemd/user/mnemora.service,\n\
     \x20                 else $HOME/.config/systemd/user/mnemora.service, then print\n\
     \x20                 the systemctl --user lines and the extension's pnpm install\n\
     \x20                 and pi install commands (printed, never run: no network)\n\
     \x20 --check         print the report and the unit it would write; write nothing\n\
     \x20 a unit without the mnemora install marker, a relative --data-dir and a\n\
     \x20 missing HOME/XDG_CONFIG_HOME are refused with one line and nothing written\n"
}

/// `--port`: a TCP port, or `None` when the flag was not given (each command
/// decides what its own default is).
fn parse_port(raw: Option<&str>) -> Result<Option<u16>, String> {
    match raw {
        Some(raw) => raw
            .parse()
            .map(Some)
            .map_err(|_| format!("--port must be a TCP port (0..=65535), got {raw:?}")),
        None => Ok(None),
    }
}

/// Flags of a command that takes no positional argument.
fn parse_flags(args: &[String]) -> Result<BTreeMap<String, String>, String> {
    let (flags, positionals) = parse_args(args)?;
    match positionals.first() {
        Some(extra) => Err(format!("unknown argument {extra:?} (see mnemora --help)")),
        None => Ok(flags),
    }
}

/// `--flag value` / `--flag=value` pairs plus boolean switches, and the bare
/// arguments in the order they appeared (`backup`/`restore` take one path).
fn parse_args(args: &[String]) -> Result<(BTreeMap<String, String>, Vec<String>), String> {
    let mut flags = BTreeMap::new();
    let mut positionals = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if !arg.starts_with('-') {
            positionals.push(arg.clone());
            index += 1;
            continue;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (arg.clone(), None),
        };
        match name.as_str() {
            "--port" | "--bind" | "--data-dir" | "--mnemora-url" | "--log-level"
            | "--unit-path" | "--project" | "--show" => {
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
            "--json" => {
                flags.insert("json".to_owned(), "1".to_owned());
            }
            "--force" | "--yes" | "--verify-only" => {
                flags.insert(name.trim_start_matches("--").to_owned(), "1".to_owned());
            }
            other => return Err(format!("unknown argument {other:?} (see mnemora --help)")),
        }
        index += 1;
    }
    Ok((flags, positionals))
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
        Some("backup") => cmd_backup(&args[1..]),
        Some("restore") => cmd_restore(&args[1..]),
        Some("bind-scope") => cmd_bind_scope(&args[1..]),
        Some("doctor") => cmd_doctor(parse_flags(&args[1..])?),
        Some("hook") => cmd_hook(&args[1..]),
        Some("incident") => cmd_incident(&args[1..]),
        Some("service") => cmd_service(&args[1..]),
        Some("install") => install::install(&args[1..]),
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
    // Resolved first: a bad level must fail before any state file is created.
    let level = resolve_log_level(
        flags.get("--log-level").map(String::as_str),
        std::env::var(LOG_LEVEL_ENV).ok().as_deref(),
    )?;
    let data_dir = data_dir_flag(&flags)?;
    let paths = paths_for(data_dir);
    let port = parse_port(flags.get("--port").map(String::as_str))?.unwrap_or(DEFAULT_PORT);
    let bind = flags.get("--bind").cloned().unwrap_or_else(|| DEFAULT_BIND.to_owned());

    // The runtime directory first: creating it through the data directory
    // below would hide whether this process created it (and would leave it at
    // the umask mode instead of `0o700`).
    ensure_runtime_dir(&paths.home)
        .map_err(|error| format!("cannot create state directory {}: {error}", paths.home.display()))?;
    fs::create_dir_all(&paths.data_dir)
        .map_err(|error| format!("cannot create data directory {}: {error}", paths.data_dir.display()))?;
    let logger = Logger::with_options(&paths.log_path, level, log_max_bytes())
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

    // S2: the post-commit queue drains once here, before the process announces
    // its listening URL, so a client that reads readiness never sees a
    // half-drained queue. Bounded, offline-safe and outside every write
    // transaction (`pipeline::run_next_job` owns the PA3 shape).
    let drain = drain_pending_jobs(&state, DRAIN_JOB_CAP);
    state.logger.log(&format!(
        "jobs drain: executed={} retried={} cap={}{}",
        drain.executed,
        drain.retried,
        DRAIN_JOB_CAP,
        match &drain.error {
            Some(error) => format!(" error={error}"),
            None => String::new(),
        }
    ));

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

/// What one [`drain_pending_jobs`] pass did (the daemon logs it verbatim).
#[derive(Default)]
struct DrainReport {
    /// Jobs the pass dequeued and executed (one attempt each).
    executed: usize,
    /// Of those, the ones returned to `queued` because their fetch was refused.
    retried: usize,
    /// The store error that stopped the pass early, if any.
    error: Option<String>,
}

/// Drain the post-commit job queue ONCE at startup (S2, D27-PA3 outbox).
///
/// The queue rows are already durable at COMMIT — whichever request enqueued
/// them (`/sync` through `registry::sync_manifest`) wrote them inside its own
/// write transaction — so what a restart could still lose is the *execution*:
/// nothing used to call `run_next_job` except a manual `POST /jobs/run`. This
/// pass is that missing trigger.
///
/// The PA3 shape holds on every iteration: [`pipeline::run_next_job`] claims the
/// row in one write transaction, performs the network work outside every
/// transaction, and closes the row in another. The configured context7 base
/// ([`api::context7_probe_url`]: `MNEMORA_CONTEXT7_URL`, else the documented
/// production URL) is the only base a request-less drain can use, `/jobs/run`
/// takes its own per request.
///
/// Offline-safe and idempotent by construction: a refused fetch moves its row
/// back to `queued` AFTER the loop — never deleted, never terminally `failed` —
/// so the next drain or a manual `POST /jobs/run` retries it, the requeued row
/// cannot be executed twice by this same pass, and the claim state
/// (`queued` → `running`) keeps a concurrent HTTP request from claiming it too.
/// The pass is bounded to `cap` jobs and stops at the first store error, which
/// it reports instead of failing the start.
fn drain_pending_jobs(state: &api::DaemonState, cap: usize) -> DrainReport {
    let mut report = DrainReport::default();
    let body = json!({"base_url": api::context7_probe_url()});
    let mut refused = Vec::new();
    while report.executed < cap {
        match pipeline::run_next_job(state, &state.scope, &body) {
            // An empty queue is the normal end of the drain.
            Ok(outcome) if outcome["executed"].as_u64() == Some(0) => break,
            Ok(outcome) => {
                report.executed += 1;
                if outcome["job"]["status"] == json!("failed")
                    && let Some(job_id) = outcome["job"]["id"].as_i64()
                {
                    refused.push(job_id);
                }
            }
            Err(error) => {
                report.error = Some(error.message().to_owned());
                break;
            }
        }
    }
    if refused.is_empty() {
        return report;
    }
    // One write transaction after the loop, so this pass cannot re-dequeue the
    // rows it just requeued and the retry history stays in `attempts`.
    let requeued = state.store.write(|tx| {
        for job_id in &refused {
            engine::registry::requeue_failed_job(tx, *job_id)?;
        }
        Ok(())
    });
    match requeued {
        Ok(()) => report.retried = refused.len(),
        Err(error) => {
            report.error = Some(format!(
                "cannot requeue {} drained job(s): {error}",
                refused.len()
            ));
        }
    }
    report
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

/// `mnemora doctor`: the same diagnostic payload as `GET /doctor`, built
/// locally from the store (no daemon required).
///
/// Scope resolution mirrors `run` (config → git → fail-closed), so the checks
/// that are scope-scoped describe the same scope the daemon serves when both
/// run from the same directory. Exit code: 0 when no check is `fail`, 1
/// otherwise.
fn cmd_doctor(flags: BTreeMap<String, String>) -> Result<i32, String> {
    let paths = paths_for(data_dir_flag(&flags)?);
    let store = Store::open(&paths.db_path)
        .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;
    let cwd = std::env::current_dir().map_err(|error| format!("cannot read cwd: {error}"))?;
    let scope = engine::scope::resolve(&cwd, &ConfigBindings::load(), None)
        .map_err(|error| format!("cannot resolve the canonical scope: {error}"))?;
    let engram = engine::engram_reader::ReaderConfig::new();
    let context7_base_url = api::context7_probe_url();
    let payload = api::doctor_report(&api::DoctorContext {
        store: &store,
        db_path: &paths.db_path,
        scope: &scope,
        engram_base_url: &engram.base_url,
        context7_base_url: &context7_base_url,
    });
    if flags.contains_key("json") {
        println!("{payload}");
    } else {
        print!("{}", api::format_doctor(&payload));
    }
    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    Ok(i32::from(!ok))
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
        if length < position {
            // The log rotated under us (`<name>.1` + a fresh file): the old
            // handle points at the rotated file, so reopen the live one and
            // restart the read instead of stalling until it grows past the old
            // offset.
            file = std::fs::File::open(&paths.log_path)
                .map_err(|error| format!("cannot reopen log {}: {error}", paths.log_path.display()))?;
            position = 0;
        }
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

/// The one positional argument of `backup` / `restore`: the backup file.
fn positional_path(positionals: &[String], command: &str) -> Result<PathBuf, String> {
    match positionals {
        [path] => Ok(PathBuf::from(path)),
        [] => Err(format!(
            "{command} needs a backup file path (see mnemora --help)"
        )),
        [_, extra, ..] => Err(format!(
            "unexpected extra argument {extra:?} (see mnemora --help)"
        )),
    }
}

/// Refuse a data directory that holds no database: `backup` / `restore` name an
/// existing installation (`mnemora run` creates it); they never invent one.
fn require_installed_db(db_path: &Path, action: &str) -> Result<(), String> {
    if db_path.exists() {
        return Ok(());
    }
    Err(format!(
        "cannot {action} {}: no mnemora database there (check --data-dir; `mnemora run` creates it)",
        db_path.display()
    ))
}

/// `<db>-wal` / `<db>-shm`: the journal sidecars SQLite keeps beside a database.
fn db_sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    let mut name = db_path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Dot-prefixed staging copy beside the database (the naming habit of the
/// store's own `.…migrate.lock`): the backup lands here and is renamed into
/// place once it is complete.
fn restore_staging_path(db_path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(db_path.file_name().unwrap_or_default());
    name.push(".restore-tmp");
    db_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(name)
}

/// Refuse a restore while the daemon that owns this data directory answers.
///
/// The probe is the `ps`/`stop` primitive over `paths.pid_path`: that pidfile
/// records the process serving this data directory together with its self URL,
/// so the check follows the daemon that actually holds the database a restore
/// replaces — a daemon on another port is still seen, and a daemon serving
/// another data dir never blocks this one. A missing or malformed pidfile names
/// no daemon, so nothing is refused.
fn refuse_while_running(paths: &Paths) -> Result<(), String> {
    let Some(info) = read_pidfile(&paths.pid_path) else {
        return Ok(());
    };
    if probe_health(&info.url) {
        return Err(format!(
            "stop the daemon first: the daemon recorded in {} is answering at {} (mnemora stop)",
            paths.pid_path.display(),
            info.url
        ));
    }
    Ok(())
}

/// The `--verify-only` report: one `key: value` line per verified fact.
fn format_verify_report(report: &store_backup::VerifyReport) -> String {
    format!(
        "backup: {}\nbytes: {}\nintegrity: {}\nschema_version: {}\ntables: {}/{}\n",
        report.path.display(),
        report.bytes,
        report.integrity,
        report.schema_version,
        report.tables.len(),
        store_backup::CANONICAL_TABLES.len(),
    )
}

/// `mnemora backup <path> [--force]`: a `VACUUM INTO` copy of the data
/// directory's database.
///
/// `VACUUM INTO` refuses an existing target, so the overwrite is explicit:
/// without `--force` an existing file is a refusal (and stays untouched), with
/// it the old copy is removed first and the new one is written by SQLite.
fn cmd_backup(args: &[String]) -> Result<i32, String> {
    let (flags, positionals) = parse_args(args)?;
    let target = positional_path(&positionals, "backup")?;
    let paths = paths_for(data_dir_flag(&flags)?);
    // Before the overwrite check: `--force` against a wrong `--data-dir` must
    // not delete a good backup and then refuse to write a new one.
    require_installed_db(&paths.db_path, "back up")?;
    if target.exists() {
        if !flags.contains_key("force") {
            return Err(format!(
                "backup file {} already exists; pass --force to overwrite it",
                target.display()
            ));
        }
        fs::remove_file(&target)
            .map_err(|error| format!("cannot replace backup {}: {error}", target.display()))?;
    }
    // A plain connection, not `Store::open`: a backup must not migrate, lock or
    // otherwise write the database it copies (`VACUUM INTO` reads its own
    // snapshot, so a running daemon is not a hazard), and the store's typed
    // channels cannot carry the backup error.
    let conn = rusqlite::Connection::open(&paths.db_path)
        .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;
    let bytes = store_backup::backup(&conn, &target)
        .map_err(|error| format!("cannot back up {}: {error}", paths.db_path.display()))?;
    println!("backup: {bytes} bytes written to {}", target.display());
    Ok(0)
}

/// `mnemora restore <path> [--verify-only] [--yes]`: verify a backup, then
/// install it over the data directory's database.
///
/// Order matters: the copy is judged first (a corrupt backup never gets as far
/// as a refusal about the install), `--verify-only` stops there, and the
/// install itself needs an existing installation, an explicit `--yes` and no
/// daemon answering for this data directory.
fn cmd_restore(args: &[String]) -> Result<i32, String> {
    let (flags, positionals) = parse_args(args)?;
    let source = positional_path(&positionals, "restore")?;
    let paths = paths_for(data_dir_flag(&flags)?);
    let report = store_backup::verify(&source).map_err(|error| error.to_string())?;
    if flags.contains_key("verify-only") {
        print!("{}", format_verify_report(&report));
        return Ok(0);
    }
    require_installed_db(&paths.db_path, "restore into")?;
    if !flags.contains_key("yes") {
        return Err(format!(
            "refusing to overwrite {} without --yes (the database is replaced, not merged)",
            paths.db_path.display()
        ));
    }
    refuse_while_running(&paths)?;
    // Staged, then renamed: an interrupted copy leaves the working database
    // exactly as it was instead of replacing it with half a file.
    let staging = restore_staging_path(&paths.db_path);
    fs::copy(&source, &staging).map_err(|error| {
        format!(
            "cannot stage {} at {}: {error}",
            source.display(),
            staging.display()
        )
    })?;
    // Privacy (JD-B-002): the installed database takes the owner-only mode the
    // store keeps on its own file, not whatever mode the backup file carried.
    restrict_runtime_file(&staging)
        .map_err(|error| format!("cannot restrict {}: {error}", staging.display()))?;
    fs::rename(&staging, &paths.db_path).map_err(|error| {
        format!(
            "cannot install {} over {}: {error}",
            source.display(),
            paths.db_path.display()
        )
    })?;
    // Sidecars of the database just replaced: a killed daemon leaves them
    // behind, and the installed file must never be paired with a foreign
    // journal (SQLite would replay it onto a database it does not describe).
    for suffix in ["-wal", "-shm"] {
        let sidecar = db_sidecar(&paths.db_path, suffix);
        if sidecar.exists() {
            fs::remove_file(&sidecar).map_err(|error| {
                format!("cannot remove stale journal {}: {error}", sidecar.display())
            })?;
        }
    }
    println!(
        "restored {} into {} ({} bytes)",
        source.display(),
        paths.db_path.display(),
        report.bytes
    );
    Ok(0)
}

/// One canonical scope id, or the S10 refusal: the rejected value plus the
/// shape it expected (D10 fail-closed — nothing is normalized or guessed, so
/// `bind-scope` can never write a scope no resolver would produce).
fn parse_scope_id(raw: &str) -> Result<engine::scope::ScopeId, String> {
    raw.parse()
        .map_err(|error: engine::scope::ScopeParseError| error.to_string())
}

/// `mnemora bind-scope <scope> --project <engram-project> [--force]`: the
/// human-curated writer for `mq_scope_bindings` (S17/D15).
///
/// `--show <scope>` is the read half: it prints that scope's active bindings and
/// writes nothing. Everything the request itself decides (the scope id, the
/// project name) is validated before the store is opened, so a bad request
/// leaves no trace; the write then needs an existing installation and a data
/// directory whose daemon is not answering (single-writer SQLite).
fn cmd_bind_scope(args: &[String]) -> Result<i32, String> {
    let (flags, positionals) = parse_args(args)?;
    let paths = paths_for(data_dir_flag(&flags)?);
    if let Some(raw) = flags.get("--show") {
        if let Some(extra) = positionals.first() {
            return Err(format!(
                "unexpected extra argument {extra:?} (see mnemora --help)"
            ));
        }
        let scope = parse_scope_id(raw)?;
        require_installed_db(&paths.db_path, "read bindings from")?;
        let store = Store::open(&paths.db_path)
            .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;
        let projects = store
            .with_connection(|conn| scope_bindings::active_bindings(conn, &scope))
            .map_err(|error| format!("cannot read the bindings of {scope}: {error}"))?;
        if projects.is_empty() {
            println!("{scope}: no bindings");
        }
        for project in projects {
            println!("{scope}: engram {project}");
        }
        return Ok(0);
    }
    let scope = match positionals.as_slice() {
        [raw] => parse_scope_id(raw)?,
        [] => return Err("bind-scope needs a scope id (see mnemora --help)".to_owned()),
        [_, extra, ..] => {
            return Err(format!(
                "unexpected extra argument {extra:?} (see mnemora --help)"
            ));
        }
    };
    let Some(project) = flags.get("--project") else {
        return Err(
            "bind-scope needs --project <engram-project> (see mnemora --help)".to_owned(),
        );
    };
    // D15 fail-closed: an empty name is not an Engram project, and binding it
    // would be exactly the invented binding the table exists to prevent.
    if project.trim().is_empty() {
        return Err(
            "bind-scope needs a non-empty --project <engram-project> (see mnemora --help)"
                .to_owned(),
        );
    }
    require_installed_db(&paths.db_path, "bind a scope in")?;
    refuse_while_running(&paths)?;
    let canonical = scope.to_string();
    let store = Store::open(&paths.db_path)
        .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;
    let current = store
        .with_connection(|conn| {
            scope_bindings::find_binding(conn, scope_bindings::ENGRAM_SCOPE_KIND, project)
        })
        .map_err(|error| format!("cannot read the current binding of {project:?}: {error}"))?;
    // Re-binding the pair that is already active changes nothing, so it needs no
    // consent; moving a live project to another scope overwrites a human
    // decision and does.
    if let Some(bound) = current
        && bound != canonical
        && !flags.contains_key("force")
    {
        return Err(format!(
            "engram project {project:?} is already bound to {bound}; pass --force to rebind it to {canonical}"
        ));
    }
    store
        .write(|tx| scope_bindings::bind(tx, &scope, project))
        .map_err(|error| format!("cannot bind {canonical} to {project:?}: {error}"))?;
    println!("bound {canonical} to engram {project}");
    Ok(0)
}

/// Which `systemctl --user` block `mnemora service start|stop` prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceVerb {
    Start,
    Stop,
}

/// The systemd --user unit for `run` with these flags (`render_service_unit`,
/// F1/F4).
///
/// Only what the caller gave appears, in the canonical flag order: a flag the
/// caller did not pass is left to `run`'s own default instead of being frozen
/// into the unit. The log level becomes `Environment=MNEMORA_LOG_LEVEL` (the
/// daemon reads that variable; the flag is not repeated in `ExecStart`), and
/// the binary path is this process's `current_exe()` — resolved here, at render
/// time, so the unit names the binary that rendered it. Pure otherwise: no
/// filesystem access, so the same inputs always render the same bytes.
fn render_service_unit(
    port: Option<u16>,
    bind: Option<&str>,
    data_dir: Option<&Path>,
    log_level: Option<&str>,
) -> String {
    // `current_exe` cannot fail for a running binary except in exotic sandboxes;
    // the PATH name keeps the unit honest rather than embedding a fake path.
    let binary = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "mnemora".to_owned());
    let mut exec_start = format!("{binary} run");
    if let Some(port) = port {
        exec_start.push_str(&format!(" --port {port}"));
    }
    if let Some(bind) = bind {
        exec_start.push_str(&format!(" --bind {bind}"));
    }
    if let Some(data_dir) = data_dir {
        exec_start.push_str(&format!(" --data-dir {}", data_dir.display()));
    }

    // No `User=` (this is a user unit) and no `WorkingDirectory=`: the daemon
    // resolves its scope from the data it serves, not from a directory the unit
    // would have to invent.
    let mut unit = format!(
        "[Unit]\nDescription={SERVICE_DESCRIPTION}\nAfter=network.target\n\n[Service]\nExecStart={exec_start}\nRestart=on-failure\nRestartSec=2\n"
    );
    if let Some(level) = log_level {
        unit.push_str(&format!("Environment={LOG_LEVEL_ENV}={level}\n"));
    }
    unit.push_str("\n[Install]\nWantedBy=default.target\n");
    unit
}

/// The copy-paste block of `service start|stop` (F3/S4): the only instruction
/// this CLI gives about systemd, with no process management behind it.
fn service_commands(verb: ServiceVerb) -> String {
    match verb {
        ServiceVerb::Start => format!(
            "systemctl --user daemon-reload\nsystemctl --user enable --now {SERVICE_UNIT_NAME}\n"
        ),
        ServiceVerb::Stop => format!(
            "systemctl --user disable --now {SERVICE_UNIT_NAME}\nsystemctl --user stop {SERVICE_UNIT_NAME}\n"
        ),
    }
}

/// `mnemora service [start|stop] [flags]`.
///
/// - no verb: print the unit (`--unit-path FILE` writes it to FILE instead);
/// - `start`: print the unit, then the two lines that install and enable it;
/// - `stop`: print the two lines that disable and stop it.
///
/// Every form is a pure text command: nothing here writes a pidfile, touches a
/// data directory or starts a process.
fn cmd_service(args: &[String]) -> Result<i32, String> {
    let (verb, rest) = match args.first().map(String::as_str) {
        Some("start") => (Some(ServiceVerb::Start), &args[1..]),
        Some("stop") => (Some(ServiceVerb::Stop), &args[1..]),
        Some(other) if !other.starts_with('-') => {
            return Err(format!(
                "unknown service command {other:?} (expected start or stop)"
            ));
        }
        _ => (None, args),
    };
    let flags = parse_flags(rest)?;
    if verb.is_some() && flags.contains_key("--unit-path") {
        return Err(
            "--unit-path is only for `mnemora service` without start/stop (start/stop print commands)"
                .to_owned(),
        );
    }
    let port = parse_port(flags.get("--port").map(String::as_str))?;
    // Validated like `run` validates it, then rendered in the canonical name so
    // the unit text stays byte-stable whatever spelling the caller used.
    let log_level = match flags.get("--log-level").map(String::as_str) {
        Some(raw) => Some(
            Level::from_name(raw)
                .ok_or_else(|| invalid_log_level("--log-level", raw))?
                .label()
                .to_ascii_lowercase(),
        ),
        None => None,
    };
    let unit = render_service_unit(
        port,
        flags.get("--bind").map(String::as_str),
        flags.get("--data-dir").map(Path::new),
        log_level.as_deref(),
    );
    match verb {
        Some(ServiceVerb::Start) => {
            // The unit is printed first: the documented install is a redirect,
            // and `start` is the form that also tells the caller what to run.
            println!("{unit}");
            print!("{}", service_commands(ServiceVerb::Start));
        }
        Some(ServiceVerb::Stop) => print!("{}", service_commands(ServiceVerb::Stop)),
        None => match flags.get("--unit-path") {
            Some(path) => write_unit_file(Path::new(path), &unit)?,
            None => print!("{unit}"),
        },
    }
    Ok(0)
}

/// Write the rendered unit to an explicit absolute path.
///
/// The parent directory is never created: the caller named the file, so a
/// missing directory is an error rather than a directory this process invents
/// (`~/.config/systemd/user` exists on the systemd target).
fn write_unit_file(path: &Path, unit: &str) -> Result<(), String> {
    if !path.is_absolute() {
        return Err(format!(
            "--unit-path must be an absolute path, got {}",
            path.display()
        ));
    }
    fs::write(path, unit)
        .map_err(|error| format!("cannot write unit {}: {error}", path.display()))
}

/// Split `--root <dir>` / `--root=<dir>` out of a `hook` argument list.
///
/// The shared parser is deliberately left alone: `--root` belongs to `hook`
/// only, and widening the global flag list would silently accept (and ignore)
/// the flag on every other command — `mnemora run --root X` must keep saying
/// "unknown argument". Everything else (the daemon flags and the ignored bare
/// git arguments) goes back to [`parse_args`] unchanged.
fn take_root_flag(args: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut root = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--root" {
            index += 1;
            let value = args
                .get(index)
                .ok_or_else(|| "--root needs a value".to_owned())?;
            root = Some(value.clone());
        } else if let Some(value) = arg.strip_prefix("--root=") {
            root = Some(value.to_owned());
        } else {
            rest.push(arg.clone());
        }
        index += 1;
    }
    Ok((root, rest))
}

/// Printed after every `hook commit` run: the hook is not a watcher (S4).
const HOOK_PLACEMENT_NOTE: &str = "note: mnemora hook commit runs only when it is invoked — nothing \
     watches the filesystem";

/// `mnemora hook commit [--root DIR] [--data-dir DIR] [git args ignored]`:
/// the deterministic post-commit trigger (S2).
///
/// Order is the contract: the canonical scope resolves first (the same
/// config → git → fail-closed resolver every command uses, D10, so an
/// ambiguous directory is refused before anything else happens), then HEAD is
/// read, then the candidates are queued in ONE write transaction. Every
/// decision the repository itself owns is validated before the store is
/// opened, so a refused run leaves no trace; a data directory without an
/// installation is refused too — a git hook never invents a database.
///
/// No job is enqueued or executed (PA3's queue belongs to `/sync` +
/// `POST /jobs/run`), and the daemon may be running: the store's single-writer
/// channel and busy timeout serialize the write, so a frequent hook never needs
/// `mnemora stop`.
fn cmd_hook(args: &[String]) -> Result<i32, String> {
    let rest = match args.first().map(String::as_str) {
        Some("commit") => &args[1..],
        Some(other) if !other.starts_with('-') => {
            return Err(format!("unknown hook command {other:?} (expected commit)"));
        }
        _ => return Err("hook needs a command (commit) (see mnemora --help)".to_owned()),
    };
    // Git hands hooks arguments of its own (a hook script forwarding "$@" is a
    // documented install pattern), so bare arguments are ignored. An unknown
    // *option* still fails closed: it is a typo, not a git convention.
    let (root_flag, hook_args) = take_root_flag(rest)?;
    let (flags, _git_args) = parse_args(&hook_args)?;
    let paths = paths_for(data_dir_flag(&flags)?);
    let root = match root_flag {
        Some(root) => PathBuf::from(root),
        None => std::env::current_dir().map_err(|error| format!("cannot read cwd: {error}"))?,
    };
    if !root.is_dir() {
        return Err(format!("--root {} is not a directory", root.display()));
    }
    let scope = engine::scope::resolve(&root, &ConfigBindings::load(), None)
        .map_err(|error| {
            format!(
                "cannot resolve the canonical scope of {}: {error}",
                root.display()
            )
        })?;
    let commit = engine::gitmeta::last_commit(&root).map_err(|error| {
        format!(
            "cannot read the last commit of {}: {error}",
            root.display()
        )
    })?;
    let Some(commit) = commit else {
        // A repository without commits is an honest empty run, not a failure
        // (the git layer's rule): nothing is opened, nothing is written.
        println!("hook commit: candidates enqueued: 0, facts: [], commit: none");
        println!("note: no commit yet in {} — nothing to revalidate", root.display());
        println!("{HOOK_PLACEMENT_NOTE}");
        return Ok(0);
    };
    require_installed_db(&paths.db_path, "record hook candidates in")?;
    let store = Store::open(&paths.db_path)
        .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;
    let outcome = store
        .write(|tx| engine::hook::enqueue_commit_candidates(tx, &scope, &commit))
        .map_err(|error| format!("cannot record the hook candidates: {error}"))?;
    let facts = outcome
        .facts
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "hook commit: candidates enqueued: {}, facts: [{facts}], commit: {}",
        outcome.enqueued.len(),
        outcome.short_commit
    );
    println!("{HOOK_PLACEMENT_NOTE}");
    Ok(0)
}

/// Printed once when the redaction gate rewrote what was typed: the human reads
/// what was stored, not what they sent (S3).
const INCIDENT_REDACTION_NOTE: &str =
    "note: declared-private spans are stored as [REDACTED]";

/// `--list` preview length, in characters: the ledger's text is unbounded, the
/// listing is not.
const INCIDENT_PREVIEW_CHARS: usize = 80;

/// What `mnemora incident` was asked to do — the three modes the surface names.
enum IncidentMode {
    /// File the human's text (their words, one quoted argument).
    File(String),
    /// Print what waits.
    List,
    /// Close one incident with the human's decision.
    Close(i64, engine::incidents::Resolution),
}

/// `incident`'s own options, split out of the shared parser: `--category` and
/// `--resolve`/`--dismiss` take a value and `--list` is a switch, while every
/// other argument (notably `--data-dir`) is left to [`parse_args`] untouched.
///
/// The split is deliberate: these four names are this command's surface, so
/// teaching the SHARED parser about them would let `mnemora ps --list` parse as a
/// valid run of a command that has no queue. Same shape as [`take_root_flag`].
fn take_incident_flags(
    args: &[String],
) -> Result<(BTreeMap<String, String>, Vec<String>), String> {
    let mut flags = BTreeMap::new();
    let mut rest = Vec::with_capacity(args.len());
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name.to_owned(), Some(value.to_owned())),
            _ => (arg.clone(), None),
        };
        match name.as_str() {
            "--category" | "--resolve" | "--dismiss" => {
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
            "--list" => {
                flags.insert("list".to_owned(), "1".to_owned());
            }
            _ => rest.push(arg.clone()),
        }
        index += 1;
    }
    Ok((flags, rest))
}

/// Which mode the arguments name, and the value that mode needs.
///
/// One mode per run: two modes, a mode with a stray positional, a category in a
/// mode that files nothing, and an id that is not a positive number are all
/// refused with the remedy named (R2).
fn incident_mode(
    flags: &BTreeMap<String, String>,
    positionals: &[String],
) -> Result<IncidentMode, String> {
    let list = flags.contains_key("list");
    let resolve = flags.get("--resolve");
    let dismiss = flags.get("--dismiss");
    let modes = usize::from(list) + usize::from(resolve.is_some()) + usize::from(dismiss.is_some());
    if modes > 1 {
        return Err(
            "incident takes one mode: \"text\", --list, --resolve <id> or --dismiss <id> (see mnemora --help)"
                .to_owned(),
        );
    }
    if modes == 1 {
        if flags.contains_key("--category") {
            return Err(
                "incident: --category applies only when filing an incident (pass the text)"
                    .to_owned(),
            );
        }
        if let Some(extra) = positionals.first() {
            return Err(format!(
                "unexpected extra argument {extra:?} (see mnemora --help)"
            ));
        }
        if list {
            return Ok(IncidentMode::List);
        }
        let (raw, resolution) = match (resolve, dismiss) {
            (Some(raw), _) => (raw, engine::incidents::Resolution::Resolved),
            (_, Some(raw)) => (raw, engine::incidents::Resolution::Dismissed),
            _ => unreachable!("a mode was named"),
        };
        let id = raw
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| format!("incident id must be a positive number, got {raw:?}"))?;
        return Ok(IncidentMode::Close(id, resolution));
    }
    match positionals {
        [text] => {
            if text.trim().is_empty() {
                return Err(
                    "incident needs a non-empty text — quote what failed, was missing or was \
                     confusing: mnemora incident \"search returned nothing\""
                        .to_owned(),
                );
            }
            Ok(IncidentMode::File(text.clone()))
        }
        [] => Err(
            "incident needs a text, --list, --resolve <id> or --dismiss <id> (see mnemora --help)"
                .to_owned(),
        ),
        [_, extra, ..] => Err(format!(
            "unexpected extra argument {extra:?}; quote the whole text as one argument (see mnemora --help)"
        )),
    }
}

/// The `--list` line of one incident: id, category, filing instant and the text
/// cut to [`INCIDENT_PREVIEW_CHARS`] characters (`…` marks the cut, so a short
/// text is never mistaken for a truncated one).
fn incident_line(row: &engine::incidents::Incident) -> String {
    let mut preview: String = row.text.chars().take(INCIDENT_PREVIEW_CHARS).collect();
    if row.text.chars().count() > INCIDENT_PREVIEW_CHARS {
        preview.push('…');
    }
    format!(
        "incident {}: {} · {} · {preview}",
        row.id, row.category, row.created_at
    )
}

/// `mnemora incident` — the first-party incident ledger (round v1.5.x, T2 [S4]).
///
/// The human's own record of what failed, was missing or was confusing in THEIR
/// daily workflow: recorded deliberately, stored locally, never sent anywhere.
/// The scope resolves from the cwd with the same fail-closed cascade every
/// command uses (D10), the write rides the store's single writer (D18), and the
/// daemon may be running — like `hook commit`, this needs no `mnemora stop`.
fn cmd_incident(args: &[String]) -> Result<i32, String> {
    let (incident_flags, rest) = take_incident_flags(args)?;
    let (flags, positionals) = parse_args(&rest)?;
    let paths = paths_for(data_dir_flag(&flags)?);
    let mode = incident_mode(&incident_flags, &positionals)?;

    require_installed_db(
        &paths.db_path,
        match mode {
            IncidentMode::File(_) => "record incidents in",
            _ => "read incidents from",
        },
    )?;
    let cwd = std::env::current_dir().map_err(|error| format!("cannot read cwd: {error}"))?;
    let scope = engine::scope::resolve(&cwd, &ConfigBindings::load(), None).map_err(|error| {
        format!(
            "cannot resolve the canonical scope of {}: {error}",
            cwd.display()
        )
    })?;
    let store = Store::open(&paths.db_path)
        .map_err(|error| format!("cannot open {}: {error}", paths.db_path.display()))?;

    match mode {
        IncidentMode::File(text) => {
            let category = incident_flags.get("--category").map(String::as_str);
            let filed = store
                .write_incidents(|tx| {
                    engine::incidents::file_incident(
                        tx,
                        &scope,
                        &engine::incidents::NewIncident {
                            category,
                            text: &text,
                            context: None,
                        },
                    )
                })
                .map_err(|error| error.to_string())?;
            println!(
                "incident {} filed: category {}, status {}",
                filed.id, filed.category, filed.status
            );
            // Honesty about the gate: the human reads that the stored text is not
            // byte-identical to what they typed, instead of discovering it later.
            if filed.text != text.trim() {
                println!("{INCIDENT_REDACTION_NOTE}");
            }
            Ok(0)
        }
        IncidentMode::List => {
            let waiting = store
                .read(|conn| engine::incidents::waiting_incidents(conn, &scope))
                .map_err(|error| format!("cannot read the incidents of {scope}: {error}"))?;
            if waiting.is_empty() {
                println!("no incidents waiting");
            }
            for row in &waiting {
                println!("{}", incident_line(row));
            }
            Ok(0)
        }
        IncidentMode::Close(id, resolution) => {
            let closed = store
                .write_incidents(|tx| {
                    engine::incidents::resolve_incident(tx, &scope, id, resolution)
                })
                .map_err(|error| match error {
                    // R2: the refusal names the id and where the waiting ones are
                    // listed, so the reader's next step is in the message.
                    engine::incidents::IncidentError::NotFound { .. }
                    | engine::incidents::IncidentError::AlreadyClosed { .. } => {
                        format!("{error} (mnemora incident --list lists the waiting ones)")
                    }
                    other => other.to_string(),
                })?;
            println!("incident {} {}", closed.id, closed.status);
            Ok(0)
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

    fn assert_rfc3339(stamp: &str) {
        // YYYY-MM-DDTHH:MM:SS.mmmZ — the one timestamp shape of this project.
        let bytes = stamp.as_bytes();
        assert_eq!(stamp.len(), 24, "24-char RFC3339 UTC with millis: {stamp:?}");
        assert_eq!(bytes[4], b'-', "{stamp:?}");
        assert_eq!(bytes[7], b'-', "{stamp:?}");
        assert_eq!(bytes[10], b'T', "{stamp:?}");
        assert_eq!(bytes[13], b':', "{stamp:?}");
        assert_eq!(bytes[16], b':', "{stamp:?}");
        assert_eq!(bytes[19], b'.', "{stamp:?}");
        assert_eq!(bytes[23], b'Z', "UTC marker: {stamp:?}");
    }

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

    #[test]
    fn doctor_and_log_level_flags_parse() {
        let flags = parse_flags(&[
            "--log-level=debug".to_owned(),
            "--json".to_owned(),
        ])
        .expect("flags parse");
        assert_eq!(flags.get("--log-level").map(String::as_str), Some("debug"));
        assert!(flags.contains_key("json"), "--json is a boolean flag: {flags:?}");
    }

    #[test]
    fn rfc3339_timestamp_is_utc_with_millis() {
        assert_eq!(format_rfc3339(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_rfc3339(1_700_000_000, 123), "2023-11-14T22:13:20.123Z");
        // Leap day boundary, the case a naive 365-day conversion gets wrong.
        assert_eq!(format_rfc3339(1_709_251_199, 999), "2024-02-29T23:59:59.999Z");
        assert_rfc3339(&rfc3339_now());
    }

    #[test]
    fn log_lines_are_structured_and_filtered_by_level() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("mnemora.log");
        let logger = Logger::with_options(&path, Level::Info, LOG_ROTATE_BYTES).expect("logger");

        logger.log("lifecycle line");
        logger.log_at(Level::Warn, "r7", "request failed");
        logger.log_at(Level::Debug, "r8", "too verbose");
        // Caller-supplied text cannot forge a second line.
        logger.log_at(Level::Error, "r9", "path /a\nb /c\rd");

        let text = fs::read_to_string(&path).expect("read the log");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "the debug line is filtered out: {text:?}");
        let stamp = lines[0].split(' ').next().expect("timestamp field");
        assert_rfc3339(stamp);
        assert!(
            lines[0].ends_with(" INFO  lifecycle line"),
            "<rfc3339> <LEVEL> <request_id> <message>, empty id renders as two spaces: {:?}",
            lines[0]
        );
        assert!(lines[1].ends_with(" WARN r7 request failed"), "{:?}", lines[1]);
        assert!(
            lines[2].ends_with(" ERROR r9 path /a b /c d"),
            "control characters are flattened: {:?}",
            lines[2]
        );
    }

    #[test]
    fn log_rotation_keeps_one_previous_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("mnemora.log");
        let rotated = rotated_log_path(&path);
        // Tiny threshold: the test never writes the 8 MiB production size.
        let logger = Logger::with_options(&path, Level::Info, 200).expect("logger");
        for index in 0..12 {
            logger.log(&format!("line {index}"));
        }

        assert!(rotated.exists(), "rotation produced {}", rotated.display());
        let previous = fs::read_to_string(&rotated).expect("read the rotated log");
        let current = fs::read_to_string(&path).expect("read the fresh log");
        assert!(
            previous.contains("line 0") && !previous.contains("line 11"),
            "the previous file holds the oldest lines: {previous:?}"
        );
        assert!(
            current.contains("line 11") && !current.contains("line 0"),
            "the fresh file continues after the rotation: {current:?}"
        );
    }

    #[test]
    fn render_service_unit_is_deterministic_and_byte_stable() {
        let dir = Path::new("/home/u/.mnemora/data");
        let first = render_service_unit(Some(7501), Some("127.0.0.1"), Some(dir), Some("debug"));
        let second = render_service_unit(Some(7501), Some("127.0.0.1"), Some(dir), Some("debug"));
        assert_eq!(first, second, "same inputs render the same unit (S1)");

        let exe = std::env::current_exe()
            .expect("current exe")
            .display()
            .to_string();
        assert_eq!(
            first,
            format!(
                "[Unit]\n\
                 Description=Mnemora Quipu — graph second brain daemon\n\
                 After=network.target\n\
                 \n\
                 [Service]\n\
                 ExecStart={exe} run --port 7501 --bind 127.0.0.1 --data-dir /home/u/.mnemora/data\n\
                 Restart=on-failure\n\
                 RestartSec=2\n\
                 Environment=MNEMORA_LOG_LEVEL=debug\n\
                 \n\
                 [Install]\n\
                 WantedBy=default.target\n"
            ),
            "the frozen unit text (F1)"
        );
        // Honest user unit: no system user, no working directory requirement.
        assert!(!first.contains("User="), "{first}");
        assert!(!first.contains("WorkingDirectory="), "{first}");
    }

    #[test]
    fn service_unit_renders_only_the_flags_it_was_given() {
        let exe = std::env::current_exe()
            .expect("current exe")
            .display()
            .to_string();
        let plain = render_service_unit(None, None, None, None);
        assert!(
            plain.contains(&format!("\nExecStart={exe} run\n")),
            "an unflagged unit runs `run` with the daemon defaults: {plain}"
        );
        assert!(!plain.contains("--data-dir"), "{plain}");
        assert!(!plain.contains("Environment="), "no level, no Environment line: {plain}");

        let other = render_service_unit(
            Some(8123),
            Some("0.0.0.0"),
            Some(Path::new("/srv/q/data")),
            Some("warn"),
        );
        assert!(
            other.contains(&format!(
                "\nExecStart={exe} run --port 8123 --bind 0.0.0.0 --data-dir /srv/q/data\n"
            )),
            "flag changes land in ExecStart (S1): {other}"
        );
        assert!(other.contains("Environment=MNEMORA_LOG_LEVEL=warn\n"), "{other}");
    }

    #[test]
    fn service_commands_name_the_unit_for_start_and_stop() {
        assert_eq!(
            service_commands(ServiceVerb::Start),
            "systemctl --user daemon-reload\n\
             systemctl --user enable --now mnemora.service\n",
            "the two copy-paste lines of `service start` (F3/S4)"
        );
        assert_eq!(
            service_commands(ServiceVerb::Stop),
            "systemctl --user disable --now mnemora.service\n\
             systemctl --user stop mnemora.service\n",
            "the two copy-paste lines of `service stop` (F3/S4)"
        );
    }

    #[test]
    fn log_level_flag_wins_over_the_environment() {
        assert_eq!(resolve_log_level(Some("debug"), Some("error")), Ok(Level::Debug));
        assert_eq!(resolve_log_level(None, Some("warn")), Ok(Level::Warn));
        assert_eq!(resolve_log_level(None, Some(" ERROR ")), Ok(Level::Error));
        assert_eq!(resolve_log_level(None, None), Ok(Level::Info));
        assert_eq!(resolve_log_level(None, Some("  ")), Ok(Level::Info));
        let invalid_flag = resolve_log_level(Some("chatty"), Some("debug"))
            .expect_err("an unknown flag level is rejected, not overridden by the env");
        assert!(invalid_flag.contains("--log-level"), "{invalid_flag}");
        let invalid_env = resolve_log_level(None, Some("chatty")).expect_err("unknown env level");
        assert!(invalid_env.contains(LOG_LEVEL_ENV), "{invalid_env}");
    }
}
