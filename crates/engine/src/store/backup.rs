//! Backup and verify substrate for `mnemora backup` / `mnemora restore`
//! (task R4 [S12], cheap-improvements item 4).
//!
//! Contracts
//! - The copy is `VACUUM INTO ?1`, the statement the engine's SQLite already
//!   provides: no new dependency, no read-then-write race with a live writer,
//!   and the target is a plain rollback-journal database file — which is what
//!   lets [`verify`] open it read-only with no `-wal`/`-shm` beside it.
//! - `VACUUM INTO` refuses an existing target, and [`backup`] keeps that rule:
//!   it never removes or truncates a file. The overwrite decision belongs to
//!   the caller (`mnemora backup --force`).
//! - [`verify`] opens the copy read-only and judges it: `PRAGMA
//!   integrity_check` must answer `ok` and every [`CANONICAL_TABLES`] entry
//!   must be there. A copy that fails either rule is an error, never a report —
//!   installing it would replace a working store with one the daemon cannot
//!   use.
//! - The canonical list is the migrated schema of this binary (migrations
//!   001–017, FTS5 virtual tables included); `canonical_table_list_matches_the
//!   _migrated_schema` in `tests/backup.rs` keeps it honest, so a migration
//!   that adds a table cannot leave verification silently weaker.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{OpenFlags, params};

/// Tables every migrated Mnemora database holds: the ordinary tables of
/// migrations 001–010 plus the three FTS5 virtual tables of migration 008 and
/// the three cold-archive tables of migration 013. (Migration 011 added
/// `mq_usage` and migration 012 only added columns, which the integrity check
/// covers instead of this list.)
///
/// The archive tables are listed because a copy that lost them would silently
/// weaken every revert: `restore` would install a database whose cold storage
/// is gone. The co-occurrence table (migration 014) is listed for the same
/// reason the archive lesson taught: a restore that dropped the materialized
/// pairs would answer every `/entity/<id>/partners` read with nothing, which
/// reads as "these entities never met" instead of "this copy is incomplete".
///
/// The free-form usage-kind table (migration 015) is listed too: its counts are
/// the only measurement of the reading surfaces added after v1 (`/entity`), so a
/// copy that lost it would verify only to report a brain that served nothing.
///
/// The incident ledger (migration 016) is listed for the same reason: a copy
/// that lost it would restore a brain whose filed incidents — the user's own
/// record of what failed — are gone, and "no incident was ever filed" is not a
/// statement a restore may invent.
///
/// The declared index registry (migration 017) is listed too: its rows are the
/// multi-index's own contract (each index's key shape, the query it serves, its
/// freshness and the `ranking_never` CHECK). A copy that lost it would restore a
/// brain that cannot say which indexes it holds — `GET /indexes` would answer
/// empty and `/summary` would report zero declarations the schema did seed.
///
/// The declared ontology (migration 020) is listed too: its rows are the
/// vocabulary a reviewer accepted, and a copy that lost them would restore a brain
/// whose vocabulary is empty again — every capture would then be "outside" nothing
/// and the reviewer's decisions would have to be re-made from memory. The 019 ref
/// candidate list rides with `mq_unresolved_refs` (one verdict, one explaining
/// list).
///
/// FTS shadow tables (`*_data`, `*_idx`, `*_docsize`, `*_config`) and
/// `sqlite_sequence` are deliberately absent: SQLite owns and recreates them,
/// and a copy that lost one is caught by the integrity check instead of a
/// name-by-name comparison.
pub const CANONICAL_TABLES: [&str; 34] = [
    "mq_schema_migrations",
    "mq_scopes",
    "mq_nodes",
    "mq_edges",
    "mq_facts",
    "mq_fact_evidence",
    "mq_sources",
    "mq_source_versions",
    "mq_aliases",
    "mq_scope_bindings",
    "mq_episode_refs",
    "mq_review_candidates",
    "mq_access_log",
    "mq_files",
    "mq_code_symbols",
    "mq_unresolved_refs",
    "mq_ref_candidates",
    "mq_libraries",
    "mq_library_adoptions",
    "mq_sync_jobs",
    "mq_reader_state",
    "mq_nodes_fts",
    "mq_facts_fts",
    "mq_code_symbols_fts",
    "mq_metric_events",
    "mq_usage",
    "mq_facts_archive",
    "mq_fact_evidence_archive",
    "mq_access_log_archive",
    "mq_entity_cooccurrence",
    "mq_usage_free",
    "mq_incidents",
    "mq_indexes",
    "mq_ontology_terms",
];

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// The copy is not an intact database: `PRAGMA integrity_check` failed or
    /// answered something other than `ok`.
    #[error("backup integrity check failed for {path}: {detail}")]
    Integrity { path: PathBuf, detail: String },
    /// The copy is intact but is not a Mnemora database (a foreign or ancient
    /// file): restoring it would lose the canonical schema.
    #[error("backup {path} is missing canonical table(s): {missing}")]
    MissingTables { path: PathBuf, missing: String },
}

/// What a verified backup holds, as reported by [`verify`] and printed by
/// `mnemora restore --verify-only`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReport {
    /// The verified backup file.
    pub path: PathBuf,
    /// Size of that file in bytes.
    pub bytes: u64,
    /// `PRAGMA integrity_check` verdict (`ok`, the only value that reaches a
    /// report).
    pub integrity: String,
    /// Highest `mq_schema_migrations.version` recorded in the copy (0 when it
    /// records none).
    pub schema_version: i64,
    /// Canonical tables found in the copy, in [`CANONICAL_TABLES`] order.
    pub tables: Vec<&'static str>,
}

/// Write a `VACUUM INTO` copy of `conn`'s database at `path` and return the
/// number of bytes written.
///
/// The target must not exist yet: `VACUUM INTO` — and therefore this function —
/// refuses to overwrite a file, so the overwrite decision stays with the
/// caller ([`crate::Store::with_raw_connection`] is the documented way to hand
/// this function the store's connection).
pub fn backup(conn: &rusqlite::Connection, path: &Path) -> Result<u64, BackupError> {
    // SQLite takes the target as a SQL string and rusqlite has no `ToSql for
    // Path`; a lossy conversion is the only shape a non-UTF-8 path can take
    // here, and it fails loudly (no such directory) rather than guessing.
    let target = path.to_string_lossy().into_owned();
    conn.execute("VACUUM INTO ?1", params![target])?;
    Ok(fs::metadata(path)?.len())
}

/// Verify the backup at `path` without writing to it: read-only open,
/// `PRAGMA integrity_check`, then the canonical-table presence report.
///
/// Only an intact, complete copy reaches `Ok`; a truncated or corrupted file
/// fails with [`BackupError::Integrity`] (the SQLite verdict as the detail) and
/// a foreign database fails with [`BackupError::MissingTables`], which names
/// the missing tables.
pub fn verify(path: &Path) -> Result<VerifyReport, BackupError> {
    let bytes = fs::metadata(path)?.len();
    // Read-only: judging a copy must not journal, migrate or otherwise change
    // it. A `VACUUM INTO` target carries no sidecars, so this open needs none.
    let conn = rusqlite::Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| integrity_error(path, error))?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|error| integrity_error(path, error))?;
    if integrity != "ok" {
        return Err(BackupError::Integrity {
            path: path.to_owned(),
            detail: format!("PRAGMA integrity_check reported: {integrity}"),
        });
    }
    // A copy without the version table is a foreign database; the table check
    // below reports it by name, so an unreadable version is not its own error.
    let schema_version = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM mq_schema_migrations",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or(0);

    let created: Vec<String> = {
        let mut statement =
            conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<Vec<String>>>()?
    };
    let missing: Vec<&'static str> = CANONICAL_TABLES
        .iter()
        .copied()
        .filter(|table| !created.iter().any(|name| name == table))
        .collect();
    if !missing.is_empty() {
        return Err(BackupError::MissingTables {
            path: path.to_owned(),
            missing: missing.join(", "),
        });
    }

    Ok(VerifyReport {
        path: path.to_owned(),
        bytes,
        integrity,
        schema_version,
        tables: CANONICAL_TABLES.to_vec(),
    })
}

/// Fold a SQLite failure while judging a copy (`file is not a database`,
/// `database disk image is malformed`, ...) into the integrity diagnostic, so
/// every unusable copy reports the same rule and the same verdict shape.
fn integrity_error(path: &Path, error: rusqlite::Error) -> BackupError {
    BackupError::Integrity {
        path: path.to_owned(),
        detail: error.to_string(),
    }
}
