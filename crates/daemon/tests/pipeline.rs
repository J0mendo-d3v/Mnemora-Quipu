//! Sync pipeline + post-commit job acceptance tests (task T12; D13/D17/D25/
//! D26/D27-PA3).
//!
//! Every filesystem fixture lives in the temp dir; every HTTP peer is a local
//! tiny_http mock (zero network).

mod common;

use common::{Daemon, MiniRepo, expect_ok, start_json_mock};
use serde_json::{Value, json};

/// context7 docs wire shape (the request is served by a local mock only).
const CONTEXT7_DOC_BODY: &str = r#"{"error_code":0,"error_message":null,"data":{
  "id":"/left-pad","title":"left-pad","topic":"padding","version":"2.0.0",
  "chunks":[
    {"title":"Padding","code":"leftPad('x', 3)","code_language":"js",
     "source_locator":"README.md","github_url":"https://github.com/left-pad/left-pad"},
    {"code":"leftPad('y', 5)","code_language":"js"}
  ]}}"#;

fn summary_totals(daemon: &Daemon) -> Value {
    expect_ok(daemon.get("/summary"))["totals"].clone()
}

/// Every phase the `/sync` timing contract names, in response-key form.
const PHASE_TIMING_KEYS: &[&str] = &[
    "scan_ms",
    "parse_ms",
    "persist_ms",
    "drift_ms",
    "manifests_ms",
    "git_ms",
    "engram_sweep_ms",
    "jobs_ms",
];

/// `/sync` reports one timing per pipeline phase plus the total; the total is a
/// real wall span, so it can never be smaller than any single phase.
#[test]
fn sync_response_reports_every_phase_timing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());

    let report = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy()}),
    ));
    let timings = report["timings"].as_object().expect("timings object");
    let mut largest = 0.0_f64;
    for key in PHASE_TIMING_KEYS {
        let millis = timings
            .get(*key)
            .and_then(Value::as_f64)
            .unwrap_or_else(|| panic!("missing timing {key}: {report}"));
        assert!(millis >= 0.0, "{key} is a duration: {report}");
        largest = largest.max(millis);
    }
    let total = timings
        .get("total_ms")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| panic!("missing total_ms: {report}"));
    assert!(total >= largest, "total {total} < largest phase {largest}: {report}");
}

/// Each phase timing is also durable telemetry under `sync.phase.<name>`.
#[test]
fn sync_records_phase_duration_metrics() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());

    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy()}),
    ));
    let metrics = expect_ok(daemon.get("/metrics"));
    let names: Vec<&str> = metrics["operations"]
        .as_array()
        .expect("operations array")
        .iter()
        .filter_map(|operation| operation["name"].as_str())
        .collect();
    for phase in [
        "scan",
        "parse",
        "persist",
        "drift",
        "manifests",
        "git",
        "engram_sweep",
        "jobs",
    ] {
        let name = format!("sync.phase.{phase}.duration_ms");
        assert!(names.contains(&name.as_str()), "missing metric {name}: {metrics}");
    }
}

/// (9) `/sync` runs the sequential pipeline over a mini repo: code graph,
/// manifest adoption, git attribution (degraded outside a repo), Engram orphan
/// sweep (nothing cited yet) and the post-commit job count.
#[test]
fn sync_pipeline_indexes_code_and_records_manifest_adoptions() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());

    let report = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy()}),
    ));
    assert_eq!(report["files_scanned"], 2, "{report}");
    assert_eq!(report["files_persisted"], 2, "{report}");
    assert_eq!(report["files_skipped"], 0, "{report}");
    assert!(
        report["symbols"].as_i64().is_some_and(|symbols| symbols > 0),
        "{report}"
    );
    assert!(
        report["unresolved"].as_i64().is_some_and(|refs| refs >= 1),
        "the cross-file import is queued as an unresolved ref: {report}"
    );
    assert_eq!(report["manifest_count"], 1, "{report}");
    assert_eq!(report["manifests"][0]["path"], "package.json", "{report}");
    assert_eq!(report["manifests"][0]["entries"], 2, "{report}");
    assert_eq!(report["manifests"][0]["changed"], 0, "first scan has no bump");
    assert_eq!(report["adoptions"], 2, "{report}");
    assert_eq!(report["adoptions_created"], 2, "{report}");
    assert_eq!(report["jobs_enqueued"], 0, "no version bump yet: {report}");
    assert_eq!(report["drift"]["current"], 2, "{report}");

    // Git attribution degrades to a typed note outside a repository (never an
    // injected failure): the response says so instead of inventing commits.
    assert!(report["git"].is_object(), "{report}");
    assert!(
        report["git"]["note"].as_str().is_some_and(|note| !note.is_empty()),
        "git degradation is reported: {report}"
    );
    assert!(
        report["notes"]
            .as_array()
            .is_some_and(|notes| notes.iter().any(|note| note.as_str().is_some_and(|text| text.contains("git")))),
        "{report}"
    );

    // Engram orphan sweep ran (fail-open; nothing cited, reader untouched).
    assert_eq!(report["orphan_sweep"]["checked"], 0, "{report}");
    assert_eq!(report["orphan_sweep"]["orphaned"], 0, "{report}");
    assert!(
        report["orphan_sweep"]["note"]
            .as_str()
            .is_some_and(|note| !note.is_empty()),
        "{report}"
    );

    let summary = expect_ok(daemon.get("/summary"));
    assert!(
        summary["totals"]["symbols_total"].as_i64().is_some_and(|symbols| symbols > 0),
        "{summary}"
    );
    assert_eq!(summary["totals"]["by_lang"]["ts"], 2, "{summary}");
    assert_eq!(summary["last_sync"]["files"], 2, "{summary}");
    assert!(
        summary["last_sync"]["ts"].as_str().is_some_and(|stamp| !stamp.is_empty()),
        "{summary}"
    );
    assert!(
        summary["last_sync"]["age_seconds"].as_i64().is_some_and(|age| age >= 0),
        "{summary}"
    );
}

/// (10) A manifest version bump enqueues one `evidence_fetch` job; `/jobs/run`
/// executes it against context7, stores the source row, completes the job and
/// creates NO facts (D24-H3).
#[test]
fn jobs_run_executes_an_evidence_fetch_without_creating_facts() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());

    expect_ok(daemon.post("/sync", json!({"root": repo.root.to_string_lossy()})));
    repo.bump_version("2.0.0");
    let second = expect_ok(daemon.post("/sync", json!({"root": repo.root.to_string_lossy()})));
    assert_eq!(second["jobs_enqueued"], 1, "version bump queues a fetch: {second}");
    assert_eq!(second["manifests"][0]["changed"], 1, "{second}");
    assert_eq!(second["adoptions"], 2, "both declarations are re-recorded: {second}");
    assert_eq!(
        second["adoptions_created"], 1,
        "only the bumped version appends history: {second}"
    );

    let status = expect_ok(daemon.get("/status"));
    assert_eq!(status["jobs"]["queued"], 1, "{status}");
    assert_eq!(status["jobs"]["failed"], 0, "{status}");

    let facts_before = summary_totals(&daemon)["facts_total"].clone();
    let sources_before = summary_totals(&daemon)["sources"].as_i64().expect("sources");

    let mock_port = start_json_mock(200, CONTEXT7_DOC_BODY);
    let run = expect_ok(daemon.post(
        "/jobs/run",
        json!({"base_url": format!("http://127.0.0.1:{mock_port}"), "topic": "padding"}),
    ));
    assert_eq!(run["executed"], 1, "{run}");
    assert_eq!(run["job"]["status"], "done", "{run}");
    assert_eq!(run["job"]["attempts"], 1, "{run}");
    assert_eq!(run["result"]["served_version"], "2.0.0", "{run}");
    assert_eq!(run["result"]["requested_version"], "2.0.0", "{run}");
    assert!(
        run["result"]["source_id"].as_i64().is_some_and(|id| id > 0),
        "{run}"
    );

    let after = summary_totals(&daemon);
    assert_eq!(after["sources"], sources_before + 1, "one source row: {after}");
    assert_eq!(after["facts_total"], facts_before, "no auto-created facts: {after}");

    let status = expect_ok(daemon.get("/status"));
    assert_eq!(status["jobs"]["queued"], 0, "{status}");
    assert_eq!(status["jobs"]["failed"], 0, "{status}");

    // The queue is empty: a second run executes nothing.
    let idle = expect_ok(daemon.post("/jobs/run", json!({})));
    assert_eq!(idle["executed"], 0, "{idle}");
}

/// (13) Stopping the daemon during a non-empty queue preserves the rows: a new
/// daemon on the same data dir still reports the queued jobs.
#[test]
fn queued_jobs_survive_a_daemon_restart() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let mut first = Daemon::spawn(temp.path());

    expect_ok(first.post("/sync", json!({"root": repo.root.to_string_lossy()})));
    repo.bump_version("3.0.0");
    let second_sync = expect_ok(first.post("/sync", json!({"root": repo.root.to_string_lossy()})));
    assert_eq!(second_sync["jobs_enqueued"], 1, "{second_sync}");
    assert_eq!(expect_ok(first.get("/status"))["jobs"]["queued"], 1);

    let output = first.stop_cli();
    assert!(output.status.success(), "stop: {output:?}");
    assert!(
        first
            .wait_exit(std::time::Duration::from_secs(10))
            .expect("first daemon exited")
            .success()
    );
    drop(first);

    let second = Daemon::spawn(temp.path());
    let status = expect_ok(second.get("/status"));
    assert_eq!(status["jobs"]["queued"], 1, "queue survived the restart: {status}");
    assert_eq!(status["jobs"]["failed"], 0, "{status}");
    let summary = expect_ok(second.get("/summary"));
    assert_eq!(summary["last_sync"]["files"], 2, "index rows survived: {summary}");
    assert!(
        summary["totals"]["symbols_total"].as_i64().is_some_and(|symbols| symbols > 0),
        "{summary}"
    );
}
