//! HTTP endpoint acceptance tests (task T12; frozen T9 endpoint map).
//!
//! Each test names the contract rule it covers; every daemon runs from a temp
//! data dir on an ephemeral loopback port.

mod common;

use std::collections::BTreeSet;
use std::thread;

use common::{Daemon, MiniRepo, expect_ok, request, urlencode};
use serde_json::{Value, json};

fn capture_fact(daemon: &Daemon, payload: Value) -> Value {
    expect_ok(daemon.post("/capture", payload))
}

/// A fact citing two sources in payload order (`src/a.rs`, then `src/b.rs`),
/// each uri costing one estimated token: the fixture the provenance budget
/// tests need on both sides of the budget.
fn capture_two_source_fact(daemon: &Daemon) -> i64 {
    let capture = capture_fact(
        daemon,
        json!({
            "anchors": [{"node": "Provenance Fixture", "predicate": "cites", "object": "two sources"}],
            "evidence": [
                {"source_type": "file", "uri": "src/a.rs", "locator": "L1", "excerpt": "first"},
                {"source_type": "file", "uri": "src/b.rs", "locator": "L2", "excerpt": "second"},
            ],
        }),
    );
    capture["fact_id"].as_i64().expect("fact_id")
}

/// (3) `/summary` carries the exact totals shape (knowledge aggregates the
/// widget renders) plus the T9 widget key aliases it reads.
#[test]
fn summary_totals_shape_matches_the_frozen_contract() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    capture_fact(
        &daemon,
        json!({
            "what": "summary fixture",
            "why": "shape test",
            "where": "tests/http.rs",
            "anchors": [{"node": "Summary Fixture", "predicate": "stores", "object": "facts"}],
            "evidence": [{"source_type": "file", "uri": "src/summary.rs", "locator": "L1", "excerpt": "facts"}],
        }),
    );

    let summary = expect_ok(daemon.get("/summary"));
    let scope = summary["scope"].as_str().expect("scope string");
    assert!(scope.contains('@'), "canonical <project>@<digest>: {scope}");

    let totals = summary["totals"].as_object().expect("totals object");
    let expected: BTreeSet<&str> = [
        "facts_total",
        "facts_unvalidated",
        "symbols_total",
        "by_lang",
        "stale_count",
        "pending_review",
        "pending_reviews_by_kind",
        "facts",
        "nodes",
        "edges",
        "sources",
        "pending_reviews",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        totals.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected,
        "totals shape: {}",
        summary["totals"]
    );
    assert_eq!(summary["totals"]["facts_total"], 1, "{summary}");
    assert_eq!(summary["totals"]["facts_unvalidated"], 1, "{summary}");
    assert_eq!(summary["totals"]["symbols_total"], 0, "{summary}");
    assert_eq!(summary["totals"]["by_lang"], json!({}), "{summary}");
    assert_eq!(summary["totals"]["stale_count"], 0, "{summary}");
    assert_eq!(summary["totals"]["pending_review"], 0, "{summary}");
    // T9 widget aliases (tools/typescript/src/widget.js reads these).
    assert_eq!(summary["totals"]["facts"], 1);
    assert_eq!(summary["totals"]["nodes"], 1);
    assert_eq!(summary["totals"]["edges"], 0);
    assert_eq!(summary["totals"]["sources"], 1);
    assert_eq!(summary["totals"]["pending_reviews"], 0);

    let last_sync = summary["last_sync"].as_object().expect("last_sync object");
    let expected: BTreeSet<&str> = ["ts", "files", "delta", "at", "age_seconds"].into_iter().collect();
    assert_eq!(
        last_sync.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected,
        "last_sync shape: {}",
        summary["last_sync"]
    );
    assert!(last_sync["ts"].is_null(), "no sync yet: {summary}");
    assert_eq!(last_sync["files"], 0);
    assert_eq!(last_sync["delta"], 0);
    assert!(last_sync["at"].is_null());
    assert!(last_sync["age_seconds"].is_null());
}

/// (4) `/capture` writes one fact + its evidence and is idempotent: replaying
/// the same payload returns the same fact with `dedup_outcome: duplicate` and
/// writes nothing.
#[test]
fn capture_creates_fact_and_evidence_then_dedupes_the_replay() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let payload = json!({
        "what": "capture contract",
        "why": "dedupe test",
        "where": "tests/http.rs",
        "anchors": [{"node": "Dedup Fixture", "predicate": "uses", "object": "FTS5 trigram"}],
        "evidence": [{"source_type": "file", "uri": "src/dedup.ts", "locator": "L10", "excerpt": "FTS5 trigram"}],
    });

    let first = capture_fact(&daemon, payload.clone());
    assert_eq!(first["counts_written"], 1, "{first}");
    assert_eq!(first["dedup_outcome"], "created", "{first}");
    assert_eq!(first["created"], true, "{first}");
    assert_eq!(first["class"], "complementary", "{first}");
    let fact_id = first["fact_id"].as_i64().expect("fact_id");

    let second = capture_fact(&daemon, payload);
    assert_eq!(second["fact_id"], fact_id, "same stored fact: {second}");
    assert_eq!(second["counts_written"], 0, "{second}");
    assert_eq!(second["dedup_outcome"], "duplicate", "{second}");
    assert_eq!(second["created"], false, "{second}");

    // The fact has exactly one evidence row, and it is the created_by source.
    let trace = expect_ok(daemon.get(&format!("/trace/{fact_id}")));
    let evidences = trace["evidences"].as_array().expect("evidences");
    assert_eq!(evidences.len(), 1, "{trace}");
    assert_eq!(evidences[0]["role"], "created_by");
    assert_eq!(evidences[0]["state"], "present");

    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(summary["totals"]["facts_total"], 1, "no duplicate fact row");
    assert_eq!(summary["totals"]["sources"], 1, "no duplicate source row");
}

/// (5) `/link` authors one bridge edge; re-linking the same triple is a no-op
/// on the UNIQUE(source,target,kind) identity and still reports one edge.
#[test]
fn link_is_idempotent_on_the_bridge_identity() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let body = json!({
        "from_node": "Bridge Source",
        "to_node": "Bridge Target",
        "kind": "implemented_as",
        "note": "sole bridge author",
    });

    let first = expect_ok(daemon.post("/link", body.clone()));
    assert_eq!(first["bridge_edges"], 1, "{first}");
    assert_eq!(first["created"], true, "{first}");
    let edge_id = first["edge_id"].as_i64().expect("edge id");

    let second = expect_ok(daemon.post("/link", body));
    assert_eq!(second["edge_id"], edge_id, "UNIQUE dedup kept the row: {second}");
    assert_eq!(second["bridge_edges"], 1, "{second}");
    assert_eq!(second["created"], false, "{second}");
    assert_eq!(second["from_node_id"], first["from_node_id"]);
    assert_eq!(second["to_node_id"], first["to_node_id"]);

    // The frozen bridge vocabulary is enforced.
    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": "Bridge Source", "to_node": "Bridge Target", "kind": "likes"}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("bridge")),
        "{error}"
    );
}

/// (6) `/search` returns preview-only rows inside the default budget and marks
/// truncation when more rows matched than the page carries.
#[test]
fn search_pages_preview_rows_and_reports_truncation() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    for index in 0..100 {
        capture_fact(
            &daemon,
            json!({
                "text": format!("trigram marker number {index}"),
                "predicate": format!("rel_{index}"),
            }),
        );
    }

    let report = expect_ok(daemon.get(&format!("/search?q={}", urlencode("trigram marker"))));
    let rows = report["rows"].as_array().expect("rows");
    assert!(!rows.is_empty(), "{report}");
    assert!(rows.len() <= 25, "default row budget: {} rows", rows.len());
    assert_eq!(report["truncated"], true, "100 matches > one page: {report}");
    assert!(
        report["bytes"].as_u64().expect("bytes") <= 8192,
        "default byte budget: {report}"
    );
    for row in rows {
        let keys: BTreeSet<&str> = row
            .as_object()
            .expect("row object")
            .keys()
            .map(String::as_str)
            .collect();
        let expected: BTreeSet<&str> = [
            "id", "kind", "kind_label", "label", "preview", "title", "score", "truncated",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected, "row shape: {row}");
        assert!(row["preview"].as_str().expect("preview").chars().count() <= 160);
        assert_eq!(row["preview"], row["label"], "preview is the only text");
    }
}

/// (6b) S1 + S5 (hindsight RE doc §4.8 / §9.2-1, HSI-004): the `[retrieval]
/// max_tokens` budget is spent on the real `quipu_search` surface, so a zero
/// token budget answers with **no facts** — an explicit budget verdict, not
/// "nothing matched" — while the same corpus searched with the shipped budget
/// still returns rows. Both daemons get their own `HOME`, so the machine's real
/// `~/.mnemora/config.toml` cannot decide the assertion.
#[test]
fn search_honors_the_configured_token_budget() {
    let home = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(home.path().join(".mnemora")).expect("config dir");
    std::fs::write(
        home.path().join(".mnemora").join("config.toml"),
        "[retrieval]\nmax_tokens = 0\n",
    )
    .expect("write config");
    let capped = Daemon::spawn_with_home(home.path());
    for index in 0..3 {
        capture_fact(
            &capped,
            json!({
                "text": format!("trigram marker number {index}"),
                "predicate": format!("rel_{index}"),
            }),
        );
    }
    let report = expect_ok(capped.get(&format!("/search?q={}", urlencode("trigram marker"))));
    assert_eq!(
        report["rows"],
        json!([]),
        "a zero token budget is \"no facts\": {report}"
    );
    assert_eq!(
        report["truncated"], true,
        "the query matched and nothing was shown: {report}"
    );
    assert_eq!(report["bytes"], 2, "the empty payload: {report}");
    assert_eq!(
        report["tokens"], 0,
        "a page carrying no facts cost no tokens: {report}"
    );

    // Control: the same corpus and query with no config file in `HOME` returns
    // the facts, so the empty answer above is the budget and not the fixture.
    let plain_home = tempfile::tempdir().expect("temp dir");
    let plain = Daemon::spawn_with_home(plain_home.path());
    for index in 0..3 {
        capture_fact(
            &plain,
            json!({
                "text": format!("trigram marker number {index}"),
                "predicate": format!("rel_{index}"),
            }),
        );
    }
    let report = expect_ok(plain.get(&format!("/search?q={}", urlencode("trigram marker"))));
    assert_eq!(
        report["rows"].as_array().map(Vec::len),
        Some(3),
        "the shipped budget returns the matching facts: {report}"
    );
    assert_eq!(report["truncated"], false, "every match fitted: {report}");
    assert!(
        report["tokens"].as_u64().is_some_and(|tokens| tokens > 0),
        "the shipped budget reports what the page cost: {report}"
    );
}

/// (6c) S1 + S5 (hindsight RE doc §9.2-1, HSI-003): `/search` reports what its
/// page cost in estimated tokens **next to** — never instead of — the D28-P5
/// byte/row ceiling the daemon has always answered with. `HOME` is the test's
/// own empty dir, so no machine config can decide the assertion.
#[test]
fn search_reports_the_token_cost_of_the_page() {
    let home = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn_with_home(home.path());
    for index in 0..3 {
        capture_fact(
            &daemon,
            json!({
                "text": format!("trigram marker number {index}"),
                "predicate": format!("rel_{index}"),
            }),
        );
    }

    let report = expect_ok(daemon.get(&format!("/search?q={}", urlencode("trigram marker"))));
    let rows = report["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 3, "the shipped budget returns the matches: {report}");
    assert!(
        report["tokens"].as_u64().is_some_and(|tokens| tokens > 0),
        "the page reports its cost in estimated tokens: {report}"
    );

    // The D28-P5 primary budget fields stay exactly what they always were.
    assert_eq!(report["truncated"], false, "{report}");
    assert_eq!(report["max_bytes"], 8192, "{report}");
    assert_eq!(report["max_rows"], 25, "{report}");
    assert!(
        report["bytes"].as_u64().is_some_and(|bytes| bytes > 2),
        "the payload is measured, not estimated: {report}"
    );
}

/// (7) `/trace/{id}` mirrors the engine `TraceReport` (verdict present) and
/// answers 404 for an unknown id.
#[test]
fn trace_mirrors_the_engine_report_and_404s_unknown_ids() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let capture = capture_fact(
        &daemon,
        json!({
            "anchors": [{"node": "Trace Fixture", "predicate": "checks", "object": "verdict"}],
            "evidence": [{"source_type": "file", "uri": "src/trace.rs", "locator": "L1", "excerpt": "verdict"}],
        }),
    );
    let fact_id = capture["fact_id"].as_i64().expect("fact_id");

    let trace = expect_ok(daemon.get(&format!("/trace/{fact_id}")));
    assert_eq!(trace["fact_id"], fact_id);
    assert_eq!(trace["predicate"], "checks");
    assert_eq!(trace["verdict"], "active", "{trace}");
    assert_eq!(trace["reason"], "active", "{trace}");
    assert_eq!(trace["evidences"].as_array().expect("evidences").len(), 1);
    assert!(trace["bridge"].as_array().is_some(), "bridge array present");
    assert!(trace["recorded_at"].as_str().is_some_and(|stamp| !stamp.is_empty()));

    let (status, error) = daemon.get("/trace/999999");
    assert_eq!(status, 404, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("not found")),
        "{error}"
    );
}

/// (7b) S2 (hindsight RE doc §9.2-2, HSI-006): `/trace/{id}` carries the
/// budgeted provenance map — the resolved references, what the budget omitted,
/// what does not exist, what the map cost and whether it was cut. `HOME` is the
/// test's own, so `[retrieval] provenance_max_tokens` decides the assertion.
#[test]
fn trace_exposes_the_budgeted_provenance_map() {
    let home = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir_all(home.path().join(".mnemora")).expect("config dir");
    std::fs::write(
        home.path().join(".mnemora").join("config.toml"),
        "[retrieval]\nprovenance_max_tokens = 1\n",
    )
    .expect("write config");
    let capped = Daemon::spawn_with_home(home.path());
    let fact_id = capture_two_source_fact(&capped);

    let trace = expect_ok(capped.get(&format!("/trace/{fact_id}")));
    let provenance = trace["provenance"].as_object().expect("provenance object");
    let expected: BTreeSet<&str> = ["entries", "omitted", "missing", "tokens", "truncated"]
        .into_iter()
        .collect();
    assert_eq!(
        provenance.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        expected,
        "provenance shape: {trace}"
    );

    let entries = provenance["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "one token carries one reference: {trace}");
    assert_eq!(entries[0]["uri"], "src/a.rs", "reference order: {trace}");
    assert_eq!(entries[0]["tokens"], 1, "the entry's own cost: {trace}");
    assert!(entries[0]["source_id"].as_i64().is_some(), "{trace}");
    assert_eq!(
        provenance["omitted"].as_array().map(Vec::len),
        Some(1),
        "the second reference did not fit: {trace}"
    );
    assert!(
        provenance["omitted"][0].as_i64().is_some(),
        "an omitted reference is an id: {trace}"
    );
    assert_eq!(provenance["missing"], json!([]), "no dangling reference: {trace}");
    assert_eq!(provenance["tokens"], 1, "what the map cost: {trace}");
    assert_eq!(
        provenance["truncated"], true,
        "the budget discarded a reference: {trace}"
    );

    // Control: the shipped budget carries both references, so the omission
    // above is the budget and not the fixture.
    let plain_home = tempfile::tempdir().expect("temp dir");
    let plain = Daemon::spawn_with_home(plain_home.path());
    let fact_id = capture_two_source_fact(&plain);
    let trace = expect_ok(plain.get(&format!("/trace/{fact_id}")));
    let provenance = &trace["provenance"];
    assert_eq!(
        provenance["entries"].as_array().map(Vec::len),
        Some(2),
        "both references fit the shipped budget: {trace}"
    );
    assert_eq!(provenance["omitted"], json!([]), "{trace}");
    assert_eq!(provenance["truncated"], false, "{trace}");
    assert_eq!(provenance["tokens"], 2, "{trace}");
}

/// (8) `/graph/query` respects the traversal depth cap (engine default 2).
#[test]
fn graph_query_respects_the_depth_cap() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let first = expect_ok(daemon.post(
        "/link",
        json!({"from_node": "Chain A", "to_node": "Chain B", "kind": "justifies"}),
    ));
    let second = expect_ok(daemon.post(
        "/link",
        json!({"from_node": "Chain B", "to_node": "Chain C", "kind": "justifies"}),
    ));
    let third = expect_ok(daemon.post(
        "/link",
        json!({"from_node": "Chain C", "to_node": "Chain D", "kind": "justifies"}),
    ));

    let anchor = first["from_node_id"].as_i64().expect("anchor id");
    let level_two = second["to_node_id"].as_i64().expect("level two");
    let level_three = third["to_node_id"].as_i64().expect("level three");

    let report = expect_ok(daemon.get(&format!("/graph/query?node={anchor}&depth=99")));
    assert_eq!(report["depth"], 2, "depth clamp: {report}");
    let rows = report["rows"].as_array().expect("rows");
    assert!(
        rows.iter().all(|row| row["depth"].as_u64().unwrap_or(u64::MAX) <= 2),
        "rows beyond the cap: {report}"
    );
    let ids: BTreeSet<i64> = rows.iter().filter_map(|row| row["id"].as_i64()).collect();
    assert!(ids.contains(&level_two), "depth 2 node reached: {report}");
    assert!(!ids.contains(&level_three), "depth 3 node excluded: {report}");
}

/// (11) `/review` lists typed candidates and persists an approve decision
/// (`status=approved`, `decided_at` set).
#[test]
fn review_approves_a_fact_revalidation_candidate() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    capture_fact(
        &daemon,
        json!({"anchors": [{"node": "Review Service", "predicate": "listens_on", "object": "8080"}]}),
    );
    let contradictory = capture_fact(
        &daemon,
        json!({"anchors": [{"node": "Review Service", "predicate": "listens_on", "object": "9090"}]}),
    );
    assert_eq!(contradictory["class"], "contradictory", "{contradictory}");
    let candidate_id = contradictory["review_candidate_id"]
        .as_i64()
        .expect("a contradictory capture queues a candidate");

    let list = expect_ok(daemon.post("/review", json!({"kind": "fact_revalidation"})));
    let candidates = list["candidates"].as_array().expect("candidates");
    let candidate = candidates
        .iter()
        .find(|candidate| candidate["id"].as_i64() == Some(candidate_id))
        .expect("queued candidate is listed");
    assert_eq!(candidate["status"], "pending");
    assert_eq!(candidate["kind"], "fact_revalidation");

    let decided = expect_ok(daemon.post(
        "/review",
        json!({"kind": "fact_revalidation", "id": candidate_id, "decision": "approve"}),
    ));
    assert_eq!(decided["reviewed"], 1, "{decided}");
    assert_eq!(decided["candidate"]["status"], "approved", "{decided}");
    assert!(
        decided["candidate"]["decided_at"].as_str().is_some_and(|stamp| !stamp.is_empty()),
        "{decided}"
    );
    assert_eq!(decided["candidate"]["decided_by"], "reviewer");

    // T9 panel shape: {action:"accept", candidate_id} uses the same decision.
    let accepted = expect_ok(daemon.post(
        "/review",
        json!({"action": "accept", "candidate_id": candidate_id}),
    ));
    assert_eq!(accepted["reviewed"], 1, "{accepted}");
    assert_eq!(accepted["candidate"]["status"], "approved");
}

/// (12) 16 parallel `/health` + 4 parallel `/capture`: every request answers
/// 200 and the four writes land as four distinct facts.
#[test]
fn parallel_health_and_captures_stay_consistent() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let port = daemon.port;

    let mut handles = Vec::new();
    for _ in 0..16 {
        handles.push(thread::spawn(move || request(port, "GET", "/health", None)));
    }
    for index in 0..4 {
        handles.push(thread::spawn(move || {
            request(
                port,
                "POST",
                "/capture",
                Some(json!({
                    "text": format!("parallel fact {index}"),
                    "predicate": format!("parallel_{index}"),
                })),
            )
        }));
    }
    let results: Vec<(u16, Value)> = handles
        .into_iter()
        .map(|handle| handle.join().expect("worker thread"))
        .collect();
    for (status, body) in &results {
        assert_eq!(*status, 200, "under concurrency: {body}");
    }

    let fact_ids: BTreeSet<i64> = results
        .iter()
        .filter_map(|(_status, body)| body["fact_id"].as_i64())
        .collect();
    assert_eq!(fact_ids.len(), 4, "four distinct fact ids: {fact_ids:?}");

    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(summary["totals"]["facts_total"], 4, "no lost/duplicated facts");
}

/// (14) Unicode search works and preview truncation never splits a code point.
#[test]
fn unicode_search_and_utf8_safe_preview_truncation() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let text = format!("café ✅ {}", "✨".repeat(200));
    let capture = capture_fact(
        &daemon,
        json!({"text": text, "predicate": "unicode_fact"}),
    );
    let fact_id = capture["fact_id"].as_i64().expect("fact_id");

    let report = expect_ok(daemon.get(&format!("/search?q={}", urlencode("café"))));
    let rows = report["rows"].as_array().expect("rows");
    let row = rows
        .iter()
        .find(|row| row["id"].as_i64() == Some(fact_id) && row["kind"] == "fact")
        .unwrap_or_else(|| panic!("unicode fact found: {report}"));
    let preview = row["preview"].as_str().expect("preview string");
    assert_eq!(preview.chars().count(), 160, "char-safe preview width");
    assert!(preview.starts_with("café ✅"), "no byte slicing: {preview:?}");
    assert!(preview.is_char_boundary(preview.len()), "valid UTF-8 boundary");
    assert_eq!(row["truncated"], true, "{row}");
}

/// (15) `/metrics` answers aggregates — never raw rows — for the series a
/// `/sync` produced, honours `since`, caps the operation list and records the
/// per-request structured log line.
#[test]
fn metrics_reports_aggregates_after_a_sync_and_respects_since() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());

    let sync = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy()}),
    ));
    assert_eq!(sync["files_persisted"], 2, "{sync}");

    let report = expect_ok(daemon.get("/metrics"));
    let scope = report["scope"].as_str().expect("scope string");
    assert!(scope.contains('@'), "canonical <project>@<digest>: {scope}");
    let since = report["since"].as_str().expect("since echoed");
    assert!(since.ends_with('Z'), "RFC3339 UTC window start: {since}");
    let operations = report["operations"].as_array().expect("operations");
    assert!(
        operations.len() <= 40,
        "the operation list is bounded: {}",
        operations.len()
    );
    let find = |name: &str| operations.iter().find(|operation| operation["name"] == name).cloned();

    // Aggregates only: the documented keys, never a raw value list.
    let duration = find("sync.duration_ms").expect("sync.duration_ms was recorded");
    let keys: BTreeSet<&str> = duration
        .as_object()
        .expect("operation object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["name", "count", "avg", "p50", "p95", "max"].into_iter().collect(),
        "operation shape: {duration}"
    );
    assert!(
        duration["count"].as_i64().is_some_and(|count| count >= 1),
        "{duration}"
    );
    assert!(
        duration["avg"].as_f64().is_some_and(|avg| avg >= 0.0),
        "{duration}"
    );
    assert!(duration["p50"].as_f64().is_some_and(|p50| p50 >= 0.0), "{duration}");
    assert!(duration["p95"].as_f64().is_some_and(|p95| p95 >= 0.0), "{duration}");
    let files = find("sync.files").expect("sync.files was recorded");
    assert_eq!(files["max"].as_f64(), Some(2.0), "{files}");

    // Per-endpoint request timing (path normalised, no ids).
    assert!(
        find("request./sync.duration_ms").is_some(),
        "request duration per endpoint: {report}"
    );

    // `since` is honoured: a window that starts after every event is empty...
    let future = expect_ok(daemon.get(&format!(
        "/metrics?since={}",
        urlencode("2999-01-01T00:00:00Z")
    )));
    assert_eq!(
        future["operations"].as_array().map(Vec::len),
        Some(0),
        "fresh events fall outside a future window: {future}"
    );
    // ...and an unparseable `since` is a client error, not a silently empty list.
    let (status, error) = daemon.get("/metrics?since=yesterday");
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("since")),
        "{error}"
    );

    // One structured log line per request, with method, normalised path,
    // status and duration_ms.
    let log = std::fs::read_to_string(temp.path().join("mnemora.log")).expect("read the daemon log");
    assert!(
        log.contains("POST /sync status=200 duration_ms="),
        "request log line: {log}"
    );
    assert!(
        log.contains("GET /metrics status=200 duration_ms="),
        "request log line: {log}"
    );
}

/// (16) `/doctor` answers the documented payload on a healthy database; a
/// deliberately stale migrate.lock downgrades `stale_lock` to `warn` without
/// failing the whole payload.
#[test]
fn doctor_reports_every_check_and_warns_on_a_stale_lock() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let report = expect_ok(daemon.get("/doctor"));
    assert_eq!(report["ok"], true, "{report}");
    assert!(
        report["scope"].as_str().is_some_and(|scope| scope.contains('@')),
        "{report}"
    );
    let checks = report["checks"].as_array().expect("checks");
    let names: Vec<&str> = checks
        .iter()
        .filter_map(|check| check["name"].as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "db_integrity",
            "migrations",
            "stale_lock",
            "orphan_refs",
            "stuck_jobs",
            "changelog_parse",
            "engram",
            "context7",
            "disk",
        ],
        "every documented check is present: {report}"
    );
    for check in checks {
        assert!(
            matches!(check["status"].as_str(), Some("ok" | "warn" | "fail")),
            "{check}"
        );
        assert!(
            check["detail"].as_str().is_some_and(|detail| !detail.is_empty()),
            "every check explains itself: {check}"
        );
    }
    let by_name = |name: &str| {
        checks
            .iter()
            .find(|check| check["name"] == name)
            .unwrap_or_else(|| panic!("check {name} present"))
            .clone()
    };
    assert_eq!(by_name("db_integrity")["status"], "ok", "{report}");
    assert_eq!(
        by_name("migrations")["status"],
        "ok",
        "the daemon opened the latest schema: {report}"
    );
    // Optional dependencies warn at most, whatever this machine runs.
    assert_ne!(by_name("engram")["status"], "fail", "{report}");
    assert_ne!(by_name("context7")["status"], "fail", "{report}");

    // A lock file whose recorded owner is long dead: the next open would break
    // it, so the check reports the risk instead of failing the payload.
    let lock = engine::store::migrate_lock_path(&temp.path().join("data").join("mnemora.db"));
    std::fs::write(&lock, "1 0\n").expect("seed a stale migrate.lock");
    let after = expect_ok(daemon.get("/doctor"));
    assert_eq!(after["ok"], true, "a stale lock is only a warning: {after}");
    let lock_check = after["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "stale_lock")
        .expect("stale_lock check")
        .clone();
    assert_eq!(lock_check["status"], "warn", "{lock_check}");
    assert!(
        lock_check["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("migrate.lock")),
        "{lock_check}"
    );
}
