//! Integration tests for the T1 core store (task T1 [S14,S1]).
//! Each test names the contract rule it covers; contracts: docs/plan.md §2/§3/§4
//! (= D18), odd/tasks/plan-v1.md T1, Engram RE doc §2.2 (DSN), D25 freshness
//! defaults (candidate/active at capture).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::params;
use tempfile::{tempdir, TempDir};

use engine::store::{Store, StoreError};

/// Fresh temp data dir + db path for one test.
/// Scratch lives in the system temp dir, never inside the worktree.
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

struct Seed {
    scope_id: i64,
    node_a: i64,
    node_b: i64,
}

/// One scope plus two knowledge nodes, committed through the BEGIN IMMEDIATE
/// write channel (the only write path the engine exposes in v0).
fn seed_scope_with_nodes(store: &Store) -> Seed {
    let (scope_id, node_a, node_b) = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy)
                 VALUES (?1, ?2, ?3)",
                params!["user-a", "private", "local"],
            )?;
            let scope_id = tx.query_row("SELECT last_insert_rowid()", [], |r| r.get::<_, i64>(0))?;
            let mut nodes = [0i64; 2];
            // Distinct entities: migration 004 makes (scope, type, normalized
            // name) UNIQUE, so fixture nodes must not shadow each other.
            for (i, name) in ["SQLite", "DuckDB"].iter().enumerate() {
                tx.execute(
                    "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![scope_id, "technology", name, name.to_lowercase()],
                )?;
                nodes[i] = tx.query_row("SELECT last_insert_rowid()", [], |r| r.get::<_, i64>(0))?;
            }
            Ok((scope_id, nodes[0], nodes[1]))
        })
        .expect("seed scope + nodes");
    Seed { scope_id, node_a, node_b }
}

fn assert_foreign_key_violation(err: &StoreError) {
    match err {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi, msg)) => {
            let constraint = ffi.code == rusqlite::ErrorCode::ConstraintViolation;
            let foreign_key_msg =
                msg.as_deref().is_some_and(|m| m.contains("FOREIGN KEY constraint failed"));
            assert!(
                constraint && foreign_key_msg,
                "unexpected sqlite failure: code={:?} msg={msg:?}",
                ffi.code
            );
        }
        other => panic!("expected FOREIGN KEY violation, got: {other:?}"),
    }
}

fn assert_unique_violation(err: &StoreError) {
    match err {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(_, Some(msg))) => {
            assert!(
                msg.contains("UNIQUE constraint failed"),
                "expected a UNIQUE violation, got: {msg}"
            );
        }
        other => panic!("expected UNIQUE constraint violation, got: {other:?}"),
    }
}

/// The engine's generated timestamps must render the RFC3339 UTC shape
/// `YYYY-MM-DDTHH:MM:SS.mmmZ` (migration 001 default expression).
fn assert_rfc3339_utc_millis(ts: &str) {
    let len = ts.len();
    assert_eq!(len, 24, "timestamp '{ts}' must be the fixed RFC3339 UTC millis shape");
    let digits = |s: &str, at: &str| {
        assert!(
            s.as_bytes().iter().all(u8::is_ascii_digit),
            "timestamp '{ts}' has non-digit {at}"
        );
    };
    digits(&ts[0..4], "year");
    assert_eq!(&ts[4..5], "-");
    digits(&ts[5..7], "month");
    assert_eq!(&ts[7..8], "-");
    digits(&ts[8..10], "day");
    assert_eq!(&ts[10..11], "T");
    digits(&ts[11..13], "hour");
    assert_eq!(&ts[13..14], ":");
    digits(&ts[14..16], "minute");
    assert_eq!(&ts[16..17], ":");
    digits(&ts[17..19], "second");
    assert_eq!(&ts[19..20], ".");
    digits(&ts[20..23], "millis");
    assert_eq!(&ts[23..24], "Z");
}

/// DSN discipline rule (Engram RE §2.2, D18): WAL journal mode, busy_timeout
/// 5000ms, foreign_keys ON, synchronous NORMAL — visible on the connection
/// the store hands out.
#[test]
fn open_applies_dsn_discipline() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let (journal, busy_timeout, foreign_keys, synchronous) = store
        .with_connection(|conn| {
            let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            let busy_timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
            let synchronous: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            Ok((journal, busy_timeout, foreign_keys, synchronous))
        })
        .expect("read DSN pragmas");
    assert_eq!(journal.to_ascii_lowercase(), "wal");
    assert_eq!(busy_timeout, 5000);
    assert_eq!(foreign_keys, 1);
    assert_eq!(synchronous, 1); // NORMAL
    store.close().expect("close");
}

/// DSN-coverage rule (R3-DSN-COVERAGE): reopening an already-migrated database
/// takes the fast path (no pending migration, no startup lock) and the reopened
/// handle is still fully configured — latest schema version, WAL journal mode,
/// and the busy handler window in place.
#[test]
fn fast_path_reopens_migrated_database() {
    let (_dir, path) = temp_db();

    // First open runs every migration (slow path, under `migrate.lock`).
    let first = Store::open(&path).expect("first open");
    assert_eq!(first.schema_version().expect("schema version"), 8);
    first.close().expect("close");

    // Second open finds the database already current: nothing to migrate, so
    // the store must configure the connection on the fast path instead.
    let reopened = Store::open(&path).expect("reopen migrated database");
    assert_eq!(reopened.schema_version().expect("schema version"), 8);
    let (journal, busy_timeout) = reopened
        .with_connection(|conn| {
            let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            let busy_timeout: i64 = conn.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
            Ok((journal, busy_timeout))
        })
        .expect("read DSN pragmas on the reopened store");
    assert_eq!(journal.to_ascii_lowercase(), "wal", "reopened database keeps WAL");
    assert_eq!(busy_timeout, 5000, "reopened connection keeps the busy handler window");
    reopened.close().expect("close");
}

/// Migration rule (T1): opening twice on the same database is idempotent and
/// `schema_version` stays at the latest migration with exactly one applied row
/// per migration. (T3/T4/T5/T7/T8/T10 added migrations 003-008, so "latest"
/// is 8 and the eight migrations are recorded once each — the idempotency rule
/// itself is unchanged: a second open must not add rows.)
#[test]
fn migrate_twice_is_idempotent_and_schema_version_stable() {
    let (_dir, path) = temp_db();

    let first = Store::open(&path).expect("first open");
    assert_eq!(first.schema_version().expect("schema version"), 8);
    let rows = first
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get::<_, i64>(0))
        })
        .expect("count applied migrations");
    assert_eq!(rows, 8, "migrations 001 through 008 applied exactly once each");
    first.close().expect("close");

    let second = Store::open(&path).expect("second open");
    assert_eq!(second.schema_version().expect("schema version"), 8);
    let rows = second
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get::<_, i64>(0))
        })
        .expect("count applied migrations");
    assert_eq!(rows, 8, "idempotent second migration run");
    second.close().expect("close");
}

/// Startup-lock rule (T1): two concurrent open+migrate calls serialize on
/// `migrate.lock` in the data directory, both succeed, and migration 001 runs
/// to completion exactly once.
#[test]
fn concurrent_open_migrate_is_serialized_by_migrate_lock() {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");

    let handles: Vec<_> = (0..2)
        .map(|_| {
            let p = path.clone();
            std::thread::spawn(move || {
                let store = Store::open(&p).expect("open under migrate.lock");
                let version = store.schema_version().expect("schema version");
                store.close().expect("close");
                version
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().expect("worker thread"), 8);
    }

    // Every contender observed the fully migrated schema; migration 001 ran
    // exactly once across both concurrent migrations.
    let store = Store::open(&path).expect("open after contention");
    let rows: i64 = store
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))
        })
        .expect("count applied migrations");
    assert_eq!(rows, 8);
    let tables: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'mq_%'",
                [],
                |r| r.get(0),
            )
        })
        .expect("count schema tables");
    // Nine T1 tables, mq_scope_bindings (T2), the three T3 lifecycle tables,
    // the three T5 code-graph tables, the three T7 registry/job tables, the
    // T8 reader cursor and the three T10 FTS5 indexes with their four shadow
    // tables each (data/idx/docsize/config: a contentless FTS5 table has no
    // _content shadow table).
    assert_eq!(tables, 35, "schema provides the T1-T8 tables plus the three T10 FTS5 indexes");
    store.close().expect("close");

    assert!(
        !dir.path().join("migrate.lock").exists(),
        "migration lock cleaned up"
    );
}

/// FK enforcement rule (T1): an edge row with a bad node reference (or a bad
/// scope) fails with a FOREIGN KEY constraint error and stores nothing. The
/// test stays pure: no valid edge exists first, so every rejected insert fails
/// on the FK check alone (no UNIQUE-identity interference; SQLite surfaces a
/// pre-existing duplicate's UNIQUE error before the FK check).
#[test]
fn fk_enforcement_rejects_dangling_edge_reference() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    for (case, scope, source, target) in [
        ("dangling-target", seed.scope_id, seed.node_a, 999_999),
        ("dangling-source", seed.scope_id, 999_999, seed.node_b),
        ("dangling-scope", 999_999, seed.node_a, seed.node_b),
    ] {
        let rejected = store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_edges (scope_id, source_node_id, target_node_id, relation_type,
                                           provenance, confidence, status)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![scope, source, target, "relates_to", "curated", 1.0, "active"],
                )?;
                Ok(())
            })
            .expect_err(format!("{case} edge reference must fail").as_str());
        assert_foreign_key_violation(&rejected);
    }

    let edges: i64 = store
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM mq_edges", [], |r| r.get(0)))
        .expect("count edges");
    assert_eq!(edges, 0, "rejected inserts must never store rows");
    store.close().expect("close");
}

/// Edge-dedup rule (T1): the UNIQUE(source, target, relation_type) identity
/// lets the same edge insert twice only once — one row survives; the reverse
/// direction and other relation types are still distinct edges.
#[test]
fn edge_dedup_unique_source_target_relation() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    let insert_edge = |store: &Store, source: i64, target: i64, relation: &'static str| {
        store.write(|tx| {
            tx.execute(
                "INSERT INTO mq_edges (scope_id, source_node_id, target_node_id, relation_type,
                                       provenance, confidence, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![seed.scope_id, source, target, relation, "extracted", 0.9, "active"],
            )?;
            Ok(())
        })
    };

    insert_edge(&store, seed.node_a, seed.node_b, "relates_to").expect("first edge insert");
    let duplicate =
        insert_edge(&store, seed.node_a, seed.node_b, "relates_to").expect_err("duplicate identity");
    assert_unique_violation(&duplicate);

    let edges: i64 = store
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM mq_edges", [], |r| r.get(0)))
        .expect("count edges");
    assert_eq!(edges, 1, "dedup kept exactly one row");

    // The identity is the (source, target, kind) triple: reversed direction and
    // other kinds are different edges and must still insert.
    insert_edge(&store, seed.node_b, seed.node_a, "relates_to").expect("reverse edge");
    insert_edge(&store, seed.node_a, seed.node_b, "mentions").expect("other relation kind");
    let edges: i64 = store
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM mq_edges", [], |r| r.get(0)))
        .expect("count edges after non-duplicates");
    assert_eq!(edges, 3);
    store.close().expect("close");
}

/// Aliaseliness rule (T1): mq_aliases is unique per (scope_id, node_id,
/// normalized_alias, kind) — no duplicate rows; another kind adds another row.
#[test]
fn alias_unique_per_scope_node_alias_kind() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    let insert_alias = |store: &Store, node: i64, alias: &str, kind: &'static str| {
        store.write(|tx| {
            tx.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![seed.scope_id, node, alias, kind],
            )?;
            Ok(())
        })
    };

    insert_alias(&store, seed.node_a, "sqlite", "curated_label").expect("first alias");
    let duplicate = insert_alias(&store, seed.node_a, "sqlite", "curated_label")
        .expect_err("duplicate alias identity");
    assert_unique_violation(&duplicate);
    let aliases: i64 = store
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get(0)))
        .expect("count aliases");
    assert_eq!(aliases, 1);

    // Same alias text under another kind, or on another node, is a new row.
    insert_alias(&store, seed.node_a, "sqlite", "display").expect("same alias, other kind");
    insert_alias(&store, seed.node_b, "sqlite", "curated_label").expect("other node");
    let aliases: i64 = store
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get(0)))
        .expect("count aliases after allowed rows");
    assert_eq!(aliases, 3);
    store.close().expect("close");
}

/// Freshness-defaults rule (T1/D25): an inserted fact without explicit
/// lifecycle field gets capture-time defaults `lifecycle_state = 'candidate'`
/// and `derived_freshness = 'active'`; `expires_at` round-trips when given and
/// stays NULL otherwise; generated timestamps are RFC3339 UTC TEXT.
#[test]
fn fact_defaults_expires_at_and_freshness() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    let fact_with_expiry = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, object_node_id,
                                       fact_text, expires_at, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![seed.scope_id, seed.node_a, "knowledge_about", seed.node_b,
                        "SQLite is the storage engine of Mnemora-Quipu",
                        "2027-01-01T00:00:00.000Z", 1.0],
            )?;
            Ok(tx.query_row("SELECT last_insert_rowid()", [], |r| r.get::<_, i64>(0))?)
        })
        .expect("fact with expires_at");

    let (lifecycle, freshness, expires_at, superseded_by, created_at) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness, expires_at, superseded_by, created_at
                 FROM mq_facts WHERE id = ?1",
                params![fact_with_expiry],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
        })
        .expect("read fact row");
    assert_eq!(lifecycle, "candidate");
    assert_eq!(freshness, "active");
    assert_eq!(
        expires_at.as_deref(),
        Some("2027-01-01T00:00:00.000Z"),
        "declared expiry must round-trip"
    );
    assert_eq!(superseded_by, None);
    assert_rfc3339_utc_millis(&created_at);

    let fact_without_expiry = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, object_value,
                                       fact_text, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![seed.scope_id, seed.node_a, "versions", "0.36.x",
                        "rusqlite 0.36 is in use", 0.6],
            )?;
            Ok(tx.query_row("SELECT last_insert_rowid()", [], |r| r.get::<_, i64>(0))?)
        })
        .expect("fact without expires_at");
    let (freshness, expires_at) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT derived_freshness, expires_at FROM mq_facts WHERE id = ?1",
                params![fact_without_expiry],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
        })
        .expect("read second fact");
    assert_eq!(freshness, "active");
    assert_eq!(expires_at, None, "expires_at stays NULL when not declared");
    store.close().expect("close");
}

/// Startup-lock rule (self-healing): a `migrate.lock` left behind by a killed
/// migrator (dead pid, ancient timestamp) is broken instead of blocking the
/// store for the whole wait budget.
#[test]
fn stale_migrate_lock_is_broken() {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    // "999999 1": unparseable-as-live by construction — pid 999999 is not the
    // current process and the timestamp is ~1970, far past MIGRATE_LOCK_STALE.
    fs::write(dir.path().join("migrate.lock"), "999999 1\n").expect("seed stale lock");

    let started = Instant::now();
    let store = Store::open(&path).expect("open must break the stale migrate.lock");
    let elapsed = started.elapsed();
    assert!(store.schema_version().expect("schema version") > 0, "stale lock still migrates");
    store.close().expect("close");
    assert!(elapsed < Duration::from_secs(1), "stale lock broke after {elapsed:?}, not the timeout");
    assert!(
        !dir.path().join("migrate.lock").exists(),
        "broken stale lock released after the migration window"
    );
}

/// Startup-lock rule (self-healing): a lock owned by a LIVE process is not
/// broken — the opener waits for its budget and reports `MigrateLockTimeout`.
/// The budget is injected explicitly: this test never mutates the process-wide
/// environment, so parallel tests cannot pick up its shortened wait.
#[test]
fn live_lock_times_out() {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let lock = dir.path().join("migrate.lock");
    let owner = format!("{} {}\n", std::process::id(), unix_millis_now());
    fs::write(&lock, owner).expect("seed live lock");

    let result = Store::open_with_migrate_lock_timeout(&path, Duration::from_millis(150));

    match result.expect_err("a live migrate.lock must time out") {
        StoreError::MigrateLockTimeout { path: reported, timeout } => {
            assert_eq!(reported, lock, "the timeout names the migrate.lock path");
            assert_eq!(timeout, Duration::from_millis(150), "the injected budget is honoured");
        }
        other => panic!("expected MigrateLockTimeout, got: {other:?}"),
    }
    assert!(lock.exists(), "a live lock must never be deleted");
}

/// Shared millis clock for the lock-owner tests (matches the on-disk format).
fn unix_millis_now() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock after epoch").as_millis()
}

/// Startup-lock rule (self-healing): the owner line round-trips `<pid> <millis>`
/// and a lock recording the current process with a fresh timestamp is LIVE;
/// unparseable content is stale. Helper level — no waiting involved.
#[test]
fn lock_owner_is_recorded_and_parsed() {
    let dir = tempdir().expect("system temp dir");
    let lock = dir.path().join("migrate.lock");

    let line = engine::store::lock_owner_line(4242, 1_700_000_000_123);
    assert_eq!(line, "4242 1700000000123\n", "on-disk shape is `<pid> <unix_millis>`");
    assert_eq!(
        engine::store::parse_lock_owner(&line),
        Some((4242, 1_700_000_000_123)),
        "owner line round-trips"
    );
    assert_eq!(engine::store::parse_lock_owner("4242"), None, "a lone pid is unparseable");
    assert_eq!(engine::store::parse_lock_owner("pid millis"), None, "no numbers, no owner");

    let live = engine::store::lock_owner_line(std::process::id(), unix_millis_now());
    fs::write(&lock, live).expect("write live lock");
    assert!(
        !engine::store::migrate_lock_is_stale(&lock),
        "current pid + fresh timestamp must be treated as LIVE"
    );

    fs::write(&lock, "garbage\n").expect("write unparseable lock");
    assert!(
        engine::store::migrate_lock_is_stale(&lock),
        "unparseable content must be treated as stale"
    );
}

/// Startup-lock hygiene rule: after a successful open the `migrate.lock` file
/// is gone from the data directory (removal happens on lock release).
#[test]
fn migrate_lock_file_removed_after_open() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    store.close().expect("close");
    assert!(
        !path.parent().unwrap().join("migrate.lock").exists(),
        "migrate.lock removed after the migration window"
    );
}
