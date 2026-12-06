//! Curated knowledge builder — F2, task T4 [S1,S3,S4] (decisions D9, D24, D25,
//! D27).
//!
//! The agent authors knowledge; this module is the typed capture API over the
//! F1 store. There is no LLM anywhere (D9): every identity, dedupe and
//! conflict decision below is deterministic and reproducible from stored data.
//!
//! ## Entities ([`upsert_node`])
//!
//! Identity precedence, first hit wins:
//!
//! 1. **explicit id** — the caller's node id is strong identity: the existing
//!    row is updated in place (never silently re-created);
//! 2. **normalized name** — [`normalize_node_name`] exact match inside the
//!    scope is the same entity;
//! 3. **alias** — a `mq_aliases` normalized alias match is the same entity;
//! 4. **ambiguous** — a name resolving to several nodes is a broken invariant
//!    (migration 004 makes `(scope, node_type, normalized_name)` UNIQUE), so it
//!    fails closed with [`KnowledgeError::AmbiguousNodeName`] instead of
//!    guessing (D8/D13: deterministic resolution, ambiguity is never merged
//!    automatically);
//! 5. **create** — otherwise a node is inserted and its canonical name is
//!    recorded as a `canonical` alias row.
//!
//! ## Facts ([`capture_fact`])
//!
//! - Idempotency: a caller-supplied `operation_id` becomes
//!   `sha256(operation_id)` in `mq_facts.operation_fp` (UNIQUE partial index per
//!   scope). Replaying the same operation with the same payload returns the
//!   stored fact without writing; reusing the id with a different payload is
//!   [`KnowledgeError::OperationConflict`] (Engram pattern).
//! - Content dedupe: without an operation id, `sha256(subject + predicate +
//!   object + fact_text)` in `mq_facts.content_fp` identifies an active fact
//!   that already says the same thing; the capture dedupes onto it and bumps
//!   `occurrence_count` (the PA5 evidence-merge counter, never the access log).
//! - Freshness (D25): new facts enter `lifecycle_state = 'candidate'`,
//!   `derived_freshness = 'active'`, `recorded_at = now`, `valid_from = now`
//!   unless provided; access columns stay untouched. Declared expiry is
//!   propagated in the same transaction ([`propagate_declared_expiry`]: a past
//!   `expires_at` becomes `expired`, never deleted). A capture-time check
//!   ([`is_node_drifted`], D27-PA2) downgrades a capture anchored on drifted
//!   knowledge to `needs_review` with `attributes_json.reason = 'anchor_stale'`.
//!   Without `mq_files` (T5) drift is derived from the facts already stored:
//!   any non-invalidated fact with `derived_freshness IN ('needs_review',
//!   'orphaned', 'expired')` marks its subject/object node as drifted. When T5
//!   lands, `mq_files` content/commit drift joins this same predicate.
//! - Conflicts are classified deterministically ([`ConflictClass`]) against the
//!   stored facts for the same subject+predicate: identical content is a
//!   `Duplicate`; the same object with new evidence `Supporting`; a new pair is
//!   `Complementary`; a differing object is `Contradictory` (the new fact is
//!   stored `disputed` + a typed `fact_revalidation` review candidate, D11: a
//!   human decides) or `Uncertain` when the stored claims already disagree; an
//!   explicit caller `supersedes` is `Superseding` (old row sealed as
//!   `superseded` with `superseded_by` + `invalidated_at`, replacement lands
//!   `validated`/`active`). No conflict class deletes or rewrites history.
//! - Evidence: each [`EvidenceRef`] resolves an `mq_sources` row (dedupe by
//!   scope+type+uri+content_hash), then an `mq_fact_evidence` row whose role is
//!   `created_by` for the primary ref and `corroborative` for the rest; the
//!   excerpt is stored as its SHA-256 (`excerpt_hash`). An `episode_ref_id`
//!   must name an `mq_episode_refs` row of this scope and is stored in the
//!   TEXT `episode_ref_id` column (T3 kept it TEXT until the T8 Engram reader
//!   wires the engram observation id).
//! - Co-occurrence (round `cooccurrence-seq4`, S1): a fact whose subject and
//!   object are both resolved entity nodes also increments that pair in
//!   `mq_entity_cooccurrence` ([`crate::store::cooccurrence`]) — once per fact,
//!   unordered, and only from the insert itself, so a replayed or deduped
//!   capture cannot double-count. It is an exploration structure, never a
//!   ranking input (the retrieval pipeline does not read it).
//!
//! ## Batched writes ([`plan_batch`])
//!
//! A batch (the daemon's `/capture` with several `anchors`) is gated by a
//! per-item verdict at the boundary (S1 of the hindsight adoption round 2,
//! HSI-011/012/013): [`plan_batch`] resolves one [`MemoryReview`] per item and
//! the batch's intra-batch references into a [`BatchPlan`]. Its two rules are
//! the whole contract:
//!
//! - a wrong number of verdicts — or a duplicate or out-of-range index — is a
//!   [`BatchError`], never "accept everything" (the caller writes nothing);
//! - a reference to a rejected item is **dropped**, and one to a kept item lands
//!   on that item (written before its referrer): a reference is never
//!   re-pointed at a surviving neighbour by position.
//!
//! Every helper takes `&rusqlite::Connection`, so it composes inside
//! [`crate::store::Store::write_knowledge`] (a `Transaction` derefs to the
//! connection) and keeps the one-writer `BEGIN IMMEDIATE` discipline (D18).
//!
//! RED STEP (done): the API shapes below first shipped with bodies returning
//! `rusqlite::Error::InvalidQuery`, so `tests/knowledge.rs` observed 0/11
//! passing (InvalidQuery stubs plus schema_version 3 ≠ 4) before these
//! implementations landed.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::scope::ScopeId;
use crate::scope::sha256;
use crate::store::StoreError;
use crate::store::freshness::{
    CandidateKind, CandidateProvenance, NewCandidate, increment_occurrence,
    propose_review_candidate,
};
use crate::store::scope_bindings::ensure_scope;

/// Deterministic capture failure (no guessing, fail closed).
#[derive(Debug, thiserror::Error)]
pub enum KnowledgeError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error(
        "operation id {operation_id:?} is already bound to a different payload (fact {existing_fact_id}); operation ids are idempotency keys and are never reused"
    )]
    OperationConflict {
        operation_id: String,
        existing_fact_id: i64,
    },
    #[error("node {0} does not exist")]
    NodeNotFound(i64),
    #[error("node {0} is not visible in this scope")]
    NodeNotInScope(i64),
    #[error(
        "node name {normalized_name:?} resolves to several nodes in scope ({node_ids:?}); deterministic resolution refuses to guess"
    )]
    AmbiguousNodeName {
        normalized_name: String,
        node_ids: Vec<i64>,
    },
    #[error("supersede target fact {0} does not exist in this scope")]
    FactNotFound(i64),
    #[error("supersede target fact {0} is not visible in this scope")]
    FactNotInScope(i64),
    #[error("episode ref {0} does not exist in this scope")]
    EpisodeRefNotInScope(i64),
    #[error(
        "code symbol {reference} does not exist in this scope; a code symbol reference is never resolved to a placeholder"
    )]
    CodeSymbolNotFound { reference: String },
}

/// One reviewer verdict on one item of a batch write (RE doc §6.2
/// `MemoryReview`; S1 of the hindsight adoption round 2).
///
/// The verdict is **per item**, never per batch, and it is explicitly
/// index-tagged: `index` names the batch position the verdict is about, so the
/// caller's answer never depends on the order the verdicts arrived in. The
/// shape is an irreducible boolean on purpose — the enrichment Hindsight allows
/// would be a field a reviewer could rewrite, and this write path has none the
/// reviewer is allowed to author (D9: the capturing agent writes the text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryReview {
    /// Batch position this verdict is about (0-based, the item index).
    pub index: usize,
    /// `false` rejects the item: it is not written, and nothing it referred to
    /// is re-pointed at a neighbour.
    pub keep: bool,
}

/// One intra-batch reference: `item` supersedes `target`, both named by their
/// position in the same batch.
///
/// This is the causal reference the validator has to remap (RE doc §6.2: "a
/// relation to a rejected target must disappear rather than silently pointing
/// at the next surviving fact"): a batch may capture a correction together with
/// the assertion it replaces, and the replacement is named by *position*, not
/// by an id that does not exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchReference {
    pub item: usize,
    pub target: usize,
}

/// Where a kept item's intra-batch reference landed once the verdicts are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupersedeRef {
    /// The referenced item was kept: it is written first and its fact id is the
    /// supersede target.
    Kept(usize),
    /// The referenced item was rejected: the reference is dropped, never
    /// re-pointed at the positionally next surviving item.
    Dropped(usize),
}

/// A batch whose per-item verdicts and intra-batch references do not form one
/// coherent write. Every variant means the same thing at the boundary: an
/// error the caller can read, and **zero** writes (S1/HSI-012 — the
/// "accept everything on a mismatch" outcome is what this contract refuses).
#[derive(Debug, thiserror::Error)]
pub enum BatchError {
    #[error(
        "the batch has {items} item(s) but {verdicts} verdict(s): a write boundary needs one verdict per item, or none at all — it never accepts a batch because the count did not match"
    )]
    VerdictCountMismatch { items: usize, verdicts: usize },
    #[error("verdict index {index} is out of range for a batch of {items} item(s)")]
    VerdictIndexOutOfRange { index: usize, items: usize },
    #[error("verdict index {index} appears more than once")]
    DuplicateVerdictIndex { index: usize },
    #[error("supersede reference from item {item} names item {target}, out of range for a batch of {items} item(s)")]
    ReferenceOutOfRange {
        item: usize,
        target: usize,
        items: usize,
    },
    #[error("item {item} cannot supersede itself")]
    ReferenceToSelf { item: usize },
    #[error("item {item} carries more than one supersede reference; a batch item replaces at most one")]
    DuplicateReference { item: usize },
    #[error(
        "supersede references among the kept items form a cycle ({items:?}); a batch cannot replace its own items in a loop"
    )]
    ReferenceCycle { items: Vec<usize> },
}

/// What the write boundary must do with one batch (S1): the resolved verdicts,
/// the order the kept items can be written in, and where every intra-batch
/// reference landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchPlan {
    /// One verdict per item, in item order.
    pub reviews: Vec<MemoryReview>,
    /// Kept items in an order that always writes a supersede target before the
    /// item that replaces it.
    pub write_order: Vec<usize>,
    /// Per item (indexed by item): the reference and its disposition, `None`
    /// when the item carries no reference or was itself rejected.
    pub supersedes: Vec<Option<SupersedeRef>>,
}

/// Resolve a batch's verdicts and references into a plan the writer can
/// execute (S1, HSI-011/012/013).
///
/// `verdicts = None` keeps every item (Hindsight's "None means keep
/// everything"); `Some` must carry exactly one verdict per item.
pub fn plan_batch(
    items: usize,
    verdicts: Option<&[MemoryReview]>,
    references: &[BatchReference],
) -> Result<BatchPlan, BatchError> {
    let reviews = resolve_reviews(items, verdicts)?;

    // One reference per item at most, every index inside the batch, and never
    // an item replacing itself: the shape is checked before any disposition.
    let mut target_of: Vec<Option<usize>> = vec![None; items];
    for reference in references {
        let (item, target) = (reference.item, reference.target);
        if item >= items || target >= items {
            return Err(BatchError::ReferenceOutOfRange { item, target, items });
        }
        if item == target {
            return Err(BatchError::ReferenceToSelf { item });
        }
        if target_of[item].is_some() {
            return Err(BatchError::DuplicateReference { item });
        }
        target_of[item] = Some(target);
    }

    // Disposition: a reference either lands on the kept item it named, or it
    // is dropped because that item was rejected. It is never re-pointed at a
    // surviving neighbour by position (HSI-013).
    let mut supersedes: Vec<Option<SupersedeRef>> = vec![None; items];
    for (item, target) in target_of.iter().enumerate() {
        let (true, Some(target)) = (reviews[item].keep, *target) else {
            continue;
        };
        supersedes[item] = Some(if reviews[target].keep {
            SupersedeRef::Kept(target)
        } else {
            SupersedeRef::Dropped(target)
        });
    }

    // Write order: every kept item after the kept item it replaces. A cycle
    // among kept items has no such order, so it is a refusal, not a guess.
    let mut order = Vec::with_capacity(items);
    let mut state = vec![VisitState::New; items];
    let mut path = Vec::new();
    for (item, review) in reviews.iter().enumerate() {
        if review.keep {
            visit_batch_item(item, &supersedes, &mut state, &mut order, &mut path)?;
        }
    }

    Ok(BatchPlan {
        reviews,
        write_order: order,
        supersedes,
    })
}

/// Resolve the caller's per-item verdicts into one review per item, or refuse.
///
/// `None` keeps everything (Hindsight's "None means keep everything"); a list
/// must be exactly as long as the batch and cover every position once — a
/// wrong-length answer is a bug on the caller's side, never a licence to accept
/// the batch (HSI-012).
pub fn resolve_reviews(
    items: usize,
    verdicts: Option<&[MemoryReview]>,
) -> Result<Vec<MemoryReview>, BatchError> {
    let Some(verdicts) = verdicts else {
        return Ok((0..items)
            .map(|index| MemoryReview { index, keep: true })
            .collect());
    };
    if verdicts.len() != items {
        return Err(BatchError::VerdictCountMismatch {
            items,
            verdicts: verdicts.len(),
        });
    }
    let mut resolved: Vec<Option<MemoryReview>> = vec![None; items];
    for verdict in verdicts {
        if verdict.index >= items {
            return Err(BatchError::VerdictIndexOutOfRange {
                index: verdict.index,
                items,
            });
        }
        if resolved[verdict.index].is_some() {
            return Err(BatchError::DuplicateVerdictIndex {
                index: verdict.index,
            });
        }
        resolved[verdict.index] = Some(*verdict);
    }
    Ok(resolved
        .into_iter()
        .map(|review| {
            review.expect("in-range, duplicate-free verdicts of batch length cover every item")
        })
        .collect())
}

/// Visit state of one item while the write order is derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    New,
    OnPath,
    Done,
}

/// Depth-first write order: a supersede target is emitted before the item that
/// replaces it, and a cycle on the current path is refused.
fn visit_batch_item(
    item: usize,
    supersedes: &[Option<SupersedeRef>],
    state: &mut [VisitState],
    order: &mut Vec<usize>,
    path: &mut Vec<usize>,
) -> Result<(), BatchError> {
    match state[item] {
        VisitState::Done => return Ok(()),
        VisitState::OnPath => {
            let start = path.iter().position(|seen| *seen == item).unwrap_or(0);
            return Err(BatchError::ReferenceCycle {
                items: path[start..].to_vec(),
            });
        }
        VisitState::New => {}
    }
    state[item] = VisitState::OnPath;
    path.push(item);
    if let Some(SupersedeRef::Kept(target)) = supersedes[item] {
        visit_batch_item(target, supersedes, state, order, path)?;
    }
    path.pop();
    state[item] = VisitState::Done;
    order.push(item);
    Ok(())
}

/// Which identity rule resolved a node ([`upsert_node`] precedence).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityMatch {
    /// Explicit caller id (strong identity).
    ExplicitId,
    /// Normalized canonical-name exact match.
    NormalizedName,
    /// `mq_aliases` normalized alias match.
    Alias,
    /// No match: a new node row was created.
    Created,
}

/// Curated node input ([`upsert_node`]).
#[derive(Debug, Clone)]
pub struct NewNode<'a> {
    /// Explicit node id: strong identity, updates that row in place.
    pub node_id: Option<i64>,
    /// Node type label (part of the migration-004 uniqueness key).
    pub node_type: &'a str,
    /// Human-readable canonical name (stored trimmed, case preserved).
    pub canonical_name: &'a str,
    /// Opaque JSON attributes; `None` keeps the stored value on an update and
    /// defaults to `{}` on create.
    pub attributes_json: Option<&'a str>,
}

/// Result of [`upsert_node`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeUpsert {
    pub node_id: i64,
    pub created: bool,
    pub matched_by: IdentityMatch,
}

/// One fact object: either an existing node (identity by id) or a scalar value
/// (identity by normalized text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactObject<'a> {
    Node(i64),
    Value(&'a str),
}

/// One provenance reference bound to a fact (S9 traceability).
#[derive(Debug, Clone)]
pub struct EvidenceRef<'a> {
    /// Source type (`file`, `doc`, `episode`, ...); also the evidence kind.
    pub source_type: &'a str,
    /// Source URI or external reference.
    pub uri: &'a str,
    /// Locator inside the source (line, section, query).
    pub locator: Option<&'a str>,
    /// Excerpt proving the fact; stored only as its SHA-256 hash.
    pub excerpt: Option<&'a str>,
    /// Caller-computed content hash of the source, when known.
    pub content_hash: Option<&'a str>,
    /// `mq_episode_refs.id` this evidence belongs to, when it is an episode.
    pub episode_ref_id: Option<i64>,
}

/// Curated fact input ([`capture_fact`]) with the What/Why/Where capture
/// metadata of D9/S12.
#[derive(Debug, Clone)]
pub struct CuratedFact<'a> {
    pub subject_node_id: i64,
    pub predicate: &'a str,
    pub object: FactObject<'a>,
    /// Natural-language rendering of the assertion.
    pub fact_text: Option<&'a str>,
    pub confidence: f64,
    pub evidence: Vec<EvidenceRef<'a>>,
    /// Curated What.
    pub what: Option<&'a str>,
    /// Curated Why.
    pub why: Option<&'a str>,
    /// Curated Where.
    pub where_text: Option<&'a str>,
    /// Bitemporal validity start; defaults to `recorded_at` (now).
    pub valid_from: Option<&'a str>,
    /// Declared expiry (D25 `declared_expiry`), when the caller knows it.
    pub expires_at: Option<&'a str>,
    /// Idempotency key (Engram pattern); see the module docs.
    pub operation_id: Option<&'a str>,
    /// Explicit caller decision to replace an existing fact (sealed, never
    /// deleted).
    pub supersedes: Option<i64>,
}

/// Deterministic conflict classification of one capture against stored facts
/// for the same subject+predicate (Graphiti pattern, D11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictClass {
    /// The same assertion is already stored (content fingerprint, or an
    /// operation-id replay); no new row.
    Duplicate,
    /// Same object, new evidence: the stored fact gains the evidence.
    Supporting,
    /// A new assertion that does not collide with stored facts.
    Complementary,
    /// A differing object: stored `disputed`, queued for human review.
    Contradictory,
    /// The caller replaced a stored fact; the old row is sealed as history.
    Superseding,
    /// The stored claims already disagree; stored as an unresolved candidate.
    Uncertain,
}

impl ConflictClass {
    /// Stable literal used in `attributes_json` review payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            ConflictClass::Duplicate => "duplicate",
            ConflictClass::Supporting => "supporting",
            ConflictClass::Complementary => "complementary",
            ConflictClass::Contradictory => "contradictory",
            ConflictClass::Superseding => "superseding",
            ConflictClass::Uncertain => "uncertain",
        }
    }
}

/// Outcome of [`capture_fact`] as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureResult {
    pub fact_id: i64,
    pub class: ConflictClass,
    /// `false` when the capture deduped onto an existing fact.
    pub created: bool,
    pub lifecycle_state: String,
    pub derived_freshness: String,
    /// PA5 evidence-merge counter of the returned fact.
    pub occurrence_count: i64,
    /// `mq_review_candidates.id` queued by a conflict, when any.
    pub review_candidate_id: Option<i64>,
    /// `ontology_term` candidates this capture queued (round v1.8.0, S6): the
    /// predicate or node types the declared vocabulary does not hold. Empty for
    /// an in-vocabulary capture, which is what keeps every existing pin green.
    pub ontology_candidate_ids: Vec<i64>,
}

/// Canonical node-name form: lowercased, trimmed, internal whitespace runs
/// collapsed to one space. The same normalization canonicalizes predicates and
/// scalar fact objects, so comparisons are deterministic.
pub fn normalize_node_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    out
}

/// The write-boundary redaction rule this engine shares between its writers
/// (S3 of `odd/tasks/incident-ledger.md`; the contract `docs/engram-inventory.md`
/// §3 records as E21): every declared-private span is replaced by
/// `[REDACTED]` **before** a value is stored, and an unterminated `<private>`
/// redacts the rest of the text (fail closed — what the caller marked private
/// never leaks because the closing tag was forgotten).
///
/// It is deliberately the WHOLE rule: deterministic, no heuristics, no guess at
/// what "looks like" a secret. A value the caller did not declare private is
/// stored as typed (D8: a stored word is evidence, not an inference), which is
/// also why the tags are matched case-insensitively but nothing else is.
///
/// One home, by design: the incident ledger applies it at its insert today, and
/// the capture boundary applies the same function when that stage opens, so no
/// adapter can be stricter or looser than the store itself.
pub fn redact_declared_private(text: &str) -> String {
    const OPEN: &str = "<private>";
    const CLOSE: &str = "</private>";
    const MARKER: &str = "[REDACTED]";

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = find_ascii_tag(rest, OPEN) {
        out.push_str(&rest[..start]);
        out.push_str(MARKER);
        let after_open = &rest[start + OPEN.len()..];
        let Some(end) = find_ascii_tag(after_open, CLOSE) else {
            // No closing tag: everything after the opening one was declared
            // private, so it is redacted rather than stored.
            return out;
        };
        rest = &after_open[end + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

/// Byte offset of a lowercase-ASCII tag in `haystack`, matched
/// case-insensitively. `to_ascii_lowercase` only rewrites ASCII bytes, so the
/// lowercase copy keeps every byte offset of the original — the slice returned
/// is always on a UTF-8 boundary of `haystack`.
fn find_ascii_tag(haystack: &str, tag: &str) -> Option<usize> {
    haystack.to_ascii_lowercase().find(tag)
}

/// Resolve-or-create the node for `node` following the identity precedence in
/// the module docs; the winning existing row is updated in place (attrs only
/// when provided) and normalized to `status = 'active'`.
pub fn upsert_node(
    conn: &Connection,
    scope: &ScopeId,
    node: &NewNode<'_>,
) -> Result<NodeUpsert, KnowledgeError> {
    let scope_row = ensure_scope(conn, scope)?;
    let canonical = node.canonical_name.trim();
    let normalized = normalize_node_name(canonical);

    // Rule (a): explicit id is strong identity.
    if let Some(node_id) = node.node_id {
        require_node_in_scope(conn, scope_row, node_id)?;
        update_node(conn, node_id, canonical, &normalized, node.attributes_json)?;
        return Ok(NodeUpsert {
            node_id,
            created: false,
            matched_by: IdentityMatch::ExplicitId,
        });
    }

    // Rule (b): normalized-name identity inside the scope.
    let by_name: Vec<i64> = conn
        .prepare(
            "SELECT id FROM mq_nodes WHERE scope_id = ?1 AND normalized_name = ?2 ORDER BY id",
        )?
        .query_map(params![scope_row, normalized], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match by_name.as_slice() {
        [node_id] => {
            update_node(conn, *node_id, canonical, &normalized, node.attributes_json)?;
            return Ok(NodeUpsert {
                node_id: *node_id,
                created: false,
                matched_by: IdentityMatch::NormalizedName,
            });
        }
        [] => {}
        _ => {
            return Err(KnowledgeError::AmbiguousNodeName {
                normalized_name: normalized,
                node_ids: by_name,
            });
        }
    }

    // Rule (c): alias identity.
    let by_alias: Vec<i64> = conn
        .prepare(
            "SELECT DISTINCT n.id
             FROM mq_aliases a JOIN mq_nodes n ON n.id = a.node_id
             WHERE a.scope_id = ?1 AND a.normalized_alias = ?2
             ORDER BY n.id",
        )?
        .query_map(params![scope_row, normalized], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    match by_alias.as_slice() {
        [node_id] => {
            update_node(conn, *node_id, canonical, &normalized, node.attributes_json)?;
            return Ok(NodeUpsert {
                node_id: *node_id,
                created: false,
                matched_by: IdentityMatch::Alias,
            });
        }
        [] => {}
        _ => {
            return Err(KnowledgeError::AmbiguousNodeName {
                normalized_name: normalized,
                node_ids: by_alias,
            });
        }
    }

    // Rule (e): genuinely new entity; record the canonical alias with it.
    conn.execute(
        "INSERT INTO mq_nodes
             (scope_id, node_type, canonical_name, normalized_name, attributes_json)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            scope_row,
            node.node_type,
            canonical,
            normalized,
            node.attributes_json.unwrap_or("{}")
        ],
    )?;
    let node_id = conn.last_insert_rowid();
    record_alias(conn, scope, node_id, canonical, "canonical")?;
    Ok(NodeUpsert {
        node_id,
        created: true,
        matched_by: IdentityMatch::Created,
    })
}

/// Record one alias for `node_id` (normalized like every other name). Repeated
/// aliases are idempotent; the node must be visible in `scope`.
pub fn record_alias(
    conn: &Connection,
    scope: &ScopeId,
    node_id: i64,
    alias: &str,
    kind: &str,
) -> Result<(), KnowledgeError> {
    let scope_row = ensure_scope(conn, scope)?;
    require_node_in_scope(conn, scope_row, node_id)?;
    conn.execute(
        "INSERT OR IGNORE INTO mq_aliases (scope_id, node_id, normalized_alias, kind)
         VALUES (?1, ?2, ?3, ?4)",
        params![scope_row, node_id, normalize_node_name(alias), kind],
    )?;
    Ok(())
}

/// Capture-time freshness check (D27-PA2, D25): a node is *drifted* when it
/// anchors a non-invalidated stored fact whose derived freshness is
/// `needs_review`, `orphaned` or `expired`. Read-only; T5 extends the same
/// predicate with `mq_files` content/commit drift.
pub fn is_node_drifted(conn: &Connection, node_id: i64) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM mq_facts
             WHERE (subject_node_id = ?1 OR object_node_id = ?1)
               AND derived_freshness IN ('needs_review','orphaned','expired')
               AND invalidated_at IS NULL
               AND lifecycle_state <> 'superseded'
         )",
        params![node_id],
        |row| row.get(0),
    )
}

/// D25 in-transaction propagation of declared expiry: a fact whose declared
/// `expires_at` has passed is marked `derived_freshness = 'expired'` inside the
/// caller's transaction (never deleted, never lifecycle-promoted). Called at
/// the start of every capture so a stale claim cannot silently anchor a fresh
/// one. Timestamps are compared as RFC3339 UTC TEXT, which sorts
/// chronologically in the migration-001 format.
pub fn propagate_declared_expiry(
    conn: &Connection,
    scope: &ScopeId,
) -> rusqlite::Result<usize> {
    let scope_row = ensure_scope(conn, scope)?;
    propagate_expiry_for_scope(conn, scope_row)
}

fn propagate_expiry_for_scope(conn: &Connection, scope_row: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE mq_facts
         SET derived_freshness = 'expired',
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE scope_id = ?1
           AND expires_at IS NOT NULL
           AND expires_at <= strftime('%Y-%m-%dT%H:%M:%fZ','now')
           AND derived_freshness <> 'expired'
           AND lifecycle_state <> 'superseded'
           AND invalidated_at IS NULL",
        params![scope_row],
    )
}

/// Capture one curated fact: identity, idempotency, conflict classification,
/// freshness pre-check and evidence binding in the caller's transaction.
pub fn capture_fact(
    conn: &Connection,
    scope: &ScopeId,
    fact: &CuratedFact<'_>,
) -> Result<CaptureResult, KnowledgeError> {
    let scope_row = ensure_scope(conn, scope)?;
    // D25: propagate declared expiry first, so this capture sees the truth.
    propagate_expiry_for_scope(conn, scope_row)?;
    require_node_in_scope(conn, scope_row, fact.subject_node_id)?;
    let object_node_id = match fact.object {
        FactObject::Node(node_id) => {
            require_node_in_scope(conn, scope_row, node_id)?;
            Some(node_id)
        }
        FactObject::Value(_) => None,
    };

    let predicate = normalize_node_name(fact.predicate);
    let subject_name: String = conn.query_row(
        "SELECT normalized_name FROM mq_nodes WHERE id = ?1",
        params![fact.subject_node_id],
        |row| row.get(0),
    )?;
    let object_label = match fact.object {
        FactObject::Node(node_id) => conn.query_row(
            "SELECT normalized_name FROM mq_nodes WHERE id = ?1",
            params![node_id],
            |row| row.get(0),
        )?,
        FactObject::Value(value) => normalize_node_name(value),
    };
    let object_key = match fact.object {
        FactObject::Node(node_id) => format!("n:{node_id}"),
        FactObject::Value(value) => format!("v:{}", normalize_node_name(value)),
    };
    let content_fp = content_fingerprint(&subject_name, &predicate, &object_label, fact.fact_text);
    let operation_fp = fact.operation_id.map(|id| sha256::hex(id.as_bytes()));

    // Idempotency key first: a replay must return the original result and a
    // reuse with another payload is rejected, never applied.
    if let (Some(operation_id), Some(fingerprint)) = (fact.operation_id, operation_fp.as_deref()) {
        let existing: Option<(i64, Option<String>)> = conn
            .query_row(
                "SELECT id, content_fp FROM mq_facts
                 WHERE scope_id = ?1 AND operation_fp = ?2",
                params![scope_row, fingerprint],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((fact_id, stored_fp)) = existing {
            if stored_fp.as_deref() == Some(content_fp.as_str()) {
                return Ok(read_result(
                    conn,
                    fact_id,
                    ConflictClass::Duplicate,
                    false,
                    None,
                    Vec::new(),
                )?);
            }
            return Err(KnowledgeError::OperationConflict {
                operation_id: operation_id.to_owned(),
                existing_fact_id: fact_id,
            });
        }
    }

    // Stored claims for this subject+predicate (history excluded by
    // invalidation/supersession, never by freshness: a stale claim is still a
    // claim and must not be silently overwritten).
    let existing = existing_claims(conn, scope_row, fact.subject_node_id, &predicate)?;
    let drifted = is_node_drifted(conn, fact.subject_node_id)?
        || match object_node_id {
            Some(node_id) => is_node_drifted(conn, node_id)?,
            None => false,
        };

    // Explicit caller supersede: a curated decision, not a heuristic.
    if let Some(target_id) = fact.supersedes {
        let target_scope: Option<i64> = conn
            .query_row(
                "SELECT scope_id FROM mq_facts WHERE id = ?1",
                params![target_id],
                |row| row.get(0),
            )
            .optional()?;
        match target_scope {
            None => return Err(KnowledgeError::FactNotFound(target_id)),
            Some(row) if row != scope_row => {
                return Err(KnowledgeError::FactNotInScope(target_id));
            }
            Some(_) => {}
        }

        let freshness = if drifted { "needs_review" } else { "active" };
        let attributes = capture_attributes(fact, drifted, None);
        let fact_id = insert_fact(
            conn,
            scope_row,
            fact,
            &predicate,
            &content_fp,
            operation_fp.as_deref(),
            "validated",
            freshness,
            &attributes,
        )?;
        conn.execute(
            "UPDATE mq_facts
             SET lifecycle_state = 'superseded',
                 superseded_by = ?2,
                 invalidated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            params![target_id, fact_id],
        )?;
        bind_evidence(conn, scope, scope_row, fact_id, &fact.evidence, true)?;
        let ontology_candidate_ids = check_vocabulary(
            conn,
            scope,
            fact_id,
            &predicate,
            fact.subject_node_id,
            object_node_id,
        )?;
        return Ok(read_result(
            conn,
            fact_id,
            ConflictClass::Superseding,
            true,
            None,
            ontology_candidate_ids,
        )?);
    }

    // Same content as an active claim: dedupe and count the occurrence.
    if let Some(claim) = existing.iter().find(|claim| {
        claim.content_fp.as_deref() == Some(content_fp.as_str())
            && claim.derived_freshness == "active"
    }) {
        increment_occurrence(conn, claim.id)?;
        return Ok(read_result(
            conn,
            claim.id,
            ConflictClass::Duplicate,
            false,
            None,
            Vec::new(),
        )?);
    }

    // Same object: the capture supports the stored claim and merges evidence.
    if let Some(claim) = existing
        .iter()
        .find(|claim| claim.object_key == object_key)
    {
        bind_evidence(conn, scope, scope_row, claim.id, &fact.evidence, false)?;
        increment_occurrence(conn, claim.id)?;
        return Ok(read_result(
            conn,
            claim.id,
            ConflictClass::Supporting,
            false,
            None,
            Vec::new(),
        )?);
    }

    // No agreeing claim. A differing object is never auto-decided (D11).
    let distinct_objects: BTreeSet<&str> =
        existing.iter().map(|claim| claim.object_key.as_str()).collect();
    let (class, lifecycle_state, conflict) = if existing.is_empty() {
        (ConflictClass::Complementary, "candidate", None)
    } else if distinct_objects.len() >= 2 {
        (ConflictClass::Uncertain, "candidate", Some("contradiction"))
    } else {
        (ConflictClass::Contradictory, "disputed", Some("contradiction"))
    };

    let freshness = if conflict.is_some() || drifted {
        "needs_review"
    } else {
        "active"
    };
    let attributes = capture_attributes(fact, drifted, conflict.map(|_| class.as_str()));
    let fact_id = insert_fact(
        conn,
        scope_row,
        fact,
        &predicate,
        &content_fp,
        operation_fp.as_deref(),
        lifecycle_state,
        freshness,
        &attributes,
    )?;
    bind_evidence(conn, scope, scope_row, fact_id, &fact.evidence, true)?;

    let review_candidate_id = match conflict {
        Some(reason) => {
            let payload = conflict_payload(fact_id, fact.subject_node_id, &predicate, &object_key, &existing, class);
            let proposed_a = fact_id.to_string();
            let candidate = propose_review_candidate(
                conn,
                scope,
                &NewCandidate {
                    kind: CandidateKind::FactRevalidation,
                    provenance: CandidateProvenance::Deterministic,
                    payload_json: &payload,
                    proposed_a: Some(&proposed_a),
                    proposed_b: None,
                    reason: Some(reason),
                },
            )?;
            Some(candidate.id)
        }
        None => None,
    };

    let ontology_candidate_ids = check_vocabulary(
        conn,
        scope,
        fact_id,
        &predicate,
        fact.subject_node_id,
        object_node_id,
    )?;

    Ok(read_result(
        conn,
        fact_id,
        class,
        true,
        review_candidate_id,
        ontology_candidate_ids,
    )?)
}

/// One stored claim of the same subject+predicate, as classification sees it.
struct ExistingClaim {
    id: i64,
    object_key: String,
    content_fp: Option<String>,
    derived_freshness: String,
}

fn existing_claims(
    conn: &Connection,
    scope_row: i64,
    subject_node_id: i64,
    predicate: &str,
) -> rusqlite::Result<Vec<ExistingClaim>> {
    let mut statement = conn.prepare(
        "SELECT id, object_node_id, object_value, content_fp, derived_freshness
         FROM mq_facts
         WHERE scope_id = ?1 AND subject_node_id = ?2 AND predicate = ?3
           AND invalidated_at IS NULL AND lifecycle_state <> 'superseded'
         ORDER BY id",
    )?;
    let claims = statement
        .query_map(params![scope_row, subject_node_id, predicate], |row| {
            let object_node_id: Option<i64> = row.get(1)?;
            let object_value: Option<String> = row.get(2)?;
            let object_key = match (object_node_id, object_value) {
                (Some(node_id), _) => format!("n:{node_id}"),
                (None, Some(value)) => format!("v:{}", normalize_node_name(&value)),
                (None, None) => "v:".to_owned(),
            };
            Ok(ExistingClaim {
                id: row.get(0)?,
                object_key,
                content_fp: row.get(3)?,
                derived_freshness: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(claims)
}

/// Canonical content fingerprint (claude-mem pattern): subject, predicate,
/// object and rendering are folded with unit separators so concatenation
/// cannot forge an equal payload.
fn content_fingerprint(
    subject_name: &str,
    predicate: &str,
    object_label: &str,
    fact_text: Option<&str>,
) -> String {
    let text = normalize_node_name(fact_text.unwrap_or(""));
    let canonical = format!(
        "s:{subject_name}\u{1f}p:{predicate}\u{1f}o:{object_label}\u{1f}t:{text}"
    );
    sha256::hex(canonical.as_bytes())
}

#[allow(clippy::too_many_arguments)]
fn insert_fact(
    conn: &Connection,
    scope_row: i64,
    fact: &CuratedFact<'_>,
    predicate: &str,
    content_fp: &str,
    operation_fp: Option<&str>,
    lifecycle_state: &str,
    derived_freshness: &str,
    attributes_json: &str,
) -> rusqlite::Result<i64> {
    let (object_node_id, object_value) = match fact.object {
        FactObject::Node(node_id) => (Some(node_id), None),
        FactObject::Value(value) => (None, Some(value)),
    };
    conn.execute(
        "INSERT INTO mq_facts
             (scope_id, subject_node_id, predicate, object_node_id, object_value,
              fact_text, valid_from, confidence, lifecycle_state, derived_freshness,
              expires_at, attributes_json, operation_fp, content_fp)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6,
                 COALESCE(?7, strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                 ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            scope_row,
            fact.subject_node_id,
            predicate,
            object_node_id,
            object_value,
            fact.fact_text,
            fact.valid_from,
            fact.confidence,
            lifecycle_state,
            derived_freshness,
            fact.expires_at,
            attributes_json,
            operation_fp,
            content_fp
        ],
    )?;
    let fact_id = conn.last_insert_rowid();
    // S1 (round `cooccurrence-seq4`): the pair is derived HERE, at the one place
    // a fact row is created, so a replayed capture (operation-id replay or
    // content-fingerprint dedupe) returns before ever reaching this line and
    // cannot double-count. Identity resolution already happened in the alias
    // cascade, so the pair is a deterministic function of two stored ids (S2: no
    // model, no similarity threshold, no new state).
    crate::store::cooccurrence::record_fact_pair(
        conn,
        scope_row,
        fact.subject_node_id,
        object_node_id,
        fact_id,
    )?;
    Ok(fact_id)
}

/// Bind every evidence reference to `fact_id`, deduping both the source row
/// and the evidence row. The first ref of a freshly created fact is
/// `created_by`; everything else corroborates.
fn bind_evidence(
    conn: &Connection,
    scope: &ScopeId,
    scope_row: i64,
    fact_id: i64,
    evidence: &[EvidenceRef<'_>],
    primary_created_by: bool,
) -> Result<(), KnowledgeError> {
    let canonical_scope = scope.to_string();
    for (index, reference) in evidence.iter().enumerate() {
        let episode_ref = match reference.episode_ref_id {
            Some(episode_ref_id) => {
                let stored_scope: Option<String> = conn
                    .query_row(
                        "SELECT scope_id FROM mq_episode_refs WHERE id = ?1",
                        params![episode_ref_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                match stored_scope {
                    Some(stored) if stored == canonical_scope => {
                        Some(episode_ref_id.to_string())
                    }
                    _ => return Err(KnowledgeError::EpisodeRefNotInScope(episode_ref_id)),
                }
            }
            None => None,
        };
        let source_id = resolve_source(conn, scope_row, reference)?;
        let excerpt_hash = reference
            .excerpt
            .map(|excerpt| sha256::hex(excerpt.as_bytes()));
        let already_bound: bool = conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM mq_fact_evidence
                 WHERE fact_id = ?1
                   AND source_id = ?2
                   AND COALESCE(source_locator, '') = COALESCE(?3, '')
                   AND COALESCE(excerpt_hash, '') = COALESCE(?4, '')
                   AND COALESCE(episode_ref_id, '') = COALESCE(?5, '')
             )",
            params![
                fact_id,
                source_id,
                reference.locator,
                excerpt_hash,
                episode_ref
            ],
            |row| row.get(0),
        )?;
        if already_bound {
            continue;
        }
        let role = if primary_created_by && index == 0 {
            "created_by"
        } else {
            "corroborative"
        };
        conn.execute(
            "INSERT INTO mq_fact_evidence
                 (fact_id, source_id, episode_ref_id, evidence_kind,
                  source_locator, excerpt_hash, role)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                fact_id,
                source_id,
                episode_ref,
                reference.source_type,
                reference.locator,
                excerpt_hash,
                role
            ],
        )?;
    }
    Ok(())
}

/// Resolve-or-create the source row for one evidence reference, deduped by
/// `(scope, source_type, uri, content_hash)`; a hit refreshes `last_seen_at`.
/// Shared with `mq_sources`'s second writer [`crate::changelog`] so every
/// source row in the engine is created by the same rule (migration 004's
/// unique index is what makes the dedupe total).
pub(crate) fn resolve_source(
    conn: &Connection,
    scope_row: i64,
    reference: &EvidenceRef<'_>,
) -> rusqlite::Result<i64> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM mq_sources
             WHERE scope_id = ?1 AND source_type = ?2 AND uri = ?3
               AND COALESCE(content_hash, '') = COALESCE(?4, '')
             ORDER BY id LIMIT 1",
            params![
                scope_row,
                reference.source_type,
                reference.uri,
                reference.content_hash
            ],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(source_id) = existing {
        conn.execute(
            "UPDATE mq_sources
             SET last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            params![source_id],
        )?;
        return Ok(source_id);
    }
    conn.execute(
        "INSERT INTO mq_sources (scope_id, source_type, uri, content_hash)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            scope_row,
            reference.source_type,
            reference.uri,
            reference.content_hash
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Curated What/Why/Where plus the deterministic freshness/conflict markers,
/// as JSON (hand-rolled: the dependency set stays at rusqlite + thiserror).
fn capture_attributes(
    fact: &CuratedFact<'_>,
    anchor_stale: bool,
    conflict: Option<&str>,
) -> String {
    let mut fields: Vec<String> = Vec::new();
    if let Some(what) = fact.what {
        fields.push(format!("\"what\":{}", json_string(what)));
    }
    if let Some(why) = fact.why {
        fields.push(format!("\"why\":{}", json_string(why)));
    }
    if let Some(where_text) = fact.where_text {
        fields.push(format!("\"where\":{}", json_string(where_text)));
    }
    if anchor_stale {
        fields.push("\"reason\":\"anchor_stale\"".to_owned());
    }
    if let Some(conflict) = conflict {
        fields.push(format!("\"conflict\":{}", json_string(conflict)));
    }
    if fields.is_empty() {
        "{}".to_owned()
    } else {
        format!("{{{}}}", fields.join(","))
    }
}

/// Review payload of a queued contradiction (D11: the reviewer gets IDs, no
/// duplicated content — D28-P2).
fn conflict_payload(
    fact_id: i64,
    subject_node_id: i64,
    predicate: &str,
    object_key: &str,
    existing: &[ExistingClaim],
    class: ConflictClass,
) -> String {
    let existing_ids = existing
        .iter()
        .map(|claim| claim.id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"fact_id\":{fact_id},\"subject_node_id\":{subject_node_id},\"predicate\":{},\"object\":{},\"existing_fact_ids\":[{existing_ids}],\"class\":{}}}",
        json_string(predicate),
        json_string(object_key),
        json_string(class.as_str())
    )
}

/// Quote and escape one JSON string value. Shared with the manifest registry
/// (version_drift payloads), so every hand-rolled JSON body in the engine is
/// escaped by the same rule.
pub(crate) fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Read the stored fact back so the caller sees database truth, not the
/// values it just sent.
fn read_result(
    conn: &Connection,
    fact_id: i64,
    class: ConflictClass,
    created: bool,
    review_candidate_id: Option<i64>,
    ontology_candidate_ids: Vec<i64>,
) -> rusqlite::Result<CaptureResult> {
    conn.query_row(
        "SELECT lifecycle_state, derived_freshness, occurrence_count
         FROM mq_facts WHERE id = ?1",
        params![fact_id],
        |row| {
            Ok(CaptureResult {
                fact_id,
                class,
                created,
                lifecycle_state: row.get(0)?,
                derived_freshness: row.get(1)?,
                occurrence_count: row.get(2)?,
                review_candidate_id,
                ontology_candidate_ids,
            })
        },
    )
}

/// The capture-time vocabulary check (round v1.8.0, S6): the predicate and the
/// node types this capture used are compared against the declared vocabulary, and
/// every term it does not hold queues one `ontology_term` review candidate.
///
/// The fact is NEVER rejected for it — this runs after the fact row and its
/// evidence exist, and a novel predicate is exactly the Complementary case
/// (`lifecycle_state = candidate`). A kind the vocabulary declares nothing for is
/// open (KAG §5.2's discovery mode, `crate::ontology` docs), so a brand-new store
/// is not buried in proposals; and an in-vocabulary capture queues nothing at all,
/// which is the promise that keeps every existing capture behavior identical.
fn check_vocabulary(
    conn: &Connection,
    scope: &ScopeId,
    fact_id: i64,
    predicate: &str,
    subject_node_id: i64,
    object_node_id: Option<i64>,
) -> Result<Vec<i64>, KnowledgeError> {
    let subject_type: String = conn.query_row(
        "SELECT node_type FROM mq_nodes WHERE id = ?1",
        params![subject_node_id],
        |row| row.get(0),
    )?;
    let object_type: Option<String> = match object_node_id {
        Some(node_id) => Some(conn.query_row(
            "SELECT node_type FROM mq_nodes WHERE id = ?1",
            params![node_id],
            |row| row.get(0),
        )?),
        None => None,
    };
    let mut node_types = vec![subject_type.as_str()];
    if let Some(object_type) = &object_type {
        node_types.push(object_type);
    }
    let outside = crate::ontology::outside_vocabulary(conn, predicate, &node_types)?;
    Ok(crate::ontology::queue_outside_terms(
        conn, scope, fact_id, &outside,
    )?)
}

/// Ownership check (D5: scope is a partitioning key on every write path).
fn require_node_in_scope(
    conn: &Connection,
    scope_row: i64,
    node_id: i64,
) -> Result<(), KnowledgeError> {
    let node_scope: Option<i64> = conn
        .query_row(
            "SELECT scope_id FROM mq_nodes WHERE id = ?1",
            params![node_id],
            |row| row.get(0),
        )
        .optional()?;
    match node_scope {
        None => Err(KnowledgeError::NodeNotFound(node_id)),
        Some(row) if row != scope_row => Err(KnowledgeError::NodeNotInScope(node_id)),
        Some(_) => Ok(()),
    }
}

fn update_node(
    conn: &Connection,
    node_id: i64,
    canonical_name: &str,
    normalized_name: &str,
    attributes_json: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE mq_nodes
         SET canonical_name = ?2,
             normalized_name = ?3,
             attributes_json = COALESCE(?4, attributes_json),
             status = 'active',
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1",
        params![node_id, canonical_name, normalized_name, attributes_json],
    )?;
    Ok(())
}
