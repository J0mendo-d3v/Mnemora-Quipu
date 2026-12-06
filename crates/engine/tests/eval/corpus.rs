//! The frozen retrieval gold set (round v1.7.0, T2 [S3,S5]; S3 of
//! `odd/tasks/v17-integrity-measure.md`, Mejora 16 of `docs/review/
//! MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md`).
//!
//! It measures retrieval; it never tunes it. The corpus is DATA here — a fixture
//! repository, the curated facts and edges over it, and the queries with the ids
//! a human would accept — and [`runner`](super::runner) reads it through the
//! engine's existing public entry points (`query::lexical_with_gate`,
//! `query::graph_neighbors`, `query::combined_rank`). Nothing in the production
//! pipeline learns about this file: no ranking knob, no ablation switch, no
//! config key (D8/D24 — the ranking constants stay compile-time).
//!
//! ## What is frozen, and what a change to it costs
//!
//! [`VERSION`] names the corpus revision and [`SHA256`] pins its exact content
//! ([`canonical`] is the hashed rendering). Editing a case, a fact, a query or
//! an expected id therefore fails `the_gold_corpus_is_frozen` until the hash and
//! the version are bumped together — that is the "frozen by version" rule
//! (Mejora 16 acceptance: "El corpus y sus hashes quedan congelados por
//! versión"). A new baseline is a NEW version with its own pinned numbers, never
//! a silent edit, because a shrunk gold set would look like an improvement.
//!
//! ## The three fields of one case
//!
//! - [`QUERIES`] — the questions. Each carries the ids a human reviewer judged
//!   relevant **by intent** (a login flow, the invoice ledger, the refresh
//!   tokens), never by what the engine happened to return: a gold set fitted to
//!   the answer measures nothing.
//! - [`FACTS`] / [`EDGES`] — the curated knowledge the queries are about, so the
//!   lexical and graph arms have the same graph the fixture repo's symbols join.
//! - [`FIXTURE_IDS`] — the id map the fixture produces (which row id each named
//!   declaration, fact and node got). These ids are identity bookkeeping, not
//!   relevance: the frozen insertion order makes them stable, and the test
//!   asserts the mapping so a fixture edit that shifts an id fails loudly
//!   instead of silently re-pointing a curated label.

/// Frozen corpus revision. Bump with [`SHA256`] and the pinned numbers in
/// `tests/eval.rs` whenever a case changes.
pub const VERSION: &str = "v17.0-1";

/// `sha256` of [`canonical`]: the frozen-content pin.
pub const SHA256: &str = "27a20feae1e52dd7ba92bdb4f310f7f8bb775d4a0adf64250604e2a99303483a";

/// One curated fact of the fixture graph: subject node, predicate, object node
/// and the rendered sentence the lexical index holds.
pub struct FactSeed {
    pub subject: &'static str,
    pub predicate: &'static str,
    pub object: &'static str,
    pub text: &'static str,
}

/// The curated facts, in the insertion order that fixes their row ids.
pub const FACTS: &[FactSeed] = &[
    FactSeed {
        subject: "AuthService",
        predicate: "validates",
        object: "Session tokens",
        text: "AuthService validates session tokens on every login.",
    },
    FactSeed {
        subject: "AuthService",
        predicate: "issues",
        object: "Refresh tokens",
        text: "AuthService issues refresh tokens for long-lived sessions.",
    },
    FactSeed {
        subject: "Billing service",
        predicate: "records",
        object: "Invoice ledger",
        text: "Billing service records every invoice in the ledger.",
    },
];

/// One curated edge (`mq_edges`) of the fixture graph — what the graph arm can
/// expand over.
pub struct EdgeSeed {
    pub source: &'static str,
    pub target: &'static str,
    pub relation: &'static str,
}

/// The curated edges, in the insertion order that fixes their row ids.
pub const EDGES: &[EdgeSeed] = &[
    EdgeSeed {
        source: "AuthService",
        target: "Session tokens",
        relation: "validates",
    },
    EdgeSeed {
        source: "AuthService",
        target: "Refresh tokens",
        relation: "issues",
    },
    EdgeSeed {
        source: "Billing service",
        target: "Invoice ledger",
        relation: "records",
    },
];

/// Every knowledge node the fixture writes, in insertion order (ids 1..n). The
/// three objects plus the two subjects are distinct nodes, and the third
/// subject (`Billing service`) is the only one with no lexical overlap with its
/// own neighbor — which is what makes the graph arm's contribution visible in
/// the pinned numbers.
pub const NODES: &[&str] = &[
    "AuthService",
    "Session tokens",
    "Refresh tokens",
    "Billing service",
    "Invoice ledger",
];

/// One retrieval case: the query, its kind and the ids a human accepts.
pub struct QueryCase {
    /// Stable case id (reported by the runner).
    pub id: &'static str,
    /// What the case exercises (Mejora 16's query families): `exact` (a symbol
    /// by name), `open` (a functionality in words), `business` (a term of the
    /// business rather than the code) or `route` (an HTTP path family).
    pub family: &'static str,
    /// The query text, exactly as a caller would type it.
    pub term: &'static str,
    /// The gold ids, as `"<kind>:<id>"` (`node`, `fact`, `symbol`).
    pub expected: &'static [&'static str],
}

/// The frozen corpus. Gold labels are curated by intent, in English and with the
/// business vocabulary the fixture uses (two of them — `billing`, `invoice` —
/// name the domain, not the declaration).
pub const QUERIES: &[QueryCase] = &[
    QueryCase {
        id: "exact-login",
        family: "exact",
        term: "login",
        expected: &["symbol:3", "fact:1"],
    },
    QueryCase {
        id: "open-refresh",
        family: "open",
        term: "refresh token",
        expected: &["symbol:4", "fact:2", "node:3"],
    },
    QueryCase {
        id: "business-billing",
        family: "business",
        term: "billing",
        expected: &["symbol:8", "node:4", "node:5", "fact:3"],
    },
    QueryCase {
        id: "business-invoice",
        family: "business",
        term: "invoice",
        expected: &["symbol:5", "symbol:6", "node:5", "fact:3"],
    },
    QueryCase {
        id: "open-session",
        family: "open",
        term: "session",
        expected: &["fact:1", "fact:2", "node:2"],
    },
    QueryCase {
        id: "route-login",
        family: "route",
        term: "login route",
        expected: &["symbol:7"],
    },
];

/// The id map the fixture produces — asserted by the test, so a fixture edit
/// that shifts an id fails instead of re-pointing a label. Symbols are
/// `<name>`; nodes and facts are their canonical name / first words.
pub const FIXTURE_IDS: &[(&str, &str)] = &[
    ("node:1", "AuthService"),
    ("node:2", "Session tokens"),
    ("node:3", "Refresh tokens"),
    ("node:4", "Billing service"),
    ("node:5", "Invoice ledger"),
    ("fact:1", "AuthService validates session tokens on every login."),
    ("fact:2", "AuthService issues refresh tokens for long-lived sessions."),
    ("fact:3", "Billing service records every invoice in the ledger."),
    ("symbol:1", "AuthService"),
    ("symbol:2", "verify"),
    ("symbol:3", "login"),
    ("symbol:4", "refreshToken"),
    ("symbol:5", "chargeInvoice"),
    ("symbol:6", "refundInvoice"),
    ("symbol:7", "LOGIN_ROUTE"),
    ("symbol:8", "BILLING_ROUTE"),
];

/// The fixture repository, relative to this file: the source the symbol ids come
/// from.
pub const FIXTURE_DIR: &str = "eval/fixture";

/// The fixture files in the order the test persists them (symbol ids depend on
/// it).
pub const FIXTURE_FILES: &[&str] = &["src/auth.ts", "src/billing.ts", "src/routes.ts"];

/// The hashed rendering of the corpus: one line per datum, in the frozen order,
/// with every `|` and newline in a label or query escaped, so two different
/// corpora can never render to the same text.
pub fn canonical() -> String {
    fn push(out: &mut String, parts: &[&str]) {
        let escaped: Vec<String> = parts
            .iter()
            .map(|part| part.replace('\\', "\\\\").replace('|', "\\|").replace('\n', "\\n"))
            .collect();
        out.push_str(&escaped.join("|"));
        out.push('\n');
    }
    let mut out = String::new();
    push(&mut out, &["version", VERSION]);
    for fact in FACTS {
        push(&mut out, &["fact", fact.subject, fact.predicate, fact.object, fact.text]);
    }
    for edge in EDGES {
        push(&mut out, &["edge", edge.source, edge.target, edge.relation]);
    }
    for node in NODES {
        push(&mut out, &["node", node]);
    }
    for case in QUERIES {
        push(&mut out, &["case", case.id, case.family, case.term]);
        for expected in case.expected {
            push(&mut out, &["expected", case.id, expected]);
        }
    }
    for file in FIXTURE_FILES {
        push(&mut out, &["file", file]);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join(FIXTURE_DIR)
            .join(file);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read the fixture source {}: {error}", path.display()));
        push(&mut out, &["source", file, source.trim_end()]);
    }
    for (key, name) in FIXTURE_IDS {
        push(&mut out, &["id", key, name]);
    }
    out
}
