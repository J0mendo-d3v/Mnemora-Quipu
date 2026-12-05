//! Compass artifact tests (round `v1.3-dogfood`, task T2 [S2,S3,S4,S5];
//! `odd/tasks/v13-dogfood.md`). Each test names the rule it covers, in the
//! HSI-018/019 shapes the RE doc §11 freezes:
//!
//! - **HSI-018 delta** — a delta whose watermark did not move does not rewrite
//!   the document (byte-identical artifact, `refreshed: false`), and a memory
//!   written after the watermark DOES enter the next delta;
//! - **HSI-019 degradation** — every named reason for a full refresh produces
//!   `mode: full` with the reason recorded, and every full refresh records one;
//! - **S2 deterministic projection** — the document is a totals-only
//!   projection of the graph (counts, per-kind totals, the release-notes
//!   status), never free text and never a model's words, so the same rows
//!   always produce the same bytes;
//! - **S4 budget discipline** — the artifact measures its own bytes, so the
//!   reading surface that serves it pays the byte budget for it;
//! - **S5 single author** — a refresh reads the graph and mints no bridge edge.
//!
//! Contracts: `docs/plan.md` §2 (D8/D9 deterministic projection, D24-H3,
//! D25, D28-P5). Scratch state lives in the system temp dir, never inside the
//! worktree.

use std::path::PathBuf;

use rusqlite::params;
use tempfile::{TempDir, tempdir};
use ureq::serde_json::{Value as Json, json};

use engine::compass::{
    COMPASS_STATE_KEY, CompassArtifact, CompassConfig, CompassRefresh, DegradeReason, RefreshMode,
    ReleaseNotesCounts, refresh,
};
use engine::engram_reader::{ReaderCursor, update_reader_state};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;

/// The clock every engine test states explicitly: the artifact never reads one.
const NOW: &str = "2026-12-05T10:00:00.000Z";

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// Seed one fact whose `updated_at` the test states, so the watermark axis is
/// pinned by the fixture instead of racing `strftime('%f')` (millisecond
/// precision). The rows are ordinary knowledge rows; every assertion below
/// reads the projection through the public [`refresh`] API.
fn seed_fact(store: &Store, claim: &str, updated_at: &str) -> i64 {
    store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &acme())?;
            tx.execute(
                "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                 VALUES (?1, 'entity', ?2, ?2)",
                params![scope_row, claim],
            )?;
            let node_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO mq_facts
                     (scope_id, subject_node_id, predicate, object_value, fact_text,
                      confidence, lifecycle_state, derived_freshness, updated_at)
                 VALUES (?1, ?2, 'holds', ?3, ?3, 0.9, 'validated', 'active', ?4)",
                params![scope_row, node_id, claim, updated_at],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("seed one fact")
}

/// Seed one stored bridge edge (`quipu_link`'s output shape), so the S5 pin can
/// assert the refresh neither mints nor deletes one.
fn seed_bridge_edge(store: &Store) {
    store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &acme())?;
            let mut nodes = Vec::new();
            for name in ["linked fact", "linked symbol"] {
                tx.execute(
                    "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                     VALUES (?1, 'entity', ?2, ?2)",
                    params![scope_row, name],
                )?;
                nodes.push(tx.last_insert_rowid());
            }
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type, provenance, confidence)
                 VALUES (?1, ?2, ?3, 'justifies', 'curated', 1.0)",
                params![scope_row, nodes[0], nodes[1]],
            )?;
            Ok(())
        })
        .expect("seed one bridge edge");
}

fn stored_edges(store: &Store) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row("SELECT COUNT(*) FROM mq_edges", [], |row| row.get(0))
        })
        .expect("count stored edges")
}

fn materialize(store: &Store, config: &CompassConfig, forced: bool, now: &str) -> CompassRefresh {
    refresh_open(store, config, forced, now, None)
}

fn refresh_open(
    store: &Store,
    config: &CompassConfig,
    forced: bool,
    now: &str,
    release_notes: Option<ReleaseNotesCounts>,
) -> CompassRefresh {
    store
        .write(|tx| refresh(tx, &acme(), config, forced, now, release_notes))
        .expect("refresh the compass artifact")
        .expect("the compass is enabled")
}

/// The document as a JSON value (the projection, decoded like a reader does).
fn document(artifact: &CompassArtifact) -> Json {
    ureq::serde_json::from_str(&artifact.document).expect("the document is JSON")
}

// ---------------------------------------------------------------------------
// HSI-019: the first materialization is a full refresh with a named reason
// ---------------------------------------------------------------------------

#[test]
fn the_first_materialization_is_full_and_names_why() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");

    let first = materialize(&store, &CompassConfig::default(), false, NOW);

    assert_eq!(first.mode, RefreshMode::Full, "{first:?}");
    assert_eq!(
        first.reason,
        Some(DegradeReason::NoBaselineArtifact),
        "a full refresh always records a reason: {first:?}"
    );
    assert!(first.refreshed, "the first call materializes: {first:?}");
    assert_eq!(first.artifact.scope, acme().to_string());
    assert_eq!(first.artifact.watermark, None, "an empty scope has no watermark");
    assert_eq!(
        first.artifact.schema_version,
        store.schema_version().expect("schema version"),
        "the artifact records the schema it was built on"
    );

    let doc = document(&first.artifact);
    assert_eq!(doc["scope"], json!(acme().to_string()));
    assert_eq!(doc["facts_total"], json!(0));
    assert_eq!(doc["pending_review"], json!(0));
    assert_eq!(doc["release_notes"], json!({}), "no stage record yet");
    assert!(first.artifact.bytes() > 0, "the artifact measures its own bytes");
    assert_eq!(first.artifact.bytes(), first.artifact.document.len());
}

// ---------------------------------------------------------------------------
// HSI-018 clause 1: a delta whose watermark did not move rewrites nothing
// ---------------------------------------------------------------------------

#[test]
fn an_unchanged_watermark_does_not_rewrite_the_document() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    seed_fact(&store, "acme ships v1", "2026-12-05T09:00:00.000Z");

    let first = materialize(&store, &CompassConfig::default(), false, NOW);
    assert_eq!(first.mode, RefreshMode::Full);
    assert_eq!(first.artifact.watermark.as_deref(), Some("2026-12-05T09:00:00.000Z"));

    // A later call with no write in between: the delta has nothing to see, so
    // the artifact is served exactly as materialized — same bytes, same hash,
    // same materialization instant, and `refreshed: false` says so.
    let second = materialize(&store, &CompassConfig::default(), false, "2026-12-05T10:05:00.000Z");
    assert_eq!(second.mode, RefreshMode::Delta, "{second:?}");
    assert_eq!(second.reason, None, "a delta is not a degradation: {second:?}");
    assert!(!second.refreshed, "nothing changed, nothing was rewritten: {second:?}");
    assert_eq!(second.artifact.document, first.artifact.document);
    assert_eq!(second.artifact.hash(), first.artifact.hash());
    assert_eq!(second.artifact.materialized_at, first.artifact.materialized_at);
    assert_eq!(second.artifact.watermark, first.artifact.watermark);
}

// ---------------------------------------------------------------------------
// HSI-018 clause 2: a memory written after the watermark enters the next delta
// ---------------------------------------------------------------------------

#[test]
fn a_memory_written_after_the_watermark_enters_the_next_delta() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    seed_fact(&store, "acme ships v1", "2026-12-05T09:00:00.000Z");
    let first = materialize(&store, &CompassConfig::default(), false, NOW);
    assert_eq!(document(&first.artifact)["facts_total"], json!(1));

    seed_fact(&store, "acme ships v2", "2026-12-05T09:30:00.000Z");
    let second = materialize(&store, &CompassConfig::default(), false, "2026-12-05T10:05:00.000Z");

    assert_eq!(second.mode, RefreshMode::Delta, "{second:?}");
    assert_eq!(second.reason, None, "{second:?}");
    assert!(second.refreshed, "the post-watermark memory moved the delta: {second:?}");
    assert_ne!(second.artifact.hash(), first.artifact.hash());
    assert_eq!(second.artifact.materialized_at, "2026-12-05T10:05:00.000Z");
    assert_eq!(second.artifact.watermark.as_deref(), Some("2026-12-05T09:30:00.000Z"));
    let doc = document(&second.artifact);
    assert_eq!(doc["facts_total"], json!(2));
    assert_eq!(doc["nodes"], json!(2));

    // And the watermark that just moved covers the memory it saw: a third call
    // with nothing new is a no-op again.
    let third = materialize(&store, &CompassConfig::default(), false, "2026-12-05T10:06:00.000Z");
    assert!(!third.refreshed, "{third:?}");
    assert_eq!(third.artifact.document, second.artifact.document);
}

// ---------------------------------------------------------------------------
// HSI-019: each named degradation is a full refresh with its reason recorded
// ---------------------------------------------------------------------------

#[test]
fn a_forced_refresh_is_full_and_names_its_reason() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let first = materialize(&store, &CompassConfig::default(), false, NOW);

    let forced = materialize(&store, &CompassConfig::default(), true, "2026-12-05T10:00:01.000Z");
    assert_eq!(forced.mode, RefreshMode::Full, "{forced:?}");
    assert_eq!(forced.reason, Some(DegradeReason::ForcedRefresh), "{forced:?}");
    assert!(forced.refreshed, "{forced:?}");
    // Same graph, so the projection is the same projection: a forced full
    // refresh re-materializes, it does not invent content.
    assert_eq!(forced.artifact.document, first.artifact.document);
    assert_ne!(forced.artifact.materialized_at, first.artifact.materialized_at);
}

#[test]
fn a_schema_change_since_materialization_is_full_and_named() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    // The artifact an older binary left behind: same stream, one migration
    // older schema (this is exactly the row an upgrade must not trust).
    store
        .write(|tx| {
            update_reader_state(
                tx,
                &acme(),
                &ReaderCursor {
                    key: COMPASS_STATE_KEY,
                    last_cursor: None,
                    last_run_at: None,
                    notes: Some(
                        r#"{"schema_version":12,"materialized_at":"2026-12-01T10:00:00.000Z","document":"{}"}"#,
                    ),
                },
            )
        })
        .expect("seed an artifact from an older schema");

    let refreshed = materialize(&store, &CompassConfig::default(), false, NOW);

    assert_eq!(refreshed.mode, RefreshMode::Full, "{refreshed:?}");
    assert_eq!(
        refreshed.reason,
        Some(DegradeReason::SchemaVersionChanged),
        "{refreshed:?}"
    );
    assert!(refreshed.refreshed, "{refreshed:?}");
    assert_eq!(
        refreshed.artifact.schema_version,
        store.schema_version().expect("schema version")
    );
    assert_eq!(document(&refreshed.artifact)["facts_total"], json!(0));
}

#[test]
fn an_unreadable_artifact_is_full_and_named() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    store
        .write(|tx| {
            update_reader_state(
                tx,
                &acme(),
                &ReaderCursor {
                    key: COMPASS_STATE_KEY,
                    last_cursor: None,
                    last_run_at: None,
                    notes: Some("not json at all"),
                },
            )
        })
        .expect("seed an unreadable artifact");

    let refreshed = materialize(&store, &CompassConfig::default(), false, NOW);
    assert_eq!(refreshed.mode, RefreshMode::Full, "{refreshed:?}");
    assert_eq!(
        refreshed.reason,
        Some(DegradeReason::StructuredDocUnreadable),
        "an unreadable baseline degrades to a full refresh, named: {refreshed:?}"
    );
    assert!(refreshed.refreshed, "{refreshed:?}");
}

#[test]
fn an_artifact_older_than_max_age_with_no_delta_activity_is_full_and_named() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let config = CompassConfig { enabled: true, max_age_seconds: 60 };
    materialize(&store, &config, false, NOW);

    // 61 s later, nothing written since: the artifact revalidates in full.
    let expired = materialize(&store, &config, false, "2026-12-05T10:01:01.000Z");
    assert_eq!(expired.mode, RefreshMode::Full, "{expired:?}");
    assert_eq!(expired.reason, Some(DegradeReason::ArtifactExpired), "{expired:?}");
    assert!(expired.refreshed, "{expired:?}");
}

#[test]
fn expiry_never_fires_on_a_zero_max_age_and_waits_for_delta_activity() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    seed_fact(&store, "acme ships v1", "2026-12-05T09:00:00.000Z");

    // `max_age_seconds = 0` is the documented "delta only" setting: an old
    // artifact is never revalidated on the clock alone.
    let off = materialize(&store, &CompassConfig::default(), false, NOW);
    let later = materialize(&store, &CompassConfig::default(), false, "2027-01-05T10:00:00.000Z");
    assert_eq!(later.mode, RefreshMode::Delta, "{later:?}");
    assert_eq!(later.reason, None, "{later:?}");
    assert!(!later.refreshed, "{later:?}");
    assert_eq!(later.artifact.document, off.artifact.document);

    // With a window, an artifact past it but carrying delta activity takes the
    // cheap arm: the delta is what the watermark is for, not the clock.
    let config = CompassConfig { enabled: true, max_age_seconds: 60 };
    seed_fact(&store, "acme ships v2", "2026-12-05T10:00:30.000Z");
    let delta = materialize(&store, &config, false, "2026-12-05T10:01:31.000Z");
    assert_eq!(delta.mode, RefreshMode::Delta, "{delta:?}");
    assert!(delta.refreshed, "{delta:?}");
    assert_eq!(document(&delta.artifact)["facts_total"], json!(2));
}

// ---------------------------------------------------------------------------
// S2: a deterministic, free-text-free projection
// ---------------------------------------------------------------------------

#[test]
fn the_document_is_a_deterministic_projection_without_free_text() {
    let claim = "a sentence a human wrote about acme";
    let mut documents = Vec::new();
    for _ in 0..2 {
        let (_dir, path) = temp_db();
        let store = Store::open(&path).expect("open");
        seed_fact(&store, claim, "2026-12-05T09:00:00.000Z");
        let artifact = materialize(&store, &CompassConfig::default(), false, NOW).artifact;
        documents.push((artifact.document.clone(), artifact.hash()));
    }
    assert_eq!(
        documents[0], documents[1],
        "the same rows produce the same bytes, in any store"
    );
    assert!(
        !documents[0].0.contains(claim),
        "the projection carries counts, never the claim's text: {}",
        documents[0].0
    );

    let doc: Json =
        ureq::serde_json::from_str(&documents[0].0).expect("the document is JSON");
    let keys: Vec<&str> = doc
        .as_object()
        .expect("document object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "edges",
            "facts_total",
            "facts_unvalidated",
            "nodes",
            "pending_review",
            "pending_reviews_by_kind",
            "release_notes",
            "scope",
            "sources",
            "stale_count",
            "symbols_total",
        ],
        "{doc}"
    );
}

// ---------------------------------------------------------------------------
// S2: the release-notes status rides the projection
// ---------------------------------------------------------------------------

#[test]
fn the_release_notes_status_rides_the_projection() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let counts = ReleaseNotesCounts { files_seen: 1, versions_found: 4, drift_candidates: 0 };

    let refreshed = refresh_open(&store, &CompassConfig::default(), false, NOW, Some(counts));

    let doc = document(&refreshed.artifact);
    assert_eq!(
        doc["release_notes"],
        json!({"files_seen": 1, "versions_found": 4, "drift_candidates": 0}),
        "the stage's counter is what the artifact reports: {doc}"
    );
}

// ---------------------------------------------------------------------------
// S5: the projection reads the graph and mints no bridge edge
// ---------------------------------------------------------------------------

#[test]
fn a_refresh_mints_no_bridge_edge() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    seed_bridge_edge(&store);
    seed_fact(&store, "acme ships v1", "2026-12-05T09:00:00.000Z");
    let before = stored_edges(&store);
    assert_eq!(before, 1);

    materialize(&store, &CompassConfig::default(), false, NOW);
    seed_fact(&store, "acme ships v2", "2026-12-05T09:30:00.000Z");
    materialize(&store, &CompassConfig::default(), false, "2026-12-05T10:05:00.000Z");
    materialize(&store, &CompassConfig::default(), true, "2026-12-05T10:06:00.000Z");

    assert_eq!(
        stored_edges(&store),
        before,
        "quipu_link is the only bridge author (D24-H3): a full and a delta refresh mint none"
    );
}

// ---------------------------------------------------------------------------
// Config: `[compass]` keys, hand-parsed like every other section
// ---------------------------------------------------------------------------

#[test]
fn a_disabled_compass_materializes_nothing() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    let config = CompassConfig { enabled: false, max_age_seconds: 0 };

    assert!(
        store
            .write(|tx| refresh(tx, &acme(), &config, false, NOW, None))
            .expect("refresh runs")
            .is_none(),
        "a disabled compass serves no artifact"
    );
    let rows: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_reader_state WHERE \"key\" = ?1",
                params![COMPASS_STATE_KEY],
                |row| row.get(0),
            )
        })
        .expect("count artifact rows");
    assert_eq!(rows, 0, "a disabled compass stores nothing");
}

#[test]
fn the_compass_keys_resolve_from_the_compass_section() {
    let defaults = CompassConfig::default();
    assert_eq!(defaults, CompassConfig { enabled: true, max_age_seconds: 0 });
    assert_eq!(
        CompassConfig::from_sources(None),
        defaults,
        "no config file is the shipped default"
    );
    assert_eq!(
        CompassConfig::from_sources(Some("[retrieval]\nmax_tokens = 8\n")),
        defaults,
        "another section never configures the compass"
    );
    assert_eq!(
        CompassConfig::from_sources(Some("[compass]\nenabled = false\nmax_age_seconds = 90\n")),
        CompassConfig { enabled: false, max_age_seconds: 90 }
    );
    assert_eq!(
        CompassConfig::from_sources(Some("[compass]\nenabled = off\n")),
        CompassConfig { enabled: false, max_age_seconds: 0 },
        "the shared switch vocabulary applies"
    );
    assert_eq!(
        CompassConfig::from_sources(Some("[compass]\nmax_age_seconds = nonsense\n")),
        defaults,
        "an unparseable window keeps its default instead of guessing"
    );
}
