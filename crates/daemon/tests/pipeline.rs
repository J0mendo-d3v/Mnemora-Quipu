//! Sync pipeline + post-commit job acceptance tests (task T12; D13/D17/D25/
//! D26/D27-PA3).
//!
//! Every filesystem fixture lives in the temp dir; every HTTP peer is a local
//! tiny_http mock (zero network).

mod common;

use std::path::Path;
use std::time::Duration;

use common::{Daemon, MiniRepo, expect_ok, start_context7_mock, start_json_mock, urlencode};
use engine::scope::ScopeId;
use rusqlite::Connection;
use serde_json::{Value, json};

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

/// context7 resolve (`/v1/search`) wire shape: one library whose id is in the
/// documented `username/library` resource form the docs endpoint takes.
const CONTEXT7_SEARCH_BODY: &str = r#"{"results":[
  {"id":"/left-pad/left-pad","title":"left-pad","description":"Padding helper",
   "trust_score":9,"code_snippets":12,"versions":["2.0.0","1.3.0"]}
]}"#;

/// Resolve results where the library the manifest names is NOT the first hit:
/// provider order ranks the fork above the exact title, so a test can tell the
/// deterministic exact-title rule apart from "take whatever came first".
const CONTEXT7_SEARCH_FORK_FIRST: &str = r#"{"results":[
  {"id":"/someone/left-pad-ng","title":"left-pad-ng","description":"A fork"},
  {"id":"/left-pad/left-pad","title":"left-pad","description":"Padding helper"}
]}"#;

fn summary_totals(daemon: &Daemon) -> Value {
    expect_ok(daemon.get("/summary"))["totals"].clone()
}

/// Bulk fixture size. Small sources, enough of them that a cold parse is
/// measurably above zero milliseconds: "the warm run parsed nothing" is then a
/// real measurement instead of an integer-rounding artifact.
const BULK_FILES: usize = 60;
const BULK_SYMBOLS: usize = 24;

/// Add `files` more indexable sources (each with `symbols` declarations) beside
/// the mini repo, so parse work is large enough to time.
fn write_bulk_sources(root: &Path, files: usize, symbols: usize) {
    let src = root.join("src");
    for file in 0..files {
        let mut source = String::new();
        for symbol in 0..symbols {
            source.push_str(&format!(
                "export function bulk_{file}_{symbol}(value: number): number {{ return value + {symbol}; }}\n"
            ));
        }
        std::fs::write(src.join(format!("bulk_{file}.ts")), source).expect("write a bulk source");
    }
}

/// `/sync` for one root, naming the daemon's own canonical scope: these pins
/// describe an explicitly same-scope sync, so they are unaffected by F3 (a root
/// with no scope named syncs into the root's resolved scope instead, which
/// `tests/acceptance.rs` covers).
fn sync(daemon: &Daemon, root: &Path) -> Value {
    let scope = expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("summary carries the canonical scope")
        .to_owned();
    expect_ok(daemon.post(
        "/sync",
        json!({"root": root.to_string_lossy(), "scope": scope}),
    ))
}

fn timing(report: &Value, key: &str) -> f64 {
    report["timings"][key]
        .as_f64()
        .unwrap_or_else(|| panic!("missing timing {key}: {report}"))
}

/// The store the daemon itself opens (`<data>/mnemora.db`), reached from the
/// test side so one stored verdict can be inspected (or seeded) directly.
fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

/// Symbol names stored for one indexed file (the file's symbol set, so a test
/// can see a rewrite replace it instead of appending to it).
fn stored_symbol_names(daemon: &Daemon, path: &str) -> Vec<String> {
    let conn = store(daemon);
    let mut statement = conn
        .prepare(
            "SELECT s.name FROM mq_code_symbols s
             JOIN mq_files f ON f.id = s.file_id
             WHERE f.path = ?1 ORDER BY s.name",
        )
        .expect("prepare the stored symbol query");
    statement
        .query_map([path], |row| row.get::<_, String>(0))
        .expect("query stored symbols")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read stored symbols")
}

/// Seed the stored parse-error count of one file (the retry case: a row that
/// failed to parse last time must not be trusted as exact).
fn mark_stored_errors(daemon: &Daemon, path: &str, errors: i64) {
    let updated = store(daemon)
        .execute(
            "UPDATE mq_files SET errors = ?1 WHERE path = ?2",
            rusqlite::params![errors, path],
        )
        .expect("seed the stored parse-error count");
    assert_eq!(updated, 1, "exactly one stored row for {path}");
}

/// Stored parse-error count of one file.
fn stored_errors(daemon: &Daemon, path: &str) -> i64 {
    store(daemon)
        .query_row(
            "SELECT errors FROM mq_files WHERE path = ?1",
            [path],
            |row| row.get::<_, i64>(0),
        )
        .expect("read the stored parse-error count")
}

/// A warm sync has nothing to do on disk, so it must not parse: the stored row
/// proves the symbol rows are exact and `parse_ms` collapses to zero, while
/// every stored symbol and file row survives (no data loss).
#[test]
fn warm_sync_skips_unchanged_files_without_parsing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    write_bulk_sources(&repo.root, BULK_FILES, BULK_SYMBOLS);
    let daemon = Daemon::spawn(temp.path());

    let cold = sync(&daemon, &repo.root);
    let scanned = cold["files_scanned"].as_u64().expect("files_scanned");
    assert_eq!(scanned as usize, BULK_FILES + 2, "fixture size: {cold}");
    assert_eq!(cold["files_parsed"].as_u64(), Some(scanned), "a cold sync parses every file: {cold}");
    assert_eq!(cold["files_skipped"], 0, "{cold}");
    assert_eq!(cold["files_persisted"], scanned, "{cold}");
    let cold_parse = timing(&cold, "parse_ms");
    assert!(cold_parse > 0.0, "the cold parse is measurable: {cold}");
    let totals_before = summary_totals(&daemon);

    let warm = sync(&daemon, &repo.root);
    assert_eq!(warm["files_scanned"], scanned, "{warm}");
    assert_eq!(warm["files_parsed"], 0, "a warm sync parses nothing: {warm}");
    assert!(
        warm["files_skipped"].as_u64().is_some_and(|skipped| skipped > 0),
        "the saving is reported: {warm}"
    );
    assert_eq!(warm["files_skipped"], scanned, "{warm}");
    assert_eq!(warm["files_persisted"], 0, "{warm}");
    assert_eq!(warm["symbols"], 0, "no symbol row was rewritten: {warm}");
    assert_eq!(warm["unresolved"], 0, "no import ref was rewritten: {warm}");
    assert_eq!(warm["drift"]["current"], scanned, "{warm}");
    let warm_parse = timing(&warm, "parse_ms");
    assert_eq!(warm_parse, 0.0, "no file was parsed, so there is no parse time: {warm}");
    assert!(warm_parse < cold_parse, "warm {warm_parse} < cold {cold_parse}: {warm}");

    let totals_after = summary_totals(&daemon);
    assert_eq!(
        totals_after["symbols_total"], totals_before["symbols_total"],
        "skipping the parse loses no symbol: {totals_after}"
    );
    assert_eq!(totals_after["by_lang"], totals_before["by_lang"], "{totals_after}");
    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(summary["last_sync"]["files"], scanned, "every file row survived: {summary}");
}

/// A file whose content changed is still fully re-parsed and its symbols
/// replaced; only that one file is parsed, every unchanged file stays skipped.
#[test]
fn changed_content_reparses_exactly_one_file_and_replaces_its_symbols() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    write_bulk_sources(&repo.root, BULK_FILES, BULK_SYMBOLS);
    let daemon = Daemon::spawn(temp.path());

    let cold = sync(&daemon, &repo.root);
    let scanned = cold["files_scanned"].as_u64().expect("files_scanned");
    assert_eq!(stored_symbol_names(&daemon, "src/a.ts"), vec!["alpha".to_owned()]);
    let symbols_before = summary_totals(&daemon)["symbols_total"]
        .as_i64()
        .expect("symbols_total");

    std::fs::write(
        repo.root.join("src/a.ts"),
        "export function alpha(x: number): number { return x + 1; }\nexport function gamma(x: number): number { return x * 3; }\n",
    )
    .expect("rewrite a.ts");

    let changed = sync(&daemon, &repo.root);
    assert_eq!(changed["files_parsed"], 1, "only the edited file is parsed: {changed}");
    assert_eq!(changed["files_skipped"], scanned - 1, "{changed}");
    assert_eq!(changed["files_persisted"], 1, "{changed}");
    assert_eq!(
        stored_symbol_names(&daemon, "src/a.ts"),
        vec!["alpha".to_owned(), "gamma".to_owned()],
        "the edited file's symbol rows are replaced, never appended"
    );
    assert_eq!(
        summary_totals(&daemon)["symbols_total"].as_i64(),
        Some(symbols_before + 1),
        "the new declaration is in the graph"
    );
}

/// A stored parse failure (`errors > 0`) is retried even when the content hash
/// still matches, and the successful re-parse clears the counter — so the retry
/// converges instead of re-parsing the file on every sync forever.
#[test]
fn a_stored_parse_error_is_retried_then_converges() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    write_bulk_sources(&repo.root, BULK_FILES, BULK_SYMBOLS);
    let daemon = Daemon::spawn(temp.path());

    let cold = sync(&daemon, &repo.root);
    assert_eq!(cold["files_skipped"], 0, "the fixture is fully indexed first: {cold}");
    let scanned = cold["files_scanned"].as_u64().expect("files_scanned");

    mark_stored_errors(&daemon, "src/b.ts", 3);

    let retried = sync(&daemon, &repo.root);
    assert_eq!(
        retried["files_parsed"], 1,
        "the file with a stored parse error is parsed again: {retried}"
    );
    assert_eq!(
        retried["files_persisted"], 1,
        "the successful re-parse writes the file row instead of skipping it: {retried}"
    );
    assert_eq!(stored_errors(&daemon, "src/b.ts"), 0, "the counter is cleared: {retried}");

    // Convergence: the recovered file is no longer retried on every sync.
    let converged = sync(&daemon, &repo.root);
    assert_eq!(
        converged["files_parsed"], 0,
        "the retry converged, so nothing is parsed again: {converged}"
    );
    assert_eq!(converged["files_skipped"], scanned, "{converged}");
    assert_eq!(converged["files_persisted"], 0, "{converged}");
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
    "engram_promote_ms",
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
        "engram_promote",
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

    let report = sync(&daemon, &repo.root);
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

    sync(&daemon, &repo.root);
    repo.bump_version("2.0.0");
    let second = sync(&daemon, &repo.root);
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

    let mock = start_context7_mock(CONTEXT7_SEARCH_BODY, CONTEXT7_DOC_BODY);
    let run = expect_ok(daemon.post(
        "/jobs/run",
        json!({"base_url": mock.base_url(), "topic": "padding"}),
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

/// Durable payload of one queued/finished job (`mq_sync_jobs.payload_json`).
fn job_payload(daemon: &Daemon, job_id: i64) -> Value {
    let raw: String = store(daemon)
        .query_row(
            "SELECT payload_json FROM mq_sync_jobs WHERE id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .expect("read the stored job payload");
    serde_json::from_str(&raw).expect("the stored job payload is JSON")
}

/// Sync + one manifest bump + sync: exactly one `evidence_fetch` job queued in
/// the daemon's own scope, whose payload names the manifest library.
fn sync_with_one_bump(daemon: &Daemon, repo: &MiniRepo) {
    sync(daemon, &repo.root);
    repo.bump_version("2.0.0");
    let bumped = sync(daemon, &repo.root);
    assert_eq!(bumped["jobs_enqueued"], 1, "version bump queues a fetch: {bumped}");
}

/// Defect pin (live `400 invalid_format`): the `evidence_fetch` job RESOLVES the
/// manifest library name into a context7 library id and only then fetches the
/// docs. The mock sees exactly one resolve call BEFORE the docs call, and the
/// docs request is the resolved `username/library` resource — never the bare
/// manifest name the live API rejects.
#[test]
fn jobs_run_resolves_the_library_id_before_fetching_the_docs() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync_with_one_bump(&daemon, &repo);

    let mock = start_context7_mock(CONTEXT7_SEARCH_BODY, CONTEXT7_DOC_BODY);
    let run = expect_ok(daemon.post(
        "/jobs/run",
        json!({"base_url": mock.base_url(), "topic": "padding"}),
    ));
    assert_eq!(run["job"]["status"], "done", "{run}");

    // Call order: the resolve call goes first, the docs fetch second.
    let urls = mock.urls();
    assert_eq!(urls.len(), 2, "one resolve + one fetch, no extra call: {urls:?}");
    assert!(
        urls[0].starts_with("/v1/search?query=left-pad"),
        "the resolve call goes FIRST and queries the manifest name: {urls:?}"
    );
    assert!(
        urls[1].starts_with("/v2/context?query=padding")
            && urls[1].contains("libraryId=%2Fleft-pad%2Fleft-pad")
            && urls[1].contains("type=json"),
        "the v2 fetch uses the resolved id, not the manifest name: {urls:?}"
    );

    // The resolved id is recorded twice: durably in the job payload and in the
    // run's outcome, so a resolved-then-fetched job is distinguishable from the
    // old one that failed on `invalid_format`.
    let job_id = run["job"]["id"].as_i64().expect("job id");
    let payload = job_payload(&daemon, job_id);
    assert_eq!(payload["library"], "left-pad", "the manifest name is kept: {payload}");
    assert_eq!(
        payload["resolved_library_id"], "/left-pad/left-pad",
        "the payload records the resolved id: {payload}"
    );
    assert_eq!(run["result"]["resolved_library_id"], "/left-pad/left-pad", "{run}");
}

/// Deterministic resolution rule: an EXACT title match wins over provider order.
/// The fork is ranked first by the provider here, and the job still fetches the
/// library the manifest actually names.
#[test]
fn an_exact_title_match_wins_over_the_first_resolve_result() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync_with_one_bump(&daemon, &repo);

    let mock = start_context7_mock(CONTEXT7_SEARCH_FORK_FIRST, CONTEXT7_DOC_BODY);
    let run = expect_ok(daemon.post(
        "/jobs/run",
        json!({"base_url": mock.base_url(), "topic": "padding"}),
    ));
    assert_eq!(run["job"]["status"], "done", "{run}");
    assert_eq!(
        run["result"]["resolved_library_id"], "/left-pad/left-pad",
        "the exact title wins over the first (fork) hit: {run}"
    );
    let urls = mock.urls();
    assert_eq!(urls.len(), 2, "{urls:?}");
    assert!(
        urls[1].contains("libraryId=%2Fleft-pad%2Fleft-pad"),
        "the fetch never touches the fork: {urls:?}"
    );
    assert!(
        !urls.iter().any(|url| url.contains("left-pad-ng")),
        "provider order loses to the exact title: {urls:?}"
    );
}

/// A resolve with no candidate fails the job LEGIBLY (the library named, what
/// was tried named) and fetches nothing: no silent fallback to the raw manifest
/// name, which is exactly the `400 invalid_format` the live API answered.
#[test]
fn an_empty_resolution_fails_the_job_legibly_and_fetches_nothing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync_with_one_bump(&daemon, &repo);
    let sources_before = summary_totals(&daemon)["sources"].as_i64().expect("sources");

    let mock = start_context7_mock(r#"{"results":[]}"#, CONTEXT7_DOC_BODY);
    let run = expect_ok(daemon.post(
        "/jobs/run",
        json!({"base_url": mock.base_url(), "topic": "padding"}),
    ));
    assert_eq!(run["job"]["status"], "failed", "the job fails, it never lies: {run}");
    let error = run["error"].as_str().expect("a legible error string");
    assert!(error.contains("left-pad"), "the error names the library: {error}");
    assert!(
        error.contains("resolve") && error.contains("0 result"),
        "the error names what was tried: {error}"
    );

    // No docs call was made: the only request is the resolve query.
    let urls = mock.urls();
    assert_eq!(urls.len(), 1, "no fetch after an empty resolve: {urls:?}");
    assert!(urls[0].starts_with("/v1/search?query=left-pad"), "{urls:?}");

    assert_eq!(expect_ok(daemon.get("/status"))["jobs"]["failed"], 1);
    assert_eq!(
        summary_totals(&daemon)["sources"],
        sources_before,
        "a failed resolution stores no source row"
    );
    let job_id = run["job"]["id"].as_i64().expect("job id");
    assert!(
        job_payload(&daemon, job_id).get("resolved_library_id").is_none(),
        "nothing resolved, so nothing is recorded as resolved"
    );
}

/// The live `400 invalid_format` guard: a resolved id that is not the
/// documented `username/library[/version]` resource must never reach the docs
/// endpoint. The job fails legibly, naming the library, the offending id and the
/// format the provider requires.
#[test]
fn an_id_without_the_library_resource_format_fails_legibly_before_fetching() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync_with_one_bump(&daemon, &repo);

    let mock = start_context7_mock(
        r#"{"results":[{"id":"left-pad","title":"left-pad"}]}"#,
        CONTEXT7_DOC_BODY,
    );
    let run = expect_ok(daemon.post(
        "/jobs/run",
        json!({"base_url": mock.base_url(), "topic": "padding"}),
    ));
    assert_eq!(run["job"]["status"], "failed", "{run}");
    let error = run["error"].as_str().expect("a legible error string");
    assert!(error.contains("left-pad"), "the error names the library: {error}");
    assert!(
        error.contains("username/library"),
        "the error names the format the provider requires: {error}"
    );
    assert_eq!(
        mock.urls().len(),
        1,
        "an invalid id never reaches the docs endpoint: {:?}",
        mock.urls()
    );
}

/// (13) Stopping the daemon during a non-empty queue preserves the rows: a new
/// daemon on the same data dir still reports the queued jobs.
#[test]
fn queued_jobs_survive_a_daemon_restart() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let mut first = Daemon::spawn(temp.path());

    sync(&first, &repo.root);
    repo.bump_version("3.0.0");
    let second_sync = sync(&first, &repo.root);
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

// ---------------------------------------------------------------------------
// S15: the Engram reader trigger runs after each successful sync
// ---------------------------------------------------------------------------

/// Compact Engram search preview (the local mock's body), scoped to `project`.
fn engram_search_body(project: &str) -> String {
    format!(
        r#"{{"results":[
  {{"id":4,"sync_id":"obs-4","title":"SQLite WAL decided","type":"decision",
   "state":"active","scope":"project","project":"{project}","pinned":true,
   "preview":"WAL mode chosen for the store","truncated":false}}
]}}"#
    )
}

/// Seed the D15 active Engram binding promotion requires (`engram` project ↔
/// canonical scope). The table is fail-closed, so a promotion without it is
/// refused.
fn bind_engram_project(daemon: &Daemon, scope: &str, project: &str) {
    let conn = store(daemon);
    conn.execute(
        "INSERT OR IGNORE INTO mq_scopes (scope_id, owner_user_id, visibility_policy, sync_policy)
         VALUES (?1, 'local-user', 'scope-local', 'none')",
        [scope],
    )
    .expect("insert the scope row");
    conn.execute(
        "INSERT INTO mq_scope_bindings (scope_id, scope_kind, external_project, binding_state)
         VALUES (?1, 'engram', ?2, 'active')",
        rusqlite::params![scope, project],
    )
    .expect("insert the active engram binding");
}

/// S15 rule: `/sync` runs the promotion after the orphan sweep, so one compact
/// search hit lands in `mq_episode_refs` (identity sync id + scope), the
/// response reports the run (`timings.engram_promote_ms` + promoted count) and
/// `/status` sees `last_run_at`. A second sync re-promotes the same row.
#[test]
fn sync_triggers_engram_promotion_and_records_the_run() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let scope = ScopeId::from_identity("fixture", "/work/fixture");
    let project = scope.project().to_owned();
    let mock_port = start_json_mock(200, engram_search_body(&project));
    let daemon = Daemon::spawn_with_engram(temp.path(), &format!("http://127.0.0.1:{mock_port}"));
    bind_engram_project(&daemon, &scope.to_string(), &project);

    let report = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": scope.to_string()}),
    ));
    assert_eq!(report["engram_promote"]["candidates"], 1, "{report}");
    assert_eq!(report["engram_promote"]["promoted"], 1, "{report}");
    assert!(
        report["timings"]["engram_promote_ms"].as_f64().is_some(),
        "the promotion phase is timed: {report}"
    );

    let conn = store(&daemon);
    let row: (String, String, String) = conn
        .query_row(
            "SELECT engram_sync_id, engram_project, what FROM mq_episode_refs WHERE scope_id = ?1",
            [scope.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the promoted episode ref");
    assert_eq!(row.0, "obs-4");
    assert_eq!(row.1, "fixture");
    assert_eq!(row.2, "SQLite WAL decided");

    let status = expect_ok(daemon.get(&format!("/status?scope={scope}")));
    assert!(
        status["engram"]["last_run_at"].as_str().is_some_and(|at| !at.is_empty()),
        "a successful run advances last_run_at: {status}"
    );

    // Idempotent: the table's own identity (sync id + scope) keeps one row.
    let again = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": scope.to_string()}),
    ));
    assert_eq!(again["engram_promote"]["promoted"], 1, "{again}");
    let rows: i64 = store(&daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_episode_refs WHERE scope_id = ?1",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count episode refs");
    assert_eq!(rows, 1, "one row after two runs");
}

/// S15 rule (offline-safe): with Engram unreachable the sync still answers 200
/// with its sweep + promotion fields, the promotion reports no hits and logs one
/// line, and `last_run_at` does not advance past the failed attempt.
#[test]
fn sync_survives_offline_engram_and_keeps_last_run_at_unset() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let scope = ScopeId::from_identity("fixture", "/work/fixture");
    let daemon = Daemon::spawn_with_engram(temp.path(), "http://127.0.0.1:1");

    let report = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": scope.to_string()}),
    ));
    assert_eq!(report["engram_promote"]["candidates"], 0, "{report}");
    assert_eq!(report["engram_promote"]["promoted"], 0, "{report}");
    assert!(
        report["engram_promote"]["note"]
            .as_str()
            .is_some_and(|note| note.contains("offline")),
        "the degrade is reported: {report}"
    );
    assert!(report["orphan_sweep"].is_object(), "the sweep still runs: {report}");
    assert!(
        report["timings"]["engram_promote_ms"].as_f64().is_some(),
        "{report}"
    );

    let status = expect_ok(daemon.get(&format!("/status?scope={scope}")));
    assert!(
        status["engram"]["last_run_at"].is_null(),
        "a failed run never advances last_run_at: {status}"
    );

    let log = std::fs::read_to_string(temp.path().join("mnemora.log")).expect("read the daemon log");
    assert!(
        log.lines()
            .any(|line| line.contains("engram promotion skipped") && line.contains("offline")),
        "one log line records the degrade: {log}"
    );
}

// ---------------------------------------------------------------------------
// U4: the orphan warning only counts refs that are in neither live class
// ---------------------------------------------------------------------------

/// `mnemora doctor` payload for `daemon`'s store, resolved from `cwd` (the CLI
/// mirrors the daemon's scope resolution, and `/doctor` describes the daemon's
/// own cwd scope — so the fixture scope is resolved from the fixture root).
fn doctor_json(daemon: &Daemon, cwd: &Path) -> Value {
    let output = std::process::Command::new(common::BIN)
        .arg("doctor")
        .arg("--data-dir")
        .arg(&daemon.data_dir)
        .arg("--json")
        .current_dir(cwd)
        .output()
        .expect("run mnemora doctor --json");
    assert!(
        output.status.success(),
        "doctor exits 0 when no check fails: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("doctor payload is JSON")
}

fn doctor_check<'a>(payload: &'a Value, name: &str) -> &'a Value {
    payload["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("check {name} present: {payload}"))
}

/// U4 rule: a promoted episode ref guarded by a pending review candidate is
/// *in review*, not a system orphan — `orphan_refs` counts only refs that are
/// neither cited by a live fact nor waiting on a decision (class (c)), so the
/// promoted observations become visible, curable material instead of a
/// `evidence_orphan` warning. Nothing is deleted: the ref, its candidate and
/// the true orphan all stay.
#[test]
fn doctor_orphan_refs_counts_only_refs_that_are_neither_cited_nor_in_review() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let scope = engine::scope::resolve(
        &repo.root,
        &engine::scope::ConfigBindings::empty(),
        None,
    )
    .expect("resolve the fixture scope");
    let project = scope.project().to_owned();
    let mock_port = start_json_mock(200, engram_search_body(&project));
    let daemon = Daemon::spawn_with_engram(temp.path(), &format!("http://127.0.0.1:{mock_port}"));
    bind_engram_project(&daemon, &scope.to_string(), &project);

    let report = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": scope.to_string()}),
    ));
    assert_eq!(report["engram_promote"]["promoted"], 1, "{report}");

    // The promotion put the ref in review (U4), and no fact was written.
    let conn = store(&daemon);
    let (kind, status, proposed_a): (String, String, String) = conn
        .query_row(
            "SELECT kind, status, proposed_a FROM mq_review_candidates WHERE scope_id = ?1",
            [scope.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("the promotion candidate");
    assert_eq!(kind, "fact_revalidation");
    assert_eq!(status, "pending");
    assert_eq!(proposed_a, "obs-4");
    let facts: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mq_facts WHERE scope_id = (SELECT id FROM mq_scopes WHERE scope_id = ?1)",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count facts");
    assert_eq!(facts, 0, "candidates only: no auto fact (D8/D25)");

    // One more ref nobody cites and nothing proposes: the real evidence orphan.
    conn.execute(
        "INSERT INTO mq_episode_refs (scope_id, engram_observation_id, engram_sync_id, engram_project)
         VALUES (?1, 99, 'obs-99', ?2)",
        rusqlite::params![scope.to_string(), project],
    )
    .expect("seed an uncited, unproposed ref");

    let payload = doctor_json(&daemon, &repo.root);
    let orphan = doctor_check(&payload, "orphan_refs");
    assert_eq!(orphan["status"], "warn", "{payload}");
    let detail = orphan["detail"].as_str().expect("orphan detail");
    assert!(
        detail.starts_with("1 "),
        "only the ref with no candidate is an orphan (2 refs, 1 in review): {detail}"
    );

    // A second sync neither duplicates the candidate nor moves the count.
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": scope.to_string()}),
    ));
    let candidates: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM mq_review_candidates WHERE scope_id = ?1",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count candidates");
    assert_eq!(candidates, 1, "idempotent on the same engram_sync_id");
    assert_eq!(count_episode_refs(&conn, &scope), 2, "nothing is deleted");
    let again = doctor_json(&daemon, &repo.root);
    assert!(
        doctor_check(&again, "orphan_refs")["detail"]
            .as_str()
            .is_some_and(|detail| detail.starts_with("1 ")),
        "{again}"
    );
}

fn count_episode_refs(conn: &Connection, scope: &ScopeId) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM mq_episode_refs WHERE scope_id = ?1",
        [scope.to_string()],
        |row| row.get(0),
    )
    .expect("count episode refs")
}

// ---------------------------------------------------------------------------
// S4: release-notes ingestion is a stage of the ONE sync tool (never a new one)
// ---------------------------------------------------------------------------

/// keep-a-changelog fixture whose latest block equals the fixture manifest's
/// `left-pad` version (`1.3.0`). Block extents are asserted literally:
/// `1.3.0` runs lines 1-3 with one bullet, `1.2.0` lines 5-6 with one bullet.
const CHANGELOG_MATCHING: &str = "\
## [1.3.0] - 2024-02-01
### Added
- left pad helper

## [1.2.0] - 2024-01-01
- older release
";

/// A nested changelog naming a version far above every adoption: ingested it
/// would drift, so a `drift_candidates` of zero also proves it was not read.
const CHANGELOG_NESTED: &str = "\
## [9.9.9] - 2030-01-01
- nested release

## [9.9.8] - 2029-01-01
- nested release

## [9.9.7] - 2028-01-01
- nested release
";

/// Bullet count of the budget fixture's body (one version block, huge body).
const BULK_BODY_BULLETS: usize = 4000;

/// Canonical scope of one filesystem root: the same resolution `/sync` uses for
/// a named root and `mnemora doctor` uses for its cwd, so a test can name the
/// scope it inspects.
fn root_scope(root: &Path) -> ScopeId {
    engine::scope::resolve(root, &engine::scope::ConfigBindings::empty(), None)
        .expect("resolve the fixture scope")
}

/// Stored changelog version rows of one scope as
/// `(uri, version, line_start, line_end, body_bullets)`, in file order.
fn stored_changelog_versions(daemon: &Daemon, scope: &ScopeId) -> Vec<(String, String, i64, i64, i64)> {
    let conn = store(daemon);
    let mut statement = conn
        .prepare(
            "SELECT s.uri, v.version_label, v.line_start, v.line_end, v.body_bullets
             FROM mq_source_versions v
             JOIN mq_sources s ON s.id = v.source_id
             WHERE s.scope_id = (SELECT id FROM mq_scopes WHERE scope_id = ?1)
               AND s.source_type = 'changelog'
             ORDER BY s.uri, v.id",
        )
        .expect("prepare the stored changelog query");
    statement
        .query_map([scope.to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })
        .expect("query the stored changelog rows")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read the stored changelog rows")
}

/// How many `mq_sources` observations of a changelog file the scope holds.
fn changelog_source_count(daemon: &Daemon, scope: &ScopeId) -> i64 {
    store(daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_sources
             WHERE scope_id = (SELECT id FROM mq_scopes WHERE scope_id = ?1)
               AND source_type = 'changelog'",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count the changelog source rows")
}

/// Pending review candidates of one scope (the queue the drift coupling feeds).
fn pending_candidate_count(daemon: &Daemon, scope: &ScopeId) -> i64 {
    store(daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_review_candidates WHERE scope_id = ?1 AND status = 'pending'",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count the pending candidates")
}

/// The `/summary` release-notes counter of one scope.
fn release_notes(daemon: &Daemon, scope: &ScopeId) -> Value {
    let summary = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&scope.to_string()))));
    summary["release_notes"].clone()
}

/// `/sync` one fixture root into `scope`.
fn sync_scope(daemon: &Daemon, root: &Path, scope: &ScopeId) -> Value {
    expect_ok(daemon.post(
        "/sync",
        json!({"root": root.to_string_lossy(), "scope": scope.to_string()}),
    ))
}

/// S4 (i): a root `CHANGELOG.md` is ingested by `/sync` in the same run that
/// syncs the manifest, so the version blocks land with their S2 provenance
/// (file path + line range + body count) and the `/summary` counter reports the
/// file and its versions. The latest version equals the adopted `left-pad`
/// version, so S3's match arm raises no candidate.
#[test]
fn sync_ingests_the_root_changelog_and_the_summary_counts_its_versions() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    std::fs::write(repo.root.join("CHANGELOG.md"), CHANGELOG_MATCHING)
        .expect("write the fixture changelog");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    let report = sync_scope(&daemon, &repo.root, &scope);
    assert_eq!(report["manifest_count"], 1, "the manifest stage is untouched: {report}");

    assert_eq!(
        stored_changelog_versions(&daemon, &scope),
        vec![
            ("CHANGELOG.md".to_owned(), "1.3.0".to_owned(), 1, 3, 1),
            ("CHANGELOG.md".to_owned(), "1.2.0".to_owned(), 5, 6, 1),
        ],
        "the version rows carry the documented provenance"
    );

    let counter = release_notes(&daemon, &scope);
    assert_eq!(counter["files_seen"], 1, "{counter}");
    assert_eq!(counter["versions_found"], 2, "{counter}");
    assert_eq!(
        counter["drift_candidates"], 0,
        "1.3.0 is the adopted left-pad version, so nothing drifted: {counter}"
    );
    assert_eq!(
        pending_candidate_count(&daemon, &scope),
        0,
        "a confirmed adoption is freshness OK, never a candidate"
    );
}

/// S1 dogfood (round `v1.3-dogfood`): the stage reads THIS repository's own
/// root `CHANGELOG.md` — the document that describes the stage — with no
/// special case, and the `/summary` counter reports the versions it finds. The
/// fixture repo adopts `left-pad@1.3.0`, which is our own current release, so
/// the coupling confirms it instead of drifting: the self-ingestion is a normal
/// ingestion.
#[test]
fn the_roots_own_changelog_is_dogfooded_by_the_release_notes_stage() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    std::fs::write(repo.root.join("CHANGELOG.md"), include_str!("../../../CHANGELOG.md"))
        .expect("write our own changelog into the fixture root");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    sync_scope(&daemon, &repo.root, &scope);

    let counter = release_notes(&daemon, &scope);
    assert_eq!(counter["files_seen"], 1, "{counter}");
    assert_eq!(
        counter["versions_found"], 10,
        "Unreleased + 1.8.0 + 1.7.0 + 1.6.0 + 1.5.1 + 1.5.0 + 1.4.0 + 1.3.0 + 1.2.0 + 1.0.0: {counter}"
    );
    assert_eq!(
        counter["drift_candidates"], 1,
        "across the shipped versions, 1.4.0 exceeds every adoption our fixture records: {counter}"
    );
    let stored: Vec<(String, i64)> = stored_changelog_versions(&daemon, &scope)
        .into_iter()
        .map(|(path, version, _, _, _)| (version, path.len() as i64))
        .collect();
    assert_eq!(stored.len(), 10, "one provenance row per block: {stored:?}");
}

/// S4 (ii): a changelog with no adoption to match still stores its versions and
/// drifts nothing — an unversioned or unmatched file is not an error.
#[test]
fn a_changelog_without_matching_adoptions_stores_versions_and_drifts_nothing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("bare");
    std::fs::create_dir_all(root.join("src")).expect("create the fixture src dir");
    std::fs::write(
        root.join("src/lib.ts"),
        "export function solo(x: number): number { return x; }\n",
    )
    .expect("write a source");
    std::fs::write(root.join("CHANGELOG.md"), CHANGELOG_MATCHING)
        .expect("write the fixture changelog");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&root);

    let report = sync_scope(&daemon, &root, &scope);
    assert_eq!(report["manifest_count"], 0, "the fixture ships no manifest: {report}");
    assert_eq!(stored_changelog_versions(&daemon, &scope).len(), 2, "{report}");

    let counter = release_notes(&daemon, &scope);
    assert_eq!(counter["files_seen"], 1, "{counter}");
    assert_eq!(counter["versions_found"], 2, "{counter}");
    assert_eq!(counter["drift_candidates"], 0, "no adoption, no drift: {counter}");
    assert_eq!(pending_candidate_count(&daemon, &scope), 0, "{counter}");
}

/// S5 idempotency pin: re-syncing the same changelog content writes no new
/// version row and no new source observation, and every counter stays honest
/// (a re-parse reports the same file and the same versions).
#[test]
fn re_syncing_the_same_changelog_adds_no_version_row_and_keeps_the_counter_honest() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    std::fs::write(repo.root.join("CHANGELOG.md"), CHANGELOG_MATCHING)
        .expect("write the fixture changelog");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    sync_scope(&daemon, &repo.root, &scope);
    let rows_before = stored_changelog_versions(&daemon, &scope);
    let counter_before = release_notes(&daemon, &scope);
    assert_eq!(rows_before.len(), 2, "{counter_before}");

    let again = sync_scope(&daemon, &repo.root, &scope);
    assert_eq!(again["manifest_count"], 1, "{again}");
    assert_eq!(
        stored_changelog_versions(&daemon, &scope),
        rows_before,
        "the same content inserts zero version rows (S5 pin)"
    );
    assert_eq!(
        changelog_source_count(&daemon, &scope),
        1,
        "the same content keeps one changelog observation"
    );
    assert_eq!(
        release_notes(&daemon, &scope),
        counter_before,
        "the counter reports the same file and versions after a re-sync"
    );
    assert_eq!(pending_candidate_count(&daemon, &scope), 0, "and no duplicate candidate");
}

/// S1 scope pin (root-level only, not recursive): a `CHANGELOG.md` below the
/// repo root is never ingested, so it neither lands a version row nor drifts the
/// adoptions — while the root file of the same repo is ingested.
#[test]
fn a_nested_changelog_is_not_ingested() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    std::fs::write(repo.root.join("CHANGELOG.md"), CHANGELOG_MATCHING)
        .expect("write the root changelog");
    let nested = repo.root.join("sub").join("dir");
    std::fs::create_dir_all(&nested).expect("create the nested fixture dir");
    std::fs::write(nested.join("CHANGELOG.md"), CHANGELOG_NESTED)
        .expect("write the nested changelog");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    sync_scope(&daemon, &repo.root, &scope);

    let rows = stored_changelog_versions(&daemon, &scope);
    assert_eq!(rows.len(), 2, "only the two root blocks landed: {rows:?}");
    assert!(
        rows.iter().all(|(uri, ..)| uri == "CHANGELOG.md"),
        "no nested path is ingested: {rows:?}"
    );
    let counter = release_notes(&daemon, &scope);
    assert_eq!(counter["files_seen"], 1, "{counter}");
    assert_eq!(counter["versions_found"], 2, "{counter}");
    assert_eq!(
        counter["drift_candidates"], 0,
        "9.9.9 would drift every adoption, so reading the nested file would show: {counter}"
    );
}

/// D28 budget rule: a changelog with a huge body is COUNTED, never carried. The
/// `/sync` answer and the `/summary` counter stay counters (no body text, both
/// well inside the documented response byte bound), while the stored block keeps
/// the line range and the bullet count that describe it.
#[test]
fn a_huge_changelog_body_does_not_blow_the_sync_payload() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let mut content = String::from("## [1.3.0] - 2024-02-01\n");
    for index in 0..BULK_BODY_BULLETS {
        content.push_str(&format!("- release note body line {index} of a very long changelog\n"));
    }
    std::fs::write(repo.root.join("CHANGELOG.md"), &content).expect("write the huge changelog");
    assert!(content.len() > 100 * 1024, "the fixture body is genuinely large");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    let report = sync_scope(&daemon, &repo.root, &scope);
    let encoded = serde_json::to_vec(&report).expect("encode the sync answer");
    assert!(
        encoded.len() <= 8192,
        "the sync answer stays a counter payload: {} bytes",
        encoded.len()
    );
    assert!(
        !String::from_utf8_lossy(&encoded).contains("release note body line"),
        "no changelog body text is echoed: {report}"
    );

    let summary = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&scope.to_string()))));
    let summary_bytes = serde_json::to_vec(&summary).expect("encode the summary");
    assert!(
        summary_bytes.len() <= 8192,
        "the summary stays a counter payload: {} bytes",
        summary_bytes.len()
    );
    assert!(
        !String::from_utf8_lossy(&summary_bytes).contains("release note body line"),
        "no changelog body text reaches /summary: {summary}"
    );
    assert_eq!(summary["release_notes"]["versions_found"], 1, "{summary}");

    let rows = stored_changelog_versions(&daemon, &scope);
    assert_eq!(
        rows,
        vec![(
            "CHANGELOG.md".to_owned(),
            "1.3.0".to_owned(),
            1,
            1 + BULK_BODY_BULLETS as i64,
            BULK_BODY_BULLETS as i64,
        )],
        "the block is described by its line range and bullet count, not by its text"
    );
}

/// S4 doctor surface: `mnemora doctor` reports the last changelog parse status
/// as one check row in the existing per-stage convention — the file, how many
/// versions it found and its content hash — and stays `ok` (a release-notes file
/// is not a health problem) both before any ingest and after one.
#[test]
fn doctor_reports_the_last_changelog_parse_status() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    std::fs::write(repo.root.join("CHANGELOG.md"), CHANGELOG_MATCHING)
        .expect("write the fixture changelog");
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    let idle = doctor_json(&daemon, &repo.root);
    let before = doctor_check(&idle, "changelog_parse");
    assert_eq!(before["status"], "ok", "nothing parsed yet is not a warning: {idle}");
    assert!(
        before["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("no release-notes file")),
        "{before}"
    );

    sync_scope(&daemon, &repo.root, &scope);

    let payload = doctor_json(&daemon, &repo.root);
    let check = doctor_check(&payload, "changelog_parse");
    assert_eq!(check["status"], "ok", "{payload}");
    let detail = check["detail"].as_str().expect("changelog detail");
    assert!(detail.contains("CHANGELOG.md"), "{detail}");
    assert!(detail.contains("2 version"), "the version count is reported: {detail}");
    let hash: String = store(&daemon)
        .query_row(
            "SELECT content_hash FROM mq_sources
             WHERE scope_id = (SELECT id FROM mq_scopes WHERE scope_id = ?1)
               AND source_type = 'changelog'",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("read the stored changelog hash");
    assert!(detail.contains(&hash), "the last file hash is reported: {detail}");
}

/// PRESERVE pin: a repo with no release-notes file keeps the empty counter and
/// invents no bookkeeping row — a sync over a repo without changelogs writes
/// exactly what it wrote before the stage existed.
#[test]
fn sync_without_a_release_notes_file_reports_an_empty_counter() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    let scope = root_scope(&repo.root);

    sync_scope(&daemon, &repo.root, &scope);

    let counter = release_notes(&daemon, &scope);
    assert_eq!(counter["files_seen"], 0, "{counter}");
    assert_eq!(counter["versions_found"], 0, "{counter}");
    assert_eq!(counter["drift_candidates"], 0, "{counter}");
    let state_rows: i64 = store(&daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_reader_state WHERE scope_id = ?1 AND \"key\" = 'changelog'",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count the changelog status rows");
    assert_eq!(state_rows, 0, "no changelog, no status row");
}
