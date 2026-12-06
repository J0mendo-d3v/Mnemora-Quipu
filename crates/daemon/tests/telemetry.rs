//! Per-endpoint telemetry on `/status` — round v1.7.0, T3 [S4,S5]
//! (`odd/tasks/v17-integrity-measure.md` S4; Mejora 15 of
//! `docs/review/MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md`, remainder:
//! latency percentiles and the truncation/partial counts).
//!
//! What is pinned here, per rule:
//!
//! 1. latency p50/p95 per endpoint, read from the 009 metric series the daemon
//!    already records on every request (`request.<endpoint>.duration_ms`) —
//!    seeded here with known values so the nearest-rank percentiles are exact;
//! 2. the answer-verdict counts per endpoint: `truncated` (a page cut by a
//!    budget) and `partial` (the documented floor — an envelope served WHOLE
//!    over the caller's byte budget, because dropping it would read as "this
//!    scope has nothing");
//! 3. `/status` keeps every key it had (PRESERVE) and the telemetry block is an
//!    ADDITIVE sibling, like `usage` and `jobs` before it.
//!
//! Agent ROLE is deliberately absent (S4): the daemon cannot observe it
//! honestly, and a field nobody can measure is a claim, not telemetry.
//!
//! Scratch state (home, data dir, daemon) lives in the system temp dir, never
//! inside the worktree.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Daemon, expect_ok};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// The store the daemon itself opens (`<home>/.mnemora/mnemora.db` shape is the
/// daemon's; `Daemon::data_dir` is that directory).
fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

/// The canonical scope the daemon serves by default.
fn scope_of(daemon: &Daemon) -> String {
    expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("the summary names its scope")
        .to_owned()
}

/// Append one latency observation for `endpoint` into the 009 series, stamped
/// `now` so it falls inside `/status`'s window.
fn seed_latency(daemon: &Daemon, scope: &str, endpoint: &str, value: f64) {
    store(daemon)
        .execute(
            "INSERT INTO mq_metric_events (scope_id, name, value, recorded_at)
             VALUES (?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
            params![scope, format!("request.{endpoint}.duration_ms"), value],
        )
        .expect("seed a latency observation");
}

/// The `/status` telemetry entry of one endpoint.
fn endpoint_entry(status: &Value, endpoint: &str) -> Value {
    status["telemetry"]["endpoints"]
        .as_array()
        .unwrap_or_else(|| panic!("/status must carry telemetry.endpoints: {status}"))
        .iter()
        .find(|entry| entry["endpoint"] == json!(endpoint))
        .unwrap_or_else(|| panic!("/status must report {endpoint}: {status}"))
        .clone()
}

/// T3/S4: `/status` reports latency p50/p95 per endpoint from the series the
/// daemon already records — nearest-rank over the seeded observations, so the
/// numbers are the 009 aggregate's, not a second definition of percentile.
#[test]
fn status_reports_per_endpoint_latency_percentiles() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);
    // Never called by this test, so the pin is exactly these five values:
    // nearest-rank p50 = 3 (index ceil(0.5*5)-1 = 2) and p95 = 100.
    for value in [1.0, 2.0, 3.0, 4.0, 100.0] {
        seed_latency(&daemon, &scope, "/trace", value);
    }

    let status = expect_ok(daemon.get("/status"));
    let entry = endpoint_entry(&status, "/trace");
    assert_eq!(entry["calls"], json!(5), "{entry}");
    assert_eq!(entry["p50_ms"], json!(3.0), "nearest-rank median: {entry}");
    assert_eq!(entry["p95_ms"], json!(100.0), "nearest-rank p95: {entry}");
    assert_eq!(
        status["telemetry"]["window"], json!("-24 hours"),
        "the window is the documented /metrics one: {status}"
    );
}

/// T3/S4: a truncated answer and a floored (partial) answer are COUNTED per
/// endpoint, from the payload the caller actually received — no inference, no
/// sampling, and a 404 or an unserved read counts nothing.
#[test]
fn status_counts_truncated_and_partial_answers_per_endpoint() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);
    let mut fact_ids = Vec::new();
    for text in ["alpha invoice one", "beta invoice two", "gamma invoice three"] {
        let capture = expect_ok(daemon.post(
            "/capture",
            json!({"scope": scope, "text": text, "predicate": "mentions"}),
        ));
        fact_ids.push(capture["fact_id"].as_i64().expect("capture returns a fact id"));
    }

    // A page cut by the row budget: three matches, one row allowed.
    let cut = expect_ok(daemon.get(&format!(
        "/search?q=invoice&max_rows=1&scope={scope}"
    )));
    assert_eq!(cut["truncated"], json!(true), "the fixture truncates: {cut}");

    // The documented floor: a budget below the envelope returns the envelope,
    // reported as `truncated: false` (nothing was dropped) while exceeding the
    // budget it was asked to respect.
    let floored = expect_ok(daemon.get(&format!(
        "/ku/{}?scope={scope}&max_bytes=1",
        fact_ids[0]
    )));
    assert_eq!(
        floored["truncated"],
        json!(false),
        "the floor drops nothing: {floored}"
    );

    let status = expect_ok(daemon.get("/status"));
    let search = endpoint_entry(&status, "/search");
    assert_eq!(search["truncated"], json!(1), "one cut page: {search}");
    assert_eq!(search["partial"], json!(0), "search never served a floor: {search}");
    assert!(search["calls"].as_i64().unwrap_or(0) >= 1, "{search}");

    let ku = endpoint_entry(&status, "/ku");
    assert_eq!(ku["partial"], json!(1), "the floored unit: {ku}");
    assert_eq!(ku["truncated"], json!(0), "nothing was dropped by the floor: {ku}");

    // A refused read is not an answer, so it counts nothing anywhere.
    let _ = daemon.get(&format!("/ku/999999?scope={scope}"));
    let after = expect_ok(daemon.get("/status"));
    assert_eq!(
        endpoint_entry(&after, "/ku")["partial"],
        json!(1),
        "a 404 is not a partial answer: {after}"
    );
}

/// T3/S5 (PRESERVE): `/status` keeps every key and shape it had, and the
/// telemetry block is an additive sibling — never a reshaped payload.
#[test]
fn status_keeps_its_frozen_shape_and_adds_telemetry() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let status = expect_ok(daemon.get("/status"));
    let keys: BTreeSet<&str> = status
        .as_object()
        .expect("status object")
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = [
        "ok",
        "daemon",
        "version",
        "db_path",
        "scope",
        "scope_origin",
        "healthy",
        "port",
        "uptime",
        "migrations_applied",
        "jobs",
        "engram",
        "usage",
        // ADDITIVE (round v1.7.0, T3): the per-endpoint telemetry block.
        "telemetry",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected, "status shape: {status}");

    assert_eq!(status["ok"], json!(true));
    assert_eq!(status["daemon"], json!("mnemora"));
    assert_eq!(status["healthy"], json!(true));
    assert_eq!(status["scope_origin"], json!("daemon_default"));
    assert_eq!(
        status["migrations_applied"],
        json!(21),
        "the payload reports the schema it runs"
    );
    let jobs: BTreeSet<&str> = status["jobs"]
        .as_object()
        .expect("jobs object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(jobs, ["queued", "running", "failed"].into_iter().collect());
    assert!(status["engram"]["last_run_at"].is_null());
    let usage: BTreeSet<&str> = status["usage"]
        .as_object()
        .expect("usage object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        usage,
        ["calls", "bytes_served", "label", "kinds"].into_iter().collect(),
        "the usage section keeps its shape: {status}"
    );
}
