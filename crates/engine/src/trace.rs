//! `quipu_trace` core — F6, task T10 [S16,S9] (decision D25, D27-PA4).
//!
//! Traceability is the promise behind S9 («debemos tener trazabilidad de la
//! informacion, asi sabemos si la informacion caduca o no»): given a fact id,
//! answer **why** the graph believes it, from the columns stored today — no
//! recomputation, no re-sync, no heuristics.
//!
//! ## What a trace reports
//!
//! - the fact's lifecycle and freshness verdict columns, plus the recorded
//!   `attributes_json` rationale (the store's own WHY field, e.g. a capture-time
//!   `anchor_stale` downgrade or a conflict classification) and its declared
//!   expiry / supersede chain — the surfaces that made the row change state;
//! - every evidence line with its **derived** state (below) — role, source type,
//!   locator and excerpt hash, so the caller can decide whether to open the
//!   source (D28-P2: references travel, content does not);
//! - the knowledge-graph edges the fact's subject/object participate in, flagged
//!   when invalidated. v1 renders these as "related edges"; the typed bridge
//!   table (D4) and its `justifies/affects/implemented_as/observed_in`
//!   vocabulary are `quipu_link`'s surface (T9), so nothing here writes one.
//!
//! ## Evidence states (all join-derived, no clock)
//!
//! | state | rule |
//! |---|---|
//! | `orphan` | the fact's freshness is already `orphaned` (T8 sweep verdict), **or** its `episode_ref_id` names no `mq_episode_refs` row |
//! | `missing` | the evidence points at a source id that no longer resolves, **or** it carries no anchor at all (no source, no episode ref, no locator) |
//! | `stale_source` | the source still exists but one of its recorded `mq_source_versions` rows has a different content hash than the source's current hash — the source was observed in another state, so the excerpt cannot be tied to what it says now |
//! | `present` | none of the above: a live, unchanged source (or a live episode ref) |
//!
//! Precedence is the table order. Silence is never read as drift: a source with
//! no version history is `present`, because there is nothing to compare.
//!
//! ## The verdict (and its reason literal)
//!
//! ```text
//! superseded (lifecycle or superseded_by)  -> superseded
//! freshness == orphaned                    -> orphaned
//! no evidence at all                       -> needs_review / "no_evidence"
//! freshness == expired                     -> needs_review / "expired"
//! freshness == needs_review                -> needs_review / "needs_review"
//! otherwise                                -> active
//! ```
//!
//! The `no_evidence` rule is the honesty line (PA4/H1): a stored fact whose
//! provenance is empty is **never** reported as active, no matter what its
//! freshness column defaults to. `expired` maps to `needs_review` because a
//! reached declared expiry is a review trigger, never an automatic supersede
//! (D25 "no auto-delete", S9 delicacy). A trace is read-only: it changes no
//! state and never "corrects" what it observes.
//!
//! ## The provenance map and its token budget (S2)
//!
//! The report also carries a [`Provenance`] map: every source id the evidence
//! lines cite, resolved to its uri and filled up to its own token budget in
//! **reference order** (hindsight RE doc §4.8 / §9.2-2 — the same budget
//! discipline as the fact page, applied a second time because a provenance a
//! caller cannot afford to receive would make the fact's own budget a
//! bookkeeping lie). The three states are kept apart on purpose:
//!
//! | state | list | meaning |
//! |---|---|---|
//! | resolved | [`Provenance::entries`] | the reference is in the map, with its uri |
//! | did not fit | [`Provenance::omitted`] | the row exists, the budget discarded it |
//! | does not exist | [`Provenance::missing`] | nothing to resolve; not a budget cut |
//!
//! [`Provenance::truncated`] is exactly "the budget discarded something", so a
//! caller can tell a budget-truncated map from a dangling reference. The map
//! skips an oversized reference without evicting the smaller ones behind it; it
//! has **no floor of one**, because the floor of one is the *answer* rule (an
//! empty page reads as "nothing is known"), and a map is a resolution aid, not
//! the answer. Budgeting the map never drops evidence lines: they are the
//! provenance itself, and a line whose reference is omitted still reports its
//! role, state and locator.
//!
//! A reference that repeats within one fact (two locators, one source) is
//! resolved once: the map is keyed by source id.
//!
//! Source anchor: RE doc §4.8 (`source_facts.py` — the same budget applied a
//! second time) and §9.2 candidate 2 ("ADOPTAR TAL CUAL"); test HSI-006 in
//! `crates/engine/tests/retrieval.rs` (§11).

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::query::{RetrievalLimits, TokenSpend, estimate_tokens};

/// The trace verdict of one fact, from the stored columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Fresh and traceable: the graph can stand behind it.
    Active,
    /// Stored but not (or no longer) trustworthy on its own: review it.
    NeedsReview,
    /// The evidence chain is gone; the fact survives only as history.
    Orphaned,
    /// A newer fact replaced it; kept for lineage, never retrieved as current.
    Superseded,
}

impl Verdict {
    /// Stable wire literal (the tool layer reports these exact strings).
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Active => "active",
            Verdict::NeedsReview => "needs_review",
            Verdict::Orphaned => "orphaned",
            Verdict::Superseded => "superseded",
        }
    }
}

/// Derived state of one evidence line (see the module table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceState {
    Present,
    StaleSource,
    Orphan,
    Missing,
}

impl EvidenceState {
    /// Stable wire literal.
    pub fn as_str(self) -> &'static str {
        match self {
            EvidenceState::Present => "present",
            EvidenceState::StaleSource => "stale_source",
            EvidenceState::Orphan => "orphan",
            EvidenceState::Missing => "missing",
        }
    }
}

/// One evidence line of a traced fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceLine {
    /// Evidence role (`created_by`, `direct`, `corroborative`, ...).
    pub role: String,
    /// `mq_sources.source_type`, or the evidence kind when no source is bound.
    pub source_type: String,
    /// The source row this line cites, when it cites one — the reference the
    /// [`Provenance`] map resolves (a line may carry a reference that does not
    /// resolve, or none at all).
    pub source_id: Option<i64>,
    /// Locator inside the source (line, section, query), when recorded.
    pub locator: Option<String>,
    /// SHA-256 of the proving excerpt (the excerpt itself is never stored).
    pub excerpt_hash: Option<String>,
    pub state: EvidenceState,
}

/// One resolved provenance reference: a cited source id with the uri it
/// resolves to (D28-P1: the reference travels, the content does not).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenanceEntry {
    pub source_id: i64,
    pub uri: String,
    /// What this entry cost, in [`estimate_tokens`] of its uri.
    pub tokens: usize,
}

/// The provenance map of one trace, filled up to its token budget (see the
/// module docs for the three states and why they are separate).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    /// Resolved references, in evidence order.
    pub entries: Vec<ProvenanceEntry>,
    /// References the budget could not carry, in evidence order.
    pub omitted: Vec<i64>,
    /// References whose source row does not exist, in evidence order.
    pub missing: Vec<i64>,
    /// What the map cost, in estimated tokens.
    pub tokens: usize,
    /// `true` exactly when the budget discarded a reference.
    pub truncated: bool,
}

/// One graph edge the fact's subject or object participates in (v1 view of the
/// D4 bridge; the typed bridge table is T9's surface).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeLine {
    pub edge_id: i64,
    /// `mq_edges.relation_type`.
    pub kind: String,
    pub source_node_id: i64,
    pub target_node_id: i64,
    /// Provenance domain (`extracted` / `curated` / `derived`).
    pub provenance: String,
    /// The edge was invalidated: still shown, never silently hidden.
    pub invalidated: bool,
}

/// The full trace of one fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceReport {
    pub fact_id: i64,
    pub predicate: String,
    /// The fact's rendered sentence, when one was captured.
    pub fact_text: Option<String>,
    pub lifecycle_state: String,
    pub derived_freshness: String,
    pub expires_at: Option<String>,
    pub superseded_by: Option<i64>,
    pub recorded_at: String,
    /// Stored WHY fields (capture metadata / downgrade reason / conflict class).
    pub attributes_json: String,
    pub evidences: Vec<EvidenceLine>,
    pub bridge: Vec<BridgeLine>,
    /// Resolved provenance references, budgeted (S2).
    pub provenance: Provenance,
    pub verdict: Verdict,
    /// Stable reason literal for the verdict (`active`, `needs_review`,
    /// `expired`, `orphaned`, `superseded`, `no_evidence`).
    pub reason: &'static str,
}

/// Trace one fact with the configured budgets ([`RetrievalLimits::load`]: the
/// `[retrieval]` section of `$HOME/.mnemora/config.toml`, shipped defaults when
/// absent). Returns `rusqlite::Error::QueryReturnedNoRows` when the id does not
/// exist — an unknown id never produces an invented report.
///
/// Read-only: every value is read from stored columns (D25 traceability, S9
/// "no auto-delete"). The access log is **not** touched: tracing a fact is
/// provenance inspection, not retrieval, and must not masquerade as salience
/// (D27-PA5 counter split).
pub fn trace_fact(conn: &Connection, fact_id: i64) -> rusqlite::Result<TraceReport> {
    trace_fact_with_limits(conn, fact_id, &RetrievalLimits::load())
}

/// [`trace_fact`] with explicit budgets, so a test (or an ablation) never
/// depends on the machine's config.
pub fn trace_fact_with_limits(
    conn: &Connection,
    fact_id: i64,
    limits: &RetrievalLimits,
) -> rusqlite::Result<TraceReport> {
    let fact = conn.query_row(
        "SELECT predicate, fact_text, lifecycle_state, derived_freshness, expires_at,
                superseded_by, recorded_at, attributes_json, scope_id, subject_node_id,
                object_node_id
           FROM mq_facts WHERE id = ?1",
        params![fact_id],
        |row| {
            Ok(FactRow {
                predicate: row.get(0)?,
                fact_text: row.get(1)?,
                lifecycle_state: row.get(2)?,
                derived_freshness: row.get(3)?,
                expires_at: row.get(4)?,
                superseded_by: row.get(5)?,
                recorded_at: row.get(6)?,
                attributes_json: row.get(7)?,
                scope_id: row.get(8)?,
                subject_node_id: row.get(9)?,
                object_node_id: row.get(10)?,
            })
        },
    )?;

    let evidences = read_evidence(conn, fact_id, &fact.derived_freshness)?;
    let bridge = read_bridge(conn, fact.scope_id, fact.subject_node_id, fact.object_node_id)?;
    let provenance = read_provenance(conn, &evidences, limits.provenance_max_tokens)?;
    let (verdict, reason) = verdict(&fact, &evidences);

    Ok(TraceReport {
        fact_id,
        predicate: fact.predicate,
        fact_text: fact.fact_text,
        lifecycle_state: fact.lifecycle_state,
        derived_freshness: fact.derived_freshness,
        expires_at: fact.expires_at,
        superseded_by: fact.superseded_by,
        recorded_at: fact.recorded_at,
        attributes_json: fact.attributes_json,
        evidences,
        bridge,
        provenance,
        verdict,
        reason,
    })
}

/// The fact columns the verdict and the report need.
struct FactRow {
    predicate: String,
    fact_text: Option<String>,
    lifecycle_state: String,
    derived_freshness: String,
    expires_at: Option<String>,
    superseded_by: Option<i64>,
    recorded_at: String,
    attributes_json: String,
    scope_id: i64,
    subject_node_id: i64,
    object_node_id: Option<i64>,
}

/// Read the fact's evidence rows and classify each one (module table).
///
/// The state is computed in SQL so the classification and the data it depends on
/// are read in one pass, and so the rule is inspectable where the joins are.
fn read_evidence(
    conn: &Connection,
    fact_id: i64,
    derived_freshness: &str,
) -> rusqlite::Result<Vec<EvidenceLine>> {
    let mut stmt = conn.prepare(EVIDENCE_SQL)?;
    let rows = stmt.query_map(params![fact_id, derived_freshness], |row| {
        Ok(EvidenceLine {
            role: row.get(0)?,
            source_type: row.get(1)?,
            source_id: row.get(2)?,
            locator: row.get(3)?,
            excerpt_hash: row.get(4)?,
            state: match row.get::<_, i64>(5)? {
                0 => EvidenceState::Present,
                1 => EvidenceState::StaleSource,
                2 => EvidenceState::Orphan,
                _ => EvidenceState::Missing,
            },
        })
    })?;
    rows.collect()
}

/// Resolve the evidence references into a budgeted [`Provenance`] map (S2).
///
/// References are visited in evidence order and each distinct source id once: a
/// referenced id whose row does not exist is `missing` (it costs nothing and is
/// never a budget cut), one that exists but does not fit the budget is
/// `omitted`, and the rest are resolved into `entries`. The budget is spent
/// with the same skip rule as the fact page: an oversized uri steps aside for
/// the shorter references ranked behind it.
fn read_provenance(
    conn: &Connection,
    evidences: &[EvidenceLine],
    max_tokens: usize,
) -> rusqlite::Result<Provenance> {
    let mut seen: BTreeSet<i64> = BTreeSet::new();
    let mut spend = TokenSpend::new(max_tokens);
    let mut map = Provenance::default();
    let mut stmt = conn.prepare_cached("SELECT uri FROM mq_sources WHERE id = ?1")?;
    for line in evidences {
        let Some(source_id) = line.source_id else {
            continue;
        };
        if !seen.insert(source_id) {
            continue;
        }
        let uri: Option<String> = stmt
            .query_row(params![source_id], |row| row.get(0))
            .optional()?;
        let Some(uri) = uri else {
            map.missing.push(source_id);
            continue;
        };
        let cost = estimate_tokens(&uri);
        if !spend.admits(cost) {
            map.omitted.push(source_id);
            continue;
        }
        spend.spend(cost);
        map.entries.push(ProvenanceEntry {
            source_id,
            uri,
            tokens: cost,
        });
    }
    map.tokens = spend.spent();
    map.truncated = !map.omitted.is_empty();
    Ok(map)
}

/// Edges where the fact's subject or object participates, oldest first. A fact
/// with a scalar object only participates through its subject.
fn read_bridge(
    conn: &Connection,
    scope_id: i64,
    subject_node_id: i64,
    object_node_id: Option<i64>,
) -> rusqlite::Result<Vec<BridgeLine>> {
    let mut stmt = conn.prepare(BRIDGE_SQL)?;
    let rows = stmt.query_map(
        params![scope_id, subject_node_id, object_node_id],
        |row| {
            Ok(BridgeLine {
                edge_id: row.get(0)?,
                kind: row.get(1)?,
                source_node_id: row.get(2)?,
                target_node_id: row.get(3)?,
                provenance: row.get(4)?,
                invalidated: row.get::<_, i64>(5)? != 0,
            })
        },
    )?;
    rows.collect()
}

/// Verdict precedence, exactly as documented in the module header.
fn verdict(fact: &FactRow, evidences: &[EvidenceLine]) -> (Verdict, &'static str) {
    let superseded = fact.superseded_by.is_some() || fact.lifecycle_state == "superseded";
    if superseded {
        return (Verdict::Superseded, "superseded");
    }
    if fact.derived_freshness == "orphaned" {
        return (Verdict::Orphaned, "orphaned");
    }
    if evidences.is_empty() {
        return (Verdict::NeedsReview, "no_evidence");
    }
    match fact.derived_freshness.as_str() {
        "expired" => (Verdict::NeedsReview, "expired"),
        "needs_review" => (Verdict::NeedsReview, "needs_review"),
        _ => (Verdict::Active, "active"),
    }
}

/// Evidence rows with their derived state code:
/// `0 = present`, `1 = stale_source`, `2 = orphan`, `3 = missing`.
///
/// `?2` is the fact's `derived_freshness`: a sweep-orphaned fact orphans all of
/// its evidence (the verdict T8 already made about the chain).
const EVIDENCE_SQL: &str = "
SELECT ev.role,
       COALESCE(s.source_type, ev.evidence_kind) AS source_type,
       ev.source_id,
       ev.source_locator,
       ev.excerpt_hash,
       CASE
         WHEN ?2 = 'orphaned' THEN 2
         WHEN ev.episode_ref_id IS NOT NULL
              AND NOT EXISTS (SELECT 1 FROM mq_episode_refs er
                              WHERE CAST(ev.episode_ref_id AS INTEGER) = er.id) THEN 2
         WHEN (ev.source_id IS NOT NULL AND s.id IS NULL)
              OR (ev.source_id IS NULL AND ev.episode_ref_id IS NULL
                  AND ev.source_locator IS NULL) THEN 3
         WHEN s.id IS NOT NULL AND EXISTS (
                SELECT 1 FROM mq_source_versions v
                 WHERE v.source_id = s.id
                   AND COALESCE(v.content_hash, '') <> COALESCE(s.content_hash, '')) THEN 1
         ELSE 0
       END AS state
  FROM mq_fact_evidence ev
  LEFT JOIN mq_sources s ON s.id = ev.source_id
 WHERE ev.fact_id = ?1
 ORDER BY ev.id
";

/// Edges touching the fact's subject or object (`?2`/`?3`; a NULL object folds
/// onto the subject). The scope filter keeps a trace inside the fact's graph.
const BRIDGE_SQL: &str = "
SELECT id, relation_type, source_node_id, target_node_id, provenance,
       (invalidated_at IS NOT NULL) AS invalidated
  FROM mq_edges
 WHERE scope_id = ?1
   AND (source_node_id IN (?2, COALESCE(?3, ?2))
        OR target_node_id IN (?2, COALESCE(?3, ?2)))
 ORDER BY id
";
