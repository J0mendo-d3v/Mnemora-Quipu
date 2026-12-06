//! The deterministic multi-index over HTTP — round v1.6.0, T1/T2 [S2,S3,S4,S5]
//! (`odd/tasks/kag-lite-v16.md`). The engine's own `tests/indexes.rs` and
//! `tests/ku.rs` own the registry and unit rules; these tests pin the SURFACE:
//!
//! - `GET /indexes` serves the declared registry (T1) under its byte budget and
//!   always answers — it is a registry, not a lookup, so it has no 404 arm;
//! - `/summary` carries the ADDITIVE `indexes` count while the frozen totals
//!   shape stays byte-identical (PRESERVE);
//! - `GET /ku/<fact_id>` serves ONE budgeted unit (T2): fact + evidence +
//!   version history + linked code symbols + freshness verdict, or a legible
//!   404 for an unknown fact;
//! - S5 (D24-H3): any number of `/ku` reads mints no bridge edge.
//!
//! Scratch state (home, data dir, fixture repo, seeded rows) lives in the system
//! temp dir, never in the worktree.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Daemon, MiniRepo, expect_ok};
use rusqlite::{Connection, params};
use serde_json::json;

/// The six declared indexes of the shipped registry, in name order.
const SEEDED: [&str; 6] = [
    "bridge",
    "entity_cooccurrence",
    "evidence_inverse",
    "object",
    "source_versions",
    "subject",
];

/// The canonical scope the daemon serves by default.
fn scope_of(daemon: &Daemon) -> String {
    expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("the summary names its scope")
        .to_owned()
}

/// The frozen `/summary` totals key set (unchanged by this round).
fn frozen_totals() -> BTreeSet<&'static str> {
    [
        "facts_total",
        "facts_unvalidated",
        "symbols_total",
        "by_lang",
        "stale_count",
        "pending_review",
        "pending_reviews_by_kind",
        "incidents_open",
        "facts",
        "nodes",
        "edges",
        "sources",
        "pending_reviews",
    ]
    .into_iter()
    .collect()
}

/// One bridge read straight from the daemon's store: the edge count a `/ku` read
/// must never move (the daemon owns the writer, so this is a reader connection).
fn stored_edges(daemon: &Daemon) -> i64 {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.query_row("SELECT COUNT(*) FROM mq_edges", [], |row| row.get(0))
        .expect("count the edges")
}

/// Seed one stored version row for the source a captured evidence line cites —
/// the row a changelog sync would have written, so the unit's version history is
/// observable without a second pipeline run.
fn seed_version(daemon: &Daemon, uri: &str, label: &str) {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(5)).expect("busy timeout");
    let source_id: i64 = conn
        .query_row(
            "SELECT id FROM mq_sources WHERE uri = ?1 ORDER BY id DESC LIMIT 1",
            params![uri],
            |row| row.get(0),
        )
        .expect("the evidence created a source row");
    // The source carries no hash (the capture cited none), so a NULL-hash
    // version row keeps its evidence `present` instead of manufacturing drift.
    conn.execute(
        "INSERT INTO mq_source_versions (source_id, content_hash, version_label)
         VALUES (?1, NULL, ?2)",
        params![source_id, label],
    )
    .expect("seed the version row");
}

/// T1/S2: the registry is served whole — one row per declared index, each
/// answering what it orders by, what it serves and how fresh it is, and every
/// one of them refusing the ranking role (S5).
#[test]
fn indexes_serves_the_declared_registry() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let page = expect_ok(daemon.get("/indexes"));
    let keys: BTreeSet<&str> = page
        .as_object()
        .expect("indexes object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["count", "indexes", "max_bytes", "truncated"].into_iter().collect(),
        "registry shape: {page}"
    );
    assert_eq!(page["count"], 6, "{page}");
    assert_eq!(page["truncated"], false, "{page}");
    assert_eq!(page["max_bytes"], 8192, "the documented default budget: {page}");

    let indexes = page["indexes"].as_array().expect("indexes array");
    let names: Vec<&str> = indexes
        .iter()
        .map(|index| index["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, SEEDED.to_vec(), "one row per index, in name order: {page}");

    for index in indexes {
        let keys: BTreeSet<&str> = index
            .as_object()
            .expect("index object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "freshness_contract",
                "key_shape",
                "name",
                "ranking_never",
                "serves_query",
            ]
            .into_iter()
            .collect(),
            "declaration shape: {index}"
        );
        assert_eq!(index["ranking_never"], true, "S5 rule as data: {index}");
        for field in ["key_shape", "serves_query", "freshness_contract"] {
            assert!(
                index[field].as_str().is_some_and(|text| !text.trim().is_empty()),
                "{field} is a declaration, never a blank: {index}"
            );
        }
    }

    // A registry always answers: it is not a per-scope lookup, so even a scope
    // nothing was captured in (named here) gets the declared list instead of a
    // 404.
    let named = expect_ok(daemon.get("/indexes?scope=elsewhere-fixture@89abcdef"));
    assert_eq!(named["count"], 6, "{named}");
}

/// T1/S4: the registry pays the D28-P5 budget like every reading surface — rows
/// are dropped whole, never sliced, and the cut is reported.
#[test]
fn indexes_respects_the_byte_budget() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let squeezed = expect_ok(daemon.get("/indexes?max_bytes=1"));
    assert_eq!(squeezed["count"], 0, "{squeezed}");
    assert_eq!(squeezed["indexes"], json!([]), "{squeezed}");
    assert_eq!(squeezed["truncated"], true, "the budget cut the list: {squeezed}");
    assert_eq!(squeezed["max_bytes"], 1, "{squeezed}");

    let (status, error) = daemon.get("/indexes?max_bytes=lots");
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("max_bytes")),
        "{error}"
    );
}

/// T1/S2: `/summary` grows ONE additive key with the count of declared indexes.
/// The frozen totals block is untouched byte for byte — the compass key and the
/// release-notes counter keep their shape too (PRESERVE).
#[test]
fn summary_adds_the_indexes_count_and_keeps_the_totals_shape() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let summary = expect_ok(daemon.get("/summary"));
    let totals = summary["totals"].as_object().expect("totals object");
    assert_eq!(
        totals.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        frozen_totals(),
        "frozen totals shape: {}",
        summary["totals"]
    );

    assert_eq!(
        summary["indexes"], 6,
        "the count of declared indexes, and nothing per index: {summary}"
    );
    // Per-index state belongs to the reader, not to the totals payload.
    assert!(
        summary["indexes"].is_number(),
        "the additive key is the count: {summary}"
    );
    assert!(summary["compass"].is_object(), "the sibling artifact stays: {summary}");
    assert!(
        summary["release_notes"].is_object(),
        "the release-notes counter stays: {summary}"
    );
}

/// T2/S3/S4: `GET /ku/<fact_id>` is ONE budgeted payload carrying the fact, its
/// evidence, its version history, the code symbols bridged to it and the
/// freshness verdict — the multi-index entry point.
#[test]
fn knowledge_unit_serves_one_complete_budgeted_payload() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);

    // A real sync in the same scope, so the bridge has a code symbol to resolve
    // (the fixture repo declares `alpha` in `src/a.ts`).
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": scope}),
    ));

    let capture = expect_ok(daemon.post(
        "/capture",
        json!({
            "scope": scope,
            "anchors": [{"node": "Knowledge Unit Fixture", "predicate": "implemented_by", "object": "the unit reader"}],
            "evidence": [{"source_type": "file", "uri": "src/a.ts", "locator": "L1", "excerpt": "alpha"}],
        }),
    ));
    let fact_id = capture["fact_id"].as_i64().expect("fact_id");
    expect_ok(daemon.post(
        "/link",
        json!({
            "scope": scope,
            "from_node": "Knowledge Unit Fixture",
            "target_symbol": "alpha",
            "kind": "implemented_as",
            "note": "unit fixture",
        }),
    ));
    seed_version(&daemon, "src/a.ts", "1.4.0");

    let unit = expect_ok(daemon.get(&format!("/ku/{fact_id}?scope={scope}")));
    let keys: BTreeSet<&str> = unit
        .as_object()
        .expect("unit object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "evidences",
            "fact",
            "max_bytes",
            "object",
            "reason",
            "scope",
            "symbols",
            "topic",
            "truncated",
            "verdict",
            "versions",
        ]
        .into_iter()
        .collect(),
        "the unit is one payload with every component: {unit}"
    );
    assert_eq!(unit["scope"], scope, "{unit}");
    assert_eq!(unit["truncated"], false, "{unit}");
    assert_eq!(unit["max_bytes"], 8192, "{unit}");

    // The fact row.
    let fact = unit["fact"].as_object().expect("fact object");
    assert_eq!(
        fact.keys().map(String::as_str).collect::<BTreeSet<_>>(),
        [
            "attributes_json",
            "derived_freshness",
            "expires_at",
            "fact_text",
            "id",
            "lifecycle_state",
            "predicate",
            "recorded_at",
            "superseded_by",
        ]
        .into_iter()
        .collect(),
        "fact shape: {unit}"
    );
    assert_eq!(unit["fact"]["id"], fact_id, "{unit}");
    assert_eq!(unit["fact"]["predicate"], "implemented_by", "{unit}");

    // The topic/scope context.
    assert_eq!(unit["topic"]["name"], "Knowledge Unit Fixture", "{unit}");
    assert_eq!(unit["topic"]["node_type"], "topic", "{unit}");
    assert_eq!(unit["object"]["kind"], "value", "{unit}");
    assert_eq!(unit["object"]["value"], "the unit reader", "{unit}");

    // The evidence rows.
    let evidences = unit["evidences"].as_array().expect("evidences");
    assert_eq!(evidences.len(), 1, "{unit}");
    assert_eq!(evidences[0]["role"], "created_by", "{unit}");
    assert_eq!(evidences[0]["state"], "present", "{unit}");
    assert_eq!(evidences[0]["locator"], "L1", "{unit}");

    // The version history of the cited source.
    let versions = unit["versions"].as_array().expect("versions");
    assert_eq!(versions.len(), 1, "{unit}");
    assert_eq!(versions[0]["version_label"], "1.4.0", "{unit}");
    assert_eq!(versions[0]["uri"], "src/a.ts", "{unit}");

    // The linked code symbol, resolved through the bridge to `mq_code_symbols`.
    let symbols = unit["symbols"].as_array().expect("symbols");
    assert_eq!(symbols.len(), 1, "{unit}");
    assert_eq!(symbols[0]["qualified_name"], "alpha", "{unit}");
    assert_eq!(symbols[0]["path"], "src/a.ts", "{unit}");
    assert_eq!(symbols[0]["kind"], "function", "{unit}");
    assert_eq!(symbols[0]["relation"], "implemented_as", "{unit}");
    assert_eq!(symbols[0]["end"], "target", "{unit}");

    // The freshness verdict, from the trace machinery.
    assert_eq!(unit["verdict"], "active", "{unit}");
    assert_eq!(unit["reason"], "active", "{unit}");
    let trace = expect_ok(daemon.get(&format!("/trace/{fact_id}?scope={scope}")));
    assert_eq!(unit["verdict"], trace["verdict"], "one verdict rule: {unit}");
    assert_eq!(unit["reason"], trace["reason"], "{unit}");
}

/// T2/S4: the unit pays the byte budget in whole rows, and says it cut.
#[test]
fn knowledge_unit_respects_the_byte_budget() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);

    // Locators long enough that two evidence rows are a real share of the
    // payload, so a budget between the envelope and the whole unit has
    // something to drop.
    let locator = "L".repeat(200);
    let capture = expect_ok(daemon.post(
        "/capture",
        json!({
            "scope": scope,
            "anchors": [{"node": "Budget Unit Fixture", "predicate": "cites", "object": "two sources"}],
            "evidence": [
                {"source_type": "file", "uri": "src/one.rs", "locator": locator, "excerpt": "first"},
                {"source_type": "file", "uri": "src/two.rs", "locator": locator, "excerpt": "second"},
            ],
        }),
    ));
    let fact_id = capture["fact_id"].as_i64().expect("fact_id");

    let full = expect_ok(daemon.get(&format!("/ku/{fact_id}?scope={scope}")));
    assert_eq!(full["evidences"].as_array().map(Vec::len), Some(2), "{full}");
    let full_bytes = serde_json::to_vec(&full).expect("serialize the served payload").len();

    // The floor: the fact and its verdict are the answer, so a budget under even
    // the envelope empties the collectable rows instead of slicing the fact.
    let envelope = expect_ok(daemon.get(&format!("/ku/{fact_id}?scope={scope}&max_bytes=1")));
    assert_eq!(envelope["evidences"], json!([]), "{envelope}");
    assert_eq!(envelope["versions"], json!([]), "{envelope}");
    assert_eq!(envelope["symbols"], json!([]), "{envelope}");
    assert_eq!(envelope["truncated"], true, "{envelope}");
    assert_eq!(envelope["fact"]["id"], fact_id, "the answer is never dropped: {envelope}");
    assert_eq!(envelope["verdict"], "active", "the verdict survives the trim: {envelope}");
    let envelope_bytes = serde_json::to_vec(&envelope).expect("serialize").len();

    // A budget between the envelope and the whole unit: rows are dropped whole
    // until the payload fits, and the cut is reported.
    let budget = (full_bytes + envelope_bytes) / 2;
    assert!(budget > envelope_bytes && budget < full_bytes, "a real middle budget: {budget}");
    let squeezed = expect_ok(daemon.get(&format!(
        "/ku/{fact_id}?scope={scope}&max_bytes={budget}"
    )));
    let squeezed_bytes = serde_json::to_vec(&squeezed).expect("serialize").len();
    assert!(
        squeezed_bytes <= budget,
        "the served payload fits the budget it was given: {squeezed_bytes} > {budget}"
    );
    assert_eq!(squeezed["truncated"], true, "{squeezed}");
    assert_eq!(squeezed["fact"]["id"], fact_id, "{squeezed}");
    assert_eq!(squeezed["verdict"], "active", "{squeezed}");
    assert!(
        squeezed["evidences"].as_array().map(Vec::len) < Some(2),
        "the rows paid for the budget: {squeezed}"
    );

    let (status, error) = daemon.get(&format!("/ku/{fact_id}?scope={scope}&max_bytes=x"));
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("max_bytes")),
        "{error}"
    );
}

/// T2/R2: an unknown fact id is a legible 404 naming the fact and the scope; a
/// non-integer id is a 400.
#[test]
fn knowledge_unit_404s_an_unknown_fact_and_refuses_a_bad_id() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);

    let (status, error) = daemon.get(&format!("/ku/424242?scope={scope}"));
    assert_eq!(status, 404, "{error}");
    let message = error["error"].as_str().expect("error text");
    assert!(
        message.contains("424242") && message.contains(&scope),
        "the refusal names the fact and the scope: {error}"
    );

    let (status, error) = daemon.get("/ku/abc");
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("fact id")),
        "{error}"
    );

    // A fact of ANOTHER scope is not this scope's fact: the unit is a per-scope
    // read (F4), so the daemon's own scope does not serve it.
    let other = "other-fixture@01234567";
    let captured = expect_ok(daemon.post(
        "/capture",
        json!({"scope": other, "text": "another project's claim", "predicate": "states"}),
    ));
    let other_fact = captured["fact_id"].as_i64().expect("fact_id");
    let (status, error) = daemon.get(&format!("/ku/{other_fact}"));
    assert_eq!(status, 404, "{error}");
    let message = error["error"].as_str().expect("error text");
    assert!(
        message.contains(&other_fact.to_string()) && message.contains(&scope),
        "the refusal names the fact and the scope it was read in: {error}"
    );
    // ...and its own scope serves it.
    let served = expect_ok(daemon.get(&format!("/ku/{other_fact}?scope={other}")));
    assert_eq!(served["scope"], other, "{served}");
}

/// S5 (D24-H3): reading units never mints a bridge edge, whatever the count of
/// reads — `quipu_link` stays the only author.
#[test]
fn reading_units_mints_no_bridge_edge_over_the_wire() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);

    let capture = expect_ok(daemon.post(
        "/capture",
        json!({
            "scope": scope,
            "anchors": [{"node": "Mint Fixture", "predicate": "records", "object": "a unit"}],
        }),
    ));
    let fact_id = capture["fact_id"].as_i64().expect("fact_id");
    expect_ok(daemon.post(
        "/link",
        json!({"scope": scope, "from_node": "Mint Fixture", "to_node": "Mint Target", "kind": "justifies"}),
    ));
    let edges_before = stored_edges(&daemon);
    let summary_before = expect_ok(daemon.get(&format!("/summary?scope={scope}")));
    assert_eq!(edges_before, 1, "the fixture's own edge");

    for _ in 0..5 {
        let unit = expect_ok(daemon.get(&format!("/ku/{fact_id}?scope={scope}")));
        assert_eq!(unit["fact"]["id"], fact_id, "{unit}");
    }

    assert_eq!(stored_edges(&daemon), edges_before, "reading writes no edge");
    let summary_after = expect_ok(daemon.get(&format!("/summary?scope={scope}")));
    assert_eq!(
        summary_after["totals"]["edges"], summary_before["totals"]["edges"],
        "the counted edges are unchanged"
    );
    assert_eq!(
        summary_after["totals"]["facts"], summary_before["totals"]["facts"],
        "and no fact was minted either"
    );
    // The read is measured like every other reading surface (D28-P5).
    assert!(
        summary_after["usage"]["kinds"]["/ku"]["calls"]
            .as_i64()
            .is_some_and(|calls| calls >= 5),
        "the unit reads are counted: {}",
        summary_after["usage"]
    );
}

/// T1/S4: the registry read is a served read too — counted under its own kind,
/// beside the frozen kinds (D28-P5 is transversal).
#[test]
fn the_registry_read_accrues_its_own_usage_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = scope_of(&daemon);
    // The counter attributes to an existing scope row, and a read never creates
    // one: capture once so the scope exists.
    expect_ok(daemon.post(
        "/capture",
        json!({"scope": scope, "text": "usage fixture", "predicate": "records"}),
    ));

    expect_ok(daemon.get("/indexes"));
    let summary = expect_ok(daemon.get("/summary"));
    let kinds = summary["usage"]["kinds"].as_object().expect("kinds");
    let indexes = kinds
        .get("/indexes")
        .unwrap_or_else(|| panic!("the registry read is counted: {summary}"));
    assert_eq!(indexes["calls"], 1, "{summary}");
    assert!(
        indexes["bytes_served"].as_i64().is_some_and(|bytes| bytes > 0),
        "measured on the served payload: {summary}"
    );
    // The frozen totals of the payload are still the frozen totals.
    assert_eq!(
        summary["totals"]
            .as_object()
            .expect("totals")
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>(),
        frozen_totals()
    );
}

/// The `/indexes` and `/ku` paths are real endpoints, so a path that is neither
/// stays the documented unknown-endpoint 404.
#[test]
fn unknown_paths_stay_404s() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, error) = daemon.get("/indexes/entity_cooccurrence");
    assert_eq!(status, 404, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|text| text.contains("unknown endpoint")),
        "{error}"
    );
    // A trailing segment is not a fact id: the refusal names what it read.
    let (status, error) = daemon.get("/ku/1/evidence");
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("fact id")),
        "{error}"
    );
}
