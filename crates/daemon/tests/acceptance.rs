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

use common::{Daemon, MiniRepo, expect_ok, urlencode};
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

/// `/sync` for one root with the daemon's own scope named explicitly: every pin
/// below describes an explicitly same-scope sync, so it is unaffected by F3
/// (a root with no scope named syncs into the root's resolved scope, which has
/// its own test).
fn sync(daemon: &Daemon, root: &Path) {
    let report = expect_ok(daemon.post(
        "/sync",
        json!({"root": root.to_string_lossy(), "scope": daemon_scope(daemon)}),
    ));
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
    let mut body = json!({"root": root.to_string_lossy(), "scope": daemon_scope(daemon)});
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

// ---------------------------------------------------------------------------
// Multi-scope serving (unit G1: F1-F6, S1-S5)
// ---------------------------------------------------------------------------

/// A well-formed canonical scope id (`<project>@<8 hex>`) that no resolver
/// produces for a path a test uses, so naming it always names a scope the
/// daemon was not started for.
fn named_scope(project: &str) -> String {
    format!("{project}@0a1b2c3d")
}

/// The daemon's own canonical scope, as `/summary` reports it: the scope a
/// request that names none is served (F1).
fn daemon_scope(daemon: &Daemon) -> String {
    expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("summary carries the canonical scope")
        .to_owned()
}

/// Knowledge rows of one table stored under `scope`: those tables key the scope
/// by its integer row, so the join reads the canonical TEXT id.
fn count_in_scope(daemon: &Daemon, table: &str, scope: &str) -> i64 {
    store(daemon)
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM {table} t
                   JOIN mq_scopes s ON s.id = t.scope_id
                  WHERE s.scope_id = ?1"
            ),
            [scope],
            |row| row.get(0),
        )
        .unwrap_or_else(|error| panic!("count {table} in {scope}: {error}"))
}

/// Code-graph rows of one table stored under `scope` (those tables key the
/// scope by the canonical TEXT id directly).
fn count_text_scope(daemon: &Daemon, table: &str, scope: &str) -> i64 {
    store(daemon)
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE scope_id = ?1"),
            [scope],
            |row| row.get(0),
        )
        .unwrap_or_else(|error| panic!("count {table} in {scope}: {error}"))
}

/// Whether `scope` already has its `mq_scopes` row (write endpoints create it
/// on demand, F4).
fn scope_row_exists(daemon: &Daemon, scope: &str) -> bool {
    store(daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_scopes WHERE scope_id = ?1",
            [scope],
            |row| row.get::<_, i64>(0),
        )
        .unwrap_or_else(|error| panic!("read mq_scopes for {scope}: {error}"))
        == 1
}

/// Capture one fact, optionally naming its scope in the body (`None` = the
/// request names no scope). The marker lands in the node name and the fact
/// text, so `/search` can find both rows.
fn capture_in(daemon: &Daemon, scope: Option<&str>, marker: &str) -> Value {
    let mut body = json!({
        "text": format!("{marker} marker fact"),
        "node": format!("{marker} Marker"),
        "predicate": "marks",
        "object": "a named scope",
        "evidence": [{"source_type": "file", "uri": "src/scope.rs", "locator": "L1"}],
    });
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    expect_ok(daemon.post("/capture", body))
}

/// Row labels of one `/search` answer, optionally for a named scope.
fn search_labels(daemon: &Daemon, term: &str, scope: Option<&str>) -> Vec<String> {
    let mut path = format!("/search?q={}", urlencode(term));
    if let Some(scope) = scope {
        path.push_str(&format!("&scope={}", urlencode(scope)));
    }
    let page = expect_ok(daemon.get(&path));
    page["rows"]
        .as_array()
        .expect("rows array")
        .iter()
        .map(|row| row["label"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// `GET /graph/query?kind=code&path=src` for one named scope.
fn code_listing(daemon: &Daemon, scope: &str) -> Value {
    expect_ok(daemon.get(&format!(
        "/graph/query?kind=code&path=src&scope={}",
        urlencode(scope)
    )))
}

/// The symbol names of one scope's `src/` listing.
fn code_symbol_names(daemon: &Daemon, scope: &str) -> Vec<String> {
    code_listing(daemon, scope)["symbols"]
        .as_array()
        .expect("symbols array")
        .iter()
        .map(|row| row["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// S1 + F4 + F6 (writes): `/capture` and `/link` accept a named scope in both the
/// body and the query form and write ONLY under it — the scope row is created
/// on demand, and the daemon's own scope keeps none of it.
#[test]
fn capture_and_link_into_a_named_scope_write_only_there() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let own = daemon_scope(&daemon);
    let zone_a = named_scope("zone-a");
    let zone_b = named_scope("zone-b");
    assert!(!scope_row_exists(&daemon, &zone_a), "the scope does not exist yet");

    // Body form (F2).
    let captured = capture_in(&daemon, Some(&zone_a), "Alpha");
    let fact_a = captured["fact_id"].as_i64().expect("fact id");
    // Query form: the same name, carried by the existing query parameter.
    let linked = expect_ok(daemon.post(
        &format!("/link?scope={}", urlencode(&zone_a)),
        json!({"from_node": "Alpha Marker", "to_node": "Alpha Target", "kind": "affects"}),
    ));
    let edge_a = linked["edge_id"].as_i64().expect("edge id");
    let captured_b = capture_in(&daemon, Some(&zone_b), "Beta");
    assert!(
        captured_b["fact_id"].as_i64().is_some_and(|id| id > 0),
        "{captured_b}"
    );

    // The write created both scope rows on demand (F4).
    assert!(scope_row_exists(&daemon, &zone_a), "the capture created the scope row");
    assert!(scope_row_exists(&daemon, &zone_b));

    // Facts: one in each scope, none anywhere else.
    assert_eq!(count_in_scope(&daemon, "mq_facts", &zone_a), 1);
    assert_eq!(count_in_scope(&daemon, "mq_facts", &zone_b), 1);
    assert_eq!(count(&daemon, "mq_facts"), 2, "two facts total, one per scope");
    // Nodes: A holds the captured subject plus the link's target (the link
    // source reuses the captured node); B holds its own subject.
    assert_eq!(count_in_scope(&daemon, "mq_nodes", &zone_a), 2, "subject + target");
    assert_eq!(count_in_scope(&daemon, "mq_nodes", &zone_b), 1);
    // Edges: only A's bridge.
    assert_eq!(count_in_scope(&daemon, "mq_edges", &zone_a), 1);
    assert_eq!(count_in_scope(&daemon, "mq_edges", &zone_b), 0);
    assert_ne!(edge_a, 0);
    // The daemon's own scope keeps nothing from either write.
    assert_eq!(count_in_scope(&daemon, "mq_facts", &own), 0, "the own scope stays empty");
    assert_eq!(count_in_scope(&daemon, "mq_nodes", &own), 0);
    assert_eq!(count_in_scope(&daemon, "mq_edges", &own), 0);

    // F4 (trace): the fact is readable in its own scope, and another scope does
    // not see it.
    let trace = expect_ok(daemon.get(&format!("/trace/{fact_a}?scope={}", urlencode(&zone_a))));
    assert_eq!(trace["fact_id"], json!(fact_a), "{trace}");
    let (status, error) = daemon.get(&format!("/trace/{fact_a}?scope={}", urlencode(&zone_b)));
    assert_eq!(status, 404, "{error}");
    assert!(
        error["error"].as_str().is_some_and(|text| text.contains("not found")),
        "{error}"
    );
}

/// S2 + F4 + F6 (reads): every read endpoint answers the named scope only — two
/// scopes holding different halves of one repo answer disjoint `search`,
/// `kind=code` and node-lookup rows — and a well-formed scope nothing was
/// written to answers empty instead of an error.
#[test]
fn reads_of_named_scopes_stay_inside_their_scope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    let zone_a = named_scope("zone-a");
    let zone_b = named_scope("zone-b");
    let unknown = named_scope("zone-c");

    // One half of the fixture per scope: `src/a.ts` declares `alpha`, `src/b.ts`
    // declares `Beta` and its method `run`.
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": zone_a, "paths": ["src/a.ts"]}),
    ));
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": zone_b, "paths": ["src/b.ts"]}),
    ));
    capture_in(&daemon, Some(&zone_a), "Alpha");
    capture_in(&daemon, Some(&zone_b), "Beta");

    // FTS search: the shared term matches each scope's own rows only.
    let a = search_labels(&daemon, "marker", Some(&zone_a));
    assert!(!a.is_empty(), "scope A holds its own marker rows");
    assert!(a.iter().all(|label| label.contains("Alpha")), "A's rows only: {a:?}");
    let b = search_labels(&daemon, "marker", Some(&zone_b));
    assert!(!b.is_empty(), "scope B holds its own marker rows");
    assert!(b.iter().all(|label| label.contains("Beta")), "B's rows only: {b:?}");
    assert!(
        search_labels(&daemon, "marker", Some(&unknown)).is_empty(),
        "an unwritten scope answers empty, not another scope's rows"
    );

    // The code graph answers per scope: the symbols each sync persisted.
    let mut names_a = code_symbol_names(&daemon, &zone_a);
    names_a.sort();
    assert_eq!(names_a, vec!["alpha".to_owned()]);
    let mut names_b = code_symbol_names(&daemon, &zone_b);
    names_b.sort();
    assert_eq!(names_b, vec!["Beta".to_owned(), "run".to_owned()]);
    assert_eq!(count_text_scope(&daemon, "mq_code_symbols", &zone_a), 1);
    assert_eq!(count_text_scope(&daemon, "mq_code_symbols", &zone_b), 2);
    let empty = code_listing(&daemon, &unknown);
    assert_eq!(empty["count"], json!(0), "{empty}");
    assert_eq!(empty["symbols"], json!([]));
    assert_eq!(empty["truncated"], json!(false));

    // Node lookup: B's subject is not resolvable in A, and is in B.
    let (status, error) = daemon.get(&format!(
        "/graph/query?query={}&scope={}",
        urlencode("Beta Marker"),
        urlencode(&zone_a)
    ));
    assert_eq!(status, 404, "{error}");
    let found = expect_ok(daemon.get(&format!(
        "/graph/query?query={}&scope={}",
        urlencode("Beta Marker"),
        urlencode(&zone_b)
    )));
    assert!(
        found["node_id"].as_i64().is_some_and(|id| id > 0),
        "B's own node resolves in B: {found}"
    );

    // The review queue is per scope too.
    for scope in [&zone_a, &unknown] {
        let queue = expect_ok(daemon.post("/review", json!({"scope": scope})));
        assert_eq!(queue["candidates"], json!([]), "{queue}");
    }
}

/// S3 + F3: `/sync` with a root and no explicit scope syncs into that root's
/// canonical scope (resolved with the engine resolver), and an explicit `scope`
/// wins over the resolved one.
#[test]
fn sync_resolves_the_root_scope_and_an_explicit_scope_wins() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    // A `.git` directory is the whole git anchor the resolver reads, so this
    // fixture repo has a canonical scope of its own without a git binary.
    std::fs::create_dir_all(repo.root.join(".git")).expect("mark the fixture repo");
    let daemon = Daemon::spawn(temp.path());
    let own = daemon_scope(&daemon);
    let resolved = engine::scope::resolve(&repo.root, &engine::scope::ConfigBindings::load(), None)
        .expect("the fixture repo resolves to one scope")
        .to_string();
    assert_ne!(resolved, own, "the fixture repo is not the daemon's own scope");
    assert_eq!(count_text_scope(&daemon, "mq_files", &resolved), 0);

    // No scope named: the root decides.
    let report = expect_ok(daemon.post("/sync", json!({"root": repo.root.to_string_lossy()})));
    assert!(
        report["symbols"].as_u64().is_some_and(|symbols| symbols > 0),
        "the fixture indexes symbols: {report}"
    );
    assert_eq!(
        count_text_scope(&daemon, "mq_files", &resolved),
        2,
        "the fixture's two sources landed in the resolved scope"
    );
    assert!(count_text_scope(&daemon, "mq_code_symbols", &resolved) > 0);
    assert_eq!(
        count_text_scope(&daemon, "mq_files", &own),
        0,
        "the daemon's own scope stays untouched"
    );

    // Both named: the explicit scope wins, the root is only the source tree.
    let zone = named_scope("explicit-zone");
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": zone}),
    ));
    assert_eq!(count_text_scope(&daemon, "mq_files", &zone), 2);
    assert_eq!(
        count_text_scope(&daemon, "mq_files", &resolved),
        2,
        "the second sync moved nothing out of the resolved scope"
    );
    assert_eq!(
        count_text_scope(&daemon, "mq_code_symbols", &zone),
        count_text_scope(&daemon, "mq_code_symbols", &resolved),
        "the explicit scope owns its own symbol rows"
    );
    assert_eq!(count_text_scope(&daemon, "mq_files", &own), 0);
}

/// S4: a malformed scope id is a `400` that names the value, in the query form
/// and in the body form, and a rejected request writes nothing.
#[test]
fn malformed_scope_ids_are_rejected_by_name() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let malformed = [
        "no-at-sign",      // no canonical separator
        "zone@xyz12345",   // the digest is not hex
        "zone@0123456",    // the digest is seven digits
        "zone@012345678",  // the digest is nine digits
        "@01234567",       // no project half
        "Zone A@01234567", // the project half is not normalized
    ];

    for raw in malformed {
        let (status, error) = daemon.get(&format!("/search?q=marker&scope={}", urlencode(raw)));
        assert_eq!(status, 400, "query form {raw:?}: {error}");
        assert!(
            error["error"].as_str().is_some_and(|text| text.contains(raw)),
            "the message names {raw:?}: {error}"
        );

        let (status, error) =
            daemon.post("/capture", json!({"text": "rejected scope", "scope": raw}));
        assert_eq!(status, 400, "body form {raw:?}: {error}");
        assert!(
            error["error"].as_str().is_some_and(|text| text.contains(raw)),
            "the message names {raw:?}: {error}"
        );
    }

    // F2 (fail closed): a rejected request stores nothing, creates no scope row,
    // and a well-formed id in either form is still accepted.
    assert_eq!(count(&daemon, "mq_facts"), 0, "a rejected write stores no fact");
    assert_eq!(count(&daemon, "mq_scopes"), 0, "a rejected request creates no scope row");
    let accepted = named_scope("well-formed");
    assert!(search_labels(&daemon, "marker", Some(&accepted)).is_empty());
    assert!(scope_row_exists(&daemon, &accepted), "a read of a named scope ensures its row");
}

/// S5 + F1 (preserve): a request that names no scope is served the daemon's own
/// canonical scope exactly as before, `/summary` and `/status` still describe
/// that scope, and the v1 "serves one scope only" `400` is gone — another
/// well-formed scope answers `200` with its own (empty) data.
#[test]
fn an_unnamed_request_keeps_the_daemon_scope_and_another_scope_answers_200() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let own = daemon_scope(&daemon);
    let elsewhere = named_scope("elsewhere");

    // No scope named: writes and reads keep the daemon's own scope.
    let captured = capture_in(&daemon, None, "Own");
    let fact = captured["fact_id"].as_i64().expect("fact id");
    assert_eq!(count_in_scope(&daemon, "mq_facts", &own), 1);
    assert!(
        !search_labels(&daemon, "marker", None).is_empty(),
        "the own-scope fact stays searchable without a scope"
    );
    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(summary["scope"], json!(own), "{summary}");
    assert_eq!(summary["totals"]["facts_total"], json!(1), "{summary}");
    let status = expect_ok(daemon.get("/status"));
    assert_eq!(status["scope"], json!(own), "{status}");

    // The rewritten v1 rule: another well-formed scope is served, not refused.
    assert!(search_labels(&daemon, "marker", Some(&elsewhere)).is_empty());
    let review = expect_ok(daemon.post("/review", json!({"scope": elsewhere})));
    assert_eq!(review["candidates"], json!([]), "{review}");
    assert_eq!(review["reviewed"], json!(0));
    let metrics = expect_ok(daemon.get(&format!("/metrics?scope={}", urlencode(&elsewhere))));
    assert_eq!(metrics["scope"], json!(elsewhere), "{metrics}");
    assert_eq!(metrics["operations"], json!([]), "no series in an unwritten scope");
    let listing = code_listing(&daemon, &elsewhere);
    assert_eq!(listing["count"], json!(0), "{listing}");

    // The daemon's own trace still answers its own fact; another scope does not
    // see it.
    let trace = expect_ok(daemon.get(&format!("/trace/{fact}")));
    assert_eq!(trace["fact_id"], json!(fact), "{trace}");
    let (status, error) = daemon.get(&format!("/trace/{fact}?scope={}", urlencode(&elsewhere)));
    assert_eq!(status, 404, "{error}");
}

/// S5 (read surfaces): `/summary` and `/status` resolve the caller's named scope
/// like every other scoped endpoint, so `quipu_brief`/`quipu_status` describe the
/// caller's project instead of the service daemon's cwd. The unnamed half stays
/// the daemon's own scope and is pinned by
/// `an_unnamed_request_keeps_the_daemon_scope_and_another_scope_answers_200`.
#[test]
fn summary_and_status_serve_the_caller_named_scope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let own = daemon_scope(&daemon);
    let elsewhere = named_scope("elsewhere");

    // The daemon's own scope owns one fact and the named scope owns nothing, so
    // a payload that still describes the daemon's data cannot pass as the
    // caller's: both the scope name and the zeroed totals are asserted.
    capture_in(&daemon, None, "Own");

    let summary = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&elsewhere))));
    assert_eq!(summary["scope"], json!(elsewhere), "{summary}");
    assert_eq!(summary["totals"]["facts_total"], json!(0), "{summary}");
    assert_eq!(summary["totals"]["facts"], json!(0), "{summary}");
    assert_eq!(summary["totals"]["nodes"], json!(0), "{summary}");
    assert_eq!(summary["totals"]["edges"], json!(0), "{summary}");

    let status = expect_ok(daemon.get(&format!("/status?scope={}", urlencode(&elsewhere))));
    assert_eq!(status["scope"], json!(elsewhere), "{status}");

    // Naming another scope changes nothing about the daemon's own answer.
    let own_summary = expect_ok(daemon.get("/summary"));
    assert_eq!(own_summary["scope"], json!(own), "{own_summary}");
    assert_eq!(own_summary["totals"]["facts_total"], json!(1), "{own_summary}");
    let own_status = expect_ok(daemon.get("/status"));
    assert_eq!(own_status["scope"], json!(own), "{own_status}");

    // A value that is not a canonical id is the shared `parse_scope` 400, named
    // by value, on both read surfaces.
    for path in ["/summary", "/status"] {
        let (code, error) = daemon.get(&format!("{path}?scope=no-at-sign"));
        assert_eq!(code, 400, "{path}: {error}");
        assert!(
            error["error"]
                .as_str()
                .is_some_and(|text| text.contains("no-at-sign")),
            "{path} names the refused value: {error}"
        );
    }
}

/// F6 (jobs): the sync queue is per scope — a scope holding a queued job is not
/// drainable from another scope, and the other scope's run leaves that queue
/// exactly as it was.
#[test]
fn the_job_queue_is_per_scope() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let daemon = Daemon::spawn(temp.path());
    let own = daemon_scope(&daemon);
    let zone_a = named_scope("zone-a");
    let zone_b = named_scope("zone-b");

    // A manifest version bump inside scope A enqueues one `evidence_fetch` job
    // there (the queue is written by the sync, never seeded by this test).
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": zone_a}),
    ));
    repo.bump_version("2.0.0");
    let second = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy(), "scope": zone_a}),
    ));
    assert_eq!(second["jobs_enqueued"], 1, "the bump queues in A: {second}");
    // `mq_sync_jobs` keys the scope by the canonical TEXT id.
    assert_eq!(count_text_scope(&daemon, "mq_sync_jobs", &zone_a), 1);
    assert_eq!(
        count_text_scope(&daemon, "mq_sync_jobs", &own),
        0,
        "nothing queued in the own scope"
    );

    // Scope B has nothing to run, and running there dequeues nothing of A's.
    let elsewhere = expect_ok(daemon.post("/jobs/run", json!({"scope": zone_b})));
    assert_eq!(elsewhere["executed"], json!(0), "{elsewhere}");
    assert_eq!(elsewhere["job"], Value::Null, "{elsewhere}");
    assert_eq!(
        count_text_scope(&daemon, "mq_sync_jobs", &zone_a),
        1,
        "A's queued job is still queued after B's run"
    );
    assert_eq!(count_text_scope(&daemon, "mq_sync_jobs", &zone_b), 0);
}

// ---------------------------------------------------------------------------
// Scope naming (unit G5: F1/F2, S1/S2)
// ---------------------------------------------------------------------------

/// S1 + F1: `GET /scope?root=<path>` answers that root's canonical scope with
/// the engine resolver, two roots answer two ids, and the answer is read-only:
/// resolving never creates a scope row.
#[test]
fn scope_endpoint_resolves_a_root_and_writes_nothing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = MiniRepo::new(temp.path());
    let nested = MiniRepo::new(&temp.path().join("elsewhere"));
    // A `.git` directory is the whole git anchor the resolver reads (see
    // `sync_resolves_the_root_scope_and_an_explicit_scope_wins`).
    for fixture in [&repo, &nested] {
        std::fs::create_dir_all(fixture.root.join(".git")).expect("mark the fixture repo");
    }
    let daemon = Daemon::spawn(temp.path());

    let first = expect_ok(daemon.get(&format!(
        "/scope?root={}",
        urlencode(&repo.root.to_string_lossy())
    )));
    let expected = engine::scope::resolve(&repo.root, &engine::scope::ConfigBindings::load(), None)
        .expect("the fixture repo resolves to one scope")
        .to_string();
    assert_eq!(first["scope"], json!(expected), "{first}");
    assert_eq!(
        first["root"],
        json!(std::fs::canonicalize(&repo.root).expect("canonical fixture root").to_string_lossy()),
        "the answer names the canonicalized root it resolved: {first}"
    );

    // A second root is a second scope: the answer follows the root it is asked
    // about, never the daemon's own working directory.
    let second = expect_ok(daemon.get(&format!(
        "/scope?root={}",
        urlencode(&nested.root.to_string_lossy())
    )));
    assert_ne!(second["scope"], first["scope"], "{second}");
    assert_eq!(
        second["scope"],
        json!(engine::scope::resolve(&nested.root, &engine::scope::ConfigBindings::load(), None)
            .expect("the nested fixture repo resolves to one scope")
            .to_string()),
        "{second}"
    );

    // F1: reading a scope is not writing one — no scope row, and a repeat call
    // answers the same id.
    assert_eq!(count(&daemon, "mq_scopes"), 0, "resolving a root creates no scope row");
    let again = expect_ok(daemon.get(&format!(
        "/scope?root={}",
        urlencode(&repo.root.to_string_lossy())
    )));
    assert_eq!(again, first, "the resolver is deterministic");
    assert_eq!(count(&daemon, "mq_scopes"), 0);
}

/// S2 + F1: a missing `root` is a `400` naming the parameter, a root that does
/// not exist and an ambiguous root are `400`s that name what failed, and no
/// rejection writes anything.
#[test]
fn scope_endpoint_requires_a_root_and_fails_closed() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, error) = daemon.get("/scope");
    assert_eq!(status, 400, "{error}");
    assert_eq!(error["error"], json!("root is required"), "{error}");
    let (status, error) = daemon.get("/scope?root=");
    assert_eq!(status, 400, "an empty root is a missing root: {error}");
    assert_eq!(error["error"], json!("root is required"), "{error}");

    // A path that is not there is never resolved into an auto scope (that is
    // exactly the junk scope this unit removes): fail closed, name the path.
    let missing = temp.path().join("no-such-project");
    let (status, error) = daemon.get(&format!(
        "/scope?root={}",
        urlencode(&missing.to_string_lossy())
    ));
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(
        message.contains(&*missing.to_string_lossy()),
        "the refusal names the root it could not resolve: {message}"
    );

    // Ambiguity is the resolver's own refusal, passed through verbatim: two
    // candidate repos directly under one root (its own `.git` is what makes a
    // child a candidate).
    let parent = temp.path().join("ambiguous");
    let mut candidates = Vec::new();
    for name in ["one", "two"] {
        let root = parent.join(name);
        std::fs::create_dir_all(root.join(".git")).expect("mark the fixture repo");
        candidates.push(std::fs::canonicalize(&root).expect("canonical fixture root"));
    }
    let (status, error) = daemon.get(&format!("/scope?root={}", urlencode(&parent.to_string_lossy())));
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(
        message.contains("ambiguous scope (fail-closed D10/D15)"),
        "the resolver's own message travels: {message}"
    );
    for candidate in &candidates {
        assert!(
            message.contains(&*candidate.to_string_lossy()),
            "the refusal lists candidate {candidate:?}: {message}"
        );
    }

    assert_eq!(count(&daemon, "mq_scopes"), 0, "a rejected resolution writes nothing");
}

// ---------------------------------------------------------------------------
// Decision briefing (unit G6: F1, S7/S8)
// ---------------------------------------------------------------------------

/// Capture one fact whose text is exactly `text` in `scope`; a distinct subject
/// node per fact keeps two captures from deduping onto one row. Returns the
/// fact id.
fn capture_decision(daemon: &Daemon, scope: &str, subject: &str, text: &str) -> i64 {
    let captured = expect_ok(daemon.post(
        "/capture",
        json!({
            "scope": scope,
            "text": text,
            "node": subject,
            "predicate": "marks",
            "object": "the briefing fixture",
            "evidence": [{"source_type": "file", "uri": "src/decisions.rs", "locator": "L1"}],
        }),
    ));
    captured["fact_id"].as_i64().expect("fact id")
}

/// Seed the stored fields the briefing filters on. The daemon is the writer of
/// the row (a capture put it there); the test sets one row's state directly,
/// exactly like `mark_stored_errors` in `tests/pipeline.rs`.
fn seed_fact_state(
    daemon: &Daemon,
    fact_id: i64,
    lifecycle: &str,
    freshness: &str,
    occurrences: i64,
) {
    let updated = store(daemon)
        .execute(
            "UPDATE mq_facts
                SET lifecycle_state = ?1, derived_freshness = ?2, occurrence_count = ?3
              WHERE id = ?4",
            rusqlite::params![lifecycle, freshness, occurrences, fact_id],
        )
        .expect("seed the stored fact state");
    assert_eq!(updated, 1, "exactly one stored row for fact {fact_id}");
}

/// `GET /decisions` for one named scope, with extra query parameters appended.
fn decisions(daemon: &Daemon, scope: &str, extra: &str) -> Value {
    expect_ok(daemon.get(&format!("/decisions?scope={}{extra}", urlencode(scope))))
}

/// The `facts` ids of one briefing answer, in payload order.
fn decision_ids(payload: &Value) -> Vec<i64> {
    payload["facts"]
        .as_array()
        .expect("facts array")
        .iter()
        .map(|fact| fact["id"].as_i64().expect("fact id"))
        .collect()
}

/// S7 + F1: the briefing lists ONLY the validated and active facts of the named
/// scope, in `occurrence_count DESC, id ASC` order, and carries the frozen
/// envelope (`scope`, `count`, `facts{id,class,text}`, `truncated`).
#[test]
fn decisions_list_the_validated_facts_in_salience_order() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = named_scope("briefing");

    let low = capture_decision(&daemon, &scope, "Low Marker", "low salience decision");
    let disputed = capture_decision(&daemon, &scope, "Disputed Marker", "disputed decision");
    let stale = capture_decision(&daemon, &scope, "Stale Marker", "stale decision");
    let top = capture_decision(&daemon, &scope, "Top Marker", "top decision");
    let runner_up = capture_decision(&daemon, &scope, "RunnerUp Marker", "second top decision");
    let middle = capture_decision(&daemon, &scope, "Middle Marker", "middle decision");

    seed_fact_state(&daemon, low, "validated", "active", 2);
    seed_fact_state(&daemon, disputed, "disputed", "active", 99);
    seed_fact_state(&daemon, stale, "validated", "needs_review", 98);
    seed_fact_state(&daemon, top, "validated", "active", 9);
    seed_fact_state(&daemon, runner_up, "validated", "active", 9);
    seed_fact_state(&daemon, middle, "validated", "active", 5);

    let briefing = decisions(&daemon, &scope, "");

    // The frozen envelope, key for key.
    let mut keys: Vec<&str> = briefing
        .as_object()
        .expect("briefing object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["count", "facts", "scope", "truncated"], "{briefing}");
    assert_eq!(briefing["scope"], json!(scope), "{briefing}");
    assert_eq!(briefing["truncated"], json!(false), "the fixture fits one page: {briefing}");
    assert_eq!(briefing["count"], json!(4), "count is the page size: {briefing}");

    // Salience order, and the excluded states are absent: the disputed fact
    // (lifecycle) and the stale one (freshness) never reach a briefing.
    assert_eq!(
        decision_ids(&briefing),
        vec![top, runner_up, middle, low],
        "occurrence_count DESC then id ASC: {briefing}"
    );
    let facts = briefing["facts"].as_array().expect("facts array");
    assert_eq!(facts[0]["text"], json!("top decision"), "{briefing}");
    assert_eq!(
        facts[0]["class"],
        json!("marks"),
        "class is the stored predicate (F1): {briefing}"
    );
    let texts: Vec<&str> = facts
        .iter()
        .map(|fact| fact["text"].as_str().expect("fact text"))
        .collect();
    assert!(
        !texts.contains(&"disputed decision") && !texts.contains(&"stale decision"),
        "only validated + active facts are briefed: {briefing}"
    );
}

/// S7 + F1: one fact's text is capped at 240 characters, and the byte budget
/// drops trailing rows whole (never slicing one) with the `truncated` flag
/// telling the truth about what was dropped.
#[test]
fn decisions_cap_the_text_and_trim_whole_rows_to_the_byte_budget() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = named_scope("budget");

    let long_text = "d".repeat(400);
    let first = capture_decision(&daemon, &scope, "First Marker", &long_text);
    let second = capture_decision(&daemon, &scope, "Second Marker", &long_text);
    seed_fact_state(&daemon, first, "validated", "active", 2);
    seed_fact_state(&daemon, second, "validated", "active", 1);

    let briefing = decisions(&daemon, &scope, "");
    let facts = briefing["facts"].as_array().expect("facts array");
    assert_eq!(facts.len(), 2, "both facts fit the default budget: {briefing}");
    assert_eq!(briefing["truncated"], json!(false), "{briefing}");
    let capped = facts[0]["text"].as_str().expect("fact text");
    assert_eq!(capped.chars().count(), 240, "the text cap is 240 characters");
    assert_eq!(capped, &long_text[..240], "the cap keeps the leading characters");

    // A budget that fits exactly one richer row keeps that row whole and drops
    // the other, reporting the drop.
    let one_row = serde_json::to_vec(&vec![facts[0].clone()]).expect("encode one row");
    let trimmed = decisions(&daemon, &scope, &format!("&max_bytes={}", one_row.len()));
    assert_eq!(trimmed["truncated"], json!(true), "a dropped row is reported: {trimmed}");
    assert_eq!(trimmed["count"], json!(1), "{trimmed}");
    let kept = trimmed["facts"].as_array().expect("facts array");
    assert_eq!(
        kept[0], facts[0],
        "rows are dropped whole, never sliced: {trimmed}"
    );

    // A budget no row fits answers empty and says so.
    let none = decisions(&daemon, &scope, "&max_bytes=1");
    assert_eq!(none["count"], json!(0), "{none}");
    assert_eq!(none["facts"], json!([]), "{none}");
    assert_eq!(none["truncated"], json!(true), "{none}");
}

/// S8 + F1: the endpoint never guesses the caller's scope (an unnamed request
/// is a `400` naming the parameter), an unknown-but-well-formed scope answers
/// empty without creating it, and the endpoint is `GET` only.
#[test]
fn decisions_require_a_scope_and_answer_an_unknown_one_empty() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, error) = daemon.get("/decisions");
    assert_eq!(status, 400, "{error}");
    assert_eq!(
        error["error"],
        json!("scope is required for decisions"),
        "the refusal names what is missing: {error}"
    );

    // A malformed id is the same `400` every scope-reading endpoint gives.
    let (status, error) = daemon.get("/decisions?scope=not-a-scope");
    assert_eq!(status, 400, "{error}");
    assert_eq!(
        error["error"],
        json!("scope must be a canonical <project>@<8 lowercase hex> id, got \"not-a-scope\""),
        "{error}"
    );

    // A well-formed scope nothing was captured in answers empty — and reading it
    // writes nothing, not even the scope row.
    let unknown = named_scope("no-capture-yet");
    let empty = decisions(&daemon, &unknown, "");
    assert_eq!(empty["scope"], json!(unknown), "{empty}");
    assert_eq!(empty["count"], json!(0), "{empty}");
    assert_eq!(empty["facts"], json!([]), "{empty}");
    assert_eq!(empty["truncated"], json!(false), "{empty}");
    assert_eq!(count(&daemon, "mq_scopes"), 0, "a briefing read creates no scope row");
    assert_eq!(count(&daemon, "mq_facts"), 0, "and writes no fact");

    // GET only: a `POST /decisions` is the daemon's method refusal.
    let (status, error) = daemon.post("/decisions", json!({"scope": unknown}));
    assert_eq!(status, 405, "{error}");
    assert_eq!(error["error"], json!("/decisions only accepts GET"), "{error}");
}

// ---------------------------------------------------------------------------
// Service lifecycle (unit G2: F1-F3, S1-S4)
// ---------------------------------------------------------------------------

/// `mnemora service <flags>`: the real binary, captured output.
fn service_cli(args: &[String]) -> std::process::Output {
    std::process::Command::new(common::BIN)
        .arg("service")
        .args(args)
        .output()
        .expect("run mnemora service")
}

/// F1/S1/S2: `mnemora service` prints one systemd --user unit whose ExecStart
/// runs this binary's `run`, and the same inputs always print the same bytes.
#[test]
fn service_prints_a_systemd_user_unit_for_the_given_flags() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    let dir = data_dir.display().to_string();
    // Deliberately not in usage order: the unit is canonical, not input order.
    let output = service_cli(&[
        "--log-level".into(),
        "debug".into(),
        "--data-dir".into(),
        dir.clone(),
        "--bind".into(),
        "127.0.0.1".into(),
        "--port".into(),
        "7501".into(),
    ]);
    assert!(
        output.status.success(),
        "service renders: status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let exec = format!("ExecStart={} run --port 7501 --bind 127.0.0.1 --data-dir {dir}", common::BIN);
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        vec![
            "[Unit]",
            "Description=Mnemora Quipu — graph second brain daemon",
            "After=network.target",
            "",
            "[Service]",
            exec.as_str(),
            "Restart=on-failure",
            "RestartSec=2",
            "Environment=MNEMORA_LOG_LEVEL=debug",
            "",
            "[Install]",
            "WantedBy=default.target",
        ],
        "the frozen unit text (F1)"
    );
    assert!(stdout.ends_with('\n'), "the unit ends with a newline: {stdout:?}");

    // S2: the ExecStart path is the binary that rendered the unit.
    let exec_path = exec
        .strip_prefix("ExecStart=")
        .and_then(|rest| rest.split(' ').next())
        .expect("ExecStart carries the binary path");
    assert_eq!(
        std::fs::canonicalize(exec_path).expect("the ExecStart binary exists"),
        std::fs::canonicalize(common::BIN).expect("the built binary exists"),
        "the unit embeds current_exe(), not a hardcoded path"
    );

    // S1: the same flags in another order are the same unit, byte for byte.
    let again = service_cli(&[
        "--port".into(),
        "7501".into(),
        "--bind".into(),
        "127.0.0.1".into(),
        "--data-dir".into(),
        dir,
        "--log-level".into(),
        "debug".into(),
    ]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(
        String::from_utf8_lossy(&again.stdout),
        stdout,
        "render is deterministic and order-independent"
    );
}

/// F1: a flag the caller did not pass is not invented in the unit — `run`'s own
/// defaults apply.
#[test]
fn service_without_flags_renders_only_the_run_defaults() {
    let output = service_cli(&[]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(&format!("\nExecStart={} run\n", common::BIN)),
        "an unflagged unit runs `run` with the daemon defaults: {stdout}"
    );
    assert!(!stdout.contains("--port"), "{stdout}");
    assert!(!stdout.contains("--data-dir"), "{stdout}");
    assert!(!stdout.contains("Environment="), "no level, no Environment line: {stdout}");
}

/// F2/S3: `--unit-path` writes exactly the rendered unit; a missing parent is an
/// error that writes nothing, and a relative path is refused.
#[test]
fn service_writes_the_unit_to_an_explicit_path_and_refuses_a_missing_parent() {
    let temp = tempfile::tempdir().expect("temp dir");
    let rendered = service_cli(&[]);
    assert!(rendered.status.success(), "{rendered:?}");

    let unit_path = temp.path().join("mnemora.service");
    let written = service_cli(&["--unit-path".into(), unit_path.display().to_string()]);
    assert!(
        written.status.success(),
        "status={} stderr={}",
        written.status,
        String::from_utf8_lossy(&written.stderr)
    );
    assert!(
        written.stdout.is_empty(),
        "the file form prints nothing to stdout: {:?}",
        String::from_utf8_lossy(&written.stdout)
    );
    assert_eq!(
        std::fs::read_to_string(&unit_path).expect("the unit file exists"),
        String::from_utf8_lossy(&rendered.stdout),
        "the file holds exactly the rendered text"
    );

    // Parents are never auto-created.
    let missing = temp.path().join("missing-dir").join("mnemora.service");
    let failed = service_cli(&["--unit-path".into(), missing.display().to_string()]);
    assert!(!failed.status.success(), "a missing parent is an error: {failed:?}");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains(&missing.display().to_string()),
        "the diagnostic names the path: {stderr}"
    );
    assert!(
        !temp.path().join("missing-dir").exists(),
        "no parent directory was created"
    );

    // `--unit-path` is an explicit path: relative is refused, nothing is written.
    let relative = service_cli(&["--unit-path".into(), "mnemora.service".into()]);
    assert!(!relative.status.success(), "a relative path is refused: {relative:?}");
    assert!(
        String::from_utf8_lossy(&relative.stderr).contains("absolute"),
        "the diagnostic asks for an absolute path: {}",
        String::from_utf8_lossy(&relative.stderr)
    );
    assert!(
        !Path::new("mnemora.service").exists(),
        "the refused path was not created"
    );

    // The unit is rendered by the verb-less form; start/stop print commands.
    let with_start = service_cli(&[
        "start".into(),
        "--unit-path".into(),
        unit_path.display().to_string(),
    ]);
    assert!(!with_start.status.success(), "`start --unit-path` is refused: {with_start:?}");
    assert!(
        String::from_utf8_lossy(&with_start.stderr).contains("--unit-path"),
        "the diagnostic names the flag: {}",
        String::from_utf8_lossy(&with_start.stderr)
    );
}

/// F3/S4: `service start`/`stop` are honest sugar — they print the copy-paste
/// block naming `mnemora.service` and touch nothing.
#[test]
fn service_start_and_stop_print_the_copy_paste_commands() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");

    let start = service_cli(&[
        "start".into(),
        "--port".into(),
        "7501".into(),
        "--data-dir".into(),
        data_dir.display().to_string(),
    ]);
    assert!(
        start.status.success(),
        "status={} stderr={}",
        start.status,
        String::from_utf8_lossy(&start.stderr)
    );
    let stdout = String::from_utf8_lossy(&start.stdout);
    assert!(
        stdout.contains(&format!("ExecStart={} run --port 7501", common::BIN)),
        "start prints the unit it validated: {stdout}"
    );
    assert!(
        stdout.contains("systemctl --user daemon-reload\nsystemctl --user enable --now mnemora.service\n"),
        "start prints the two copy-paste lines: {stdout}"
    );
    assert!(
        !data_dir.exists() && !temp.path().join("mnemora.pid").exists(),
        "start is sugar: it creates no data dir and no pidfile"
    );

    let stop = service_cli(&["stop".into()]);
    assert!(
        stop.status.success(),
        "status={} stderr={}",
        stop.status,
        String::from_utf8_lossy(&stop.stderr)
    );
    let stdout = String::from_utf8_lossy(&stop.stdout);
    assert!(
        stdout.contains("systemctl --user disable --now mnemora.service\n"),
        "stop prints the disable-now line: {stdout}"
    );
    assert!(
        stdout.contains("systemctl --user stop mnemora.service\n"),
        "stop prints the plain stop line: {stdout}"
    );
    assert!(!stdout.contains("[Unit]"), "stop prints no unit text: {stdout}");
}

/// PRESERVE (F5): the service work leaves `run`'s flag validation and its
/// "nothing created before the flags are valid" order alone — an unparsable
/// `--port` still fails fast with the same diagnostic.
#[test]
fn run_still_rejects_an_unparsable_port_before_any_state() {
    let temp = tempfile::tempdir().expect("temp dir");
    let data_dir = temp.path().join("data");
    let output = std::process::Command::new(common::BIN)
        .arg("run")
        .arg("--port")
        .arg("nope")
        .arg("--data-dir")
        .arg(&data_dir)
        .output()
        .expect("run mnemora with a bad port");
    assert!(!output.status.success(), "a bad port is fatal: {output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--port must be a TCP port (0..=65535), got \"nope\""),
        "the run diagnostic is unchanged: {stderr}"
    );
    assert!(!data_dir.exists(), "nothing was created");
    assert!(!temp.path().join("mnemora.pid").exists(), "nothing was locked");
}

/// PRESERVE (differential check of the shared flag parser): `ps` reads only the
/// flags it uses — every other value flag the CLI's one parser knows (`--port`,
/// `--bind`, and now `--unit-path`) is accepted and ignored, exactly as the
/// first two already were before this unit. Pinned because adding `--unit-path`
/// to that shared vocabulary changed this command's answer to it.
#[test]
fn ps_ignores_the_value_flags_it_does_not_read() {
    let temp = tempfile::tempdir().expect("temp dir");
    let dir = temp.path().join("data").display().to_string();
    for extra in [
        vec!["--port".to_owned(), "3".to_owned()],
        vec!["--unit-path".to_owned(), "/x".to_owned()],
    ] {
        let output = std::process::Command::new(common::BIN)
            .arg("ps")
            .args(&extra)
            .arg("--data-dir")
            .arg(&dir)
            .output()
            .expect("run mnemora ps");
        assert_eq!(output.status.code(), Some(1), "no pidfile → exit 1: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "mnemora not running\n",
            "{extra:?}"
        );
        assert!(
            output.stderr.is_empty(),
            "an ignored flag prints no diagnostic: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

// ---------------------------------------------------------------------------
// A review decision moves the fact it is about (unit P3)
// ---------------------------------------------------------------------------

/// Capture one claim `Review Marker listens_on <object>` in `scope`: the second
/// capture of a different object is contradictory, so the engine queues a
/// derived `fact_revalidation` candidate naming that fact (knowledge capture).
fn capture_claim(daemon: &Daemon, scope: &str, object: &str) -> Value {
    expect_ok(daemon.post(
        "/capture",
        json!({
            "scope": scope,
            "text": format!("Review Marker listens on {object}"),
            "node": "Review Marker",
            "predicate": "listens_on",
            "object": object,
            "evidence": [{"source_type": "file", "uri": "src/review.rs", "locator": "L1"}],
        }),
    ))
}

/// `GET /trace/{id}` for one fact of `scope`.
fn trace_in(daemon: &Daemon, fact_id: i64, scope: &str) -> Value {
    expect_ok(daemon.get(&format!(
        "/trace/{fact_id}?scope={}",
        urlencode(scope)
    )))
}

/// P3 (live evidence: accepted candidate left its fact `candidate` forever):
/// deciding a `fact_revalidation` candidate through the HTTP path a reviewer
/// uses moves the fact it names — approve promotes it (`validated`+`active`),
/// reject expires it softly, and `revalidate` recovers it. Each assertion reads
/// the fact back through `/trace`, the surface the reviewer sees.
#[test]
fn review_decision_moves_the_fact_it_is_about() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = named_scope("review");

    let supporting = capture_claim(&daemon, &scope, "8080");
    assert_eq!(supporting["class"], json!("complementary"), "{supporting}");
    let contradictory = capture_claim(&daemon, &scope, "9090");
    assert_eq!(contradictory["class"], json!("contradictory"), "{contradictory}");
    let fact = contradictory["fact_id"].as_i64().expect("fact id");
    let candidate = contradictory["review_candidate_id"]
        .as_i64()
        .expect("a contradictory capture queues a candidate");

    // Before the decision: the stored fact waits for review.
    let waiting = trace_in(&daemon, fact, &scope);
    assert_eq!(waiting["lifecycle_state"], json!("disputed"), "{waiting}");
    assert_eq!(waiting["derived_freshness"], json!("needs_review"), "{waiting}");
    assert_eq!(waiting["verdict"], json!("needs_review"), "{waiting}");

    // Approve → promoted, exactly like the lifecycle `revalidate` arm.
    let approved = expect_ok(daemon.post(
        "/review",
        json!({"scope": scope, "kind": "fact_revalidation", "id": candidate, "decision": "approve"}),
    ));
    assert_eq!(approved["candidate"]["status"], json!("approved"), "{approved}");
    let promoted = trace_in(&daemon, fact, &scope);
    assert_eq!(promoted["lifecycle_state"], json!("validated"), "{promoted}");
    assert_eq!(promoted["derived_freshness"], json!("active"), "{promoted}");
    assert_eq!(promoted["verdict"], json!("active"), "{promoted}");
    let queue = expect_ok(daemon.post("/review", json!({"scope": scope, "action": "list"})));
    assert!(
        queue["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .all(|row| row["id"].as_i64() != Some(candidate)),
        "the decided candidate leaves the pending queue: {queue}"
    );

    // Reject (latest decision wins) → expired softly: the row survives.
    let rejected = expect_ok(daemon.post(
        "/review",
        json!({"scope": scope, "id": candidate, "decision": "reject"}),
    ));
    assert_eq!(rejected["candidate"]["status"], json!("rejected"), "{rejected}");
    let expired = trace_in(&daemon, fact, &scope);
    assert_eq!(expired["derived_freshness"], json!("expired"), "{expired}");
    assert_eq!(expired["verdict"], json!("needs_review"), "{expired}");
    assert_eq!(expired["reason"], json!("expired"), "{expired}");
    assert!(
        expired["fact_text"].as_str().is_some_and(|text| !text.is_empty()),
        "an expiry keeps the fact row and its text (D25): {expired}"
    );

    // `revalidate` recovers it: same fact, promoted again.
    let recovered = expect_ok(daemon.post(
        "/review",
        json!({"scope": scope, "kind": "lifecycle", "fact_id": fact, "action": "revalidate"}),
    ));
    assert_eq!(recovered["fact"]["lifecycle_state"], json!("validated"), "{recovered}");
    let promoted_again = trace_in(&daemon, fact, &scope);
    assert_eq!(promoted_again["lifecycle_state"], json!("validated"), "{promoted_again}");
    assert_eq!(promoted_again["derived_freshness"], json!("active"), "{promoted_again}");
    assert_eq!(promoted_again["verdict"], json!("active"), "{promoted_again}");
}

// ---------------------------------------------------------------------------
// The review list filters by status (unit R3, S11)
// ---------------------------------------------------------------------------

/// Capture two contradictory claims about `subject` in `scope` and return the
/// id of the `fact_revalidation` candidate the contradiction queues. A fresh
/// subject keeps each call independent of the candidates the others made.
fn contradictory_candidate(daemon: &Daemon, scope: &str, subject: &str) -> i64 {
    let claim = |object: &str| {
        expect_ok(daemon.post(
            "/capture",
            json!({
                "scope": scope,
                "text": format!("{subject} listens on {object}"),
                "node": subject,
                "predicate": "listens_on",
                "object": object,
                "evidence": [{"source_type": "file", "uri": "src/review.rs", "locator": "L1"}],
            }),
        ))
    };
    let first = claim("8081");
    assert_eq!(first["class"], json!("complementary"), "{first}");
    let second = claim("9091");
    assert_eq!(second["class"], json!("contradictory"), "{second}");
    second["review_candidate_id"]
        .as_i64()
        .expect("a contradictory capture queues a candidate")
}

/// One `POST /review {action:list}` in `scope` with an optional filter: the
/// `rows` it returns (the T9 panel array; `candidates` is its alias).
fn review_list_rows(daemon: &Daemon, scope: &str, filter: Value) -> Vec<Value> {
    let mut body = json!({"scope": scope, "action": "list"});
    if let Value::Object(filter) = filter {
        for (key, value) in filter {
            body[key] = value;
        }
    }
    let listed = expect_ok(daemon.post("/review", body));
    assert_eq!(listed["candidates"], listed["rows"], "rows aliases candidates: {listed}");
    listed["rows"].as_array().expect("rows array").clone()
}

fn row_ids(rows: &[Value]) -> Vec<i64> {
    rows.iter()
        .map(|row| row["id"].as_i64().expect("row id"))
        .collect()
}

/// R3/S11: the review queue's `status` filter (cheap improvements 3+6) shows
/// the reviewer past decisions. The default is untouched — a body with no
/// `status` is the pending queue byte for byte — and a named status serves the
/// decided rows in the same candidate shape, ANDed with an optional `kind`.
#[test]
fn review_list_filters_by_status_with_pending_as_the_default() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = named_scope("review-status");

    // Three contradictions queue three candidates; one is approved, one is
    // dismissed, and the third stays pending, so every status has a row and
    // no filter can pass by returning everything.
    let approved = contradictory_candidate(&daemon, &scope, "Status Approved Marker");
    let dismissed = contradictory_candidate(&daemon, &scope, "Status Dismissed Marker");
    let pending = contradictory_candidate(&daemon, &scope, "Status Pending Marker");
    for (id, decision, stored) in [
        (approved, "approve", "approved"),
        (dismissed, "dismiss", "dismissed"),
    ] {
        let decided = expect_ok(daemon.post(
            "/review",
            json!({"scope": scope, "kind": "fact_revalidation", "id": id, "decision": decision}),
        ));
        assert_eq!(decided["candidate"]["status"], json!(stored), "{decided}");
    }

    // Default (no `status`) is today's pending queue, unchanged.
    let default_rows = review_list_rows(&daemon, &scope, json!({}));
    assert_eq!(row_ids(&default_rows), vec![pending], "{default_rows:?}");
    let pending_rows = review_list_rows(&daemon, &scope, json!({"status": "pending"}));
    assert_eq!(pending_rows, default_rows, "an explicit pending is the default page");

    // Decided rows come back with the same candidate shape; only the rows the
    // filter names are added.
    let approved_rows = review_list_rows(&daemon, &scope, json!({"status": "approved"}));
    assert_eq!(row_ids(&approved_rows), vec![approved], "{approved_rows:?}");
    assert_eq!(approved_rows[0]["status"], json!("approved"), "{approved_rows:?}");
    assert!(
        approved_rows[0]["decided_at"].as_str().is_some_and(|at| !at.is_empty()),
        "a decided row keeps its decision: {approved_rows:?}"
    );
    let row_keys = |row: &Value| {
        let mut keys: Vec<String> = row.as_object().expect("row object").keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(
        row_keys(&approved_rows[0]),
        row_keys(&pending_rows[0]),
        "a decided row carries the candidate fields a pending row does"
    );

    let dismissed_rows = review_list_rows(&daemon, &scope, json!({"status": "dismissed"}));
    assert_eq!(row_ids(&dismissed_rows), vec![dismissed], "{dismissed_rows:?}");
    // The approved candidate is not `rejected`: each stored status is its own page.
    let rejected_rows = review_list_rows(&daemon, &scope, json!({"status": "rejected"}));
    assert_eq!(rejected_rows, Vec::<Value>::new(), "{rejected_rows:?}");

    // `kind` and `status` AND instead of replacing one another.
    let both = review_list_rows(
        &daemon,
        &scope,
        json!({"kind": "fact_revalidation", "status": "approved"}),
    );
    assert_eq!(row_ids(&both), vec![approved], "{both:?}");
    let other_kind = review_list_rows(
        &daemon,
        &scope,
        json!({"kind": "no_such_kind", "status": "approved"}),
    );
    assert_eq!(other_kind, Vec::<Value>::new(), "{other_kind:?}");
}

/// R3/S11 + S10: a `status` outside the four stored values is a `400` that
/// names the value it got and the four it accepts, so the caller fixes the
/// request without reading the handler.
#[test]
fn review_list_refuses_an_unknown_status_by_name() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = named_scope("review-status-bad");

    let (status, error) = daemon.post(
        "/review",
        json!({"scope": scope, "action": "list", "status": "archived"}),
    );
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(
        message.contains("archived"),
        "the body names the value it rejected: {error}"
    );
    for valid in ["pending", "approved", "rejected", "dismissed"] {
        assert!(
            message.contains(valid),
            "the body names the valid option {valid}: {error}"
        );
    }
}

// ---------------------------------------------------------------------------
// 400 bodies a non-code-reader can act on (unit R2, S10)
//
// Every refusal names the value it got and the shape it wants, so the caller
// fixes the request without reading the handler. The pinned messages above are
// contracts and stay byte for byte; these pin the class that only said which
// key was wrong.
// ---------------------------------------------------------------------------

/// R2/S10: `/link` with no kind names the frozen vocabulary it accepts instead
/// of only saying a kind is needed.
#[test]
fn bad_request_names_the_valid_kinds_when_link_has_no_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": "R2 Source", "to_node": "R2 Target"}),
    );
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(
        message.contains("justifies") && message.contains("observed_in"),
        "the body names a valid kind: {error}"
    );
    assert!(message.contains("kind"), "the body names the parameter: {error}");
}

/// R2/S10: a numeric anchor object that is not a node id names the number it
/// got, so the caller sees which value was rejected.
#[test]
fn bad_request_names_the_numeric_object_it_rejected() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, error) = daemon.post(
        "/capture",
        json!({"anchors": [{"node": "R2 Subject", "predicate": "affects", "object": -5}]}),
    );
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(
        message.contains("-5"),
        "the body names the offending value: {error}"
    );
    assert!(
        message.contains("positive node id"),
        "the body names the expected shape: {error}"
    );
}

/// R2/S10: a bridge end of the wrong type names the type it got and the two
/// forms it accepts, so the caller knows what to send instead.
#[test]
fn bad_request_names_the_type_a_bridge_end_got() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, error) = daemon.post(
        "/link",
        json!({"from_node": true, "to_node": "R2 Target", "kind": "affects"}),
    );
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(
        message.contains("true"),
        "the body names the offending value: {error}"
    );
    assert!(
        message.contains("node id") && message.contains("name"),
        "the body names the expected forms: {error}"
    );
}

/// R2/S10: the same rule on the container-typed keys — a scalar is echoed and a
/// container is counted, and every refusal also names the shape it wants.
#[test]
fn bad_request_describes_the_value_a_container_typed_key_got() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    let cases = [
        (
            "/capture",
            json!({"evidence": "file:///src/a.ts"}),
            "\"file:///src/a.ts\"",
            "array of strings or evidence objects",
        ),
        (
            "/capture",
            json!({"anchors": true}),
            "true",
            "{node_id|node, predicate, object}",
        ),
        (
            "/capture",
            json!({"anchors": [{"node": "R2 Subject", "predicate": "affects", "object": false}]}),
            "false",
            "node reference",
        ),
        (
            "/sync",
            json!({"paths": "crates"}),
            "\"crates\"",
            "JSON array of repo-relative strings",
        ),
    ];
    for (path, body, value, shape) in cases {
        let (status, error) = daemon.post(path, body);
        assert_eq!(status, 400, "{path}: {error}");
        let message = error["error"].as_str().expect("error message");
        assert!(message.contains(value), "{path}: names the value it got: {error}");
        assert!(message.contains(shape), "{path}: names the expected shape: {error}");
    }
}

// ---------------------------------------------------------------------------
// Queue composition and the honest scopeless label (unit R5, S13+S14)
// ---------------------------------------------------------------------------

/// S14: `/status` says where the scope it echoes came from. Unnamed is the
/// daemon's own (`daemon_default`), a named request echoes the caller's scope
/// and says so, so the label never implies a provenance the request lacked.
/// The named half stays otherwise identical to the preserved S7 behavior
/// (`summary_and_status_serve_the_caller_named_scope`).
#[test]
fn status_names_whether_the_scope_was_named_or_the_daemon_default() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let own = daemon_scope(&daemon);
    let elsewhere = named_scope("elsewhere");

    // Unnamed: the daemon default, still echoing the scope it counted.
    let unnamed = expect_ok(daemon.get("/status"));
    assert_eq!(unnamed["scope"], json!(own), "{unnamed}");
    assert_eq!(unnamed["scope_origin"], json!("daemon_default"), "{unnamed}");

    // Named: the echo is the caller's scope and the origin says it was named.
    let named = expect_ok(daemon.get(&format!("/status?scope={}", urlencode(&elsewhere))));
    assert_eq!(named["scope"], json!(elsewhere), "{named}");
    assert_eq!(named["scope_origin"], json!("named"), "{named}");

    // Naming another scope changes nothing about the daemon's own answer.
    let own_again = expect_ok(daemon.get("/status"));
    assert_eq!(own_again["scope_origin"], json!("daemon_default"), "{own_again}");
}

/// S13: the summary's queue composition counts the pending candidates of the
/// scope it describes, by kind, so a reviewer knows what waits without opening
/// the queue — and another scope's queue never leaks into it.
#[test]
fn summary_composes_the_pending_queue_by_kind() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    let scope = named_scope("queue");
    let elsewhere = named_scope("queue-elsewhere");

    // One contradictory capture queues exactly one `fact_revalidation` row in
    // the caller's scope; the other scope gets its own queue below.
    contradictory_candidate(&daemon, &scope, "Queue Marker");

    let summary = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&scope))));
    assert_eq!(summary["scope"], json!(scope), "{summary}");
    assert_eq!(summary["totals"]["pending_review"], json!(1), "{summary}");
    assert_eq!(summary["totals"]["pending_reviews"], json!(1), "{summary}");
    assert_eq!(
        summary["totals"]["pending_reviews_by_kind"],
        json!({"fact_revalidation": 1}),
        "the queue composition carries the kind that waits: {summary}"
    );

    // The composition is scope-keyed: another scope's queue does not appear.
    contradictory_candidate(&daemon, &elsewhere, "Elsewhere Marker");
    let unchanged = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&scope))));
    assert_eq!(
        unchanged["totals"]["pending_reviews_by_kind"],
        json!({"fact_revalidation": 1}),
        "{unchanged}"
    );
    let other = expect_ok(daemon.get(&format!("/summary?scope={}", urlencode(&elsewhere))));
    assert_eq!(
        other["totals"]["pending_reviews_by_kind"],
        json!({"fact_revalidation": 1}),
        "{other}"
    );
}

/// S13: an empty queue is an empty object — never a missing key and never
/// `null` — so a reader can count it without a guard.
#[test]
fn summary_composes_an_empty_queue_as_an_empty_object() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());

    // The daemon's own scope holds a fact and no contradiction waiting: the
    // composition is empty although the scope is not.
    let own = daemon_scope(&daemon);
    capture_claim(&daemon, &own, "8082");
    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(summary["totals"]["facts_total"], json!(1), "{summary}");
    assert_eq!(summary["totals"]["pending_review"], json!(0), "{summary}");
    assert_eq!(summary["totals"]["pending_reviews"], json!(0), "{summary}");
    assert_eq!(
        summary["totals"]["pending_reviews_by_kind"],
        json!({}),
        "nothing waiting is an empty object: {summary}"
    );
}
