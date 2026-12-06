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
//!
//! S9's delicacy mandate: freshness bookkeeping never deletes graph data by
//! itself; a derived candidate is a proposal row, never an applied change.
//!
//! ## What a decision about a `fact_revalidation` candidate means (P3)
//!
//! A `fact_revalidation` candidate is *about* one stored fact, named by the
//! integer `fact_id` in its `payload_json`. Deciding it is the reviewer's
//! verdict on that fact, so [`decide_candidate`] moves the fact in the same
//! transaction as the candidate stamp — never observable half-applied, and one
//! path shared by the daemon's HTTP/CLI surfaces:
//!
//! | decision | fact effect |
//! |---|---|
//! | `Approve` | promoted exactly like the `lifecycle` `revalidate` arm: `lifecycle_state` becomes `validated` (a `superseded` fact keeps its state) and `derived_freshness` becomes `active`. |
//! | `Reject` | expired softly, exactly like the `lifecycle` `expire` arm: `derived_freshness` becomes `expired`. The row survives; `revalidate` restores it (D25, no auto-delete). |
//! | `Dismiss` | the fact is untouched: a dismissal is a note about the proposal, not about the knowledge. |
//!
//! The decision never reaches a fact the candidate does not positively identify:
//! another kind, a payload without an integer `fact_id` (a manifest-drift
//! candidate names a library and its `affected_fact_ids`), a fact id that names
//! no row, or a fact of another scope all leave every fact exactly as it was.
//! Re-deciding stays last-wins, so the fact follows the latest decision.
//!
//! ## Cross-commit coalescing (S1)
//!
//! A producer that re-derives the same proposal from a newer observation of the
//! world does not duplicate the reviewer's work: [`pending_proposal_for`] finds
//! the open proposal of the same `(fact, symbol, relation)` triple (read out of
//! the versioned payload, no extra column) and
//! [`restamp_pending_candidate`] updates it in place — the newest commit replaces
//! the stamped one and the payload's `affected_commits` counter records how many
//! commits the proposal absorbed. Only `pending` rows ever coalesce: a decided
//! candidate keeps its verdict and the next observation queues a fresh one.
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
    /// A capture used a predicate or node type the declared vocabulary does not
    /// hold (round v1.8.0, S6): the reviewer declares the term or records it as a
    /// synonym. Never a rejection — the fact is already written.
    OntologyTerm,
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
            CandidateKind::OntologyTerm => "ontology_term",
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

/// One open `fact_revalidation` proposal as the S1 coalescing step reads it:
/// the row a later touch updates, the commit it currently stamps, and how many
/// commits it already records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingProposal {
    /// `mq_review_candidates.id` of the open proposal (the same row a later
    /// commit of the same triple updates — never a new one).
    pub id: i64,
    /// The commit hash the payload currently stamps: the newest touch the hook
    /// folded into this proposal.
    pub commit: String,
    /// Commits the proposal records. A first-touch payload carries no counter
    /// and counts as one.
    pub affected_commits: i64,
}

/// The oldest `pending` `fact_revalidation` proposal of `scope` whose payload
/// already covers `(fact_id, symbol, relation)` — the S1 coalescing lookup.
///
/// The triple lives inside the versioned `payload_json` (no column and no unique
/// key: the queue table is keyed by scope/kind/status only), so this scans the
/// scope's pending `fact_revalidation` rows — exactly the prefix
/// `idx_mq_review_candidates_queue` indexes — and compares the parsed payload.
/// That set is bounded by the human review queue, not by the store, so the
/// lookup needs no new index; a payload that does not name an integer `fact_id`
/// plus string `symbol`/`relation` names no triple and never matches.
///
/// A decided proposal (`approved`/`rejected`/`dismissed`) is never returned:
/// after a review the next touch of the same triple is a fresh candidate.
pub fn pending_proposal_for(
    conn: &Connection,
    scope: &ScopeId,
    fact_id: i64,
    symbol: &str,
    relation: &str,
) -> rusqlite::Result<Option<PendingProposal>> {
    let mut statement = conn.prepare(
        "SELECT id, payload_json FROM mq_review_candidates
          WHERE scope_id = ?1 AND kind = ?2 AND status = 'pending'
          ORDER BY id",
    )?;
    let rows = statement.query_map(
        params![scope.to_string(), CandidateKind::FactRevalidation.as_str()],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    )?;
    for row in rows {
        let (id, payload_json) = row?;
        let Some(proposal) = proposal_fields(&payload_json) else {
            continue;
        };
        if proposal.fact_id != fact_id
            || proposal.symbol != symbol
            || proposal.relation != relation
        {
            continue;
        }
        return Ok(Some(PendingProposal {
            id,
            commit: proposal.commit,
            affected_commits: proposal.affected_commits,
        }));
    }
    Ok(None)
}

/// Restamp one open proposal with the payload and reason of the commit it just
/// absorbed (S1): the newest commit replaces the stamped one and the payload
/// carries the raised `affected_commits` counter.
///
/// The `status = 'pending'` guard *is* the coalescing boundary: a decided
/// proposal is never rewritten, so a caller that lost the pending race is told
/// instead of silently overwriting a verdict.
pub fn restamp_pending_candidate(
    conn: &Connection,
    candidate_id: i64,
    payload_json: &str,
    reason: &str,
) -> rusqlite::Result<ReviewCandidate> {
    let changed = conn.execute(
        "UPDATE mq_review_candidates
            SET payload_json = ?2, reason = ?3
          WHERE id = ?1 AND status = 'pending'",
        params![candidate_id, payload_json, reason],
    )?;
    if changed == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    read_candidate(conn, candidate_id)
}

/// Apply a review decision to one candidate, stamping `decided_at` and
/// `decided_by`. Re-deciding is allowed and last-wins.
///
/// A `fact_revalidation` candidate carries the verdict for the fact named in its
/// payload: `Approve` promotes that fact, `Reject` expires it and `Dismiss`
/// leaves it alone (module docs). The fact update shares the caller's
/// transaction ([`crate::store::Store::write`]) with the candidate stamp.
pub fn decide_candidate(
    conn: &Connection,
    candidate_id: i64,
    decision: Decision,
    decided_by: &str,
) -> rusqlite::Result<ReviewCandidate> {
    // Read first: the candidate's kind and payload decide whether a fact
    // follows the stamp. A missing candidate fails here, before any write.
    let candidate = read_candidate(conn, candidate_id)?;
    apply_fact_decision(conn, candidate_id, &candidate, decision)?;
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

/// Promote the fact of an approved `fact_revalidation` candidate. The state
/// literals are the `lifecycle` `revalidate` arm's, verbatim (same timestamp
/// expression, same `superseded` CASE), and the scope guard is the candidate's
/// own scope: a payload naming another scope's fact matches no row.
const APPROVE_FACT_SQL: &str = "
UPDATE mq_facts
   SET derived_freshness = 'active',
       lifecycle_state = CASE
           WHEN lifecycle_state = 'superseded' THEN lifecycle_state
           ELSE 'validated'
       END,
       updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
 WHERE id = ?2
   AND scope_id = (SELECT sc.id FROM mq_scopes sc
                    JOIN mq_review_candidates rc ON rc.scope_id = sc.scope_id
                   WHERE rc.id = ?1)";

/// Expire the fact of a rejected `fact_revalidation` candidate — the
/// `lifecycle` `expire` arm's state, softened: the row and its lineage stay,
/// and a later `revalidate` (or approve) restores it (D25, S9).
const REJECT_FACT_SQL: &str = "
UPDATE mq_facts
   SET derived_freshness = 'expired',
       updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
 WHERE id = ?2
   AND scope_id = (SELECT sc.id FROM mq_scopes sc
                    JOIN mq_review_candidates rc ON rc.scope_id = sc.scope_id
                   WHERE rc.id = ?1)";

/// Follow one candidate decision onto the fact it is about, when it is about
/// one (module docs). Dismiss writes nothing; a candidate of another kind or a
/// payload without an integer `fact_id` writes nothing either.
fn apply_fact_decision(
    conn: &Connection,
    candidate_id: i64,
    candidate: &ReviewCandidate,
    decision: Decision,
) -> rusqlite::Result<()> {
    if candidate.kind != CandidateKind::FactRevalidation.as_str() {
        return Ok(());
    }
    let Some(fact_id) = payload_fact_id(&candidate.payload_json) else {
        return Ok(());
    };
    let sql = match decision {
        Decision::Approve => APPROVE_FACT_SQL,
        Decision::Reject => REJECT_FACT_SQL,
        Decision::Dismiss => return Ok(()),
    };
    // Zero rows is not an error: the fact may be gone or live in another scope,
    // and the candidate row is still the reviewer's decision to record.
    conn.execute(sql, params![candidate_id, fact_id])?;
    Ok(())
}

/// The integer `fact_id` a `fact_revalidation` payload names, if any. The
/// producers write `{"fact_id":N,...}`; anything else (absent, a string, a
/// float, malformed JSON) identifies no fact and is refused rather than guessed.
fn payload_fact_id(payload_json: &str) -> Option<i64> {
    let payload: ureq::serde_json::Value = ureq::serde_json::from_str(payload_json).ok()?;
    payload.get("fact_id")?.as_i64()
}

/// The coalescing fields one proposal payload names (S1). Only the exact shapes
/// the hook writes are accepted: an integer `fact_id`, string
/// `symbol`/`relation`/`commit`, and the optional `affected_commits` counter
/// (absent on a first-touch payload, which therefore counts as one commit).
struct ProposalFields {
    fact_id: i64,
    symbol: String,
    relation: String,
    commit: String,
    affected_commits: i64,
}

fn proposal_fields(payload_json: &str) -> Option<ProposalFields> {
    let payload: ureq::serde_json::Value = ureq::serde_json::from_str(payload_json).ok()?;
    Some(ProposalFields {
        fact_id: payload.get("fact_id")?.as_i64()?,
        symbol: payload.get("symbol")?.as_str()?.to_owned(),
        relation: payload.get("relation")?.as_str()?.to_owned(),
        commit: payload.get("commit")?.as_str()?.to_owned(),
        affected_commits: payload
            .get("affected_commits")
            .and_then(ureq::serde_json::Value::as_i64)
            .unwrap_or(1),
    })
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
