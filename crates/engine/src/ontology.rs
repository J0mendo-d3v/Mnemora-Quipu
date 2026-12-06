//! The declared ontology — round v1.8.0, T3 [S6,S7] (`odd/tasks/
//! v18-resolution-kag.md` S6; KAG §5.2 of
//! `docs/review/MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md`).
//!
//! ## What is adopted from KAG §5.2, and what is not
//!
//! KAG's schema-constrained extractor loads a project schema and uses it to
//! narrow what a MODEL may emit (NER, entity standardization, relation and event
//! extraction). There is no model here (D8/D9) and no extractor: the agent authors
//! facts through capture. So the adopted piece is the DECLARATION — a vocabulary of
//! `predicate` and `node_type` terms — and its consequence is a review, not a
//! rejection:
//!
//! > a capture whose predicate or node type is outside the vocabulary is still
//! > written (a novel predicate is exactly the Complementary case:
//! > `lifecycle_state = candidate`), and an `ontology_term` review candidate is
//! > queued. Accepting it DECLARES the term, or records it as a SYNONYM of an
//! > existing one (D15: the human decides which; nothing auto-merges a vocabulary).
//!
//! ## Two modes, and the one the empty case means
//!
//! KAG §5.2's own lesson is that a project needs BOTH: open discovery for new
//! knowledge, typed extraction where a contract exists. That is exactly the rule
//! here:
//!
//! - a kind the vocabulary has **no term** for is OPEN — nothing is declared, so
//!   no capture can be "outside" it. A brand-new store is in this mode;
//! - a kind with at least one declared term is CLOSED — a novel term is outside
//!   and queues a review.
//!
//! The vocabulary is seeded from the graph's own history ([`seed_vocabulary`],
//! run at every store open, idempotent): every predicate `mq_facts` already holds
//! and every `mq_nodes.node_type` already in use. That is what makes the seed
//! honest — it declares what the store already says, and it cannot invent a term.
//! A single-instant seed inside the migration would declare only what existed at
//! upgrade time, which is why the seed lives in the open path instead.
//!
//! ## Determinism
//!
//! Every operation here is a comparison of normalized strings plus an INSERT.
//! There is no similarity score, no threshold and no model (D8): the only way a
//! term enters the vocabulary is the seed, or a reviewer's decision. Terms are
//! stored normalized with [`crate::knowledge::normalize_node_name`] — the same
//! normalization the capture applies to a predicate and the schema applies to a
//! node name — so a lookup is an exact comparison and "Uses" and "uses" are one
//! term.
//!
//! ## Queue hygiene
//!
//! One open candidate per `(scope, kind, term)`: a second capture of the same
//! undeclared term reuses the pending proposal instead of queueing another, so a
//! corpus-wide novel predicate costs a reviewer one decision, not one per fact.

use rusqlite::{Connection, OptionalExtension, params};
use ureq::serde_json::Value as Json;

use crate::knowledge::normalize_node_name;
use crate::scope::ScopeId;
use crate::store::freshness::{
    self, CandidateKind, CandidateProvenance, Decision, NewCandidate, ReviewCandidate,
};

/// The two vocabularies (migration 020 CHECK list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKind {
    /// `mq_facts.predicate`.
    Predicate,
    /// `mq_nodes.node_type`.
    NodeType,
}

impl TermKind {
    /// Database literal of the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            TermKind::Predicate => "predicate",
            TermKind::NodeType => "node_type",
        }
    }

    /// The kind of a stored literal, or `None` for anything outside the domain.
    pub fn from_str(raw: &str) -> Option<TermKind> {
        match raw {
            "predicate" => Some(TermKind::Predicate),
            "node_type" => Some(TermKind::NodeType),
            _ => None,
        }
    }
}

/// One declared term (migration 020).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredTerm {
    pub id: i64,
    pub kind: String,
    pub term: String,
    /// `seed` (the open-time seed), `capture` (reserved) or `review`.
    pub declared_by: String,
    /// The term this one is declared to mean, when it is a synonym.
    pub synonym_of: Option<i64>,
}

/// One term a capture used that its vocabulary does not declare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutsideTerm {
    pub kind: TermKind,
    /// The normalized term.
    pub term: String,
}

/// Why the capture-time check could not run, or what it refused to accept.
#[derive(Debug, thiserror::Error)]
pub enum OntologyError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] crate::store::StoreError),
    #[error("ontology candidate {0} is not an ontology_term candidate")]
    NotAnOntologyCandidate(i64),
    #[error("ontology candidate {0} does not name a term and a term kind")]
    MalformedPayload(i64),
    #[error(
        "synonym target {0:?} is not a declared {1} term; a synonym names an existing term or it is not a synonym"
    )]
    UnknownSynonym(String, &'static str),
}

/// The declared vocabulary, ordered by kind then term (deterministic).
pub fn vocabulary(conn: &Connection) -> rusqlite::Result<Vec<DeclaredTerm>> {
    let mut statement = conn.prepare(
        "SELECT id, kind, term, declared_by, synonym_of
           FROM mq_ontology_terms ORDER BY kind, term",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(DeclaredTerm {
            id: row.get(0)?,
            kind: row.get(1)?,
            term: row.get(2)?,
            declared_by: row.get(3)?,
            synonym_of: row.get(4)?,
        })
    })?;
    rows.collect()
}

/// Declare the terms the graph already uses, and change nothing it already
/// declared (`INSERT OR IGNORE`, so a reviewer's synonym is never overwritten by
/// a seed).
///
/// Idempotent and deterministic: two opens of the same store declare the same set.
/// Called by [`crate::store::Store::open`] right after the migrations, which is
/// what makes "seeded from the predicates already present" true at every start
/// instead of only at the upgrade instant.
pub fn seed_vocabulary(conn: &Connection) -> rusqlite::Result<usize> {
    let predicates = conn.execute(
        "INSERT OR IGNORE INTO mq_ontology_terms (kind, term, declared_by)
             SELECT 'predicate', lower(trim(predicate)), 'seed'
               FROM mq_facts
              GROUP BY lower(trim(predicate))
             HAVING length(trim(predicate)) > 0",
        [],
    )?;
    let node_types = conn.execute(
        "INSERT OR IGNORE INTO mq_ontology_terms (kind, term, declared_by)
             SELECT 'node_type', lower(trim(node_type)), 'seed'
               FROM mq_nodes
              GROUP BY lower(trim(node_type))
             HAVING length(trim(node_type)) > 0",
        [],
    )?;
    Ok(predicates + node_types)
}

/// The capture-time schema check: the terms this capture uses that their
/// vocabulary does not declare, in a fixed order (predicate, then node types).
///
/// An open kind contributes nothing (module docs). Each returned term is
/// normalized, so the review payload and the later declaration agree.
pub fn outside_vocabulary(
    conn: &Connection,
    predicate: &str,
    node_types: &[&str],
) -> rusqlite::Result<Vec<OutsideTerm>> {
    let terms = vocabulary(conn)?;
    let mut outside = Vec::new();
    let predicate = normalize_node_name(predicate);
    if !predicate.is_empty()
        && terms.iter().any(|term| term.kind == TermKind::Predicate.as_str())
        && !terms
            .iter()
            .any(|term| term.kind == TermKind::Predicate.as_str() && term.term == predicate)
    {
        outside.push(OutsideTerm {
            kind: TermKind::Predicate,
            term: predicate,
        });
    }
    let mut seen = Vec::new();
    for node_type in node_types {
        let normalized = normalize_node_name(node_type);
        if normalized.is_empty() || seen.contains(&normalized) {
            continue;
        }
        seen.push(normalized.clone());
        if !terms.iter().any(|term| term.kind == TermKind::NodeType.as_str()) {
            continue;
        }
        if !terms
            .iter()
            .any(|term| term.kind == TermKind::NodeType.as_str() && term.term == normalized)
        {
            outside.push(OutsideTerm {
                kind: TermKind::NodeType,
                term: normalized,
            });
        }
    }
    Ok(outside)
}

/// Queue one `ontology_term` candidate per outside term, reusing an already
/// pending proposal for the same `(scope, kind, term)` so one novel term costs one
/// decision (module docs). Returns the candidate ids this call queued (an empty
/// vector when every term was already waiting).
pub fn queue_outside_terms(
    conn: &Connection,
    scope: &ScopeId,
    fact_id: i64,
    outside: &[OutsideTerm],
) -> rusqlite::Result<Vec<i64>> {
    let mut queued = Vec::new();
    for term in outside {
        if pending_candidate(conn, scope, term)?.is_some() {
            continue;
        }
        let payload = format!(
            "{{\"fact_id\":{fact_id},\"term_kind\":{},\"term\":{}}}",
            crate::knowledge::json_string(term.kind.as_str()),
            crate::knowledge::json_string(&term.term)
        );
        let candidate = freshness::propose_review_candidate(
            conn,
            scope,
            &NewCandidate {
                kind: CandidateKind::OntologyTerm,
                provenance: CandidateProvenance::Deterministic,
                payload_json: &payload,
                proposed_a: Some(&term.term),
                proposed_b: None,
                reason: Some("outside_declared_vocabulary"),
            },
        )?;
        queued.push(candidate.id);
    }
    Ok(queued)
}

/// The pending `ontology_term` candidate of one scope naming the same
/// `(kind, term)`, if any — the queue-hygiene lookup.
fn pending_candidate(
    conn: &Connection,
    scope: &ScopeId,
    term: &OutsideTerm,
) -> rusqlite::Result<Option<i64>> {
    let mut statement = conn.prepare(
        "SELECT id, payload_json FROM mq_review_candidates
          WHERE scope_id = ?1 AND kind = ?2 AND status = 'pending'
          ORDER BY id",
    )?;
    let rows = statement.query_map(
        params![scope.to_string(), CandidateKind::OntologyTerm.as_str()],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    )?;
    for row in rows {
        let (id, payload_json) = row?;
        if payload_names(&payload_json, term) {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Does one proposal payload name exactly this `(kind, term)`?
fn payload_names(payload_json: &str, term: &OutsideTerm) -> bool {
    let Ok(payload) = ureq::serde_json::from_str::<Json>(payload_json) else {
        return false;
    };
    payload.get("term").and_then(Json::as_str) == Some(term.term.as_str())
        && payload.get("term_kind").and_then(Json::as_str) == Some(term.kind.as_str())
}

/// Declare one term. A term already declared is left exactly as it was (the
/// declaration is idempotent), and `synonym_of` names the term this one means —
/// which must itself be declared, or the call is refused rather than guessed.
pub fn declare(
    conn: &Connection,
    kind: TermKind,
    term: &str,
    declared_by: &str,
    synonym_of: Option<&str>,
) -> Result<i64, OntologyError> {
    let term = normalize_node_name(term);
    let synonym_id = match synonym_of {
        Some(target) => {
            let target = normalize_node_name(target);
            let found: Option<i64> = conn
                .query_row(
                    "SELECT id FROM mq_ontology_terms WHERE kind = ?1 AND term = ?2",
                    params![kind.as_str(), target],
                    |row| row.get(0),
                )
                .optional()?;
            Some(
                found.ok_or_else(|| OntologyError::UnknownSynonym(target, kind.as_str()))?,
            )
        }
        None => None,
    };
    conn.execute(
        "INSERT OR IGNORE INTO mq_ontology_terms (kind, term, declared_by, synonym_of)
         VALUES (?1, ?2, ?3, ?4)",
        params![kind.as_str(), term, declared_by, synonym_id],
    )?;
    let id: i64 = conn.query_row(
        "SELECT id FROM mq_ontology_terms WHERE kind = ?1 AND term = ?2",
        params![kind.as_str(), term],
        |row| row.get(0),
    )?;
    Ok(id)
}

/// Decide one `ontology_term` candidate.
///
/// `Approve` declares the term — as a new term when `synonym_of` is absent, or as
/// a declared synonym of the existing term it names. `Reject` and `Dismiss` leave
/// the vocabulary untouched: a rejected proposal is a note about the proposal, not
/// a declaration. The candidate stamp is [`freshness::decide_candidate`]'s, so the
/// queue behaves exactly like every other kind (last decision wins).
pub fn decide(
    conn: &Connection,
    candidate_id: i64,
    decision: Decision,
    decided_by: &str,
    synonym_of: Option<&str>,
) -> Result<ReviewCandidate, OntologyError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT kind, payload_json FROM mq_review_candidates WHERE id = ?1",
            params![candidate_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((kind, payload_json)) = row else {
        return Err(OntologyError::Sqlite(rusqlite::Error::QueryReturnedNoRows));
    };
    if kind != CandidateKind::OntologyTerm.as_str() {
        return Err(OntologyError::NotAnOntologyCandidate(candidate_id));
    }
    if decision == Decision::Approve {
        let (term_kind, term) =
            payload_term(&payload_json).ok_or(OntologyError::MalformedPayload(candidate_id))?;
        declare(conn, term_kind, &term, "review", synonym_of)?;
    }
    Ok(freshness::decide_candidate(
        conn,
        candidate_id,
        decision,
        decided_by,
    )?)
}

/// The `(kind, term)` an ontology proposal names.
fn payload_term(payload_json: &str) -> Option<(TermKind, String)> {
    let payload: Json = ureq::serde_json::from_str(payload_json).ok()?;
    let kind = TermKind::from_str(payload.get("term_kind")?.as_str()?)?;
    Some((kind, payload.get("term")?.as_str()?.to_owned()))
}

/// Whether a term is declared for one kind (the reader a diagnostic uses).
pub fn is_declared(conn: &Connection, kind: TermKind, term: &str) -> rusqlite::Result<bool> {
    let declared: i64 = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM mq_ontology_terms WHERE kind = ?1 AND term = ?2)",
        params![kind.as_str(), normalize_node_name(term)],
        |row| row.get(0),
    )?;
    Ok(declared != 0)
}
