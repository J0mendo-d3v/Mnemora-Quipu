//! The reverse index over the wire — round v1.8.0, T2 [S5,S7]
//! (`odd/tasks/v18-resolution-kag.md` S5; KAG §5.5).
//!
//! The engine pins the reads; this target pins the daemon surfaces: the two
//! endpoints answer with the documented envelope, both budgets cut whole rows and
//! report it, an unknown source is a legible `404`, both reads accrue under their
//! own usage kinds, and reading mints no bridge edge (D24-H3).
//!
//! Every fixture lives in the temp dir and the daemon talks to no peer.

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use common::{Daemon, MiniRepo, expect_ok, urlencode};
use rusqlite::Connection;
use serde_json::{Value, json};

fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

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

/// Capture one fact whose evidence cites `uri` at `locator`.
fn capture(daemon: &Daemon, subject: &str, predicate: &str, uri: &str, locator: &str) -> Value {
    expect_ok(daemon.post(
        "/capture",
        json!({
            "anchors": [{
                "node": subject,
                "predicate": predicate,
                "object": "the ledger",
                "text": format!("{subject} {predicate} the ledger"),
            }],
            "evidence": [{
                "source_type": "file",
                "uri": uri,
                "locator": locator,
                "content_hash": "fixture-hash",
            }],
        }),
    ))
}

fn source_id(daemon: &Daemon, uri: &str) -> i64 {
    store(daemon)
        .query_row("SELECT id FROM mq_sources WHERE uri = ?1", [uri], |row| row.get(0))
        .unwrap_or_else(|error| panic!("no source for {uri}: {error}"))
}

fn edge_count(daemon: &Daemon) -> i64 {
    store(daemon)
        .query_row("SELECT COUNT(*) FROM mq_edges", [], |row| row.get(0))
        .expect("count edges")
}

/// T2 [S5]: `/source/<id>/facts` answers the inverse of fact → evidence, with the
/// locators and the documented envelope.
#[test]
fn source_facts_answers_the_facts_that_cite_a_source() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let first = capture(&daemon, "Invoice", "written_to", "docs/ledger.md", "lines 12-20");
    let fact_id = first["fact_id"].as_i64().expect("fact id");
    capture(&daemon, "Ledger", "reviewed_by", "docs/process.md", "§2");

    let id = source_id(&daemon, "docs/ledger.md");
    let page = expect_ok(daemon.get(&format!("/source/{id}/facts")));
    let keys: BTreeSet<&str> = page
        .as_object()
        .expect("page object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "count",
            "facts",
            "id",
            "max_bytes",
            "max_rows",
            "scope",
            "source_type",
            "total",
            "truncated",
            "uri",
        ]
        .into_iter()
        .collect(),
        "the documented envelope: {page}"
    );
    assert_eq!(page["count"], 1, "{page}");
    assert_eq!(page["total"], 1, "{page}");
    assert_eq!(page["truncated"], false, "{page}");
    assert_eq!(page["source_type"], json!("file"), "{page}");
    assert_eq!(page["uri"], json!("docs/ledger.md"), "{page}");
    let facts = page["facts"].as_array().expect("facts array");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["fact_id"], json!(fact_id));
    assert_eq!(facts[0]["predicate"], json!("written_to"));
    assert_eq!(facts[0]["locators"], json!(["lines 12-20"]));
    assert_eq!(facts[0]["symbols"], json!([]));
}

/// T2 [D28-P5]: both budgets cut whole rows and the cut is reported; both are
/// echoed so a caller can see what it asked for.
#[test]
fn source_facts_pays_the_row_and_byte_budgets() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    for index in 0..3 {
        capture(
            &daemon,
            &format!("Topic{index}"),
            "documented_in",
            "docs/all.md",
            &format!("line {index}"),
        );
    }
    let id = source_id(&daemon, "docs/all.md");

    let full = expect_ok(daemon.get(&format!("/source/{id}/facts")));
    assert_eq!(full["count"], 3, "{full}");
    assert_eq!(full["truncated"], false, "{full}");

    let capped = expect_ok(daemon.get(&format!("/source/{id}/facts?max_rows=2")));
    assert_eq!(capped["count"], 2, "{capped}");
    assert_eq!(capped["total"], 3, "the total still reports the whole page: {capped}");
    assert_eq!(capped["max_rows"], 2, "{capped}");
    assert_eq!(capped["truncated"], true, "{capped}");

    let squeezed = expect_ok(daemon.get(&format!("/source/{id}/facts?max_bytes=1")));
    assert_eq!(squeezed["count"], 0, "{squeezed}");
    assert_eq!(squeezed["max_bytes"], 1, "{squeezed}");
    assert_eq!(squeezed["truncated"], true, "{squeezed}");

    let (status, error) = daemon.get(&format!("/source/{id}/facts?max_rows=lots"));
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("max_rows")),
        "{error}"
    );
}

/// T2 [S5]: an id that names no source of the scope is a `404` naming both, and a
/// non-integer id is a `400`.
#[test]
fn an_unknown_source_is_a_legible_404() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let (status, error) = daemon.get("/source/424242/facts");
    assert_eq!(status, 404, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(message.contains("424242"), "{error}");
    assert!(message.contains(&expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("scope")
        .to_owned()), "{error}");

    let (status, error) = daemon.get("/source/not-an-id/facts");
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("not-an-id")),
        "{error}"
    );
}

/// T2 [S5]: `/file/facts` reaches a fact through the bridge a `quipu_link` wrote
/// (the second stored relation), and through an evidence locator's uri (the
/// first); a path nothing reaches answers empty, and a missing `path` is a `400`.
#[test]
fn file_facts_reaches_facts_through_the_bridge_and_the_locators() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    // Arm 1: evidence whose uri is the path.
    let evidence_fact = capture(&daemon, "Ledger", "documented_in", "src/a.ts", "line 1");
    // Arm 2: a fact whose subject is bridged to a symbol the file declares. The
    // subject's name differs from the symbol's on purpose: `upsert_node` matches a
    // projected symbol by normalized name, so a subject literally called "alpha"
    // would share the node row and the projection would not be a `code_symbol`.
    let bridged_fact = capture(
        &daemon,
        "Alpha feature",
        "implemented_by",
        "docs/plan.md",
        "§4",
    );
    expect_ok(daemon.post(
        "/link",
        json!({
            "from_node": "Alpha feature",
            "target_symbol": "alpha",
            "kind": "implemented_as",
            "note": "the fixture bridge",
        }),
    ));
    let edges = edge_count(&daemon);
    assert_eq!(edges, 1, "the fixture wrote one bridge edge");

    let page = expect_ok(daemon.get(&format!("/file/facts?path={}", urlencode("src/a.ts"))));
    assert_eq!(page["count"], 2, "both arms reach the file: {page}");
    assert_eq!(page["path"], json!("src/a.ts"), "{page}");
    let facts = page["facts"].as_array().expect("facts array");
    let bridged = facts
        .iter()
        .find(|fact| fact["fact_id"] == bridged_fact["fact_id"])
        .unwrap_or_else(|| panic!("the bridged fact is reached: {page}"));
    assert_eq!(bridged["symbols"], json!(["alpha"]), "the bridge proof: {page}");
    let evidenced = facts
        .iter()
        .find(|fact| fact["fact_id"] == evidence_fact["fact_id"])
        .unwrap_or_else(|| panic!("the evidence fact is reached: {page}"));
    assert_eq!(evidenced["locators"], json!(["line 1"]), "{page}");

    let empty = expect_ok(daemon.get(&format!("/file/facts?path={}", urlencode("src/none.ts"))));
    assert_eq!(empty["count"], 0, "a path nothing reaches answers empty: {empty}");
    assert_eq!(empty["truncated"], false, "{empty}");

    let (status, error) = daemon.get("/file/facts");
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("path")),
        "{error}"
    );

    // D24-H3: the reads minted no second edge.
    assert_eq!(edge_count(&daemon), edges, "reading minted no bridge");
}

/// T2 [S5]: both reverse reads are served reads and accrue under their own kinds
/// (the free-form counter table of migration 015).
#[test]
fn both_reverse_reads_accrue_their_own_usage_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    capture(&daemon, "Invoice", "written_to", "docs/ledger.md", "line 2");
    let id = source_id(&daemon, "docs/ledger.md");
    expect_ok(daemon.get(&format!("/source/{id}/facts")));
    expect_ok(daemon.get(&format!("/file/facts?path={}", urlencode("docs/ledger.md"))));

    let summary = expect_ok(daemon.get("/summary"));
    let kinds = summary["usage"]["kinds"].as_object().expect("usage kinds");
    for kind in ["/source", "/file"] {
        assert!(
            kinds.get(kind).is_some_and(|entry| entry["calls"].as_u64() == Some(1)),
            "the {kind} read is counted once: {}",
            summary["usage"]
        );
    }
}
