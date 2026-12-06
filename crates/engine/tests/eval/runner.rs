//! The gold-set runner: Recall@K and MRR per ablation mode, over the existing
//! retrieval entry points (round v1.7.0, T2 [S3,S5]).
//!
//! Three modes, each a *different composition of the same production arms* —
//! the vocabulary the fusion formula already documents (`query` module docs):
//!
//! | mode | ranking it measures | built from |
//! |------|--------------------|------------|
//! | `fts-only` | the lexical arm alone | [`query::lexical_with_gate`] |
//! | `graph-only` | the graph arm alone | [`query::graph_neighbors`] from the same seeds |
//! | `fused` | the shipped fusion | [`query::combined_rank`] of the two |
//!
//! `graph-only` deliberately keeps the pipeline's own seed rule
//! ([`query::consts::GRAPH_SEED_CAP`]) instead of inventing one: the graph arm
//! has never selected its own entry points, so measuring it with a different
//! seeding rule would measure a mechanism that does not exist. What the ablation
//! isolates is the *contribution to the ranking*, which is what "with and
//! without the graph" means for a caller.
//!
//! Determinism is structural, not an accident: the lexical page is ordered by
//! `bm25()` then kind then id (`LEXICAL_SQL`), the graph walk by depth then id
//! (`GRAPH_SQL`), the fusion by score then id (`query::fuse`), and the metrics
//! sum in corpus order. No hash map iteration, no clock, no config: the same
//! corpus over the same store yields the same bits, twice (pinned by
//! `the_runner_is_deterministic`).
//!
//! Nothing here writes: [`query::lexical_with_gate`] and
//! [`query::graph_neighbors`] are reads, and [`query::combined_rank`] is a pure
//! function. The shipped [`query::search`] is deliberately NOT used: it records
//! an access timestamp per returned fact (D27-PA5), which would make the second
//! run's salience — and therefore the numbers — depend on the first run.

use engine::query::{self, Budget, HitKey, HitKind, LexicalGate};
use rusqlite::Connection;

/// The `K` of Recall@K and the cut for the reported metrics.
pub const K: usize = 5;

/// How deep each arm's ranking is fetched before the cut at [`K`]. Larger than
/// `K` so a hit that misses the cut is still visible in the failure message;
/// bounded so one query cannot scan the whole graph.
pub const RANK_DEPTH: usize = 50;

/// One ablation mode of the corpus run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    FtsOnly,
    GraphOnly,
    Fused,
}

impl Mode {
    /// The stable report literal.
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::FtsOnly => "fts-only",
            Mode::GraphOnly => "graph-only",
            Mode::Fused => "fused",
        }
    }

    /// Every mode, in report order.
    pub const ALL: [Mode; 3] = [Mode::FtsOnly, Mode::GraphOnly, Mode::Fused];

    /// The ranked keys of one query under this mode.
    fn ranked(self, conn: &Connection, scope_row: i64, term: &str) -> rusqlite::Result<Vec<HitKey>> {
        let budget = Budget {
            // The arms are ranked beyond the page budget on purpose: this measures
            // reach, and the caller's byte budget belongs to the page, not to the
            // ranking. The row depth stays bounded by `RANK_DEPTH`.
            max_bytes: usize::MAX / 2,
            max_rows: RANK_DEPTH,
        };
        // The admission gate is OFF for the measurement: it is an opt-in
        // operator switch (absent config = off), and a corpus whose numbers
        // depended on the machine's `~/.mnemora/config.toml` would not be
        // frozen at all.
        let lexical = query::lexical_with_gate(conn, scope_row, term, &budget, &LexicalGate::disabled())?;
        let lexical_keys: Vec<HitKey> = lexical.iter().map(|hit| hit.key).collect();
        if self == Mode::FtsOnly {
            return Ok(lexical_keys);
        }

        // The pipeline's own seed rule: the strongest lexical NODE hits, capped
        // by `GRAPH_SEED_CAP`, expanded to `GRAPH_MAX_DEPTH`.
        let mut graph_keys: Vec<HitKey> = Vec::new();
        let mut seen: std::collections::BTreeSet<HitKey> = std::collections::BTreeSet::new();
        for seed in lexical
            .iter()
            .filter(|hit| hit.key.kind == HitKind::Node)
            .take(query::consts::GRAPH_SEED_CAP)
        {
            for neighbor in query::graph_neighbors(
                conn,
                scope_row,
                seed.key.id,
                query::consts::GRAPH_MAX_DEPTH,
            )? {
                let key = HitKey {
                    kind: HitKind::Node,
                    id: neighbor.node_id,
                };
                if seen.insert(key) {
                    graph_keys.push(key);
                }
            }
        }
        if self == Mode::GraphOnly {
            return Ok(graph_keys);
        }
        // The shipped fusion, without the salience term: the corpus measures
        // reach, and salience is the recorded-access axis (D12) — it would make
        // the numbers depend on earlier reads.
        Ok(query::combined_rank(&lexical_keys, &graph_keys, &[])
            .into_iter()
            .map(|(key, _score)| key)
            .collect())
    }
}

/// One case's score under one mode.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseScore {
    pub case_id: &'static str,
    /// Fraction of the gold ids inside the top [`K`] (1.0 when every relevant id
    /// was reached).
    pub recall: f64,
    /// Reciprocal rank of the first gold id, `0.0` when none was reached.
    pub mrr: f64,
    /// The ids the mode actually ranked, in order (kept for failure messages).
    pub ranked: Vec<HitKey>,
}

/// One mode's aggregate over the corpus.
#[derive(Debug, Clone, PartialEq)]
pub struct ModeReport {
    pub mode: Mode,
    /// Mean of the per-case recalls (macro average: every case weighs the same,
    /// so a case with four gold ids cannot outvote one with a single id).
    pub recall_at_k: f64,
    /// Mean of the per-case reciprocal ranks.
    pub mrr: f64,
    pub cases: Vec<CaseScore>,
}

impl ModeReport {
    /// One-line rendering for failure messages and manual runs.
    pub fn render(&self) -> String {
        let mut out = format!(
            "{} recall@{K}={:.6} mrr={:.6}",
            self.mode.as_str(),
            self.recall_at_k,
            self.mrr
        );
        for case in &self.cases {
            out.push_str(&format!(
                "\n  {} recall={:.6} mrr={:.6} ranked={:?}",
                case.case_id,
                case.recall,
                case.mrr,
                case.ranked
            ));
        }
        out
    }
}

/// Parse a corpus key (`"node:3"`, `"fact:1"`, `"symbol:7"`) into the typed hit
/// key the pipeline uses. An unknown literal is a corpus error, never a silent
/// skip (a typo in a gold id would otherwise shrink the gold set — the one way a
/// corpus can lie).
pub fn parse_key(raw: &str) -> HitKey {
    let (kind, id) = raw
        .split_once(':')
        .unwrap_or_else(|| panic!("gold key {raw:?} is not <kind>:<id>"));
    let kind = match kind {
        "node" => HitKind::Node,
        "fact" => HitKind::Fact,
        "symbol" => HitKind::Symbol,
        other => panic!("gold key {raw:?} has unknown kind {other:?}"),
    };
    let id: i64 = id
        .parse()
        .unwrap_or_else(|error| panic!("gold key {raw:?} has a non-numeric id: {error}"));
    HitKey { kind, id }
}

/// Run the whole corpus under one mode.
pub fn run(conn: &Connection, scope_row: i64) -> rusqlite::Result<Vec<ModeReport>> {
    let mut reports = Vec::with_capacity(Mode::ALL.len());
    for mode in Mode::ALL {
        let mut cases = Vec::with_capacity(super::corpus::QUERIES.len());
        for query in super::corpus::QUERIES {
            let ranked = mode.ranked(conn, scope_row, query.term)?;
            let expected: Vec<HitKey> = query.expected.iter().map(|raw| parse_key(raw)).collect();
            cases.push(score(query.id, &expected, &ranked));
        }
        let count = cases.len() as f64;
        let recall_at_k = cases.iter().map(|case| case.recall).sum::<f64>() / count;
        let mrr = cases.iter().map(|case| case.mrr).sum::<f64>() / count;
        reports.push(ModeReport {
            mode,
            recall_at_k,
            mrr,
            cases,
        });
    }
    Ok(reports)
}

/// Score one case: Recall@[`K`] over the gold ids that exist, and the reciprocal
/// rank of the first one reached.
fn score(case_id: &'static str, expected: &[HitKey], ranked: &[HitKey]) -> CaseScore {
    let hit_at = |key: &HitKey| ranked.iter().take(K).position(|ranked| ranked == key);
    let reached = expected.iter().filter(|key| hit_at(key).is_some()).count();
    let recall = if expected.is_empty() {
        0.0
    } else {
        reached as f64 / expected.len() as f64
    };
    let mrr = expected
        .iter()
        .filter_map(|key| ranked.iter().position(|ranked| ranked == key))
        .map(|position| 1.0 / (position + 1) as f64)
        .fold(0.0_f64, f64::max);
    CaseScore {
        case_id,
        recall,
        mrr,
        ranked: ranked.to_vec(),
    }
}
