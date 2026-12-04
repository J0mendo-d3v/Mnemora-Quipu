//! Deterministic post-commit hook — C2, task [S2] (round `usage-metrics-and-hooks`).
//!
//! The hook closes the capture↔code cycle without any resident watcher (S4):
//! when the caller invokes it, it reads the paths the last commit touched, finds
//! the code symbols stored under those paths, follows the bridge edges that
//! touch them to the facts on the other end, and queues one typed
//! `fact_revalidation` candidate per `(fact, symbol, relation, commit)` for the
//! human reviewer.
//!
//! Contract boundaries (documented, not stretched):
//!
//! - **Deterministic only.** This module is pure SQL plus the caller's git read
//!   ([`crate::gitmeta::last_commit`]); nothing is inferred, scored or
//!   generated. D24-H3 stays true: `quipu_link` is the sole author of bridge
//!   edges, so the hook only *reads* them, and the candidate is a proposal
//!   (`quipu_review` decides). The candidate kind is the shipped
//!   `fact_revalidation` literal (D27-PA7) — the enum already expresses
//!   "affected fact needs review", so no new kind is invented.
//! - **Direction-agnostic bridge ends.** The frozen D4 vocabulary
//!   ([`BRIDGE_RELATIONS`]) is authored by `quipu_link`, whose canonical forms
//!   put the knowledge end at `source` and a projected code symbol at `target`
//!   (`implemented_as`, `observed_in`). A symbol therefore counts as bridged
//!   when it is *either* end of such an edge, and the fact is looked up through
//!   the opposite end; treating only the source side as "outgoing" would find
//!   nothing in the shipped link form. The symbol end is recognized by the
//!   frozen v1.1 projection (`node_type = 'code_symbol'`, `canonical_name` =
//!   the qualified name, the same identity `knowledge::upsert_node` enforces),
//!   not by parsing `attributes_json`.
//! - **No job.** D27-PA3's post-commit queue (`evidence_fetch`) is fed by the
//!   registry's `version_drift` propagation inside `/sync` and executed by the
//!   daemon's `POST /jobs/run` (network egress, daemon state). This hook
//!   enqueues no job and executes none, so nothing here needs a network call or
//!   a daemon.
//! - **Idempotent per commit.** The proposal payload carries the commit, the
//!   fact, the symbol, the relation and the path; an identical payload already
//!   in the queue (whatever its status) is reported as `already_proposed`
//!   instead of being queued twice, so replaying the hook for one commit never
//!   duplicates the reviewer's work.
//!
//! Everything takes `&rusqlite::Connection`, so it composes inside
//! [`crate::store::Store::write`]: the candidates of one hook run commit
//! atomically — all of them or none.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::gitmeta::LastCommit;
use crate::knowledge::json_string;
use crate::scope::ScopeId;
use crate::store::freshness::{
    CandidateKind, CandidateProvenance, NewCandidate, propose_review_candidate,
};
use crate::store::scope_bindings::ensure_scope;

/// Frozen bridge vocabulary (D4). The single engine-side copy: the daemon's
/// `quipu_link` handler imports this list instead of keeping its own, so the
/// hook can never read a relation the author is not allowed to write.
pub const BRIDGE_RELATIONS: [&str; 4] = ["justifies", "affects", "implemented_as", "observed_in"];

/// Payload version of the proposals this module writes (the shape is versioned
/// so a later change is additive, never a silent re-interpretation).
const PAYLOAD_VERSION: i64 = 1;

/// What one hook run queued (the caller prints the summary from this).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookOutcome {
    /// Abbreviated commit id (the summary line's `commit:` field).
    pub short_commit: String,
    /// Number of changed paths the run inspected.
    pub changed_paths: usize,
    /// Facts the commit reaches, sorted and deduplicated.
    pub facts: Vec<i64>,
    /// Ids of the candidates this run created.
    pub enqueued: Vec<i64>,
    /// Proposals an earlier run with the same payload already queued.
    pub already_proposed: usize,
}

/// Map `commit`'s changed paths to bridged facts and queue their revalidation
/// candidates, inside the caller's transaction.
///
/// The scope row is created through [`ensure_scope`] (the shared scope writer,
/// the FK parent of both `mq_review_candidates` and the code graph), so a scope
/// without any indexed row simply proposes nothing.
pub fn enqueue_commit_candidates(
    conn: &Connection,
    scope: &ScopeId,
    commit: &LastCommit,
) -> rusqlite::Result<HookOutcome> {
    let scope_row = ensure_scope(conn, scope)?;
    let canonical = scope.to_string();
    let mut facts: BTreeSet<i64> = BTreeSet::new();
    let mut enqueued: Vec<i64> = Vec::new();
    let mut already_proposed = 0usize;

    for path in &commit.paths {
        for bridged in bridged_symbols(conn, &canonical, scope_row, path)? {
            for fact_id in facts_through(conn, scope_row, bridged.other_node_id)? {
                facts.insert(fact_id);
                let payload = proposal_payload(commit, path, &bridged, fact_id);
                // Proposal identity is the payload itself: the same commit,
                // fact, symbol, relation and path is one candidate, ever.
                let existing: Option<i64> = conn
                    .query_row(
                        "SELECT id FROM mq_review_candidates
                          WHERE scope_id = ?1 AND kind = ?2 AND payload_json = ?3
                          ORDER BY id LIMIT 1",
                        params![
                            canonical,
                            CandidateKind::FactRevalidation.as_str(),
                            payload
                        ],
                        |row| row.get(0),
                    )
                    .optional()?;
                if existing.is_some() {
                    already_proposed += 1;
                    continue;
                }
                let reason = format!(
                    "hook_commit {} {} {}",
                    commit.short_oid, bridged.relation, bridged.symbol
                );
                let candidate = propose_review_candidate(
                    conn,
                    scope,
                    &NewCandidate {
                        kind: CandidateKind::FactRevalidation,
                        provenance: CandidateProvenance::Deterministic,
                        payload_json: &payload,
                        proposed_a: Some(&bridged.symbol),
                        proposed_b: None,
                        reason: Some(&reason),
                    },
                )?;
                enqueued.push(candidate.id);
            }
        }
    }

    Ok(HookOutcome {
        short_commit: commit.short_oid.clone(),
        changed_paths: commit.paths.len(),
        facts: facts.into_iter().collect(),
        enqueued,
        already_proposed,
    })
}

/// One code symbol of a changed path plus the bridge edge that touches it.
struct BridgedSymbol {
    /// `mq_code_symbols.qualified_name` (the symbol's identity).
    symbol: String,
    /// `mq_edges.relation_type` — one literal of [`BRIDGE_RELATIONS`].
    relation: String,
    /// The node at the bridge's other end (the knowledge side the fact is
    /// looked up through).
    other_node_id: i64,
}

/// The bridged symbols of one repo-relative path, ordered deterministically by
/// `(qualified name, relation, edge id)`.
///
/// The symbol end is matched through the frozen v1.1 projection: a
/// `code_symbol` node whose `canonical_name` is the symbol's qualified name
/// (bare name when the qualified name is empty), which is exactly the identity
/// `project_code_symbol` in the daemon writes. Overloads legitimately share a
/// qualified name and the projection is idempotent on it, so several symbol
/// rows may reach the same node — `DISTINCT` reports the edge once.
fn bridged_symbols(
    conn: &Connection,
    canonical: &str,
    scope_row: i64,
    path: &str,
) -> rusqlite::Result<Vec<BridgedSymbol>> {
    // The vocabulary comes from the one frozen constant; only these four
    // literals ever reach the query, so the interpolation carries no input.
    let relations = BRIDGE_RELATIONS
        .iter()
        .map(|relation| format!("'{relation}'"))
        .collect::<Vec<_>>()
        .join(",");
    // DISTINCT: overloads share a qualified name (they are separate symbol rows of
    // one projected node), so the same edge must not surface once per row.
    let sql = format!(
        "SELECT DISTINCT s.qualified_name,
                e.relation_type,
                CASE WHEN e.source_node_id = n.id THEN e.target_node_id
                     ELSE e.source_node_id END
           FROM mq_files f
           JOIN mq_code_symbols s ON s.file_id = f.id
           JOIN mq_nodes n ON n.scope_id = ?2
                          AND n.node_type = 'code_symbol'
                          AND n.canonical_name =
                              CASE WHEN TRIM(s.qualified_name) = '' THEN s.name
                                   ELSE s.qualified_name END
           JOIN mq_edges e ON e.scope_id = ?2
                          AND (e.source_node_id = n.id OR e.target_node_id = n.id)
                          AND e.relation_type IN ({relations})
          WHERE f.scope_id = ?1 AND f.path = ?3
          ORDER BY s.qualified_name, e.relation_type, e.id"
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params![canonical, scope_row, path], |row| {
        Ok(BridgedSymbol {
            symbol: row.get(0)?,
            relation: row.get(1)?,
            other_node_id: row.get(2)?,
        })
    })?;
    rows.collect()
}

/// Facts that name `node_id` as their subject or object (the knowledge side of
/// a bridge), sorted; a scalar-object fact participates through its subject.
fn facts_through(conn: &Connection, scope_row: i64, node_id: i64) -> rusqlite::Result<Vec<i64>> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT id FROM mq_facts
          WHERE scope_id = ?1 AND (subject_node_id = ?2 OR object_node_id = ?2)
          ORDER BY id",
    )?;
    let rows = statement.query_map(params![scope_row, node_id], |row| row.get(0))?;
    rows.collect()
}

/// The versioned payload of one proposal: keys in a fixed (alphabetical) order
/// so the same proposal always renders the same bytes — which is what makes the
/// payload identity usable for idempotency.
fn proposal_payload(
    commit: &LastCommit,
    path: &str,
    bridged: &BridgedSymbol,
    fact_id: i64,
) -> String {
    format!(
        "{{\"commit\":{},\"fact_id\":{},\"path\":{},\"payload_version\":{},\"relation\":{},\"symbol\":{}}}",
        json_string(&commit.oid),
        fact_id,
        json_string(path),
        PAYLOAD_VERSION,
        json_string(&bridged.relation),
        json_string(&bridged.symbol),
    )
}
