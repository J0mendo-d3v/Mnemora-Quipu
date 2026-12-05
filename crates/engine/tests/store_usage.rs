//! Usage-counter store tests (migration 011, plus the free-form kind table of
//! migration 015; task C1 [S1], round v1.5.0 T1 [S1,S3]).
//!
//! Each test names the rule it covers; scratch state lives in the system temp
//! dir, never in the worktree. Everything is asserted through the public API
//! (`Store::record_usage`, the connection-level `usage_totals` and
//! `usage_by_kind`), plus the one schema check of the frozen kind vocabulary
//! migration 011 closed (015 adds no row to it: a kind outside that list lives
//! in its own table, so 011's rows are never rewritten).

use std::path::PathBuf;

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;
use engine::store::usage::{UsageKind, UsageTotals, usage_by_kind, usage_totals};

const SCOPE: &str = "quipu-fixture@0123abcd";
const OTHER_SCOPE: &str = "other-fixture@89abcdef";

/// The frozen vocabulary of migration 011 (S1): one kind per reading tool's read
/// side plus `/decisions`. It is frozen *data*, not the whole shipped
/// vocabulary: `/entity` (migration 015) accrues in the free-form table this
/// list cannot hold, so the CHECK-list pin below still covers exactly these
/// seven.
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

/// `(calls, bytes_served)` of one `(scope, kind)` in the free-form kind table of
/// migration 015 (where a kind outside 011's frozen list accrues).
fn stored_free_row(store: &Store, scope: &str, kind: &str) -> Option<(i64, i64)> {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT u.calls, u.bytes_served FROM mq_usage_free u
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
        .expect("read the free-form usage row")
}

/// Counter rows the free-form kind table holds for one scope.
fn free_usage_rows(store: &Store, scope: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_usage_free u
                   JOIN mq_scopes s ON s.id = u.scope_id
                  WHERE s.scope_id = ?1",
                params![scope],
                |row| row.get(0),
            )
        })
        .expect("count the free-form usage rows")
}

/// The per-kind totals of one scope through the public read helper.
fn kinds(store: &Store, scope: &str) -> Vec<(String, UsageTotals)> {
    store
        .with_connection(|conn| usage_by_kind(conn, scope))
        .expect("read the usage totals by kind")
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

/// (5) S1/S3 of round v1.5.0 (migration 015): a read kind migration 011's CHECK
/// list does not hold accrues in the free-form kind table — one upserted row per
/// `(scope, kind)` like the frozen ones — and the scope totals sum both tables,
/// so the partnership read is measured without rewriting a single 011 row.
#[test]
fn an_entity_partners_read_accrues_in_the_free_form_kind_table() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    ensure(&store, SCOPE);

    assert_eq!(
        UsageKind::EntityPartners.as_str(),
        "/entity",
        "the kind literal is the daemon's endpoint identity for /entity/<id>/partners"
    );
    store
        .record_usage(SCOPE, UsageKind::EntityPartners, 210)
        .expect("record a partnerships read");
    store
        .record_usage(SCOPE, UsageKind::EntityPartners, 90)
        .expect("record a second partnerships read");
    store
        .record_usage(SCOPE, UsageKind::Search, 40)
        .expect("record a frozen kind");

    assert_eq!(
        stored_free_row(&store, SCOPE, "/entity"),
        Some((2, 300)),
        "the partnerships reads accumulate in ONE upserted row of the free table"
    );
    assert_eq!(
        free_usage_rows(&store, SCOPE),
        1,
        "one row per (scope, kind) in the free table too"
    );
    assert_eq!(
        stored_row(&store, SCOPE, "/search"),
        Some((1, 40)),
        "a frozen kind keeps accruing in migration 011's table"
    );
    assert_eq!(
        usage_rows(&store, SCOPE),
        1,
        "011's table never learns the new kind: no rebuild, no rewritten row"
    );
    assert_eq!(
        stored_row(&store, SCOPE, "/entity"),
        None,
        "the free-form kind is not filed in the frozen table"
    );
    assert_eq!(
        totals(&store, SCOPE),
        UsageTotals {
            calls: 3,
            bytes_served: 340
        },
        "the scope totals are the sum of both counter tables"
    );
    store.close().expect("close");
}

/// (6) S3 of round v1.5.0: the per-kind listing `/status` and `/summary` carry
/// is the union of the two counter tables — one entry per kind, ordered by kind,
/// and another scope's counters never leak into it.
#[test]
fn usage_by_kind_lists_both_tables_once_per_kind() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    ensure(&store, SCOPE);
    ensure(&store, OTHER_SCOPE);

    store
        .record_usage(SCOPE, UsageKind::EntityPartners, 70)
        .expect("record a partnerships read");
    store
        .record_usage(SCOPE, UsageKind::Search, 30)
        .expect("record a search");
    store
        .record_usage(OTHER_SCOPE, UsageKind::EntityPartners, 9)
        .expect("record another scope's partnerships read");

    assert_eq!(
        kinds(&store, SCOPE),
        vec![
            (
                "/entity".to_owned(),
                UsageTotals {
                    calls: 1,
                    bytes_served: 70
                }
            ),
            (
                "/search".to_owned(),
                UsageTotals {
                    calls: 1,
                    bytes_served: 30
                }
            ),
        ],
        "both tables, one entry per kind, ordered by kind"
    );
    assert_eq!(
        kinds(&store, "quipu-unwritten@00112233"),
        vec![],
        "a scope with no served read reports no kinds (never a placeholder)"
    );
    store.close().expect("close");
}

/// (7) S1/D8 of round v1.5.0: kind freedom without a migration. The free table
/// accepts a kind this binary does not ship yet — the next reading surface needs
/// no schema change — while migration 011's table still refuses everything
/// outside its frozen list, which is the row set 015 deliberately left alone.
#[test]
fn the_free_table_needs_no_migration_for_a_new_kind() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    ensure(&store, SCOPE);

    let accepted = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO mq_usage_free (scope_id, kind, calls, bytes_served)
             SELECT id, '/future/read', 1, 12 FROM mq_scopes WHERE scope_id = ?1",
            params![SCOPE],
        )
    });
    assert!(
        accepted.is_ok(),
        "the free-form kind table has no vocabulary CHECK: {accepted:?}"
    );
    let rejected = store.with_connection(|conn| {
        conn.execute(
            "INSERT INTO mq_usage (scope_id, kind, calls, bytes_served)
             SELECT id, '/future/read', 1, 12 FROM mq_scopes WHERE scope_id = ?1",
            params![SCOPE],
        )
    });
    assert!(
        rejected.is_err(),
        "migration 011's CHECK list is untouched by 015: {rejected:?}"
    );
    assert_eq!(
        stored_free_row(&store, SCOPE, "/future/read"),
        Some((1, 12)),
        "the kind the binary does not ship is counted, not rejected"
    );
    store.close().expect("close");
}
