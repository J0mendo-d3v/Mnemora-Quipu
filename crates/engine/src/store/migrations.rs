//! Versioned migration runner (`include_str!` SQL files, one `BEGIN
//! IMMEDIATE` transaction per migration). Caller serializes with the data-dir
//! `migrate.lock` (see `super::MigrationLock`).

use rusqlite::{TransactionBehavior, params};

use super::StoreError;

/// (version, name, sql) applied in ascending order.
const MIGRATIONS: &[(i64, &str, &str)] = &[
    (
        1,
        "001_initial_tables",
        include_str!("migrations/001_initial_tables.sql"),
    ),
    (
        2,
        "002_scope_bindings",
        include_str!("migrations/002_scope_bindings.sql"),
    ),
    (
        3,
        "003_freshness_lifecycle",
        include_str!("migrations/003_freshness_lifecycle.sql"),
    ),
    (
        4,
        "004_knowledge_identity",
        include_str!("migrations/004_knowledge_identity.sql"),
    ),
    (
        5,
        "005_code_graph",
        include_str!("migrations/005_code_graph.sql"),
    ),
    (
        6,
        "006_registry",
        include_str!("migrations/006_registry.sql"),
    ),
    (
        7,
        "007_engram_reader",
        include_str!("migrations/007_engram_reader.sql"),
    ),
    (
        8,
        "008_retrieval",
        include_str!("migrations/008_retrieval.sql"),
    ),
    (
        9,
        "009_metrics",
        include_str!("migrations/009_metrics.sql"),
    ),
    (
        10,
        "010_file_mtime",
        include_str!("migrations/010_file_mtime.sql"),
    ),
    (
        11,
        "011_usage_counters",
        include_str!("migrations/011_usage_counters.sql"),
    ),
    (
        12,
        "012_changelog_versions",
        include_str!("migrations/012_changelog_versions.sql"),
    ),
    (
        13,
        "013_facts_archive",
        include_str!("migrations/013_facts_archive.sql"),
    ),
    (
        14,
        "014_entity_cooccurrence",
        include_str!("migrations/014_entity_cooccurrence.sql"),
    ),
    (
        15,
        "015_usage_kind_freedom",
        include_str!("migrations/015_usage_kind_freedom.sql"),
    ),
    (
        16,
        "016_incidents",
        include_str!("migrations/016_incidents.sql"),
    ),
    (
        17,
        "017_index_registry",
        include_str!("migrations/017_index_registry.sql"),
    ),
    (
        18,
        "018_extractor_identity",
        include_str!("migrations/018_extractor_identity.sql"),
    ),
    (
        19,
        "019_reference_resolution",
        include_str!("migrations/019_reference_resolution.sql"),
    ),
    (
        20,
        "020_ontology",
        include_str!("migrations/020_ontology.sql"),
    ),
    (
        21,
        "021_reverse_index",
        include_str!("migrations/021_reverse_index.sql"),
    ),
];

/// Highest migration version compiled into this binary.
pub(crate) fn latest_version() -> i64 {
    MIGRATIONS
        .last()
        .map(|(version, _, _)| *version)
        .expect("migration table must not be empty")
}

/// Applied migration version of the database (0 when never migrated).
pub(crate) fn schema_version(conn: &rusqlite::Connection) -> Result<i64, StoreError> {
    // The migrations table is created by migration 001 itself, so its absence
    // is the "never migrated" state, not an error.
    let initialized: i64 = conn.query_row(
        "SELECT COALESCE((
             SELECT 1 FROM sqlite_master
             WHERE type = 'table' AND name = 'mq_schema_migrations'
         ), 0)",
        [],
        |row| row.get(0),
    )?;
    if initialized == 0 {
        return Ok(0);
    }
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM mq_schema_migrations",
        [],
        |row| row.get(0),
    )
    .map_err(StoreError::Sqlite)
}

/// Apply every pending migration; no-op when the database is current (a
/// contender may have migrated while the caller waited for the startup lock).
pub(crate) fn run_pending(
    conn: &mut rusqlite::Connection,
) -> Result<(), StoreError> {
    for (version, name, sql) in MIGRATIONS {
        let current = schema_version(conn)?;
        if current >= *version {
            continue;
        }
        // One small transaction per migration: DDL + the version row commit
        // atomically (write discipline: BEGIN IMMEDIATE, single writer D18).
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(sql)?;
        // Applied at = RFC3339 UTC via the column's DEFAULT expression.
        tx.execute(
            "INSERT INTO mq_schema_migrations (version, name) VALUES (?1, ?2)",
            params![*version, *name],
        )?;
        tx.commit()?;
    }
    Ok(())
}
