//! Cold invalidation archive with lossless revert (round
//! `hindsight-adoption-r2`, T2 [S2,S4]) — HSI-014 and HSI-015 of the hindsight
//! RE doc §11, verified through the public engine API:
//!
//! - **HSI-014** — invalidating *moves* the row: archiving an invalidated fact
//!   takes it (and its evidence rows and its access history) out of the hot
//!   tables, and a revert returns it with its entities and its causal edges
//!   intact. A live fact is refused, because the archive stores a verdict and
//!   never makes one.
//! - **HSI-015** — the hot recall path holds no invalid row, so it needs no
//!   state predicate to exclude one: `trace` (a plain read of `mq_facts` by id,
//!   with no validity predicate) finds nothing while the fact is archived, and
//!   `search` answers the same live rows before and after.
//!
//! The round trip is asserted through two independent surfaces: the trace
//! report (the public shape a caller sees, bridge lines included) and the
//! stored row itself, because "byte-identical apart from the rederived
//! timestamp" is a claim about the row. Contract: `odd/tasks/hindsight-adoption-r2.md`
//! S2/S4, RE doc §6.5 + §9.2 candidate 6. Scratch state lives in the system temp
//! dir, never inside the worktree.

use std::path::PathBuf;

use rusqlite::{Connection, params};
use tempfile::{TempDir, tempdir};

use engine::knowledge::{
    CaptureResult, CuratedFact, EvidenceRef, FactObject, NewNode, capture_fact, upsert_node,
};
use engine::query::{self, Budget, RetrievalLimits};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::archive::{
    ArchiveError, archive_fact, archived_facts, restore_fact,
};
use engine::store::freshness::record_access;
use engine::store::scope_bindings::ensure_scope;
use engine::trace::{self, Verdict};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Fresh temp data dir + db path for one test (system temp dir, outside the
/// worktree).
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

fn capture(
    store: &Store,
    scope: &ScopeId,
    subject_node_id: i64,
    object: FactObject<'_>,
    fact_text: Option<&str>,
    evidence: Vec<EvidenceRef<'_>>,
) -> CaptureResult {
    capture_with(store, scope, subject_node_id, "chosen_over", object, fact_text, evidence, None)
}

#[allow(clippy::too_many_arguments)]
fn capture_with(
    store: &Store,
    scope: &ScopeId,
    subject_node_id: i64,
    predicate: &str,
    object: FactObject<'_>,
    fact_text: Option<&str>,
    evidence: Vec<EvidenceRef<'_>>,
    supersedes: Option<i64>,
) -> CaptureResult {
    store
        .write_knowledge(|tx| {
            capture_fact(
                tx,
                scope,
                &CuratedFact {
                    subject_node_id,
                    predicate,
                    object,
                    fact_text,
                    confidence: 0.9,
                    evidence,
                    what: Some("why the plan says so"),
                    why: Some("measured, not guessed"),
                    where_text: Some("docs/plan.md"),
                    valid_from: Some("2026-01-01T00:00:00.000Z"),
                    expires_at: None,
                    operation_id: None,
                    supersedes,
                },
            )
        })
        .expect("capture fact")
}

fn evidence<'a>(uri: &'a str, locator: Option<&'a str>, excerpt: Option<&'a str>) -> EvidenceRef<'a> {
    EvidenceRef {
        source_type: "file",
        uri,
        locator,
        excerpt,
        content_hash: None,
        episode_ref_id: None,
    }
}

/// One bridge edge minted the way `quipu_link` mints it (D24-H3: the daemon's
/// `/link` handler is the sole live author, so the fixture writes the same row
/// instead of inventing an engine-side writer).
fn insert_bridge_edge(store: &Store, scope: &ScopeId, from: i64, to: i64) {
    store
        .write(|tx| {
            let scope_row = ensure_scope(tx, scope)?;
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type, fact_text,
                      attributes_json, provenance, confidence, status)
                 VALUES (?1, ?2, ?3, 'justifies', 'curated by quipu_link', '{}', 'curated', 1.0, 'active')",
                params![scope_row, from, to],
            )?;
            Ok(())
        })
        .expect("insert bridge edge");
}

/// The stored hot row of one fact, column name → rendered value (`SELECT *`, so
/// a column added by a later migration is compared instead of ignored).
fn fact_row(store: &Store, fact_id: i64) -> Vec<(String, String)> {
    store
        .with_connection(|conn: &Connection| {
            let mut statement = conn.prepare("SELECT * FROM mq_facts WHERE id = ?1")?;
            let names: Vec<String> = statement
                .column_names()
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
            let mut rows = statement.query(params![fact_id])?;
            let row = rows.next()?.expect("the fact row exists");
            let mut values = Vec::with_capacity(names.len());
            for (index, name) in names.into_iter().enumerate() {
                values.push((name, render(row.get_ref(index)?)));
            }
            Ok(values)
        })
        .expect("read the fact row")
}

/// Render one SQLite value as text (comparison only; the real columns keep
/// their SQL types).
fn render(value: rusqlite::types::ValueRef<'_>) -> String {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => "null".to_owned(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            String::from_utf8_lossy(bytes).into_owned()
        }
    }
}

/// The row without `updated_at` — the one field a revert rederives.
fn without_updated_at(row: Vec<(String, String)>) -> Vec<(String, String)> {
    row.into_iter()
        .filter(|(name, _)| name != "updated_at")
        .collect()
}

/// Evidence rows of one fact as a comparable snapshot.
fn evidence_rows(store: &Store, fact_id: i64) -> Vec<String> {
    store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT COALESCE(source_id, -1), COALESCE(episode_ref_id, ''),
                        evidence_kind, COALESCE(source_locator, ''),
                        COALESCE(excerpt_hash, ''), role
                   FROM mq_fact_evidence WHERE fact_id = ?1 ORDER BY id",
            )?;
            let rows = statement
                .query_map(params![fact_id], |row| {
                    Ok(format!(
                        "{}|{}|{}|{}|{}|{}",
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read evidence rows")
}

/// Access timestamps of one fact, in append order.
fn access_rows(store: &Store, fact_id: i64) -> Vec<String> {
    store
        .with_connection(|conn| {
            let mut statement =
                conn.prepare("SELECT accessed_at FROM mq_access_log WHERE fact_id = ?1 ORDER BY id")?;
            let rows = statement
                .query_map(params![fact_id], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read access log")
}

fn trace(store: &Store, fact_id: i64) -> Result<trace::TraceReport, engine::store::StoreError> {
    let limits = RetrievalLimits::default();
    store.with_connection(|conn| trace::trace_fact_with_limits(conn, fact_id, &limits))
}

/// Fact ids the hot recall path returns for `term` (scope `acme`).
fn recall_ids(store: &Store, term: &str) -> Vec<i64> {
    let scope = acme();
    // `search` runs inside the write channel: the ACT-R access bookkeeping is a
    // write (D27-PA5), exactly like the daemon's `/search`.
    store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &scope)?;
            query::search_with_limits(
                tx,
                scope_row,
                &Budget::default(),
                term,
                &query::LexicalGate::disabled(),
                &RetrievalLimits::default(),
            )
        })
        .expect("search")
        .rows
        .iter()
        .filter(|hit| hit.key.kind.as_str() == "fact")
        .map(|hit| hit.key.id)
        .collect()
}

// ---------------------------------------------------------------------------
// HSI-014 — invalidar mueve la fila; revertir la devuelve intacta
// ---------------------------------------------------------------------------

/// HSI-014 (S2/S4): archiving moves the row instead of flagging it, taking the
/// evidence rows and the bounded access history with it, and the revert returns
/// the fact with the same entities, the same causal reference and the same
/// bridge edge. A live fact is refused (the archive stores a verdict, it never
/// makes one) and a second revert has nothing to revert.
#[test]
fn hsi_014_archive_moves_the_invalidated_row_and_revert_restores_it_whole() {
    let (_dir, store) = open_store();
    let scope = acme();
    let sqlite = create_node(&store, &scope, "SQLite");
    let postgres = create_node(&store, &scope, "Postgres");

    // The fact that will be invalidated: curated text, two evidence refs (one
    // with a locator, one with an excerpt hash) and an access history.
    let old = capture(
        &store,
        &scope,
        sqlite,
        FactObject::Node(postgres),
        Some("SQLite is chosen over Postgres for the local brain"),
        vec![
            evidence("file:///docs/plan.md", Some("§2"), None),
            evidence("file:///docs/install.md", None, Some("one writer, one file")),
        ],
    );
    assert!(old.created);
    store
        .write(|tx| record_access(tx, old.fact_id))
        .expect("first access");
    store
        .write(|tx| record_access(tx, old.fact_id))
        .expect("second access");

    // The replacement seals it: the fact is now invalidated (superseded), which
    // is the only state the archive accepts.
    let replacement = capture_with(
        &store,
        &scope,
        sqlite,
        "chosen_over",
        FactObject::Value("postgres 15"),
        Some("Postgres 15 is adopted instead"),
        Vec::new(),
        Some(old.fact_id),
    );
    assert!(replacement.created);

    // The bridge edge `quipu_link` owns (node-owned, not fact-owned).
    insert_bridge_edge(&store, &scope, sqlite, postgres);

    let trace_before = trace(&store, old.fact_id).expect("trace before archiving");
    assert_eq!(trace_before.verdict, Verdict::Superseded);
    assert_eq!(trace_before.evidences.len(), 2, "two evidence rows before");
    assert_eq!(trace_before.bridge.len(), 1, "the bridge edge is visible before");
    let row_before = fact_row(&store, old.fact_id);
    let evidence_before = evidence_rows(&store, old.fact_id);
    let access_before = access_rows(&store, old.fact_id);
    assert_eq!(access_before.len(), 2);

    // The archive never makes a verdict: a live fact is refused, and the
    // refusal writes nothing.
    let refusal = store
        .write_archive(|tx| archive_fact(tx, &scope, replacement.fact_id, "manual"))
        .expect_err("a live fact cannot be archived");
    assert!(
        matches!(refusal, ArchiveError::FactNotInvalidated { .. }),
        "expected FactNotInvalidated, got {refusal:?}"
    );
    assert!(
        refusal.to_string().contains("not invalidated"),
        "the refusal explains itself: {refusal}"
    );
    assert!(
        trace(&store, replacement.fact_id).is_ok(),
        "a refused archive leaves the fact where it was"
    );

    // Archive: the row and its dependants leave the hot tables.
    let archived = store
        .write_archive(|tx| archive_fact(tx, &scope, old.fact_id, "superseded"))
        .expect("archive the superseded fact");
    assert_eq!(archived.fact_id, old.fact_id);
    assert_eq!(archived.lifecycle_state, "superseded");
    assert_eq!(archived.evidence_rows, 2, "both evidence rows moved");
    assert_eq!(archived.access_rows, 2, "the access history moved");
    assert_eq!(archived.archive_reason, "superseded");

    // HSI-014/015: `trace` reads `mq_facts` by id with no validity predicate,
    // so a missing row is the move itself, not a filter over a marked row.
    assert!(
        matches!(
            trace(&store, old.fact_id),
            Err(engine::store::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows))
        ),
        "the archived fact is no longer in the hot table"
    );

    let listing = store
        .read(|conn| archived_facts(conn, &scope))
        .expect("list the archive");
    assert_eq!(listing.len(), 1);
    assert_eq!(listing[0].fact_id, old.fact_id);
    assert_eq!(listing[0].subject_node_id, sqlite);
    assert_eq!(listing[0].lifecycle_state, "superseded");
    assert_eq!(listing[0].superseded_by, Some(replacement.fact_id));
    assert_eq!(listing[0].evidence_rows, 2);
    assert_eq!(listing[0].access_rows, 2);
    assert_eq!(listing[0].archive_reason, "superseded");

    // Revert: everything the caller could observe before the archive reads the
    // same, bridge edge included.
    let restored = store
        .write_archive(|tx| restore_fact(tx, &scope, old.fact_id))
        .expect("revert the archived fact");
    assert_eq!(restored.fact_id, old.fact_id);
    assert_eq!(restored.evidence_rows, 2);
    assert_eq!(restored.access_rows, 2);
    assert_eq!(
        trace(&store, old.fact_id).expect("trace after the revert"),
        trace_before
    );

    // The row itself is identical apart from the one rederived timestamp, and
    // its dependants came back with the same identity and content.
    assert_eq!(
        without_updated_at(fact_row(&store, old.fact_id)),
        without_updated_at(row_before),
        "a revert restores every column verbatim"
    );
    assert_eq!(evidence_rows(&store, old.fact_id), evidence_before);
    assert_eq!(access_rows(&store, old.fact_id), access_before);
    assert!(
        store
            .read(|conn| archived_facts(conn, &scope))
            .expect("list the archive")
            .is_empty(),
        "the archive is empty again"
    );

    // Reverting twice has nothing to revert.
    let again = store
        .write_archive(|tx| restore_fact(tx, &scope, old.fact_id))
        .expect_err("a restored fact is not archived");
    assert!(matches!(again, ArchiveError::NotArchived(_)), "got {again:?}");
    assert!(again.to_string().contains("not in the cold archive"));
}

// ---------------------------------------------------------------------------
// HSI-015 — el recall caliente no ve filas invalidadas ni las filtra
// ---------------------------------------------------------------------------

/// HSI-015 (S2): the hot table holds no invalidated row once it is archived, so
/// the recall path needs no state predicate to leave it out — `trace` (a plain
/// primary-key read) reports no row at all, while the live fact stays exactly
/// as recallable as before, and the archived text never reaches a page.
#[test]
fn hsi_015_hot_recall_holds_no_invalid_row_and_needs_no_state_predicate() {
    let (_dir, store) = open_store();
    let scope = acme();
    let node = create_node(&store, &scope, "Quipu");

    // One fact that stays live, one that an explicit supersede invalidates.
    let stale = capture(
        &store,
        &scope,
        node,
        FactObject::Value("archived"),
        Some("the quipuarchiveonly corpus is retired"),
        Vec::new(),
    );
    let live = capture_with(
        &store,
        &scope,
        node,
        "chosen_over",
        FactObject::Value("retained"),
        Some("the quipusearchable budget rule is retained"),
        Vec::new(),
        Some(stale.fact_id),
    );
    assert!(live.created);

    assert_eq!(
        recall_ids(&store, "quipuarchiveonly"),
        Vec::<i64>::new(),
        "an invalidated claim is already not a search result"
    );
    assert_eq!(recall_ids(&store, "quipusearchable"), vec![live.fact_id]);

    let archived = store
        .write_archive(|tx| archive_fact(tx, &scope, stale.fact_id, "superseded"))
        .expect("archive the superseded fact");
    assert_eq!(archived.lifecycle_state, "superseded");

    // The row is gone from the table the hot path reads: no predicate of ours
    // is what keeps it out of an answer any more.
    assert!(
        matches!(
            trace(&store, stale.fact_id),
            Err(engine::store::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows))
        ),
        "the hot table holds no invalidated row"
    );
    assert_eq!(
        recall_ids(&store, "quipuarchiveonly"),
        Vec::<i64>::new(),
        "the archived text reaches no hot recall page"
    );
    assert_eq!(
        recall_ids(&store, "quipusearchable"),
        vec![live.fact_id],
        "a live fact's recall is unchanged by another fact's archiving"
    );
    assert_eq!(
        store
            .read(|conn| archived_facts(conn, &scope))
            .expect("list the archive")
            .len(),
        1,
        "the archive is where the row lives now"
    );

    // Reverting puts it back where the hot path can see it again (D25: the
    // history was never deleted, only moved).
    store
        .write_archive(|tx| restore_fact(tx, &scope, stale.fact_id))
        .expect("revert the archived fact");
    assert_eq!(
        trace(&store, stale.fact_id).expect("trace after revert").verdict,
        Verdict::Superseded,
        "the restored row reports the verdict it was archived with"
    );
    assert_eq!(
        recall_ids(&store, "quipuarchiveonly"),
        Vec::<i64>::new(),
        "restored but still invalidated: the recall predicate is now the backstop"
    );
}
