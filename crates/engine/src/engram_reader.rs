//! F4 Engram reader — read-only HTTP bridge and episode-ref ingestion
//! (task T8 [S6→D15]; contracts `docs/plan.md` §2 D15/D24-H2/H3/D25/D28 and
//! `odd/tasks/plan-v1.md` T8).
//!
//! Installed truth (PA9 probe, Engram 3.7.2): search is available over HTTP
//! as `GET {base}/search` with compact previews (`response_format=compact`),
//! while full observation detail is HTTP-only (`GET {base}/observations/{id}`).
//! The reader therefore uses a two-stage flow (D28-P1/P2):
//!
//! 1. [`search_candidates`] pulls bounded previews (no full text);
//! 2. [`promote_candidate`] upserts one `mq_episode_refs` row per hit with the
//!    preview as curated What metadata, and only calls [`get_observation`]
//!    when the caller opts into `promote_full_text`. Even then the full text
//!    stays in Engram — Mnemora stores metadata, not observation bodies
//!    (D28-P2: no context dumping, no invented content).
//!
//! Invariants
//! - **Read-only reader**: only HTTP GETs are issued; nothing is POSTed or
//!   PATCHed to Engram, and the reader never writes facts (D24-H3).
//! - **D15 fail-closed**: a promotion is refused with
//!   [`EngramReaderError::BindMismatch`] unless every candidate's Engram
//!   project is *actively* bound to the caller's [`ScopeId`] in
//!   `mq_scope_bindings`. A superseded binding never authorizes an insert.
//! - **D25 evidence_orphan**: [`sweep_orphans`] re-checks only observations
//!   that stored facts cite, treats a 404 as a confirmed orphan (fact
//!   `derived_freshness = 'orphaned'` + a derived `fact_revalidation` review
//!   candidate), and skips the whole run on transport trouble — a network
//!   failure never invents obsolescence. Nothing is deleted (history-first).
//! - **U4 promotion candidates (D25 chain)**: promoting a ref of a *live*
//!   observation also queues ONE derived `fact_revalidation` candidate whose
//!   payload names the ref and Engram's bounded compact preview as the
//!   suggested fact text, so the curated review queue SHOWS the promoted
//!   episode as material to promote into a fact or dismiss — instead of
//!   leaving it a silent orphan. Identity is `(scope, kind, sync id)` and the
//!   payload carries no `fact_id`, so a second sync adds nothing and a
//!   decision writes no fact: candidates only (D8/D24-H3/D25).
//! - **U4 sweep classification**: [`classify_orphan_refs`] splits a scope's
//!   refs into three exclusive classes — (a) cited by a live fact (ok), (b) in
//!   review through a non-superseded candidate, (c) neither, the
//!   `evidence_orphan` class. The orphan warning counts only class (c): a ref
//!   waiting on a review decision is not a system orphan, and the sweep never
//!   loosens the check by writing citations it does not have.
//! - **No network inside a transaction**: every remote call happens before
//!   the writer transaction (D27-PA3), so a slow daemon never holds the
//!   single writer lock.
//! - The bearer token is caller/env supplied and lives in memory only; it is
//!   never persisted (docs/plan.md §3).
//!
//! Scratch state lives outside the store; the reader is stateless except for
//! the incremental cursor in `mq_reader_state` (migration 007).

use std::time::Duration;

use rusqlite::{Connection, params};
use ureq::serde_json::{Value, json};

use crate::scope::ScopeId;
use crate::store::Store;
use crate::store::StoreError;
use crate::store::freshness::{
    CandidateKind, CandidateProvenance, EpisodeRef, NewCandidate, propose_review_candidate,
    upsert_episode_ref,
};use crate::store::scope_bindings::{ensure_scope, find_binding};

/// Default Engram daemon address (installed Engram 3.7.2 local HTTP port).
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:7437";
/// Environment override of the Engram base URL (`ENGRAM_URL`, e.g.
/// `http://127.0.0.1:7438`). Test harnesses and operators point the reader at
/// another Engram without a rebuild.
pub const ENGRAM_URL_ENV: &str = "ENGRAM_URL";
/// Environment override of the Engram port (`ENGRAM_PORT`, loopback host).
pub const ENGRAM_PORT_ENV: &str = "ENGRAM_PORT";
/// Per-request overall timeout (connect+read) in seconds: degrade, never hang.
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;
/// Default page size of one search pull (candidates per run).
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
/// D28 cheap sweep: at most this many distinct observations re-checked per run.
pub const SWEEP_BATCH_MAX: usize = 50;
/// Upper bound of the raw-body excerpt attached to [`EngramReaderError::Schema`].
pub const MAX_SCHEMA_EXCERPT_BYTES: usize = 1024;

/// `scope_kind` of Engram bindings (migration 002 frozen vocabulary).
const ENGRAM_SCOPE_KIND: &str = "engram";
/// D25 reason carried by evidence-orphan revalidation candidates.
const ORPHAN_REASON: &str = "evidence_orphan";
/// U4 reason carried by the candidates that make a promoted episode ref
/// reviewable fact material.
const PROMOTION_REASON: &str = "episode_promotion";
/// Candidate statuses that keep a ref "in review" (U4 class (b)): a proposal
/// waiting for a decision, and one a reviewer sanctioned. A rejected or
/// dismissed candidate is the reviewer withdrawing the proposal, so its ref
/// falls back to class (c) — honest, because no fact was written either way.
const IN_REVIEW_CANDIDATE_STATUSES: &str = "'pending','approved'";

/// Caller/env supplied reader configuration. The bearer is never persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReaderConfig {
    /// Engram HTTP base URL (tests inject the local mock).
    pub base_url: String,
    /// Optional bearer token; kept in memory only — never written to the DB.
    pub bearer: Option<String>,
    /// Overall per-request timeout in seconds.
    pub timeout_secs: u64,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            base_url: base_url_from_env(),
            bearer: None,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }
}

/// Resolve the configured base URL: `ENGRAM_URL` wins, then `ENGRAM_PORT`,
/// then the installed default. A malformed override is ignored (the reader
/// degrades to the documented peer rather than inventing one).
fn base_url_from_env() -> String {
    let url = std::env::var(ENGRAM_URL_ENV)
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty());
    if let Some(url) = url {
        return url;
    }
    let port = std::env::var(ENGRAM_PORT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok());
    match port {
        Some(port) => format!("http://127.0.0.1:{port}"),
        None => DEFAULT_BASE_URL.to_string(),
    }
}

impl ReaderConfig {
    /// Config against the default local Engram daemon, no bearer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Point the reader at an explicit base URL (tests: local mock).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Inject a bearer token (memory only, never persisted).
    pub fn with_bearer(mut self, bearer: impl Into<String>) -> Self {
        self.bearer = Some(bearer.into());
        self
    }

    /// Override the per-request timeout.
    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs;
        self
    }
}

/// Engram match mode for multi-term queries (`match_mode` search filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchMode {
    /// Any term matches (high-recall discovery).
    Any,
    /// All terms must match (the installed Engram default, mirrored here).
    All,
}

impl MatchMode {
    /// Wire literal of the mode.
    pub fn as_str(self) -> &'static str {
        match self {
            MatchMode::Any => "any",
            MatchMode::All => "all",
        }
    }
}

/// One search pull: query text plus the optional Engram filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchFilter {
    /// Query text (`q` parameter).
    pub query: String,
    /// Restrict to one Engram project, when set.
    pub project: Option<String>,
    /// Page size (default [`DEFAULT_SEARCH_LIMIT`]).
    pub limit: usize,
    /// Term combination mode (default [`MatchMode::All`]: the installed
    /// Engram default for `mem_search`, mirrored so the reader never silently
    /// broadens a caller's query).
    pub match_mode: MatchMode,
}

impl SearchFilter {
    /// Filter with the documented defaults.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            project: None,
            limit: DEFAULT_SEARCH_LIMIT,
            match_mode: MatchMode::All,
        }
    }
}

/// Compact search hit (preview only, D28-P1). Field-name tolerance: Engram
/// documents `id`/`type`, older payloads use `observation_id`/
/// `observation_type`; the parser accepts either spelling and always stores
/// the canonical fields below.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngramSearchHit {
    /// Engram observation id (API lookup key).
    pub observation_id: i64,
    /// Stable Engram transport id (episode-ref identity with the scope).
    pub sync_id: String,
    /// Observation title (curated What on promotion).
    pub title: String,
    /// Observation type (`decision`, `bugfix`, ...).
    pub observation_type: String,
    /// Engram state (e.g. `active`).
    pub state: String,
    /// Engram scope (`project`, ...).
    pub scope: String,
    /// Engram project the observation belongs to, when reported.
    pub project: Option<String>,
    /// Pinned flag.
    pub pinned: bool,
    /// Bounded preview text.
    pub preview: String,
    /// Whether the preview was truncated by Engram.
    pub truncated: bool,
}

/// Full observation detail (`GET /observations/{id}`); only fetched when the
/// caller sets [`PromotePolicy::promote_full_text`]. Its `content` is never
/// persisted (D28-P2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngramObservation {
    pub observation_id: i64,
    pub sync_id: String,
    pub title: String,
    /// Full body held by Engram; metadata-only storage on the Mnemora side.
    pub content: String,
    pub observation_type: String,
    /// RFC3339 UTC capture timestamp reported by Engram.
    pub created_at: String,
}

/// Promotion policy: the search pull plus the explicit full-text opt-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotePolicy {
    /// Search filter used for the candidate stage.
    pub filter: SearchFilter,
    /// When true, one detail GET per candidate enriches `captured_at`
    /// (the body itself is NOT stored — D28-P2). Default false.
    pub promote_full_text: bool,
}

impl Default for PromotePolicy {
    /// The bounded policy the post-sync trigger runs (S15): one compact
    /// wildcard search pull with the reader's documented page size, and no
    /// detail GET (D24-H3: refs only, the observation body stays in Engram).
    /// `q=*` is Engram's wildcard, so the pull returns the project's memories
    /// instead of a keyword slice; the caller narrows the project.
    fn default() -> Self {
        Self {
            filter: SearchFilter::new("*"),
            promote_full_text: false,
        }
    }
}

/// Outcome of one promotion run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromoteReport {
    /// Search hits considered.
    pub candidates: usize,
    /// `mq_episode_refs` row ids upserted (identity: sync id + scope).
    pub promoted: Vec<i64>,
}

/// Outcome of one evidence-orphan sweep. `checked` counts probes actually
/// attempted (bounded by [`SWEEP_BATCH_MAX`]); `orphaned` counts distinct
/// observations confirmed 404; `skipped_offline_or_schema` counts probes that
/// could not be decided (transport trouble, non-404 HTTP errors, schema
/// mismatch). On transport trouble the run is skipped: nothing is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OrphanReport {
    pub checked: usize,
    pub orphaned: usize,
    pub skipped_offline_or_schema: usize,
}

/// U4 sweep classification of one scope's episode refs. The three classes are
/// exclusive and cover every ref of the scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OrphanRefClasses {
    /// Class (a): a live fact of this scope cites the ref — ok.
    pub cited: usize,
    /// Class (b): a non-superseded review candidate we queued for the ref is
    /// still open, so the ref is in review, not a system orphan.
    pub in_review: usize,
    /// Class (c): neither — the `evidence_orphan` the sweep warns about.
    pub evidence_orphan: usize,
}

/// Classify every episode ref of `scope` into [`OrphanRefClasses`] (U4): a ref
/// either a stored fact cites (class (a)), or a candidate the promotion queued
/// keeps in review (class (b)), or neither — the `evidence_orphan` class (c)
/// the orphan warning counts. Every ref lands in exactly one class, and nothing
/// is written: this is a read, so the warn can never become a mutation.
pub fn classify_orphan_refs(
    conn: &Connection,
    scope: &ScopeId,
) -> rusqlite::Result<OrphanRefClasses> {
    let canonical = scope.to_string();
    // One row per ref of the scope, with the two predicates the classes need.
    // The citation join is the orphan check's own (`mq_fact_evidence` is the
    // citation); the review join reads the `proposed_a` ref identity the
    // promotion candidates carry, so both class (b) and the promotion's
    // idempotency key read one column.
    let sql = format!(
        "SELECT COALESCE(SUM(cited), 0),
                COALESCE(SUM(in_review), 0),
                COALESCE(SUM(1 - cited - in_review), 0)
         FROM (
             SELECT
                 EXISTS(SELECT 1
                        FROM mq_fact_evidence e
                        JOIN mq_facts f ON f.id = e.fact_id
                        JOIN mq_scopes s ON s.id = f.scope_id
                        WHERE e.episode_ref_id = CAST(r.id AS TEXT)
                          AND s.scope_id = ?1) AS cited,
                 EXISTS(SELECT 1
                        FROM mq_review_candidates c
                        WHERE c.scope_id = ?1
                          AND c.kind = ?2
                          AND c.proposed_a = r.engram_sync_id
                          AND c.status IN ({IN_REVIEW_CANDIDATE_STATUSES})) AS in_review
             FROM mq_episode_refs r
             WHERE r.scope_id = ?1
         )"
    );
    conn.query_row(
        &sql,
        params![canonical, CandidateKind::FactRevalidation.as_str()],
        |row| {
            Ok(OrphanRefClasses {
                cited: row.get::<_, i64>(0)? as usize,
                in_review: row.get::<_, i64>(1)? as usize,
                evidence_orphan: row.get::<_, i64>(2)? as usize,
            })
        },
    )
}

/// Incremental cursor update for one reader stream (migration 007).
#[derive(Debug, Clone)]
pub struct ReaderCursor<'a> {
    /// Reader/stream name, unique per scope.
    pub key: &'a str,
    /// Opaque last-successful cursor value.
    pub last_cursor: Option<&'a str>,
    /// RFC3339 UTC instant of the pull.
    pub last_run_at: Option<&'a str>,
    /// Free-form bookkeeping note.
    pub notes: Option<&'a str>,
}

/// Gracefully degrading reader errors (no invented content, no partial rows).
#[derive(Debug, thiserror::Error)]
pub enum EngramReaderError {
    /// Transport failure (connection refused, TLS, read): caller continues
    /// WITHOUT ingesting (D3 graceful degrade).
    #[error("engram offline / transport failure: {cause}")]
    Offline { cause: String },
    /// Non-2xx HTTP status.
    #[error("engram HTTP failure: status {status}")]
    Http { status: u16 },
    /// Response body did not match the documented shape; carries at most
    /// [`MAX_SCHEMA_EXCERPT_BYTES`] bytes of the raw body (UTF-8 safe).
    #[error("engram response schema mismatch: {excerpt}")]
    Schema { excerpt: String },
    /// D15 fail-closed: the candidate project has no active binding for this
    /// scope. `candidates` lists the refused hit sync ids.
    #[error("engram project {project:?} is not actively bound to this scope (candidates: {candidates:?})")]
    BindMismatch {
        project: String,
        candidates: Vec<String>,
    },
    /// Store failure while reading bindings or writing refs/findings.
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

/// Pull compact search previews (`GET {base}/search?...&response_format=compact`).
pub fn search_candidates(
    cfg: &ReaderConfig,
    filter: &SearchFilter,
) -> Result<Vec<EngramSearchHit>, EngramReaderError> {
    let url = format!("{}/search", cfg.base_url.trim_end_matches('/'));
    let request = agent(cfg).get(&url).query("q", &filter.query);
    let request = match &filter.project {
        Some(project) => request.query("project", project),
        None => request,
    };
    let request = request
        .query("limit", &filter.limit.to_string())
        .query("match_mode", filter.match_mode.as_str())
        .query("response_format", "compact");
    let body = dispatch(cfg, request)?;
    parse_search_hits(&body)
}

/// Fetch one full observation (`GET {base}/observations/{id}`). Only called
/// for candidates the caller explicitly promotes with full text (D28-P1).
pub fn get_observation(
    cfg: &ReaderConfig,
    observation_id: i64,
) -> Result<EngramObservation, EngramReaderError> {
    let url = format!(
        "{}/observations/{observation_id}",
        cfg.base_url.trim_end_matches('/')
    );
    let body = dispatch(cfg, agent(cfg).get(&url))?;
    parse_observation(&body)
}

/// Two-stage promotion: search previews, validate the D15 binding per
/// candidate project, then upsert one episode ref per hit — plus, for every
/// ref of a live (non-`superseded`) observation, one idempotent derived
/// `fact_revalidation` candidate carrying the compact preview as suggested
/// fact text (U4). The reader never writes facts and never mutates Engram
/// (D24-H3).
pub fn promote_candidate(
    store: &Store,
    cfg: &ReaderConfig,
    scope: &ScopeId,
    policy: &PromotePolicy,
) -> Result<PromoteReport, EngramReaderError> {
    let hits = search_candidates(cfg, &policy.filter)?;

    // D15 fail-closed: validate every candidate project BEFORE any write. The
    // project is the hit's own Engram project, falling back to the filter.
    let canonical_scope = scope.to_string();
    let resolved: Vec<Option<&str>> = hits
        .iter()
        .map(|hit| hit.project.as_deref().or(policy.filter.project.as_deref()))
        .collect();
    for (hit, project) in hits.iter().zip(resolved.iter()) {
        let project = project.ok_or_else(|| EngramReaderError::BindMismatch {
            project: String::new(),
            candidates: vec![hit.sync_id.clone()],
        })?;
        let bound = store.read(|conn| find_binding(conn, ENGRAM_SCOPE_KIND, project))?;
        if bound.as_deref() != Some(canonical_scope.as_str()) {
            let candidates = hits
                .iter()
                .zip(resolved.iter())
                .filter(|(_hit, candidate)| candidate.as_deref() == Some(project))
                .map(|(hit, _)| hit.sync_id.clone())
                .collect();
            return Err(EngramReaderError::BindMismatch {
                project: project.to_string(),
                candidates,
            });
        }
    }

    // D28-P1/P2: the detail GET is opt-in and runs before the write
    // transaction (D27-PA3), so a slow daemon never holds the writer lock.
    let details: Vec<Option<EngramObservation>> = if policy.promote_full_text {
        hits.iter()
            .map(|hit| get_observation(cfg, hit.observation_id).map(Some))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![None; hits.len()]
    };

    // Candidate `captured_at` fallback: the moment of this pull (the
    // `last_run_at` the caller would persist), in the store's timestamp shape.
    let run_at: String = store.read(|conn| {
        conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [],
            |row| row.get(0),
        )
    })?;

    let promoted = store.write(|tx| {
        let mut ids = Vec::with_capacity(hits.len());
        for ((hit, project), detail) in hits.iter().zip(resolved.iter()).zip(details.iter()) {
            // Every project was validated above; this guard keeps the write
            // closure honest without re-reading bindings in the transaction.
            let Some(project) = project else {
                return Err(rusqlite::Error::InvalidQuery);
            };
            let captured_at = match detail {
                Some(detail) => detail.created_at.as_str(),
                None => run_at.as_str(),
            };
            let ref_id = upsert_episode_ref(
                tx,
                scope,
                &EpisodeRef {
                    engram_observation_id: hit.observation_id,
                    engram_sync_id: &hit.sync_id,
                    engram_project: project,
                    captured_at: Some(captured_at),
                    what: Some(&hit.title),
                    why: None,
                    where_text: None,
                },
            )?;
            // U4 (D25 evidence chain): the ref of a LIVE observation is
            // reviewable fact material, so the review queue shows it instead of
            // leaving it a silent orphan. A candidate is a proposal, never a
            // fact (D8/D24-H3/D25).
            if promotable_observation(&hit.state) {
                propose_promotion_candidate(tx, scope, ref_id, hit)?;
            }
            ids.push(ref_id);
        }
        Ok(ids)
    })?;

    Ok(PromoteReport {
        candidates: hits.len(),
        promoted,
    })
}

/// U4 scope rule: promotion material is a live observation. Engram's
/// `superseded` state means the observation was replaced, so it keeps its
/// episode ref (history-first) and is never proposed as fact material.
fn promotable_observation(state: &str) -> bool {
    !state.trim().eq_ignore_ascii_case("superseded")
}

/// Queue the one promotion candidate of an episode ref (U4). Identity is
/// `(scope, kind, proposed_a = sync id)`: a second sync of the same
/// observation, or a ref already decided once, never adds a second row — a
/// reviewer's decision stands instead of being re-proposed on every sync.
///
/// The payload names the ref and carries Engram's bounded compact preview as
/// the suggested fact text (D28-P1/P5: Engram's own words, nothing invented);
/// it deliberately carries NO `fact_id`, so a decision on this candidate writes
/// no fact at all — promotion stays a proposal the human curates
/// (`quipu_capture`), which is the D8/D24-H3/D25 boundary.
fn propose_promotion_candidate(
    conn: &Connection,
    scope: &ScopeId,
    episode_ref_id: i64,
    hit: &EngramSearchHit,
) -> rusqlite::Result<()> {
    let already_queued: bool = conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM mq_review_candidates
             WHERE scope_id = ?1 AND kind = ?2 AND proposed_a = ?3
         )",
        params![
            scope.to_string(),
            CandidateKind::FactRevalidation.as_str(),
            hit.sync_id
        ],
        |row| row.get(0),
    )?;
    if already_queued {
        return Ok(());
    }
    // The title stands in when the preview is empty; an empty suggestion would
    // give the reviewer nothing to curate.
    let suggested = if hit.preview.trim().is_empty() {
        hit.title.as_str()
    } else {
        hit.preview.as_str()
    };
    let payload = json!({
        "reason": PROMOTION_REASON,
        "episode_ref_id": episode_ref_id,
        "engram_sync_id": hit.sync_id,
        "engram_observation_id": hit.observation_id,
        "title": hit.title,
        "suggested_fact_text": suggested,
    })
    .to_string();
    propose_review_candidate(
        conn,
        scope,
        &NewCandidate {
            kind: CandidateKind::FactRevalidation,
            provenance: CandidateProvenance::Derived,
            payload_json: &payload,
            proposed_a: Some(hit.sync_id.as_str()),
            proposed_b: None,
            reason: Some(PROMOTION_REASON),
        },
    )?;
    Ok(())
}

/// Upsert the incremental cursor row for `(scope, key)` (migration 007) and
/// return its row id. Dedupe of episode refs stays the table's UNIQUE
/// identity; the cursor is bookkeeping only.
pub fn update_reader_state(
    conn: &Connection,
    scope: &ScopeId,
    cursor: &ReaderCursor<'_>,
) -> rusqlite::Result<i64> {
    // Shared scope writer keeps the canonical-scope FK parent invariant.
    ensure_scope(conn, scope)?;
    let canonical = scope.to_string();
    conn.execute(
        "INSERT INTO mq_reader_state (scope_id, \"key\", last_cursor, last_run_at, notes)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(scope_id, \"key\") DO UPDATE SET
             last_cursor = excluded.last_cursor,
             last_run_at = excluded.last_run_at,
             notes       = excluded.notes",
        params![
            canonical,
            cursor.key,
            cursor.last_cursor,
            cursor.last_run_at,
            cursor.notes
        ],
    )?;
    conn.query_row(
        "SELECT id FROM mq_reader_state WHERE scope_id = ?1 AND \"key\" = ?2",
        params![canonical, cursor.key],
        |row| row.get(0),
    )
}

/// D25 `evidence_orphan` check: re-check the observations that stored facts
/// cite through `mq_fact_evidence.episode_ref_id`, mark confirmed 404s as
/// orphaned and queue one derived `fact_revalidation` candidate per fact.
/// Transport trouble skips the run; rows are never deleted (history-first).
pub fn sweep_orphans(
    store: &Store,
    cfg: &ReaderConfig,
    scope: &ScopeId,
) -> Result<OrphanReport, EngramReaderError> {
    let canonical = scope.to_string();

    // Citations only: an episode ref nobody cites needs no liveness check.
    // The TEXT evidence column stores the ref row id as decimal text (T3);
    // facts key the INTEGER scope row, so the scope join goes through
    // mq_scopes (episode refs key the canonical TEXT scope id).
    let observation_ids: Vec<i64> = store.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT r.engram_observation_id
             FROM mq_episode_refs r
             JOIN mq_fact_evidence e ON e.episode_ref_id = CAST(r.id AS TEXT)
             JOIN mq_facts f ON f.id = e.fact_id
             JOIN mq_scopes s ON s.id = f.scope_id
             WHERE r.scope_id = ?1 AND s.scope_id = ?1
             ORDER BY r.engram_observation_id
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![canonical, SWEEP_BATCH_MAX as i64], |row| row.get(0))?;
        rows.collect()
    })?;

    let mut checked = 0usize;
    let mut skipped = 0usize;
    let mut orphans = Vec::new();
    for observation_id in observation_ids {
        checked += 1;
        match get_observation(cfg, observation_id) {
            Ok(_) => {}
            // 404 is the only status that proves the observation is gone.
            Err(EngramReaderError::Http { status: 404 }) => orphans.push(observation_id),
            // Transport trouble proves nothing: skip the whole run, mark
            // nothing (D25: no invented obsolescence).
            Err(EngramReaderError::Offline { .. }) => {
                skipped += 1;
                return Ok(OrphanReport {
                    checked,
                    orphaned: 0,
                    skipped_offline_or_schema: skipped,
                });
            }
            // Other HTTP errors and schema mismatches are undecidable: skip
            // that observation, never mark it.
            Err(EngramReaderError::Http { .. }) | Err(EngramReaderError::Schema { .. }) => {
                skipped += 1;
            }
            Err(error) => return Err(error),
        }
    }

    if orphans.is_empty() {
        return Ok(OrphanReport {
            checked,
            orphaned: 0,
            skipped_offline_or_schema: skipped,
        });
    }

    store.write(|tx| {
        for observation_id in &orphans {
            let fact_ids: Vec<i64> = {
                let mut stmt = tx.prepare(
                    "SELECT DISTINCT f.id
                     FROM mq_facts f
                     JOIN mq_fact_evidence e ON e.fact_id = f.id
                     JOIN mq_episode_refs r ON r.id = CAST(e.episode_ref_id AS INTEGER)
                     JOIN mq_scopes s ON s.id = f.scope_id
                     WHERE r.scope_id = ?1
                       AND r.engram_observation_id = ?2
                       AND s.scope_id = ?1
                     ORDER BY f.id",
                )?;
                let rows = stmt.query_map(params![canonical, observation_id], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<Vec<i64>>>()?
            };
            for fact_id in fact_ids {
                // Idempotent: a fact already orphaned keeps its single
                // candidate; history is never re-written or deleted.
                let changed = tx.execute(
                    "UPDATE mq_facts
                     SET derived_freshness = 'orphaned',
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1
                       AND scope_id = (SELECT id FROM mq_scopes WHERE scope_id = ?2)
                       AND derived_freshness <> 'orphaned'",
                    params![fact_id, canonical],
                )?;
                if changed == 0 {
                    continue;
                }
                let payload = json!({
                    "reason": ORPHAN_REASON,
                    "observation_id": observation_id,
                    "fact_id": fact_id,
                })
                .to_string();
                let proposed_a = fact_id.to_string();
                let proposed_b = observation_id.to_string();
                propose_review_candidate(
                    tx,
                    scope,
                    &NewCandidate {
                        kind: CandidateKind::FactRevalidation,
                        provenance: CandidateProvenance::Derived,
                        payload_json: &payload,
                        proposed_a: Some(&proposed_a),
                        proposed_b: Some(&proposed_b),
                        reason: Some(ORPHAN_REASON),
                    },
                )?;
            }
        }
        Ok(())
    })?;

    Ok(OrphanReport {
        checked,
        orphaned: orphans.len(),
        skipped_offline_or_schema: skipped,
    })
}

/// One HTTP GET with the configured timeout and optional bearer, mapped onto
/// the graceful-degrade error contract. Only GETs are ever issued.
fn dispatch(cfg: &ReaderConfig, request: ureq::Request) -> Result<String, EngramReaderError> {
    let request = match &cfg.bearer {
        Some(token) => request.set("Authorization", &format!("Bearer {token}")),
        None => request,
    };
    match request.call() {
        Ok(response) => response
            .into_string()
            .map_err(|error| EngramReaderError::Offline {
                cause: format!("read body: {error}"),
            }),
        Err(ureq::Error::Status(status, _response)) => Err(EngramReaderError::Http { status }),
        Err(ureq::Error::Transport(transport)) => Err(EngramReaderError::Offline {
            cause: transport.to_string(),
        }),
    }
}

fn agent(cfg: &ReaderConfig) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(cfg.timeout_secs))
        .build()
}

fn parse_search_hits(body: &str) -> Result<Vec<EngramSearchHit>, EngramReaderError> {
    let root: Value = ureq::serde_json::from_str(body).map_err(|_| schema(body))?;
    let results = root
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| schema(body))?;
    let mut hits = Vec::with_capacity(results.len());
    for item in results {
        let observation_id =
            int_field(item, &["id", "observation_id"]).ok_or_else(|| schema(body))?;
        let sync_id = string_field(item, &["sync_id"]).ok_or_else(|| schema(body))?;
        hits.push(EngramSearchHit {
            observation_id,
            sync_id,
            title: string_field(item, &["title"]).unwrap_or_default(),
            observation_type: string_field(item, &["type", "observation_type"]).unwrap_or_default(),
            state: string_field(item, &["state"]).unwrap_or_default(),
            scope: string_field(item, &["scope"]).unwrap_or_default(),
            project: string_field(item, &["project"]),
            pinned: item.get("pinned").and_then(Value::as_bool).unwrap_or(false),
            preview: string_field(item, &["preview"]).unwrap_or_default(),
            truncated: item
                .get("truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    Ok(hits)
}

fn parse_observation(body: &str) -> Result<EngramObservation, EngramReaderError> {
    let root: Value = ureq::serde_json::from_str(body).map_err(|_| schema(body))?;
    let observation_id =
        int_field(&root, &["id", "observation_id"]).ok_or_else(|| schema(body))?;
    let sync_id = string_field(&root, &["sync_id"]).ok_or_else(|| schema(body))?;
    // The body is what makes the detail call meaningful; a payload without it
    // is a schema mismatch, never an empty observation.
    let content = string_field(&root, &["content"]).ok_or_else(|| schema(body))?;
    Ok(EngramObservation {
        observation_id,
        sync_id,
        title: string_field(&root, &["title"]).unwrap_or_default(),
        content,
        observation_type: string_field(&root, &["type", "observation_type"]).unwrap_or_default(),
        created_at: string_field(&root, &["created_at"]).unwrap_or_default(),
    })
}

/// First present string field among the tolerated spellings.
fn string_field(value: &Value, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| value.get(*name).and_then(Value::as_str).map(str::to_owned))
}

/// First present integer field among the tolerated spellings.
fn int_field(value: &Value, names: &[&str]) -> Option<i64> {
    names
        .iter()
        .find_map(|name| value.get(*name).and_then(Value::as_i64))
}

fn schema(body: &str) -> EngramReaderError {
    EngramReaderError::Schema {
        excerpt: bound_excerpt(body),
    }
}

/// Bound a raw body to [`MAX_SCHEMA_EXCERPT_BYTES`] without splitting a UTF-8
/// code point (D28-P5). The context7 helper is crate-private, so the reader
/// keeps its own copy instead of widening that crate's surface.
fn bound_excerpt(body: &str) -> String {
    if body.len() <= MAX_SCHEMA_EXCERPT_BYTES {
        return body.to_string();
    }
    let mut cut = MAX_SCHEMA_EXCERPT_BYTES;
    while cut > 0 && !body.is_char_boundary(cut) {
        cut -= 1;
    }
    body[..cut].to_string()
}
