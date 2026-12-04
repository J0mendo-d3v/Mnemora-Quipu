//! Cold invalidation archive with lossless revert (round
//! `hindsight-adoption-r2`, T2 [S2,S4]; RE doc §6.5, §9.2 candidate 6, HSI-014
//! and HSI-015) — migration 013.
//!
//! ## What archiving is
//!
//! Archiving **moves** an already-invalidated fact (and everything the fact is
//! the only anchor for) from the hot tables into `mq_facts_archive`; it never
//! marks a row as hidden. That is the whole point of adopting it: recall then
//! reads tables that hold no archived row, so its state predicates are a
//! backstop rather than the mechanism (HSI-015).
//!
//! The archive never *makes* a verdict, it stores one: [`archive_fact`] refuses
//! a fact that is not invalidated yet. Our frozen D25 policy keeps the
//! invalidation itself visible (`/trace` still explains a superseded fact), so
//! the round adopts Hindsight's storage move and keeps our own ordering:
//! invalidate (a verdict a human or a command reaches) → archive (cold storage,
//! reversible) → restore.
//!
//! ## What travels with the row (the coverage statement)
//!
//! | reference type | travels? | why |
//! |---|---|---|
//! | `mq_fact_evidence` rows (source link, locator, excerpt hash, episode ref, role) | **moved into `mq_fact_evidence_archive`** | nothing else can rebuild which source locator proved this claim (D24: references over copies) |
//! | `mq_access_log` rows (D27-PA5, ≤32) | **moved into `mq_access_log_archive`** | salience history anchored on this fact id alone |
//! | the fact's own columns (entities by `subject_node_id`/`object_node_id`, `superseded_by`, `valid_from/to`, `attributes_json`, `operation_fp`, `content_fp`, `occurrence_count`, every timestamp) | **copied verbatim into `mq_facts_archive`** | the row and its fact→fact reference |
//! | `mq_nodes`, `mq_edges` (the `quipu_link` bridge) | **never touched** | an edge is node-owned, and `quipu_link` is its sole author (D24-H3) — so archiving cannot lose one and a revert must never mint one |
//! | the FTS5 trigrams of `fact_text` | **evicted, then rebuilt by the migration-008 triggers** | the index is contentless and derived; nothing derived is duplicated in the archive (our embedding-free analogue of "no `embedding` column in the archive") |
//! | `mq_review_candidates.payload_json` fact ids (opaque JSON) | **untouched** | the archive preserves the fact id, so a queued proposal keeps naming the row; deciding it while the fact is cold stamps the decision and moves nothing (a zero-row update, as the queue already documents for a fact that is gone), so a decision about a cold fact stamps the candidate and moves nothing: restore the fact first if the verdict should reach it |
//!
//! ## Revert
//!
//! [`restore_fact`] re-inserts the archived row under its original id with
//! every column it had, its evidence rows and its access history. Exactly one
//! field may differ: `mq_facts.updated_at`, rederived at the restore because the
//! restore *is* a change (`archived_at`/`archive_reason` are archive-side and
//! are not restored). The FTS entry comes back through the existing insert
//! trigger, so there is no index to re-sync. A revert fails closed — writing
//! nothing — when the archived row's replacement (`superseded_by`) is itself
//! archived, because the hot table's foreign key forbids a reference to a row
//! that is not there.
//!
//! Both functions take `&rusqlite::Connection`, so they compose inside
//! [`crate::store::Store::write_archive`] (a `Transaction` derefs to the
//! connection) and keep the one-writer `BEGIN IMMEDIATE` discipline (D18):
//! the move and the revert are each one transaction, never observable
//! half-applied.
//!
//! RED STEP (done): the API below first shipped with bodies returning
//! `rusqlite::Error::InvalidQuery`, so `tests/archive.rs` observed its HSI-014
//! and HSI-015 failures before these implementations landed.

use rusqlite::{Connection, OptionalExtension, params};

use super::StoreError;
use super::scope_bindings::ensure_scope;
use crate::scope::ScopeId;

/// Deterministic archive failure (fail closed: a refusal writes nothing).
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("fact {0} does not exist")]
    FactNotFound(i64),
    #[error("fact {0} is not visible in this scope")]
    FactNotInScope(i64),
    #[error(
        "fact {fact_id} is {lifecycle_state}, not invalidated: the cold archive stores a verdict, it never makes one (supersede or expire the fact first)"
    )]
    FactNotInvalidated { fact_id: i64, lifecycle_state: String },
    #[error("fact {0} is already archived")]
    AlreadyArchived(i64),
    #[error(
        "fact {0} is not in the cold archive: there is nothing to revert (archive an invalidated fact first)"
    )]
    NotArchived(i64),
    #[error(
        "fact {fact_id} is still the replacement of live fact {referrer}; archive or supersede that fact first, so no hot row is left pointing at an archived one"
    )]
    ReferencedByHotFact { fact_id: i64, referrer: i64 },
    #[error(
        "fact {fact_id} was superseded by fact {replacement}, which is itself archived; revert the replacement first"
    )]
    ReplacementArchived { fact_id: i64, replacement: i64 },
}

/// One fact as the archive stores it (rows of [`archived_facts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedFact {
    pub fact_id: i64,
    pub subject_node_id: i64,
    pub predicate: String,
    pub lifecycle_state: String,
    pub derived_freshness: String,
    /// Set when the fact was superseded: the replacement's fact id.
    pub superseded_by: Option<i64>,
    pub invalidated_at: Option<String>,
    pub archived_at: String,
    /// Why the row was archived (caller-supplied, stored verbatim).
    pub archive_reason: String,
    /// Evidence rows that travelled with it.
    pub evidence_rows: i64,
    /// Access-log timestamps that travelled with it.
    pub access_rows: i64,
}

/// Result of one [`archive_fact`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveOutcome {
    pub fact_id: i64,
    pub lifecycle_state: String,
    /// Evidence rows moved out of `mq_fact_evidence`.
    pub evidence_rows: usize,
    /// Access-log rows moved out of `mq_access_log`.
    pub access_rows: usize,
    pub archived_at: String,
    pub archive_reason: String,
}

/// Result of one [`restore_fact`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub fact_id: i64,
    pub lifecycle_state: String,
    pub evidence_rows: usize,
    pub access_rows: usize,
}

/// Columns the archive copies verbatim, in the order both the move and the
/// revert use them.
const FACT_COLUMNS: &str = "subject_node_id, predicate, object_node_id, object_value,
     fact_text, valid_from, valid_to, recorded_at, invalidated_at, confidence,
     lifecycle_state, derived_freshness, expires_at, superseded_by, attributes_json,
     created_at, occurrence_count, operation_fp, content_fp";

/// Move one invalidated fact and its dependants (evidence, access history) out
/// of the hot tables into the archive, inside the caller's transaction.
pub fn archive_fact(
    conn: &Connection,
    scope: &ScopeId,
    fact_id: i64,
    reason: &str,
) -> Result<ArchiveOutcome, ArchiveError> {
    let scope_row = ensure_scope(conn, scope)?;
    let stored: Option<(i64, Option<String>, String)> = conn
        .query_row(
            "SELECT scope_id, invalidated_at, lifecycle_state FROM mq_facts WHERE id = ?1",
            params![fact_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (stored_scope, invalidated_at, lifecycle_state) =
        stored.ok_or(ArchiveError::FactNotFound(fact_id))?;
    if stored_scope != scope_row {
        return Err(ArchiveError::FactNotInScope(fact_id));
    }
    // The archive stores a verdict; it never makes one (S2).
    if invalidated_at.is_none() && lifecycle_state != "superseded" {
        return Err(ArchiveError::FactNotInvalidated {
            fact_id,
            lifecycle_state,
        });
    }
    if in_archive(conn, fact_id)? {
        return Err(ArchiveError::AlreadyArchived(fact_id));
    }
    // A hot row can point at this fact through `superseded_by`; deleting it
    // would leave that reference dangling (the hot table's FK forbids it).
    let referrer: Option<i64> = conn
        .query_row(
            "SELECT id FROM mq_facts WHERE superseded_by = ?1 AND id <> ?1 ORDER BY id LIMIT 1",
            params![fact_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(referrer) = referrer {
        return Err(ArchiveError::ReferencedByHotFact { fact_id, referrer });
    }

    conn.execute(
        &format!(
            "INSERT INTO mq_facts_archive
                 (fact_id, scope_id, {FACT_COLUMNS}, updated_at, archive_reason)
             SELECT id, scope_id, {FACT_COLUMNS}, updated_at, ?2
               FROM mq_facts WHERE id = ?1"
        ),
        params![fact_id, reason],
    )?;
    let evidence_rows = conn.execute(
        "INSERT INTO mq_fact_evidence_archive
             (id, fact_id, source_id, episode_ref_id, evidence_kind, source_locator,
              excerpt_hash, observed_at, extraction_run_id, role)
         SELECT id, fact_id, source_id, episode_ref_id, evidence_kind, source_locator,
                excerpt_hash, observed_at, extraction_run_id, role
           FROM mq_fact_evidence WHERE fact_id = ?1",
        params![fact_id],
    )?;
    conn.execute("DELETE FROM mq_fact_evidence WHERE fact_id = ?1", params![fact_id])?;
    let access_rows = conn.execute(
        "INSERT INTO mq_access_log_archive (id, fact_id, accessed_at)
         SELECT id, fact_id, accessed_at FROM mq_access_log WHERE fact_id = ?1",
        params![fact_id],
    )?;
    conn.execute("DELETE FROM mq_access_log WHERE fact_id = ?1", params![fact_id])?;
    // Last: the FTS trigger of migration 008 evicts the row's trigrams here.
    conn.execute("DELETE FROM mq_facts WHERE id = ?1", params![fact_id])?;

    let archived_at: String = conn.query_row(
        "SELECT archived_at FROM mq_facts_archive WHERE fact_id = ?1",
        params![fact_id],
        |row| row.get(0),
    )?;
    Ok(ArchiveOutcome {
        fact_id,
        lifecycle_state,
        evidence_rows,
        access_rows,
        archived_at,
        archive_reason: reason.to_owned(),
    })
}

/// Revert one archived fact: re-insert the row under its original id with its
/// evidence rows and access history, inside the caller's transaction.
pub fn restore_fact(
    conn: &Connection,
    scope: &ScopeId,
    fact_id: i64,
) -> Result<RestoreOutcome, ArchiveError> {
    let scope_row = ensure_scope(conn, scope)?;
    let archived: Option<(i64, Option<i64>, String)> = conn
        .query_row(
            "SELECT scope_id, superseded_by, lifecycle_state
               FROM mq_facts_archive WHERE fact_id = ?1",
            params![fact_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (stored_scope, superseded_by, lifecycle_state) =
        archived.ok_or(ArchiveError::NotArchived(fact_id))?;
    if stored_scope != scope_row {
        return Err(ArchiveError::FactNotInScope(fact_id));
    }
    // The hot table's FK needs the replacement to be there: a revert that
    // cannot point at a live row fails closed instead of dropping the edge.
    if let Some(replacement) = superseded_by
        && in_archive(conn, replacement)?
    {
        return Err(ArchiveError::ReplacementArchived { fact_id, replacement });
    }

    // Every column is restored verbatim; `updated_at` is the one rederived
    // value, because the revert is itself a change.
    conn.execute(
        &format!(
            "INSERT INTO mq_facts
                 (id, scope_id, {FACT_COLUMNS}, updated_at)
             SELECT fact_id, scope_id, {FACT_COLUMNS},
                    strftime('%Y-%m-%dT%H:%M:%fZ','now')
               FROM mq_facts_archive WHERE fact_id = ?1"
        ),
        params![fact_id],
    )?;
    let evidence_rows = conn.execute(
        "INSERT INTO mq_fact_evidence
             (id, fact_id, source_id, episode_ref_id, evidence_kind, source_locator,
              excerpt_hash, observed_at, extraction_run_id, role)
         SELECT id, fact_id, source_id, episode_ref_id, evidence_kind, source_locator,
                excerpt_hash, observed_at, extraction_run_id, role
           FROM mq_fact_evidence_archive WHERE fact_id = ?1",
        params![fact_id],
    )?;
    conn.execute(
        "DELETE FROM mq_fact_evidence_archive WHERE fact_id = ?1",
        params![fact_id],
    )?;
    let access_rows = conn.execute(
        "INSERT INTO mq_access_log (id, fact_id, accessed_at)
         SELECT id, fact_id, accessed_at FROM mq_access_log_archive WHERE fact_id = ?1",
        params![fact_id],
    )?;
    conn.execute(
        "DELETE FROM mq_access_log_archive WHERE fact_id = ?1",
        params![fact_id],
    )?;
    conn.execute("DELETE FROM mq_facts_archive WHERE fact_id = ?1", params![fact_id])?;

    Ok(RestoreOutcome {
        fact_id,
        lifecycle_state,
        evidence_rows,
        access_rows,
    })
}

/// The scope's archive, oldest first: what is cold, why, and how much of it
/// travelled with the row.
///
/// A read, so it carries `rusqlite::Result` like every other reader
/// ([`crate::trace::trace_fact`]); the scope is matched through the canonical
/// text id inside the query, so listing a scope creates no scope row.
pub fn archived_facts(
    conn: &Connection,
    scope: &ScopeId,
) -> rusqlite::Result<Vec<ArchivedFact>> {
    let canonical = scope.to_string();
    let mut statement = conn.prepare(
        "SELECT a.fact_id, a.subject_node_id, a.predicate, a.lifecycle_state,
                a.derived_freshness, a.superseded_by, a.invalidated_at, a.archived_at,
                a.archive_reason,
                (SELECT COUNT(*) FROM mq_fact_evidence_archive e WHERE e.fact_id = a.fact_id),
                (SELECT COUNT(*) FROM mq_access_log_archive l WHERE l.fact_id = a.fact_id)
           FROM mq_facts_archive a
           JOIN mq_scopes s ON s.id = a.scope_id
          WHERE s.scope_id = ?1
          ORDER BY a.archived_at, a.fact_id",
    )?;
    let rows = statement
        .query_map(params![canonical], |row| {
            Ok(ArchivedFact {
                fact_id: row.get(0)?,
                subject_node_id: row.get(1)?,
                predicate: row.get(2)?,
                lifecycle_state: row.get(3)?,
                derived_freshness: row.get(4)?,
                superseded_by: row.get(5)?,
                invalidated_at: row.get(6)?,
                archived_at: row.get(7)?,
                archive_reason: row.get(8)?,
                evidence_rows: row.get(9)?,
                access_rows: row.get(10)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Whether `fact_id` is cold (in the archive).
fn in_archive(conn: &Connection, fact_id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM mq_facts_archive WHERE fact_id = ?1)",
        params![fact_id],
        |row| row.get(0),
    )
}
