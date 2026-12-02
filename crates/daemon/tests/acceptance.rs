//! Bridge → code-symbol acceptance tests (D-S1–D-S4: per-end symbol forms) plus
//! the read side of the code graph (`kind=code`, unit D).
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

/// A second, `crates/`-shaped slice of the fixture repo (unit D, S2): the
/// prefix cases need two sibling directories and `MiniRepo` only ships `src/`.
/// Each file holds one top-level declaration per line so the expected symbol
/// set of the listing is known exactly.
fn add_crates_slice(repo: &MiniRepo) {
    let files = [
        (
            "crates/engine/src/core.ts",
            "export function helper(n: number): number { return n * 2; }\nexport class Engine { step(): number { return helper(1); } }\n",
        ),
        (
            "crates/daemon/src/api.ts",
            "export function handler(): number { return 1; }\n",
        ),
    ];
    for (path, source) in files {
        let absolute = repo.root.join(path);
        std::fs::create_dir_all(absolute.parent().expect("parent dir"))
            .expect("create fixture dir");
        std::fs::write(&absolute, source).expect("write fixture file");
    }
}

/// POST `/sync` for one root with `paths` supplied (`Some`) or omitted
/// (`None`): the two body shapes `quipu_sync` can send.
fn sync_with_paths(daemon: &Daemon, root: &Path, paths: Option<Value>) -> Value {
    let mut body = json!({"root": root.to_string_lossy()});
    if let Some(paths) = paths {
        body["paths"] = paths;
    }
    expect_ok(daemon.post("/sync", body))
}

/// One stored `mq_files` row: `(size, modified_at, content_hash, drift, errors)`.
fn stored_file_row(daemon: &Daemon, path: &str) -> (i64, Option<i64>, String, String, i64) {
    store(daemon)
        .query_row(
            "SELECT size, modified_at, content_hash, drift, errors
               FROM mq_files WHERE path = ?1",
            [path],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap_or_else(|error| panic!("stored file row {path}: {error}"))
}

/// The stored symbols of one file as `(id, name)` in id order: the ids are the
/// proof that a sync did not delete and reinsert the rows.
fn stored_symbol_rows(daemon: &Daemon, path: &str) -> Vec<(i64, String)> {
    let conn = store(daemon);
    let mut statement = conn
        .prepare(
            "SELECT s.id, s.name FROM mq_code_symbols s
               JOIN mq_files f ON f.id = s.file_id
              WHERE f.path = ?1 ORDER BY s.id",
        )
        .expect("prepare the stored symbol query");
    statement
        .query_map([path], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query the stored symbols")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read the stored symbols")
}

/// One `/sync` answer without its wall-clock timings: two runs are comparable
/// because the timings are measurements, not behavior.
fn without_timings(mut report: Value) -> Value {
    if let Some(object) = report.as_object_mut() {
        object.remove("timings");
    }
    report
}

/// One listing row as `(name, qualified_name, kind, path, start_line)`: the
/// static half of the D2 row shape, so the pin reads as the fixture itself.
fn listing_row(row: &Value) -> (String, String, String, String, i64) {
    let text = |key: &str| {
        row[key]
            .as_str()
            .unwrap_or_else(|| panic!("row.{key} is a string: {row}"))
            .to_owned()
    };
    let line = row["start_line"]
        .as_i64()
        .unwrap_or_else(|| panic!("row.start_line is an integer: {row}"));
    (
        text("name"),
        text("qualified_name"),
        text("kind"),
        text("path"),
        line,
    )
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

// ---------------------------------------------------------------------------
// GET /graph/query?kind=code — the code-graph reading branch (unit D, D1–D3)
// ---------------------------------------------------------------------------

/// D1/D2 (S1): `kind=code` with a path prefix answers the symbol listing of the
/// code graph instead of a node lookup — the known fixture set, in the frozen
/// order, with the ids the graph stores.
#[test]
fn code_map_lists_the_symbols_under_a_path_prefix() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    let listing = expect_ok(daemon.get("/graph/query?kind=code&path=crates"));

    assert_eq!(listing["kind"], "code", "the request kind is echoed: {listing}");
    assert_eq!(listing["path"], "crates", "the prefix is echoed: {listing}");
    assert_eq!(
        listing["root"].as_str().map(Path::new).map(Path::to_path_buf),
        std::env::current_dir().ok(),
        "root is the daemon's served root: {listing}"
    );

    let rows = listing["symbols"].as_array().expect("symbols array");
    let listed: Vec<(String, String, String, String, i64)> =
        rows.iter().map(listing_row).collect();
    assert_eq!(
        listed,
        vec![
            (
                "handler".to_owned(),
                "handler".to_owned(),
                "function".to_owned(),
                "crates/daemon/src/api.ts".to_owned(),
                1
            ),
            (
                "helper".to_owned(),
                "helper".to_owned(),
                "function".to_owned(),
                "crates/engine/src/core.ts".to_owned(),
                1
            ),
            (
                "Engine".to_owned(),
                "Engine".to_owned(),
                "class".to_owned(),
                "crates/engine/src/core.ts".to_owned(),
                2
            ),
            (
                "step".to_owned(),
                "Engine.step".to_owned(),
                "method".to_owned(),
                "crates/engine/src/core.ts".to_owned(),
                2
            ),
        ],
        "path ASC, start_line ASC, name ASC over the known fixture: {listing}"
    );
    assert_eq!(listing["count"], 4, "count is the page size: {listing}");
    assert_eq!(listing["truncated"], false, "four rows fit one page: {listing}");
    assert_eq!(
        count(&daemon, "mq_code_symbols"),
        4 + 3,
        "the four crates symbols plus the three the src/ fixture declares"
    );

    // Each row carries the identity the graph stored for that declaration.
    for row in rows {
        let (id, _, qualified_name, kind) = stored_symbol_in(
            &daemon,
            row["path"].as_str().expect("row path"),
            row["name"].as_str().expect("row name"),
        );
        assert_eq!(row["id"], json!(id), "row id is the stored symbol id: {row}");
        assert_eq!(row["qualified_name"], json!(qualified_name), "{row}");
        assert_eq!(row["kind"], json!(kind), "{row}");
    }
}

/// D1 prefix semantics (S2): the filter is a repo-relative prefix, not a
/// directory listing — a deeper prefix narrows to that subtree, a partial
/// segment still matches, and a prefix nothing lives under is an empty page,
/// never an error.
#[test]
fn code_map_prefix_scopes_the_listing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    let engine = expect_ok(daemon.get("/graph/query?kind=code&path=crates/engine/src"));
    let names: Vec<String> = engine["symbols"]
        .as_array()
        .expect("symbols array")
        .iter()
        .map(|row| listing_row(row).0)
        .collect();
    assert_eq!(names, vec!["helper", "Engine", "step"], "{engine}");
    assert_eq!(engine["count"], 3, "{engine}");
    assert!(
        engine["symbols"]
            .as_array()
            .expect("symbols array")
            .iter()
            .all(|row| row["path"] == "crates/engine/src/core.ts"),
        "only the engine subtree: {engine}"
    );

    // A prefix that stops mid-segment is still a prefix (no implicit `/`).
    let partial = expect_ok(daemon.get("/graph/query?kind=code&path=crates/eng"));
    assert_eq!(partial["count"], 3, "prefix, not directory: {partial}");

    // Nothing lives under this prefix: an empty page, not a 404 and not a 400.
    let empty = expect_ok(daemon.get("/graph/query?kind=code&path=crates/nope"));
    assert_eq!(empty["kind"], "code", "{empty}");
    assert_eq!(empty["path"], "crates/nope", "{empty}");
    assert_eq!(empty["count"], 0, "{empty}");
    assert_eq!(empty["symbols"], json!([]), "{empty}");
    assert_eq!(empty["truncated"], false, "{empty}");
}

/// D1 limit + D2 `truncated` (S1): `limit` bounds the page (default 100) and
/// `truncated` reports that the graph held more rows than the page.
#[test]
fn code_map_limit_bounds_the_page_and_flags_truncation() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    let page = expect_ok(daemon.get("/graph/query?kind=code&path=crates&limit=2"));
    assert_eq!(page["count"], 2, "{page}");
    assert_eq!(page["truncated"], true, "four rows exist, two were asked for: {page}");
    let names: Vec<String> = page["symbols"]
        .as_array()
        .expect("symbols array")
        .iter()
        .map(|row| listing_row(row).0)
        .collect();
    assert_eq!(names, vec!["handler", "helper"], "the first page keeps the order: {page}");

    // The default page (100) is not a truncation.
    let all = expect_ok(daemon.get("/graph/query?kind=code&path=crates"));
    assert_eq!(all["count"], 4, "{all}");
    assert_eq!(all["truncated"], false, "{all}");

    // D28-P5 byte budget: rows are dropped whole from the tail until the page
    // fits, and dropping any row is itself a truncation.
    let squeezed = expect_ok(daemon.get("/graph/query?kind=code&path=crates&max_bytes=1"));
    assert_eq!(squeezed["count"], 0, "no row fits one byte: {squeezed}");
    assert_eq!(squeezed["symbols"], json!([]), "{squeezed}");
    assert_eq!(squeezed["truncated"], true, "{squeezed}");
}

/// D3 (S3): symbol name search is not implemented, so a path-less `kind=code`
/// request fails honestly instead of listing the whole scope — `kind=code` is
/// branched before any node resolution, so an id or name cannot stand in for
/// the prefix either.
#[test]
fn code_map_without_a_path_fails_honestly() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let (symbol_id, ..) = stored_symbol(&daemon, "alpha");

    for query in [
        "/graph/query?kind=code".to_owned(),
        "/graph/query?kind=code&limit=5".to_owned(),
        "/graph/query?kind=code&query=alpha".to_owned(),
        "/graph/query?kind=code&path=".to_owned(),
        format!("/graph/query?kind=code&node={symbol_id}"),
    ] {
        let (status, error) = daemon.get(&query);
        assert_eq!(status, 400, "{query}: {error}");
        assert_eq!(error["error"], "kind=code needs a path prefix", "{query}: {error}");
    }
}

/// S4 (preserve): the node-lookup forms keep their previous answer byte for
/// byte — the `kind=code` branch is keyed on the exact value only, so an id or
/// name lookup still resolves through the graph walk.
#[test]
fn graph_query_node_forms_are_unchanged() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let (_, subject_node_id) = capture_fact(&daemon, "Preserve Node Subject", "affects");

    let by_name = expect_ok(daemon.get("/graph/query?query=Preserve%20Node%20Subject"));
    assert_eq!(
        by_name,
        json!({
            "rows": [],
            "node_id": subject_node_id,
            "depth": 2,
            "requested_depth": 2,
            "truncated": false,
            "bytes": 2,
        }),
        "the name form answers the same envelope"
    );

    let by_id = expect_ok(daemon.get(&format!("/graph/query?node={subject_node_id}")));
    assert_eq!(by_id, by_name, "the id form answers the same envelope");

    // Every other `kind` value is outside the code branch: the lookup runs.
    let other_kind = expect_ok(daemon.get(&format!("/graph/query?node={subject_node_id}&kind=node")));
    assert_eq!(other_kind, by_name, "kind=node is still a node lookup");

    // And the unfiltered endpoint still needs one of the two lookup forms.
    let (status, error) = daemon.get("/graph/query");
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["error"], "node (id) or query (node name) is required");
}

// ---------------------------------------------------------------------------
// POST /sync `paths` — the bounded subset sync (unit E, S1–S5)
// ---------------------------------------------------------------------------

/// The frozen F3 note: the caller is told the filter bounds the file phase and
/// nothing else. `in_scope`/`total` are the numbers the plan measured.
fn paths_note(in_scope: u64, total: u64) -> String {
    format!("paths filter applied to the file phase only ({in_scope} of {total} files in scope)")
}

/// The named note of one `/sync` answer, or `None` when it is absent.
fn has_note(report: &Value, expected: &str) -> bool {
    report["notes"]
        .as_array()
        .expect("notes array")
        .iter()
        .any(|note| note.as_str() == Some(expected))
}

/// S1 + S5: `paths` bounds the file phase — the dirty in-scope file is
/// re-parsed (its row and symbols refreshed) while the dirty out-of-scope file's
/// stored state, symbols included, is untouched; the response says so.
#[test]
fn paths_sync_reparses_only_the_in_scope_file() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    let in_scope_row_before = stored_file_row(&daemon, "crates/engine/src/core.ts");
    let out_of_scope_row_before = stored_file_row(&daemon, "src/a.ts");
    let out_of_scope_symbols_before = stored_symbol_rows(&daemon, "src/a.ts");

    // Both files change on disk: one inside the requested prefix, one outside.
    std::fs::write(
        repo.root.join("crates/engine/src/core.ts"),
        "export function helper(n: number): number { return n * 2; }\nexport class Engine { step(): number { return helper(1); } }\nexport function added(): number { return 2; }\n",
    )
    .expect("dirty the in-scope file");
    std::fs::write(
        repo.root.join("src/a.ts"),
        "export function alpha(x: number): number { return x + 1; }\nexport function beta(): number { return 2; }\n",
    )
    .expect("dirty the out-of-scope file");

    let report = sync_with_paths(&daemon, &repo.root, Some(json!(["crates/engine/src"])));

    // The file phase is the subset: one file scanned, parsed, persisted.
    assert_eq!(report["files_scanned"], 1, "the scan is the in-scope subset: {report}");
    assert_eq!(report["files_parsed"], 1, "the dirty in-scope file is re-parsed: {report}");
    assert_eq!(report["files_persisted"], 1, "{report}");
    assert_eq!(report["files_skipped"], 0, "{report}");
    assert_eq!(
        report["drift"],
        json!({"current": 1, "changed": 0, "missing": 0, "unknown": 0}),
        "drift reconciles the in-scope subset only: {report}"
    );

    // S5: the honest contract note, with the measured numbers.
    let expected_note = paths_note(1, 4);
    assert!(
        has_note(&report, &expected_note),
        "the response carries the frozen note {expected_note:?}: {report}"
    );

    // The in-scope file's stored row follows the new bytes and is reconciled.
    let in_scope_row_after = stored_file_row(&daemon, "crates/engine/src/core.ts");
    assert_ne!(
        in_scope_row_after.2, in_scope_row_before.2,
        "the stored content hash is the new one: {in_scope_row_after:?}"
    );
    assert_eq!(in_scope_row_after.3, "current", "the re-parsed file is current");
    let in_scope_symbols: Vec<String> = stored_symbol_rows(&daemon, "crates/engine/src/core.ts")
        .into_iter()
        .map(|(_, name)| name)
        .collect();
    assert_eq!(
        in_scope_symbols,
        vec!["helper".to_owned(), "Engine".to_owned(), "step".to_owned(), "added".to_owned()],
        "the new declaration is persisted"
    );

    // The out-of-scope file is dirty on disk and untouched in the store: same
    // file row (hash, stat, drift) and the same symbol rows, same ids.
    assert_eq!(
        stored_file_row(&daemon, "src/a.ts"),
        out_of_scope_row_before,
        "an out-of-scope file's stored row is untouched"
    );
    assert_eq!(
        stored_symbol_rows(&daemon, "src/a.ts"),
        out_of_scope_symbols_before,
        "an out-of-scope file's symbol rows are untouched"
    );
}

/// S2: `paths: []` and a missing `paths` key are today's behavior — the full
/// incremental scan, the same answer, and no filter note in either.
#[test]
fn empty_and_missing_paths_keep_the_full_sync() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    let empty = sync_with_paths(&daemon, &repo.root, Some(json!([])));
    let missing = sync_with_paths(&daemon, &repo.root, None);

    assert_eq!(empty["files_scanned"], 4, "the full tree is scanned: {empty}");
    assert_eq!(missing["files_scanned"], 4, "{missing}");
    assert_eq!(
        without_timings(empty.clone()),
        without_timings(missing.clone()),
        "an empty array and a missing key answer the same"
    );
    for report in [&empty, &missing] {
        assert!(
            !report["notes"]
                .as_array()
                .expect("notes array")
                .iter()
                .any(|note| note.as_str().is_some_and(|note| note.starts_with("paths filter"))),
            "no filter note without a filter: {report}"
        );
    }
}

/// S3: path hygiene fails closed — a `..` segment and an empty entry are `400`s
/// that name the entry and write nothing; an absolute-looking entry is
/// normalized by stripping its leading slash (the chosen behavior, pinned
/// against the relative form).
#[test]
fn paths_reject_parent_segments_and_empty_entries_and_normalize_absolute() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let files = count(&daemon, "mq_files");
    let symbols = count(&daemon, "mq_code_symbols");

    let (status, error) = daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "paths": ["crates/engine/../daemon/src"]}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|message| message.contains("crates/engine/../daemon/src")),
        "the message names the entry: {error}"
    );

    let (status, error) = daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "paths": [""]}),
    );
    assert_eq!(status, 400, "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|message| message.contains("\"\"") && message.contains("empty")),
        "the message names the empty entry: {error}"
    );

    assert_eq!(count(&daemon, "mq_files"), files, "a rejected request writes no file row");
    assert_eq!(
        count(&daemon, "mq_code_symbols"),
        symbols,
        "a rejected request writes no symbol row"
    );

    // The chosen absolute-path behavior: the leading slash is stripped, so the
    // entry means exactly what its repo-relative form means.
    let absolute = sync_with_paths(&daemon, &repo.root, Some(json!(["/crates/engine/src"])));
    let relative = sync_with_paths(&daemon, &repo.root, Some(json!(["crates/engine/src"])));
    assert_eq!(
        without_timings(absolute.clone()),
        without_timings(relative),
        "an absolute-looking entry is normalized to its relative form: {absolute}"
    );
    assert_eq!(absolute["files_scanned"], 1, "{absolute}");
}

/// S4 + F5: a warm `paths` sync parses nothing — the stat gate still holds
/// inside the subset — while `files_scanned` reports only the in-scope files.
#[test]
fn a_warm_paths_sync_parses_nothing_and_scans_the_subset() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);
    let symbols_before = stored_symbol_rows(&daemon, "crates/engine/src/core.ts");

    let warm = sync_with_paths(&daemon, &repo.root, Some(json!(["crates/engine/src"])));

    assert_eq!(warm["files_scanned"], 1, "only the in-scope file is in the batch: {warm}");
    assert_eq!(warm["files_parsed"], 0, "the stat gate still holds: {warm}");
    assert_eq!(warm["files_skipped"], 1, "{warm}");
    assert_eq!(warm["files_persisted"], 0, "{warm}");
    assert_eq!(warm["symbols"], 0, "no symbol row is rewritten: {warm}");
    assert_eq!(
        warm["timings"]["parse_ms"],
        json!(0),
        "nothing was parsed, so there is no parse time: {warm}"
    );
    assert_eq!(
        stored_symbol_rows(&daemon, "crates/engine/src/core.ts"),
        symbols_before,
        "the warm subset run rewrites nothing"
    );
    assert!(
        has_note(&warm, &paths_note(1, 4)),
        "the note reports the subset: {warm}"
    );
}

/// F2: prefixes union, a file-exact prefix is its own scope, and a prefix that
/// matches nothing contributes zero files instead of an error or a guess.
#[test]
fn paths_union_prefixes_and_a_prefix_that_matches_nothing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    add_crates_slice(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo.root);

    let report = sync_with_paths(
        &daemon,
        &repo.root,
        Some(json!(["crates/engine/src", "src/b.ts", "nothing/here"])),
    );

    assert_eq!(report["files_scanned"], 2, "the union of the prefixes: {report}");
    assert_eq!(report["files_parsed"], 0, "both in-scope files are warm: {report}");
    assert_eq!(report["files_skipped"], 2, "{report}");
    assert_eq!(
        report["drift"],
        json!({"current": 2, "changed": 0, "missing": 0, "unknown": 0}),
        "the drift reconcile covers the union only: {report}"
    );
    assert!(
        has_note(&report, &paths_note(2, 4)),
        "the unknown-entry prefix is not an error and adds no file: {report}"
    );
}
