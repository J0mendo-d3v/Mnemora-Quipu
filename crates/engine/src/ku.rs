//! The Knowledge Unit reader — round v1.6.0, T2 [S3,S4,S5]
//! (`odd/tasks/kag-lite-v16.md`; KAG's Knowledge Unit, adopted structurally).
//!
//! A **Knowledge Unit** is not a new table: `mq_facts` already carries
//! subject/predicate/object, its bitemporal columns, its provenance, its
//! evidence rows and its lifecycle. The unit is the DECLARATION of that shape as
//! the unit of retrieval — one fact *plus everything that makes it a claim*,
//! reachable from every index the registry declares (S2/S3):
//!
//! | component | where it comes from |
//! |---|---|
//! | the fact row | `mq_facts` |
//! | its evidence rows | `mq_fact_evidence`, classified by [`crate::trace`] |
//! | its version history | `mq_source_versions` of the sources it cites ([`versions_for_source`]) |
//! | its linked code symbols | the bridge edges touching it, resolved to `mq_code_symbols` at **either** end |
//! | its freshness verdict | [`crate::trace`] — the same rule `/trace` reports |
//! | its topic/scope context | the subject/object nodes and the canonical scope id |
//!
//! ## One verdict rule, not two
//!
//! The verdict is NOT restated here: [`knowledge_unit_with_limits`] calls
//! [`crate::trace::trace_fact_with_limits`] and reuses its `verdict`/`reason`,
//! so a unit and a trace of the same fact can never disagree — including the
//! honesty line that a stored fact with no evidence is never `active`
//! (no_evidence), and the `expired → needs_review` delicacy (D25: a reached
//! declared expiry is a review trigger, never an automatic supersede).
//!
//! ## Both ends of the bridge
//!
//! `quipu_link`'s canonical forms put the knowledge end at `source` and the
//! projected code symbol at `target` (`implemented_as`, `observed_in`), but the
//! vocabulary does not forbid the other direction, so a symbol counts as linked
//! when it is either end of an edge that touches the fact's subject or object.
//! The symbol end is recognized by the frozen v1.1 projection
//! (`node_type = 'code_symbol'`, `canonical_name` = the qualified name) and
//! resolved to its `mq_code_symbols` row by that qualified name; a projected
//! node whose symbol row is gone (a re-index leaves the projection behind)
//! still reports its identity with the symbol fields absent — the unit never
//! hides a link it holds.
//!
//! ## Read-only, and budgeted by the caller
//!
//! Reading a unit writes nothing: no edge (D24-H3 — `quipu_link` stays the sole
//! bridge author, pinned by `tests/ku.rs`), no access-log row, no freshness
//! transition. The D28-P5 byte budget is the daemon's to spend on the payload it
//! serves; this module hands back the whole unit so every component stays
//! auditable, and the reader has its own row cap ([`SYMBOL_CAP`]) so a heavily
//! bridged fact cannot turn one unit into an unbounded scan.

use std::collections::BTreeSet;

use rusqlite::{Connection, params};

use crate::changelog::{StoredVersion, versions_for_source};
use crate::query::RetrievalLimits;
use crate::trace::{self, EvidenceLine, Verdict};

/// Most linked code symbols one unit reports. A fact is bridged to a handful of
/// symbols; the cap keeps a pathological graph from turning the unit reader into
/// a listing. The daemon's byte budget trims what the cap lets through.
pub const SYMBOL_CAP: usize = 50;

/// One graph node of the unit's context (its subject, or a node object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitNode {
    pub id: i64,
    pub node_type: String,
    pub name: String,
}

/// The fact's object: a node of the graph, or a scalar value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnitObject {
    Node(UnitNode),
    Value(String),
}

/// One code symbol the bridge links to this fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedSymbol {
    /// The bridge edge it was read through.
    pub edge_id: i64,
    /// `mq_edges.relation_type` — one literal of the frozen D4 vocabulary.
    pub relation: String,
    /// Which end of the edge the symbol sits at: `source` or `target`.
    pub end: &'static str,
    /// `mq_nodes.id` of the projected `code_symbol` node.
    pub node_id: i64,
    /// The symbol's identity: `mq_nodes.canonical_name` (the qualified name).
    pub qualified_name: String,
    /// The resolved `mq_code_symbols` row, absent when the projection outlived
    /// its symbol (a re-index leaves the node behind).
    pub symbol_id: Option<i64>,
    /// `mq_code_symbols.kind`, when the row resolved.
    pub kind: Option<String>,
    /// Repo-relative path of the symbol's file, when the row resolved.
    pub path: Option<String>,
    /// Declaration lines, when the row resolved.
    pub start_line: Option<i64>,
    pub end_line: Option<i64>,
}

/// One fact as a Knowledge Unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeUnit {
    pub fact_id: i64,
    /// Canonical scope id (`<project>@<8hex>`) the fact belongs to.
    pub scope: String,
    /// The subject node (the unit's topic).
    pub topic: UnitNode,
    pub object: UnitObject,
    pub predicate: String,
    pub fact_text: Option<String>,
    pub lifecycle_state: String,
    pub derived_freshness: String,
    pub expires_at: Option<String>,
    pub superseded_by: Option<i64>,
    pub recorded_at: String,
    pub attributes_json: String,
    /// The fact's evidence rows, classified by the trace machinery.
    pub evidences: Vec<EvidenceLine>,
    /// The version history of the sources the evidence cites, by source id then
    /// row id.
    pub versions: Vec<StoredVersion>,
    /// The code symbols bridged to this fact, at either end of the edge.
    pub symbols: Vec<LinkedSymbol>,
    /// The freshness verdict (see the module docs: the trace's own).
    pub verdict: Verdict,
    /// The verdict's stable reason literal.
    pub reason: &'static str,
}

/// Read one fact as a Knowledge Unit with the configured retrieval budgets
/// ([`RetrievalLimits::load`]).
///
/// Returns `rusqlite::Error::QueryReturnedNoRows` when the id names no fact — the
/// daemon turns that into its legible 404 instead of serving an empty unit.
pub fn knowledge_unit(conn: &Connection, fact_id: i64) -> rusqlite::Result<KnowledgeUnit> {
    knowledge_unit_with_limits(conn, fact_id, &RetrievalLimits::load())
}

/// [`knowledge_unit`] with explicit budgets, so a test never depends on the
/// machine's config.
pub fn knowledge_unit_with_limits(
    conn: &Connection,
    fact_id: i64,
    limits: &RetrievalLimits,
) -> rusqlite::Result<KnowledgeUnit> {
    // The verdict, the evidence rows and the edge view are the trace's: one
    // call, one rule (see the module docs).
    let report = trace::trace_fact_with_limits(conn, fact_id, limits)?;

    // The context the trace does not carry: the canonical scope and the two
    // named ends of the fact.
    let (scope_row, scope, subject_node_id, object_node_id, object_value) = conn.query_row(
        "SELECT f.scope_id, s.scope_id, f.subject_node_id, f.object_node_id, f.object_value
           FROM mq_facts f
           JOIN mq_scopes s ON s.id = f.scope_id
          WHERE f.id = ?1",
        params![fact_id],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        },
    )?;

    let topic = read_node(conn, subject_node_id)?;
    let object = match object_node_id {
        Some(node_id) => UnitObject::Node(read_node(conn, node_id)?),
        // A scalar object is stored as the value it is; a fact with neither is
        // stored as the empty claim it is, never as an invented node.
        None => UnitObject::Value(object_value.unwrap_or_default()),
    };

    // The two derived halves are read before the struct is built, so the
    // borrowed scope id of the symbol query cannot outlive its owner.
    let versions = read_versions(conn, &report.evidences)?;
    let symbols = read_symbols(conn, scope_row, &scope, subject_node_id, object_node_id)?;

    Ok(KnowledgeUnit {
        fact_id: report.fact_id,
        scope,
        topic,
        object,
        predicate: report.predicate,
        fact_text: report.fact_text,
        lifecycle_state: report.lifecycle_state,
        derived_freshness: report.derived_freshness,
        expires_at: report.expires_at,
        superseded_by: report.superseded_by,
        recorded_at: report.recorded_at,
        attributes_json: report.attributes_json,
        versions,
        symbols,
        evidences: report.evidences,
        verdict: report.verdict,
        reason: report.reason,
    })
}

/// One node of the unit's context.
fn read_node(conn: &Connection, node_id: i64) -> rusqlite::Result<UnitNode> {
    conn.query_row(
        "SELECT id, node_type, canonical_name FROM mq_nodes WHERE id = ?1",
        params![node_id],
        |row| {
            Ok(UnitNode {
                id: row.get(0)?,
                node_type: row.get(1)?,
                name: row.get(2)?,
            })
        },
    )
}

/// The version history of every source the fact's evidence cites, in source-id
/// order (then row id, which is the file order of the parse that wrote them).
///
/// Distinct source ids only: two locators of one source are one version history,
/// not two. Silence stays silence — a cited source with no version row
/// contributes nothing, which is "no history recorded", never "no source".
fn read_versions(
    conn: &Connection,
    evidences: &[EvidenceLine],
) -> rusqlite::Result<Vec<StoredVersion>> {
    let sources: BTreeSet<i64> = evidences.iter().filter_map(|line| line.source_id).collect();
    let mut versions = Vec::new();
    for source_id in sources {
        versions.extend(versions_for_source(conn, source_id)?);
    }
    Ok(versions)
}

/// The code symbols bridged to this fact, at either end of the edge, ordered by
/// edge id then symbol node (deterministic, no rowid luck).
///
/// The end is decided inside the query (`source`/`target`), and the symbol row is
/// LEFT JOINed so a lingering projection still reports its identity (see the
/// module docs).
fn read_symbols(
    conn: &Connection,
    scope_row: i64,
    canonical: &str,
    subject_node_id: i64,
    object_node_id: Option<i64>,
) -> rusqlite::Result<Vec<LinkedSymbol>> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT e.id AS edge_id,
                e.relation_type,
                CASE WHEN n.id = e.source_node_id THEN 'source' ELSE 'target' END AS edge_end,
                n.id AS node_id,
                n.canonical_name,
                sy.id AS symbol_id,
                sy.kind,
                f.path,
                sy.start_line,
                sy.end_line
           FROM mq_edges e
           JOIN mq_nodes n
             ON n.scope_id = ?1
            AND n.node_type = 'code_symbol'
            AND (n.id = e.source_node_id OR n.id = e.target_node_id)
           LEFT JOIN mq_code_symbols sy
             ON sy.scope_id = ?2
            AND sy.qualified_name = n.canonical_name
           LEFT JOIN mq_files f ON f.id = sy.file_id
          WHERE e.scope_id = ?1
            AND (e.source_node_id IN (?3, COALESCE(?4, ?3))
                 OR e.target_node_id IN (?3, COALESCE(?4, ?3)))
          ORDER BY e.id ASC, n.id ASC, sy.start_line ASC, sy.id ASC
          LIMIT ?5",
    )?;
    let rows = statement.query_map(
        params![
            scope_row,
            canonical,
            subject_node_id,
            object_node_id,
            SYMBOL_CAP as i64
        ],
        |row| {
            Ok(LinkedSymbol {
                edge_id: row.get(0)?,
                relation: row.get(1)?,
                end: if row.get::<_, String>(2)? == "source" {
                    "source"
                } else {
                    "target"
                },
                node_id: row.get(3)?,
                qualified_name: row.get(4)?,
                symbol_id: row.get(5)?,
                kind: row.get(6)?,
                path: row.get(7)?,
                start_line: row.get(8)?,
                end_line: row.get(9)?,
            })
        },
    )?;
    rows.collect()
}
