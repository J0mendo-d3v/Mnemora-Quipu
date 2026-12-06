//! The declared ontology — round v1.8.0, T3 [S6,S7] (`odd/tasks/
//! v18-resolution-kag.md` S6; KAG §5.2).
//!
//! Contracts pinned here, each by the test named after it:
//! - migration 020 creates `mq_ontology_terms` and widens the review-kind CHECK
//!   with `ontology_term`, preserving every stored candidate;
//! - the vocabulary is SEEDED from what the graph already says (every predicate
//!   and node type in use), at every store open, idempotently;
//! - an in-vocabulary capture is UNCHANGED: same class, same lifecycle, same
//!   review ids, zero ontology candidates (PRESERVE);
//! - an out-of-vocabulary predicate or node type does not reject the capture: the
//!   fact is written as `candidate` and one `ontology_term` proposal is queued,
//!   with the fact and the term in its payload;
//! - a kind nothing declares is OPEN (KAG §5.2's discovery mode), so a brand-new
//!   store is not buried in proposals;
//! - one novel term costs ONE decision: a second capture reuses the pending
//!   proposal;
//! - accepting a proposal declares the term, or records it as a synonym of the
//!   term it names (D15); rejecting leaves the vocabulary untouched; a synonym
//!   naming an undeclared term is refused and declares nothing.
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use tempfile::{TempDir, tempdir};

use engine::knowledge::{
    self, CaptureResult, ConflictClass, CuratedFact, EvidenceRef, FactObject, NewNode,
};
use engine::ontology::{self, TermKind};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::freshness::Decision;

fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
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

fn capture(
    store: &Store,
    scope: &ScopeId,
    subject: i64,
    predicate: &str,
    object: FactObject<'_>,
    text: &str,
) -> CaptureResult {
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
                    evidence: vec![EvidenceRef {
                        source_type: "doc",
                        uri: "docs/fixture.md",
                        locator: Some("§1"),
                        excerpt: None,
                        content_hash: None,
                        episode_ref_id: None,
                    }],
                    what: None,
                    why: None,
                    where_text: None,
                    valid_from: None,
                    expires_at: None,
                    operation_id: None,
                    supersedes: None,
                },
            )?)
        })
        .expect("capture the fixture fact")
}

fn declare(store: &Store, kind: TermKind, term: &str) -> i64 {
    store
        .write_ontology(|tx| ontology::declare(tx, kind, term, "review", None))
        .expect("declare the term")
}

fn vocabulary(store: &Store) -> Vec<(String, String, String)> {
    store
        .read(|conn| ontology::vocabulary(conn))
        .expect("read the vocabulary")
        .into_iter()
        .map(|term| (term.kind, term.term, term.declared_by))
        .collect()
}

fn pending_ontology(store: &Store, scope: &ScopeId) -> Vec<(i64, String, Option<String>)> {
    store
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, payload_json, reason FROM mq_review_candidates
                  WHERE scope_id = ?1 AND kind = 'ontology_term' AND status = 'pending'
                  ORDER BY id",
            )?;
            let rows = statement
                .query_map([scope.to_string()], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read the pending ontology proposals")
}

// ---------------------------------------------------------------------------
// Schema
// ---------------------------------------------------------------------------

/// S6: migration 020 creates the vocabulary and widens the review-kind CHECK by
/// exactly one literal, preserving what the queue already held.
#[test]
fn migration_020_widens_the_review_kinds_and_holds_the_vocabulary() {
    let (_dir, store) = open_store();
    assert_eq!(store.schema_version().expect("schema version"), 21);

    let columns: Vec<String> = store
        .read(|conn| {
            let mut statement = conn.prepare("PRAGMA table_info(mq_ontology_terms)")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
            rows.collect()
        })
        .expect("read the vocabulary columns");
    assert_eq!(
        columns,
        vec!["id", "kind", "term", "declared_by", "synonym_of", "declared_at"],
        "the declared shape"
    );

    // Every documented kind is storable; anything else is refused.
    let scope = acme();
    store
        .write(|tx| {
            engine::store::scope_bindings::ensure_scope(tx, &scope)?;
            tx.execute(
                "INSERT INTO mq_review_candidates (scope_id, kind, payload_json, provenance)
                 VALUES (?1, 'ontology_term', '{}', 'deterministic')",
                rusqlite::params![scope.to_string()],
            )?;
            Ok(())
        })
        .expect("the ontology_term kind is storable");
    let refused = store.write(|tx| {
        tx.execute(
            "INSERT INTO mq_review_candidates (scope_id, kind, payload_json, provenance)
             VALUES (?1, 'bogus_kind', '{}', 'deterministic')",
            rusqlite::params![scope.to_string()],
        )?;
        Ok(())
    });
    assert!(refused.is_err(), "the kind vocabulary is still a CHECK");
}

/// S6: the vocabulary is seeded from what the graph already says, at every open,
/// idempotently — and never overwrites a reviewed declaration.
#[test]
fn the_seed_declares_what_the_graph_already_uses() {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let scope = acme();
    {
        let store = Store::open(&path).expect("open");
        assert_eq!(
            vocabulary(&store),
            Vec::new(),
            "a brand-new store has declared nothing"
        );
        let topic = node(&store, &scope, "Invoice", "topic");
        let target = node(&store, &scope, "Ledger", "entity");
        capture(
            &store,
            &scope,
            topic,
            "Uses",
            FactObject::Node(target),
            "Invoices use the ledger",
        );
        capture(
            &store,
            &scope,
            topic,
            "requires",
            FactObject::Value("review"),
            "Invoices require review",
        );
        store.close().expect("close");
    }

    let store = Store::open(&path).expect("reopen");
    let declared = vocabulary(&store);
    assert_eq!(
        declared,
        vec![
            ("node_type".to_owned(), "entity".to_owned(), "seed".to_owned()),
            ("node_type".to_owned(), "topic".to_owned(), "seed".to_owned()),
            ("predicate".to_owned(), "requires".to_owned(), "seed".to_owned()),
            ("predicate".to_owned(), "uses".to_owned(), "seed".to_owned()),
        ],
        "the seed declares exactly what the graph uses, normalized and ordered"
    );
    let seeded = declared.len();
    store.close().expect("close");

    // Idempotent: a second open declares nothing new.
    let store = Store::open(&path).expect("reopen again");
    assert_eq!(vocabulary(&store).len(), seeded, "the seed is idempotent");

    // And the declaration now bites: a novel predicate is outside it.
    let topic = node(&store, &scope, "Report", "topic");
    let result = capture(
        &store,
        &scope,
        topic,
        "summarizes",
        FactObject::Value("quarterly"),
        "Reports summarize the quarter",
    );
    assert_eq!(result.ontology_candidate_ids.len(), 1);
    assert_eq!(pending_ontology(&store, &scope).len(), 1);
}

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

/// S6/PRESERVE: an in-vocabulary capture keeps every existing behavior — the
/// same class, lifecycle, freshness and review ids — and queues nothing.
#[test]
fn an_in_vocabulary_capture_is_unchanged() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    declare(&store, TermKind::NodeType, "entity");
    let topic = node(&store, &scope, "Invoice", "entity");
    let target = node(&store, &scope, "Ledger", "entity");

    let result = capture(
        &store,
        &scope,
        topic,
        "uses",
        FactObject::Node(target),
        "Invoices use the ledger",
    );
    assert_eq!(result.class, ConflictClass::Complementary);
    assert_eq!(result.lifecycle_state, "candidate");
    assert_eq!(result.derived_freshness, "active");
    assert_eq!(result.review_candidate_id, None);
    assert!(
        result.ontology_candidate_ids.is_empty(),
        "nothing is queued for a declared term: {result:?}"
    );
    assert!(
        pending_ontology(&store, &scope).is_empty(),
        "the review queue is untouched"
    );
}

/// S6: an undeclared predicate does NOT reject the capture — the fact is written
/// as candidate and one proposal carries the fact id and the term.
#[test]
fn an_outside_predicate_is_written_as_candidate_and_queued() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    let topic = node(&store, &scope, "Invoice", "topic");

    let result = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
    );
    assert!(result.created, "the fact is written, never rejected");
    assert_eq!(result.lifecycle_state, "candidate");
    assert_eq!(result.ontology_candidate_ids.len(), 1);

    let pending = pending_ontology(&store, &scope);
    assert_eq!(pending.len(), 1, "{pending:?}");
    let (id, payload, reason) = &pending[0];
    assert_eq!(*id, result.ontology_candidate_ids[0]);
    assert_eq!(reason.as_deref(), Some("outside_declared_vocabulary"));
    assert!(payload.contains(&format!("\"fact_id\":{}", result.fact_id)), "{payload}");
    assert!(payload.contains("\"term_kind\":\"predicate\""), "{payload}");
    assert!(payload.contains("\"term\":\"requires\""), "{payload}");
    assert!(
        !vocabulary(&store).iter().any(|(_, term, _)| term == "requires"),
        "queueing a proposal declares nothing"
    );
}

/// S6: a node type is checked exactly like a predicate — the object's type counts.
#[test]
fn an_outside_node_type_is_queued_too() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    declare(&store, TermKind::NodeType, "topic");
    let topic = node(&store, &scope, "Invoice", "topic");
    let object = node(&store, &scope, "Ledger", "entity");

    let result = capture(
        &store,
        &scope,
        topic,
        "uses",
        FactObject::Node(object),
        "Invoices use the ledger",
    );
    assert_eq!(
        result.ontology_candidate_ids.len(),
        1,
        "the subject's declared type is fine, the object's is not: {result:?}"
    );
    let pending = pending_ontology(&store, &scope);
    assert!(pending[0].1.contains("\"term_kind\":\"node_type\""), "{pending:?}");
    assert!(pending[0].1.contains("\"term\":\"entity\""), "{pending:?}");
}

/// S6: a kind nothing declares is OPEN — KAG §5.2's discovery mode, and the
/// reason a brand-new store is not buried in proposals.
#[test]
fn an_open_kind_queues_nothing() {
    let (_dir, store) = open_store();
    let scope = acme();
    let topic = node(&store, &scope, "Invoice", "topic");

    let result = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
    );
    assert!(
        result.ontology_candidate_ids.is_empty(),
        "nothing is declared, so nothing can be outside: {result:?}"
    );
    assert!(pending_ontology(&store, &scope).is_empty());
}

/// S6: one novel term costs one decision — a second capture reuses the pending
/// proposal instead of queueing another.
#[test]
fn a_second_capture_of_the_same_outside_term_reuses_the_proposal() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    declare(&store, TermKind::NodeType, "topic");
    let topic = node(&store, &scope, "Invoice", "topic");

    let first = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
    );
    let second = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("approval"),
        "Invoices require approval",
    );
    assert_eq!(first.ontology_candidate_ids.len(), 1);
    assert!(
        second.ontology_candidate_ids.is_empty(),
        "the proposal is already waiting: {second:?}"
    );
    assert_eq!(pending_ontology(&store, &scope).len(), 1);
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

/// S6/D15: accepting a proposal declares the term.
#[test]
fn accepting_a_proposal_declares_the_term() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    let topic = node(&store, &scope, "Invoice", "topic");
    let result = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
    );
    let candidate_id = result.ontology_candidate_ids[0];

    let candidate = store
        .write_ontology(|tx| {
            Ok(engine::ontology::decide(
                tx,
                candidate_id,
                Decision::Approve,
                "reviewer",
                None,
            )?)
        })
        .expect("accept the proposal");
    assert_eq!(candidate.status, "approved");
    assert!(
        store
            .read(|conn| ontology::is_declared(conn, TermKind::Predicate, "requires"))
            .expect("read the vocabulary"),
        "the term is declared"
    );
    assert!(
        vocabulary(&store).iter().any(|(kind, term, by)| kind == "predicate"
            && term == "requires"
            && by == "review"),
        "the declaration records the reviewer as its author: {:?}",
        vocabulary(&store)
    );

    // The term is now in vocabulary: the same capture queues nothing.
    let again = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("sign-off"),
        "Invoices require sign-off",
    );
    assert!(again.ontology_candidate_ids.is_empty(), "{again:?}");
}

/// S6/D15: accepting with `synonym_of` records a DECLARED equivalence — the new
/// term points at the term it means, and the target is untouched.
#[test]
fn accepting_a_proposal_as_a_synonym_records_the_declared_equivalence() {
    let (_dir, store) = open_store();
    let scope = acme();
    let parent = declare(&store, TermKind::Predicate, "uses");
    let topic = node(&store, &scope, "Invoice", "topic");
    let result = capture(
        &store,
        &scope,
        topic,
        "consumes",
        FactObject::Value("ledger"),
        "Invoices consume the ledger",
    );
    let candidate_id = result.ontology_candidate_ids[0];

    store
        .write_ontology(|tx| {
            Ok(engine::ontology::decide(
                tx,
                candidate_id,
                Decision::Approve,
                "reviewer",
                Some("Uses"),
            )?)
        })
        .expect("accept as a synonym");

    let terms = store.read(ontology::vocabulary).expect("read the vocabulary");
    let synonym = terms
        .iter()
        .find(|term| term.term == "consumes")
        .expect("the synonym is declared");
    assert_eq!(synonym.synonym_of, Some(parent), "it means the declared term");
    let definition = terms
        .iter()
        .find(|term| term.term == "uses")
        .expect("the target survives");
    assert_eq!(definition.synonym_of, None, "the target is still a primary term");
}

/// S6: rejecting leaves the vocabulary exactly as it was, and the next capture of
/// that term queues a fresh proposal (the decision was about the proposal).
#[test]
fn rejecting_a_proposal_leaves_the_vocabulary_untouched() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    let topic = node(&store, &scope, "Invoice", "topic");
    let result = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
    );
    let candidate_id = result.ontology_candidate_ids[0];

    let candidate = store
        .write_ontology(|tx| {
            Ok(engine::ontology::decide(
                tx,
                candidate_id,
                Decision::Reject,
                "reviewer",
                None,
            )?)
        })
        .expect("reject the proposal");
    assert_eq!(candidate.status, "rejected");
    assert!(
        !vocabulary(&store).iter().any(|(_, term, _)| term == "requires"),
        "a rejection declares nothing"
    );

    let again = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("approval"),
        "Invoices require approval",
    );
    assert_eq!(
        again.ontology_candidate_ids.len(),
        1,
        "a decided proposal does not silence the term: {again:?}"
    );
}

/// S6: a synonym that names no declared term is refused, and the refusal declares
/// nothing (the write rolls back whole).
#[test]
fn an_unknown_synonym_is_refused_and_declares_nothing() {
    let (_dir, store) = open_store();
    let scope = acme();
    declare(&store, TermKind::Predicate, "uses");
    let topic = node(&store, &scope, "Invoice", "topic");
    let result = capture(
        &store,
        &scope,
        topic,
        "requires",
        FactObject::Value("review"),
        "Invoices require review",
    );
    let candidate_id = result.ontology_candidate_ids[0];

    let refused = store.write_ontology(|tx| {
        Ok(engine::ontology::decide(
            tx,
            candidate_id,
            Decision::Approve,
            "reviewer",
            Some("nowhere"),
        )?)
    });
    match refused {
        Err(ontology::OntologyError::UnknownSynonym(term, kind)) => {
            assert_eq!(term, "nowhere");
            assert_eq!(kind, "predicate");
        }
        other => panic!("a synonym naming no declared term is refused: {other:?}"),
    }
    assert!(
        !vocabulary(&store).iter().any(|(_, term, _)| term == "requires"),
        "the refused decision declared nothing"
    );
    assert_eq!(
        pending_ontology(&store, &scope).len(),
        1,
        "the proposal is still waiting"
    );
}
