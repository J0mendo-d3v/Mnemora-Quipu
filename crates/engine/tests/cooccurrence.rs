//! Entity co-occurrence — round `cooccurrence-seq4`, T1/T2 [S1,S2,S3,S5]
//! (RE doc §3.4 and §9.2-9; `odd/tasks/cooccurrence-seq4.md`).
//!
//! Contracts pinned here, each by the test named after it:
//! - migration 014 creates `mq_entity_cooccurrence` with the six columns the
//!   spec names and the canonical unordered-pair identity;
//! - the pair is canonicalized (`node_a < node_b`) so capture order can never
//!   fork one pair into two rows;
//! - ONE increment per fact — a fact that names two entities counts once, not
//!   once per mention;
//! - a replayed capture (operation-id replay or content-fingerprint dedupe)
//!   never double-counts, because the increment is tied to the fact insert;
//! - a singleton fact (scalar object, or subject == object) writes no row;
//! - the reader is ordered by count descending, ties by partner id, capped;
//! - an entity outside the scope has no partners page at all (the daemon's
//!   legible 404);
//! - HSI-022 shape: a **populated** table leaves the retrieval page
//!   byte-identical (S5 — the table is an exploration structure, never a
//!   ranking input).
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::path::PathBuf;

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::knowledge::{
    CaptureResult, CuratedFact, FactObject, KnowledgeError, NewNode, capture_fact, upsert_node,
};
use engine::query::{Budget, HitKind, LexicalGate, SearchReport, search_with_gate};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::archive::{archive_fact, restore_fact};
use engine::store::cooccurrence::entity_partners;
use engine::store::scope_bindings::ensure_scope;

fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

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

fn scope_row(store: &Store, scope: &ScopeId) -> i64 {
    store
        .write(|tx| ensure_scope(tx, scope))
        .expect("ensure scope row")
}

fn node(store: &Store, scope: &ScopeId, name: &str) -> i64 {
    store
        .write_knowledge(|tx| {
            upsert_node(
                tx,
                scope,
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

/// One curated fact, at most one pair per call.
struct FactSpec<'a> {
    subject: i64,
    predicate: &'a str,
    /// Either a node (pair derivable) or a scalar value (singleton).
    object: FactObject<'a>,
    fact_text: Option<&'a str>,
    operation_id: Option<&'a str>,
}

fn capture(store: &Store, scope: &ScopeId, spec: &FactSpec<'_>) -> Result<CaptureResult, KnowledgeError> {
    capture_superseding(store, scope, spec, None)
}

fn capture_superseding(
    store: &Store,
    scope: &ScopeId,
    spec: &FactSpec<'_>,
    supersedes: Option<i64>,
) -> Result<CaptureResult, KnowledgeError> {
    store.write_knowledge(|tx| {
        capture_fact(
            tx,
            scope,
            &CuratedFact {
                subject_node_id: spec.subject,
                predicate: spec.predicate,
                object: spec.object,
                fact_text: spec.fact_text,
                confidence: 1.0,
                evidence: Vec::new(),
                what: None,
                why: None,
                where_text: None,
                valid_from: None,
                expires_at: None,
                operation_id: spec.operation_id,
                supersedes,
            },
        )
    })
}

/// The stored pairs of one scope as `(node_a, node_b, count)`, ordered.
fn stored_pairs(store: &Store, scope_row: i64) -> Vec<(i64, i64, i64)> {
    store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT node_a, node_b, cooccurrence_count
                   FROM mq_entity_cooccurrence
                  WHERE scope_id = ?1
                  ORDER BY node_a, node_b",
            )?;
            let rows = statement.query_map(params![scope_row], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect()
        })
        .expect("read stored pairs")
}

fn partner_ids(page: &engine::store::cooccurrence::EntityPartners) -> Vec<(i64, i64)> {
    page.partners
        .iter()
        .map(|partner| (partner.node_id, partner.cooccurrence_count))
        .collect()
}

/// The reader through the read channel (what the daemon calls).
fn partners(
    store: &Store,
    scope_row: i64,
    node_id: i64,
    cap: usize,
) -> Option<engine::store::cooccurrence::EntityPartners> {
    store
        .read(|conn| entity_partners(conn, scope_row, node_id, cap))
        .expect("read the partners page")
}

// ---------------------------------------------------------------------------
// T1 — migration + write boundary
// ---------------------------------------------------------------------------

/// Migration 014 (S1): the table exists with exactly the columns the spec
/// names, and the schema version moved to 15.
#[test]
fn migration_014_creates_the_cooccurrence_table() {
    let (_dir, store) = open_store();
    assert_eq!(store.schema_version().expect("schema version"), 16);
    let columns: Vec<String> = store
        .with_connection(|conn| {
            let mut statement = conn.prepare("PRAGMA table_info(mq_entity_cooccurrence)")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
            rows.collect()
        })
        .expect("read the table shape");
    assert_eq!(
        columns,
        vec![
            "id",
            "scope_id",
            "node_a",
            "node_b",
            "cooccurrence_count",
            "last_seen_fact_id",
            "updated_at",
        ],
        "the spec's six columns plus the surrogate key"
    );
    store.close().expect("close");
}

/// S1/S2 canonicalization: the pair is unordered. Capturing A→B and then B→A
/// lands in ONE row with `node_a < node_b`, so a lookup from either side finds
/// it and the capture order is not part of the identity.
#[test]
fn the_pair_is_canonicalized_so_capture_order_never_forks_a_row() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row(&store, &scope);
    let (a, b) = (node(&store, &scope, "alpha"), node(&store, &scope, "beta"));

    // The higher node id is the subject first, so the insert order is the
    // opposite of the canonical order.
    capture(
        &store,
        &scope,
        &FactSpec {
            subject: b,
            predicate: "depends_on",
            object: FactObject::Node(a),
            fact_text: None,
            operation_id: None,
        },
    )
    .expect("capture the reversed pair");
    let (low, high) = if a < b { (a, b) } else { (b, a) };
    assert_eq!(
        stored_pairs(&store, scope_row),
        vec![(low, high, 1)],
        "the row is stored canonicalized, a < b"
    );

    capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "depends_on",
            object: FactObject::Node(b),
            fact_text: None,
            operation_id: None,
        },
    )
    .expect("capture the same pair in canonical order");
    assert_eq!(
        stored_pairs(&store, scope_row),
        vec![(low, high, 2)],
        "the other direction increments the same row instead of forking a new one"
    );

    // And the reader answers from either side with the same partner.
    let from_low = partners(&store, scope_row, low, 25).expect("the low node exists");
    assert_eq!(partner_ids(&from_low), vec![(high, 2)]);
    let from_high = partners(&store, scope_row, high, 25).expect("the high node exists");
    assert_eq!(
        partner_ids(&from_high),
        vec![(low, 2)],
        "the same row answers from the other side"
    );
    store.close().expect("close");
}

/// S1: one fact, one increment. A fact that names both entities several times
/// in its text still increments its pair once — the unit is the fact, not a
/// mention.
#[test]
fn one_fact_increments_its_pair_exactly_once() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row(&store, &scope);
    let a = node(&store, &scope, "sqlite");
    let b = node(&store, &scope, "fts5");

    let result = capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "indexes",
            object: FactObject::Node(b),
            fact_text: Some("sqlite indexes with fts5; sqlite and fts5 again; sqlite fts5 fts5"),
            operation_id: None,
        },
    )
    .expect("capture one fact naming both entities");
    assert!(result.created, "the fact row was written");

    let pairs = stored_pairs(&store, scope_row);
    assert_eq!(pairs.len(), 1, "one fact, one pair row");
    assert_eq!(pairs[0].2, 1, "one increment per fact: {pairs:?}");
    store.close().expect("close");
}

/// S1/S2 replay idempotency: the increment is tied to the fact **insert**, so
/// neither an operation-id replay nor a content-fingerprint dedupe double-counts.
#[test]
fn a_replayed_capture_never_double_counts() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row(&store, &scope);
    let a = node(&store, &scope, "sqlite");
    let b = node(&store, &scope, "fts5");

    let first = capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "indexes",
            object: FactObject::Node(b),
            fact_text: Some("sqlite indexes with fts5"),
            operation_id: Some("op-cooccurrence-1"),
        },
    )
    .expect("first capture");
    assert!(first.created, "the first capture writes the fact");

    // Same operation id, same payload: the engine answers with the stored fact.
    let replayed = capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "indexes",
            object: FactObject::Node(b),
            fact_text: Some("sqlite indexes with fts5"),
            operation_id: Some("op-cooccurrence-1"),
        },
    )
    .expect("operation-id replay");
    assert!(!replayed.created, "the replay writes nothing");
    assert_eq!(replayed.fact_id, first.fact_id);
    assert_eq!(
        stored_pairs(&store, scope_row)[0].2,
        1,
        "the operation-id replay never incremented the pair"
    );

    // Same content, no operation id: the content fingerprint dedupes onto the
    // stored fact, which is also not a write.
    let deduped = capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "indexes",
            object: FactObject::Node(b),
            fact_text: Some("sqlite indexes with fts5"),
            operation_id: None,
        },
    )
    .expect("content-fingerprint dedupe");
    assert!(!deduped.created, "the content hit writes nothing");
    assert_eq!(deduped.fact_id, first.fact_id);
    assert_eq!(
        stored_pairs(&store, scope_row)[0].2,
        1,
        "the content-fingerprint hit never incremented the pair"
    );
    store.close().expect("close");
}

/// S1: a fact that does not name two distinct entities has no pair. A scalar
/// object names one node, and a self-referential fact names the same node
/// twice.
#[test]
fn a_singleton_fact_writes_no_pair() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row(&store, &scope);
    let a = node(&store, &scope, "sqlite");

    capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "stated_as",
            object: FactObject::Value("a small embedded database"),
            fact_text: Some("sqlite stated_as a small embedded database"),
            operation_id: None,
        },
    )
    .expect("capture a scalar fact");
    assert!(
        stored_pairs(&store, scope_row).is_empty(),
        "a scalar object names one entity: no pair row"
    );

    capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "same_as",
            object: FactObject::Node(a),
            fact_text: None,
            operation_id: None,
        },
    )
    .expect("capture a self-referential fact");
    assert!(
        stored_pairs(&store, scope_row).is_empty(),
        "subject == object is one entity, not a pair"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// T2 — the reader
// ---------------------------------------------------------------------------

/// S1/S3: partners are ordered by count descending with the partner id breaking
/// ties, capped at the caller's row budget, and the reader says whether the cap
/// cut the list.
#[test]
fn partners_are_ordered_by_count_then_id_and_capped() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row(&store, &scope);
    let hub = node(&store, &scope, "hub");
    let frequent = node(&store, &scope, "frequent partner");
    let occasional = node(&store, &scope, "occasional partner");
    let tie_a = node(&store, &scope, "tie a");
    let tie_b = node(&store, &scope, "tie b");

    // frequent: 3 facts, occasional: 1, ties: 1 each.
    for (index, partner) in [frequent, frequent, frequent, occasional, tie_a, tie_b]
        .into_iter()
        .enumerate()
    {
        capture(
            &store,
            &scope,
            &FactSpec {
                subject: hub,
                predicate: match index {
                    0..=2 => ["mentions", "cites", "uses"][index],
                    3 => "references",
                    4 => "relates_to",
                    _ => "belongs_to",
                },
                object: FactObject::Node(partner),
                fact_text: None,
                operation_id: None,
            },
        )
        .expect("capture a partner fact");
    }

    let mut expected: Vec<(i64, i64)> = vec![(frequent, 3), (occasional, 1), (tie_a, 1), (tie_b, 1)];
    expected.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));

    let full = partners(&store, scope_row, hub, 25).expect("the hub exists");
    assert_eq!(full.node_id, hub);
    assert_eq!(full.canonical_name, "hub");
    assert_eq!(
        partner_ids(&full),
        expected,
        "count descending, ties by partner id asc"
    );
    assert!(!full.truncated, "the cap did not cut this list");

    let capped = partners(&store, scope_row, hub, 2).expect("the hub exists");
    assert_eq!(
        partner_ids(&capped),
        expected[..2].to_vec(),
        "the cap keeps the best-ranked partners"
    );
    assert!(capped.truncated, "the cap cut the list and says so");

    // A page that exactly fills the cap is not a truncated page.
    let exact = partners(&store, scope_row, hub, expected.len()).expect("the hub exists");
    assert_eq!(partner_ids(&exact), expected);
    assert!(!exact.truncated, "nothing was cut, so nothing was truncated");
    assert!(
        partners(&store, scope_row, hub, 0)
            .expect("the hub exists")
            .partners
            .is_empty(),
        "a zero row budget carries no partner and reports the cut"
    );
    store.close().expect("close");
}

/// S1/F1: the reader is scope-scoped and answers nothing for an entity that is
/// not in the scope, so the daemon can refuse with a legible 404 instead of an
/// empty partnership list.
#[test]
fn an_entity_outside_the_scope_has_no_partners_page() {
    let (_dir, store) = open_store();
    let acme_scope = acme();
    let acme_row = scope_row(&store, &acme_scope);
    let beta_scope = beta();
    let beta_row = scope_row(&store, &beta_scope);

    let a = node(&store, &acme_scope, "alpha");
    let b = node(&store, &acme_scope, "beta node");
    capture(
        &store,
        &acme_scope,
        &FactSpec {
            subject: a,
            predicate: "mentions",
            object: FactObject::Node(b),
            fact_text: None,
            operation_id: None,
        },
    )
    .expect("capture in acme");

    assert!(
        partners(&store, acme_row, a, 25).is_some(),
        "the entity is in its own scope"
    );
    assert!(
        partners(&store, beta_row, a, 25).is_none(),
        "the same node id is not an entity of another scope"
    );
    assert!(
        partners(&store, acme_row, 9_999, 25).is_none(),
        "an id nothing created is not an entity"
    );
    assert!(
        stored_pairs(&store, beta_row).is_empty(),
        "the pair belongs to the scope that wrote it"
    );
    store.close().expect("close");
}

/// S1 + the cold archive (migration 013): a pair is an aggregate over two
/// facts' history, so it cannot travel with one row. Archiving the fact that
/// wrote the pair must still succeed (no foreign key on `last_seen_fact_id`) and
/// must leave the count hot — a cascade would silently delete a number nobody
/// recomputed, and a refusal would make the lossless archive reject facts that
/// merely co-occur.
#[test]
fn archiving_a_pair_fact_keeps_the_count_hot() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row(&store, &scope);
    let a = node(&store, &scope, "alpha");
    let b = node(&store, &scope, "beta");

    let first = capture(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "depends_on",
            object: FactObject::Node(b),
            fact_text: None,
            operation_id: None,
        },
    )
    .expect("capture the pair fact");
    assert_eq!(stored_pairs(&store, scope_row)[0].2, 1);

    // The replacement seals the pair fact, which is the only state the archive
    // accepts.
    let replacement = capture_superseding(
        &store,
        &scope,
        &FactSpec {
            subject: a,
            predicate: "depends_on",
            object: FactObject::Value("no longer"),
            fact_text: None,
            operation_id: None,
        },
        Some(first.fact_id),
    )
    .expect("supersede the pair fact");
    assert!(replacement.created);

    store
        .write_archive(|tx| archive_fact(tx, &scope, first.fact_id, "superseded"))
        .expect("the pair fact moves to the cold archive");
    assert_eq!(
        stored_pairs(&store, scope_row)[0].2,
        1,
        "the count survives the archive instead of cascading away"
    );
    assert_eq!(
        partner_ids(&partners(&store, scope_row, a, 25).expect("the alpha node exists")),
        vec![(b, 1)],
        "the partnership read still answers while the fact is cold"
    );

    // And the revert leaves one pair row, still counted once: the restore is a
    // move, never a second fact write, so it never increments anything.
    store
        .write_archive(|tx| restore_fact(tx, &scope, first.fact_id))
        .expect("revert the pair fact");
    assert_eq!(
        stored_pairs(&store, scope_row).len(),
        1,
        "the revert never mints a pair row"
    );
    assert_eq!(
        stored_pairs(&store, scope_row)[0].2,
        1,
        "the revert never increments the pair"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// T2 — HSI-022 shape: the table never feeds recall
// ---------------------------------------------------------------------------

/// The base world both stores share: three nodes, a couple of facts whose text
/// is worded so the node terms never match it, and one edge so the graph arm of
/// the retrieval pipeline is exercised.
fn seed_world(store: &Store, scope: &ScopeId) -> i64 {
    let row = scope_row(store, scope);
    let sqlite = node(store, scope, "sqlite rdbms");
    let trigram = node(store, scope, "fts5 trigram");
    let pipeline = node(store, scope, "retrieval pipeline");
    for (subject, predicate, object, text) in [
        (
            sqlite,
            "stated_as",
            "a small file the daemon keeps",
            "state stored as a csv row beside the log",
        ),
        (
            pipeline,
            "stated_as",
            "lexical then graph",
            "a csv row names the order the arms run in",
        ),
    ] {
        capture(
            store,
            scope,
            &FactSpec {
                subject,
                predicate,
                object: FactObject::Value(object),
                fact_text: Some(text),
                operation_id: None,
            },
        )
        .expect("seed a base fact");
    }
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type,
                      provenance, confidence)
                 VALUES (?1, ?2, ?3, 'mentions', 'curated', 1.0)",
                params![row, sqlite, trigram],
            )?;
            Ok(())
        })
        .expect("seed one edge");
    row
}

/// The `zzz` names never match a query term, so the extra facts that populate
/// the co-occurrence table cannot change any retrieval page even through the
/// node index.
fn add_cooccurrence_pairs(store: &Store, scope: &ScopeId) {
    let sqlite = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id FROM mq_nodes WHERE normalized_name = 'sqlite rdbms'",
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .expect("find the sqlite node");
    for name in ["zzz partner one", "zzz partner two"] {
        let partner = node(store, scope, name);
        capture(
            store,
            scope,
            &FactSpec {
                subject: sqlite,
                predicate: "pairs_with",
                object: FactObject::Node(partner),
                fact_text: None,
                operation_id: None,
            },
        )
        .expect("write a co-occurrence pair");
    }
}

fn page(store: &Store, scope_row: i64, term: &str) -> SearchReport {
    store
        .write(|tx| {
            search_with_gate(
                tx,
                scope_row,
                &Budget::default(),
                term,
                &LexicalGate::disabled(),
            )
        })
        .expect("run one retrieval query")
}

/// HSI-022 shape (§11; S5 of this round): the co-occurrence table is an
/// exploration structure and NEVER a ranking input. Two stores hold the same
/// world; one of them additionally has the table populated by the real writer.
/// Every pinned query answers **byte-identical** JSON in both — same rows, same
/// order, same scores, same budgets.
#[test]
fn hsi_022_a_populated_cooccurrence_table_leaves_recall_byte_identical() {
    let (_dir_a, store_a) = open_store();
    let (_dir_b, store_b) = open_store();
    let scope = acme();
    let row_a = seed_world(&store_a, &scope);
    let row_b = seed_world(&store_b, &scope);
    add_cooccurrence_pairs(&store_b, &scope);

    // The table really is populated on one side, through the knowledge write
    // boundary, and empty on the other.
    assert!(stored_pairs(&store_a, row_a).is_empty(), "the baseline has no pairs");
    assert_eq!(
        stored_pairs(&store_b, row_b).len(),
        2,
        "the populated store holds one row per fact that named both entities"
    );

    // Node-arm queries: node hits are not access-bookkept, so running them in
    // both stores leaves both stores in the same state.
    for term in ["sqlite rdbms", "fts5 trigram", "retrieval pipeline", "sqlite"] {
        let before = page(&store_a, row_a, term);
        let after = page(&store_b, row_b, term);
        assert!(!before.rows.is_empty(), "term {term:?} must match something");
        assert_eq!(
            before.to_json(),
            after.to_json(),
            "the co-occurrence table changed the page of {term:?}"
        );
        assert_eq!(before.bytes, after.bytes, "same bytes for {term:?}");
        assert_eq!(before.tokens, after.tokens, "same token cost for {term:?}");
        assert_eq!(before.truncated, after.truncated, "same verdict for {term:?}");
    }

    // Fact-arm query: each store's first fact query, so neither has an access
    // timestamp yet and the salience term is absent on both sides.
    let before = page(&store_a, row_a, "csv row");
    let after = page(&store_b, row_b, "csv row");
    assert!(
        before.rows.iter().any(|row| row.key.kind == HitKind::Fact),
        "the fact arm must be exercised: {before:?}"
    );
    assert_eq!(
        before.to_json(),
        after.to_json(),
        "a populated co-occurrence table must not move a fact page"
    );

    store_a.close().expect("close a");
    store_b.close().expect("close b");
}
