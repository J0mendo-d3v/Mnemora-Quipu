//! Integration tests for the F4 Engram reader (task T8 [S6→D15]).
//!
//! Each test names the contract rule it covers:
//! - compact search previews parse into the hit shape (D28-P1), with
//!   tolerance for both documented field namings (`id`/`observation_id`,
//!   `type`/`observation_type`) — the fixture is the JSON approximation of
//!   the PA9-observed compact result (`Found 2 memories: [#4 decision ...]`):
//!   PA9 recorded the CLI text, the reader targets the documented HTTP
//!   `{results:[...]}` shape;
//! - preview-only promotion writes one episode ref with What=title and no
//!   detail GET; full-text promotion performs the detail GET but still stores
//!   metadata only (D28-P2);
//! - D15 fail-closed binding: missing/superseded binding refuses insertion;
//! - idempotent re-promotion on UNIQUE(engram_sync_id, scope_id) (D24-H2);
//! - graceful degrade: non-2xx → Http, garbage JSON → bounded Schema, refused
//!   connection → Offline, all with zero writes;
//! - D25 evidence_orphan sweep: only a confirmed 404 marks a fact orphaned
//!   (+ derived fact_revalidation candidate), a live observation is untouched,
//!   an offline run is skipped (no invented obsolescence), the batch is capped
//!   at 50 and no history row is deleted;
//! - U4 D25 chain: a promoted ref of a live observation becomes ONE review
//!   candidate (suggested fact text from the compact preview, no fact written,
//!   idempotent per ref), and the sweep classification separates cited refs
//!   (ok) from refs in review (a pending/approved candidate) and from
//!   `evidence_orphan`s — the last class only is the orphan warning.
//!
//! ZERO-NETWORK DISCIPLINE: every HTTP test talks to a LOCAL tiny_http mock
//! bound to `127.0.0.1:0`; the real Engram daemon is never contacted.
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::collections::VecDeque;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use rusqlite::{Connection, params};
use tempfile::{TempDir, tempdir};

use engine::engram_reader::{
    DEFAULT_SEARCH_LIMIT, EngramReaderError, MatchMode, OrphanRefClasses, OrphanReport,
    PromotePolicy, ReaderConfig, ReaderCursor, SearchFilter, classify_orphan_refs,
    promote_candidate, search_candidates, sweep_orphans, update_reader_state,
};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::freshness::{
    CandidateKind, CandidateProvenance, Decision, EpisodeRef, NewCandidate, decide_candidate,
    propose_review_candidate, upsert_episode_ref,
};
use engine::store::scope_bindings::ensure_scope;

/// Compact two-hit search preview (documented HTTP shape).
const SEARCH_BODY: &str = r#"{"results":[
  {"id":4,"sync_id":"obs-4","title":"SQLite WAL decided","type":"decision",
   "state":"active","scope":"project","project":"mnemora-quipu","pinned":true,
   "preview":"WAL mode chosen for the store","truncated":false},
  {"id":7,"sync_id":"obs-7","title":"Reader is read-only","type":"architecture",
   "state":"active","scope":"project","project":"mnemora-quipu","pinned":false,
   "preview":"The reader never writes facts"}
]}"#;

/// Both field-naming variants in one payload (older/newer Engram payloads).
const FIELD_VARIANTS_BODY: &str = r#"{"results":[
  {"observation_id":11,"sync_id":"sync-a","title":"A","observation_type":"decision",
   "state":"active","scope":"project","pinned":false,"preview":"a"},
  {"id":12,"sync_id":"sync-b","title":"B","observation_type":"bugfix",
   "state":"active","scope":"project","pinned":true,"preview":"b","truncated":true}
]}"#;

/// One-hit compact preview used by the promotion tests (detail call count 2).
const SINGLE_SEARCH_BODY: &str = r#"{"results":[
  {"id":4,"sync_id":"obs-4","title":"SQLite WAL decided","type":"decision",
   "state":"active","scope":"project","project":"mnemora-quipu","pinned":true,
   "preview":"WAL mode chosen for the store","truncated":false}
]}"#;

/// One-hit preview WITHOUT the optional `project` field: promotion must fall
/// back to the filter's project (the `hit.project OR filter_project` rule).
const NO_PROJECT_SEARCH_BODY: &str = r#"{"results":[
  {"id":4,"sync_id":"obs-4","title":"SQLite WAL decided","type":"decision",
   "state":"active","scope":"project","pinned":true,
   "preview":"WAL mode chosen for the store"}
]}"#;

/// One-hit preview whose observation Engram already superseded (U4 scope rule:
/// replaced knowledge keeps its episode ref but is no promotion material).
const SUPERSEDED_SEARCH_BODY: &str = r#"{"results":[
  {"id":5,"sync_id":"obs-5","title":"WAL mode chosen","type":"decision",
   "state":"superseded","scope":"project","project":"mnemora-quipu","pinned":false,
   "preview":"WAL mode was replaced by the plain rollback journal"}
]}"#;

/// Observation detail (`GET /observations/{id}`) carrying the extended body
/// that must never be persisted by the engine (D28-P2).
const DETAIL_BODY: &str = r#"{"id":4,"sync_id":"obs-4","title":"SQLite WAL decided",
  "content":"the full observation body 4","type":"decision",
  "created_at":"2026-12-01T12:00:00.000Z"}"#;

/// One captured request: enough to assert method/URL/Authorization exactly.
#[derive(Debug, Clone, PartialEq)]
struct CapturedRequest {
    method: String,
    url: String,
    authorization: Option<String>,
}

/// Local mock: serves `canned` responses in order, capturing every request.
struct MockServer {
    port: u16,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    _handle: JoinHandle<()>,
}

impl MockServer {
    fn captured(&self) -> Vec<CapturedRequest> {
        self.captured.lock().expect("captured lock").clone()
    }
}

fn start_mock(canned: Vec<(u16, String)>) -> MockServer {
    let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind mock to localhost");
    let port = server.server_addr().to_ip().expect("tcp listener").port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let canned = Arc::new(Mutex::new(VecDeque::from(canned)));

    let captured_for_thread = Arc::clone(&captured);
    let canned_for_thread = Arc::clone(&canned);
    let handle = std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let authorization = request
                .headers()
                .iter()
                .find(|h| h.field.as_str().to_ascii_lowercase() == "authorization")
                .map(|h| h.value.as_str().to_string());
            captured_for_thread.lock().expect("captured lock").push(CapturedRequest {
                method: request.method().to_string(),
                url: request.url().to_string(),
                authorization,
            });
            let (status, body) = canned_for_thread
                .lock()
                .expect("canned lock")
                .pop_front()
                .expect("mock received an unserved request");
            let response = tiny_http::Response::from_string(body).with_status_code(status);
            request
                .respond(response)
                .expect("mock respond on live connection");
        }
    });

    MockServer { port, captured, _handle: handle }
}

/// A port with no listener: connect(2) yields ECONNREFUSED (Offline path).
fn closed_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

/// Reader pointed at the LOCAL mock / closed port (zero real network).
fn config(port: u16) -> ReaderConfig {
    ReaderConfig {
        base_url: format!("http://127.0.0.1:{port}"),
        bearer: None,
        timeout_secs: 5,
    }
}

fn project_filter(query: &str) -> SearchFilter {
    let mut filter = SearchFilter::new(query);
    filter.project = Some("mnemora-quipu".to_string());
    filter
}

// ---------------------------------------------------------------------------
// Store fixtures
// ---------------------------------------------------------------------------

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

fn count(store: &Store, table: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        })
        .expect("count rows")
}

fn bind_active(store: &Store, scope: &ScopeId, project: &str) {
    store
        .write(|tx| {
            ensure_scope(tx, scope)?;
            tx.execute(
                "INSERT INTO mq_scope_bindings
                     (scope_id, scope_kind, external_project, binding_state)
                 VALUES (?1, 'engram', ?2, 'active')",
                params![scope.to_string(), project],
            )?;
            Ok(())
        })
        .expect("active engam binding");
}

/// One stored episode ref as the database renders it.
#[derive(Debug, PartialEq)]
struct EpisodeRow {
    id: i64,
    observation_id: i64,
    sync_id: String,
    project: String,
    captured_at: Option<String>,
    what: Option<String>,
    why: Option<String>,
    where_text: Option<String>,
}

fn read_episode_refs(store: &Store) -> Vec<EpisodeRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, engram_observation_id, engram_sync_id, engram_project,
                        captured_at, what, why, \"where\"
                 FROM mq_episode_refs ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(EpisodeRow {
                    id: row.get(0)?,
                    observation_id: row.get(1)?,
                    sync_id: row.get(2)?,
                    project: row.get(3)?,
                    captured_at: row.get(4)?,
                    what: row.get(5)?,
                    why: row.get(6)?,
                    where_text: row.get(7)?,
                })
            })?;
            rows.collect()
        })
        .expect("read episode refs")
}

/// Seed one episode ref plus one fact whose evidence cites it as decimal text
/// (the T3 `mq_fact_evidence.episode_ref_id` contract). Returns (fact, ref).
fn seed_fact_with_evidence(
    conn: &Connection,
    scope: &ScopeId,
    observation_id: i64,
    sync_id: &str,
) -> rusqlite::Result<(i64, i64)> {
    let ref_id = upsert_episode_ref(
        conn,
        scope,
        &EpisodeRef {
            engram_observation_id: observation_id,
            engram_sync_id: sync_id,
            engram_project: "mnemora-quipu",
            captured_at: None,
            what: Some("evidence"),
            why: None,
            where_text: None,
        },
    )?;
    let scope_row = ensure_scope(conn, scope)?;
    // One shared entity node per scope keeps the mq_nodes identity index happy.
    let node_id: i64 = conn.query_row(
        "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
         VALUES (?1, 'entity', 'SQLite', 'sqlite')
         ON CONFLICT(scope_id, node_type, normalized_name)
         DO UPDATE SET canonical_name = excluded.canonical_name
         RETURNING id",
        params![scope_row],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, fact_text, confidence)
         VALUES (?1, ?2, 'uses', ?3, 0.9)",
        params![scope_row, node_id, format!("fact citing observation {observation_id}")],
    )?;
    let fact_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO mq_fact_evidence (fact_id, episode_ref_id, evidence_kind, role)
         VALUES (?1, ?2, 'engram_episode', 'direct')",
        params![fact_id, ref_id.to_string()],
    )?;
    Ok((fact_id, ref_id))
}

fn seed_orphan_fixture(
    store: &Store,
    scope: &ScopeId,
    observation_id: i64,
    sync_id: &str,
) -> (i64, i64) {
    store
        .write(|tx| seed_fact_with_evidence(tx, scope, observation_id, sync_id))
        .expect("seed fact + evidence")
}

fn fact_freshness(store: &Store, fact_id: i64) -> String {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT derived_freshness FROM mq_facts WHERE id = ?1",
                params![fact_id],
                |row| row.get(0),
            )
        })
        .expect("read fact freshness")
}

// ---------------------------------------------------------------------------
// 1. Compact search previews
// ---------------------------------------------------------------------------

/// D28-P1 rule: compact search previews parse into the full hit shape and the
/// request carries the documented parameters (`q`, optional `project`,
/// `limit`, `match_mode`, `response_format=compact`).
#[test]
fn search_parses_compact_preview_json() {
    let mock = start_mock(vec![(200, SEARCH_BODY.to_string())]);
    let mut filter = project_filter("sqlite store");
    filter.limit = 2;
    filter.match_mode = MatchMode::All;

    let hits = search_candidates(&config(mock.port), &filter).expect("compact search parses");
    assert_eq!(hits.len(), 2);

    assert_eq!(hits[0].observation_id, 4);
    assert_eq!(hits[0].sync_id, "obs-4");
    assert_eq!(hits[0].title, "SQLite WAL decided");
    assert_eq!(hits[0].observation_type, "decision");
    assert_eq!(hits[0].state, "active");
    assert_eq!(hits[0].scope, "project");
    assert_eq!(hits[0].project.as_deref(), Some("mnemora-quipu"));
    assert!(hits[0].pinned);
    assert_eq!(hits[0].preview, "WAL mode chosen for the store");
    assert!(!hits[0].truncated);

    assert_eq!(hits[1].observation_id, 7);
    assert_eq!(hits[1].sync_id, "obs-7");
    assert!(!hits[1].pinned);
    assert_eq!(hits[1].preview, "The reader never writes facts");
    assert!(!hits[1].truncated);

    let captured = mock.captured();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "GET");
    let url = &captured[0].url;
    assert!(url.starts_with("/search?"), "{url}");
    // ureq encodes a space in query values as '+' (documented wire behavior).
    assert!(url.contains("q=sqlite+store"), "{url}");
    assert!(url.contains("project=mnemora-quipu"), "{url}");
    assert!(url.contains("limit=2"), "{url}");
    assert!(url.contains("match_mode=all"), "{url}");
    assert!(url.contains("response_format=compact"), "{url}");
    assert_eq!(captured[0].authorization, None, "no bearer configured = no header");
}

// ---------------------------------------------------------------------------
// 2. Field-naming tolerance + bearer injection
// ---------------------------------------------------------------------------

/// Identity rule: both field namings (`id`/`observation_id`,
/// `type`/`observation_type`) parse into the same canonical hit fields, and a
/// configured bearer is sent as `Authorization: Bearer <token>` (memory only).
#[test]
fn search_tolerates_both_field_namings_and_sends_bearer() {
    let mock = start_mock(vec![(200, FIELD_VARIANTS_BODY.to_string())]);
    let cfg = config(mock.port).with_bearer("secret-token");

    let hits = search_candidates(&cfg, &SearchFilter::new("reader")).expect("both namings parse");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].observation_id, 11);
    assert_eq!(hits[0].sync_id, "sync-a");
    assert_eq!(hits[0].observation_type, "decision");
    assert!(!hits[0].truncated && !hits[0].pinned);
    assert_eq!(hits[1].observation_id, 12);
    assert_eq!(hits[1].observation_type, "bugfix");
    assert!(hits[1].pinned);
    assert!(hits[1].truncated);

    let captured = mock.captured();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].authorization.as_deref(), Some("Bearer secret-token"));
    assert!(
        captured[0].url.contains("match_mode=all"),
        "SearchFilter::new mirrors the installed Engram default: {}",
        captured[0].url
    );
}

// ---------------------------------------------------------------------------
// 3. Preview-only promotion
// ---------------------------------------------------------------------------

/// D28-P2 rule (default): promotion upserts one ref per hit with What=title,
/// Why/Where NULL, the candidate project from the hit, and performs NO detail
/// GET (one search request only). The reader writes no facts.
#[test]
fn promote_preview_only_writes_ref_without_detail_call() {
    let mock = start_mock(vec![(200, SEARCH_BODY.to_string())]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");

    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };
    let report = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("preview-only promotion");

    assert_eq!(report.candidates, 2);
    assert_eq!(report.promoted.len(), 2);

    let rows = read_episode_refs(&store);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, report.promoted[0]);
    assert_eq!(rows[0].observation_id, 4);
    assert_eq!(rows[0].sync_id, "obs-4");
    assert_eq!(rows[0].project, "mnemora-quipu");
    assert_eq!(rows[0].what.as_deref(), Some("SQLite WAL decided"));
    assert_eq!(rows[0].why, None);
    assert_eq!(rows[0].where_text, None);
    assert!(rows[0].captured_at.is_some(), "run timestamp fills captured_at");
    assert_eq!(rows[1].sync_id, "obs-7");

    let captured = mock.captured();
    assert_eq!(captured.len(), 1, "preview-only promotion never calls /observations");
    assert!(captured[0].url.starts_with("/search?"), "{}", captured[0].url);
    assert_eq!(count(&store, "mq_facts"), 0, "the reader writes no facts (D24-H3)");
}

// ---------------------------------------------------------------------------
// 4. Full-text promotion
// ---------------------------------------------------------------------------

/// D28-P2 rule (opt-in): `promote_full_text` performs the detail GET (search +
/// detail = 2 requests) to enrich metadata, but the observation body stays in
/// Engram — What remains the preview title and no content column is written.
#[test]
fn promote_full_text_fetches_detail_but_stores_preview_meta() {
    let mock = start_mock(vec![
        (200, SINGLE_SEARCH_BODY.to_string()),
        (200, DETAIL_BODY.to_string()),
    ]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");

    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: true,
    };
    let report = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("full-text promotion");
    assert_eq!(report.promoted.len(), 1);

    let captured = mock.captured();
    assert_eq!(captured.len(), 2, "one search + one detail GET");
    assert_eq!(captured[0].method, "GET");
    assert!(captured[0].url.starts_with("/search?"), "{}", captured[0].url);
    assert_eq!(captured[1].method, "GET");
    assert_eq!(captured[1].url, "/observations/4");

    let rows = read_episode_refs(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].what.as_deref(), Some("SQLite WAL decided"));
    assert_eq!(rows[0].why, None);
    assert_eq!(rows[0].where_text, None);
    assert_eq!(
        rows[0].captured_at.as_deref(),
        Some("2026-12-01T12:00:00.000Z"),
        "detail created_at enriches captured_at"
    );
    assert!(
        !rows[0].what.as_deref().unwrap_or("").contains("the full observation body 4"),
        "the observation body must never be persisted (D28-P2)"
    );
}

// ---------------------------------------------------------------------------
// 5. D15 fail-closed bindings
// ---------------------------------------------------------------------------

/// D15 rule: promotion requires an ACTIVE `engram` binding of the candidate
/// project to the caller's scope. No binding → BindMismatch listing the
/// candidates; active → success; superseded → refused again (live check).
#[test]
fn promote_fails_closed_without_active_binding() {
    let mock = start_mock(vec![
        (200, SINGLE_SEARCH_BODY.to_string()),
        (200, SINGLE_SEARCH_BODY.to_string()),
        (200, SINGLE_SEARCH_BODY.to_string()),
    ]);
    let (_dir, store) = open_store();
    let scope = acme();
    store
        .write(|tx| ensure_scope(tx, &scope))
        .expect("scope row exists");
    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };

    let refused = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect_err("no binding must refuse promotion");
    match refused {
        EngramReaderError::BindMismatch { project, candidates } => {
            assert_eq!(project, "mnemora-quipu");
            assert_eq!(candidates, vec!["obs-4".to_string()]);
        }
        other => panic!("expected BindMismatch, got {other:?}"),
    }
    assert_eq!(count(&store, "mq_episode_refs"), 0, "refused insert writes nothing");

    bind_active(&store, &scope, "mnemora-quipu");
    promote_candidate(&store, &config(mock.port), &scope, &policy).expect("active binding promotes");
    assert_eq!(count(&store, "mq_episode_refs"), 1);

    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_scope_bindings SET binding_state = 'superseded'
                 WHERE external_project = 'mnemora-quipu'",
                [],
            )?;
            Ok(())
        })
        .expect("supersede binding");
    let refused_again = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect_err("superseded binding fails closed");
    assert!(matches!(refused_again, EngramReaderError::BindMismatch { .. }));
    assert_eq!(
        count(&store, "mq_episode_refs"),
        1,
        "the refused re-promotion adds no row"
    );
}

// ---------------------------------------------------------------------------
// 6. Idempotent re-promotion
// ---------------------------------------------------------------------------

/// D24-H2 rule: the episode-ref identity is (sync id, scope); re-promotion
/// updates the same row, and the filter project is the fallback when the hit
/// does not report one.
#[test]
fn re_promotion_is_idempotent_on_sync_id_and_scope() {
    let mock = start_mock(vec![
        (200, NO_PROJECT_SEARCH_BODY.to_string()),
        (200, NO_PROJECT_SEARCH_BODY.to_string()),
    ]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");
    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };

    let first = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("first promotion");
    let second = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("re-promotion");

    assert_eq!(first.promoted, second.promoted, "same ref row id both runs");
    assert_eq!(count(&store, "mq_episode_refs"), 1, "one row after two runs");
    let rows = read_episode_refs(&store);
    assert_eq!(rows[0].project, "mnemora-quipu", "filter project fills the gap");
}

// ---------------------------------------------------------------------------
// 6b. The sync trigger's default policy (S15)
// ---------------------------------------------------------------------------

/// S15 rule: `PromotePolicy::default()` is the bounded post-sync policy — one
/// compact wildcard search pull with the documented page size and NO detail
/// GET (`promote_full_text == false`, D24-H3 refs-only) — and one run writes
/// the episode ref while a second run stays idempotent on the table's own
/// identity (sync id + scope).
#[test]
fn default_policy_promotes_once_and_repromotes_idempotently() {
    let mock = start_mock(vec![
        (200, SINGLE_SEARCH_BODY.to_string()),
        (200, SINGLE_SEARCH_BODY.to_string()),
    ]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");

    let mut policy = PromotePolicy::default();
    assert!(!policy.promote_full_text, "refs only (D24-H3)");
    assert_eq!(policy.filter.query, "*", "the bounded default pull returns the project's memories");
    assert_eq!(policy.filter.limit, DEFAULT_SEARCH_LIMIT);
    assert_eq!(policy.filter.project, None, "the trigger narrows the project itself");
    policy.filter.project = Some(scope.project().to_string());

    let first = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("first promotion");
    assert_eq!(first.candidates, 1);
    assert_eq!(first.promoted.len(), 1);
    let rows = read_episode_refs(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, first.promoted[0]);
    assert_eq!(rows[0].sync_id, "obs-4");
    assert_eq!(rows[0].project, "mnemora-quipu");
    assert_eq!(rows[0].what.as_deref(), Some("SQLite WAL decided"));
    assert_eq!(count(&store, "mq_facts"), 0, "the reader writes no facts (D24-H3)");

    let second = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("re-promotion");
    assert_eq!(second.promoted, first.promoted, "same ref row id");
    assert_eq!(count(&store, "mq_episode_refs"), 1, "identity sync_id+scope keeps one row");
    assert_eq!(mock.captured().len(), 2, "one search per run, never a detail GET");
}

// ---------------------------------------------------------------------------
// 7. Non-2xx status
// ---------------------------------------------------------------------------

/// Graceful-degrade rule: a non-2xx search response surfaces `Http { status }`
/// and leaves the store untouched.
#[test]
fn non_success_status_surfaces_http_status_and_writes_nothing() {
    let mock = start_mock(vec![(500, "boom".to_string())]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");
    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };

    let error = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect_err("HTTP 500 must surface");
    match error {
        EngramReaderError::Http { status } => assert_eq!(status, 500),
        other => panic!("expected Http {{ status: 500 }}, got {other:?}"),
    }
    assert_eq!(count(&store, "mq_episode_refs"), 0);
}

// ---------------------------------------------------------------------------
// 8. Schema mismatch
// ---------------------------------------------------------------------------

/// Graceful-degrade rule: a body that is not the documented shape yields
/// `Schema` with a bounded (≤1 KiB) excerpt and zero writes, never a guess.
#[test]
fn schema_mismatch_carries_bounded_excerpt_and_writes_nothing() {
    let garbage = format!("{}{}", "<html>not json: ".repeat(100), "</html>");
    assert!(garbage.len() > 1024, "fixture must exceed the excerpt bound");
    let mock = start_mock(vec![(200, garbage)]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");
    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };

    let error = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect_err("garbage JSON must surface");
    match error {
        EngramReaderError::Schema { excerpt } => {
            assert!(excerpt.len() <= 1024, "excerpt {} bytes", excerpt.len());
            assert!(excerpt.starts_with("<html>not json:"), "{excerpt}");
        }
        other => panic!("expected Schema, got {other:?}"),
    }
    assert_eq!(count(&store, "mq_episode_refs"), 0);
    assert_eq!(count(&store, "mq_review_candidates"), 0);
}

// ---------------------------------------------------------------------------
// 9. Offline sweep
// ---------------------------------------------------------------------------

/// D25 graceful-degrade rule: a refused connection is `Offline`, and the
/// evidence-orphan sweep then skips the run — no fact is marked and no
/// obsolescence is invented (no fabricated content, no false expiry).
#[test]
fn offline_sweep_skips_run_without_inventing_obsolescence() {
    let (_dir, store) = open_store();
    let scope = acme();
    let (fact_id, _ref_id) = seed_orphan_fixture(&store, &scope, 900, "sync-900");
    let cfg = config(closed_port());

    let error = search_candidates(&cfg, &SearchFilter::new("anything"))
        .expect_err("refused connection must surface");
    assert!(matches!(error, EngramReaderError::Offline { .. }), "{error:?}");

    let report = sweep_orphans(&store, &cfg, &scope).expect("sweep degrades, never fails");
    assert!(report.skipped_offline_or_schema > 0, "{report:?}");
    assert_eq!(report.orphaned, 0);
    assert_eq!(fact_freshness(&store, fact_id), "active", "no invented obsolescence");
    assert_eq!(count(&store, "mq_review_candidates"), 0, "no invented review work");
}

// ---------------------------------------------------------------------------
// 10. Evidence-orphan sweep: 404-only marking + batch cap
// ---------------------------------------------------------------------------

/// D25 rule: only a confirmed 404 marks a fact orphaned (derived
/// `fact_revalidation` candidate, reason `evidence_orphan`); a live
/// observation is untouched and no ref/fact/evidence row is deleted. The
/// second phase pins the D28 cheap batch cap: 60 cited refs → at most 50
/// observations re-checked in one run.
#[test]
fn sweep_marks_only_confirmed_404_orphans_and_respects_batch_cap() {
    // Phase A: one 404 (orphan) and one live observation.
    let mock = start_mock(vec![
        (404, String::new()),
        (200, DETAIL_BODY.to_string()),
    ]);
    let (_dir, store) = open_store();
    let scope = acme();
    let (orphan_fact, _) = seed_orphan_fixture(&store, &scope, 100, "sync-100");
    let (live_fact, _) = seed_orphan_fixture(&store, &scope, 200, "sync-200");

    let report = sweep_orphans(&store, &config(mock.port), &scope).expect("sweep");
    assert_eq!(
        report,
        OrphanReport { checked: 2, orphaned: 1, skipped_offline_or_schema: 0 }
    );
    assert_eq!(fact_freshness(&store, orphan_fact), "orphaned");
    assert_eq!(fact_freshness(&store, live_fact), "active", "live observation untouched");

    let (kind, provenance, reason, status) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT kind, provenance, reason, status FROM mq_review_candidates",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
        })
        .expect("read review candidate");
    assert_eq!(kind, "fact_revalidation");
    assert_eq!(provenance, "derived");
    assert_eq!(reason.as_deref(), Some("evidence_orphan"));
    assert_eq!(status, "pending");

    assert_eq!(count(&store, "mq_episode_refs"), 2, "history-first: no ref deleted");
    assert_eq!(count(&store, "mq_facts"), 2, "no fact deleted");
    assert_eq!(count(&store, "mq_fact_evidence"), 2, "no evidence deleted");

    // Phase B: 60 cited refs → the batch is capped at 50 probes.
    let mock_capped = start_mock(
        (0..50)
            .map(|_| (200u16, DETAIL_BODY.to_string()))
            .collect::<Vec<_>>(),
    );
    let (_dir_b, store_b) = open_store();
    let scope_b = beta();
    store_b
        .write(|tx| {
            for index in 0..60 {
                seed_fact_with_evidence(tx, &scope_b, 1_000 + index, &format!("sync-{index}"))?;
            }
            Ok(())
        })
        .expect("seed 60 cited refs");

    let capped = sweep_orphans(&store_b, &config(mock_capped.port), &scope_b).expect("capped sweep");
    assert_eq!(capped.checked, 50, "D28 cheap: at most 50 observations per run");
    assert_eq!(capped.orphaned, 0);
    assert_eq!(capped.skipped_offline_or_schema, 0);
    assert_eq!(count(&store_b, "mq_episode_refs"), 60);
}

// ---------------------------------------------------------------------------
// 11. Reader cursor state
// ---------------------------------------------------------------------------

/// Migration-007 rule: one cursor row per (scope, reader stream); repeated
/// updates replace `last_cursor`/`last_run_at`/`notes` in place, and the same
/// stream name is independent across scopes.
#[test]
fn reader_state_upserts_cursor_per_scope_and_key() {
    let (_dir, store) = open_store();
    let scope = acme();

    store
        .write(|tx| {
            update_reader_state(
                tx,
                &scope,
                &ReaderCursor {
                    key: "engram-search",
                    last_cursor: Some("obs-4"),
                    last_run_at: Some("2026-12-01T12:00:00.000Z"),
                    notes: Some("first pull"),
                },
            )?;
            update_reader_state(
                tx,
                &scope,
                &ReaderCursor {
                    key: "engram-search",
                    last_cursor: Some("obs-9"),
                    last_run_at: Some("2026-12-01T13:00:00.000Z"),
                    notes: Some("second pull"),
                },
            )?;
            update_reader_state(
                tx,
                &scope,
                &ReaderCursor {
                    key: "engram-sweep",
                    last_cursor: None,
                    last_run_at: Some("2026-12-01T13:05:00.000Z"),
                    notes: None,
                },
            )?;
            update_reader_state(
                tx,
                &beta(),
                &ReaderCursor {
                    key: "engram-search",
                    last_cursor: Some("obs-b1"),
                    last_run_at: Some("2026-12-01T14:00:00.000Z"),
                    notes: None,
                },
            )?;
            Ok(())
        })
        .expect("upsert reader cursors");

    let (rows, cursor, run_at, notes) = store
        .with_connection(|conn| {
            let rows: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_reader_state", [], |r| r.get(0))?;
            let row = conn.query_row(
                "SELECT last_cursor, last_run_at, notes FROM mq_reader_state
                 WHERE scope_id = ?1 AND \"key\" = 'engram-search'",
                params![scope.to_string()],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )?;
            Ok((rows, row.0, row.1, row.2))
        })
        .expect("read reader state");

    assert_eq!(rows, 3, "two streams for acme + one stream for beta");
    assert_eq!(cursor.as_deref(), Some("obs-9"), "last write wins per (scope, key)");
    assert_eq!(run_at.as_deref(), Some("2026-12-01T13:00:00.000Z"));
    assert_eq!(notes.as_deref(), Some("second pull"));
}

// ---------------------------------------------------------------------------
// 12. U4: promoted refs become reviewable fact material (D25 chain)
// ---------------------------------------------------------------------------

/// One stored review-queue row as the tests read it back.
#[derive(Debug)]
struct CandidateRow {
    kind: String,
    status: String,
    provenance: String,
    reason: Option<String>,
    proposed_a: Option<String>,
    payload: ureq::serde_json::Value,
}

fn read_candidates(store: &Store) -> Vec<CandidateRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT kind, status, provenance, reason, proposed_a, payload_json
                 FROM mq_review_candidates ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                let payload_json: String = row.get(5)?;
                Ok(CandidateRow {
                    kind: row.get(0)?,
                    status: row.get(1)?,
                    provenance: row.get(2)?,
                    reason: row.get(3)?,
                    proposed_a: row.get(4)?,
                    payload: ureq::serde_json::from_str(&payload_json)
                        .expect("candidate payload is JSON"),
                })
            })?;
            rows.collect()
        })
        .expect("read review candidates")
}

/// U4 rule: promoting a live observation queues exactly ONE derived
/// `fact_revalidation` candidate that names the episode ref and carries the
/// compact preview as suggested fact text — and writes NO fact (D8/D25:
/// candidates only). A second sync of the same ref stays at one candidate
/// (identity: scope + kind + sync id), and a superseded observation keeps its
/// ref without becoming promotion material.
#[test]
fn promotion_queues_one_fact_candidate_per_ref_idempotently() {
    let mock = start_mock(vec![
        (200, SINGLE_SEARCH_BODY.to_string()),
        (200, SINGLE_SEARCH_BODY.to_string()),
        (200, SUPERSEDED_SEARCH_BODY.to_string()),
    ]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");
    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };

    let first = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("first promotion");
    let ref_id = first.promoted[0];

    let candidates = read_candidates(&store);
    assert_eq!(candidates.len(), 1, "one candidate per promoted ref");
    let candidate = &candidates[0];
    assert_eq!(candidate.kind, "fact_revalidation", "canonical migration-003 kind");
    assert_eq!(candidate.provenance, "derived", "the preview is a proposal, not a verdict");
    assert_eq!(candidate.status, "pending");
    assert_eq!(candidate.reason.as_deref(), Some("episode_promotion"));
    assert_eq!(candidate.proposed_a.as_deref(), Some("obs-4"), "ref identity is the sync id");
    assert_eq!(candidate.payload["episode_ref_id"].as_i64(), Some(ref_id));
    assert_eq!(candidate.payload["engram_sync_id"].as_str(), Some("obs-4"));
    assert_eq!(candidate.payload["engram_observation_id"].as_i64(), Some(4));
    assert_eq!(
        candidate.payload["suggested_fact_text"].as_str(),
        Some("WAL mode chosen for the store"),
        "the suggested fact text is the compact preview"
    );
    assert!(
        candidate.payload.get("fact_id").is_none(),
        "no fact is named, so deciding the candidate writes no fact: {candidate:?}"
    );
    assert_eq!(count(&store, "mq_facts"), 0, "candidates only, never auto facts (D8/D25)");

    // Second run over the same observation: same ref, still one candidate.
    promote_candidate(&store, &config(mock.port), &scope, &policy).expect("re-promotion");
    assert_eq!(count(&store, "mq_episode_refs"), 1, "identity sync id + scope");
    assert_eq!(count(&store, "mq_review_candidates"), 1, "idempotent on the same sync id");

    // A superseded observation is still an episode ref, but no fact material.
    let superseded = promote_candidate(&store, &config(mock.port), &scope, &policy)
        .expect("superseded promotion");
    assert_eq!(superseded.promoted.len(), 1, "the ref is kept (history-first)");
    assert_eq!(count(&store, "mq_episode_refs"), 2);
    assert_eq!(
        count(&store, "mq_review_candidates"),
        1,
        "a superseded observation is not proposed as fact material"
    );
}

/// U4 rule (sweep classification): a ref is (a) cited by a live fact → ok,
/// (b) in review through a non-superseded candidate → not an orphan, or
/// (c) neither → `evidence_orphan`, the only class the orphan warning counts.
/// A dismissed candidate is a withdrawn proposal, so its ref falls back to (c)
/// (no fact was written, and the classification never pretends otherwise).
#[test]
fn sweep_classification_separates_cited_in_review_and_evidence_orphans() {
    let mock = start_mock(vec![(200, SINGLE_SEARCH_BODY.to_string())]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");
    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };

    // (a) a fact cites the ref.
    seed_orphan_fixture(&store, &scope, 100, "sync-100");
    // (b) the promotion queued its pending candidate.
    promote_candidate(&store, &config(mock.port), &scope, &policy).expect("promotion");
    // (c) a bare ref nobody cites and nothing proposes.
    let bare_ref = store
        .write(|tx| {
            upsert_episode_ref(
                tx,
                &scope,
                &EpisodeRef {
                    engram_observation_id: 55,
                    engram_sync_id: "obs-55",
                    engram_project: "mnemora-quipu",
                    captured_at: None,
                    what: Some("bare ref"),
                    why: None,
                    where_text: None,
                },
            )
        })
        .expect("bare ref");
    assert!(bare_ref > 0);
    // (c) again: a proposal the reviewer dismissed names no surviving review.
    let dismissed_candidate = store
        .write(|tx| {
            upsert_episode_ref(
                tx,
                &scope,
                &EpisodeRef {
                    engram_observation_id: 77,
                    engram_sync_id: "obs-77",
                    engram_project: "mnemora-quipu",
                    captured_at: None,
                    what: Some("dismissed ref"),
                    why: None,
                    where_text: None,
                },
            )?;
            let candidate = propose_review_candidate(
                tx,
                &scope,
                &NewCandidate {
                    kind: CandidateKind::FactRevalidation,
                    provenance: CandidateProvenance::Derived,
                    payload_json: "{\"reason\":\"episode_promotion\"}",
                    proposed_a: Some("obs-77"),
                    proposed_b: None,
                    reason: Some("episode_promotion"),
                },
            )?;
            decide_candidate(tx, candidate.id, Decision::Dismiss, "reviewer")
        })
        .expect("dismissed proposal");
    assert_eq!(dismissed_candidate.status, "dismissed");

    let classes = store
        .with_connection(|conn| classify_orphan_refs(conn, &scope))
        .expect("classify episode refs");
    assert_eq!(
        classes,
        OrphanRefClasses { cited: 1, in_review: 1, evidence_orphan: 2 },
        "(a) cited ok, (b) in review is not an orphan, (c) neither is"
    );
    assert_eq!(
        classes.cited + classes.in_review + classes.evidence_orphan,
        count(&store, "mq_episode_refs") as usize,
        "the three classes cover every ref of the scope"
    );
    assert_eq!(count(&store, "mq_facts"), 1, "the classification writes nothing");
}

/// The reader never persists the bearer token: it is config-only state, so a
/// promotion leaves no trace of it anywhere in the store.
#[test]
fn bearer_token_is_never_persisted() {
    let mock = start_mock(vec![(200, SINGLE_SEARCH_BODY.to_string())]);
    let (_dir, store) = open_store();
    let scope = acme();
    bind_active(&store, &scope, "mnemora-quipu");
    let cfg = config(mock.port).with_bearer("super-secret-bearer");

    let policy = PromotePolicy {
        filter: project_filter("sqlite"),
        promote_full_text: false,
    };
    promote_candidate(&store, &cfg, &scope, &policy).expect("promotion with bearer");

    let hits: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_episode_refs
                 WHERE what LIKE '%super-secret-bearer%'
                    OR why LIKE '%super-secret-bearer%'
                    OR \"where\" LIKE '%super-secret-bearer%'",
                [],
                |row| row.get(0),
            )
        })
        .expect("scan refs for leaked bearer");
    assert_eq!(hits, 0);
    assert_eq!(mock.captured()[0].authorization.as_deref(), Some("Bearer super-secret-bearer"));
}
