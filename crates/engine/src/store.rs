//! SQLite data layer: open / migrate / close (F1a, task T1 [S14,S1]).
//!
//! Contracts
//! - Stack: rusqlite with the `bundled` feature (own SQLite runtime), decision
//!   D18 and task T1 in `odd/tasks/plan-v1.md`.
//! - DSN discipline (paired with Engram RE doc §2.2): `journal_mode = WAL`,
//!   `busy_timeout = 5000`, `foreign_keys = ON`, `synchronous = NORMAL`
//!   (integer 1), `journal_size_limit = 64 MiB`.
//! - Writes run under `BEGIN IMMEDIATE` so a read-then-write transaction
//!   cannot die on SQLITE_BUSY_SNAPSHOT and writers serialize at lock
//!   acquisition; `Store::write` is the only write channel today — a single
//!   writer connection for now (one `rusqlite::Connection` per `Store`, guarded
//!   by a mutex so the handle is shareable across threads).
//! - Migrations are versioned SQL files compiled into the binary with
//!   `include_str!` and applied in their own `BEGIN IMMEDIATE` transaction
//!   each. Before any migration work the process takes an exclusive startup
//!   lock file (`migrate.lock` in the data directory, the `.migrate.lock`
//!   pattern observed in the Engram store) so two concurrent migrators cannot
//!   fight: the contender waits for the lock, then re-reads the applied
//!   version under it and no-ops. The file records its owner (`<pid> <ms>`) so
//!   a lock abandoned by a killed migrator is broken instead of blocking the
//!   store forever.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::TransactionBehavior;

use crate::knowledge::KnowledgeError;

pub mod freshness;
pub(crate) mod migrations;
pub mod scope_bindings;

/// DSN: busy handler window for serialized writers (Engram RE §2.2).
const BUSY_TIMEOUT_MS: i64 = 5000;
/// DSN: WAL/SHM growth cap on checkpointed content. Engram RE §2.2.
const JOURNAL_SIZE_LIMIT_BYTES: i64 = 64 * 1024 * 1024;
/// Startup lock file name, kept in the data directory (the DB's parent dir).
const MIGRATE_LOCK_FILE: &str = "migrate.lock";
/// Overall cap while waiting for a concurrent migrator.
const MIGRATE_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// Runtime override of that cap in milliseconds (keeps tests fast).
const MIGRATE_LOCK_TIMEOUT_ENV: &str = "MNEMORA_MIGRATE_LOCK_TIMEOUT_MS";
/// Poll cadence while waiting for the lock file to appear free.
const MIGRATE_LOCK_POLL: Duration = Duration::from_millis(50);
/// Age past which a `migrate.lock` counts as abandoned by a killed migrator:
/// configure+migrate finishes far below it, and the cap also bounds PID reuse
/// (a recycled pid would otherwise keep the file looking live).
const MIGRATE_LOCK_STALE: Duration = Duration::from_secs(120);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("timed out after {timeout:?} waiting for {path}: another migrator holds the migrate.lock startup lock")]
    MigrateLockTimeout { path: PathBuf, timeout: Duration },
    #[error("store connection mutex is poisoned by a panicking caller")]
    Poisoned,
}

/// Own one-connection SQLite store with applied schema migrations.
#[derive(Debug)]
pub struct Store {
    conn: Mutex<rusqlite::Connection>,
}

impl Store {
    /// Open (creating the database and its data directory when missing) and
    /// apply all pending migrations; concurrent opens serialize on
    /// `migrate.lock` inside the data directory. Waits up to the default budget
    /// (`migrate_lock_timeout`: the `MNEMORA_MIGRATE_LOCK_TIMEOUT_MS` operator
    /// override, else 30 s) for a concurrent migrator.
    pub fn open<P: AsRef<Path>>(db_path: P) -> Result<Store, StoreError> {
        Store::open_with_migrate_lock_timeout(db_path.as_ref(), migrate_lock_timeout())
    }

    /// Same open path with an injected `migrate.lock` wait budget, so a caller can
    /// bound the wait without mutating the process-wide environment (which would
    /// leak into every concurrently opening store in the same process).
    pub fn open_with_migrate_lock_timeout(
        db_path: &Path,
        lock_timeout: Duration,
    ) -> Result<Store, StoreError> {
        // Engram RE §2.2 step 2: ensure the data directory exists.
        if let Some(data_dir) = db_path.parent() {
            if !data_dir.as_os_str().is_empty() {
                fs::create_dir_all(data_dir)?;
            }
        }

        let mut conn = rusqlite::Connection::open(db_path)?;
        // Busy handler before any query: the version probe below is already a
        // statement, so a held write lock must wait instead of failing at once.
        configure_busy_timeout(&conn)?;

        // Fast path: nothing to migrate → the configured connection is enough,
        // no startup lock needed (already WAL, so the journal switch is a no-op).
        if migrations::schema_version(&conn)? >= migrations::latest_version() {
            configure_dsn(&conn)?;
            return Ok(Store { conn: Mutex::new(conn) });
        }

        // Slow path (fresh or out-of-date database): serialize the migrate
        // sequence so a second opener never races the migration transaction
        // (the DSN is applied under the lock further down).
        // (RED-step done: the stub variant of this block failed 6 behavior
        // tests; the real block below is the GREEN implementation.)
        let _lock_guard =
            MigrationLock::acquire(&migrate_lock_path(db_path), lock_timeout)?;
        // Configured only under the lock: the WAL switch is the one pragma a
        // concurrent opener could race, and the lock winner already applied it.
        configure_dsn(&conn)?;
        // Re-read under the lock: the contender may have migrated while we
        // waited; `run_pending` no-ops when everything is already applied.
        migrations::run_pending(&mut conn)?;
        Ok(Store { conn: Mutex::new(conn) })
    }

    /// Close the connection explicitly and drop the store.
    pub fn close(self) -> Result<(), StoreError> {
        let conn = match self.conn.into_inner() {
            Ok(conn) => conn,
            Err(_) => return Err(StoreError::Poisoned),
        };
        conn.close().map_err(|(_connection, error)| StoreError::Sqlite(error))
    }

    /// Latest migration version applied to this database (0 when none).
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        let conn = self.connection()?;
        migrations::schema_version(&conn)
    }

    /// Read access to the underlying connection (one connection, guarded).
    pub fn with_connection<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let conn = self.connection()?;
        f(&conn).map_err(StoreError::Sqlite)
    }

    /// Write access: runs `f` inside a `BEGIN IMMEDIATE` transaction (the
    /// single write channel of the one-writer discipline; D18). Rolling back
    /// on `Err` from the closure or failed commit is transactional via Drop.
    pub fn write<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match f(&tx) {
            Ok(value) => match tx.commit() {
                Ok(()) => Ok(value),
                Err(err) => Err(StoreError::Sqlite(err)),
            },
            Err(err) => {
                let _ = tx.rollback();
                Err(StoreError::Sqlite(err))
            }
        }
    }

    /// Write channel for the curated knowledge builder: same `BEGIN IMMEDIATE`
    /// / one-writer discipline as [`Store::write`], but the closure carries the
    /// builder's typed domain error ([`KnowledgeError`]) instead of a bare
    /// SQLite error, so a deterministic rejection such as
    /// `OperationConflict` survives the transaction boundary untouched.
    pub fn write_knowledge<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, KnowledgeError>,
    ) -> Result<T, KnowledgeError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Write channel for the code-graph indexer: same `BEGIN IMMEDIATE` /
    /// one-writer discipline as [`Store::write`], carrying the indexer's typed
    /// domain error ([`crate::codegraph::CodeGraphError`]) so a rejected sync
    /// (result caps, parse failure) rolls back whole instead of leaving a
    /// partial graph.
    pub fn write_codegraph<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, crate::codegraph::CodeGraphError>,
    ) -> Result<T, crate::codegraph::CodeGraphError> {
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    fn connection(&self) -> Result<MutexGuard<'_, rusqlite::Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
    }
}

/// Set only the busy handler window: it must be in place before the first
/// statement and needs no startup lock, unlike [`configure_dsn`].
fn configure_busy_timeout(conn: &rusqlite::Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS as u64))?;
    Ok(())
}

/// Apply the rest of the DSN discipline from the paragraph above to one
/// connection.
///
/// Caller contract: on the migrate path this runs only while `migrate.lock` is
/// held. `PRAGMA journal_mode = WAL` switches the journal at database level and
/// that switch does NOT invoke the busy handler — two openers issuing it at once
/// make one fail immediately with SQLITE_BUSY ("database is locked"), while on
/// an already-WAL database it is a no-op returning the current mode.
fn configure_dsn(conn: &rusqlite::Connection) -> Result<(), StoreError> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", 1 /* NORMAL */)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)?;
    Ok(())
}

/// Data-directory path of the migration startup lock file.
fn migrate_lock_path(db_path: &Path) -> PathBuf {
    db_path
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(MIGRATE_LOCK_FILE)
}

/// Owner line persisted in `migrate.lock`: `"<pid> <unix_millis>\n"`.
pub fn lock_owner_line(pid: u32, unix_millis: u128) -> String {
    format!("{pid} {unix_millis}\n")
}

/// Parse that owner line; `None` when the content is not exactly that shape.
pub fn parse_lock_owner(content: &str) -> Option<(u32, u128)> {
    let mut fields = content.split_whitespace();
    let pid = fields.next()?.parse().ok()?;
    let unix_millis = fields.next()?.parse().ok()?;
    fields.next().is_none().then_some((pid, unix_millis))
}

fn unix_millis_now() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// Effective wait cap: the `MNEMORA_MIGRATE_LOCK_TIMEOUT_MS` override or the default.
fn migrate_lock_timeout() -> Duration {
    std::env::var(MIGRATE_LOCK_TIMEOUT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .map_or(MIGRATE_LOCK_TIMEOUT, Duration::from_millis)
}

/// Whether the recorded owner is still running: a missing `/proc/<pid>` means
/// the process is gone. Without a `/proc` mount (or on another platform)
/// liveness cannot be determined, so the owner is assumed alive.
fn pid_is_alive(pid: u32) -> bool {
    let proc_root = Path::new("/proc");
    if !proc_root.is_dir() {
        return true;
    }
    proc_root.join(pid.to_string()).exists()
}

/// A lock file is stale when its content is unreadable or unparseable, when it
/// is older than `MIGRATE_LOCK_STALE`, or when its owner pid is dead.
pub fn migrate_lock_is_stale(path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(path) else {
        // Vanished (the holder just released it) or unreadable: not provably abandoned.
        return false;
    };
    if content.trim().is_empty() {
        // `create_new` publishes the file a moment before the owner line lands, so
        // empty content is a LIVE acquisition mid-write; the age cap still breaks
        // a holder killed between create and write.
        let age = fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|written| SystemTime::now().duration_since(written).ok());
        return age.is_some_and(|age| age > MIGRATE_LOCK_STALE);
    }
    let Some((pid, unix_millis)) = parse_lock_owner(&content) else {
        return true;
    };
    if unix_millis_now().saturating_sub(unix_millis) > MIGRATE_LOCK_STALE.as_millis() {
        return true;
    }
    !pid_is_alive(pid)
}

/// Exclusive create of `migrate.lock`, polling while a concurrent migrator
/// holds it. Held for at most one configure+migrate window; removed on drop.
struct MigrationLock {
    path: PathBuf,
}

impl MigrationLock {
    fn acquire(path: &Path, timeout: Duration) -> Result<MigrationLock, StoreError> {
        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut file) => {
                    // Owner info is what makes an abandoned lock detectable; a
                    // holder that cannot record it still owns the file (the age
                    // cap and the drop cleanup cover that case).
                    let owner = lock_owner_line(std::process::id(), unix_millis_now());
                    let _ = file.write_all(owner.as_bytes());
                    return Ok(MigrationLock { path: path.to_owned() });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(StoreError::MigrateLockTimeout {
                            path: path.to_owned(),
                            timeout,
                        });
                    }
                    // Self-healing: a killed migrator never removes its file, so
                    // break it here instead of waiting out the whole budget.
                    if migrate_lock_is_stale(path) {
                        // Two processes may break the same stale lock at once;
                        // that is safe — removal is idempotent and acquisition
                        // above uses create_new, so exactly one retry wins it.
                        let _ = fs::remove_file(path);
                        continue;
                    }
                    std::thread::sleep(MIGRATE_LOCK_POLL);
                }
                // Reported with the missing directory context of open(2).
                Err(err) => return Err(err.into()),
            }
        }
    }
}

impl Drop for MigrationLock {
    fn drop(&mut self) {
        // Best effort cleanup: the next opener breaks a leftover lock as stale
        // (owner recorded), so removal failure is not a hard error.
        let _ = fs::remove_file(&self.path);
    }
}
