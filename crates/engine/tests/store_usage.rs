//! Usage-counter store tests (migration 011; task C1 [S1]).
//!
//! Each test names the rule it covers; scratch state lives in the system temp
//! dir, never in the worktree. Everything is asserted through the public API
//! (`Store::record_usage` and the connection-level `usage_totals`), plus one
//! schema check of the table's closed kind vocabulary.

use std::path::PathBuf;

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;
use engine::store::usage::{UsageKind, UsageTotals, usage_totals};

const SCOPE: &str = "quipu-fixture@0123abcd";
const OTHER_SCOPE: &str = "other-fixture@89abcdef";

/// The frozen vocabulary this unit ships (S1): one kind per reading tool's read
/// side plus `/decisions`.
const KINDS: [UsageKind; 7] = [
    UsageKind::Summary,
    UsageKind::Search,
    UsageKind::GraphQuery,
    UsageKind::Trace,
    UsageKind::Review,
    UsageKind::Status,
    UsageKind::Decisions,
];

/// Fresh temp data dir + db path for one test.
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// Create the scope row, the way a real write (or the `ensure_scope` on a
/// reading path) does.
fn ensure(store: &Store, scope: &str) {
    let scope: ScopeId = scope.parse().expect("canonical scope id");
    store
        .write(|tx| ensure_scope(tx, &scope))
        .expect("ensure the scope row");
}

/// Totals of one scope through the public read helper.
fn totals(store: &Store, scope: &str) -> UsageTotals {
    store
        .with_connection(|conn| usage_totals(conn, scope))
        .expect("read the usage totals")
}

/// `(calls, bytes_served)` stored for one `(scope, kind)`, or `None` when the
/// counter row does not exist.
fn stored_row(store: &Store, scope: &str, kind: &str) -> Option<(i64, i64)> {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT u.calls, u.bytes_served FROM mq_usage u
                   JOIN mq_scopes s ON s.id = u.scope_id
                  WHERE s.scope_id = ?1 AND u.kind = ?2",
                params![scope, kind],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map(Some)
            .or_else(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
        .expect("read the usage row")
}

/// Counter rows stored for one scope (the table must hold one per kind).
fn usage_rows(store: &Store, scope: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_usage u
                   JOIN mq_scopes s ON s.id = u.scope_id
                  WHERE s.scope_id = ?1",
                params![scope],
                |row| row.get(0),
            )
        })
        .expect("count the usage rows")
}

/// The DDL SQLite recorded for `mq_usage` (the CHECK list lives there).
fn usage_ddl(store: &Store) -> String {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'mq_usage'",
                [],
                |row| row.get(0),
            )
        })
        .expect("read the mq_usage DDL")
}

/// (1) One served read increments `calls` and adds the payload bytes for its
/// `(scope, kind)`; a second read accumulates instead of appending a row, and
/// neither another kind nor another scope leaks into the totals.
#[test]
fn record_usage_accumulates_calls_and_bytes_per_scope_and_kind() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    ensure(&store, SCOPE);
    ensure(&store, OTHER_SCOPE);

    store
        .record_usage(SCOPE, UsageKind::Search, 120)
        .expect("record the first served read");
    store
        .record_usage(SCOPE, UsageKind::Search, 80)
        .expect("record the second served read");
    store
        .record_usage(SCOPE, UsageKind::Summary, 40)
        .expect("record a sibling kind");
    store
        .record_usage(OTHER_SCOPE, UsageKind::Search, 7)
        .expect("record another scope");

    assert_eq!(
        stored_row(&store, SCOPE, "/search"),
        Some((2, 200)),
        "two served reads, 200 bytes together, in ONE upserted row"
    );
    assert_eq!(stored_row(&store, SCOPE, "/summary"), Some((1, 40)));
    assert_eq!(
        usage_rows(&store, SCOPE),
        2,
        "one row per (scope, kind): the append increments, never appends"
    );
    assert_eq!(
        totals(&store, SCOPE),
        UsageTotals { calls: 3, bytes_served: 240 },
        "the scope totals sum every kind it served"
    );
    assert_eq!(
        totals(&store, OTHER_SCOPE),
        UsageTotals { calls: 1, bytes_served: 7 },
        "another scope keeps its own counters"
    );
    store.close().expect("close");
}

/// (2) Accounting is not a graph write: recording a read of a scope nothing was
/// captured in stores nothing, creates no `mq_scopes` row, and reports zero
/// totals instead of an error.
#[test]
fn an_unwritten_scope_accrues_nothing_and_is_not_created() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");

    store
        .record_usage(SCOPE, UsageKind::Trace, 900)
        .expect("accounting a read of an unwritten scope is not an error");

    let scopes: i64 = store
        .with_connection(|conn| conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |row| row.get(0)))
        .expect("count scope rows");
    assert_eq!(scopes, 0, "accounting creates no scope row");
    assert_eq!(usage_rows(&store, SCOPE), 0, "nothing is attributed to a scope row that does not exist");
    assert_eq!(
        totals(&store, SCOPE),
        UsageTotals::default(),
        "a scope with no served reads answers zeros, never an error"
    );
    store.close().expect("close");
}

/// (3) The kind vocabulary is closed: every shipped literal is one the schema
/// accepts, the seven kinds are the whole CHECK list, and a free-form kind is
/// rejected by the store instead of inflating the table.
#[test]
fn the_kind_vocabulary_is_closed_and_matches_the_schema() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    ensure(&store, SCOPE);

    for kind in KINDS {
        store
            .record_usage(SCOPE, kind, 1)
            .expect("every shipped kind is accepted by the schema");
    }
    assert_eq!(totals(&store, SCOPE).calls, KINDS.len() as i64);

    let ddl = usage_ddl(&store);
    for kind in KINDS {
        assert!(
            ddl.contains(&format!("'{}'", kind.as_str())),
            "{} is missing from the mq_usage CHECK list: {ddl}",
            kind.as_str()
        );
    }

    let rejected = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO mq_usage (scope_id, kind, calls, bytes_served)
             SELECT id, 'tokens_saved', 1, 1 FROM mq_scopes WHERE scope_id = ?1",
            params![SCOPE],
        )
    });
    assert!(
        rejected.is_err(),
        "the vocabulary is a closed CHECK list, so 'tokens_saved' cannot be counted: {rejected:?}"
    );
    assert_eq!(
        totals(&store, SCOPE).calls,
        KINDS.len() as i64,
        "the rejected row accrued nothing"
    );
    store.close().expect("close");
}

/// (4) Counters are persisted, not in-process: the totals a reopened store
/// reports are the ones the previous handle accrued (S1 "persisted per scope").
#[test]
fn usage_totals_survive_reopen() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    ensure(&store, SCOPE);
    store
        .record_usage(SCOPE, UsageKind::GraphQuery, 512)
        .expect("record a served read");
    store
        .record_usage(SCOPE, UsageKind::Review, 128)
        .expect("record another served read");
    store.close().expect("close");

    let reopened = Store::open(&path).expect("reopen");
    assert_eq!(
        totals(&reopened, SCOPE),
        UsageTotals { calls: 2, bytes_served: 640 },
        "counters outlive the process that accrued them"
    );
    reopened.close().expect("close");
}
