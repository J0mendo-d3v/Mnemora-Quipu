//! The reverse index: source/path → facts — round v1.8.0, T2 [S5,S7]
//! (`odd/tasks/v18-resolution-kag.md` S5; KAG §5.5 of
//! `docs/review/MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md`).
//!
//! KAG §5.5 keeps typed cross-links between the structured knowledge and the
//! fragment that produced it, so retrieval runs in two directions. This graph
//! already stores both directions; what it could not answer was the inverse
//! question, *"which facts cite this source"*:
//!
//! | arrow | stored where | read by |
//! |---|---|---|
//! | fact → source | `mq_fact_evidence.source_id` (+ `source_locator`) | `/trace`, `/ku` |
//! | knowledge node ↔ code symbol | `mq_edges` (authored by `quipu_link`, D24-H3) | `/trace`, `/ku` |
//! | **source → facts** | the same evidence rows, read backwards | **this module** |
//! | **path → facts** | the evidence rows of that path's sources, plus the bridge edges of the symbols the file declares | **this module** |
//!
//! ## The two arms of a path read
//!
//! A repo-relative path reaches knowledge in two ways, and both are stored
//! relations rather than guesses:
//!
//! 1. **evidence locators** — an `mq_sources` row whose `uri` is that path (the
//!    form capture and the changelog reader write) and the evidence rows citing
//!    it, locator included;
//! 2. **bridge-linked symbols** — the `mq_code_symbols` the file declares,
//!    projected onto `mq_nodes` (`node_type = 'code_symbol'`, migration 017's
//!    bridge key shape), the `mq_edges` touching those nodes, and the facts whose
//!    subject or object is the other end of such an edge.
//!
//! A fact reached by both arms is ONE row carrying both proofs (`locators` and
//! `symbols`), never two rows.
//!
//! ## Read-only, capped, deterministic
//!
//! Every function here reads. Nothing mints an edge (D24-H3), records an access
//! (D27-PA5: an inverse lookup is not retrieval salience), or writes a fact.
//! Rows are ordered by fact id and the page is capped at `max_rows` WHOLE rows
//! ([`CitingFact`]) with `truncated` reporting every drop, so a heavily cited
//! source cannot turn one read into an unbounded answer (D28-P5). The daemon
//! applies its byte budget on top of this row cap.
//!
//! Cold facts (migration 013's archive) are **not** in the answer: the archive is
//! history, and a "which facts cite this" read names live claims. That is stated
//! here rather than left to be discovered.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};

/// The two identities one scope has in this schema, kept apart on purpose.
///
/// `mq_scopes.id` is the INTEGER row id, and the code-graph columns
/// (`mq_edges.scope_id`, `mq_facts.scope_id`, `mq_nodes.scope_id`,
/// `mq_sources.scope_id` — whose TEXT affinity stores the row id) hold it;
/// `mq_scopes.scope_id` is the canonical `<project>@<8hex>` TEXT the caller
/// names, and `mq_files`/`mq_code_symbols` hold it. A read that crosses both
/// families needs both, exactly like [`crate::ku`].
struct ScopeKey {
    row: i64,
    canonical: String,
}

impl ScopeKey {
    fn load(conn: &Connection, canonical: &str) -> rusqlite::Result<Option<ScopeKey>> {
        conn.query_row(
            "SELECT id FROM mq_scopes WHERE scope_id = ?1",
            params![canonical],
            |row| row.get(0),
        )
        .optional()
        .map(|row| {
            row.map(|row| ScopeKey {
                row,
                canonical: canonical.to_owned(),
            })
        })
    }
}

/// Most facts one page reports. A source cited by a whole corpus is still one
/// bounded answer; the caller's byte budget trims further.
pub const FACT_CAP: usize = 200;

/// One fact reached from a source or a path, with the proofs that reached it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitingFact {
    pub fact_id: i64,
    pub predicate: String,
    pub fact_text: Option<String>,
    pub lifecycle_state: String,
    pub derived_freshness: String,
    /// Evidence locators that cite the path/source (arm 1), in evidence order.
    pub locators: Vec<String>,
    /// Bridged symbol qualified names that reach the fact (arm 2), in name order.
    pub symbols: Vec<String>,
}

/// One source's identity, as a reverse read reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIdentity {
    pub id: i64,
    pub source_type: String,
    pub uri: String,
}

/// One source with the facts that cite it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFacts {
    pub source: SourceIdentity,
    pub page: FactsPage,
}

/// One page of facts plus what the row cap left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactsPage {
    pub rows: Vec<CitingFact>,
    /// Facts the read found, before the cap.
    pub total: usize,
    /// `true` exactly when the cap dropped at least one fact.
    pub truncated: bool,
}

impl FactsPage {
    /// Order every row's proofs and the page by fact id, then apply the cap: two
    /// reads of the same data are byte-identical, and the cut is a whole-row one.
    fn from_rows(mut rows: Vec<CitingFact>) -> FactsPage {
        for row in &mut rows {
            row.locators.sort();
            row.symbols.sort();
            row.locators.dedup();
            row.symbols.dedup();
        }
        rows.sort_by_key(|row| row.fact_id);
        let total = rows.len();
        let truncated = total > FACT_CAP;
        rows.truncate(FACT_CAP);
        FactsPage {
            rows,
            total,
            truncated,
        }
    }
}

/// The facts whose evidence cites `source_id` — `None` when that source is not a
/// source of this scope (the daemon's legible `404`, never an empty page that
/// would read as "nothing cites it").
pub fn facts_for_source(
    conn: &Connection,
    canonical_scope: &str,
    source_id: i64,
) -> rusqlite::Result<Option<SourceFacts>> {
    let Some(scope) = ScopeKey::load(conn, canonical_scope)? else {
        return Ok(None);
    };
    let source: Option<SourceIdentity> = conn
        .query_row(
            "SELECT id, source_type, uri FROM mq_sources WHERE id = ?1 AND scope_id = ?2",
            params![source_id, scope.row],
            |row| {
                Ok(SourceIdentity {
                    id: row.get(0)?,
                    source_type: row.get(1)?,
                    uri: row.get(2)?,
                })
            },
        )
        .optional()?;
    let Some(source) = source else {
        return Ok(None);
    };
    let rows = conn
        .prepare(
            "SELECT f.id, f.predicate, f.fact_text, f.lifecycle_state, f.derived_freshness,
                    ev.source_locator
               FROM mq_fact_evidence ev
               JOIN mq_facts f ON f.id = ev.fact_id
              WHERE ev.source_id = ?1 AND f.scope_id = ?2
              ORDER BY f.id, ev.id",
        )?
        .query_map(params![source_id, scope.row], read_evidence_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Two evidence lines of one fact cite the same source as TWO rows; a reader
    // asking "which facts" gets one row per fact, carrying both locators.
    let mut facts: BTreeMap<i64, CitingFact> = BTreeMap::new();
    for row in rows {
        merge(&mut facts, row);
    }
    Ok(Some(SourceFacts {
        source,
        page: FactsPage::from_rows(facts.into_values().collect()),
    }))
}

/// The facts a repo-relative `path` reaches through its evidence locators and its
/// bridge-linked symbols (module docs). A path nothing cites answers an empty
/// page: a path is not an identity of the store, so there is nothing to 404.
pub fn facts_for_path(
    conn: &Connection,
    canonical_scope: &str,
    path: &str,
) -> rusqlite::Result<FactsPage> {
    let Some(scope) = ScopeKey::load(conn, canonical_scope)? else {
        return Ok(FactsPage::from_rows(Vec::new()));
    };
    let mut facts: BTreeMap<i64, CitingFact> = BTreeMap::new();

    // Arm 1: sources whose uri is this path, and the facts citing them.
    let evidence_rows = conn
        .prepare(
            "SELECT f.id, f.predicate, f.fact_text, f.lifecycle_state, f.derived_freshness,
                    ev.source_locator
               FROM mq_fact_evidence ev
               JOIN mq_sources src ON src.id = ev.source_id
               JOIN mq_facts f ON f.id = ev.fact_id
              WHERE src.scope_id = ?1 AND src.uri = ?2
              ORDER BY f.id, ev.id",
        )?
        .query_map(params![scope.row, path], read_evidence_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in evidence_rows {
        merge(&mut facts, row);
    }

    // Arm 2: the file's declarations → their projected nodes → the bridge edges
    // touching them → the facts at the other end.
    let symbol_rows = conn
        .prepare(
            "SELECT f.id, f.predicate, f.fact_text, f.lifecycle_state, f.derived_freshness,
                    n.canonical_name
               FROM mq_code_symbols sy
               JOIN mq_files mf ON mf.id = sy.file_id
               JOIN mq_nodes n
                 ON n.scope_id = ?3
                AND n.node_type = 'code_symbol'
                AND n.canonical_name = sy.qualified_name
               JOIN mq_edges e
                 ON e.scope_id = ?3
                AND (e.source_node_id = n.id OR e.target_node_id = n.id)
               JOIN mq_facts f
                 ON f.scope_id = ?3
                AND (f.subject_node_id = CASE
                         WHEN e.source_node_id = n.id THEN e.target_node_id
                         ELSE e.source_node_id
                     END
                  OR f.object_node_id = CASE
                         WHEN e.source_node_id = n.id THEN e.target_node_id
                         ELSE e.source_node_id
                     END)
              WHERE mf.scope_id = ?1 AND mf.path = ?2
              ORDER BY f.id, n.canonical_name",
        )?
        .query_map(params![scope.canonical, path, scope.row], |row| {
            let symbol: String = row.get(5)?;
            Ok(CitingFact {
                fact_id: row.get(0)?,
                predicate: row.get(1)?,
                fact_text: row.get(2)?,
                lifecycle_state: row.get(3)?,
                derived_freshness: row.get(4)?,
                locators: Vec::new(),
                symbols: vec![symbol],
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for row in symbol_rows {
        merge(&mut facts, row);
    }

    Ok(FactsPage::from_rows(facts.into_values().collect()))
}

/// One evidence-joined fact row: the fact columns plus the locator that cited it.
fn read_evidence_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CitingFact> {
    let locator: Option<String> = row.get(5)?;
    Ok(CitingFact {
        fact_id: row.get(0)?,
        predicate: row.get(1)?,
        fact_text: row.get(2)?,
        lifecycle_state: row.get(3)?,
        derived_freshness: row.get(4)?,
        locators: locator.into_iter().collect(),
        symbols: Vec::new(),
    })
}

/// Fold one reached row into the page: one fact is one row, with every proof it
/// earned (a locator from each evidence line, a name from each bridged symbol).
fn merge(facts: &mut BTreeMap<i64, CitingFact>, row: CitingFact) {
    match facts.get_mut(&row.fact_id) {
        Some(existing) => {
            for locator in row.locators {
                if !existing.locators.contains(&locator) {
                    existing.locators.push(locator);
                }
            }
            for symbol in row.symbols {
                if !existing.symbols.contains(&symbol) {
                    existing.symbols.push(symbol);
                }
            }
        }
        None => {
            facts.insert(row.fact_id, row);
        }
    }
}
