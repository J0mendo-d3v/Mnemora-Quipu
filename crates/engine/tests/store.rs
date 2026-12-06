//! Integration tests for the T1 core store (task T1 [S14,S1]).
//! Each test names the contract rule it covers; contracts: docs/plan.md §2/§3/§4
//! (= D18), odd/tasks/plan-v1.md T1, Engram RE doc §2.2 (DSN), D25 freshness
//! defaults (candidate/active at capture).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, mpsc};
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

/// Startup lock path: a single source of naming truth, the store owns it.
fn lock_path(db: &Path) -> PathBuf {
    engine::store::migrate_lock_path(db)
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

/// Read-channel rule (R2-001, R3-WITH-CONN-WRITE): `read` pins the shared
/// connection read-only, so a write attempted inside its closure fails with
/// SQLITE_READONLY, stores nothing, and leaves the store's write channel usable.
#[test]
fn read_rejects_writes() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    let rejected = store
        .read(|conn| {
            conn.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![seed.scope_id, seed.node_a, "forbidden", "curated_label"],
            )
        })
        .expect_err("a write inside read must be rejected");
    match &rejected {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi, msg)) => {
            assert_eq!(
                ffi.code,
                rusqlite::ErrorCode::ReadOnly,
                "expected a read-only database error, got: {msg:?}"
            );
        }
        other => panic!("expected SQLITE_READONLY from a write inside read, got: {other:?}"),
    }

    let aliases: i64 = store
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get(0)))
        .expect("count aliases");
    assert_eq!(aliases, 0, "the rejected write stored nothing");

    // The BEGIN IMMEDIATE channel is untouched by the reject.
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![seed.scope_id, seed.node_a, "sqlite", "curated_label"],
            )?;
            Ok(())
        })
        .expect("write after a rejected read must succeed");
    store.close().expect("close");
}

/// Read-channel rule (R2-001): a read closure that returns an error still
/// restores the connection to read-write, so later writes on the shared handle
/// keep working.
#[test]
fn read_restores_after_error() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    let failed = store
        .read(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_missing_table", [], |r| r.get::<_, i64>(0))
        })
        .expect_err("the read closure error must surface");
    match &failed {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(_, Some(msg))) => {
            assert!(msg.contains("no such table"), "unexpected sqlite error: {msg}");
        }
        other => panic!("expected a 'no such table' sqlite error, got: {other:?}"),
    }

    // If `read` left query_only raised, this write would fail with SQLITE_READONLY.
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![seed.scope_id, seed.node_a, "sqlite", "curated_label"],
            )?;
            Ok(())
        })
        .expect("write after a failed read must succeed");
    let aliases: i64 = store
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get(0)))
        .expect("read after a failed read");
    assert_eq!(aliases, 1);
    store.close().expect("close");
}

/// Bound for the re-entrancy tests below. Deliberately generous (a working
/// fail-fast returns in microseconds): its job is to end the test with a
/// failure message instead of hanging the whole suite.
const REENTRANT_BOUND: Duration = Duration::from_secs(10);

/// Run one store access on a worker thread and fail the test — instead of
/// hanging the suite — when it does not return within [`REENTRANT_BOUND`].
fn access_within_bound<T: Send + 'static>(
    store: Arc<Store>,
    access: impl FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, StoreError> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(access(&store));
    });
    match receiver.recv_timeout(REENTRANT_BOUND) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "a re-entrant store access must fail fast, not wait {REENTRANT_BOUND:?} on the connection"
        ),
        // The access panicked (an assertion inside it or a poisoned mutex);
        // its own message is already on stderr.
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            panic!("the store-access worker thread panicked; see its message above")
        }
    }
}

/// Re-entrancy rule (JD-B-003): an access started from inside another access on
/// the same thread returns `StoreError::ReentrantAccess` immediately, and the
/// outer access still commits. Failing fast beats waiting: the connection mutex
/// is not reentrant, so waiting means waiting on a lock this very thread holds —
/// no timeout, no error, no log line, just a caller (in the daemon, a request
/// thread) blocked forever with nothing to diagnose. A structured error keeps
/// the thread and names the mistake.
#[test]
fn read_inside_write_fails_fast() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);
    let store = Arc::new(store);
    let nested = Arc::clone(&store);

    let (nested_result, aliases) = access_within_bound(Arc::clone(&store), move |store| {
        let nested_result = store.write(|tx| {
            tx.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![seed.scope_id, seed.node_a, "nested", "curated_label"],
            )?;
            // Returned as data, not `?`: the nested outcome is the assertion
            // below, and the outer transaction must still commit.
            Ok(nested.read(|conn| {
                conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get::<_, i64>(0))
            }))
        })?;
        // A second access on the same thread: the rejected nested read marked
        // the thread "inside" only for the lifetime of the outer access.
        let aliases = store.read(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get::<_, i64>(0))
        })?;
        Ok((nested_result, aliases))
    })
    .expect("the outer write commits and the thread can access the store again");

    match nested_result {
        Err(StoreError::ReentrantAccess) => {}
        Ok(_) => panic!("a read started inside a write acquired the shared connection"),
        Err(other) => panic!("expected StoreError::ReentrantAccess, got: {other:?}"),
    }
    assert_eq!(aliases, 1, "the outer write committed exactly one alias");
}

/// Re-entrancy rule (JD-B-003): the same fail-fast holds for a read started
/// inside another read — the shared connection object does not care which
/// channel holds it, only that one closure is already running on this thread.
#[test]
fn nested_read_fails_fast() {
    let (_dir, path) = temp_db();
    let store = Arc::new(Store::open(&path).expect("open"));
    let nested = Arc::clone(&store);

    let (outer, nested_result, again) = access_within_bound(Arc::clone(&store), move |store| {
        let (outer, nested_result) = store.read(|conn| {
            let scopes: i64 = conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get(0))?;
            Ok((
                scopes,
                nested.read(|conn| {
                    conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get::<_, i64>(0))
                }),
            ))
        })?;
        // Sequential access on the same thread after the rejected nested read.
        let again: i64 = store
            .read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get(0)))?;
        Ok((outer, nested_result, again))
    })
    .expect("the outer read succeeds and the thread can read the store again");

    assert_eq!(outer, 0, "the outer read ran to completion");
    match nested_result {
        Err(StoreError::ReentrantAccess) => {}
        Ok(_) => panic!("a nested read acquired the shared connection"),
        Err(other) => panic!("expected StoreError::ReentrantAccess, got: {other:?}"),
    }
    assert_eq!(again, 0, "a later access on the same thread is not blocked");
}

/// Re-entrancy rule (JD-B-003): `schema_version` takes the same connection
/// mutex, so a version probe started inside a `write` closure on this thread must
/// report `ReentrantAccess` immediately instead of blocking forever on a lock the
/// same thread already holds; the outer write still commits.
#[test]
fn schema_version_inside_access_fails_fast() {
    let (_dir, path) = temp_db();
    let store = Arc::new(Store::open(&path).expect("open"));
    let nested = Arc::clone(&store);

    let (nested_result, again) = access_within_bound(Arc::clone(&store), move |store| {
        // Returned as data, not `?`: the nested outcome is the assertion below,
        // and the outer write must still commit.
        let nested_result = store.write(|tx| {
            tx.execute(
                "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy)
                 VALUES (?1, ?2, ?3)",
                params!["user-a", "private", "local"],
            )?;
            Ok(nested.schema_version())
        })?;
        // A second access on the same thread after the rejected probe.
        let again = store.schema_version()?;
        Ok((nested_result, again))
    })
    .expect("the outer write commits and the version probe works again afterwards");

    match nested_result {
        Err(StoreError::ReentrantAccess) => {}
        Ok(version) => panic!("schema_version inside a write returned {version}, not a fail-fast"),
        Err(other) => panic!("expected StoreError::ReentrantAccess, got: {other:?}"),
    }
    assert_eq!(again, 21, "a version probe outside any access still works");
}

/// Re-entrancy rule (JD-B-003): the raw accessor and its `with_connection` alias
/// take the same connection mutex, so calling either from inside a `write`
/// closure on this thread returns `ReentrantAccess` promptly — the escape hatch
/// is still an access, not a way around the guard.
#[test]
fn raw_connection_inside_access_fails_fast() {
    let (_dir, path) = temp_db();
    let store = Arc::new(Store::open(&path).expect("open"));
    let nested_raw = Arc::clone(&store);
    let nested_alias = Arc::clone(&store);

    let (raw_result, alias_result, again) =
        access_within_bound(Arc::clone(&store), move |store| {
            let (raw_result, alias_result) = store.write(|tx| {
                tx.execute(
                    "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy)
                     VALUES (?1, ?2, ?3)",
                    params!["user-a", "private", "local"],
                )?;
                let raw_result = nested_raw.with_raw_connection(|conn| {
                    conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                });
                let alias_result = nested_alias.with_connection(|conn| {
                    conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                });
                Ok((raw_result, alias_result))
            })?;
            let again = store.with_raw_connection(|conn| {
                conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get::<_, i64>(0))
            })?;
            Ok((raw_result, alias_result, again))
        })
        .expect("the outer write commits and the raw accessor works again afterwards");

    match raw_result {
        Err(StoreError::ReentrantAccess) => {}
        Ok(value) => panic!("with_raw_connection inside a write returned {value}, not a fail-fast"),
        Err(other) => panic!("expected StoreError::ReentrantAccess, got: {other:?}"),
    }
    match alias_result {
        Err(StoreError::ReentrantAccess) => {}
        Ok(value) => panic!("with_connection inside a write returned {value}, not a fail-fast"),
        Err(other) => panic!("expected StoreError::ReentrantAccess, got: {other:?}"),
    }
    assert_eq!(again, 1, "the outer write committed exactly one scope");
}

/// Re-entrancy rule (JD-B-003), panic exit path: a closure that panics must not
/// leave the thread permanently marked "inside". Unwinding drops the depth
/// guard, so the next access on that thread reaches the connection and reports
/// the poisoned mutex (`Poisoned`) — not a misleading `ReentrantAccess` forever.
#[test]
fn panicking_access_releases_thread_depth() {
    let (_dir, path) = temp_db();
    let store = Arc::new(Store::open(&path).expect("open"));

    let outcome = access_within_bound(Arc::clone(&store), move |store| {
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            store.write(|_tx| -> rusqlite::Result<()> { panic!("closure panics inside a write") })
        }));
        assert!(panicked.is_err(), "the closure panic propagates out of write");
        store.read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get::<_, i64>(0)))
    });

    match outcome {
        Err(StoreError::Poisoned) => {}
        Err(other) => panic!("expected StoreError::Poisoned, got: {other:?}"),
        Ok(_) => panic!("a connection poisoned by a panicking closure must not be served"),
    }
}

/// PRESERVE: the raw accessor stays a raw escape hatch — `with_connection` is
/// the name every existing fixture and daemon handler calls, and it must keep
/// allowing the writes/migrations those callers already do.
#[test]
fn raw_connection_escape_hatch_is_not_read_only() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let seed = seed_scope_with_nodes(&store);

    store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, ?3, ?4)",
                params![seed.scope_id, seed.node_b, "duckdb", "curated_label"],
            )
        })
        .expect("the raw escape hatch still writes");
    let aliases: i64 = store
        .read(|conn| conn.query_row("SELECT COUNT(*) FROM mq_aliases", [], |r| r.get(0)))
        .expect("count aliases");
    assert_eq!(aliases, 1, "the escape-hatch write committed");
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
    assert_eq!(first.schema_version().expect("schema version"), 21);
    first.close().expect("close");

    // Second open finds the database already current: nothing to migrate, so
    // the store must configure the connection on the fast path instead.
    let reopened = Store::open(&path).expect("reopen migrated database");
    assert_eq!(reopened.schema_version().expect("schema version"), 21);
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
/// per migration. (T3/T4/T5/T7/T8/T10 added migrations 003-008, the T12
/// hardening unit added 009, the sync stat gate added 010 and the usage
/// counters added 011, the changelog provenance columns added 012 and the cold
/// archive tables added 013 and the co-occurrence table added 014, so "latest"
/// is 15 and the fifteen migrations are recorded once each — the idempotency
/// rule itself is unchanged: a second open must not add rows.)
#[test]
fn migrate_twice_is_idempotent_and_schema_version_stable() {
    let (_dir, path) = temp_db();

    let first = Store::open(&path).expect("first open");
    assert_eq!(first.schema_version().expect("schema version"), 21);
    let rows = first
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get::<_, i64>(0))
        })
        .expect("count applied migrations");
    assert_eq!(rows, 21, "migrations 001 through 021 applied exactly once each");
    first.close().expect("close");

    let second = Store::open(&path).expect("second open");
    assert_eq!(second.schema_version().expect("schema version"), 21);
    let rows = second
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get::<_, i64>(0))
        })
        .expect("count applied migrations");
    assert_eq!(rows, 21, "idempotent second migration run");
    second.close().expect("close");
}

/// Concurrency smoke rule (T1): two openers racing on one cold database both
/// end fully migrated — latest schema version, one migration row per migration —
/// and no `migrate.lock` file survives.
///
/// What this does NOT prove: that the startup lock was ever contended. Thread A
/// can complete open+migrate+close before thread B leaves `barrier.wait()`; B
/// then takes the fast path (already migrated, no lock at all). This test stays
/// green if the lock acquisition is deleted, so the lock being *honoured* is
/// proven by `open_waits_while_a_live_lock_is_held_then_proceeds` instead
/// (JD-A-004).
#[test]
fn concurrent_open_migrate_is_serialized_by_migrate_lock() {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let barrier = Arc::new(Barrier::new(2));

    let handles: Vec<_> = (0..2)
        .map(|_| {
            let p = path.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let store = Store::open(&p).expect("open under migrate.lock");
                let version = store.schema_version().expect("schema version");
                store.close().expect("close");
                version
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().expect("worker thread"), 21);
    }

    // Every contender observed the fully migrated schema; migration 001 ran
    // exactly once across both concurrent migrations.
    let store = Store::open(&path).expect("open after contention");
    let rows: i64 = store
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))
        })
        .expect("count applied migrations");
    assert_eq!(rows, 21);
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
    // T8 reader cursor, the three T10 FTS5 indexes with their four shadow
    // tables each (data/idx/docsize/config: a contentless FTS5 table has no
    // _content shadow table), the T12 metric-event table, the C1 usage
    // counters, the three cold-archive tables of migration 013, the 014
    // co-occurrence table, the 015 free-form usage-kind table, the 016
    // incident ledger, the 017 declared index registry, the 019 ref candidate
    // list and the 020 declared ontology.
    // Migrations 010/011/012/015/016/017/018 add no further ALTERed table (010
    // only adds a COLUMN to mq_files, the scan's stat gate; 019 and 020 rebuild
    // their CHECK-limited table and ADD the table counted above; 021 declares an
    // index row and adds one B-tree, never a table).
    assert_eq!(tables, 46, "schema provides the T1-T8 tables, the three T10 FTS5 indexes, the 009 metric table, the mq_usage + mq_usage_free counters, the 013 archive tables, the 014 co-occurrence table, the 016 incident ledger, the 017 index registry, the 019 ref candidate list and the 020 declared ontology");
    store.close().expect("close");

    assert!(
        !lock_path(&path).exists(),
        "migration lock cleaned up"
    );
}

/// Local-file-permission rule (R1-local-db-file-permissions, JD-A-001): the
/// store tightens only what it owns. A data directory the caller supplied
/// already-existing keeps its mode untouched (no chmod, no failure); the
/// database file itself — always the store's own — is still restricted to
/// `0o600` even when it pre-existed world-readable.
#[cfg(unix)]
#[test]
fn existing_data_dir_mode_is_untouched_and_db_file_restricted() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("system temp dir");
    // Start permissive so the assertion proves the store did NOT silently
    // narrow a directory it did not create (the JD-A-001 regression).
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("relax data dir");
    let path = dir.path().join("mnemora.db");
    fs::write(&path, b"").expect("pre-create a world-readable db file");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("relax db file");

    let store = Store::open(&path).expect("opening on an existing directory must not chmod it");
    let dir_mode = fs::metadata(dir.path()).expect("data dir metadata").permissions().mode() & 0o777;
    let db_mode = fs::metadata(&path).expect("db file metadata").permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o755, "a pre-existing data directory keeps its mode");
    assert_eq!(db_mode, 0o600, "the database file is owner-only");
    assert_eq!(store.schema_version().expect("schema version"), 21, "the store is still migrated");
    store.close().expect("close");
}

/// Local-file-permission rule (R1, JD-A-001): a data directory this open call
/// itself creates ends up `0o700` (owner-only), and its database file `0o600`.
#[cfg(unix)]
#[test]
fn created_data_dir_and_db_file_permissions_are_restricted() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("system temp dir");
    let data_dir = dir.path().join("created");
    let path = data_dir.join("mnemora.db");
    assert!(!data_dir.exists(), "the store must create this data directory");

    let store = Store::open(&path).expect("open");
    let dir_mode = fs::metadata(&data_dir).expect("created dir metadata").permissions().mode() & 0o777;
    let db_mode = fs::metadata(&path).expect("db file metadata").permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "a directory the store created is owner-only");
    assert_eq!(db_mode, 0o600, "the database file is owner-only");
    assert_eq!(store.schema_version().expect("schema version"), 21, "the store is still migrated");
    store.close().expect("close");
}

/// Local-file-permission rule (R1, JD-A-001): when the data directory is
/// genuinely unusable, the error names the failing operation and the path
/// instead of a bare `io: permission denied`.
#[cfg(unix)]
#[test]
fn unusable_data_dir_error_names_operation_and_path() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("system temp dir");
    // Unwritable parent: the store must create `missing` inside it and cannot.
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).expect("read-only parent");
    let data_dir = dir.path().join("missing");
    let path = data_dir.join("mnemora.db");

    let result = Store::open(&path);
    // Restore the mode first so tempdir cleanup works even on failure.
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("restore parent");

    let err = result.expect_err("a read-only parent must fail the open");
    let message = err.to_string();
    assert!(
        message.contains("create_dir_all") && message.contains("missing"),
        "error must name the operation and path, got: {message}"
    );
}

/// Startup-lock rule (R4-shared-lock-file-cross-db): the startup lock is keyed
/// by the database file name, so databases sharing one directory never contend
/// for a single fixed lock file.
#[test]
fn migrate_lock_is_keyed_by_database_file() {
    let dir = tempdir().expect("system temp dir");
    let a = dir.path().join("a.db");
    let b = dir.path().join("b.db");

    assert_eq!(
        lock_path(&a),
        dir.path().join(".a.db.migrate.lock"),
        "the lock name is hidden and derived from the database file name"
    );
    assert_ne!(
        lock_path(&a),
        lock_path(&b),
        "distinct databases never share one lock file"
    );

    // A LIVE lock on database A is read from A's own path...
    let live = engine::store::lock_owner_line(std::process::id(), unix_millis_now());
    fs::write(lock_path(&a), live).expect("seed live lock for db A");
    match Store::open_with_migrate_lock_timeout(&a, Duration::from_millis(150))
        .expect_err("a live lock for db A must block db A")
    {
        StoreError::MigrateLockTimeout { path: reported, .. } => {
            assert_eq!(
                reported,
                lock_path(&a),
                "the timeout names db A's own lock file"
            );
        }
        other => panic!("expected MigrateLockTimeout, got: {other:?}"),
    }

    // ...and it must never block a different database in that same directory:
    // B opens even though A's lock is held (the wait budget only bounds lock
    // contention, so an uncontended open is not time-boxed here).
    let store_b = Store::open_with_migrate_lock_timeout(&b, Duration::from_millis(500))
        .expect("db B must open while db A's lock is held");
    assert_eq!(store_b.schema_version().expect("schema version"), 21);
    store_b.close().expect("close");
    assert!(
        lock_path(&a).exists(),
        "opening db B must not touch db A's lock file"
    );
    assert!(
        !lock_path(&b).exists(),
        "db B released its own lock"
    );

    // Two fresh databases in one directory still open concurrently.
    fs::remove_file(lock_path(&a)).expect("release db A's seeded lock");
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = [dir.path().join("c.db"), dir.path().join("d.db")]
        .into_iter()
        .map(|db| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let store = Store::open_with_migrate_lock_timeout(&db, Duration::from_secs(2))
                    .expect("concurrent open of a distinct database");
                let version = store.schema_version().expect("schema version");
                store.close().expect("close");
                version
            })
        })
        .collect();
    for handle in handles {
        assert_eq!(handle.join().expect("worker thread"), 21);
    }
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
            tx.query_row("SELECT last_insert_rowid()", [], |r| r.get::<_, i64>(0))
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
            tx.query_row("SELECT last_insert_rowid()", [], |r| r.get::<_, i64>(0))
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
    fs::write(lock_path(&path), "999999 1\n").expect("seed stale lock");

    let started = Instant::now();
    let store = Store::open(&path).expect("open must break the stale migrate.lock");
    let elapsed = started.elapsed();
    assert!(store.schema_version().expect("schema version") > 0, "stale lock still migrates");
    store.close().expect("close");
    assert!(elapsed < Duration::from_secs(1), "stale lock broke after {elapsed:?}, not the timeout");
    assert!(
        !lock_path(&path).exists(),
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
    let lock = lock_path(&path);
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

/// Startup-lock rule (T1, JD-A-004): the open path really waits on the startup
/// lock. While a live lock is held — the lock file names this process with a
/// fresh timestamp, so the stale-lock breaker must leave it alone — the opener
/// reports `MigrateLockTimeout` and migrates nothing. Removing that lock file
/// (the holder releasing it) lets the very same path through: it migrates and
/// reports the latest schema version. Deleting the lock acquisition makes the
/// first half succeed immediately, so this test — unlike the barrier test —
/// fails when the lock is not honoured.
#[test]
fn open_waits_while_a_live_lock_is_held_then_proceeds() {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let lock = lock_path(&path);
    let owner = engine::store::lock_owner_line(std::process::id(), unix_millis_now());
    fs::write(&lock, owner).expect("seed live lock");

    let blocked = Store::open_with_migrate_lock_timeout(&path, Duration::from_millis(150));
    match blocked.expect_err("a live lock must block the open for its whole budget") {
        StoreError::MigrateLockTimeout { path: reported, timeout } => {
            assert_eq!(reported, lock, "the timeout names the migrate.lock path");
            assert_eq!(timeout, Duration::from_millis(150), "the injected budget bounds the wait");
        }
        other => panic!("expected MigrateLockTimeout while the lock is held, got: {other:?}"),
    }
    assert!(lock.exists(), "a live lock is never broken or deleted by a waiter");

    fs::remove_file(&lock).expect("release the live lock");
    let store = Store::open_with_migrate_lock_timeout(&path, Duration::from_millis(150))
        .expect("the same path opens once the holder released the lock");
    assert_eq!(store.schema_version().expect("schema version"), 21, "the open then migrates");
    store.close().expect("close");
    assert!(!lock.exists(), "the open released the startup lock it acquired");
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
    let lock = lock_path(&dir.path().join("mnemora.db"));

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
        !lock_path(&path).exists(),
        "the startup lock is removed after the migration window"
    );
}
