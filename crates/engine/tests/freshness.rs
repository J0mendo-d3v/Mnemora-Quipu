//! Integration tests for the T3 freshness/lifecycle layer (task T3 [S9,S13],
//! F1c). Each test names the contract rule it covers:
//! - migration 003 upgrades an existing 002 database in place, prior data intact;
//! - `mq_episode_refs` dual IDs with UNIQUE(engram_sync_id, scope_id) upsert
//!   (D24-H2, D27-PA9);
//! - `mq_review_candidates` typed + versioned vocabulary (D27-PA7) and the
//!   approve/reject/dismiss decision flow;
//! - `mq_access_log` bounded to 32 coalesced timestamps per fact and
//!   `occurrence_count` kept as a *separate* evidence counter (D27-PA5);
//! - a derived proposal never mutates graph/bridge data (D24-H3, S9 delicacy).
//!
//! Contracts: `docs/plan.md` §4; `odd/tasks/plan-v1.md` T3.
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::path::PathBuf;

use rusqlite::{OptionalExtension, params};
use tempfile::{tempdir, TempDir};

use engine::scope::ScopeId;
use engine::store::freshness::{
    ACCESS_LOG_CAP, CandidateKind, CandidateProvenance, Decision, EpisodeRef, NewCandidate,
    ReviewCandidate, decide_candidate, increment_occurrence, propose_review_candidate,
    record_access, upsert_episode_ref,
};
use engine::store::scope_bindings::ensure_scope;
use engine::store::{Store, StoreError};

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

/// A curated episode ref with every capture field set (S12 What/Why/Where).
fn episode<'a>(sync_id: &'a str, observation_id: i64) -> EpisodeRef<'a> {
    EpisodeRef {
        engram_observation_id: observation_id,
        engram_sync_id: sync_id,
        engram_project: "acme-engram",
        captured_at: Some("2026-12-01T12:00:00.000Z"),
        what: Some("SQLite store landed"),
        why: Some("F1a core prerequisite"),
        where_text: Some("crates/engine/src/store.rs"),
    }
}

/// The engine's generated timestamps must render the RFC3339 UTC millis shape
/// `YYYY-MM-DDTHH:MM:SS.mmmZ` (migration 001/003 default expression).
fn assert_rfc3339_utc_millis(ts: &str) {
    assert_eq!(ts.len(), 24, "timestamp '{ts}' must be the fixed RFC3339 UTC millis shape");
    assert!(ts.ends_with('Z'), "timestamp '{ts}' must end with Z");
    assert_eq!(&ts[10..11], "T", "timestamp '{ts}' date/time separator");
    assert_eq!(&ts[4..5], "-");
    assert_eq!(&ts[7..8], "-");
    assert_eq!(&ts[13..14], ":");
    assert_eq!(&ts[16..17], ":");
    assert_eq!(&ts[19..20], ".");
    for (range, part) in [
        (0..4, "year"),
        (5..7, "month"),
        (8..10, "day"),
        (11..13, "hour"),
        (14..16, "minute"),
        (17..19, "second"),
        (20..23, "millis"),
    ] {
        assert!(
            ts[range.clone()].bytes().all(|b| b.is_ascii_digit()),
            "timestamp '{ts}' has a non-digit {part} ({range:?})"
        );
    }
}

/// Row count of one schema table. Test-only trusted literals.
fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        })
        .expect("count rows")
}

struct EpisodeRow {
    id: i64,
    observation_id: i64,
    project: String,
    captured_at: Option<String>,
    what: Option<String>,
    why: Option<String>,
    where_text: Option<String>,
}

/// Read the stored episode ref for `(scope, sync_id)`, proving the quoted
/// `"where"` keyword column round-trips.
fn read_episode(store: &Store, scope: &ScopeId, sync_id: &str) -> Option<EpisodeRow> {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id, engram_observation_id, engram_project, captured_at, what, why, \"where\"
                 FROM mq_episode_refs WHERE scope_id = ?1 AND engram_sync_id = ?2",
                params![scope.to_string(), sync_id],
                |r| {
                    Ok(EpisodeRow {
                        id: r.get(0)?,
                        observation_id: r.get(1)?,
                        project: r.get(2)?,
                        captured_at: r.get(3)?,
                        what: r.get(4)?,
                        why: r.get(5)?,
                        where_text: r.get(6)?,
                    })
                },
            )
            .optional()
        })
        .expect("read episode ref")
}

/// Seed one scope + one knowledge node + one fact; returns the fact id.
fn seed_fact(store: &Store, scope: &ScopeId) -> i64 {
    store
        .write(|tx| {
            let scope_row = ensure_scope(tx, scope)?;
            tx.execute(
                "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                 VALUES (?1, 'technology', 'SQLite', 'sqlite')",
                params![scope_row],
            )?;
            let node = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, fact_text, confidence)
                 VALUES (?1, ?2, 'uses', 'SQLite persists facts', 0.9)",
                params![scope_row, node],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("seed fact")
}

// ---------------------------------------------------------------------------
// Migration 003 (S9 freshness substrate, S13 review queue)
// ---------------------------------------------------------------------------

/// Upgrade rule (T3): migration 003 applies on a database that already holds
/// 001 + 002 + data, leaving every prior row intact, the three new tables
/// present and `occurrence_count` backfilled to 0 (later additive migrations
/// such as 004 and 005 also apply on the same upgrade path).
#[test]
fn migration_003_upgrades_an_existing_002_database() {
    let (_dir, path) = temp_db();

    // Pre-existing 002 database: both migrations applied by hand plus one
    // scope, one node and one fact (the data the upgrade must preserve).
    let conn = rusqlite::Connection::open(&path).expect("open raw db");
    conn.execute_batch(include_str!("../src/store/migrations/001_initial_tables.sql"))
        .expect("apply 001 by hand");
    conn.execute(
        "INSERT INTO mq_schema_migrations (version, name) VALUES (1, '001_initial_tables')",
        [],
    )
    .expect("record 001");
    conn.execute_batch(include_str!("../src/store/migrations/002_scope_bindings.sql"))
        .expect("apply 002 by hand");
    conn.execute(
        "INSERT INTO mq_schema_migrations (version, name) VALUES (2, '002_scope_bindings')",
        [],
    )
    .expect("record 002");
    conn.execute(
        "INSERT INTO mq_scopes (scope_id, owner_user_id, visibility_policy, sync_policy)
         VALUES ('acme@deadbeef', 'user-a', 'private', 'local')",
        [],
    )
    .expect("seed pre-existing scope");
    conn.execute(
        "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
         VALUES (1, 'technology', 'SQLite', 'sqlite')",
        [],
    )
    .expect("seed pre-existing node");
    conn.execute(
        "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, fact_text, confidence)
         VALUES (1, 1, 'uses', 'SQLite persists facts', 0.9)",
        [],
    )
    .expect("seed pre-existing fact");
    drop(conn);

    let store = Store::open(&path).expect("open upgrades the database");
    assert_eq!(
        store.schema_version().expect("schema version"),
        10,
        "003 plus the later additive 004-009 all apply to a 002 database"
    );
    let (migrations, scopes, nodes, facts, tables, occurrence_columns) = store
        .with_connection(|conn| {
            let migrations: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))?;
            let scopes: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get(0))?;
            let nodes: i64 = conn.query_row("SELECT COUNT(*) FROM mq_nodes", [], |r| r.get(0))?;
            let facts: i64 = conn.query_row("SELECT COUNT(*) FROM mq_facts", [], |r| r.get(0))?;
            let tables: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('mq_episode_refs','mq_review_candidates','mq_access_log')",
                [],
                |r| r.get(0),
            )?;
            let occurrence_columns: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('mq_facts')
                 WHERE name = 'occurrence_count' AND \"notnull\" = 1 AND dflt_value = '0'",
                [],
                |r| r.get(0),
            )?;
            Ok((migrations, scopes, nodes, facts, tables, occurrence_columns))
        })
        .expect("inspect upgraded schema");
    assert_eq!(migrations, 10, "001 through 010 are each recorded once");
    assert_eq!(scopes, 1, "pre-existing 002 scope survives the upgrade");
    assert_eq!(nodes, 1, "pre-existing node survives the upgrade");
    assert_eq!(facts, 1, "pre-existing fact survives the upgrade");
    assert_eq!(tables, 3, "migration 003 created its three tables");
    assert_eq!(
        occurrence_columns, 1,
        "mq_facts.occurrence_count is NOT NULL DEFAULT 0 (backfilled for existing rows)"
    );

    // The pre-existing fact got the column default without a rewrite of its
    // freshness state (D25 columns already came from migration 001).
    let (occurrence, lifecycle, freshness) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT occurrence_count, lifecycle_state, derived_freshness
                 FROM mq_facts WHERE id = 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
        })
        .expect("read upgraded fact");
    assert_eq!(occurrence, 0, "existing rows backfill occurrence_count to 0");
    assert_eq!(lifecycle, "candidate");
    assert_eq!(freshness, "active");
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// mq_episode_refs (D24-H2, D27-PA9)
// ---------------------------------------------------------------------------

/// Upsert rule (D24-H2): one ref per `(engram_sync_id, scope)` — a re-capture
/// updates the observation id and curated metadata in place, while another
/// sync id is a new row.
#[test]
fn episode_ref_upsert_updates_in_place_per_sync_and_scope() {
    let (_dir, store) = open_store();
    let scope = acme();

    let first_id = store
        .write(|tx| upsert_episode_ref(tx, &scope, &episode("sync-1", 101)))
        .expect("first capture");
    let mut recaptured = episode("sync-1", 202);
    recaptured.what = Some("SQLite store re-captured");
    recaptured.why = Some("observation refreshed");
    recaptured.where_text = Some("crates/engine/src/store/migrations.rs");
    let second_id = store
        .write(|tx| upsert_episode_ref(tx, &scope, &recaptured))
        .expect("re-capture of the same sync id");

    assert_eq!(second_id, first_id, "same (sync_id, scope) reuses the row");
    assert_eq!(count(&store, "mq_episode_refs"), 1, "re-capture never duplicates");
    let row = read_episode(&store, &scope, "sync-1").expect("stored ref");
    assert_eq!(row.id, first_id);
    assert_eq!(row.observation_id, 202, "observation id follows the newest capture");
    assert_eq!(row.project, "acme-engram");
    assert_eq!(row.captured_at.as_deref(), Some("2026-12-01T12:00:00.000Z"));
    assert_eq!(row.what.as_deref(), Some("SQLite store re-captured"));
    assert_eq!(row.why.as_deref(), Some("observation refreshed"));
    assert_eq!(
        row.where_text.as_deref(),
        Some("crates/engine/src/store/migrations.rs"),
        "the quoted \"where\" column round-trips the curated Where"
    );

    // A different Engram sync id is a different episode: a new row.
    store
        .write(|tx| upsert_episode_ref(tx, &scope, &episode("sync-2", 303)))
        .expect("second sync id");
    assert_eq!(count(&store, "mq_episode_refs"), 2);
    assert_eq!(
        read_episode(&store, &scope, "sync-2").expect("second ref").observation_id,
        303
    );
    store.close().expect("close");
}

/// Identity rule (D24-H2): the UNIQUE key is `(engram_sync_id, scope_id)` —
/// a duplicate pair is rejected outright, while the same sync id under another
/// scope is a distinct ref row (scope-scoped identity, same key order as the
/// T3 DDL contract).
#[test]
fn episode_ref_identity_is_sync_and_scope() {
    let (_dir, store) = open_store();

    store
        .write(|tx| upsert_episode_ref(tx, &acme(), &episode("shared-sync", 101)))
        .expect("ref in first scope");
    store
        .write(|tx| upsert_episode_ref(tx, &beta(), &episode("shared-sync", 101)))
        .expect("same sync id in another scope is a distinct ref");
    assert_eq!(count(&store, "mq_episode_refs"), 2);

    let duplicate = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_episode_refs
                     (scope_id, engram_observation_id, engram_sync_id, engram_project)
                 VALUES (?1, 999, 'shared-sync', 'acme-engram')",
                params![acme().to_string()],
            )?;
            Ok(())
        })
        .expect_err("duplicate (sync_id, scope) must be rejected");
    assert!(
        duplicate.to_string().contains("UNIQUE constraint failed"),
        "expected a UNIQUE violation, got: {duplicate}"
    );
    assert_eq!(count(&store, "mq_episode_refs"), 2, "rejected insert stored nothing");
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// mq_review_candidates (D27-PA7, D24-H3)
// ---------------------------------------------------------------------------

/// Lifecycle-follow rule (P3): a `fact_revalidation` decision is about the fact
/// it names, so it must move that fact exactly as the `lifecycle` transitions
/// do — approve promotes it (`validated` unless already `superseded`),
/// reject expires it softly, dismiss leaves it alone — and re-deciding moves it
/// to the latest decision's state (one row, no decision history in v1).
#[test]
fn deciding_a_fact_revalidation_candidate_moves_the_fact_it_is_about() {
    let (_dir, store) = open_store();
    let scope = acme();
    let fact = seed_fact(&store, &scope);
    // The live evidence shape: the fact waits as `candidate`/`needs_review`
    // while its candidate sits in the queue.
    set_fact_state(&store, fact, "candidate", "needs_review");
    let candidate = propose_fact_candidate(&store, &scope, &format!("{{\"fact_id\":{fact}}}"));

    let approved = store
        .write(|tx| decide_candidate(tx, candidate.id, Decision::Approve, "user-a"))
        .expect("approve the fact candidate");
    assert_eq!(approved.status, "approved");
    assert_eq!(
        fact_state(&store, fact),
        ("validated".to_owned(), "active".to_owned()),
        "an approval promotes the fact like the lifecycle revalidate arm"
    );

    // Re-decision, latest wins: approving then rejecting expires the fact.
    store
        .write(|tx| decide_candidate(tx, candidate.id, Decision::Reject, "user-b"))
        .expect("reject the fact candidate");
    assert_eq!(
        fact_state(&store, fact),
        ("validated".to_owned(), "expired".to_owned()),
        "a rejection expires the fact softly: the row survives, its freshness does not"
    );
    assert_eq!(count(&store, "mq_facts"), 1, "expiry never deletes a fact (D25)");

    // And the round-trip back: rejecting then approving promotes it again.
    store
        .write(|tx| decide_candidate(tx, candidate.id, Decision::Approve, "user-c"))
        .expect("approve after reject");
    assert_eq!(
        fact_state(&store, fact),
        ("validated".to_owned(), "active".to_owned()),
        "the latest decision wins, in both directions"
    );

    // Dismiss is an audit note about the proposal, never a change to the fact.
    let before = fact_state(&store, fact);
    store
        .write(|tx| decide_candidate(tx, candidate.id, Decision::Dismiss, "user-d"))
        .expect("dismiss the fact candidate");
    assert_eq!(fact_state(&store, fact), before, "dismiss changes nothing about the fact");

    // A superseded fact keeps its lineage: approval restores freshness, never
    // the `superseded` lifecycle state (the revalidate arm's CASE).
    let superseded = seed_fact(&store, &beta());
    set_fact_state(&store, superseded, "superseded", "needs_review");
    let candidate =
        propose_fact_candidate(&store, &beta(), &format!("{{\"fact_id\":{superseded}}}"));
    store
        .write(|tx| decide_candidate(tx, candidate.id, Decision::Approve, "user-a"))
        .expect("approve a superseded fact's candidate");
    assert_eq!(
        fact_state(&store, superseded),
        ("superseded".to_owned(), "active".to_owned()),
        "a superseded fact stays superseded"
    );
    store.close().expect("close");
}

/// Untouched rule (P3): a decision only moves a fact it can positively
/// identify — a payload without an integer `fact_id`, a candidate of another
/// kind, or a fact of another scope leaves every fact exactly as it was.
#[test]
fn a_decision_leaves_a_fact_it_cannot_identify_untouched() {
    let (_dir, store) = open_store();
    let scope = acme();
    let acme_fact = seed_fact(&store, &scope);
    set_fact_state(&store, acme_fact, "candidate", "needs_review");
    let beta_fact = seed_fact(&store, &beta());
    set_fact_state(&store, beta_fact, "candidate", "needs_review");
    let acme_state = fact_state(&store, acme_fact);
    let beta_state = fact_state(&store, beta_fact);

    // No usable fact_id in the payload (a drift candidate names a library).
    let no_fact_id = propose_fact_candidate(
        &store,
        &scope,
        "{\"library\":\"react\",\"affected_fact_ids\":[3]}",
    );
    store
        .write(|tx| decide_candidate(tx, no_fact_id.id, Decision::Approve, "user-a"))
        .expect("approve a candidate without a fact_id");
    assert_eq!(fact_state(&store, acme_fact), acme_state);

    // A non-numeric fact_id is not usable either.
    let string_fact_id =
        propose_fact_candidate(&store, &scope, &format!("{{\"fact_id\":\"{acme_fact}\"}}"));
    store
        .write(|tx| decide_candidate(tx, string_fact_id.id, Decision::Approve, "user-a"))
        .expect("approve a candidate with a non-numeric fact_id");
    assert_eq!(fact_state(&store, acme_fact), acme_state, "a string id identifies nothing");

    // Another candidate kind is not about a fact's lifecycle.
    let dedup = store
        .write(|tx| {
            propose_review_candidate(
                tx,
                &scope,
                &NewCandidate {
                    kind: CandidateKind::Dedup,
                    provenance: CandidateProvenance::Derived,
                    payload_json: &format!("{{\"fact_id\":{acme_fact}}}"),
                    proposed_a: None,
                    proposed_b: None,
                    reason: Some("same knowledge captured twice"),
                },
            )
        })
        .expect("propose a dedup candidate");
    store
        .write(|tx| decide_candidate(tx, dedup.id, Decision::Approve, "user-a"))
        .expect("approve a dedup candidate");
    assert_eq!(fact_state(&store, acme_fact), acme_state, "a dedup decision merges nothing");

    // A fact of another scope: the candidate's scope owns what it may move.
    let foreign =
        propose_fact_candidate(&store, &scope, &format!("{{\"fact_id\":{beta_fact}}}"));
    store
        .write(|tx| decide_candidate(tx, foreign.id, Decision::Reject, "user-a"))
        .expect("reject a candidate naming another scope's fact");
    assert_eq!(fact_state(&store, beta_fact), beta_state, "cross-scope decisions move nothing");

    // A fact id that names no row: stamping it no-ops instead of failing, so a
    // candidate row is never left undecided because its fact is gone.
    let missing = propose_fact_candidate(&store, &scope, "{\"fact_id\":999999}");
    let decided = store
        .write(|tx| decide_candidate(tx, missing.id, Decision::Reject, "user-a"))
        .expect("reject a candidate naming a missing fact");
    assert_eq!(decided.status, "rejected");
    store.close().expect("close");
}

/// Typed-enum rule (D27-PA7): every frozen v1 kind is accepted and stored
/// verbatim, a new candidate starts `pending` with its JSON payload intact,
/// and the CHECK vocabulary rejects unknown kind / provenance / status values.
#[test]
fn review_candidate_typed_kinds_payload_and_check_vocabulary() {
    let (_dir, store) = open_store();
    let scope = acme();

    let kinds = [
        (CandidateKind::IdentityMerge, "identity_merge"),
        (CandidateKind::Dedup, "dedup"),
        (CandidateKind::ObservedIn, "observed_in"),
        (CandidateKind::FactRevalidation, "fact_revalidation"),
        (CandidateKind::RenameMerge, "rename_merge"),
    ];
    for (kind, literal) in kinds {
        let payload = format!("{{\"kind\":\"{literal}\",\"confidence\":0.5}}");
        let candidate = store
            .write(|tx| {
                propose_review_candidate(
                    tx,
                    &scope,
                    &NewCandidate {
                        kind,
                        provenance: CandidateProvenance::Deterministic,
                        payload_json: &payload,
                        proposed_a: Some("SQLite"),
                        proposed_b: Some("sqlite"),
                        reason: Some("deterministic normalization clash"),
                    },
                )
            })
            .expect("propose candidate");
        assert_eq!(candidate.kind, literal, "kind literal is the frozen vocabulary");
        assert_eq!(candidate.status, "pending", "a new candidate waits for review");
        assert_eq!(candidate.provenance, "deterministic");
        assert_eq!(candidate.payload_json, payload, "payload JSON round-trips");
        assert_eq!(candidate.decided_at, None);
        assert_eq!(candidate.decided_by, None);
    }
    assert_eq!(count(&store, "mq_review_candidates"), 5);

    let derived = store
        .write(|tx| {
            propose_review_candidate(
                tx,
                &scope,
                &NewCandidate {
                    kind: CandidateKind::Dedup,
                    provenance: CandidateProvenance::Derived,
                    payload_json: "{}",
                    proposed_a: None,
                    proposed_b: None,
                    reason: None,
                },
            )
        })
        .expect("propose derived candidate");
    assert_eq!(derived.provenance, "derived");

    for (case, column, value) in [
        ("unknown-kind", "kind", "merge"),
        ("unknown-provenance", "provenance", "curated"),
        ("unknown-status", "status", "queued"),
    ] {
        let rejected = store
            .write(|tx| {
                tx.execute(
                    &format!(
                        "INSERT INTO mq_review_candidates (scope_id, kind, provenance, payload_json)
                         VALUES (?1,
                                 CASE WHEN ?2 = 'kind' THEN ?3 ELSE 'dedup' END,
                                 CASE WHEN ?2 = 'provenance' THEN ?3 ELSE 'derived' END,
                                 '{{}}')"
                    ),
                    params![scope.to_string(), column, value],
                )?;
                if column == "status" {
                    tx.execute(
                        "UPDATE mq_review_candidates SET status = ?1 WHERE id = 1",
                        params![value],
                    )?;
                }
                Ok(())
            })
            .expect_err(format!("{case} must be rejected").as_str());
        assert!(
            rejected.to_string().contains("CHECK constraint failed"),
            "{case}: {rejected}"
        );
    }
    store.close().expect("close");
}

/// Decision rule (T3): approve / reject / dismiss stamp `status`, `decided_at`
/// and `decided_by`; re-deciding an already-terminal candidate is allowed and
/// last-wins (one row, no history table in v1).
#[test]
fn decide_candidate_sets_status_and_audit_fields_last_wins() {
    let (_dir, store) = open_store();
    let scope = acme();

    let pending = store
        .write(|tx| {
            propose_review_candidate(
                tx,
                &scope,
                &NewCandidate {
                    kind: CandidateKind::FactRevalidation,
                    provenance: CandidateProvenance::Derived,
                    payload_json: "{\"fact_id\":1}",
                    proposed_a: Some("fact:1"),
                    proposed_b: None,
                    reason: Some("declared expiry reached"),
                },
            )
        })
        .expect("propose candidate");
    assert_eq!(pending.status, "pending");

    let approved = store
        .write(|tx| decide_candidate(tx, pending.id, Decision::Approve, "user-a"))
        .expect("approve");
    assert_eq!(approved.status, "approved");
    assert_eq!(approved.decided_by.as_deref(), Some("user-a"));
    assert_rfc3339_utc_millis(approved.decided_at.as_deref().expect("decided_at stamped"));

    // Terminal → terminal re-decision is allowed: last decision wins.
    let rejected = store
        .write(|tx| decide_candidate(tx, pending.id, Decision::Reject, "user-b"))
        .expect("reject after approve");
    assert_eq!(rejected.status, "rejected");
    assert_eq!(rejected.decided_by.as_deref(), Some("user-b"));
    let dismissed = store
        .write(|tx| decide_candidate(tx, pending.id, Decision::Dismiss, "user-c"))
        .expect("dismiss after reject");
    assert_eq!(dismissed.status, "dismissed");
    assert_eq!(dismissed.decided_by.as_deref(), Some("user-c"));
    assert_rfc3339_utc_millis(dismissed.decided_at.as_deref().expect("decided_at stamped"));
    assert_eq!(count(&store, "mq_review_candidates"), 1, "last-wins keeps one row");

    let missing = store
        .write(|tx| decide_candidate(tx, 999_999, Decision::Approve, "user-a"))
        .expect_err("deciding a missing candidate must fail");
    assert!(
        matches!(missing, StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)),
        "unexpected error for a missing candidate: {missing:?}"
    );
    store.close().expect("close");
}

/// Stored `(lifecycle_state, derived_freshness)` of one fact — the two columns
/// a review decision about a headless fact moves (P3).
fn fact_state(store: &Store, fact_id: i64) -> (String, String) {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
                params![fact_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .expect("read fact state")
}

/// Seed the stored lifecycle/freshness of one fact, the state a checker
/// (acquire drift, fire-and-forget contradicting capture) leaves behind.
fn set_fact_state(store: &Store, fact_id: i64, lifecycle: &str, freshness: &str) {
    let updated = store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_facts SET lifecycle_state = ?1, derived_freshness = ?2
                 WHERE id = ?3",
                params![lifecycle, freshness, fact_id],
            )
        })
        .expect("seed fact state");
    assert_eq!(updated, 1, "exactly one stored row for fact {fact_id}");
}

/// Queue one `fact_revalidation` candidate whose payload names `fact_id` (the
/// payload shape every producer writes: orphan sweep, registry drift, conflict).
fn propose_fact_candidate(store: &Store, scope: &ScopeId, payload: &str) -> ReviewCandidate {
    store
        .write(|tx| {
            propose_review_candidate(
                tx,
                scope,
                &NewCandidate {
                    kind: CandidateKind::FactRevalidation,
                    provenance: CandidateProvenance::Derived,
                    payload_json: payload,
                    proposed_a: None,
                    proposed_b: None,
                    reason: Some("the stored fact needs re-validation"),
                },
            )
        })
        .expect("propose the fact candidate")
}

// ---------------------------------------------------------------------------
// mq_access_log + occurrence_count (D27-PA5)
// ---------------------------------------------------------------------------

/// Bounding rule (D27-PA5): appends are coalesced — 40 accesses leave exactly
/// 32 timestamps and the newest 32 ids survive, per fact.
#[test]
fn record_access_keeps_the_32_newest_timestamps_per_fact() {
    let (_dir, store) = open_store();
    let fact = seed_fact(&store, &acme());

    for _ in 0..40 {
        store
            .write(|tx| record_access(tx, fact))
            .expect("record one access");
    }
    let ids = store
        .with_connection(|conn| {
            let mut stmt =
                conn.prepare("SELECT id FROM mq_access_log WHERE fact_id = ?1 ORDER BY id")?;
            let rows = stmt
                .query_map(params![fact], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read access log");
    assert_eq!(
        ids.len() as i64,
        ACCESS_LOG_CAP,
        "the log is bounded to 32 timestamps per fact"
    );
    let expected: Vec<i64> = (40 - ACCESS_LOG_CAP + 1..=40).collect();
    assert_eq!(ids, expected, "newest ids kept, oldest evicted");

    // The bound is per fact: another fact's log is untouched by this trimming.
    let other_fact = seed_fact(&store, &beta());
    store
        .write(|tx| record_access(tx, other_fact))
        .expect("access another fact");
    let (other_rows, fact_rows) = store
        .with_connection(|conn| {
            let other: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mq_access_log WHERE fact_id = ?1",
                params![other_fact],
                |r| r.get(0),
            )?;
            let first: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mq_access_log WHERE fact_id = ?1",
                params![fact],
                |r| r.get(0),
            )?;
            Ok((other, first))
        })
        .expect("count access rows per fact");
    assert_eq!(other_rows, 1);
    assert_eq!(fact_rows, ACCESS_LOG_CAP, "other facts never consume this fact's budget");
    store.close().expect("close");
}

/// Counter-split rule (D27-PA5): `occurrence_count` defaults to 0, increments
/// one per call (safe to repeat), and stays untouched by access bookkeeping —
/// evidence merges and reads are different counters.
#[test]
fn occurrence_count_defaults_to_zero_and_is_independent_of_access_log() {
    let (_dir, store) = open_store();
    let fact = seed_fact(&store, &acme());

    let read_occurrence = |store: &Store| {
        store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT occurrence_count FROM mq_facts WHERE id = ?1",
                    params![fact],
                    |r| r.get::<_, i64>(0),
                )
            })
            .expect("read occurrence_count")
    };
    assert_eq!(read_occurrence(&store), 0, "capture starts at zero occurrences");

    let after_first = store
        .write(|tx| increment_occurrence(tx, fact))
        .expect("first occurrence");
    let after_second = store
        .write(|tx| increment_occurrence(tx, fact))
        .expect("second occurrence");
    assert_eq!((after_first, after_second), (1, 2), "each call adds exactly one");
    assert_eq!(read_occurrence(&store), 2);

    store
        .write(|tx| record_access(tx, fact))
        .expect("record access");
    assert_eq!(read_occurrence(&store), 2, "an access is not an occurrence");
    assert_eq!(count(&store, "mq_access_log"), 1);

    let missing = store
        .write(|tx| increment_occurrence(tx, 999_999))
        .expect_err("incrementing a missing fact must fail");
    assert!(
        matches!(missing, StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)),
        "unexpected error for a missing fact: {missing:?}"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// Derived proposals never apply themselves (D24-H3, S9)
// ---------------------------------------------------------------------------

/// Honesty rule (D24-H3 + S9): queueing a *derived* candidate is review-only —
/// no node, edge, fact or alias row changes, and no bridge authorship happens
/// (`quipu_link` stays the sole bridge author; bridge tables are later tasks).
#[test]
fn derived_candidate_does_not_mutate_graph_state() {
    let (_dir, store) = open_store();
    let scope = acme();

    let (scope_row, node_a, node_b, fact) = store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &scope)?;
            let mut nodes = [0i64; 2];
            // Distinct entities: migration 004 makes (scope, type, normalized
            // name) UNIQUE, so fixture nodes must not shadow each other.
            for (i, name) in ["SQLite", "DuckDB"].iter().enumerate() {
                tx.execute(
                    "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                     VALUES (?1, 'technology', ?2, ?3)",
                    params![scope_row, name, name.to_lowercase()],
                )?;
                nodes[i] = tx.last_insert_rowid();
            }
            tx.execute(
                "INSERT INTO mq_edges (scope_id, source_node_id, target_node_id, relation_type,
                                       provenance, confidence, status)
                 VALUES (?1, ?2, ?3, 'relates_to', 'curated', 1.0, 'active')",
                params![scope_row, nodes[0], nodes[1]],
            )?;
            tx.execute(
                "INSERT INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
                 VALUES (?1, ?2, 'sqlite', 'curated_label')",
                params![scope_row, nodes[0]],
            )?;
            tx.execute(
                "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, fact_text, confidence)
                 VALUES (?1, ?2, 'uses', 'SQLite persists facts', 0.9)",
                params![scope_row, nodes[0]],
            )?;
            Ok((scope_row, nodes[0], nodes[1], tx.last_insert_rowid()))
        })
        .expect("seed graph");

    let snapshot = |store: &Store| {
        let counts = (
            count(store, "mq_nodes"),
            count(store, "mq_edges"),
            count(store, "mq_facts"),
            count(store, "mq_aliases"),
        );
        let (lifecycle, freshness, occurrence): (String, String, i64) = store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT lifecycle_state, derived_freshness, occurrence_count
                     FROM mq_facts WHERE id = ?1",
                    params![fact],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .expect("read fact state");
        (counts, lifecycle, freshness, occurrence)
    };
    let before = snapshot(&store);

    let candidate = store
        .write(|tx| {
            propose_review_candidate(
                tx,
                &scope,
                &NewCandidate {
                    kind: CandidateKind::IdentityMerge,
                    provenance: CandidateProvenance::Derived,
                    payload_json: "{\"a\":\"SQLite\",\"b\":\"sqlite\"}",
                    proposed_a: Some("SQLite"),
                    proposed_b: Some("sqlite"),
                    reason: Some("normalized names collide"),
                },
            )
        })
        .expect("queue derived proposal");
    assert_eq!(candidate.status, "pending");
    assert_eq!(candidate.provenance, "derived");

    assert_eq!(
        snapshot(&store),
        before,
        "a derived proposal must not touch nodes/edges/facts/aliases or their state"
    );
    assert_eq!(count(&store, "mq_review_candidates"), 1, "only the proposal row was written");
    let nodes = store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, canonical_name, status FROM mq_nodes ORDER BY id",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read nodes");
    assert_eq!(
        nodes,
        vec![
            (node_a, "SQLite".to_owned(), "active".to_owned()),
            (node_b, "DuckDB".to_owned(), "active".to_owned()),
        ],
        "both entities keep their identity; the merge stays a human decision"
    );
    assert_eq!(scope_row, seed_scope_row(&store, &scope));
    store.close().expect("close");
}

/// Canonical scope row of an existing scope (read-only lookup used to prove
/// the derived proposal wrote no scope rows either).
fn seed_scope_row(store: &Store, scope: &ScopeId) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id FROM mq_scopes WHERE scope_id = ?1",
                params![scope.to_string()],
                |r| r.get(0),
            )
        })
        .expect("read scope row")
}
