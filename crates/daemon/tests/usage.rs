//! Usage-metric acceptance tests (task C1 [S1]): deterministic counters of the
//! served reads, exposed through `/summary` + `/status`.
//!
//! Each test names the rule it covers. Every daemon runs from a temp data dir on
//! an ephemeral loopback port; the counters are read from the store the daemon
//! itself opens, exactly like `tests/acceptance.rs`.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Daemon, expect_ok, urlencode};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// The store the daemon itself opens (`<data>/mnemora.db`).
fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

/// `(calls, bytes_served)` stored for one canonical scope and endpoint kind.
fn stored_usage(daemon: &Daemon, scope: &str, kind: &str) -> Option<(i64, i64)> {
    store(daemon)
        .query_row(
            "SELECT u.calls, u.bytes_served FROM mq_usage u
               JOIN mq_scopes s ON s.id = u.scope_id
              WHERE s.scope_id = ?1 AND u.kind = ?2",
            params![scope, kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .expect("read the usage row")
}

/// Every counter row of one scope as `(kind, calls, bytes_served)`, by kind.
fn stored_kinds(daemon: &Daemon, scope: &str) -> Vec<(String, i64, i64)> {
    let conn = store(daemon);
    let mut statement = conn
        .prepare(
            "SELECT u.kind, u.calls, u.bytes_served FROM mq_usage u
               JOIN mq_scopes s ON s.id = u.scope_id
              WHERE s.scope_id = ?1 ORDER BY u.kind",
        )
        .expect("prepare the usage query");
    statement
        .query_map(params![scope], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("query the usage rows")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect the usage rows")
}

/// One served fact (a WRITE) whose object is a node, so the knowledge write
/// boundary derives a co-occurrence pair. Returns the subject node id.
fn capture_pair(daemon: &Daemon, scope: Option<&str>, subject: &str, predicate: &str, object: &str) -> i64 {
    let mut body = json!({
        "anchors": [{"node": subject, "predicate": predicate, "object": {"node": object}}],
    });
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    let captured = expect_ok(daemon.post("/capture", body));
    captured["subject_node_id"]
        .as_i64()
        .expect("capture answers the subject node id")
}

/// `(calls, bytes_served)` of one `(scope, kind)` in the free-form kind table of
/// migration 015, where a read kind migration 011's CHECK list does not hold
/// accrues.
fn stored_free_usage(daemon: &Daemon, scope: &str, kind: &str) -> Option<(i64, i64)> {
    store(daemon)
        .query_row(
            "SELECT u.calls, u.bytes_served FROM mq_usage_free u
               JOIN mq_scopes s ON s.id = u.scope_id
              WHERE s.scope_id = ?1 AND u.kind = ?2",
            params![scope, kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .expect("read the free-form usage row")
}

/// The canonical scope the daemon resolved for itself: the single `mq_scopes`
/// row its first write created.
fn daemon_scope(daemon: &Daemon) -> String {
    store(daemon)
        .query_row("SELECT scope_id FROM mq_scopes ORDER BY id LIMIT 1", [], |row| row.get(0))
        .expect("the daemon resolved a scope")
}

/// Bytes the daemon serves for `payload`: `Response::json` writes
/// `serde_json::to_vec` of the same value, so this measurement is exact.
fn payload_bytes(payload: &Value) -> i64 {
    serde_json::to_vec(payload).expect("serialize the payload").len() as i64
}

fn named_scope(project: &str) -> String {
    format!("{project}@0a1b2c3d")
}

/// Capture one fact (a WRITE: it must accrue nothing) and return its id.
fn capture_in(daemon: &Daemon, scope: Option<&str>, marker: &str) -> i64 {
    let mut body = json!({
        "what": format!("{marker} fact"),
        "why": "usage fixture",
        "where": "crates/daemon/tests/usage.rs",
        "anchors": [{"node": format!("{marker} Node"), "predicate": "states", "object": marker}],
        "evidence": [{"source_type": "file", "uri": "src/usage.rs", "locator": "L1", "excerpt": marker}],
    });
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    let captured = expect_ok(daemon.post("/capture", body));
    captured["fact_id"].as_i64().expect("capture answers a fact id")
}

/// (a) S1: a served read increments `calls` and adds the byte length of the
/// payload the caller received. The bytes are measured on the returned payload
/// (the D28-P5 rule), so the stored number is exactly what the read cost.
#[test]
fn a_served_read_records_calls_and_the_measured_payload_bytes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    capture_in(&daemon, None, "UsageMarker");
    let scope = daemon_scope(&daemon);
    assert_eq!(
        stored_usage(&daemon, &scope, "/search"),
        None,
        "a write is not a served read"
    );

    let first = expect_ok(daemon.get("/search?q=UsageMarker"));
    let bytes = payload_bytes(&first);
    assert!(bytes > 0, "the payload has a size: {first}");
    assert_eq!(
        stored_usage(&daemon, &scope, "/search"),
        Some((1, bytes)),
        "one served read, measured on the returned payload: {first}"
    );

    let second = expect_ok(daemon.get("/search?q=UsageMarker"));
    assert_eq!(second, first, "the same query answers the same payload");
    assert_eq!(
        stored_usage(&daemon, &scope, "/search"),
        Some((2, 2 * bytes)),
        "calls and bytes both accumulate"
    );
}

/// (b) S1: every reading endpoint the twelve tools read through accrues under
/// its own endpoint kind, with its own payload bytes — while the observability
/// endpoints (`/health`, `/metrics`, `/scope`, `/doctor`) are not reading tools
/// and accrue nothing. The vocabulary is closed, so the row set is exact.
#[test]
fn every_reading_endpoint_records_its_own_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let fact = capture_in(&daemon, None, "KindMarker");
    let scope = daemon_scope(&daemon);
    let node: i64 = store(&daemon)
        .query_row(
            "SELECT n.id FROM mq_nodes n JOIN mq_scopes s ON s.id = n.scope_id
              WHERE s.scope_id = ?1 ORDER BY n.id LIMIT 1",
            params![&scope],
            |row| row.get(0),
        )
        .expect("the capture created a node");
    let named = urlencode(&scope);

    let mut served: Vec<(String, i64)> = Vec::new();
    let payload = expect_ok(daemon.get("/summary"));
    served.push(("/summary".to_owned(), payload_bytes(&payload)));
    let payload = expect_ok(daemon.get("/search?q=KindMarker"));
    served.push(("/search".to_owned(), payload_bytes(&payload)));
    let payload = expect_ok(daemon.get(&format!("/graph/query?node_id={node}")));
    served.push(("/graph/query".to_owned(), payload_bytes(&payload)));
    let payload = expect_ok(daemon.get(&format!("/trace/{fact}")));
    served.push(("/trace".to_owned(), payload_bytes(&payload)));
    let payload = expect_ok(daemon.post("/review", json!({})));
    served.push(("/review".to_owned(), payload_bytes(&payload)));
    let payload = expect_ok(daemon.get("/status"));
    served.push(("/status".to_owned(), payload_bytes(&payload)));
    let payload = expect_ok(daemon.get(&format!("/decisions?scope={named}")));
    served.push(("/decisions".to_owned(), payload_bytes(&payload)));

    // Observability, not reading tools: no counter of their own.
    expect_ok(daemon.get("/health"));
    expect_ok(daemon.get(&format!("/metrics?scope={named}")));
    expect_ok(daemon.get(&format!(
        "/scope?root={}",
        urlencode(&temp.path().to_string_lossy())
    )));
    expect_ok(daemon.get("/doctor"));

    served.sort();
    let expected: Vec<(String, i64, i64)> = served
        .into_iter()
        .map(|(kind, bytes)| (kind, 1, bytes))
        .collect();
    assert_eq!(
        stored_kinds(&daemon, &scope),
        expected,
        "one row per served reading endpoint, each with its own measured bytes"
    );
}

/// (c) S1 + S7/S14: `/summary` and `/status` report the usage of the scope the
/// request resolved — the caller-named one when named, the daemon's own when
/// unnamed — and the label states the rule in words (served reads, never a
/// "saved" estimate). The section reports the reads served BEFORE the answer
/// carrying it, because the payload is built first and counted after (that is
/// what keeps the bytes honest and the counter off the response path).
#[test]
fn summary_and_status_report_usage_for_the_resolved_scope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let named = named_scope("usage");
    let elsewhere = named_scope("usage-elsewhere");
    capture_in(&daemon, Some(&named), "NamedMarker");

    let search = expect_ok(daemon.get(&format!(
        "/search?q=NamedMarker&scope={}",
        urlencode(&named)
    )));
    let search_bytes = payload_bytes(&search);

    let summary = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&named))));
    let summary_bytes = payload_bytes(&summary);
    assert_eq!(summary["scope"], json!(named), "{summary}");
    let keys: BTreeSet<&str> = summary["usage"]
        .as_object()
        .expect("usage section")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["calls", "bytes_served", "label", "kinds"]
            .into_iter()
            .collect::<BTreeSet<_>>(),
        "usage shape: {}",
        summary["usage"]
    );
    assert_eq!(
        summary["usage"]["calls"],
        json!(1),
        "the section counts the reads served before this one: {summary}"
    );
    assert_eq!(summary["usage"]["bytes_served"], json!(search_bytes), "{summary}");
    assert_eq!(
        summary["usage"]["label"],
        json!(format!("served 1 read · {search_bytes} bytes")),
        "the label says what is counted: {summary}"
    );

    let status = expect_ok(daemon.get(&format!("/status?scope={}", urlencode(&named))));
    assert_eq!(status["scope"], json!(named), "{status}");
    assert_eq!(status["scope_origin"], json!("named"), "{status}");
    assert_eq!(status["usage"]["calls"], json!(2), "{status}");
    assert_eq!(
        status["usage"]["bytes_served"],
        json!(search_bytes + summary_bytes),
        "the search and the summary it preceded: {status}"
    );
    assert_eq!(
        status["usage"]["label"],
        json!(format!(
            "served 2 reads · {} bytes",
            search_bytes + summary_bytes
        )),
        "{status}"
    );

    // Another scope served nothing: zeros, never an absent section.
    let elsewhere_summary = expect_ok(daemon.get(&format!(
        "/summary?scope={}",
        urlencode(&elsewhere)
    )));
    assert_eq!(
        elsewhere_summary["usage"],
        json!({"calls": 0, "bytes_served": 0, "label": "served 0 reads · 0 bytes", "kinds": {}}),
        "a scope nothing was read from reports zero: {elsewhere_summary}"
    );

    // The per-kind listing names what the totals summed (S3): one entry per
    // counter row, so a caller reads the composition instead of guessing it.
    assert_eq!(
        status["usage"]["kinds"],
        json!({
            "/search": {"calls": 1, "bytes_served": search_bytes},
            "/summary": {"calls": 1, "bytes_served": summary_bytes},
        }),
        "the kinds are the rows the totals summed: {status}"
    );

    // The daemon's own scope is untouched by the named reads above.
    let own_summary = expect_ok(daemon.get("/summary"));
    assert_eq!(own_summary["usage"]["calls"], json!(0), "{own_summary}");
    assert_eq!(own_summary["usage"]["bytes_served"], json!(0), "{own_summary}");
}

/// (d) S14: an unnamed read is served for the daemon's own scope, so that is
/// where its usage accrues — the section is present (not hidden) and the
/// `scope_origin` label of the same payload says `daemon_default`, so the
/// numbers never pretend to describe a project the request did not name.
#[test]
fn an_unnamed_read_accrues_to_the_daemon_default_scope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let search = expect_ok(daemon.get("/search?q=Nothing"));
    let search_bytes = payload_bytes(&search);
    let scope = daemon_scope(&daemon);

    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(summary["scope"], json!(scope), "{summary}");
    let status = expect_ok(daemon.get("/status"));
    assert_eq!(status["scope"], json!(scope), "{status}");
    assert_eq!(status["scope_origin"], json!("daemon_default"), "{status}");
    // The search and the summary were both served for that scope, before the
    // status answer that reports them.
    assert_eq!(status["usage"]["calls"], json!(2), "{status}");
    assert_eq!(
        status["usage"]["bytes_served"],
        json!(search_bytes + payload_bytes(&summary)),
        "{status}"
    );
    assert_eq!(
        stored_usage(&daemon, &scope, "/search"),
        Some((1, search_bytes)),
        "the unnamed search accrued to the daemon's own scope"
    );
}

/// (e) S1 fail-open: accounting is telemetry, so a counter append that fails
/// (here: the store refuses every write to `mq_usage`) still answers the read
/// with the exact same bytes and leaves the counters untouched. Nothing about
/// the served answer depends on the append succeeding.
#[test]
fn a_failing_accounting_write_leaves_the_read_unchanged() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let fact = capture_in(&daemon, None, "FailOpenMarker");
    let scope = daemon_scope(&daemon);

    let before = expect_ok(daemon.get("/search?q=FailOpenMarker"));
    let before_bytes = payload_bytes(&before);
    assert_eq!(stored_usage(&daemon, &scope, "/search"), Some((1, before_bytes)));

    // Break the accounting write at the store level: an insert (a new kind) and
    // an update (an existing counter row) both abort.
    store(&daemon)
        .execute_batch(
            "CREATE TRIGGER mq_usage_insert_down BEFORE INSERT ON mq_usage
             BEGIN SELECT RAISE(ABORT, 'usage accounting is down'); END;
             CREATE TRIGGER mq_usage_update_down BEFORE UPDATE ON mq_usage
             BEGIN SELECT RAISE(ABORT, 'usage accounting is down'); END;",
        )
        .expect("break the accounting write");

    // UPDATE path: `/search` already owns a counter row.
    let after = expect_ok(daemon.get("/search?q=FailOpenMarker"));
    assert_eq!(
        serde_json::to_vec(&after).expect("serialize the answer"),
        serde_json::to_vec(&before).expect("serialize the first answer"),
        "a failed append never changes the served bytes"
    );
    assert_eq!(
        stored_usage(&daemon, &scope, "/search"),
        Some((1, before_bytes)),
        "the failed append left the counter exactly as it was"
    );

    // INSERT path: `/trace` has no counter row yet.
    let trace = expect_ok(daemon.get(&format!("/trace/{fact}")));
    assert_eq!(trace["fact_id"], json!(fact), "{trace}");
    assert_eq!(
        stored_usage(&daemon, &scope, "/trace"),
        None,
        "the failed append stored no row"
    );
}

/// (f) S1/S3 of round v1.5.0 (migration 015): a partnership read is a served
/// read, so it accrues `calls` + the measured payload bytes under the `/entity`
/// kind — in the free-form kind table, because migration 011's CHECK list does
/// not hold it — and `/status` shows that kind beside the frozen ones. A
/// rejected read is not a served read and accrues nothing (the 011 rule).
#[test]
fn an_entity_partners_read_accrues_its_own_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let hub = capture_pair(&daemon, None, "Usage Hub", "mentions", "Usage Partner");
    let scope = daemon_scope(&daemon);
    let named = urlencode(&scope);

    let page = expect_ok(daemon.get(&format!("/entity/{hub}/partners")));
    let bytes = payload_bytes(&page);
    assert_eq!(page["count"], json!(1), "{page}");
    assert_eq!(
        stored_free_usage(&daemon, &scope, "/entity"),
        Some((1, bytes)),
        "one served partnerships read, measured on the returned payload"
    );
    assert_eq!(
        stored_usage(&daemon, &scope, "/entity"),
        None,
        "011's frozen table never learns the new kind"
    );

    // The scope totals count it, and the per-kind listing names it (S3).
    let status = expect_ok(daemon.get(&format!("/status?scope={named}")));
    assert_eq!(status["usage"]["calls"], json!(1), "{status}");
    assert_eq!(status["usage"]["bytes_served"], json!(bytes), "{status}");
    assert_eq!(
        status["usage"]["kinds"]["/entity"],
        json!({"calls": 1, "bytes_served": bytes}),
        "the partnerships kind is listed beside the frozen ones: {status}"
    );

    // A read of an entity this scope never saw is a 404, so it is not a served
    // read: the counter stays exactly where it was.
    let (status_code, error) = daemon.get("/entity/424242/partners");
    assert_eq!(status_code, 404, "{error}");
    assert_eq!(
        stored_free_usage(&daemon, &scope, "/entity"),
        Some((1, bytes)),
        "a rejected read accrues nothing"
    );
}

/// (g) S3 fail-open (v1.1 discipline, unchanged for the new kind): a counter
/// write that fails never breaks the partnership read. The refused UPDATE (the
/// row exists), the refused INSERT (a fresh kind row) and a counter table that
/// is gone all answer the same bytes, and nothing is left half-counted.
#[test]
fn a_failing_entity_partners_counter_leaves_the_read_unchanged() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let hub = capture_pair(&daemon, None, "Fail Open Hub", "mentions", "Fail Open Partner");
    let scope = daemon_scope(&daemon);

    let before = expect_ok(daemon.get(&format!("/entity/{hub}/partners")));
    let before_bytes = payload_bytes(&before);
    assert_eq!(
        stored_free_usage(&daemon, &scope, "/entity"),
        Some((1, before_bytes))
    );

    // Break the accounting write at the store level: the upsert's INSERT and
    // UPDATE arms both abort.
    store(&daemon)
        .execute_batch(
            "CREATE TRIGGER mq_usage_free_insert_down BEFORE INSERT ON mq_usage_free
             BEGIN SELECT RAISE(ABORT, 'usage accounting is down'); END;
             CREATE TRIGGER mq_usage_free_update_down BEFORE UPDATE ON mq_usage_free
             BEGIN SELECT RAISE(ABORT, 'usage accounting is down'); END;",
        )
        .expect("break the accounting write");

    let after = expect_ok(daemon.get(&format!("/entity/{hub}/partners")));
    assert_eq!(
        serde_json::to_vec(&after).expect("serialize the answer"),
        serde_json::to_vec(&before).expect("serialize the first answer"),
        "a failed append never changes the served bytes"
    );
    assert_eq!(
        stored_free_usage(&daemon, &scope, "/entity"),
        Some((1, before_bytes)),
        "the failed append left the counter exactly as it was"
    );

    // The harshest shape: the counter table itself is gone. The read is still
    // served — accounting is telemetry, not a read path dependency.
    store(&daemon)
        .execute_batch("DROP TABLE mq_usage_free;")
        .expect("drop the counter table");
    let without_table = expect_ok(daemon.get(&format!("/entity/{hub}/partners")));
    assert_eq!(
        serde_json::to_vec(&without_table).expect("serialize the answer"),
        serde_json::to_vec(&before).expect("serialize the first answer"),
        "a missing counter table never changes the served bytes"
    );
}

/// (h) S3 of round v1.5.0: `/summary` and `/status` list the kinds their totals
/// summed, so `quipu_status` reports the partnerships counter beside the frozen
/// ones — and the listing is the union of both counter tables, each kind once.
#[test]
fn summary_and_status_list_the_usage_kinds_of_the_scope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let named = named_scope("usage-kinds");
    let hub = capture_pair(
        &daemon,
        Some(&named),
        "Kinds Hub",
        "mentions",
        "Kinds Partner",
    );
    // The pair was captured in the named scope, so the partnership read accrues
    // there — the same scope the two usage payloads then describe.
    let page = expect_ok(daemon.get(&format!(
        "/entity/{hub}/partners?scope={}",
        urlencode(&named)
    )));
    assert_eq!(page["scope"], json!(named), "{page}");

    let search = expect_ok(daemon.get(&format!("/search?q=KindsHub&scope={}", urlencode(&named))));
    let search_bytes = payload_bytes(&search);
    let page_bytes = payload_bytes(&page);

    let summary = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&named))));
    let summary_bytes = payload_bytes(&summary);
    assert_eq!(
        summary["usage"]["kinds"],
        json!({
            "/entity": {"calls": 1, "bytes_served": page_bytes},
            "/search": {"calls": 1, "bytes_served": search_bytes},
        }),
        "the summary lists both counter tables: {summary}"
    );
    assert_eq!(
        summary["usage"]["calls"],
        json!(2),
        "the totals are the sum of the listed kinds: {summary}"
    );

    let status = expect_ok(daemon.get(&format!("/status?scope={}", urlencode(&named))));
    assert_eq!(
        status["usage"]["kinds"],
        json!({
            "/entity": {"calls": 1, "bytes_served": page_bytes},
            "/search": {"calls": 1, "bytes_served": search_bytes},
            "/summary": {"calls": 1, "bytes_served": summary_bytes},
        }),
        "the status listing adds the summary it follows: {status}"
    );
}
