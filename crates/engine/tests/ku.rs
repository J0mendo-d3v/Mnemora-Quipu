//! The Knowledge Unit reader — round v1.6.0, T2 [S3,S4,S5]
//! (`odd/tasks/kag-lite-v16.md`).
//!
//! Contracts pinned here, each by the test named after it:
//! - a Knowledge Unit is ONE payload: the fact row, its evidence rows, the
//!   version history of the sources it cites, the code symbols bridged to it at
//!   **either** end of the edge, its freshness verdict and the topic/scope
//!   context it belongs to (S3);
//! - the verdict is the trace machinery's own — the reader reuses
//!   [`engine::trace`], so a unit and a trace of the same fact can never
//!   disagree, and the no-evidence honesty line holds here too;
//! - an unknown fact is `QueryReturnedNoRows`, which the daemon turns into its
//!   legible 404: the reader never invents an empty unit;
//! - S5 (D24-H3): reading a unit any number of times mints no bridge edge and
//!   changes no stored row — the reader is a read.
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::changelog::ingest_changelog;
use engine::knowledge::{
    CuratedFact, EvidenceRef, FactObject, NewNode, capture_fact, upsert_node,
};
use engine::ku::{UnitObject, knowledge_unit};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;

const CHANGELOG: &str = "## [1.4.0] - 2026-12-05\n\n### Added\n- a knowledge unit\n";

fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn scope_row(store: &Store) -> i64 {
    store
        .write(|tx| ensure_scope(tx, &acme()))
        .expect("ensure the scope row")
}

fn node(store: &Store, name: &str) -> i64 {
    store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &acme(),
                &NewNode {
                    node_id: None,
                    node_type: "topic",
                    canonical_name: name,
                    attributes_json: None,
                },
            )
        })
        .expect("create node")
        .node_id
}

/// One stored code symbol of the scope, plus the `code_symbol` node the bridge
/// author projects for it (`quipu_link`'s frozen v1.1 projection: the node's
/// canonical name IS the qualified name).
fn code_symbol(store: &Store, path: &str, qualified_name: &str, kind: &str) -> (i64, i64) {
    let canonical = acme().to_string();
    let file_id = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size, drift)
                 VALUES (?1, ?2, 'filehash', 'typescript', 42, 'current')",
                params![canonical, path],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("store the file row");
    let symbol_id = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_code_symbols
                     (scope_id, file_id, kind, name, qualified_name, body_hash,
                      start_line, end_line, start_col, end_col)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'bodyhash', 3, 5, 0, 40)",
                params![canonical, file_id, kind, qualified_name, qualified_name],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("store the symbol row");
    let node_id = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &acme(),
                &NewNode {
                    node_id: None,
                    node_type: "code_symbol",
                    canonical_name: qualified_name,
                    attributes_json: Some("{}"),
                },
            )
        })
        .expect("project the symbol node")
        .node_id;
    (symbol_id, node_id)
}

/// Author one curated bridge edge (`quipu_link` is the only author; this is the
/// row it writes).
fn bridge(store: &Store, source: i64, target: i64, relation: &str) -> i64 {
    let scope = scope_row(store);
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type,
                      attributes_json, provenance, confidence, status)
                 VALUES (?1, ?2, ?3, ?4, '{}', 'curated', 1.0, 'active')",
                params![scope, source, target, relation],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("author the bridge edge")
}

/// The fact the completeness test reads: cited evidence from a real changelog
/// observation (so its version rows exist), plus two bridged code symbols — one
/// at each end of its edges.
fn fixture(store: &Store) -> i64 {
    let subject = node(store, "Knowledge Unit Fixture");
    let ingest = store
        .write(|tx| ingest_changelog(tx, &acme(), "CHANGELOG.md", CHANGELOG))
        .expect("ingest the changelog");
    let (_, projected) = code_symbol(store, "src/a.ts", "alpha", "function");
    let (_, caller) = code_symbol(store, "src/b.ts", "Beta.run", "method");
    // The canonical bridge direction (knowledge → symbol) and the other one, so
    // the both-ends rule is what the reader has to honor.
    bridge(store, subject, projected, "implemented_as");
    bridge(store, caller, subject, "observed_in");

    let content_hash = ingest.content_hash.clone();
    let fact_id = store
        .write_knowledge(|tx| {
            capture_fact(
                tx,
                &acme(),
                &CuratedFact {
                    subject_node_id: subject,
                    predicate: "documented_in",
                    object: FactObject::Value("a knowledge unit"),
                    fact_text: Some("the unit carries fact, evidence, versions and symbols"),
                    confidence: 1.0,
                    evidence: vec![EvidenceRef {
                        source_type: "changelog",
                        uri: "CHANGELOG.md",
                        locator: Some("L1-L4"),
                        excerpt: Some("a knowledge unit"),
                        content_hash: Some(&content_hash),
                        episode_ref_id: None,
                    }],
                    what: Some("unit fixture"),
                    why: Some("completeness"),
                    where_text: Some("tests/ku.rs"),
                    valid_from: None,
                    expires_at: None,
                    operation_id: None,
                    supersedes: None,
                },
            )
        })
        .expect("capture the unit's fact")
        .fact_id;
    fact_id
}

/// S3: one payload carries every component of the unit.
#[test]
fn the_unit_carries_the_fact_evidence_versions_symbols_and_verdict() {
    let (_dir, store) = open_store();
    let fact_id = fixture(&store);
    let unit = store
        .with_connection(|conn| knowledge_unit(conn, fact_id))
        .expect("read the unit");

    // The fact row.
    assert_eq!(unit.fact_id, fact_id);
    assert_eq!(unit.predicate, "documented_in");
    assert_eq!(
        unit.fact_text.as_deref(),
        Some("the unit carries fact, evidence, versions and symbols")
    );
    assert_eq!(unit.lifecycle_state, "candidate");
    assert_eq!(unit.derived_freshness, "active");
    assert!(!unit.recorded_at.is_empty());
    assert!(unit.attributes_json.contains("unit fixture"), "{unit:?}");

    // The topic/scope context it belongs to (a fact is read inside its scope,
    // never as a loose row).
    assert_eq!(unit.scope, acme().to_string());
    assert_eq!(unit.topic.name, "Knowledge Unit Fixture");
    assert_eq!(unit.topic.node_type, "topic");
    match &unit.object {
        UnitObject::Value(value) => assert_eq!(value, "a knowledge unit"),
        other => panic!("a scalar object stays a value: {other:?}"),
    }

    // Its evidence rows.
    assert_eq!(unit.evidences.len(), 1, "{unit:?}");
    assert_eq!(unit.evidences[0].role, "created_by");
    assert!(unit.evidences[0].source_id.is_some());
    assert_eq!(unit.evidences[0].locator.as_deref(), Some("L1-L4"));

    // The version history of the sources it cites.
    assert_eq!(unit.versions.len(), 1, "{unit:?}");
    assert_eq!(unit.versions[0].version_label, "1.4.0");
    assert_eq!(unit.versions[0].uri, "CHANGELOG.md");
    assert_eq!(unit.versions[0].line_start, Some(1));
    assert_eq!(unit.versions[0].body_bullets, Some(1));

    // The linked code symbols, resolved at BOTH ends of the bridge.
    assert_eq!(unit.symbols.len(), 2, "{unit:?}");
    let implemented = unit
        .symbols
        .iter()
        .find(|symbol| symbol.relation == "implemented_as")
        .expect("the canonical direction");
    assert_eq!(implemented.qualified_name, "alpha");
    assert_eq!(implemented.end, "target");
    assert_eq!(implemented.path.as_deref(), Some("src/a.ts"));
    assert_eq!(implemented.kind.as_deref(), Some("function"));
    assert_eq!(implemented.start_line, Some(3));
    assert!(implemented.symbol_id.is_some(), "{implemented:?}");
    let observed = unit
        .symbols
        .iter()
        .find(|symbol| symbol.relation == "observed_in")
        .expect("the reversed direction");
    assert_eq!(observed.qualified_name, "Beta.run");
    assert_eq!(observed.end, "source");

    // The verdict is the trace machinery's, not a second rule.
    let report = store
        .with_connection(|conn| engine::trace::trace_fact(conn, fact_id))
        .expect("trace the same fact");
    assert_eq!(unit.verdict, report.verdict, "one verdict rule");
    assert_eq!(unit.reason, report.reason);
    assert_eq!(unit.reason, "active");
}

/// S3/S4: the verdict follows the trace rules exactly — the no-evidence honesty
/// line included — because the unit reader reuses them instead of restating
/// them.
#[test]
fn the_verdict_is_the_trace_verdict_whatever_the_fact_state() {
    let (_dir, store) = open_store();
    let subject = node(&store, "Verdict Fixture");
    // No evidence at all: a stored fact whose provenance is empty is never
    // reported active (PA4/H1).
    let bare = store
        .write_knowledge(|tx| {
            capture_fact(
                tx,
                &acme(),
                &CuratedFact {
                    subject_node_id: subject,
                    predicate: "bare",
                    object: FactObject::Value("claim"),
                    fact_text: None,
                    confidence: 1.0,
                    evidence: Vec::new(),
                    what: None,
                    why: None,
                    where_text: None,
                    valid_from: None,
                    expires_at: None,
                    operation_id: None,
                    supersedes: None,
                },
            )
        })
        .expect("capture the bare fact")
        .fact_id;
    let unit = store
        .with_connection(|conn| knowledge_unit(conn, bare))
        .expect("read the bare unit");
    assert_eq!(unit.verdict.as_str(), "needs_review", "{unit:?}");
    assert_eq!(unit.reason, "no_evidence", "{unit:?}");
    assert!(unit.evidences.is_empty(), "{unit:?}");
    assert!(unit.versions.is_empty(), "no citation, no version history");
    assert!(unit.symbols.is_empty(), "no bridge, no symbol");

    // A superseded fact stays readable as history and says so.
    let replacement = store
        .write_knowledge(|tx| {
            capture_fact(
                tx,
                &acme(),
                &CuratedFact {
                    subject_node_id: subject,
                    predicate: "replaced",
                    object: FactObject::Value("new claim"),
                    fact_text: None,
                    confidence: 1.0,
                    evidence: Vec::new(),
                    what: None,
                    why: None,
                    where_text: None,
                    valid_from: None,
                    expires_at: None,
                    operation_id: None,
                    supersedes: Some(bare),
                },
            )
        })
        .expect("supersede the bare fact")
        .fact_id;
    assert_ne!(replacement, bare);
    let unit = store
        .with_connection(|conn| knowledge_unit(conn, bare))
        .expect("read the superseded unit");
    assert_eq!(unit.verdict.as_str(), "superseded", "{unit:?}");
    assert_eq!(unit.reason, "superseded");
    assert_eq!(unit.superseded_by, Some(replacement));
}

/// R2: an unknown fact is an error, never an invented empty unit.
#[test]
fn an_unknown_fact_is_not_found_rather_than_empty() {
    let (_dir, store) = open_store();
    let error = store
        .with_raw_connection(|conn| knowledge_unit(conn, 424242))
        .expect_err("an unknown id has no unit");
    assert!(
        matches!(
            error,
            engine::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)
        ),
        "the caller's legible 404: {error}"
    );
}

/// S5 (D24-H3): the reader is a read. Any number of units later the graph holds
/// the same edges, the same facts and the same evidence — reading never mints.
#[test]
fn reading_units_mints_no_bridge_edge_and_changes_no_row() {
    let (_dir, store) = open_store();
    let fact_id = fixture(&store);
    let counts = || -> (i64, i64, i64) {
        store
            .with_connection(|conn| {
                Ok((
                    conn.query_row("SELECT COUNT(*) FROM mq_edges", [], |row| row.get(0))?,
                    conn.query_row("SELECT COUNT(*) FROM mq_facts", [], |row| row.get(0))?,
                    conn.query_row("SELECT COUNT(*) FROM mq_fact_evidence", [], |row| row.get(0))?,
                ))
            })
            .expect("count the graph")
    };
    let before = counts();
    assert_eq!(before, (2, 1, 1), "the fixture's own rows");

    for _ in 0..5 {
        let unit = store
            .with_connection(|conn| knowledge_unit(conn, fact_id))
            .expect("read the unit");
        assert_eq!(unit.symbols.len(), 2, "the read still resolves both ends");
    }
    assert_eq!(counts(), before, "reading a unit writes nothing");
}
