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
//!   by a mutex so the handle is shareable across threads). Reads go through
//!   `Store::read`, which pins the shared connection to `PRAGMA query_only`
//!   while the closure runs, so a stray write cannot slip past that channel;
//!   `Store::with_raw_connection` is the documented escape hatch for fixtures
//!   and migrations.
//! - Re-entrancy (JD-B-003): that one connection mutex is not reentrant, so
//!   every channel reachable through `&Store` that takes it — `read`,
//!   `read_codegraph`, `write`, `write_knowledge`, `write_archive`,
//!   `write_codegraph`, `schema_version`, `record_metric`, `metric_summary`,
//!   `metric_names`, `record_usage` and `with_raw_connection` (including its
//!   `with_connection` alias) — records on the calling thread that an access is in progress and
//!   refuses a second access started from inside the first with
//!   `StoreError::ReentrantAccess`
//!   instead of waiting forever on a lock the same thread holds. The mark is
//!   cleared on every exit path, unwinding included. `Store::close` consumes
//!   the store, so it cannot be reached from inside a closure holding `&Store`,
//!   and `Store::open` probes the version on its own not-yet-shared connection
//!   before any `Store` exists to nest into.
//! - Migrations are versioned SQL files compiled into the binary with
//!   `include_str!` and applied in their own `BEGIN IMMEDIATE` transaction
//!   each. Before any migration work the process takes an exclusive startup
//!   lock file (`.<db-file-name>.migrate.lock` in the data directory, the
//!   `.migrate.lock` pattern observed in the Engram store, keyed by the
//!   database file so two databases in one directory never contend) so two
//!   concurrent migrators cannot fight: the contender waits for the lock, then
//!   re-reads the applied version under it and no-ops. The file records its
//!   owner (`<pid> <ms>`) so a lock abandoned by a killed migrator is broken
//!   instead of blocking the store forever.
//! - Migration 009 adds persisted metric events. Retention is a WRITE rule, not
//!   a trigger: [`Store::record_metric`] appends and trims inside one
//!   `BEGIN IMMEDIATE` transaction, keeping at most
//!   [`METRIC_RETENTION_PER_SERIES`] (5000) newest rows per
//!   `(scope_id, name)`, so the diagnostic table cannot grow without bound.
//!   [`Store::metric_summary`] aggregates in Rust over a bounded fetch (no SQL
//!   percentile functions) and [`Store::metric_names`] bounds the series
//!   discovery of `GET /metrics`.
//! - Migration 011 adds the usage counters ([`usage`], task C1 · S1): one
//!   upsert row per `(scope_id, kind)` holding the served `calls` and
//!   `bytes_served` of the reading endpoints, written by [`Store::record_usage`]
//!   on the same single writer channel and read by [`usage::usage_totals`]. No
//!   retention rule rides along: the table is bounded by scopes × the closed
//!   kind vocabulary, not by traffic. Migration 015 (`mq_usage_free`) adds the
//!   free-form kind table a read kind outside 011's CHECK list accrues in — an
//!   ADDED table, so no row of 011 is rewritten and the totals stay one number
//!   (a `(scope, kind)` pair has exactly one home; see [`usage::usage_by_kind`]).
//! - Local privacy: on Unix a data directory the store itself creates is
//!   restricted to `0o700` and the database file (plus any `-wal`/`-shm`
//!   sidecar) to `0o600`, so the private scopes are not world-readable under
//!   default umask. A data directory that already exists is left untouched —
//!   the store never changes the permissions of a directory it did not create
//!   (JD-A-001). Other platforms keep their own default ACL model and are
//!   left alone.

use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{TransactionBehavior, params};

use crate::knowledge::KnowledgeError;

pub mod archive;
pub mod backup;
pub mod cooccurrence;
pub mod freshness;
pub mod indexes;
pub(crate) mod migrations;
pub mod scope_bindings;
pub mod usage;

pub use backup::{BackupError, CANONICAL_TABLES, VerifyReport};

/// DSN: busy handler window for serialized writers (Engram RE §2.2).
const BUSY_TIMEOUT_MS: i64 = 5000;
/// DSN: WAL/SHM growth cap on checkpointed content. Engram RE §2.2.
const JOURNAL_SIZE_LIMIT_BYTES: i64 = 64 * 1024 * 1024;
/// Startup lock file suffix: the full name is `.<db-file-name>.migrate.lock`,
/// so databases sharing one directory own distinct locks.
const MIGRATE_LOCK_SUFFIX: &str = ".migrate.lock";
/// Journal sidecars SQLite keeps next to the database file.
#[cfg(unix)]
const SIDECAR_SUFFIXES: [&str; 2] = ["-wal", "-shm"];
/// Overall cap while waiting for a concurrent migrator.
const MIGRATE_LOCK_TIMEOUT: Duration = Duration::from_secs(30);
/// Runtime override of that cap in milliseconds (keeps tests fast).
const MIGRATE_LOCK_TIMEOUT_ENV: &str = "MNEMORA_MIGRATE_LOCK_TIMEOUT_MS";
/// Poll cadence while waiting for the lock file to appear free.
const MIGRATE_LOCK_POLL: Duration = Duration::from_millis(50);
/// Metric rows retained per `(scope_id, name)` series (the write-side retention
/// rule of migration 009). Bounded so the diagnostic table cannot grow without
/// bound; 5000 samples keep a p95 meaningful for a day of traffic while
/// staying a small, cheap scan.
pub const METRIC_RETENTION_PER_SERIES: i64 = 5000;

/// Age past which a startup lock file counts as abandoned by a killed migrator:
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
    #[error(
        "re-entrant store access on one thread: a store access is already in progress on this thread and the shared connection mutex is not reentrant; return from the outer read/write closure instead of nesting another access"
    )]
    ReentrantAccess,
    #[error("store connection mutex is poisoned by a panicking caller")]
    Poisoned,
}

/// Own one-connection SQLite store with applied schema migrations.
#[derive(Debug)]
pub struct Store {
    conn: Mutex<rusqlite::Connection>,
}

thread_local! {
    /// How many store accesses this thread has entered and not yet left.
    ///
    /// Per thread, because the hazard is a thread waiting on itself: the
    /// connection mutex guarded by [`AccessGuard`] is owned by the same thread.
    /// Nesting an access to a *different* store would not actually deadlock, but
    /// no caller does that, and a single thread-wide mark is enough to make the
    /// invariant auditable.
    static ACCESS_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Marks "this thread is inside a store access" for its whole lifetime.
///
/// The mark is raised before the connection is locked and dropped on every exit
/// path — a closure error, an early `?`, or a panic unwinding out of the
/// closure — so a panicking caller cannot leave the thread permanently "inside"
/// on top of a poisoned mutex.
struct AccessGuard;

impl AccessGuard {
    /// Fails with [`StoreError::ReentrantAccess`] when this thread is already
    /// inside an access: the mutex it would block on is held by this same
    /// thread, so waiting never ends and nothing reports why.
    fn enter() -> Result<AccessGuard, StoreError> {
        ACCESS_DEPTH.with(|depth| {
            if depth.get() > 0 {
                return Err(StoreError::ReentrantAccess);
            }
            depth.set(depth.get() + 1);
            Ok(AccessGuard)
        })
    }
}

impl Drop for AccessGuard {
    fn drop(&mut self) {
        ACCESS_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

impl Store {
    /// Open (creating the database and its data directory when missing) and
    /// apply all pending migrations; concurrent opens serialize on the startup
    /// lock (`.<db-file-name>.migrate.lock`) inside the data directory. Waits up
    /// to the default budget
    /// (`migrate_lock_timeout`: the `MNEMORA_MIGRATE_LOCK_TIMEOUT_MS` operator
    /// override, else 30 s) for a concurrent migrator.
    pub fn open<P: AsRef<Path>>(db_path: P) -> Result<Store, StoreError> {
        Store::open_with_migrate_lock_timeout(db_path.as_ref(), migrate_lock_timeout())
    }

    /// Same open path with an injected startup-lock wait budget, so a caller can
    /// bound the wait without mutating the process-wide environment (which would
    /// leak into every concurrently opening store in the same process).
    pub fn open_with_migrate_lock_timeout(
        db_path: &Path,
        lock_timeout: Duration,
    ) -> Result<Store, StoreError> {
        // Engram RE §2.2 step 2: ensure the data directory exists.
        // Privacy tightening applies only to a directory this open call itself
        // created: `create_dir_all` also succeeds on pre-existing directories,
        // and chmod'ing one the store did not create (the caller's project
        // directory, `$HOME`, a root-provisioned shared data dir) would
        // silently narrow or break it (JD-A-001). Creation is detected by
        // checking existence before the create; a directory created between
        // the check and the create is simply left at its creator's mode.
        if let Some(data_dir) = db_path.parent()
            && !data_dir.as_os_str().is_empty()
            && !data_dir.exists()
        {
            if let Err(err) = fs::create_dir_all(data_dir) {
                return Err(StoreError::Io(std::io::Error::other(format!(
                    "create_dir_all {}: {err}",
                    data_dir.display()
                ))));
            }
            restrict_dir_permissions(data_dir)?;
        }

        let mut conn = rusqlite::Connection::open(db_path)?;
        // Busy handler before any query: the version probe below is already a
        // statement, so a held write lock must wait instead of failing at once.
        configure_busy_timeout(&conn)?;

        // Fast path: nothing to migrate → the configured connection is enough,
        // no startup lock needed (already WAL, so the journal switch is a no-op).
        if migrations::schema_version(&conn)? >= migrations::latest_version() {
            configure_dsn(&conn)?;
            seed_ontology(&mut conn)?;
            restrict_db_permissions(db_path)?;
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
        seed_ontology(&mut conn)?;
        restrict_db_permissions(db_path)?;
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

    /// Highest migration version compiled into this binary.
    ///
    /// The diagnostic surface (`/doctor`) compares this against
    /// [`Store::schema_version`] instead of hardcoding a number, so a future
    /// migration cannot make the check silently lie.
    pub fn latest_schema_version(&self) -> i64 {
        migrations::latest_version()
    }

    /// Append one metric observation and trim the series in the same
    /// `BEGIN IMMEDIATE` transaction (D18 one-writer discipline, re-entrancy
    /// guard inherited from [`Store::write`]).
    ///
    /// Retention is a write rule, not a schema constraint: the newest
    /// [`METRIC_RETENTION_PER_SERIES`] rows of `(scope_id, name)` are kept and
    /// older ones are dropped inside this transaction, so the table cannot
    /// grow without bound and a reader never sees an over-cap series.
    ///
    /// Callers treat a failure as best-effort telemetry loss (the daemon
    /// ignores it so a metrics problem never fails a request).
    pub fn record_metric(
        &self,
        scope_id: &str,
        name: &str,
        value: f64,
    ) -> Result<(), StoreError> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO mq_metric_events (scope_id, name, value, recorded_at)
                 VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![scope_id, name, value],
            )?;
            // Trim only when the append crossed the cap: the common path stays
            // one INSERT, and the over-cap transaction leaves the series at
            // exactly the documented bound (a reader never sees over-cap rows).
            let retained: i64 = tx.query_row(
                "SELECT COUNT(*) FROM mq_metric_events WHERE scope_id = ?1 AND name = ?2",
                params![scope_id, name],
                |row| row.get(0),
            )?;
            if retained > METRIC_RETENTION_PER_SERIES {
                // Keep the newest N of this series; `id` breaks ties inside one
                // millisecond so the survivor set is deterministic.
                tx.execute(
                    "DELETE FROM mq_metric_events
                     WHERE scope_id = ?1 AND name = ?2
                       AND id NOT IN (
                           SELECT id FROM mq_metric_events
                           WHERE scope_id = ?1 AND name = ?2
                           ORDER BY recorded_at DESC, id DESC
                           LIMIT ?3
                       )",
                    params![scope_id, name, METRIC_RETENTION_PER_SERIES],
                )?;
            }
            Ok(())
        })
    }

    /// Aggregates of one metric series inside a `since` window.
    ///
    /// Rows are fetched (bounded by [`METRIC_RETENTION_PER_SERIES`]) and the
    /// statistics are computed in Rust: no SQL percentile extension, and the
    /// same rule regardless of the SQLite build. An empty window is a summary
    /// with `count = 0` and zeroed statistics.
    pub fn metric_summary(
        &self,
        scope_id: &str,
        name: &str,
        since_rfc3339: &str,
    ) -> Result<MetricSummary, StoreError> {
        // Bounded fetch: the retention cap is also the read bound, so a runaway
        // series can never turn this into an unbounded scan/allocation. Newest
        // first mirrors the retention rule; `from_values` sorts for the stats.
        let values: Vec<f64> = self.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT value FROM mq_metric_events
                 WHERE scope_id = ?1 AND name = ?2 AND recorded_at >= ?3
                 ORDER BY recorded_at DESC, id DESC
                 LIMIT ?4",
            )?;
            let rows = statement.query_map(
                params![scope_id, name, since_rfc3339, METRIC_RETENTION_PER_SERIES],
                |row| row.get::<_, f64>(0),
            )?;
            rows.collect()
        })?;
        Ok(MetricSummary::from_values(values))
    }

    /// Series names of one scope observed at or after `since`, most active
    /// first (event count desc, then name), capped at `limit`.
    ///
    /// This is the bounded discovery step of `GET /metrics`: the endpoint never
    /// scans an unbounded name space, it asks for at most the operation cap.
    pub fn metric_names(
        &self,
        scope_id: &str,
        since_rfc3339: &str,
        limit: usize,
    ) -> Result<Vec<String>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT name FROM mq_metric_events
                 WHERE scope_id = ?1 AND recorded_at >= ?2
                 GROUP BY name
                 ORDER BY COUNT(*) DESC, name
                 LIMIT ?3",
            )?;
            let rows = statement.query_map(
                params![scope_id, since_rfc3339, limit as i64],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect()
        })
    }

    /// Series names of one scope inside a `since` window whose name is
    /// `<prefix>…<suffix>`, in name order, capped at `limit`.
    ///
    /// The bounded discovery step for a reader that owns a NAMED series family
    /// (`request.<endpoint>.duration_ms`, the per-endpoint latency the daemon
    /// records on every request, round v1.7.0 T3). [`Store::metric_names`]
    /// cannot serve that read: it orders by event count, so a quiet endpoint's
    /// series would be crowded out by the busiest ones — a telemetry summary
    /// that silently reports only the top-40 endpoints. `prefix` and `suffix`
    /// are caller-side literals (never request text), matched by position, so
    /// no `LIKE` pattern of a caller can widen the family.
    pub fn metric_names_matching(
        &self,
        scope_id: &str,
        since_rfc3339: &str,
        prefix: &str,
        suffix: &str,
        limit: usize,
    ) -> Result<Vec<String>, StoreError> {
        self.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT name FROM mq_metric_events
                 WHERE scope_id = ?1 AND recorded_at >= ?2
                   AND substr(name, 1, length(?3)) = ?3
                   AND substr(name, length(name) - length(?4) + 1) = ?4
                 GROUP BY name
                 ORDER BY name
                 LIMIT ?5",
            )?;
            let rows = statement.query_map(
                params![
                    scope_id,
                    since_rfc3339,
                    prefix,
                    suffix,
                    limit as i64
                ],
                |row| row.get::<_, String>(0),
            )?;
            rows.collect()
        })
    }

    /// Latest migration version applied to this database (0 when none).
    ///
    /// A probe started from inside an access already running on this thread
    /// fails with [`StoreError::ReentrantAccess`]: it takes the same connection
    /// mutex. [`Store::open`] does not come through here — it reads the version
    /// from its own not-yet-shared connection through the migrations helper, so
    /// the open path stays unguarded without weakening this public method.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        let _access = AccessGuard::enter()?;
        let conn = self.connection()?;
        migrations::schema_version(&conn)
    }

    /// Read access to the underlying connection, pinned read-only for the
    /// duration of the closure: `PRAGMA query_only` is raised before `f` runs
    /// and restored afterwards, so a write attempted here fails with
    /// `SQLITE_READONLY` instead of bypassing the `BEGIN IMMEDIATE` channel.
    /// The restore runs even when `f` returns an error. (A panicking closure
    /// poisons the connection mutex, so the store then reports `Poisoned`
    /// rather than staying silently read-only.) A read started from inside an
    /// access already running on this thread fails with
    /// [`StoreError::ReentrantAccess`].
    pub fn read<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        self.read_channel(|conn| f(conn).map_err(StoreError::Sqlite))
    }

    /// Read channel for the code-graph indexer: the same read-only pin and
    /// re-entrancy guard as [`Store::read`], carrying the indexer's typed
    /// domain error ([`crate::codegraph::CodeGraphError`]) so a planning step
    /// that fails in the filesystem scan reports its own cause instead of a
    /// mislabelled SQLite error.
    pub fn read_codegraph<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, crate::codegraph::CodeGraphError>,
    ) -> Result<T, crate::codegraph::CodeGraphError> {
        self.read_channel(f)
    }

    /// Shared body of every read channel: fail-fast re-entrancy, the read-only
    /// pin raised before `f` and restored on every exit path, and the caller's
    /// own error type for the failures the channel itself can produce.
    fn read_channel<T, E>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StoreError> + From<rusqlite::Error>,
    {
        // First, before the connection: an access started inside another one on
        // this thread must report itself, not queue behind a lock it holds.
        let _access = AccessGuard::enter()?;
        let conn = self.connection()?;
        conn.pragma_update(None, "query_only", "ON")?;
        let value = f(&conn);
        // Restored before the closure outcome is propagated: a `?` on the line
        // above would leave this shared connection read-only for every later
        // caller. The closure error wins when both fail (it is the real cause).
        let restored = conn.pragma_update(None, "query_only", "OFF");
        match value {
            Ok(value) => {
                restored?;
                Ok(value)
            }
            Err(err) => Err(err),
        }
    }

    /// Escape hatch for test fixtures and migrations: raw access to the
    /// underlying connection. Writes performed here bypass the `BEGIN
    /// IMMEDIATE` single-writer channel — prefer [`Store::read`] or
    /// [`Store::write`]. It still takes the shared connection mutex, so a raw
    /// access started from inside an access already running on this thread
    /// fails with [`StoreError::ReentrantAccess`] like every other channel.
    pub fn with_raw_connection<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let _access = AccessGuard::enter()?;
        let conn = self.connection()?;
        f(&conn).map_err(StoreError::Sqlite)
    }

    /// The pre-`read` name of [`Store::with_raw_connection`], kept so existing
    /// fixtures and callers compile: same raw access, same caveat, and the same
    /// [`StoreError::ReentrantAccess`] fail-fast inherited through that
    /// delegation.
    pub fn with_connection<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        self.with_raw_connection(f)
    }

    /// Write access: runs `f` inside a `BEGIN IMMEDIATE` transaction (the
    /// single write channel of the one-writer discipline; D18). Rolling back
    /// on `Err` from the closure or failed commit is transactional via Drop.
    /// A nested store access on the same thread inside `f` fails with
    /// [`StoreError::ReentrantAccess`].
    pub fn write<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction) -> rusqlite::Result<T>,
    ) -> Result<T, StoreError> {
        let _access = AccessGuard::enter()?;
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
        let _access = AccessGuard::enter()?;
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Write channel for the incident ledger (migration 016): same `BEGIN
    /// IMMEDIATE` / one-writer discipline as [`Store::write`], carrying the
    /// ledger's typed domain error ([`crate::incidents::IncidentError`]) so a
    /// refused filing (an unknown category, an empty text) and a refused
    /// transition (an id that is not a waiting incident of this scope) survive
    /// the transaction boundary as themselves instead of as a SQLite failure.
    pub fn write_incidents<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, crate::incidents::IncidentError>,
    ) -> Result<T, crate::incidents::IncidentError> {
        let _access = AccessGuard::enter()?;
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Write channel for the cold invalidation archive (migration 013): same
    /// `BEGIN IMMEDIATE` / one-writer discipline as [`Store::write`], carrying
    /// the archive's typed domain error ([`archive::ArchiveError`]) so a
    /// refused move (a live fact, a fact still referenced by a hot row) is
    /// distinguishable from a SQLite failure at the transaction boundary.
    pub fn write_archive<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, archive::ArchiveError>,
    ) -> Result<T, archive::ArchiveError> {
        let _access = AccessGuard::enter()?;
        let mut conn = self.connection()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Write channel for the declared ontology (migration 020): same
    /// `BEGIN IMMEDIATE` / one-writer discipline as [`Store::write`], carrying the
    /// ontology's typed domain error so a refused synonym (a target that is not a
    /// declared term) survives the transaction boundary as itself instead of as a
    /// SQLite failure.
    pub fn write_ontology<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, crate::ontology::OntologyError>,
    ) -> Result<T, crate::ontology::OntologyError> {
        let _access = AccessGuard::enter()?;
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
        let _access = AccessGuard::enter()?;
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

/// Declare the vocabulary the graph already uses (round v1.8.0, T3 [S6]).
///
/// Runs at every open, after the migrations, in its own short transaction: the
/// seed is idempotent (`ontology::seed_vocabulary` uses `INSERT OR IGNORE`), so an
/// open that finds nothing new writes nothing. It lives here rather than inside
/// migration 020 because a migration runs exactly once — a seed baked into the DDL
/// would declare only the terms that existed at upgrade time and never the ones the
/// graph has used since (see that migration's header).
fn seed_ontology(conn: &mut rusqlite::Connection) -> Result<(), StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    crate::ontology::seed_vocabulary(&tx)?;
    tx.commit()?;
    Ok(())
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
/// Caller contract: on the migrate path this runs only while the startup lock
/// is held. `PRAGMA journal_mode = WAL` switches the journal at database level
/// and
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

/// Data-directory path of the migration startup lock file: hidden, derived
/// from the database file name so two databases in one directory never block
/// each other.
pub fn migrate_lock_path(db_path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(db_path.file_name().unwrap_or_default());
    name.push(MIGRATE_LOCK_SUFFIX);
    db_path.parent().unwrap_or_else(|| Path::new("")).join(name)
}

/// Restrict a data directory this store itself created to owner-only access
/// (`0o700`). Never called on a pre-existing directory: the store must not
/// change the permissions of a directory it did not create (JD-A-001).
#[cfg(unix)]
fn restrict_dir_permissions(data_dir: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Non-Unix: no-op. Ownership there comes from the platform's ACL/default
/// inheritable permissions, and the store does not second-guess them.
#[cfg(not(unix))]
fn restrict_dir_permissions(_data_dir: &Path) -> Result<(), StoreError> {
    Ok(())
}

/// Restrict the database file to owner-only access (`0o600`), plus the
/// `-wal`/`-shm` sidecars when the journal has already created them (best
/// effort: a missing sidecar is the normal state, not an error).
#[cfg(unix)]
fn restrict_db_permissions(db_path: &Path) -> Result<(), StoreError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(db_path, fs::Permissions::from_mode(0o600))?;
    for suffix in SIDECAR_SUFFIXES {
        let mut sidecar = db_path.as_os_str().to_os_string();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        if sidecar.exists() {
            let _ = fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
}

/// Non-Unix: no-op, see [`restrict_dir_permissions`].
#[cfg(not(unix))]
fn restrict_db_permissions(_db_path: &Path) -> Result<(), StoreError> {
    Ok(())
}

/// Aggregate of one metric series over a `since` window.
///
/// Numeric fields are `f64` because the stored column is `REAL` (durations,
/// counts and 0/1 error flags all share one table). Percentiles are
/// nearest-rank on the ascending sorted values: index
/// `ceil(p * n) - 1`, which for `n = 1` is the single value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricSummary {
    /// Observations inside the window.
    pub count: i64,
    /// Arithmetic sum of the observations.
    pub sum: f64,
    /// `sum / count` (0.0 when the window is empty).
    pub avg: f64,
    /// Smallest observation (0.0 when the window is empty).
    pub min: f64,
    /// Largest observation (0.0 when the window is empty).
    pub max: f64,
    /// Median (nearest-rank).
    pub p50: f64,
    /// 95th percentile (nearest-rank).
    pub p95: f64,
}

impl MetricSummary {
    /// The empty window: `count = 0`, every statistic `0.0`.
    pub fn empty() -> MetricSummary {
        MetricSummary {
            count: 0,
            sum: 0.0,
            avg: 0.0,
            min: 0.0,
            max: 0.0,
            p50: 0.0,
            p95: 0.0,
        }
    }

    /// Aggregate already-fetched observations. Order does not matter: the
    /// values are sorted here, so the caller keeps the storage order.
    fn from_values(mut values: Vec<f64>) -> MetricSummary {
        if values.is_empty() {
            return MetricSummary::empty();
        }
        // NaN/ordering edge cases are not meaningful for our own telemetry;
        // they sort as equal rather than panicking on a comparison.
        values.sort_by(|left, right| {
            left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
        });
        let count = values.len() as i64;
        let sum: f64 = values.iter().sum();
        MetricSummary {
            count,
            sum,
            avg: sum / count as f64,
            min: values[0],
            max: values[values.len() - 1],
            p50: nearest_rank(&values, 0.50),
            p95: nearest_rank(&values, 0.95),
        }
    }
}

/// Nearest-rank percentile on an ascending slice (index `ceil(p * n) - 1`).
fn nearest_rank(sorted: &[f64], percentile: f64) -> f64 {
    debug_assert!(!sorted.is_empty(), "percentiles need at least one value");
    let rank = (percentile * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

/// Owner line persisted in the startup lock: `"<pid> <unix_millis>\n"`.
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

/// Exclusive create of the startup lock file, polling while a concurrent
/// migrator holds it. Held for at most one configure+migrate window; removed on
/// drop.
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
