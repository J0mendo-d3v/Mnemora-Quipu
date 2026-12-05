//! Retrieval pipeline — F6, task T10 [S16,S3] (decisions D8, D12, D28).
//!
//! Contract: **no machine learning anywhere** (D8). No embeddings, no learned
//! weights, no network. Every score below is a deterministic function of
//! stored columns: FTS5 bm25 ranks, graph distance over `mq_edges`, and the
//! recorded `mq_access_log` timestamps (D12). The retrieval order is the D28-P4
//! cost order — FTS5 first, then the graph walk, with an early stop at the
//! caller's [`Budget`] (D28-P5).
//!
//! ## Pipeline
//!
//! 1. [`lexical`] — one FTS5 `MATCH` per indexed graph, unioned with a kind
//!    label and ranked by `bm25()`. Migration 008 owns the three indexes and
//!    their column-scoped triggers; this module only reads them. A caller's
//!    term is a keyword bag: its words are ANDed, quoted one by one, and never
//!    required to be contiguous (see [`match_pattern`]).
//!    The page then passes the [`LexicalGate`] admission gate, which is OFF by
//!    default (see the type docs for what the gate can and cannot measure).
//! 2. [`graph_neighbors`] — bounded breadth-first expansion from the strongest
//!    lexical node hits over the fresh edges of `mq_edges` (depth guard plus
//!    the D13 1000-row cap).
//! 3. [`rrf_fuse`] / [`combined_rank`] — reciprocal rank fusion of the two
//!    ranked id lists, plus the ACT-R salience term ([`act_r_bonus`]) as a
//!    small additive tie-breaker.
//! 4. [`search`] — the whole pipeline behind one budget, returning previews and
//!    ids (D28-P1 progressive disclosure: the payload never carries raw
//!    content) and recording the D27-PA5 access bookkeeping for returned facts.
//!
//! ## The fusion formula (one place, so it can be read and tested)
//!
//! ```text
//! score(id) = LEXICAL_WEIGHT / (RRF_K + rank_lex(id))     [when lexically ranked]
//!           + GRAPH_WEIGHT   / (RRF_K + rank_graph(id))   [when graph-ranked]
//!           + SALIENCE_WEIGHT * (bonus(id) / max_bonus)   [0..1 normalized]
//! ```
//!
//! Ranks are 1-based and the lists are already ordered best-first. Ties break
//! by id ascending, so the result never depends on hash-map iteration order.
//! Why the weights are not symmetric: FTS5 is the primary signal, the graph
//! walk is a supporting expansion (D28-P4 cost order), so a graph-only
//! adjacency is worth half a lexical hit at the same rank. Agreement (both
//! lists) still outranks either signal alone, which is the whole point of
//! fusion.
//!
//! All constants live in [`consts`] and are compile-time (D8/D24: ranking
//! parameters are never configuration and never tuned at runtime). The unit
//! tests assert both their values and their numeric consequences.
//!
//! ## Hindsight adoption round 1 — source anchors (S1/S3)
//!
//! `docs/research/MNEMORA_QUIPU_HINDSIGHT_REVERSE_ENGINEERING.md`:
//!
//! - **token-ranked budget** ([`RetrievalLimits::max_tokens`], [`estimate_tokens`],
//!   the skip/floor page loop of [`search_with_limits`]): RE doc §4.8 (the five
//!   decisions of `fact_budget.py`) and the adoption lens §9.2 candidate 1
//!   ("ADOPTAR TAL CUAL"); tests HSI-001..HSI-005 in
//!   `crates/engine/tests/retrieval.rs` (§11).
//! - **`cap_per_source` at the fusion point** ([`combined_rank_with_cap`]):
//!   RE doc §4.3 (`fusion.py::cap_per_source`, disabled by default) and §9.2
//!   candidate 3; tests HSI-007/HSI-008.
//!
//! Both are configuration on a **budget** (D28-P5), never ranking parameters:
//! they decide how much of the ranked answer travels, not the order it travels
//! in (D8/D24 stay intact).

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use ureq::serde_json::{Value, json};

use crate::store::freshness::record_access;

/// Compile-time retrieval constants (D8/D24: fixed, never configuration).
pub mod consts {
    /// RRF damping constant `k` (Cormack et al.; the Engram/Graphiti family of
    /// rank fusions uses 60). Larger `k` flattens the rank curve.
    pub const RRF_K: f64 = 60.0;

    /// Weight of a lexical (FTS5) rank contribution. The reference weight: all
    /// other weights are expressed relative to it.
    pub const LEXICAL_WEIGHT: f64 = 1.0;

    /// Weight of a graph-expansion rank contribution. One half: the graph is a
    /// supporting signal (D28-P4 cost order), so at equal rank a lexical hit
    /// outranks a graph-only neighbor while agreement still wins.
    pub const GRAPH_WEIGHT: f64 = 0.5;

    /// Weight of the normalized ACT-R salience term (D12). Chosen once as
    /// `1e-4`, deliberately **below the smallest adjacent-rank gap** at
    /// `k = 60` (`1/61 - 1/62 ≈ 2.62e-4`): a saturated salience bonus can break
    /// a near-tie but can never invert two hits one rank apart. Nothing at
    /// runtime can change it (D8/D24).
    pub const SALIENCE_WEIGHT: f64 = 0.0001;

    /// D12 ACT-R reinforcement weight `ALPHA` in
    /// `ln(1 + age^-0.5 + ALPHA * Σ age_k^-0.5)`. Fixed at `0.5` — the classic
    /// ACT-R decay exponent `d` — so recency and the summed access history are
    /// weighed in the same units. Chosen once at compile time; there is no
    /// tuning knob (D8/D24, "α fixed").
    pub const ACT_R_ALPHA: f64 = 0.5;

    /// Default graph-expansion depth (handoff default; the caller may pass a
    /// smaller/larger explicit bound to [`super::graph_neighbors`]).
    pub const GRAPH_MAX_DEPTH: usize = 2;

    /// D13 traversal cap: at most 1000 neighbor rows per expansion.
    pub const GRAPH_ROW_CAP: usize = 1000;

    /// How many top lexical node hits seed the graph expansion. Bounds the
    /// second, more expensive retrieval stage (D28-P4).
    pub const GRAPH_SEED_CAP: usize = 5;

    /// D28-P5 default byte budget of one reading call.
    pub const DEFAULT_MAX_BYTES: usize = 8192;

    /// D28-P5 default row budget of one reading call.
    pub const DEFAULT_MAX_ROWS: usize = 25;

    /// D28-P5 preview width, in **characters** (never bytes): `quipu_search`
    /// returns a truncated preview plus ids, and the full text is a second call
    /// (D28-P1/P2).
    pub const PREVIEW_CHARS: usize = 160;

    /// Default token budget of one fact page (S1, hindsight RE §4.8 / §9.2-1).
    /// The unit is the estimate [`super::estimate_tokens`] computes from the
    /// text the page carries; the byte budget stays the primary ceiling, so on
    /// a default page (25 rows of at most `PREVIEW_CHARS` characters) the byte
    /// and row budgets bind first and this one is the second, wider net. It is
    /// config-driven (`[retrieval] max_tokens`), never tuned at runtime (D8).
    pub const DEFAULT_MAX_TOKENS: usize = 2048;

    /// Default token budget of the provenance map a trace carries (S2,
    /// hindsight RE §4.8 / §9.2-2). Smaller than the fact page on purpose: the
    /// map is a resolution aid (id → uri), not the answer. Config key
    /// `[retrieval] provenance_max_tokens`.
    pub const DEFAULT_PROVENANCE_MAX_TOKENS: usize = 1000;
}

/// Lexical admission gate — S1 (Mnemosyne RE §4.2 / §8 item 4, adapted to a
/// pipeline with no embeddings).
///
/// It runs on the lexical page **before** fusion (and before the graph walk,
/// which seeds from that page): a candidate whose lexical score is below the
/// configured floor is not ranked as a lexical hit and cannot seed the graph
/// walk. The verdict is lexical admission only — the graph channel can still
/// reach a dropped node as a neighbour of a kept one, which is a different
/// signal and stays untouched.
///
/// ## Why the floor is relative, and why there is no coverage condition
///
/// The reference gate is `lexical < min_relevance && sim < admit → drop`. Two
/// things in this pipeline make that shape unfit as written:
///
/// - **There is no vector channel** (D8): the `sim` exception can never be
///   satisfied, so an absolute floor would be the only net.
/// - **`bm25()` magnitude is not commensurable.** With the trigram tokenizer the
///   score is driven by term frequency and inverse document frequency, and FTS5
///   clamps a non-positive idf to `1e-6`. Measured by the S1 tests: a
///   single word present in 2 of 6 documents scores ≈0.85 when the hit is dense
///   and ≈0.21 when the same word appears once in a long document — while the
///   *same* single word in a one-row index (the node index of a small graph)
///   scores ≈1e-6. An absolute floor therefore drops perfectly matching rows as
///   a function of corpus shape, and it would break S1's own rule that a
///   single-word query which fully matches a fact must still surface.
/// - **Multi-word coverage is vacuous here.** [`match_pattern`] ANDs the words,
///   so every returned row already contains *all* matchable query words; the
///   only word it cannot constrain is a sub-trigram word, which it drops from
///   the pattern entirely (no row can violate it). A coverage fraction would be
///   `1.0` for every candidate by construction — a condition that can never
///   fire, so this gate does not ship one.
///
/// The frozen shape is therefore **the lexical floor only**, expressed as a
/// fraction of the best lexical score *of the candidate's own kind* in the same
/// fetched page:
///
/// ```text
/// relevance(hit) = -bm25(hit)                    (FTS5 renders best-first as negative)
/// admit(hit)     = relevance(hit) >= floor * max relevance of hit's kind
/// ```
///
/// Normalizing inside a kind cancels the idf scale (one configured value works
/// across corpora) and never compares two `bm25()` scales that the indexes do
/// not share (nodes, facts and symbols are three corpora — the same caveat that
/// makes fusion rank-based). It stays graded: the floor is a threshold on a
/// continuous score, so a lower floor keeps strictly more candidates, and a
/// page whose best candidate is the only one is never emptied.
///
/// ## Configuration and kill switches (absent config ⇒ gate OFF)
///
/// ```toml
/// [retrieval]
/// min_lexical_fraction = 0.5   # 0 < f <= 1; enables the gate
/// lexical_gate = false         # explicit off, wins over the floor
/// ```
///
/// or the operator environment switch `MNEMORA_LEXICAL_GATE=0|off|false|no`
/// (it wins over the config file). A missing, unreadable or malformed config
/// leaves the gate OFF, which is byte-for-byte the pre-gate pipeline — that OFF
/// path is the compatibility pin for the P2 keyword-bag fix (bea575c). An
/// out-of-range floor (`0`, `>1`, `NaN`) is not a gate either.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LexicalGate {
    /// `Some(f)` when the gate is enabled, with `0 < f <= 1`.
    min_fraction: Option<f64>,
}

impl LexicalGate {
    /// Operator environment kill switch (wins over the config file).
    pub const ENV: &'static str = "MNEMORA_LEXICAL_GATE";
    /// Config section that owns the gate keys.
    pub const CONFIG_SECTION: &'static str = "retrieval";
    /// Config key enabling the gate (fraction of the kind's best score).
    pub const CONFIG_FRACTION: &'static str = "min_lexical_fraction";
    /// Config key switching the gate off explicitly.
    pub const CONFIG_SWITCH: &'static str = "lexical_gate";

    /// The gate OFF: every candidate the lexical stage returns is kept.
    pub fn disabled() -> LexicalGate {
        LexicalGate { min_fraction: None }
    }

    /// The gate ON with `fraction` of the best score of the hit's own kind.
    /// Out-of-range or non-finite values are not a gate (OFF), never an
    /// inverted or always-empty filter.
    pub fn with_floor(fraction: f64) -> LexicalGate {
        if fraction.is_finite() && fraction > 0.0 && fraction <= 1.0 {
            LexicalGate {
                min_fraction: Some(fraction),
            }
        } else {
            LexicalGate::disabled()
        }
    }

    /// The configured floor, or `None` when the gate is OFF.
    pub fn floor(&self) -> Option<f64> {
        self.min_fraction
    }

    /// Whether the gate would drop anything at all.
    pub fn is_enabled(&self) -> bool {
        self.min_fraction.is_some()
    }

    /// Resolve the gate from a config file body and an environment switch
    /// value. Pure: the caller supplies both sources, so the resolution rule
    /// (kill switches first, then the floor) is testable without touching the
    /// process environment or the user's home directory.
    pub fn from_sources(config: Option<&str>, env: Option<&str>) -> LexicalGate {
        if env.is_some_and(is_off_switch) {
            return LexicalGate::disabled();
        }
        let Some(text) = config else {
            return LexicalGate::disabled();
        };
        let (switch, fraction) = parse_gate_config(text);
        if switch == Some(false) {
            return LexicalGate::disabled();
        }
        match fraction {
            Some(fraction) => LexicalGate::with_floor(fraction),
            None => LexicalGate::disabled(),
        }
    }

    /// Resolve the gate from `$HOME/.mnemora/config.toml` plus the operator
    /// switch — the same file and the same lenient reading as
    /// [`crate::scope::ConfigBindings::load`]. Absent, unreadable or malformed
    /// config means OFF. Nothing is cached, so an operator edit takes effect on
    /// the next retrieval.
    pub fn load() -> LexicalGate {
        let config = home_config();
        let env = std::env::var(Self::ENV).ok();
        LexicalGate::from_sources(config.as_deref(), env.as_deref())
    }

    /// Apply the gate to one lexical page: per kind, drop every candidate below
    /// `floor * best`. A kind whose best relevance is not positive is left
    /// untouched (there is nothing to normalize against, so nothing is
    /// invented), and with the gate OFF the page is returned unchanged.
    fn admit(&self, hits: Vec<LexicalHit>) -> Vec<LexicalHit> {
        let Some(floor) = self.min_fraction else {
            return hits;
        };
        let mut best = [0.0_f64; 3];
        for hit in &hits {
            let slot = &mut best[hit.key.kind.slot()];
            let value = relevance(hit);
            if value > *slot {
                *slot = value;
            }
        }
        hits.into_iter()
            .filter(|hit| {
                let scale = best[hit.key.kind.slot()];
                let positive = scale.partial_cmp(&0.0) == Some(std::cmp::Ordering::Greater);
                !positive || relevance(hit) >= floor * scale
            })
            .collect()
    }
}

/// Milliseconds per day, the ACT-R age unit (see [`act_r_bonus`]).
const MS_PER_DAY: f64 = 86_400_000.0;

/// Smallest measurable age: an access stamped exactly "now" would make
/// `age^-0.5` infinite, so the age floors at 1 ms (≈ 9295 in the formula, large
/// but finite and strictly decreasing with real age).
const AGE_FLOOR_MS: f64 = 1.0;

/// D28-P5 budget of one reading call: both caps are enforced by [`search`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Serialized payload ceiling in bytes (UTF-8 safe: rows are never cut).
    /// The empty JSON array is two bytes, so a budget below that floor cannot
    /// be honoured and yields an empty truncated page.
    pub max_bytes: usize,
    /// Maximum number of result rows in one page.
    pub max_rows: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            max_bytes: consts::DEFAULT_MAX_BYTES,
            max_rows: consts::DEFAULT_MAX_ROWS,
        }
    }
}

/// The budgets of one reading call that are **not** the byte/row ceiling of a
/// page (S1/S2/S3 of the hindsight adoption round; RE doc §9.2 candidates 1-3).
///
/// They live apart from [`Budget`] because they answer a different question:
/// [`Budget`] bounds the payload (D28-P5, the primary ceiling), while these
/// bound *how much text the answer may carry* (in estimated tokens) and *how
/// many candidates one retrieval arm may contribute* before fusion.
///
/// ```toml
/// [retrieval]
/// max_tokens = 2048            # fact page budget (S1); 0 = no facts
/// provenance_max_tokens = 1000 # provenance map budget (S2); 0 = empty map
/// cap_per_source = 0           # per-arm cap before fusion (S3); 0 = disabled
/// ```
///
/// Absent, unreadable or malformed config means the shipped defaults below —
/// never an absent budget (D28-P5: every reading call carries one). Nothing is
/// cached, so an operator edit takes effect on the next retrieval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetrievalLimits {
    /// Token budget of one fact page (S1). Spent in **rank order**: a candidate
    /// that does not fit is skipped (it never evicts a smaller one behind it),
    /// and `0` means "no facts" — an explicit request for references only,
    /// never "no budget".
    pub max_tokens: usize,
    /// Token budget of the provenance map accompanying a trace (S2), spent in
    /// reference order with the same skip rule.
    pub provenance_max_tokens: usize,
    /// Per-arm cap applied at the fusion point (S3): a graph walk that expands
    /// over a large neighbourhood cannot crowd the lexical arm out of the
    /// merged pool. `0` disables the cap, which is the shipped default until
    /// our own distribution is measured (RE doc §4.3).
    pub cap_per_source: usize,
}

impl Default for RetrievalLimits {
    fn default() -> Self {
        RetrievalLimits {
            max_tokens: consts::DEFAULT_MAX_TOKENS,
            provenance_max_tokens: consts::DEFAULT_PROVENANCE_MAX_TOKENS,
            cap_per_source: 0,
        }
    }
}

impl RetrievalLimits {
    /// Config key of [`RetrievalLimits::max_tokens`].
    pub const CONFIG_MAX_TOKENS: &'static str = "max_tokens";
    /// Config key of [`RetrievalLimits::provenance_max_tokens`].
    pub const CONFIG_PROVENANCE_MAX_TOKENS: &'static str = "provenance_max_tokens";
    /// Config key of [`RetrievalLimits::cap_per_source`].
    pub const CONFIG_CAP_PER_SOURCE: &'static str = "cap_per_source";

    /// Resolve the budgets from a config file body — the `[retrieval]` section
    /// of the hand-parsed `$HOME/.mnemora/config.toml` (the section and the
    /// lenient reading are [`LexicalGate`]'s). Pure: the caller supplies the
    /// body, so the resolution rule is testable without the user's home
    /// directory. A missing key or an unparseable value keeps its default.
    pub fn from_sources(config: Option<&str>) -> RetrievalLimits {
        let defaults = RetrievalLimits::default();
        let Some(text) = config else {
            return defaults;
        };
        let entries = section_entries(text, LexicalGate::CONFIG_SECTION);
        RetrievalLimits {
            max_tokens: entry(&entries, Self::CONFIG_MAX_TOKENS)
                .and_then(parse_count)
                .unwrap_or(defaults.max_tokens),
            provenance_max_tokens: entry(&entries, Self::CONFIG_PROVENANCE_MAX_TOKENS)
                .and_then(parse_count)
                .unwrap_or(defaults.provenance_max_tokens),
            cap_per_source: entry(&entries, Self::CONFIG_CAP_PER_SOURCE)
                .and_then(parse_count)
                .unwrap_or(defaults.cap_per_source),
        }
    }

    /// Resolve the budgets from `$HOME/.mnemora/config.toml`, the same file (and
    /// the same lenient reading) [`LexicalGate::load`] uses.
    pub fn load() -> RetrievalLimits {
        RetrievalLimits::from_sources(home_config().as_deref())
    }
}

/// Spend one token budget **in rank order** (S1/S2): the caller offers
/// candidates best-first, a candidate whose cost does not fit is skipped and
/// reported so it never evicts a smaller candidate behind it, and the spent
/// total is what the caller reports back as the response's cost.
///
/// `admits` is the only gate: `spend` is deliberately unguarded so the S1 floor
/// of one can record a cost that is over the budget instead of hiding it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TokenSpend {
    max: usize,
    spent: usize,
}

impl TokenSpend {
    pub(crate) fn new(max: usize) -> TokenSpend {
        TokenSpend { max, spent: 0 }
    }

    pub(crate) fn admits(&self, cost: usize) -> bool {
        self.spent.saturating_add(cost) <= self.max
    }

    pub(crate) fn spend(&mut self, cost: usize) {
        self.spent = self.spent.saturating_add(cost);
    }

    pub(crate) fn spent(&self) -> usize {
        self.spent
    }
}

/// Deterministic token estimate of one text: `ceil(words / 4)` (S1).
///
/// Four words per token is the documented, deliberately crude heuristic the RE
/// doc §4.8 budget only needs to be *deterministic* about: no model, no
/// tokenizer table, no network (D8), and the same text always costs the same.
/// It is applied to the text a payload actually carries — the D28-P1 preview of
/// a page row, the uri of a provenance entry — because that is what the caller
/// pays for; fetching full content is a separate, separately budgeted call.
pub fn estimate_tokens(text: &str) -> usize {
    let words = text.split_whitespace().count();
    words.div_ceil(4)
}

/// Which graph an id belongs to. The kind is part of the identity because node,
/// fact and symbol ids are independent counter spaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HitKind {
    Node,
    Fact,
    Symbol,
}

impl HitKind {
    /// Stable wire literal of the kind.
    pub fn as_str(self) -> &'static str {
        match self {
            HitKind::Node => "node",
            HitKind::Fact => "fact",
            HitKind::Symbol => "symbol",
        }
    }

    /// Decode the literal [`lexical`] selects. The SQL constants are the only
    /// producer, so the fallback branch is unreachable in practice; it keeps
    /// the decoder total instead of panicking on a future index.
    fn from_code(code: i64) -> HitKind {
        match code {
            0 => HitKind::Node,
            1 => HitKind::Fact,
            _ => HitKind::Symbol,
        }
    }

    /// Fixed slot of the kind in the per-kind arrays [`LexicalGate`] scores
    /// against; the index is the reason the three bm25 corpora are never
    /// compared with each other.
    fn slot(self) -> usize {
        match self {
            HitKind::Node => 0,
            HitKind::Fact => 1,
            HitKind::Symbol => 2,
        }
    }
}

/// One retrieval candidate: a typed row id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct HitKey {
    pub kind: HitKind,
    pub id: i64,
}

/// One lexical (FTS5) hit, best first, with its D28-P1 preview.
#[derive(Debug, Clone, PartialEq)]
pub struct LexicalHit {
    pub key: HitKey,
    /// Preview of the indexed text (`PREVIEW_CHARS` characters at most).
    pub label: String,
    /// Raw `bm25()` value; FTS5 renders relevance as a negative number, so
    /// ascending order is best-first.
    pub bm25: f64,
}

/// One graph-expansion neighbor (always a knowledge node).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphHit {
    pub node_id: i64,
    /// Canonical name preview of the reached node.
    pub label: String,
    /// Shortest distance from the expansion seed (1 = direct neighbor).
    pub depth: usize,
}

/// One fused result row of a [`search`] page.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub key: HitKey,
    /// D28-P1 preview of the stored text (never the raw content).
    pub label: String,
    /// Fused score (see the module-level formula).
    pub score: f64,
}

/// One page of retrieval results plus its truncation verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchReport {
    pub rows: Vec<SearchHit>,
    /// `true` when the query matched more than this page could carry (row, byte
    /// or token budget), so the caller knows to narrow the term or fetch details
    /// by id (D28-P1).
    pub truncated: bool,
    /// Byte length of [`SearchReport::to_json`] — the payload the tool layer
    /// returns, measured against `Budget::max_bytes`.
    pub bytes: usize,
    /// What the page cost, in the estimate of [`estimate_tokens`] over the text
    /// it carries. Reported so the caller can tell "there is no more" from "it
    /// did not fit" (S1); on the floor-of-one path it is deliberately **over**
    /// the budget, because that is the answer that was returned.
    pub tokens: usize,
}

impl SearchHit {
    /// The wire shape of one row (the exact bytes the budget is measured on).
    fn to_json_value(&self) -> Value {
        json!({
            "kind": self.key.kind.as_str(),
            "id": self.key.id,
            "label": self.label,
            "score": self.score,
        })
    }
}

impl SearchReport {
    /// Serialize the page as the JSON array a reading tool returns. The byte
    /// budget is enforced against exactly this payload, so what the caller sees
    /// is what was measured.
    pub fn to_json(&self) -> String {
        let rows: Vec<Value> = self.rows.iter().map(SearchHit::to_json_value).collect();
        Value::Array(rows).to_string()
    }
}

/// Lexical search over the three FTS5 indexes (migration 008), ranked by
/// `bm25()` and capped at the row budget, with the [`LexicalGate`] resolved
/// from `$HOME/.mnemora/config.toml` plus the operator switch.
///
/// Cross-kind ordering uses each index's own `bm25()` value. bm25 scales differ
/// between corpora, which is why fusion later uses *ranks*, not these scores;
/// the ordering here only has to be deterministic and best-first, and it is.
pub fn lexical(
    conn: &Connection,
    scope_int: i64,
    term: &str,
    budget: &Budget,
) -> rusqlite::Result<Vec<LexicalHit>> {
    lexical_with_gate(conn, scope_int, term, budget, &LexicalGate::load())
}

/// [`lexical`] with an explicit gate: the caller decides whether the admission
/// gate runs, so a test (or an ablation) never depends on the machine's config.
pub fn lexical_with_gate(
    conn: &Connection,
    scope_int: i64,
    term: &str,
    budget: &Budget,
    gate: &LexicalGate,
) -> rusqlite::Result<Vec<LexicalHit>> {
    Ok(lexical_page(conn, scope_int, term, budget.max_rows, gate)?.0)
}

/// Graph expansion from one node: breadth-first over `mq_edges`, at most
/// `max_depth` hops, at most [`consts::GRAPH_ROW_CAP`] rows.
///
/// Only *fresh* edges are traversed. Freshness is derived from current columns
/// (no clock read, so the walk is reproducible): the edge is `active`, was never
/// invalidated, and its validity window was never closed (`valid_to IS NULL`).
/// A wall-clock comparison of `valid_to` belongs to the freshness engine (D25),
/// not to retrieval.
pub fn graph_neighbors(
    conn: &Connection,
    scope_int: i64,
    node_id: i64,
    max_depth: usize,
) -> rusqlite::Result<Vec<GraphHit>> {
    if max_depth == 0 {
        // The anchor row of the CTE is a 1-hop result, so a zero bound must be
        // handled here rather than by the recursive clause.
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(GRAPH_SQL)?;
    let rows = stmt.query_map(
        rusqlite::params![
            scope_int,
            node_id,
            max_depth as i64,
            consts::GRAPH_ROW_CAP as i64
        ],
        |row| {
            Ok(GraphHit {
                node_id: row.get(0)?,
                depth: row.get::<_, i64>(1)? as usize,
                label: preview(&row.get::<_, String>(2)?),
            })
        },
    )?;
    rows.collect()
}

/// Standard reciprocal rank fusion at [`consts::RRF_K`]: each list contributes
/// `1 / (RRF_K + rank)` per id (rank 1-based), a repeated id inside one list
/// counts once, and equal scores break by id ascending.
///
/// This is the symmetric primitive; [`combined_rank`] is the product ranking
/// used by [`search`] (it weights the two signals and adds salience).
pub fn rrf_fuse<K: Ord + Clone>(list_a: &[K], list_b: &[K]) -> Vec<(K, f64)> {
    // Deliberately literal 1.0 weights: standard RRF is symmetric and must not
    // drift if the product's lexical weight is ever revisited.
    fuse(list_a, list_b, &[], 1.0, 1.0, 0)
}

/// ACT-R base-level salience of one fact (D12), from its recorded access
/// timestamps:
///
/// ```text
/// ln(1 + age^-0.5 + ALPHA * Σ_k age_k^-0.5)
/// ```
///
/// - `age` is the age of the **most recent** access, `age_k` every access age
///   (the newest included), both in days since `now`.
/// - ages come from stored RFC3339-UTC-millis strings — reading only, no clock
///   is consulted here, so identical inputs always give identical scores.
/// - a negative age (an access stamped after `now`, i.e. clock skew) clamps to
///   0 and an age of 0 floors at 1 ms, so the score is always finite: skew never
///   produces `NaN`/`inf` and never erases the record.
/// - unparseable timestamps are ignored, and no recorded access yields exactly
///   `0.0` (no salience). Nothing is guessed or invented.
///
/// `ALPHA` is [`consts::ACT_R_ALPHA`], a compile-time constant (D8/D24).
pub fn act_r_bonus(access_log: &[String], now: &str) -> f64 {
    let Some(now_ms) = rfc3339_millis(now) else {
        return 0.0;
    };
    let mut sum = 0.0;
    let mut newest_age_ms = f64::INFINITY;
    let mut recorded = false;
    for stamp in access_log {
        let Some(accessed_ms) = rfc3339_millis(stamp) else {
            continue;
        };
        let age_ms = ((now_ms - accessed_ms).max(0) as f64).max(AGE_FLOOR_MS);
        sum += (age_ms / MS_PER_DAY).powf(-0.5);
        if age_ms < newest_age_ms {
            newest_age_ms = age_ms;
        }
        recorded = true;
    }
    if !recorded {
        return 0.0;
    }
    let age_days = newest_age_ms / MS_PER_DAY;
    (1.0 + age_days.powf(-0.5) + consts::ACT_R_ALPHA * sum).ln()
}

/// The product fusion: [`rrf_fuse`]-style rank fusion of the lexical and graph
/// lists with the documented weights, plus the salience term with `bonus`
/// normalized to `0..1` over the candidate set (formula in the module docs).
///
/// Only ids that appear in one of the two ranked lists participate: salience
/// re-ranks retrieved candidates, it never retrieves. Non-positive or
/// non-finite bonuses are ignored.
pub fn combined_rank<K: Ord + Clone>(
    lexical: &[K],
    graph: &[K],
    salience: &[(K, f64)],
) -> Vec<(K, f64)> {
    combined_rank_with_cap(lexical, graph, salience, 0)
}

/// [`combined_rank`] with a **per-arm cap** at the fusion point (S3, hindsight
/// RE §4.3 / §9.2-3): each ranked list contributes at most `cap_per_source` of
/// its own top results, so one over-expanding backend (the graph walk over a
/// well-connected neighbourhood) cannot crowd the other arm out of the merged
/// pool. The cap applies to each arm separately — it never redistributes one
/// arm's budget to the other — and `0` disables it, which is the shipped
/// default (`RetrievalLimits::cap_per_source`) and byte-identical to
/// [`combined_rank`].
pub fn combined_rank_with_cap<K: Ord + Clone>(
    lexical: &[K],
    graph: &[K],
    salience: &[(K, f64)],
    cap_per_source: usize,
) -> Vec<(K, f64)> {
    fuse(
        lexical,
        graph,
        salience,
        consts::LEXICAL_WEIGHT,
        consts::GRAPH_WEIGHT,
        cap_per_source,
    )
}

/// The top-level retrieval call: lexical search → admission gate → bounded
/// graph expansion → weighted fusion with salience → one budgeted page.
/// The gate is resolved from `$HOME/.mnemora/config.toml` plus the operator
/// switch (absent config = OFF, the pre-gate pipeline), and the token / per-arm
/// budgets from that same file ([`RetrievalLimits::load`]).
///
/// Bookkeeping side effect (D27-PA5): every returned **fact** gets one access
/// timestamp, so the next call's salience reflects this retrieval. Run the call
/// inside [`crate::store::Store::write`] to keep the ranking read and the access
/// appends in one `BEGIN IMMEDIATE` transaction (the access log is the only
/// write this read path performs; nothing else is mutated, D25).
pub fn search(
    conn: &Connection,
    scope_int: i64,
    budget: &Budget,
    term: &str,
) -> rusqlite::Result<SearchReport> {
    search_with_limits(
        conn,
        scope_int,
        budget,
        term,
        &LexicalGate::load(),
        &RetrievalLimits::load(),
    )
}

/// [`search`] with an explicit admission gate and the **shipped** budgets — so a
/// test (or an ablation) never depends on the machine's config; use
/// [`search_with_limits`] to drive the token and per-arm budgets too.
pub fn search_with_gate(
    conn: &Connection,
    scope_int: i64,
    budget: &Budget,
    term: &str,
    gate: &LexicalGate,
) -> rusqlite::Result<SearchReport> {
    search_with_limits(
        conn,
        scope_int,
        budget,
        term,
        gate,
        &RetrievalLimits::default(),
    )
}

/// [`search`] with every budget explicit — the frozen shape of the S1/S2/S3
/// rules of the hindsight adoption round.
///
/// The byte and row budgets of [`Budget`] stay **primary**: they bound the
/// payload and cut the page as a true ranked prefix (D28-P5). The token budget
/// of [`RetrievalLimits::max_tokens`] then decides, also in rank order, how
/// much text the answer may carry: a fact whose cost does not fit is skipped —
/// it never evicts the shorter facts ranked behind it — and the page reports
/// what it cost plus whether anything was discarded by budget. When nothing
/// fits at all, the floor of one returns the **top-ranked** fact whole and
/// over budget, because an empty answer reads as "this scope knows nothing
/// about that" (S1).
pub fn search_with_limits(
    conn: &Connection,
    scope_int: i64,
    budget: &Budget,
    term: &str,
    gate: &LexicalGate,
    limits: &RetrievalLimits,
) -> rusqlite::Result<SearchReport> {
    let (lexical_hits, more_lexical) = lexical_page(conn, scope_int, term, budget.max_rows, gate)?;

    let mut labels: BTreeMap<HitKey, String> = BTreeMap::new();
    for hit in &lexical_hits {
        labels.insert(hit.key, hit.label.clone());
    }

    // Stage 2 (D28-P4): expand only the strongest lexical node hits, bounded in
    // both seeds and depth, and deduplicate the reached nodes.
    let mut graph_keys: Vec<HitKey> = Vec::new();
    let mut seen: BTreeSet<HitKey> = BTreeSet::new();
    for seed in lexical_hits
        .iter()
        .filter(|hit| hit.key.kind == HitKind::Node)
        .take(consts::GRAPH_SEED_CAP)
    {
        for neighbor in graph_neighbors(conn, scope_int, seed.key.id, consts::GRAPH_MAX_DEPTH)? {
            let key = HitKey {
                kind: HitKind::Node,
                id: neighbor.node_id,
            };
            if seen.insert(key) {
                labels.entry(key).or_insert(neighbor.label);
                graph_keys.push(key);
            }
        }
    }

    // Salience is recorded-axis only (D12) and only facts carry an access log.
    // The reference clock is the database's own `now`, in the same RFC3339
    // millis shape the log stores — one clock authority, no wall-clock mixing,
    // and no clock read at all when the page holds no fact (D28-P4).
    let fact_hits: Vec<&LexicalHit> = lexical_hits
        .iter()
        .filter(|hit| hit.key.kind == HitKind::Fact)
        .collect();
    let mut salience: Vec<(HitKey, f64)> = Vec::new();
    if !fact_hits.is_empty() {
        let now: String = conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            [],
            |row| row.get(0),
        )?;
        for hit in fact_hits {
            let bonus = act_r_bonus(&access_timestamps(conn, hit.key.id)?, &now);
            if bonus > 0.0 {
                salience.push((hit.key, bonus));
            }
        }
    }

    let lexical_keys: Vec<HitKey> = lexical_hits.iter().map(|hit| hit.key).collect();
    let ranked = combined_rank_with_cap(
        &lexical_keys,
        &graph_keys,
        &salience,
        limits.cap_per_source,
    );

    // Stage 3: one page. Rows are added in rank order until the row or byte
    // budget would be exceeded — never skipped and continued, so the page is a
    // true prefix of the ranking (D28-P4 sufficiency early-stop). The token
    // budget is the one budget that *skips*: a fact that does not fit steps
    // aside for the shorter facts ranked behind it (S1), and it is the only
    // path where the page is not a prefix.
    let mut rows: Vec<SearchHit> = Vec::new();
    let mut bytes = 2; // the empty JSON array "[]"
    let mut spend = TokenSpend::new(limits.max_tokens);
    let mut skipped_by_tokens = false;
    for (key, score) in &ranked {
        if rows.len() >= budget.max_rows {
            break;
        }
        let row = SearchHit {
            key: *key,
            label: labels.get(key).cloned().unwrap_or_default(),
            score: *score,
        };
        let row_bytes = row.to_json_value().to_string().len() + usize::from(!rows.is_empty());
        if bytes + row_bytes > budget.max_bytes {
            break;
        }
        let cost = estimate_tokens(&row.label);
        if !spend.admits(cost) {
            skipped_by_tokens = true;
            continue;
        }
        spend.spend(cost);
        bytes += row_bytes;
        rows.push(row);
    }

    // S1 floor of one: a positive budget that matched something never answers
    // with nothing. The top-ranked fact is returned whole and its cost is
    // reported **over** the budget (clipping it would be a claim the memory
    // never made). `max_tokens = 0` is the explicit "no facts" request, so it
    // never reaches this branch (`limits.max_tokens > 0`), and the byte ceiling
    // is never exceeded: the floor is the token budget's rule, not an override
    // of D28-P5.
    if rows.is_empty()
        && skipped_by_tokens
        && limits.max_tokens > 0
        && budget.max_rows > 0
        && let Some((key, score)) = ranked.first()
    {
        let row = SearchHit {
            key: *key,
            label: labels.get(key).cloned().unwrap_or_default(),
            score: *score,
        };
        let row_bytes = row.to_json_value().to_string().len();
        if bytes + row_bytes <= budget.max_bytes {
            spend.spend(estimate_tokens(&row.label));
            bytes += row_bytes;
            rows.push(row);
        }
    }
    let truncated = more_lexical || rows.len() < ranked.len();

    // D27-PA5: a returned fact was accessed. A page stopped by the budget only
    // bookkeeps the facts it actually shows.
    for row in &rows {
        if row.key.kind == HitKind::Fact {
            record_access(conn, row.key.id)?;
        }
    }

    Ok(SearchReport {
        rows,
        truncated,
        bytes,
        tokens: spend.spent(),
    })
}

// ---------------------------------------------------------------------------
// internals
// ---------------------------------------------------------------------------

/// One lexical page plus the "more rows existed" flag. The SQL fetches one row
/// more than the page so truncation is observable without a second scan
/// (`COUNT(*)` over a MATCH would defeat the cost order, D28-P4), and the
/// admission gate then filters that fetched page (a gated-out row is dropped but
/// still counts as "more rows than this page carries", so the flag stays
/// honest).
fn lexical_page(
    conn: &Connection,
    scope_int: i64,
    term: &str,
    limit: usize,
    gate: &LexicalGate,
) -> rusqlite::Result<(Vec<LexicalHit>, bool)> {
    let Some(pattern) = match_pattern(term) else {
        return Ok((Vec::new(), false));
    };
    let fetch = limit.saturating_add(1) as i64;
    let mut stmt = conn.prepare(LEXICAL_SQL)?;
    let mut hits = stmt
        .query_map(rusqlite::params![scope_int, pattern, fetch], |row| {
            Ok(LexicalHit {
                key: HitKey {
                    kind: HitKind::from_code(row.get(0)?),
                    id: row.get(1)?,
                },
                label: preview(&row.get::<_, String>(2)?),
                bm25: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = hits.len() > limit;
    hits.truncate(limit);
    Ok((gate.admit(hits), more))
}

/// Rank fusion core shared by [`rrf_fuse`] and [`combined_rank`].
///
/// `cap_per_source` bounds each list on its own before scoring (S3): a capped
/// arm still contributes its best-ranked candidates, it just cannot contribute
/// more than `cap_per_source` of them. `0` means no cap.
fn fuse<K: Ord + Clone>(
    list_a: &[K],
    list_b: &[K],
    salience: &[(K, f64)],
    weight_a: f64,
    weight_b: f64,
    cap_per_source: usize,
) -> Vec<(K, f64)> {
    let mut scores: BTreeMap<K, f64> = BTreeMap::new();
    accumulate(&mut scores, capped(list_a, cap_per_source), weight_a);
    accumulate(&mut scores, capped(list_b, cap_per_source), weight_b);

    let max_bonus = salience
        .iter()
        .map(|(_, bonus)| *bonus)
        .filter(|bonus| bonus.is_finite() && *bonus > 0.0)
        .fold(0.0_f64, f64::max);
    if max_bonus > 0.0 {
        for (key, bonus) in salience {
            if !bonus.is_finite() || *bonus <= 0.0 {
                continue;
            }
            if let Some(score) = scores.get_mut(key) {
                *score += consts::SALIENCE_WEIGHT * (bonus / max_bonus);
            }
        }
    }

    let mut fused: Vec<(K, f64)> = scores.into_iter().collect();
    // Descending score, then id ascending: total order, no map-iteration luck.
    fused.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    fused
}

/// One arm's contribution window: its own top `cap` results, or the whole list
/// when the cap is disabled (`0`) or larger than the list.
fn capped<K>(list: &[K], cap: usize) -> &[K] {
    if cap == 0 || cap >= list.len() {
        list
    } else {
        &list[..cap]
    }
}

/// Add one ranked list into `scores`. A repeated id inside the same list keeps
/// its best (first) rank and is not counted twice.
fn accumulate<K: Ord + Clone>(scores: &mut BTreeMap<K, f64>, list: &[K], weight: f64) {
    let mut seen: BTreeSet<K> = BTreeSet::new();
    for (position, key) in list.iter().enumerate() {
        if !seen.insert(key.clone()) {
            continue;
        }
        let contribution = weight / (consts::RRF_K + (position + 1) as f64);
        *scores.entry(key.clone()).or_insert(0.0) += contribution;
    }
}

/// Access timestamps of one fact, oldest first (`ORDER BY id` is the append
/// order the coalescing helper maintains).
fn access_timestamps(conn: &Connection, fact_id: i64) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT accessed_at FROM mq_access_log WHERE fact_id = ?1 ORDER BY id")?;
    let rows = stmt.query_map(rusqlite::params![fact_id], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// The FTS5 `MATCH` pattern for a user term.
///
/// A term is a **keyword bag**: its words are ANDed, so every word must be
/// present, but the words may appear anywhere and in any order. Each word is
/// quoted on its own, so FTS5 operators in user text (`NOT`, `OR`, `*`, `:`, ...)
/// can never change the query shape — a word is data, never syntax — while `AND`
/// is the one shape this function adds. With the trigram tokenizer a quoted word
/// means "this substring", so `caller-named` finds "the caller-named scope".
///
/// One phrase over the whole term is *not* the same query: it demands the words
/// be contiguous, which a keyword search never asked for (`machine learning
/// embeddings retrieval` then finds nothing in the fact that holds all four
/// words). Every contiguous run is also a word-wise match, so the wordwise shape
/// covers the phrase case as well.
///
/// A word shorter than 3 characters has no trigrams at all, so the index has
/// nothing to say about it: it is dropped instead of zeroing the whole term
/// (kept, it would make every such term match nothing — the false negative this
/// rule exists to avoid). A term whose every word is that short matches nothing
/// (rather than silently degrading into a `LIKE` scan, D28-P4).
fn match_pattern(term: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    for word in term.split_whitespace() {
        let cleaned: String = word.chars().filter(|ch| *ch != '"').collect();
        if cleaned.chars().count() < 3 {
            continue;
        }
        words.push(format!("\"{cleaned}\""));
    }
    if words.is_empty() {
        return None;
    }
    Some(words.join(" AND "))
}

/// D28-P1/P5 preview: at most [`consts::PREVIEW_CHARS`] **characters** — never
/// a byte slice, so a multi-byte character is never split.
fn preview(text: &str) -> String {
    text.chars().take(consts::PREVIEW_CHARS).collect()
}

/// Lexical relevance of one hit: FTS5 renders `bm25()` best-first as a negative
/// number, so the sign flip gives "larger is better" without touching the score.
fn relevance(hit: &LexicalHit) -> f64 {
    -hit.bm25
}

/// Gate config parse: `(lexical_gate, min_lexical_fraction)` from the
/// `[retrieval]` section of the hand-parsed config file (no TOML dependency,
/// same lenient rules as [`crate::scope::ConfigBindings::from_toml`]: unknown
/// sections/keys, comments and malformed lines are ignored, never fatal).
fn parse_gate_config(text: &str) -> (Option<bool>, Option<f64>) {
    let entries = section_entries(text, LexicalGate::CONFIG_SECTION);
    let switch = entry(&entries, LexicalGate::CONFIG_SWITCH).and_then(parse_switch);
    let fraction = entry(&entries, LexicalGate::CONFIG_FRACTION)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|number| number.is_finite());
    (switch, fraction)
}

/// `key = value` pairs of one config section, in file order. One scan serves the
/// gate keys, the [`RetrievalLimits`] keys and the `[compass]` keys
/// ([`crate::compass`]), so section matching and the value syntax have a single
/// implementation.
pub(crate) fn section_entries(text: &str, section: &str) -> Vec<(String, String)> {
    let mut current = String::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            current = header.strip_suffix(']').unwrap_or("").trim().to_owned();
            continue;
        }
        if current != section {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        entries.push((key.trim().to_owned(), config_token(value)));
    }
    entries
}

/// Value of the last occurrence of `key` (a repeated key keeps the file's last
/// word, the same rule the gate keys follow).
pub(crate) fn entry<'a>(entries: &'a [(String, String)], key: &str) -> Option<&'a str> {
    entries
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

/// A non-negative count (`max_tokens`, `cap_per_source`); anything else — a
/// negative number, a fraction, a word — is not a budget and yields `None`.
pub(crate) fn parse_count(value: &str) -> Option<usize> {
    value.trim().parse::<usize>().ok()
}

/// `$HOME/.mnemora/config.toml` body, when the operator wrote one. The single
/// reader of that file for this module: [`LexicalGate::load`] and
/// [`RetrievalLimits::load`] read one section, the same way.
pub(crate) fn home_config() -> Option<String> {
    std::env::var_os("HOME")
        .map(|home| std::path::PathBuf::from(home).join(".mnemora").join("config.toml"))
        .and_then(|path| std::fs::read_to_string(path).ok())
}

/// `key = value` value: quoted string up to the closing quote, otherwise the
/// bare token up to a trailing `#` comment (the same rule
/// [`crate::scope::ConfigBindings::from_toml`] applies to `path`).
fn config_token(raw: &str) -> String {
    let raw = raw.trim();
    for quote in ['"', '\''] {
        if let Some(rest) = raw.strip_prefix(quote)
            && let Some(end) = rest.find(quote)
        {
            return rest[..end].to_owned();
        }
    }
    raw.split('#').next().unwrap_or("").trim().to_owned()
}

/// On/off word for the config switch; anything else is not a decision.
pub(crate) fn parse_switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "on" | "yes" | "1" => Some(true),
        "false" | "off" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// The `MNEMORA_LEXICAL_GATE` kill-switch word: exactly the "off" vocabulary,
/// so an unrelated or mistyped value never switches the gate on by accident.
fn is_off_switch(value: &str) -> bool {
    parse_switch(value) == Some(false)
}

/// Parse the storage timestamp shape (`YYYY-MM-DDTHH:MM:SS[.fff]Z`, RFC3339
/// UTC as migration 001's `strftime` renders it) to Unix epoch milliseconds.
///
/// Pure civil-time arithmetic (no chrono dependency, no local timezone, no
/// clock): the same string always maps to the same instant. Anything else is
/// rejected (`None`) instead of being approximated. Month/day ranges are only
/// checked for gross validity (1..=12, 1..=31), which is sufficient because the
/// producer is SQLite's own `strftime` — this is not a general date parser.
pub(crate) fn rfc3339_millis(stamp: &str) -> Option<i64> {
    let bytes = stamp.as_bytes();
    if bytes.len() < 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    // `get` instead of slicing: a multi-byte character must never panic here.
    let year = digits(stamp.get(0..4)?)?;
    let month = digits(stamp.get(5..7)?)?;
    let day = digits(stamp.get(8..10)?)?;
    let hour = digits(stamp.get(11..13)?)?;
    let minute = digits(stamp.get(14..16)?)?;
    let second = digits(stamp.get(17..19)?)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut index = 19;
    let mut millis = 0;
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        let fraction = stamp.get(start..index)?;
        if fraction.is_empty() {
            return None;
        }
        // Milliseconds: first three fractional digits, right-padded with zeros.
        for offset in 0..3 {
            millis = millis * 10 + fraction.as_bytes().get(offset).map_or(0, |b| (b - b'0') as i64);
        }
    }
    if bytes.get(index) != Some(&b'Z') || index + 1 != bytes.len() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = hour * 3600 + minute * 60 + second;
    Some(days * 86_400_000 + seconds * 1000 + millis)
}

/// ASCII digits to an integer; `None` on any non-digit (also non-ASCII).
fn digits(part: &str) -> Option<i64> {
    let mut value = 0;
    for byte in part.as_bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + (byte - b'0') as i64;
    }
    Some(value)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`, exact for the full year range).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Lexical SQL: one branch per index, unioned with a kind code.
///
/// Each branch filters to the caller's scope. Knowledge tables key the scope by
/// `mq_scopes.id` (the integer channel), the code graph keys it by the canonical
/// TEXT id, so the symbol branch joins `mq_scopes` to translate.
/// Facts exclude `expired` rows and invalidated claims: a revoked assertion is
/// not a search result (D25, no auto-delete).
/// The row limit is applied once, globally, so the page is the best rows across
/// kinds rather than a fixed share per kind.
const LEXICAL_SQL: &str = "
SELECT 0 AS kind, n.id AS id, n.canonical_name AS label, bm25(mq_nodes_fts) AS score
  FROM mq_nodes_fts
  JOIN mq_nodes n ON n.rowid = mq_nodes_fts.rowid
 WHERE mq_nodes_fts MATCH ?2
   AND n.scope_id = ?1
   AND n.status = 'active'
UNION ALL
SELECT 1 AS kind, f.id AS id, COALESCE(f.fact_text, '') AS label, bm25(mq_facts_fts) AS score
  FROM mq_facts_fts
  JOIN mq_facts f ON f.rowid = mq_facts_fts.rowid
 WHERE mq_facts_fts MATCH ?2
   AND f.scope_id = ?1
   AND f.derived_freshness <> 'expired'
   AND f.invalidated_at IS NULL
UNION ALL
SELECT 2 AS kind, s.id AS id, s.qualified_name AS label, bm25(mq_code_symbols_fts) AS score
  FROM mq_code_symbols_fts
  JOIN mq_code_symbols s ON s.rowid = mq_code_symbols_fts.rowid
  JOIN mq_scopes sc ON sc.scope_id = s.scope_id AND sc.id = ?1
 WHERE mq_code_symbols_fts MATCH ?2
 ORDER BY score ASC, kind ASC, id ASC
 LIMIT ?3
";

/// Bounded breadth-first expansion over fresh edges, shortest depth per node.
const GRAPH_SQL: &str = "
WITH RECURSIVE walk(node_id, depth) AS (
    SELECT e.target_node_id, 1
      FROM mq_edges e
     WHERE e.scope_id = ?1
       AND e.source_node_id = ?2
       AND e.status = 'active'
       AND e.invalidated_at IS NULL
       AND e.valid_to IS NULL
    UNION ALL
    SELECT e.target_node_id, w.depth + 1
      FROM mq_edges e
      JOIN walk w ON e.source_node_id = w.node_id
     WHERE e.scope_id = ?1
       AND w.depth < ?3
       AND e.status = 'active'
       AND e.invalidated_at IS NULL
       AND e.valid_to IS NULL
)
SELECT w.node_id, MIN(w.depth) AS depth, n.canonical_name
  FROM walk w
  JOIN mq_nodes n ON n.id = w.node_id
 WHERE w.node_id <> ?2
   AND n.status = 'active'
 GROUP BY w.node_id
 ORDER BY depth ASC, w.node_id ASC
 LIMIT ?4
";
