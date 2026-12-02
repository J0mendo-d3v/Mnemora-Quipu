//! Bridge → code-symbol acceptance tests (D-S1–D-S4: per-end symbol forms).
//!
//! Each test names the frozen rule it covers. Every daemon runs from a temp
//! data dir on an ephemeral loopback port; the store is opened from the test
//! side exactly like `tests/pipeline.rs`, because the projection is a stored
//! row the HTTP surface does not echo.

mod common;

use std::path::Path;
use std::time::Duration;

use common::{Daemon, MiniRepo, expect_ok};
use rusqlite::Connection;
use serde_json::{Value, json};

/// The store the daemon itself opens (`<data>/mnemora.db`).
fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

/// Row count of one stored table (a fresh connection: the daemon is the writer).
fn count(daemon: &Daemon, table: &str) -> i64 {
    store(daemon)
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
        .unwrap_or_else(|error| panic!("count {table}: {error}"))
}

fn sync(daemon: &Daemon, root: &Path) {
    let report = expect_ok(daemon.post("/sync", json!({"root": root.to_string_lossy()})));
    assert!(
        report["symbols"].as_u64().is_some_and(|symbols| symbols > 0),
        "the fixture indexes symbols: {report}"
    );
}

/// The indexed symbol `name` in `path` as stored: (id, file_id, qualified
/// name, kind).
fn stored_symbol_in(daemon: &Daemon, path: &str, name: &str) -> (i64, i64, String, String) {
    store(daemon)
        .query_row(
            "SELECT s.id, s.file_id, s.qualified_name, s.kind
               FROM mq_code_symbols s JOIN mq_files f ON f.id = s.file_id
              WHERE f.path = ?1 AND s.name = ?2",
            [path, name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap_or_else(|error| panic!("stored symbol {path}#{name}: {error}"))
}

/// The indexed `src/a.ts` symbol `name` as stored (see [`stored_symbol_in`]).
fn stored_symbol(daemon: &Daemon, name: &str) -> (i64, i64, String, String) {
    stored_symbol_in(daemon, "src/a.ts", name)
}

/// One stored node row: (node_type, canonical_name, attributes_json).
fn stored_node(daemon: &Daemon, node_id: i64) -> (String, String, String) {
    store(daemon)
        .query_row(
            "SELECT node_type, canonical_name, attributes_json FROM mq_nodes WHERE id = ?1",
            [node_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap_or_else(|error| panic!("stored node {node_id}: {error}"))
}

/// Capture one anchored fact and return `(fact_id, subject_node_id)`.
fn capture_fact(daemon: &Daemon, subject: &str, predicate: &str) -> (i64, i64) {
    let captured = expect_ok(daemon.post(
        "/capture",
        json!({
            "what": format!("{subject} bridge fixture"),
            "why": "unit A acceptance",
            "where": "tests/acceptance.rs",
            "anchors": [{"node": subject, "predicate": predicate, "object": "code symbol end"}],
            "evidence": [{
                "source_type": "file",
                "uri": "src/bridge.rs",
                "locator": "L1",
                "excerpt": "code symbol end",
            }],
        }),
    ));
    (
        captured["fact_id"].as_i64().expect("fact id"),
        captured["subject_node_id"].as_i64().expect("subject node id"),
    )
}

/// D-S1 + D-S2: `target_symbol` (a qualified name) is an accepted bridge end,
/// and the resolved symbol end is projected as one `mq_nodes` row carrying the
/// frozen attribute set.
#[test]
fn link_projects_a_symbol_end_as_a_code_symbol_node() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let (symbol_id, file_id, qualified_name, kind) = stored_symbol(&daemon, "alpha");

    let linked = expect_ok(daemon.post(
        "/link",
        json!({
            "from_node": "Symbol End Subject",
            "target_symbol": qualified_name,
            "kind": "implemented_as",
            "note": "per-end symbol projection",
        }),
    ));
    assert_eq!(linked["bridge_edges"], 1, "{linked}");
    assert_eq!(linked["created"], true, "{linked}");
    assert_eq!(linked["kind"], "implemented_as", "{linked}");
    let projection = linked["to_node_id"].as_i64().expect("projection node id");

    let (node_type, canonical_name, attributes) = stored_node(&daemon, projection);
    assert_eq!(node_type, "code_symbol", "the projected end is a code symbol node");
    assert_eq!(canonical_name, qualified_name, "canonical name is the qualified name");
    let attributes: Value = serde_json::from_str(&attributes).expect("attributes are JSON");
    assert_eq!(
        attributes,
        json!({
            "symbol_id": symbol_id,
            "file_id": file_id,
            "kind": kind,
            "path": "src/a.ts",
        }),
        "the projection records the symbol identity"
    );
}

/// D-S2 (idempotency): re-linking the same symbol end keeps exactly one
/// projection row and one edge, and a second subject naming the same symbol
/// reuses that projection instead of duplicating it.
#[test]
fn relinking_a_symbol_keeps_one_projection_and_one_edge() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let (_, _, qualified_name, _) = stored_symbol(&daemon, "alpha");

    let body = json!({
        "from_node": "Symbol Form Subject",
        "target_symbol": qualified_name,
        "kind": "implemented_as",
    });
    let first = expect_ok(daemon.post("/link", body.clone()));
    let projection = first["to_node_id"].as_i64().expect("projection node id");
    let edge_id = first["edge_id"].as_i64().expect("edge id");

    let replay = expect_ok(daemon.post("/link", body));
    assert_eq!(replay["edge_id"], edge_id, "same edge: {replay}");
    assert_eq!(replay["to_node_id"], projection, "same node: {replay}");
    assert_eq!(replay["created"], false, "{replay}");

    // A second subject naming the same symbol reuses the projected node and is
    // its own edge.
    let other = expect_ok(daemon.post(
        "/link",
        json!({
            "from_node": "Symbol Form Subject 2",
            "target_symbol": qualified_name,
            "kind": "implemented_as",
        }),
    ));
    assert_eq!(other["to_node_id"], projection, "{other}");
    assert_ne!(other["edge_id"], edge_id, "{other}");

    assert_eq!(count(&daemon, "mq_nodes"), 3, "two subjects + one projection");
    assert_eq!(count(&daemon, "mq_edges"), 2);
}

/// D-S2: each symbol end resolves on its own, so two different qualified names
/// land on two different projections, and only the same symbol on both ends is
/// a genuine self-edge.
#[test]
fn symbol_ends_resolve_each_end_independently() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let (alpha_id, _, alpha_name, _) = stored_symbol(&daemon, "alpha");
    let (method_id, _, method_name, _) = stored_symbol_in(&daemon, "src/b.ts", "run");
    assert_ne!(alpha_name, method_name, "the fixture holds two distinct symbols");

    let linked = expect_ok(daemon.post(
        "/link",
        json!({
            "source_symbol": alpha_name,
            "target_symbol": method_name,
            "kind": "affects",
        }),
    ));
    let from_node = linked["from_node_id"].as_i64().expect("from node id");
    let to_node = linked["to_node_id"].as_i64().expect("to node id");
    assert_ne!(from_node, to_node, "two symbols, two projections: {linked}");
    assert_eq!(stored_node(&daemon, from_node).1, alpha_name, "the from end is alpha");
    assert_eq!(stored_node(&daemon, to_node).1, method_name, "the to end is its own symbol");
    assert_eq!(stored_node(&daemon, from_node).0, "code_symbol");
    assert_eq!(stored_node(&daemon, to_node).0, "code_symbol");
    let from_attributes: Value =
        serde_json::from_str(&stored_node(&daemon, from_node).2).expect("attributes are JSON");
    assert_eq!(from_attributes["symbol_id"], json!(alpha_id), "{from_attributes}");
    let to_attributes: Value =
        serde_json::from_str(&stored_node(&daemon, to_node).2).expect("attributes are JSON");
    assert_eq!(to_attributes["symbol_id"], json!(method_id), "{to_attributes}");

    // The same symbol on both ends is a real self-edge on the reused projection.
    let self_link = expect_ok(daemon.post(
        "/link",
        json!({"source_symbol": alpha_name, "target_symbol": alpha_name, "kind": "observed_in"}),
    ));
    assert_eq!(
        self_link["from_node_id"], self_link["to_node_id"],
        "one symbol on both ends is a self-edge: {self_link}"
    );
    assert_eq!(self_link["from_node_id"], from_node, "{self_link}");
    assert_eq!(count(&daemon, "mq_nodes"), 2, "two projections, nothing else");
    assert_eq!(count(&daemon, "mq_edges"), 2);
}

/// D-S1 (removed forms) + D-S2 (fail closed): the retired shared `symbol` /
/// `symbol_id` keys are refused with their replacements named, an unknown
/// qualified name is a `400` that names it, and nothing is invented — no
/// placeholder node, no edge, no symbol row.
#[test]
fn link_rejects_the_removed_symbol_forms_and_unknown_symbols() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let nodes = count(&daemon, "mq_nodes");
    let edges = count(&daemon, "mq_edges");
    let symbols = count(&daemon, "mq_code_symbols");

    // The retired keys resolved both ends from one key, so they answered with a
    // silent self-edge; they are gone and the message names the replacement.
    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": "Ghost Subject", "symbol": "alpha", "kind": "affects"}),
    );
    assert_eq!(status, 400, "{error}");
    let removed = error["error"].as_str().unwrap_or_default();
    assert!(
        removed.contains("\"symbol\""),
        "the message names the removed key: {error}"
    );
    assert!(
        removed.contains("source_symbol") && removed.contains("target_symbol"),
        "the message names the per-end forms: {error}"
    );

    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": "Ghost Subject", "symbol_id": 987654, "kind": "affects"}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|text| text.contains("\"symbol_id\"")),
        "the message names the removed key: {error}"
    );

    // An unknown qualified name on either end is a 400 that names the symbol.
    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": "Ghost Subject", "target_symbol": "src/ghost.ts#ghost", "kind": "affects"}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|text| text.contains("src/ghost.ts#ghost")),
        "the message names the unknown qualified name: {error}"
    );

    let (status, error) = daemon.post(
        "/link",
        json!({"source_symbol": "src/ghost.ts#ghost", "to_node": "Ghost Target", "kind": "affects"}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|text| text.contains("src/ghost.ts#ghost")),
        "the message names the unknown qualified name: {error}"
    );

    assert_eq!(count(&daemon, "mq_nodes"), nodes, "no placeholder node row");
    assert_eq!(count(&daemon, "mq_edges"), edges, "no edge row");
    assert_eq!(count(&daemon, "mq_code_symbols"), symbols, "no symbol row");
}

/// S4: `quipu_trace` on a fact whose subject is bridged to a symbol lists that
/// edge (and its kind) in the bridge view.
#[test]
fn trace_lists_the_bridge_edge_that_anchors_a_symbol() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let (_, _, qualified_name, _) = stored_symbol(&daemon, "alpha");
    let (fact_id, subject_node_id) = capture_fact(&daemon, "Trace Symbol Subject", "implemented_as");

    let linked = expect_ok(daemon.post(
        "/link",
        json!({
            "from_node": "Trace Symbol Subject",
            "target_symbol": qualified_name,
            "kind": "implemented_as",
        }),
    ));
    let projection = linked["to_node_id"].as_i64().expect("projection node id");
    let edge_id = linked["edge_id"].as_i64().expect("edge id");

    let trace = expect_ok(daemon.get(&format!("/trace/{fact_id}")));
    let bridge = trace["bridge"].as_array().expect("bridge array");
    let line = bridge
        .iter()
        .find(|line| line["edge_id"] == edge_id)
        .unwrap_or_else(|| panic!("bridge edge {edge_id} missing from {trace}"));
    assert_eq!(line["kind"], "implemented_as", "{line}");
    assert_eq!(line["source_node_id"], subject_node_id, "{line}");
    assert_eq!(line["target_node_id"], projection, "{line}");
    assert_eq!(line["provenance"], "curated", "{line}");
    assert_eq!(line["invalidated"], false, "{line}");
}

/// S3 (preserve): the pre-existing reference forms keep their behavior — a name
/// creates an `entity` node, an explicit stored node id is strong identity, and
/// an unknown node id is still a `400`.
#[test]
fn name_and_node_id_link_forms_keep_their_previous_behavior() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let body = json!({
        "from_node": "Keep Source",
        "to_node": "Keep Target",
        "kind": "justifies",
    });
    let first = expect_ok(daemon.post("/link", body.clone()));
    assert_eq!(first["bridge_edges"], 1, "{first}");
    assert_eq!(first["created"], true, "{first}");
    let from_node = first["from_node_id"].as_i64().expect("from node id");
    let to_node = first["to_node_id"].as_i64().expect("to node id");
    assert_eq!(stored_node(&daemon, from_node).0, "entity");
    assert_eq!(stored_node(&daemon, from_node).1, "Keep Source");
    assert_eq!(stored_node(&daemon, to_node).0, "entity");
    assert_eq!(stored_node(&daemon, to_node).1, "Keep Target");

    let replay = expect_ok(daemon.post("/link", body));
    assert_eq!(replay["edge_id"], first["edge_id"], "{replay}");
    assert_eq!(replay["created"], false, "{replay}");

    // An explicit stored node id still resolves to that row.
    let by_id = expect_ok(daemon.post(
        "/link",
        json!({"from_node": to_node, "to_node": "Keep Target 2", "kind": "affects"}),
    ));
    assert_eq!(by_id["from_node_id"], to_node, "{by_id}");

    // The explicit `source_id` / `target_id` keys are the id forms of each end.
    let by_end_keys = expect_ok(daemon.post(
        "/link",
        json!({"source_id": from_node, "target_id": to_node, "kind": "affects"}),
    ));
    assert_eq!(by_end_keys["from_node_id"], from_node, "{by_end_keys}");
    assert_eq!(by_end_keys["to_node_id"], to_node, "{by_end_keys}");

    // An unknown node id is still a 400 and stores nothing.
    let nodes = count(&daemon, "mq_nodes");
    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": 987654, "to_node": "Keep Target 3", "kind": "affects"}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("987654")),
        "{error}"
    );
    assert_eq!(count(&daemon, "mq_nodes"), nodes, "the rejected link wrote no node");
}
