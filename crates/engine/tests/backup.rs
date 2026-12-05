//! Backup/verify substrate for `mnemora backup` / `mnemora restore`
//! (task R4 [S12], cheap-improvements item 4).
//!
//! Contracts: `crates/engine/src/store/backup.rs` — a `VACUUM INTO` copy that
//! reports the bytes written, and a read-only [`verify`] that reports the
//! integrity verdict plus the canonical-table presence. No new dependency: the
//! whole copy is the SQLite statement the engine already links.
//!
//! Scratch discipline: every database lives in a `tempfile::TempDir` under the
//! system temp dir, never inside the worktree.

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::knowledge::{CuratedFact, FactObject, NewNode, capture_fact, upsert_node};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::backup::{BackupError, CANONICAL_TABLES, backup, verify};
use engine::store::cooccurrence::entity_partners;
use engine::store::scope_bindings::ensure_scope;

/// Fresh temp data dir + db path for one test.
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// One scope row through the write channel: the content a verified copy must
/// still carry.
fn seed_scope(store: &Store) -> i64 {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy)
                 VALUES (?1, ?2, ?3)",
                params!["user-a", "private", "local"],
            )?;
            tx.query_row("SELECT last_insert_rowid()", [], |row| row.get::<_, i64>(0))
        })
        .expect("seed a scope")
}

/// `VACUUM INTO` through the store's documented raw-connection escape hatch.
fn make_backup(store: &Store, target: &Path) -> u64 {
    store
        .with_raw_connection(|conn| Ok(backup(conn, target).expect("VACUUM INTO the backup")))
        .expect("raw store access")
}

/// The copy is complete: `backup` reports the size of the file a caller can
/// find, `verify` reads it back as an intact database that carries every
/// canonical table, and a store reopened on it still holds the source rows.
#[test]
fn backup_then_verify_roundtrips_the_database() {
    let (dir, db_path) = temp_db();
    let store = Store::open(&db_path).expect("open the source store");
    let scope_id = seed_scope(&store);
    let target = dir.path().join("backup.db");

    let bytes = make_backup(&store, &target);
    assert!(bytes > 0, "VACUUM INTO wrote a non-empty copy");
    assert_eq!(
        bytes,
        std::fs::metadata(&target).expect("backup metadata").len(),
        "the reported byte count is the size of the file at the target path"
    );

    let report = verify(&target).expect("a fresh copy verifies");
    assert_eq!(report.path, target, "the report names the verified file");
    assert_eq!(report.bytes, bytes, "the report counts the verified bytes");
    assert_eq!(report.integrity, "ok", "PRAGMA integrity_check verdict");
    assert_eq!(
        report.schema_version,
        store.latest_schema_version(),
        "a copy of a migrated database records its schema version"
    );
    assert_eq!(
        report.tables.len(),
        CANONICAL_TABLES.len(),
        "an intact copy holds every canonical table: {:?}",
        report.tables
    );

    // Not just structurally intact: the copy holds the source content.
    let restored = Store::open(&target).expect("the copy opens as a store");
    let owner: String = restored
        .read(|conn| {
            conn.query_row(
                "SELECT owner_user_id FROM mq_scopes WHERE id = ?1",
                [scope_id],
                |row| row.get(0),
            )
        })
        .expect("read the restored row");
    assert_eq!(owner, "user-a", "the copied scope row survived the roundtrip");
    restored.close().expect("close the restored store");
    store.close().expect("close the source store");
}

/// The published canonical-table list is the schema's own: a migration that
/// adds or renames a table without updating [`CANONICAL_TABLES`] fails here
/// instead of making `verify` accept a backup that restores incompletely.
#[test]
fn canonical_table_list_matches_the_migrated_schema() {
    let (_dir, db_path) = temp_db();
    let store = Store::open(&db_path).expect("open a freshly migrated store");
    let created: Vec<String> = store
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect()
        })
        .expect("list the schema's tables");

    for table in CANONICAL_TABLES {
        assert!(
            created.iter().any(|name| name == table),
            "{table} is listed as canonical but the migrated schema does not create it: {created:?}"
        );
    }
}

/// A truncated copy is not a backup: `verify` fails with an integrity
/// diagnostic that names the check and the file, instead of returning a report.
#[test]
fn truncated_backup_fails_with_an_integrity_diagnostic() {
    let (dir, db_path) = temp_db();
    let store = Store::open(&db_path).expect("open the source store");
    seed_scope(&store);
    let target = dir.path().join("backup.db");
    make_backup(&store, &target);
    store.close().expect("close the source store");

    let length = std::fs::metadata(&target).expect("backup metadata").len();
    OpenOptions::new()
        .write(true)
        .open(&target)
        .expect("open the copy for truncation")
        .set_len(length / 2)
        .expect("truncate the copy");

    let error = verify(&target).expect_err("a truncated copy cannot verify");
    let message = error.to_string();
    assert!(
        message.contains("integrity"),
        "the diagnostic names the integrity check: {message}"
    );
    assert!(
        message.contains(&target.display().to_string()),
        "the diagnostic names the file: {message}"
    );
    assert!(
        matches!(error, BackupError::Integrity { .. }),
        "a truncated copy is an integrity failure: {error:?}"
    );
}

/// A corrupted copy fails the same way: incomplete page data is reported, not
/// silently accepted as a restorable database.
#[test]
fn corrupt_backup_fails_with_an_integrity_diagnostic() {
    let (dir, db_path) = temp_db();
    let store = Store::open(&db_path).expect("open the source store");
    seed_scope(&store);
    let target = dir.path().join("backup.db");
    make_backup(&store, &target);
    store.close().expect("close the source store");

    // Scribble over the first content page (page 1 is the header): the copy is
    // the right size and the wrong content, the case truncation does not cover.
    let mut file = OpenOptions::new()
        .write(true)
        .open(&target)
        .expect("open the copy for corruption");
    file.seek(SeekFrom::Start(4096)).expect("seek past the header page");
    file.write_all(&[0xff; 8192]).expect("corrupt the content page");
    file.flush().expect("flush the corruption");

    let error = verify(&target).expect_err("a corrupted copy cannot verify");
    let message = error.to_string();
    assert!(
        message.contains("integrity"),
        "the diagnostic names the integrity check: {message}"
    );
    assert!(
        matches!(error, BackupError::Integrity { .. }),
        "a corrupted copy is an integrity failure: {error:?}"
    );
}

/// A readable SQLite file that is not a Mnemora database (no canonical tables)
/// is refused: restoring it would replace a working store with one the daemon
/// cannot use.
#[test]
fn a_database_without_the_canonical_tables_is_rejected() {
    let (dir, _db_path) = temp_db();
    let target = dir.path().join("foreign.db");
    let conn = rusqlite::Connection::open(&target).expect("create a foreign database");
    conn.execute_batch(
        "CREATE TABLE mq_schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL);",
    )
    .expect("create the one table a foreign file has");
    drop(conn);

    let error = verify(&target).expect_err("a foreign database is not a mnemora backup");
    let message = error.to_string();
    assert!(
        message.contains("missing canonical table"),
        "the diagnostic says which rule failed: {message}"
    );
    assert!(
        message.contains("mq_facts"),
        "the diagnostic names a missing canonical table: {message}"
    );
    assert!(
        matches!(error, BackupError::MissingTables { .. }),
        "an incomplete schema is its own failure class: {error:?}"
    );
}

/// S4 round-trip: the co-occurrence table is canonical, so a backup carries it
/// and a restore answers the same partnership read. The sequence is the real
/// one — back up, lose the source (the test's "wipe": a fresh data directory
/// whose database is the copy `mnemora restore` installs), then read the
/// restored store — because a table that verification forgot would restore an
/// empty partnership list that reads as "these entities never met".
#[test]
fn the_cooccurrence_table_survives_backup_and_restore() {
    let (dir, db_path) = temp_db();
    let store = Store::open(&db_path).expect("open the source store");
    let scope = ScopeId::from_identity("acme", "/work/acme");
    store
        .write(|tx| ensure_scope(tx, &scope))
        .expect("ensure the scope row");
    let node = |name: &str| -> i64 {
        store
            .write_knowledge(|tx| {
                upsert_node(
                    tx,
                    &scope,
                    &NewNode {
                        node_id: None,
                        node_type: "topic",
                        canonical_name: name,
                        attributes_json: None,
                    },
                )
            })
            .expect("create a node")
            .node_id
    };
    let hub = node("Backup Hub");
    let partner = node("Backup Partner");
    for predicate in ["mentions", "cites"] {
        store
            .write_knowledge(|tx| {
                capture_fact(
                    tx,
                    &scope,
                    &CuratedFact {
                        subject_node_id: hub,
                        predicate,
                        object: FactObject::Node(partner),
                        fact_text: None,
                        confidence: 1.0,
                        evidence: Vec::new(),
                        what: None,
                        why: None,
                        where_text: None,
                        valid_from: None,
                        expires_at: None,
                        operation_id: None,
                        supersedes: None,
                    },
                )
            })
            .expect("capture a pair fact");
    }
    let scope_row = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id FROM mq_scopes WHERE scope_id = ?1",
                params![scope.to_string()],
                |row| row.get::<_, i64>(0),
            )
        })
        .expect("read the scope row");
    let read_partners = |store: &Store| {
        store
            .read(|conn| entity_partners(conn, scope_row, hub, 25))
            .expect("read the partnership page")
            .expect("the hub exists")
    };
    let before = read_partners(&store);
    assert_eq!(
        before.partners.len(),
        1,
        "the source holds one materialized pair: {before:?}"
    );
    assert_eq!(before.partners[0].cooccurrence_count, 2);

    let target = dir.path().join("backup.db");
    make_backup(&store, &target);
    store.close().expect("close the source store");

    // The canonical list now covers the table, so verification reports it.
    let report = verify(&target).expect("a fresh copy verifies");
    assert!(
        report
            .tables
            .iter()
            .any(|table| *table == "mq_entity_cooccurrence"),
        "the co-occurrence table is canonical: {:?}",
        report.tables
    );

    // "Wipe then restore": a fresh data directory whose database is the copy,
    // the same file `mnemora restore <path> --yes` installs.
    let restored_dir = tempdir().expect("system temp dir");
    let restored_path = restored_dir.path().join("mnemora.db");
    std::fs::copy(&target, &restored_path).expect("install the copy as the database");
    let restored = Store::open(&restored_path).expect("open the restored store");
    let after = read_partners(&restored);
    assert_eq!(
        after, before,
        "the restored partnership read is identical to the backed-up one"
    );
    restored.close().expect("close the restored store");
}
