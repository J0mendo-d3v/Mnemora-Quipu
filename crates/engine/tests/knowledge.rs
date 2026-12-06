//! Integration tests for the F2 curated knowledge builder (task T4
//! [S1,S3,S4]). Each test names the contract rule it covers:
//! - entity identity cascade: explicit id → normalized name → alias → create,
//!   with the migration-004 name-uniqueness backstop (S13/D9);
//! - operation-id idempotency and the conflict on operation-id reuse
//!   (Engram pattern), plus content-fingerprint dedupe with the PA5
//!   occurrence counter (claude-mem pattern);
//! - capture-time freshness check (D27-PA2): a capture anchored on drifted
//!   knowledge enters `needs_review` instead of pretending to be authoritative;
//! - deterministic conflict classes (Graphiti pattern, D11: a contradiction is
//!   queued for human review, never auto-decided) and the explicit supersede
//!   path that seals the previous fact while keeping its history;
//! - evidence binding with source dedupe and episode-ref links (S9 provenance).
//!
//! Contracts: `docs/plan.md` D9/D24/D25/D27; `odd/tasks/plan-v1.md` T4.
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::path::PathBuf;

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::knowledge::{
    BatchError, BatchReference, CaptureResult, ConflictClass, CuratedFact, EvidenceRef, FactObject,
    IdentityMatch, KnowledgeError, MemoryReview, NewNode, SupersedeRef, capture_fact,
    is_node_drifted, normalize_node_name, plan_batch, record_alias, upsert_node,
};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::freshness::{EpisodeRef, upsert_episode_ref};
use engine::store::scope_bindings::ensure_scope;

/// Full lowercase SHA-256 of "abc" (FIPS 180-4 known-answer vector).
const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

/// Fresh temp data dir + db path for one test (system temp dir, outside the
/// worktree).
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// Open store on a fresh temp database; the `TempDir` guard keeps the scratch
/// alive for the test body.
fn open_store() -> (TempDir, Store) {
    let (dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn beta() -> ScopeId {
    ScopeId::from_identity("beta", "/work/beta")
}

fn create_node(store: &Store, scope: &ScopeId, name: &str) -> i64 {
    store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                scope,
                &NewNode {
                    node_id: None,
                    node_type: "technology",
                    canonical_name: name,
                    attributes_json: None,
                },
            )
        })
        .expect("create node")
        .node_id
}

fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        })
        .expect("count rows")
}

/// One stored fact as the database renders it (the DEC1 snapshot columns).
#[derive(Debug, PartialEq)]
struct FactRow {
    lifecycle_state: String,
    derived_freshness: String,
    superseded_by: Option<i64>,
    invalidated_at: Option<String>,
    occurrence_count: i64,
    attributes_json: String,
    updated_at: String,
}

fn read_fact(store: &Store, fact_id: i64) -> FactRow {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness, superseded_by, invalidated_at,
                        occurrence_count, attributes_json, updated_at
                 FROM mq_facts WHERE id = ?1",
                params![fact_id],
                |r| {
                    Ok(FactRow {
                        lifecycle_state: r.get(0)?,
                        derived_freshness: r.get(1)?,
                        superseded_by: r.get(2)?,
                        invalidated_at: r.get(3)?,
                        occurrence_count: r.get(4)?,
                        attributes_json: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                },
            )
        })
        .expect("read fact")
}

/// `(role, source_locator, excerpt_hash, episode_ref_id)` per evidence row.
type EvidenceRow = (String, Option<String>, Option<String>, Option<String>);

fn evidence_rows(store: &Store, fact_id: i64) -> Vec<EvidenceRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT role, source_locator, excerpt_hash, episode_ref_id
                 FROM mq_fact_evidence WHERE fact_id = ?1 ORDER BY id",
            )?;
            let rows = stmt
                .query_map(params![fact_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read evidence")
}

#[derive(Debug, PartialEq)]
struct CandidateRow {
    kind: String,
    status: String,
    provenance: String,
    reason: Option<String>,
}

fn candidates(store: &Store) -> Vec<CandidateRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT kind, status, provenance, reason FROM mq_review_candidates ORDER BY id",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(CandidateRow {
                        kind: r.get(0)?,
                        status: r.get(1)?,
                        provenance: r.get(2)?,
                        reason: r.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read review candidates")
}

/// Base curated fact with no evidence and no optional metadata.
fn fact<'a>(subject_node_id: i64, predicate: &'a str, object: FactObject<'a>) -> CuratedFact<'a> {
    CuratedFact {
        subject_node_id,
        predicate,
        object,
        fact_text: None,
        confidence: 0.9,
        evidence: Vec::new(),
        what: None,
        why: None,
        where_text: None,
        valid_from: None,
        expires_at: None,
        operation_id: None,
        supersedes: None,
    }
}

fn capture(
    store: &Store,
    scope: &ScopeId,
    curated: CuratedFact<'_>,
) -> Result<CaptureResult, KnowledgeError> {
    store.write_knowledge(|tx| capture_fact(tx, scope, &curated))
}

fn evidence<'a>(uri: &'a str, locator: Option<&'a str>) -> EvidenceRef<'a> {
    EvidenceRef {
        source_type: "file",
        uri,
        locator,
        excerpt: None,
        content_hash: None,
        episode_ref_id: None,
    }
}

// ---------------------------------------------------------------------------
// Entity identity (S13 deterministic resolution, D9 curated capture)
// ---------------------------------------------------------------------------

/// Identity precedence rule 1 (D9/S13): explicit id is strong identity, then a
/// normalized-name exact match, then an alias match; each reuses the one row
/// and normalizes it to `active`. Only a genuinely new name creates a node,
/// and a created node records its canonical alias.
#[test]
fn node_identity_precedence_is_explicit_id_then_name_then_alias() {
    let (_dir, store) = open_store();
    let scope = acme();

    let created = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &scope,
                &NewNode {
                    node_id: None,
                    node_type: "technology",
                    canonical_name: " SQLite ",
                    attributes_json: Some("{\"kind\":\"db\"}"),
                },
            )
        })
        .expect("create node");
    assert!(created.created);
    assert_eq!(created.matched_by, IdentityMatch::Created);
    assert_eq!(count(&store, "mq_nodes"), 1);
    assert_eq!(
        count(&store, "mq_aliases"),
        1,
        "a created node records its canonical alias"
    );

    // Name identity is normalized: case and whitespace runs never fork a node.
    assert_eq!(normalize_node_name("  SQLite   RDBMS "), "sqlite rdbms");
    let by_name = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &scope,
                &NewNode {
                    node_id: None,
                    node_type: "technology",
                    canonical_name: "sqlite",
                    attributes_json: None,
                },
            )
        })
        .expect("normalized-name match");
    assert!(!by_name.created);
    assert_eq!(by_name.matched_by, IdentityMatch::NormalizedName);
    assert_eq!(by_name.node_id, created.node_id);
    assert_eq!(count(&store, "mq_nodes"), 1);

    // Explicit id is strong identity: it updates the row instead of guessing.
    let strong = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &scope,
                &NewNode {
                    node_id: Some(created.node_id),
                    node_type: "technology",
                    canonical_name: "SQLite 3",
                    attributes_json: Some("{\"kind\":\"rdbms\"}"),
                },
            )
        })
        .expect("explicit id update");
    assert!(!strong.created);
    assert_eq!(strong.matched_by, IdentityMatch::ExplicitId);
    assert_eq!(strong.node_id, created.node_id);
    let attributes: String = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT attributes_json FROM mq_nodes WHERE id = ?1",
                params![created.node_id],
                |r| r.get(0),
            )
        })
        .expect("read attributes");
    assert_eq!(attributes, "{\"kind\":\"rdbms\"}");
    assert_eq!(count(&store, "mq_nodes"), 1);

    // Alias identity: a curated alias resolves to the same node.
    store
        .write_knowledge(|tx| record_alias(tx, &scope, created.node_id, "SQLite RDBMS", "curated_label"))
        .expect("record alias");
    let by_alias = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &scope,
                &NewNode {
                    node_id: None,
                    node_type: "technology",
                    canonical_name: "sqlite rdbms",
                    attributes_json: None,
                },
            )
        })
        .expect("alias match");
    assert!(!by_alias.created);
    assert_eq!(by_alias.matched_by, IdentityMatch::Alias);
    assert_eq!(by_alias.node_id, created.node_id);
    assert_eq!(count(&store, "mq_nodes"), 1);

    // An explicit id outside this scope fails closed instead of writing.
    let foreign = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &beta(),
                &NewNode {
                    node_id: Some(created.node_id),
                    node_type: "technology",
                    canonical_name: "SQLite",
                    attributes_json: None,
                },
            )
        })
        .expect_err("cross-scope explicit id");
    assert!(matches!(foreign, KnowledgeError::NodeNotInScope(id) if id == created.node_id));

    // An unknown explicit id is a missing node, not a silent create.
    let missing = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &scope,
                &NewNode {
                    node_id: Some(9999),
                    node_type: "technology",
                    canonical_name: "SQLite",
                    attributes_json: None,
                },
            )
        })
        .expect_err("unknown explicit id");
    assert!(matches!(missing, KnowledgeError::NodeNotFound(9999)));
    assert_eq!(count(&store, "mq_nodes"), 1);
}

// ---------------------------------------------------------------------------
// Migration 004 (identity backstops)
// ---------------------------------------------------------------------------

/// Migration-004 rule: `mq_nodes` is unique per
/// `(scope_id, node_type, normalized_name)` and `mq_facts.operation_fp` is
/// unique per scope only when present (partial index), so the resolver's
/// guarantees hold even against a direct SQL writer.
#[test]
fn migration_004_backstops_node_name_and_operation_identity() {
    let (_dir, store) = open_store();
    assert_eq!(store.schema_version().expect("schema version"), 21);

    let scope_row = store.write(|tx| ensure_scope(tx, &acme())).expect("scope row");
    let insert_node = |node_type: &'static str| {
        store.write(move |tx| {
            tx.execute(
                "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                 VALUES (?1, ?2, 'SQLite', 'sqlite')",
                params![scope_row, node_type],
            )?;
            Ok(tx.last_insert_rowid())
        })
    };
    let node = insert_node("technology").expect("first node");
    let duplicate = insert_node("technology").expect_err("same scope+type+name is unique");
    assert_unique_violation(&duplicate);
    // The index is type-scoped: the resolver still prevents cross-type forks,
    // but the schema does not forbid the label pair → the builder refuses to
    // guess which entity the caller meant.
    insert_node("library").expect("another node type may carry the same name");
    let ambiguous = store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                &acme(),
                &NewNode {
                    node_id: None,
                    node_type: "technology",
                    canonical_name: "SQLite",
                    attributes_json: None,
                },
            )
        })
        .expect_err("two nodes share the normalized name");
    match ambiguous {
        KnowledgeError::AmbiguousNodeName { normalized_name, node_ids } => {
            assert_eq!(normalized_name, "sqlite");
            assert_eq!(node_ids.len(), 2);
        }
        other => panic!("expected AmbiguousNodeName, got {other:?}"),
    }

    let insert_fact = |operation_fp: Option<&'static str>| {
        store.write(move |tx| {
            tx.execute(
                "INSERT INTO mq_facts
                     (scope_id, subject_node_id, predicate, fact_text, confidence, operation_fp)
                 VALUES (?1, ?2, 'uses', 'curated', 0.9, ?3)",
                params![scope_row, node, operation_fp],
            )?;
            Ok(tx.last_insert_rowid())
        })
    };
    insert_fact(Some("fp-a")).expect("first operation fingerprint");
    let reused = insert_fact(Some("fp-a")).expect_err("operation fingerprint is unique per scope");
    assert_unique_violation(&reused);
    insert_fact(None).expect("NULL operation fingerprints are not indexed");
    insert_fact(None).expect("many NULL operation fingerprints coexist");
    assert_eq!(count(&store, "mq_facts"), 3);
}

fn assert_unique_violation(err: &engine::store::StoreError) {
    match err {
        engine::store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi, _)) => {
            assert_eq!(ffi.code, rusqlite::ErrorCode::ConstraintViolation);
            assert_eq!(ffi.extended_code, rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE);
        }
        other => panic!("expected a UNIQUE violation, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Idempotency (operation id + content fingerprint)
// ---------------------------------------------------------------------------

/// Idempotency rule (Engram pattern): the same `operation_id` with the same
/// payload replays the original result and writes nothing (no duplicate fact,
/// no duplicate evidence, no occurrence bump).
#[test]
fn operation_id_replay_returns_the_existing_fact_without_writing() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let mut first = fact(sqlite, "persists", FactObject::Value("data"));
    first.operation_id = Some("op-123");
    first.fact_text = Some("SQLite persists data");
    first.evidence = vec![evidence("/repo/docs/store.md", Some("L1"))];
    let first = capture(&store, &scope, first).expect("first capture");
    assert!(first.created);
    assert_eq!(first.class, ConflictClass::Complementary);
    assert_eq!(count(&store, "mq_facts"), 1);
    assert_eq!(count(&store, "mq_fact_evidence"), 1);

    let mut replay = fact(sqlite, "persists", FactObject::Value("data"));
    replay.operation_id = Some("op-123");
    replay.fact_text = Some("SQLite persists data");
    replay.evidence = vec![evidence("/repo/docs/store.md", Some("L1"))];
    let replay = capture(&store, &scope, replay).expect("replay");
    assert!(!replay.created);
    assert_eq!(replay.fact_id, first.fact_id);
    assert_eq!(replay.class, ConflictClass::Duplicate);
    assert_eq!(count(&store, "mq_facts"), 1, "no duplicate fact row");
    assert_eq!(count(&store, "mq_fact_evidence"), 1, "replay writes no evidence");
    assert_eq!(read_fact(&store, first.fact_id).occurrence_count, 0);
}

/// Operation-id reuse rule (claude-mem pattern): an idempotency key bound to a
/// different payload is rejected explicitly, never silently applied.
#[test]
fn operation_id_reuse_with_a_different_payload_is_rejected() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let mut first = fact(sqlite, "persists", FactObject::Value("data"));
    first.operation_id = Some("op-conflict");
    first.fact_text = Some("SQLite persists data");
    let first = capture(&store, &scope, first).expect("first capture");

    let mut reused = fact(sqlite, "persists", FactObject::Value("bytes"));
    reused.operation_id = Some("op-conflict");
    reused.fact_text = Some("SQLite persists bytes");
    let error = capture(&store, &scope, reused).expect_err("operation id reuse");
    match error {
        KnowledgeError::OperationConflict { operation_id, existing_fact_id } => {
            assert_eq!(operation_id, "op-conflict");
            assert_eq!(existing_fact_id, first.fact_id);
        }
        other => panic!("expected OperationConflict, got {other:?}"),
    }
    assert_eq!(count(&store, "mq_facts"), 1);
    assert_eq!(read_fact(&store, first.fact_id).occurrence_count, 0);
}

/// Content-fingerprint rule (PA5): an identical capture without an operation
/// id dedupes onto the active fact and counts one absorbed occurrence instead
/// of creating a second row.
#[test]
fn content_fingerprint_dedupes_and_counts_the_occurrence() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let mut first = fact(sqlite, "persists", FactObject::Value("data"));
    first.fact_text = Some("SQLite persists data");
    let first = capture(&store, &scope, first).expect("first capture");
    assert!(first.created);

    let mut duplicate = fact(sqlite, "persists", FactObject::Value("data"));
    duplicate.fact_text = Some("SQLite persists data");
    let duplicate = capture(&store, &scope, duplicate).expect("duplicate capture");
    assert!(!duplicate.created);
    assert_eq!(duplicate.class, ConflictClass::Duplicate);
    assert_eq!(duplicate.fact_id, first.fact_id);
    assert_eq!(duplicate.occurrence_count, 1);
    assert_eq!(count(&store, "mq_facts"), 1);
    assert_eq!(read_fact(&store, first.fact_id).occurrence_count, 1);
}

// ---------------------------------------------------------------------------
// Capture-time freshness check (D27-PA2 / D25)
// ---------------------------------------------------------------------------

/// Capture-time check rule (D27-PA2): knowledge anchored on drifted facts is
/// not an authority, so a capture onto those nodes is allowed but the result
/// inherits `derived_freshness = 'needs_review'` and records
/// `attributes_json.reason = 'anchor_stale'`; a clean anchor stays `active`.
#[test]
fn capture_onto_a_drifted_anchor_inherits_needs_review() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");
    let duck = create_node(&store, &scope, "DuckDB");

    store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &scope)?;
            tx.execute(
                "INSERT INTO mq_facts
                     (scope_id, subject_node_id, predicate, fact_text, confidence, derived_freshness)
                 VALUES (?1, ?2, 'legacy_claim', 'drifted', 0.5, 'needs_review')",
                params![scope_row, sqlite],
            )?;
            Ok(())
        })
        .expect("seed drifted fact");

    assert!(
        store
            .with_connection(|conn| is_node_drifted(conn, sqlite))
            .expect("drift check"),
        "a node carrying a needs_review fact is a drifted anchor"
    );
    assert!(
        !store
            .with_connection(|conn| is_node_drifted(conn, duck))
            .expect("drift check"),
        "a clean node is not drifted"
    );

    let stale = capture(&store, &scope, fact(sqlite, "persists", FactObject::Value("data")))
        .expect("capture onto drifted anchor");
    assert!(stale.created);
    assert_eq!(stale.derived_freshness, "needs_review");
    let stale_row = read_fact(&store, stale.fact_id);
    assert!(
        stale_row.attributes_json.contains("\"reason\":\"anchor_stale\""),
        "drift reason is recorded in attributes_json, got {}",
        stale_row.attributes_json
    );

    let clean = capture(
        &store,
        &scope,
        fact(duck, "is", FactObject::Value("an embedded database")),
    )
    .expect("capture onto clean anchor");
    assert_eq!(clean.derived_freshness, "active");
}

/// Declared-expiry rule (D25, T4 "in-transaction expiry propagation"): a past
/// `expires_at` flips to `expired` inside the next capture transaction, without
/// deleting the fact; the capture anchored on it then enters `needs_review`.
#[test]
fn capture_propagates_declared_expiry_in_transaction() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let mut expiring = fact(sqlite, "is", FactObject::Value("a database"));
    expiring.expires_at = Some("2000-01-01T00:00:00.000Z");
    let expiring = capture(&store, &scope, expiring).expect("expiring capture");
    assert_eq!(
        read_fact(&store, expiring.fact_id).derived_freshness,
        "active",
        "capture-time defaults apply until the next propagation"
    );

    let follow_up = capture(&store, &scope, fact(sqlite, "persists", FactObject::Value("data")))
        .expect("follow-up capture");
    let expired = read_fact(&store, expiring.fact_id);
    assert_eq!(expired.derived_freshness, "expired");
    assert_eq!(expired.lifecycle_state, "candidate", "no auto-promotion");
    assert_eq!(count(&store, "mq_facts"), 2, "expiry never deletes history");
    assert_eq!(
        follow_up.derived_freshness, "needs_review",
        "the expired claim does not anchor fresh knowledge"
    );
}

// ---------------------------------------------------------------------------
// Conflict classes (D11: deterministic, human decides)
// ---------------------------------------------------------------------------

/// Complementary/supporting rule: a new subject+predicate pair complements the
/// graph; the same object with a new description/evidence supports the
/// existing fact, binding the new evidence to it instead of forking a row.
#[test]
fn complementary_then_supporting_merges_evidence() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let mut first = fact(sqlite, "is", FactObject::Value("a database"));
    first.evidence = vec![evidence("/repo/docs/a.md", Some("L1"))];
    let first = capture(&store, &scope, first).expect("first capture");
    assert!(first.created);
    assert_eq!(first.class, ConflictClass::Complementary);
    assert_eq!(first.lifecycle_state, "candidate");
    assert_eq!(first.derived_freshness, "active");

    let mut supporting = fact(sqlite, "is", FactObject::Value("a database"));
    supporting.fact_text = Some("SQLite is a database engine");
    supporting.evidence = vec![evidence("/repo/docs/b.md", Some("L2"))];
    let supporting = capture(&store, &scope, supporting).expect("supporting capture");
    assert!(!supporting.created);
    assert_eq!(supporting.class, ConflictClass::Supporting);
    assert_eq!(supporting.fact_id, first.fact_id);
    assert_eq!(supporting.occurrence_count, 1);
    assert_eq!(count(&store, "mq_facts"), 1);
    assert_eq!(count(&store, "mq_sources"), 2);
    let rows = evidence_rows(&store, first.fact_id);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "created_by");
    assert_eq!(rows[1].0, "corroborative");
}

/// Contradiction rule (D11): a differing object is never auto-decided — the
/// new fact enters `disputed`/`needs_review` and a typed
/// `fact_revalidation`/`contradiction` candidate is queued for a human.
#[test]
fn contradiction_disputes_the_new_fact_and_queues_review() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let first = capture(&store, &scope, fact(sqlite, "is", FactObject::Value("a database")))
        .expect("first capture");
    // DEC1 snapshot: the derived candidate must not mutate this row at all.
    let snapshot = read_fact(&store, first.fact_id);

    let contradictory = capture(&store, &scope, fact(sqlite, "is", FactObject::Value("a file")))
        .expect("contradictory capture");
    assert!(contradictory.created);
    assert_eq!(contradictory.class, ConflictClass::Contradictory);
    assert_eq!(contradictory.lifecycle_state, "disputed");
    assert_eq!(contradictory.derived_freshness, "needs_review");
    let candidate_id = contradictory.review_candidate_id.expect("review candidate");
    assert!(candidate_id > 0);

    assert_eq!(
        candidates(&store),
        vec![CandidateRow {
            kind: "fact_revalidation".to_owned(),
            status: "pending".to_owned(),
            provenance: "deterministic".to_owned(),
            reason: Some("contradiction".to_owned()),
        }]
    );
    assert_eq!(count(&store, "mq_facts"), 2);
    assert!(
        read_fact(&store, contradictory.fact_id)
            .attributes_json
            .contains("\"conflict\":\"contradictory\"")
    );
    // DEC1: the existing claim is not mutated by the derived candidate.
    assert_eq!(read_fact(&store, first.fact_id), snapshot);
    assert_eq!(count(&store, "mq_edges"), 0);
}

/// Uncertain rule: when the stored claims for one subject+predicate already
/// disagree, a further differing capture is recorded as an unresolved
/// candidate (never promoted to a verdict automatically).
#[test]
fn uncertain_when_stored_claims_already_disagree() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    capture(&store, &scope, fact(sqlite, "is", FactObject::Value("a database")))
        .expect("first claim");
    capture(&store, &scope, fact(sqlite, "is", FactObject::Value("a file")))
        .expect("contradicting claim");

    let uncertain = capture(&store, &scope, fact(sqlite, "is", FactObject::Value("an embedded db")))
        .expect("uncertain capture");
    assert!(uncertain.created);
    assert_eq!(uncertain.class, ConflictClass::Uncertain);
    assert_eq!(uncertain.lifecycle_state, "candidate");
    assert_eq!(uncertain.derived_freshness, "needs_review");
    assert!(uncertain.review_candidate_id.is_some());
    assert_eq!(count(&store, "mq_review_candidates"), 2);
}

/// Supersede rule: an explicit caller supersede seals the previous fact
/// (`superseded`, `superseded_by`, `invalidated_at`) and lands the replacement
/// `validated`/`active`; the old row stays selectable as history.
#[test]
fn supersede_seals_the_previous_fact_and_keeps_history() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let old = capture(&store, &scope, fact(sqlite, "is", FactObject::Value("a database")))
        .expect("old fact");

    let mut replacement = fact(sqlite, "is", FactObject::Value("a relational database"));
    replacement.supersedes = Some(old.fact_id);
    let replacement = capture(&store, &scope, replacement).expect("supersede");
    assert!(replacement.created);
    assert_eq!(replacement.class, ConflictClass::Superseding);
    assert_ne!(replacement.fact_id, old.fact_id);
    assert_eq!(replacement.lifecycle_state, "validated");
    assert_eq!(replacement.derived_freshness, "active");

    let sealed = read_fact(&store, old.fact_id);
    assert_eq!(sealed.lifecycle_state, "superseded");
    assert_eq!(sealed.superseded_by, Some(replacement.fact_id));
    assert!(sealed.invalidated_at.is_some(), "sealed rows carry invalidated_at");
    assert_eq!(count(&store, "mq_facts"), 2);
    assert_eq!(
        count(&store, "mq_review_candidates"),
        0,
        "a caller supersede is a curated decision, not a review candidate"
    );
}

// ---------------------------------------------------------------------------
// Evidence binding (S9 provenance)
// ---------------------------------------------------------------------------

/// Evidence rule: sources dedupe by `(scope, source_type, uri, content_hash)`,
/// evidence rows bind primary=`created_by`/extras=`corroborative`, excerpts are
/// stored as SHA-256 hashes, and an episode ref id round-trips; unbound or
/// foreign episode refs fail closed.
#[test]
fn evidence_sources_and_episode_refs_bind_without_duplicates() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");

    let episode_id = store
        .write(|tx| {
            upsert_episode_ref(
                tx,
                &scope,
                &EpisodeRef {
                    engram_observation_id: 42,
                    engram_sync_id: "sync-42",
                    engram_project: "acme-engram",
                    captured_at: None,
                    what: Some("SQLite store landed"),
                    why: None,
                    where_text: None,
                },
            )
        })
        .expect("episode ref");

    let mut first = fact(sqlite, "persists", FactObject::Value("data"));
    first.what = Some("Persistence substrate");
    first.why = Some("F1 prerequisite");
    first.where_text = Some("crates/engine/src/store.rs");
    first.evidence = vec![
        EvidenceRef {
            source_type: "file",
            uri: "/repo/docs/a.md",
            locator: Some("L1"),
            excerpt: Some("abc"),
            content_hash: None,
            episode_ref_id: None,
        },
        EvidenceRef {
            source_type: "file",
            uri: "/repo/docs/a.md",
            locator: Some("L2"),
            excerpt: None,
            content_hash: None,
            episode_ref_id: None,
        },
        EvidenceRef {
            source_type: "episode",
            uri: "engram://observations/42",
            locator: None,
            excerpt: None,
            content_hash: None,
            episode_ref_id: Some(episode_id),
        },
    ];
    let first = capture(&store, &scope, first).expect("capture with evidence");

    assert_eq!(count(&store, "mq_sources"), 2, "one source per (type, uri)");
    let rows = evidence_rows(&store, first.fact_id);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].0, "created_by");
    assert_eq!(rows[1].0, "corroborative");
    assert_eq!(rows[2].0, "corroborative");
    assert_eq!(rows[0].2.as_deref(), Some(SHA256_ABC), "excerpt_hash is SHA-256 hex");
    assert_eq!(rows[1].2, None);
    assert_eq!(
        rows[2].3.as_deref(),
        Some(episode_id.to_string().as_str()),
        "episode refs link by mq_episode_refs.id"
    );

    // A supporting capture re-sends one known evidence ref plus a new one: the
    // known one is not duplicated, the new source is added once.
    let mut supporting = fact(sqlite, "persists", FactObject::Value("data"));
    supporting.fact_text = Some("SQLite keeps data");
    supporting.evidence = vec![
        EvidenceRef {
            source_type: "file",
            uri: "/repo/docs/a.md",
            locator: Some("L1"),
            excerpt: Some("abc"),
            content_hash: None,
            episode_ref_id: None,
        },
        evidence("/repo/docs/b.md", Some("L9")),
    ];
    let supporting = capture(&store, &scope, supporting).expect("supporting capture");
    assert_eq!(supporting.class, ConflictClass::Supporting);
    assert_eq!(count(&store, "mq_sources"), 3);
    let rows = evidence_rows(&store, first.fact_id);
    assert_eq!(rows.len(), 4, "one new corroborative row, no duplicate");
    assert_eq!(
        rows.iter().filter(|row| row.1.as_deref() == Some("L1")).count(),
        1
    );

    // A dangling episode ref fails closed before writing anything.
    let mut dangling = fact(sqlite, "persists", FactObject::Value("more data"));
    dangling.evidence = vec![EvidenceRef {
        source_type: "episode",
        uri: "engram://observations/9999",
        locator: None,
        excerpt: None,
        content_hash: None,
        episode_ref_id: Some(9999),
    }];
    let error = capture(&store, &scope, dangling).expect_err("dangling episode ref");
    assert!(matches!(error, KnowledgeError::EpisodeRefNotInScope(9999)));
    assert_eq!(count(&store, "mq_facts"), 1);
}

// ---------------------------------------------------------------------------
// Write boundary with a per-item verdict (round hindsight-adoption-r2, T1
// [S1,S3]) — HSI-011/012/013 at the engine side of the contract.
// ---------------------------------------------------------------------------

fn review(index: usize, keep: bool) -> MemoryReview {
    MemoryReview { index, keep }
}

/// HSI-011 (S1): a rejected item is not written and the kept ones are, and the
/// verdict that decides it is the index-tagged one — not "the n-th accepted is
/// the n-th item".
#[test]
fn hsi_011_a_rejected_item_is_not_written_while_the_others_are() {
    let (_dir, store) = open_store();
    let scope = acme();
    let subject = create_node(&store, &scope, "SQLite");

    let plan = plan_batch(3, Some(&[review(0, true), review(1, false), review(2, true)]), &[])
        .expect("a complete set of verdicts is a plan");
    assert_eq!(
        plan.reviews.iter().map(|review| review.keep).collect::<Vec<_>>(),
        vec![true, false, true]
    );
    assert_eq!(plan.write_order, vec![0, 2], "only the kept items are written");

    // Executing the plan is the writer's loop: item 1 never reaches the store.
    let rows = ["row zero", "row one", "row two"];
    let mut written: Vec<Option<i64>> = vec![None; 3];
    for &item in &plan.write_order {
        let curated = fact(subject, "persists", FactObject::Value(rows[item]));
        written[item] = Some(capture(&store, &scope, curated).expect("write a kept item").fact_id);
    }
    assert_eq!(count(&store, "mq_facts"), 2, "the rejected item wrote nothing");
    assert!(written[1].is_none());
}

/// HSI-012 (S1): a wrong number of verdicts is an error, never an "accept the
/// whole batch" — and the same holds for every way a verdict map can be
/// malformed (a duplicate index, an index the batch does not have).
#[test]
fn hsi_012_a_wrong_number_of_verdicts_is_an_error_not_accept_everything() {
    let too_few = plan_batch(3, Some(&[review(0, false)]), &[]).expect_err("fewer than items");
    assert!(
        matches!(too_few, BatchError::VerdictCountMismatch { items: 3, verdicts: 1 }),
        "got {too_few:?}"
    );
    assert!(
        too_few.to_string().contains("one verdict per item"),
        "the error says what the contract is: {too_few}"
    );

    let too_many = plan_batch(2, Some(&[review(0, true), review(1, true), review(2, true)]), &[])
        .expect_err("more than items");
    assert!(
        matches!(too_many, BatchError::VerdictCountMismatch { items: 2, verdicts: 3 }),
        "got {too_many:?}"
    );

    let duplicated = plan_batch(2, Some(&[review(0, true), review(0, false)]), &[])
        .expect_err("two verdicts for one item");
    assert!(
        matches!(duplicated, BatchError::DuplicateVerdictIndex { index: 0 }),
        "got {duplicated:?}"
    );

    let out_of_range = plan_batch(2, Some(&[review(0, true), review(7, false)]), &[])
        .expect_err("an index the batch does not have");
    assert!(
        matches!(out_of_range, BatchError::VerdictIndexOutOfRange { index: 7, items: 2 }),
        "got {out_of_range:?}"
    );

    // No verdicts at all keeps every item (the pre-existing behavior).
    let unvalidated = plan_batch(2, None, &[]).expect("no verdicts keeps everything");
    assert_eq!(unvalidated.write_order, vec![0, 1]);
    assert!(unvalidated.reviews.iter().all(|review| review.keep));
}

/// HSI-013 (S1): a reference to a rejected item is dropped, never re-pointed at
/// the positionally next survivor, and a reference to a kept item keeps
/// pointing at that item (written before the one that refers to it).
#[test]
fn hsi_013_a_dropped_reference_never_lands_on_the_next_item() {
    // Item 2 replaces item 0. Rejecting the middle item changes nothing about
    // that reference.
    let middle_rejected = plan_batch(
        3,
        Some(&[review(0, true), review(1, false), review(2, true)]),
        &[BatchReference { item: 2, target: 0 }],
    )
    .expect("a coherent plan");
    assert_eq!(middle_rejected.supersedes[2], Some(SupersedeRef::Kept(0)));
    assert_eq!(middle_rejected.write_order, vec![0, 2]);

    // Reject the referenced item: the reference is dropped, and item 1 (the
    // positional neighbour) is untouched — it is neither referenced nor
    // superseded.
    let target_rejected = plan_batch(
        3,
        Some(&[review(0, false), review(1, true), review(2, true)]),
        &[BatchReference { item: 2, target: 0 }],
    )
    .expect("a coherent plan");
    assert_eq!(target_rejected.supersedes[2], Some(SupersedeRef::Dropped(0)));
    assert_eq!(target_rejected.supersedes[1], None, "no reference is invented");
    assert_eq!(target_rejected.write_order, vec![1, 2]);

    // A rejected item's own reference never lands either.
    let referrer_rejected = plan_batch(
        3,
        Some(&[review(0, true), review(1, true), review(2, false)]),
        &[BatchReference { item: 2, target: 0 }],
    )
    .expect("a coherent plan");
    assert_eq!(referrer_rejected.supersedes[2], None);
    assert_eq!(referrer_rejected.write_order, vec![0, 1]);

    // Two kept items replacing each other is a cycle, not an order.
    let cycle = plan_batch(
        2,
        None,
        &[
            BatchReference { item: 0, target: 1 },
            BatchReference { item: 1, target: 0 },
        ],
    )
    .expect_err("a cycle has no write order");
    assert!(matches!(cycle, BatchError::ReferenceCycle { .. }), "got {cycle:?}");

    // Malformed references are refusals too, and none of them is silently
    // repaired into a different target.
    let self_reference =
        plan_batch(2, None, &[BatchReference { item: 1, target: 1 }]).expect_err("self");
    assert!(matches!(self_reference, BatchError::ReferenceToSelf { item: 1 }));
    let dangling = plan_batch(2, None, &[BatchReference { item: 1, target: 9 }])
        .expect_err("out of range target");
    assert!(matches!(
        dangling,
        BatchError::ReferenceOutOfRange { item: 1, target: 9, items: 2 }
    ));
    let double = plan_batch(
        2,
        None,
        &[
            BatchReference { item: 1, target: 0 },
            BatchReference { item: 1, target: 0 },
        ],
    )
    .expect_err("two references for one item");
    assert!(matches!(double, BatchError::DuplicateReference { item: 1 }));
}
