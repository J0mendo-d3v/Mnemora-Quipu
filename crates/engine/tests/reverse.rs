//! The reverse index (source/path → facts) — round v1.8.0, T2 [S5,S7]
//! (`odd/tasks/v18-resolution-kag.md` S5; KAG §5.5).
//!
//! Contracts pinned here, each by the test named after it:
//! - a source answers which facts cite it, with its evidence locators, ordered by
//!   fact id (the inverse of fact → evidence);
//! - a source that is not of the scope is `None` (the daemon's legible 404),
//!   never an empty page;
//! - a repo-relative path reaches facts through BOTH stored relations: the
//!   evidence rows whose source uri is that path, and the bridge edges of the
//!   symbols the file declares; a fact reached by both is one row with both
//!   proofs;
//! - the page is capped in whole rows and reports the truncation;
//! - reading mints nothing: no edge, no fact, no evidence row, no access-log row
//!   (D24-H3, D27-PA5);
//! - migration 021 declares the reverse index in `mq_indexes` with
//!   `ranking_never = 1`, so the declaration is schema data like every other
//!   index.
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};

use engine::codegraph::{self, ChangedFile, Lang, parse_file};
use engine::knowledge::{
    self, CuratedFact, EvidenceRef, FactObject, NewNode,
};
use engine::reverse::{FACT_CAP, facts_for_path, facts_for_source};
use engine::scope::ScopeId;
use engine::store::Store;

fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn put(root: &Path, rel: &str, text: &str) -> PathBuf {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("fixture has a parent")).expect("dirs");
    std::fs::write(&path, text).expect("write fixture");
    path
}

/// The repo's own sync, so the stored symbols are the ones the parser produced.
fn sync(store: &Store, scope: &ScopeId, root: &Path) {
    let plan = store
        .read_codegraph(|conn| codegraph::plan_sync(conn, scope, root))
        .expect("plan");
    let mut parsed: Vec<(ChangedFile, codegraph::ParsedFile)> = Vec::new();
    for file in &plan.to_parse {
        let Some(lang) = Lang::from_path(Path::new(&file.path)) else {
            continue;
        };
        parsed.push((
            file.clone(),
            parse_file(&root.join(&file.path), &file.path, lang).expect("parse"),
        ));
    }
    store
        .write_codegraph(|tx| codegraph::apply_sync(tx, scope, root, &plan, &parsed))
        .expect("apply");
}

fn node(store: &Store, scope: &ScopeId, name: &str, node_type: &str) -> i64 {
    store
        .write_knowledge(|tx| {
            Ok(knowledge::upsert_node(
                tx,
                scope,
                &NewNode {
                    node_id: None,
                    node_type,
                    canonical_name: name,
                    attributes_json: None,
                },
            )?
            .node_id)
        })
        .expect("upsert node")
}

#[allow(clippy::too_many_arguments)]
fn capture(
    store: &Store,
    scope: &ScopeId,
    subject: i64,
    predicate: &str,
    object: FactObject<'_>,
    text: &str,
    evidence: Vec<EvidenceRef<'_>>,
) -> i64 {
    store
        .write_knowledge(|tx| {
            Ok(knowledge::capture_fact(
                tx,
                scope,
                &CuratedFact {
                    subject_node_id: subject,
                    predicate,
                    object,
                    fact_text: Some(text),
                    confidence: 1.0,
                    evidence,
                    what: None,
                    why: None,
                    where_text: None,
                    valid_from: None,
                    expires_at: None,
                    operation_id: None,
                    supersedes: None,
                },
            )?
            .fact_id)
        })
        .expect("capture the fixture fact")
}

/// Bridge one knowledge node to one code symbol: exactly what `quipu_link`
/// writes (projection + `mq_edges` row). The FIXTURE mints it; the readers under
/// test must not.
fn bridge(store: &Store, scope: &ScopeId, symbol: &str, knowledge_node: i64) {
    store
        .write_knowledge(|tx| {
            let symbol_id: i64 = tx.query_row(
                "SELECT s.id FROM mq_code_symbols s
                  WHERE s.scope_id = ?1 AND s.qualified_name = ?2
                  ORDER BY s.id LIMIT 1",
                rusqlite::params![scope.to_string(), symbol],
                |row| row.get(0),
            )?;
            let attributes = format!("{{\"symbol_id\":{symbol_id}}}");
            let projected = knowledge::upsert_node(
                tx,
                scope,
                &NewNode {
                    node_id: None,
                    node_type: "code_symbol",
                    canonical_name: symbol,
                    attributes_json: Some(&attributes),
                },
            )?
            .node_id;
            let scope_row = engine::store::scope_bindings::ensure_scope(tx, scope)?;
            tx.execute(
                "INSERT OR IGNORE INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type, attributes_json,
                      provenance, confidence, status)
                 VALUES (?1, ?2, ?3, 'implemented_as', '{}', 'curated', 1.0, 'active')",
                rusqlite::params![scope_row, knowledge_node, projected],
            )?;
            Ok(())
        })
        .expect("bridge the symbol");
}

/// Read one source's page through the store's read channel.
fn by_source(
    store: &Store,
    scope: &ScopeId,
    source_id: i64,
) -> Option<engine::reverse::SourceFacts> {
    store
        .read(|conn| facts_for_source(conn, &scope.to_string(), source_id))
        .expect("read the source")
}

/// Read one path's page through the store's read channel.
fn by_path(store: &Store, scope: &ScopeId, path: &str) -> engine::reverse::FactsPage {
    store
        .read(|conn| facts_for_path(conn, &scope.to_string(), path))
        .expect("read the path")
}

fn count(store: &Store, table: &'static str) -> i64 {
    store
        .read(|conn| conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)))
        .expect("count rows")
}

// ---------------------------------------------------------------------------
// The declaration
// ---------------------------------------------------------------------------

/// S5: migration 021 declares the reverse index in `mq_indexes`, and the row is
/// subject to the same physical rule as every other declaration.
#[test]
fn migration_021_declares_the_reverse_index_as_ranking_never() {
    let (_dir, store) = open_store();
    assert_eq!(store.schema_version().expect("schema version"), 21);
    let declared = store
        .read(engine::store::indexes::index_registry)
        .expect("read the registry");
    let names: Vec<&str> = declared.iter().map(|index| index.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "bridge",
            "entity_cooccurrence",
            "evidence_inverse",
            "object",
            "source_versions",
            "subject"
        ],
        "the reverse index is one more declaration, in name order"
    );
    let inverse = declared
        .iter()
        .find(|index| index.name == "evidence_inverse")
        .expect("the reverse index is declared");
    assert!(inverse.ranking_never, "an inverse lookup never ranks");
    assert!(
        inverse.key_shape.contains("mq_fact_evidence.source_id"),
        "the key shape names the column the schema holds: {}",
        inverse.key_shape
    );

    // The CHECK still refuses a hand-written declaration that would rank.
    let refused = store.write(|tx| {
        tx.execute(
            "UPDATE mq_indexes SET ranking_never = 0 WHERE name = 'evidence_inverse'",
            [],
        )?;
        Ok(())
    });
    assert!(refused.is_err(), "ranking_never is enforced by the schema");
}

// ---------------------------------------------------------------------------
// Source → facts
// ---------------------------------------------------------------------------

/// S5: a source answers which facts cite it, with the locators, ordered by fact
/// id — the inverse of fact → evidence.
#[test]
fn a_source_answers_the_facts_that_cite_it() {
    let (_dir, store) = open_store();
    let scope = acme();
    let topic = node(&store, &scope, "Invoice", "entity");
    let other = node(&store, &scope, "Ledger", "entity");

    let first = capture(
        &store,
        &scope,
        topic,
        "uses",
        FactObject::Node(other),
        "Invoices are written to the ledger",
        vec![
            EvidenceRef {
                source_type: "file",
                uri: "docs/ledger.md",
                locator: Some("lines 12-20"),
                excerpt: Some("the ledger holds invoices"),
                content_hash: Some("h1"),
                episode_ref_id: None,
            },
            EvidenceRef {
                source_type: "file",
                uri: "docs/ledger.md",
                locator: Some("line 40"),
                excerpt: None,
                content_hash: Some("h1"),
                episode_ref_id: None,
            },
        ],
    );
    let second = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
        vec![EvidenceRef {
            source_type: "doc",
            uri: "docs/process.md",
            locator: Some("§2"),
            excerpt: None,
            content_hash: None,
            episode_ref_id: None,
        }],
    );

    let source_id: i64 = store
        .read(|conn| {
            conn.query_row(
                "SELECT id FROM mq_sources WHERE uri = 'docs/ledger.md'",
                [],
                |row| row.get(0),
            )
        })
        .expect("the ledger source row");
    let page = by_source(&store, &scope, source_id)
        .expect("the source is of this scope")
        .page;
    assert_eq!(page.total, 1, "only the first fact cites that source");
    assert!(!page.truncated);
    let row = &page.rows[0];
    assert_eq!(row.fact_id, first);
    assert_eq!(row.predicate, "uses");
    assert_eq!(row.fact_text.as_deref(), Some("Invoices are written to the ledger"));
    assert_eq!(
        row.locators,
        vec!["line 40".to_owned(), "lines 12-20".to_owned()],
        "every evidence locator of that source, in order"
    );
    assert!(row.symbols.is_empty(), "no bridge was consulted here");

    let process: i64 = store
        .read(|conn| {
            conn.query_row("SELECT id FROM mq_sources WHERE uri = 'docs/process.md'", [], |row| {
                row.get(0)
            })
        })
        .expect("the process source row");
    let page = by_source(&store, &scope, process)
        .expect("the source is of this scope")
        .page;
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].fact_id, second);
    assert_eq!(page.rows[0].locators, vec!["§2".to_owned()]);
}

/// S5: an id that names no source of the scope is `None` — the daemon turns it
/// into a legible 404 instead of an empty page.
#[test]
fn an_unknown_source_is_none_not_an_empty_page() {
    let (_dir, store) = open_store();
    let scope = acme();
    let topic = node(&store, &scope, "Invoice", "entity");
    capture(
        &store,
        &scope,
        topic,
        "uses",
        FactObject::Value("ledger"),
        "Invoices use the ledger",
        vec![EvidenceRef {
            source_type: "doc",
            uri: "docs/a.md",
            locator: None,
            excerpt: None,
            content_hash: None,
            episode_ref_id: None,
        }],
    );
    assert_eq!(
        by_source(&store, &scope, 999_999),
        None,
        "nothing is invented for an id the scope never stored"
    );

    // Another scope's source is not this scope's either.
    let other_scope = ScopeId::from_identity("other", "/work/other");
    let source_id: i64 = store
        .read(|conn| {
            conn.query_row("SELECT id FROM mq_sources WHERE uri = 'docs/a.md'", [], |row| {
                row.get(0)
            })
        })
        .expect("the source row");
    assert_eq!(
        by_source(&store, &other_scope, source_id),
        None,
        "a source of another scope is not found"
    );
}

// ---------------------------------------------------------------------------
// Path → facts
// ---------------------------------------------------------------------------

/// S5: a path reaches the facts that cite it through evidence locators.
#[test]
fn a_path_reaches_facts_through_its_evidence_locators() {
    let (_dir, store) = open_store();
    let scope = acme();
    let topic = node(&store, &scope, "Invoice", "entity");
    let fact = capture(
        &store,
        &scope,
        topic,
        "documented_in",
        FactObject::Value("ledger"),
        "Invoices are documented in the ledger doc",
        vec![EvidenceRef {
            source_type: "file",
            uri: "docs/ledger.md",
            locator: Some("lines 3-9"),
            excerpt: None,
            content_hash: Some("abc"),
            episode_ref_id: None,
        }],
    );

    let page = by_path(&store, &scope, "docs/ledger.md");
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].fact_id, fact);
    assert_eq!(page.rows[0].locators, vec!["lines 3-9".to_owned()]);
    assert!(page.rows[0].symbols.is_empty());

    let empty = by_path(&store, &scope, "docs/nothing.md");
    assert!(empty.rows.is_empty(), "a path nothing cites answers empty");
    assert_eq!(empty.total, 0);
}

/// S5: a path reaches the facts bridged to the symbols the file declares — the
/// second stored relation, read backwards through the bridge.
#[test]
fn a_path_reaches_facts_through_bridge_linked_symbols() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = tempdir().expect("system temp dir");
    put(
        root.path(),
        "src/ledger.ts",
        "export function postInvoice(): void {}\n",
    );
    sync(&store, &scope, root.path());
    let topic = node(&store, &scope, "Invoice", "entity");
    bridge(&store, &scope, "postInvoice", topic);
    let fact = capture(
        &store,
        &scope,
        topic,
        "implemented_as",
        FactObject::Value("postInvoice"),
        "Posting an invoice is implemented by postInvoice",
        vec![EvidenceRef {
            source_type: "file",
            uri: "docs/plan.md",
            locator: Some("§4"),
            excerpt: None,
            content_hash: None,
            episode_ref_id: None,
        }],
    );

    let page = by_path(&store, &scope, "src/ledger.ts");
    assert_eq!(page.rows.len(), 1, "{page:?}");
    assert_eq!(page.rows[0].fact_id, fact);
    assert_eq!(page.rows[0].symbols, vec!["postInvoice".to_owned()]);
    assert!(
        page.rows[0].locators.is_empty(),
        "the file is not the fact's evidence uri: {page:?}"
    );

    // A file of the same scope with no bridge reaches nothing.
    put(root.path(), "src/unlinked.ts", "export const solo = 1;\n");
    sync(&store, &scope, root.path());
    let empty = by_path(&store, &scope, "src/unlinked.ts");
    assert!(empty.rows.is_empty(), "{empty:?}");
}

/// S5: a fact reached by BOTH arms is one row carrying both proofs.
#[test]
fn both_arms_of_the_path_read_merge_into_one_row() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = tempdir().expect("system temp dir");
    put(root.path(), "src/ledger.ts", "export function postInvoice(): void {}\n");
    sync(&store, &scope, root.path());
    let topic = node(&store, &scope, "Invoice", "entity");
    bridge(&store, &scope, "postInvoice", topic);
    let fact = capture(
        &store,
        &scope,
        topic,
        "implemented_as",
        FactObject::Value("postInvoice"),
        "Posting an invoice is implemented by postInvoice",
        vec![
            EvidenceRef {
                source_type: "file",
                uri: "src/ledger.ts",
                locator: Some("line 1"),
                excerpt: None,
                content_hash: None,
                episode_ref_id: None,
            },
            EvidenceRef {
                source_type: "file",
                uri: "src/ledger.ts",
                locator: Some("line 1"),
                excerpt: None,
                content_hash: None,
                episode_ref_id: None,
            },
        ],
    );

    let page = by_path(&store, &scope, "src/ledger.ts");
    assert_eq!(page.rows.len(), 1, "one fact is one row: {page:?}");
    assert_eq!(page.rows[0].fact_id, fact);
    assert_eq!(page.rows[0].locators, vec!["line 1".to_owned()]);
    assert_eq!(page.rows[0].symbols, vec!["postInvoice".to_owned()]);
}

/// S5/D28-P5: the page is capped in WHOLE rows and reports the cut.
#[test]
fn the_page_is_capped_and_reports_the_truncation() {
    let (_dir, store) = open_store();
    let scope = acme();
    let topic = node(&store, &scope, "Invoice", "entity");
    let mut captured = Vec::new();
    for index in 0..(FACT_CAP + 3) {
        captured.push(capture(
            &store,
            &scope,
            topic,
            "documented_in",
            FactObject::Value(&format!("claim {index}")),
            &format!("claim number {index}"),
            vec![EvidenceRef {
                source_type: "file",
                uri: "docs/big.md",
                locator: None,
                excerpt: None,
                content_hash: None,
                episode_ref_id: None,
            }],
        ));
    }
    let source_id: i64 = store
        .read(|conn| {
            conn.query_row("SELECT id FROM mq_sources WHERE uri = 'docs/big.md'", [], |row| {
                row.get(0)
            })
        })
        .expect("the source row");
    let page = by_source(&store, &scope, source_id)
        .expect("the source is of this scope")
        .page;
    assert_eq!(page.total, FACT_CAP + 3, "the read counted them all");
    assert_eq!(page.rows.len(), FACT_CAP, "the page is capped");
    assert!(page.truncated, "the cut is reported");
    assert_eq!(
        page.rows[0].fact_id, captured[0],
        "the page starts at the lowest fact id, so a cap drops the tail"
    );
    let ids: Vec<i64> = page.rows.iter().map(|row| row.fact_id).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "rows are ordered by fact id");
}

/// S5/D24-H3/D27-PA5: reading mints nothing and records no access.
#[test]
fn reading_the_reverse_index_mints_nothing() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = tempdir().expect("system temp dir");
    put(root.path(), "src/ledger.ts", "export function postInvoice(): void {}\n");
    sync(&store, &scope, root.path());
    let topic = node(&store, &scope, "Invoice", "entity");
    bridge(&store, &scope, "postInvoice", topic);
    capture(
        &store,
        &scope,
        topic,
        "implemented_as",
        FactObject::Value("postInvoice"),
        "Posting an invoice is implemented by postInvoice",
        vec![EvidenceRef {
            source_type: "file",
            uri: "src/ledger.ts",
            locator: Some("line 1"),
            excerpt: None,
            content_hash: None,
            episode_ref_id: None,
        }],
    );
    let before = (
        count(&store, "mq_edges"),
        count(&store, "mq_facts"),
        count(&store, "mq_fact_evidence"),
        count(&store, "mq_access_log"),
        count(&store, "mq_nodes"),
    );

    let source_id: i64 = store
        .read(|conn| {
            conn.query_row("SELECT id FROM mq_sources WHERE uri = 'src/ledger.ts'", [], |row| {
                row.get(0)
            })
        })
        .expect("the source row");
    for _ in 0..5 {
        by_source(&store, &scope, source_id);
        by_path(&store, &scope, "src/ledger.ts");
    }

    assert_eq!(
        (
            count(&store, "mq_edges"),
            count(&store, "mq_facts"),
            count(&store, "mq_fact_evidence"),
            count(&store, "mq_access_log"),
            count(&store, "mq_nodes"),
        ),
        before,
        "five reads wrote nothing: no bridge, no fact, no evidence, no access log"
    );
}
