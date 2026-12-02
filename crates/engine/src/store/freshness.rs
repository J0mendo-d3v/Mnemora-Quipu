//! Freshness / lifecycle helpers (F1c, task T3 [S9,S13]) — migration 003.
//!
//! Contracts: `docs/plan.md` §4 (`mq_episode_refs` dual IDs,
//! `mq_review_candidates` typed + versioned, `mq_access_log` ≤32 coalesced
//! timestamps, `occurrence_count` split) and the D27 process-audit fixes:
//! - PA5 — access bookkeeping (`mq_access_log`) and the evidence-merge counter
//!   (`mq_facts.occurrence_count`) are separate, never one counter.
//! - PA7 — review candidates carry a typed kind from a frozen v1 vocabulary.
//! - PA9 — an episode ref keeps the Engram observation id (API lookup,
//!   installed truth `GET /observations/{id}`) *and* the stable sync id.
//! S9's delicacy mandate: freshness bookkeeping never deletes graph data by
//! itself; a derived candidate is a proposal row, never an applied change.
//!
//! RED STEP (done): the API shapes below shipped with stub bodies returning
//! `rusqlite::Error::InvalidQuery` first, so `tests/freshness.rs` observed the
//! intended failures before these implementations landed.
//!
//! Every helper takes `&rusqlite::Connection`, so it composes inside
//! [`crate::store::Store::write`] / [`crate::store::Store::with_connection`]
//! (a `Transaction` derefs to the connection) and keeps the one-writer
//! discipline intact.

use rusqlite::{Connection, params};

use super::scope_bindings::ensure_scope;
use crate::scope::ScopeId;

/// D27-PA5: timestamps retained per fact in `mq_access_log`. The bound is a
/// write rule (coalesced on append), not a schema constraint — SQLite cannot
/// cap rows in DDL.
pub const ACCESS_LOG_CAP: i64 = 32;

/// Frozen v1 candidate vocabulary (D27-PA7). The same literals are the CHECK
/// list in migration 003; extending it is a migration (the enum is versioned).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateKind {
    /// Two nodes are the same entity (deterministic ambiguity → human review).
    IdentityMerge,
    /// Same knowledge captured twice (review-only dedup, no auto-merge).
    Dedup,
    /// The knowledge graph observed a code-graph symbol.
    ObservedIn,
    /// A stored fact needs re-validation (freshness engine hand-off).
    FactRevalidation,
    /// A symbol/file was renamed and identity must be re-merged.
    RenameMerge,
}

impl CandidateKind {
    /// Database literal of the kind (migration 003 CHECK vocabulary).
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateKind::IdentityMerge => "identity_merge",
            CandidateKind::Dedup => "dedup",
            CandidateKind::ObservedIn => "observed_in",
            CandidateKind::FactRevalidation => "fact_revalidation",
            CandidateKind::RenameMerge => "rename_merge",
        }
    }
}

/// How a candidate was produced: deterministic resolution or a derived
/// heuristic. Either way it is only a proposal (D24-H3: `quipu_link` stays the
/// sole author of bridge edges).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateProvenance {
    Deterministic,
    Derived,
}

impl CandidateProvenance {
    /// Database literal of the provenance domain (migration 003 CHECK).
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateProvenance::Deterministic => "deterministic",
            CandidateProvenance::Derived => "derived",
        }
    }
}

/// A review decision. Each maps onto a terminal candidate status; re-deciding
/// is allowed and last-wins (no decision history table in v1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
    Dismiss,
}

/// Curated capture metadata for one Engram episode (S12 What/Why/Where).
/// `where_text` maps to the SQL column `"where"` (a quoted keyword).
#[derive(Debug, Clone)]
pub struct EpisodeRef<'a> {
    /// Engram observation id — the API lookup key (PA9: HTTP-only lookup).
    pub engram_observation_id: i64,
    /// Stable Engram transport id; with the scope it is the ref identity.
    pub engram_sync_id: &'a str,
    /// Engram project the observation belongs to (bindings fail closed, D15).
    pub engram_project: &'a str,
    /// Capture timestamp reported by Engram, RFC3339 UTC TEXT.
    pub captured_at: Option<&'a str>,
    /// Curated What.
    pub what: Option<&'a str>,
    /// Curated Why.
    pub why: Option<&'a str>,
    /// Curated Where (SQL column `"where"`).
    pub where_text: Option<&'a str>,
}

/// Input for [`propose_review_candidate`].
#[derive(Debug, Clone)]
pub struct NewCandidate<'a> {
    pub kind: CandidateKind,
    pub provenance: CandidateProvenance,
    /// Opaque JSON payload (proposal detail; versioned by `payload_json`).
    pub payload_json: &'a str,
    /// First proposed side (entity label, symbol, fact id ...).
    pub proposed_a: Option<&'a str>,
    /// Second proposed side, when the proposal is a pair.
    pub proposed_b: Option<&'a str>,
    /// Human-readable rationale for the reviewer.
    pub reason: Option<&'a str>,
}

/// One stored review-queue row as the database renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewCandidate {
    pub id: i64,
    pub kind: String,
    pub status: String,
    pub provenance: String,
    pub payload_json: String,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
}

/// Insert or update the episode ref identified by `(engram_sync_id, scope)`
/// (D24-H2). A re-capture updates the observation id and curated metadata in
/// place, so repeated syncs never duplicate rows. Returns the row id.
pub fn upsert_episode_ref(
    conn: &Connection,
    scope: &ScopeId,
    episode: &EpisodeRef<'_>,
) -> rusqlite::Result<i64> {
    // Shared scope writer: keeps the owner/visibility/sync defaults and the
    // canonical-scope FK parent invariant in one place (T2).
    ensure_scope(conn, scope)?;
    let canonical = scope.to_string();
    conn.execute(
        "INSERT INTO mq_episode_refs
             (scope_id, engram_observation_id, engram_sync_id, engram_project,
              captured_at, what, why, \"where\")
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(engram_sync_id, scope_id) DO UPDATE SET
             engram_observation_id = excluded.engram_observation_id,
             engram_project        = excluded.engram_project,
             captured_at           = excluded.captured_at,
             what                  = excluded.what,
             why                   = excluded.why,
             \"where\"              = excluded.\"where\",
             updated_at            = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        params![
            canonical,
            episode.engram_observation_id,
            episode.engram_sync_id,
            episode.engram_project,
            episode.captured_at,
            episode.what,
            episode.why,
            episode.where_text,
        ],
    )?;
    conn.query_row(
        "SELECT id FROM mq_episode_refs WHERE engram_sync_id = ?1 AND scope_id = ?2",
        params![episode.engram_sync_id, canonical],
        |row| row.get(0),
    )
}

/// Queue a typed review candidate (D27-PA7); the row starts `pending` and a
/// *derived* candidate writes nothing but this row (no bridge edges, no fact
/// mutation — D24-H3).
pub fn propose_review_candidate(
    conn: &Connection,
    scope: &ScopeId,
    candidate: &NewCandidate<'_>,
) -> rusqlite::Result<ReviewCandidate> {
    ensure_scope(conn, scope)?;
    conn.execute(
        "INSERT INTO mq_review_candidates
             (scope_id, kind, provenance, payload_json, proposed_a, proposed_b, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            scope.to_string(),
            candidate.kind.as_str(),
            candidate.provenance.as_str(),
            candidate.payload_json,
            candidate.proposed_a,
            candidate.proposed_b,
            candidate.reason,
        ],
    )?;
    read_candidate(conn, conn.last_insert_rowid())
}

/// Apply a review decision to one candidate, stamping `decided_at` and
/// `decided_by`. Re-deciding is allowed and last-wins.
pub fn decide_candidate(
    conn: &Connection,
    candidate_id: i64,
    decision: Decision,
    decided_by: &str,
) -> rusqlite::Result<ReviewCandidate> {
    // No `status = 'pending'` guard on purpose: a reviewer may revise an
    // earlier decision and the latest one wins (v1 has no decision history).
    let changed = conn.execute(
        "UPDATE mq_review_candidates
         SET status = ?2,
             decided_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
             decided_by = ?3
         WHERE id = ?1",
        params![candidate_id, decision.status(), decided_by],
    )?;
    if changed == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    read_candidate(conn, candidate_id)
}

/// Append one access timestamp for `fact_id`, keeping at most
/// [`ACCESS_LOG_CAP`] rows per fact (D27-PA5, coalesced: oldest evicted).
pub fn record_access(conn: &Connection, fact_id: i64) -> rusqlite::Result<()> {
    // Trim to CAP-1 newest rows, then append: the fact never holds more than
    // ACCESS_LOG_CAP timestamps. Both statements share the caller's BEGIN
    // IMMEDIATE transaction (`Store::write`), so the bound is never observable
    // half-applied; the fact_id index serves the trim subquery.
    conn.execute(
        "DELETE FROM mq_access_log
         WHERE fact_id = ?1
           AND id NOT IN (
               SELECT id FROM mq_access_log WHERE fact_id = ?1 ORDER BY id DESC LIMIT ?2
           )",
        params![fact_id, ACCESS_LOG_CAP - 1],
    )?;
    conn.execute(
        "INSERT INTO mq_access_log (fact_id) VALUES (?1)",
        params![fact_id],
    )?;
    Ok(())
}

/// Increment the evidence-merge counter of one fact and return the new value.
/// Separate from access bookkeeping (PA5); safe to call repeatedly, each call
/// adds exactly one occurrence.
pub fn increment_occurrence(conn: &Connection, fact_id: i64) -> rusqlite::Result<i64> {
    let changed = conn.execute(
        "UPDATE mq_facts
         SET occurrence_count = occurrence_count + 1,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1",
        params![fact_id],
    )?;
    if changed == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    conn.query_row(
        "SELECT occurrence_count FROM mq_facts WHERE id = ?1",
        params![fact_id],
        |row| row.get(0),
    )
}

impl Decision {
    /// Candidate status a decision lands on (migration 003 CHECK vocabulary).
    fn status(self) -> &'static str {
        match self {
            Decision::Approve => "approved",
            Decision::Reject => "rejected",
            Decision::Dismiss => "dismissed",
        }
    }
}

/// Read one review-queue row back as the database renders it.
fn read_candidate(conn: &Connection, candidate_id: i64) -> rusqlite::Result<ReviewCandidate> {
    conn.query_row(
        "SELECT id, kind, status, provenance, payload_json, decided_at, decided_by
         FROM mq_review_candidates WHERE id = ?1",
        params![candidate_id],
        |row| {
            Ok(ReviewCandidate {
                id: row.get(0)?,
                kind: row.get(1)?,
                status: row.get(2)?,
                provenance: row.get(3)?,
                payload_json: row.get(4)?,
                decided_at: row.get(5)?,
                decided_by: row.get(6)?,
            })
        },
    )
}
