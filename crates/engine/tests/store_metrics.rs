//! Metric-event store tests (migration 009; T12 hardening).
//!
//! Each test names the contract rule it covers; scratch state lives in the
//! system temp dir, never in the worktree. The aggregate statistics, the
//! `since` window and the writer-enforced retention cap are all asserted
//! through the public `Store` API, plus one schema check of the table/index
//! shape migration 009 promised.

use std::path::PathBuf;

use tempfile::{TempDir, tempdir};

use engine::store::{METRIC_RETENTION_PER_SERIES, Store};

const SCOPE: &str = "quipu-fixture@0123abcd";
const OTHER_SCOPE: &str = "other-fixture@89abcdef";

/// Fresh temp data dir + db path for one test.
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// Rows actually stored for one `(scope, name)` series — the retention rule is
/// about stored rows, not about what the summary happens to return.
fn stored_rows(store: &Store, scope: &str, name: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_metric_events WHERE scope_id = ?1 AND name = ?2",
                rusqlite::params![scope, name],
                |row| row.get(0),
            )
        })
        .expect("count metric rows")
}

/// A timestamp far enough in the future that no freshly recorded event falls
/// inside the window (used to prove `since` is actually applied).
fn future_stamp(store: &Store) -> String {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','+1 day')",
                [],
                |row| row.get(0),
            )
        })
        .expect("future timestamp")
}

/// (1) Aggregates are computed in Rust from the stored rows: count, sum, avg,
/// min, max and the two nearest-rank percentiles, scoped per `(scope, name)`.
#[test]
fn metric_summary_aggregates_one_series() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");

    for value in [10.0, 20.0, 30.0, 40.0, 50.0] {
        store
            .record_metric(SCOPE, "sync.duration_ms", value)
            .expect("record a metric");
    }
    // A different series and a different scope must not leak into the summary.
    store
        .record_metric(SCOPE, "sync.files", 999.0)
        .expect("record a sibling series");
    store
        .record_metric(OTHER_SCOPE, "sync.duration_ms", 777.0)
        .expect("record a sibling scope");

    let summary = store
        .metric_summary(SCOPE, "sync.duration_ms", "2000-01-01T00:00:00.000Z")
        .expect("summary");
    assert_eq!(summary.count, 5, "five observations: {summary:?}");
    assert_eq!(summary.sum, 150.0, "{summary:?}");
    assert_eq!(summary.avg, 30.0, "{summary:?}");
    assert_eq!(summary.min, 10.0, "{summary:?}");
    assert_eq!(summary.max, 50.0, "{summary:?}");
    // Sorted [10,20,30,40,50]: nearest rank ceil(0.50*5)=3 -> 30, ceil(0.95*5)=5 -> 50.
    assert_eq!(summary.p50, 30.0, "{summary:?}");
    assert_eq!(summary.p95, 50.0, "{summary:?}");

    let sibling = store
        .metric_summary(SCOPE, "sync.files", "2000-01-01T00:00:00.000Z")
        .expect("sibling summary");
    assert_eq!(sibling.count, 1, "one observation: {sibling:?}");
    assert_eq!(sibling.avg, 999.0, "{sibling:?}");

    let other = store
        .metric_summary(OTHER_SCOPE, "sync.duration_ms", "2000-01-01T00:00:00.000Z")
        .expect("other scope summary");
    assert_eq!(other.count, 1, "scope isolation: {other:?}");
    assert_eq!(other.max, 777.0, "{other:?}");

    let unknown = store
        .metric_summary(SCOPE, "never.recorded", "2000-01-01T00:00:00.000Z")
        .expect("unknown series summary");
    assert_eq!(unknown.count, 0, "empty window: {unknown:?}");
    assert_eq!(unknown.avg, 0.0, "{unknown:?}");
    assert_eq!(unknown.p95, 0.0, "{unknown:?}");

    // Series discovery is bounded and ordered by activity.
    let names = store
        .metric_names(SCOPE, "2000-01-01T00:00:00.000Z", 40)
        .expect("series names");
    assert_eq!(names, vec!["sync.duration_ms", "sync.files"], "{names:?}");
    let capped = store
        .metric_names(SCOPE, "2000-01-01T00:00:00.000Z", 1)
        .expect("capped series names");
    assert_eq!(capped, vec!["sync.duration_ms"], "cap respected: {capped:?}");
}

/// (2) `since` is a real window boundary: an event older than `since` is
/// excluded and a window that starts after every event reports zero.
#[test]
fn metric_summary_respects_the_since_window() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    store
        .record_metric(SCOPE, "search.duration_ms", 5.0)
        .expect("record a metric");

    let inside = store
        .metric_summary(SCOPE, "search.duration_ms", "2000-01-01T00:00:00.000Z")
        .expect("wide window");
    assert_eq!(inside.count, 1, "a wide window includes the event: {inside:?}");

    let future = future_stamp(&store);
    let outside = store
        .metric_summary(SCOPE, "search.duration_ms", &future)
        .expect("future window");
    assert_eq!(outside.count, 0, "a future since excludes the event: {outside:?}");
    assert_eq!(outside.sum, 0.0, "{outside:?}");

    let names = store.metric_names(SCOPE, &future, 40).expect("names");
    assert!(names.is_empty(), "no series inside the future window: {names:?}");
    // The stored row is untouched by reading an empty window.
    assert_eq!(stored_rows(&store, SCOPE, "search.duration_ms"), 1);
}

/// (3) Retention is enforced by the writer: the newest
/// `METRIC_RETENTION_PER_SERIES` rows per `(scope, name)` survive and the
/// oldest are trimmed, while sibling series keep their own rows.
#[test]
fn metric_retention_keeps_the_newest_rows_per_series() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    store
        .record_metric(SCOPE, "search.rows", 7.0)
        .expect("record the sibling series first");

    let total = METRIC_RETENTION_PER_SERIES + 1;
    for value in 1..=total {
        store
            .record_metric(SCOPE, "request./health.duration_ms", value as f64)
            .expect("record a metric");
    }

    assert_eq!(
        stored_rows(&store, SCOPE, "request./health.duration_ms"),
        METRIC_RETENTION_PER_SERIES,
        "the series is capped at the documented retention"
    );
    assert_eq!(
        stored_rows(&store, SCOPE, "search.rows"),
        1,
        "retention is per series, not global"
    );

    // The surviving window is the NEWEST 5000 values: 2..=5001.
    let summary = store
        .metric_summary(SCOPE, "request./health.duration_ms", "2000-01-01T00:00:00.000Z")
        .expect("summary");
    assert_eq!(summary.count, METRIC_RETENTION_PER_SERIES, "{summary:?}");
    assert_eq!(summary.min, 2.0, "the oldest value was trimmed: {summary:?}");
    assert_eq!(summary.max, total as f64, "{summary:?}");
}

/// (4) Migration 009 stores what the contract promises: the event table with
/// the five columns and the `(scope_id, name, recorded_at)` index, applied as
/// version 9 on top of 001-008 (the store's latest is 013).
#[test]
fn migration_009_creates_the_metric_table_and_series_index() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    assert_eq!(store.schema_version().expect("schema version"), 21);
    assert_eq!(store.latest_schema_version(), 21);

    let (columns, index, recorded) = store
        .with_connection(|conn| {
            let columns: Vec<String> = {
                let mut statement = conn.prepare("SELECT name FROM pragma_table_info('mq_metric_events')")?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let index: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_mq_metric_events_series'",
                [],
                |row| row.get(0),
            )?;
            let recorded: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mq_schema_migrations
                 WHERE version = 9 AND name = '009_metrics'",
                [],
                |row| row.get(0),
            )?;
            Ok((columns, index, recorded))
        })
        .expect("inspect the metric schema");

    assert_eq!(
        columns,
        vec!["id", "scope_id", "name", "value", "recorded_at"],
        "mq_metric_events columns"
    );
    assert_eq!(index, 1, "the series index exists");
    assert_eq!(recorded, 1, "version 9 is recorded once");
}

/// (7) Round v1.7.0, T3 [S4]: a NAMED series family is discovered by shape, not
/// by activity — the read the per-endpoint telemetry needs. `metric_names`
/// answers "the busiest 40 series", so a quiet endpoint's family would be
/// crowded out by unrelated traffic; `metric_names_matching` returns exactly the
/// family the caller names, in name order, whichever series is busiest.
#[test]
fn metric_names_matching_finds_a_quiet_named_family() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");

    // Ten noisy series that are NOT the family the caller wants…
    for index in 0..10 {
        for _ in 0..5 {
            store
                .record_metric(SCOPE, &format!("sync.phase.{index}.duration_ms"), 1.0)
                .expect("record a noisy series");
        }
    }
    // …and one quiet endpoint of the family, observed once.
    store
        .record_metric(SCOPE, "request./trace.duration_ms", 7.0)
        .expect("record the quiet series");
    store
        .record_metric(SCOPE, "request./search.duration_ms", 3.0)
        .expect("record a second member");
    // A name that only looks like the family (no `.duration_ms` suffix).
    store
        .record_metric(SCOPE, "request./status.ms", 1.0)
        .expect("record an out-of-family name");
    // Another scope's identical series must never leak in.
    store
        .record_metric(OTHER_SCOPE, "request./trace.duration_ms", 9.0)
        .expect("record in the other scope");

    let now = store
        .with_connection(|conn| {
            conn.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour')", [], |row| {
                row.get::<_, String>(0)
            })
        })
        .expect("window start");

    assert_eq!(
        store.metric_names(SCOPE, &now, 3).expect("busiest series"),
        vec![
            "sync.phase.0.duration_ms".to_owned(),
            "sync.phase.1.duration_ms".to_owned(),
            "sync.phase.2.duration_ms".to_owned(),
        ],
        "the activity-ordered read cannot see the quiet family (the reason this rule exists)"
    );
    assert_eq!(
        store
            .metric_names_matching(SCOPE, &now, "request.", ".duration_ms", 64)
            .expect("named family"),
        vec![
            "request./search.duration_ms".to_owned(),
            "request./trace.duration_ms".to_owned(),
        ],
        "only the named family, in name order, this scope only"
    );
    assert_eq!(
        store
            .metric_summary(SCOPE, "request./trace.duration_ms", &now)
            .expect("summary")
            .count,
        1,
        "the quiet series holds its own observation"
    );
}
