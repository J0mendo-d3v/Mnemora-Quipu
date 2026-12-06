//! Durable automatic job drain (S2, MNE-015 analog; D27-PA3 outbox).
//!
//! The queue rows are committed by whichever request enqueued them (`/sync`
//! inside its write transaction), so a restart cannot lose them — these tests
//! pin the half PA3 left open: a started daemon DRAINS that queue once, bounded
//! and offline-safe, without a manual `POST /jobs/run`.
//!
//! Every fixture lives in the temp dir and every peer base is a local refusing
//! port or a local tiny_http mock (zero network).

mod common;

use std::path::Path;

use common::{Daemon, MiniRepo, expect_ok, start_context7_mock};
use serde_json::{Value, json};

/// context7 resolve (`/v1/search`) wire shape: the manifest library resolves to
/// its documented `username/library` resource id, the only form the docs
/// endpoint accepts.
const CONTEXT7_SEARCH_BODY: &str = r#"{"results":[
  {"id":"/left-pad/left-pad","title":"left-pad","description":"Padding helper"}
]}"#;

/// context7 v2 docs wire shape (`GET /v2/context?type=json`, served by a local
/// mock only; two ranked code snippets plus a verified version block so a
/// successful fetch stores real content and a real served version).
const CONTEXT7_DOC_BODY: &str = r#"{"libraryId":"/left-pad/left-pad",
  "codeSnippets":[
    {"codeTitle":"Padding","codeDescription":"leftPad('x', 3)","codeLanguage":"js",
     "codeTokens":40,"codeId":"https://github.com/left-pad/left-pad",
     "pageTitle":"left-pad","codeList":[{"language":"js","code":"leftPad('x', 3)"}],"rank":1},
    {"codeTitle":"Usage","codeDescription":"leftPad('y', 5)","codeLanguage":"js",
     "codeTokens":30,"codeId":"https://github.com/left-pad/left-pad",
     "pageTitle":"left-pad","codeList":[{"language":"js","code":"leftPad('y', 5)"}],"rank":2}],
  "infoSnippets":[],
  "version":{"libraryId":"/left-pad/left-pad","requested":"2.0.0","served":"2.0.0",
             "status":"verified"}}"#;

/// One `/sync` into the daemon's own canonical scope (the scope the startup
/// drain serves), named explicitly so the root cannot resolve elsewhere.
fn sync_own(daemon: &Daemon, root: &Path) -> Value {
    let scope = expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("summary carries the canonical scope")
        .to_owned();
    expect_ok(daemon.post(
        "/sync",
        json!({"root": root.to_string_lossy(), "scope": scope}),
    ))
}

/// Cold sync (records the adoptions) plus `bumps` version bumps, each one
/// enqueueing exactly one `evidence_fetch` job in the daemon's own scope.
fn enqueue_jobs(daemon: &Daemon, repo: &MiniRepo, bumps: usize) {
    sync_own(daemon, &repo.root);
    for major in 2..2 + bumps {
        repo.bump_version(&format!("{major}.0.0"));
        let report = sync_own(daemon, &repo.root);
        assert_eq!(
            report["jobs_enqueued"], 1,
            "each bump enqueues one fetch: {report}"
        );
    }
}

/// Count of one `/metrics` series (how many times the daemon recorded it).
fn metric_count(daemon: &Daemon, name: &str) -> i64 {
    let metrics = expect_ok(daemon.get("/metrics"));
    metrics["operations"]
        .as_array()
        .and_then(|operations| {
            operations
                .iter()
                .find(|operation| operation["name"] == json!(name))
        })
        .and_then(|operation| operation["count"].as_i64())
        .unwrap_or(0)
}

/// The daemon's own job counts, straight from the documented `/status` payload.
fn job_counts(daemon: &Daemon) -> (i64, i64, i64) {
    let status = expect_ok(daemon.get("/status"));
    let jobs = &status["jobs"];
    let read = |key: &str| jobs[key].as_i64().expect("job counts are integers");
    (read("queued"), read("running"), read("failed"))
}

/// Number of stored sources (`/summary` totals, the documented read surface).
fn sources(daemon: &Daemon) -> i64 {
    expect_ok(daemon.get("/summary"))["totals"]["sources"]
        .as_i64()
        .expect("sources is an integer")
}

/// Stop a daemon the way an operator does and wait for the clean exit.
fn stop(mut daemon: Daemon) {
    let output = daemon.stop_cli();
    assert!(output.status.success(), "stop: {output:?}");
    assert!(
        daemon
            .wait_exit(std::time::Duration::from_secs(10))
            .expect("the daemon exited")
            .success(),
        "the daemon stopped cleanly"
    );
}

/// (i) A job enqueued and never run is executed EXACTLY ONCE by the drain the
/// next daemon start performs — no manual `POST /jobs/run` anywhere.
#[test]
fn a_queued_job_drains_once_on_daemon_startup() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());

    let first = Daemon::spawn(temp.path());
    enqueue_jobs(&first, &repo, 1);
    assert_eq!(job_counts(&first), (1, 0, 0), "one queued job, none run yet");
    let sources_before = sources(&first);
    stop(first);

    // Same data dir, same scope, context7 served by a local mock.
    let mock = start_context7_mock(CONTEXT7_SEARCH_BODY, CONTEXT7_DOC_BODY);
    let second = Daemon::spawn_with_context7(temp.path(), &mock.base_url());

    assert_eq!(
        job_counts(&second),
        (0, 0, 0),
        "the startup drain emptied the queue without a failure"
    );
    assert_eq!(
        metric_count(&second, "job.run_ms"),
        1,
        "the job ran exactly once"
    );
    assert_eq!(sources(&second), sources_before + 1, "one source stored");

    // The queue is empty afterwards: a manual run executes nothing (the
    // endpoint keeps answering its documented 200 + `executed: 0`).
    let idle = expect_ok(second.post("/jobs/run", json!({})));
    assert_eq!(idle["executed"], 0, "{idle}");
    assert_eq!(idle["job"], Value::Null, "{idle}");
    assert_eq!(
        metric_count(&second, "job.run_ms"),
        1,
        "a second drain attempt executes nothing"
    );
}

/// (ii) An offline (refused) fetch is NOT terminal: the row survives, stays
/// retryable, and the next drain or a manual `/jobs/run` executes it without
/// duplicating a side effect.
#[test]
fn a_refused_fetch_stays_retryable_across_restarts() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());

    let first = Daemon::spawn(temp.path());
    enqueue_jobs(&first, &repo, 1);
    let sources_before = sources(&first);
    stop(first);

    // Startup drain with context7 refusing (the harness default peer).
    let offline = Daemon::spawn(temp.path());
    assert_eq!(
        job_counts(&offline),
        (1, 0, 0),
        "the refused fetch returns to `queued`, never `failed` or deleted"
    );
    assert_eq!(sources(&offline), sources_before, "a refused fetch stores nothing");
    assert_eq!(
        metric_count(&offline, "job.failed"),
        1,
        "the refusal was one failed attempt"
    );
    stop(offline);

    // The next drain (a second start) executes it exactly once.
    let mock = start_context7_mock(CONTEXT7_SEARCH_BODY, CONTEXT7_DOC_BODY);
    let online = Daemon::spawn_with_context7(temp.path(), &mock.base_url());
    assert_eq!(job_counts(&online), (0, 0, 0), "the retry drained the queue");
    assert_eq!(sources(&online), sources_before + 1, "one source stored");
    assert_eq!(
        metric_count(&online, "job.run_ms"),
        2,
        "two attempts in total: the refused one and the successful one"
    );
    assert_eq!(
        metric_count(&online, "job.failed"),
        1,
        "the retry succeeded, so no second failure was recorded"
    );

    // A manual run over the drained queue stays a documented no-op.
    let idle = expect_ok(online.post("/jobs/run", json!({})));
    assert_eq!(idle["executed"], 0, "{idle}");
}

/// (iii) The startup drain and an immediate manual `/jobs/run` cannot double
/// execute one job: the claim state (`queued` → `running`) moves it out of the
/// drainable set.
#[test]
fn the_startup_drain_and_a_manual_run_do_not_double_execute() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());

    let first = Daemon::spawn(temp.path());
    enqueue_jobs(&first, &repo, 1);
    let sources_before = sources(&first);
    stop(first);

    let mock = start_context7_mock(CONTEXT7_SEARCH_BODY, CONTEXT7_DOC_BODY);
    let base = mock.base_url();
    let second = Daemon::spawn_with_context7(temp.path(), &base);

    // The same base the drain used, so a double execution would be a real
    // second fetch instead of a refusal.
    let manual = expect_ok(second.post("/jobs/run", json!({"base_url": base.clone()})));
    assert_eq!(manual["executed"], 0, "the claim already closed the job: {manual}");
    assert_eq!(manual["job"], Value::Null, "{manual}");

    assert_eq!(metric_count(&second, "job.run_ms"), 1, "exactly one execution");
    assert_eq!(sources(&second), sources_before + 1, "exactly one source row");
    assert_eq!(job_counts(&second), (0, 0, 0), "nothing left queued");
}

/// (iv) The drain is bounded: nine queued jobs drain eight, and the ninth stays
/// a real `queued` row for the next drain or a manual run.
#[test]
fn the_startup_drain_honours_its_cap() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());

    let first = Daemon::spawn(temp.path());
    enqueue_jobs(&first, &repo, 9);
    assert_eq!(job_counts(&first), (9, 0, 0), "nine queued jobs");
    stop(first);

    let mock = start_context7_mock(CONTEXT7_SEARCH_BODY, CONTEXT7_DOC_BODY);
    let base = mock.base_url();
    let second = Daemon::spawn_with_context7(temp.path(), &base);

    assert_eq!(
        job_counts(&second),
        (1, 0, 0),
        "eight of the nine drained, one still pending"
    );
    assert_eq!(metric_count(&second, "job.run_ms"), 8, "the cap is eight");

    // The survivor is drainable by hand, so the cap deferred work instead of
    // dropping it.
    let manual = expect_ok(second.post("/jobs/run", json!({"base_url": base.clone()})));
    assert_eq!(manual["executed"], 1, "{manual}");
    assert_eq!(manual["job"]["status"], "done", "{manual}");
    assert_eq!(job_counts(&second), (0, 0, 0), "{manual}");
    assert_eq!(metric_count(&second, "job.run_ms"), 9, "all nine ran");
}
