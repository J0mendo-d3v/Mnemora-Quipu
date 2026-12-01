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
//!   version under it and no-ops.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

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
/// Poll cadence while waiting for the lock file to appear free.
const MIGRATE_LOCK_POLL: Duration = Duration::from_millis(50);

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
    /// `migrate.lock` inside the data directory.
    pub fn open<P: AsRef<Path>>(db_path: P) -> Result<Store, StoreError> {
        let db_path = db_path.as_ref();

        // Engram RE §2.2 step 2: ensure the data directory exists.
        if let Some(data_dir) = db_path.parent() {
            if !data_dir.as_os_str().is_empty() {
                fs::create_dir_all(data_dir)?;
            }
        }

        let mut conn = rusqlite::Connection::open(db_path)?;

        // Fast path: nothing to migrate → configure the per-connection DSN
        // pragmas directly, no startup lock needed.
        if migrations::schema_version(&conn)? >= migrations::latest_version() {
            configure_dsn(&conn)?;
            return Ok(Store { conn: Mutex::new(conn) });
        }

        // Slow path (fresh or out-of-date database): serialize the whole
        // configure + migrate sequence so a second opener never races either
        // the DSN journal switch or the migration transaction.
        // (RED-step done: the stub variant of this block failed 6 behavior
        // tests; the real block below is the GREEN implementation.)
        let _lock_guard = MigrationLock::acquire(&migrate_lock_path(db_path))?;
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

/// Apply the DSN discipline from the paragraph above to one connection.
fn configure_dsn(conn: &rusqlite::Connection) -> Result<(), StoreError> {
    conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS as u64))?;
    // journal_mode is persistent at database level; the pragma returns the
    // resulting mode and needs no extra lock on an already-WAL database.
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

/// Exclusive create of `migrate.lock`, polling while a concurrent migrator
/// holds it. Held for at most one configure+migrate window; removed on drop.
struct MigrationLock {
    path: PathBuf,
}

impl MigrationLock {
    fn acquire(path: &Path) -> Result<MigrationLock, StoreError> {
        let deadline = Instant::now() + MIGRATE_LOCK_TIMEOUT;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(_file) => return Ok(MigrationLock { path: path.to_owned() }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(StoreError::MigrateLockTimeout {
                            path: path.to_owned(),
                            timeout: MIGRATE_LOCK_TIMEOUT,
                        });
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
        // Best effort cleanup: a leftover lock is self-healing only via the
        // caller's timeout, so removal failure is not a hard error.
        let _ = fs::remove_file(&self.path);
    }
}
