//! Usage counters (task C1 · S1) — migration 011 `mq_usage`, plus the free-form
//! kind table of migration 015 (`mq_usage_free`, round v1.5.0 T1 (S1,S3)).
//!
//! Contract: `odd/tasks/usage-metrics-and-hooks.md` S1. For every reading
//! endpoint the daemon serves, accumulate `calls` and `bytes_served` per scope,
//! so `quipu_status`/`/summary` can report bytes served instead of a
//! speculative "tokens saved" estimate (deferred, L2).
//!
//! Rules this module owns:
//!
//! - **One upsert row per `(scope, kind)`** ([`Store::record_usage`]): the
//!   append increments, so a reader never sums an append log and the table stays
//!   bounded by (scopes × kinds), not by traffic.
//! - **Two tables, one number** (`UsageKind::table`): the seven kinds of
//!   migration 011 keep accruing in `mq_usage`, and a kind outside that CHECK
//!   list accrues in `mq_usage_free` (migration 015) instead. A `(scope, kind)`
//!   pair therefore lives in exactly one table, so [`usage_totals`] and
//!   [`usage_by_kind`] sum two disjoint sets and cannot count one read twice.
//!   Adding a read kind is a code change, never a migration (and never a
//!   destructive rebuild of 011's CHECK, which SQLite cannot alter).
//! - **Accounting is not a graph write**: `record_usage` never creates a scope
//!   row. A read of a scope nothing was captured in is still served; it simply
//!   accrues nothing (the insert selects the existing scope row).
//! - **Best-effort by contract**: the daemon swallows the error of an append (a
//!   telemetry loss is never a failed read), so this is an `Err`-returning API
//!   the caller may — and does — ignore.
//! - **Writes ride the single writer channel** ([`Store::write`]: `BEGIN
//!   IMMEDIATE` on the one connection, D18), never a second connection.
//!
//! [`usage_totals`] and [`usage_by_kind`] take a `&rusqlite::Connection` like
//! the `freshness` helpers, so `/summary` can read them inside the transaction
//! it already opens and `/status` inside its read channel — one implementation,
//! two call sites.

use rusqlite::{Connection, params};

use super::{Store, StoreError};

/// The counter table that holds the seven frozen v1 kinds (migration 011). Its
/// `kind` CHECK list is frozen data: nothing writes a kind here that the list
/// does not name, which is why 015 added a table instead of rewriting it.
const FROZEN_KINDS_TABLE: &str = "mq_usage";

/// The free-form kind table (migration 015): where a read kind outside
/// migration 011's CHECK list accrues.
const FREE_KINDS_TABLE: &str = "mq_usage_free";

/// The served-read vocabulary (S1): the read side of every `quipu_*` tool plus
/// `/decisions`, named by the daemon's endpoint identity instead of a second
/// invented set of words.
///
/// The first seven literals are the CHECK list of migration 011
/// (`mq_usage.kind`) and match `endpoint_key` in the daemon, so one counter name
/// cannot be spelled two ways. A kind added after v1 (`/entity`, migration 015)
/// keeps the same rule — the daemon's endpoint identity — and accrues in the
/// free-form table instead, so growing this enum is a code change and never a
/// migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageKind {
    /// `quipu_brief` → `GET /summary`.
    Summary,
    /// `quipu_search` → `GET /search`.
    Search,
    /// `quipu_graph_query` + `quipu_code_map` → `GET /graph/query`.
    GraphQuery,
    /// `quipu_trace` → `GET /trace/{id}`.
    Trace,
    /// `quipu_review`'s list action → `POST /review` (a decision is a write).
    Review,
    /// `quipu_status` → `GET /status`.
    Status,
    /// `GET /decisions` — the decision briefing.
    Decisions,
    /// `quipu_entity_partners` → `GET /entity/{id}/partners` (round v1.5.0).
    EntityPartners,
    /// `GET /indexes` — the declared index registry (round v1.6.0).
    Indexes,
    /// `GET /ku/{fact_id}` — the Knowledge Unit reader (round v1.6.0).
    KnowledgeUnit,
    /// `GET /source/{id}/facts` — the reverse index by source (round v1.8.0).
    SourceFacts,
    /// `GET /file/facts?path=` — the reverse index by path (round v1.8.0).
    FileFacts,
}

impl UsageKind {
    /// The stored literal: the daemon's endpoint key for this read.
    pub fn as_str(self) -> &'static str {
        match self {
            UsageKind::Summary => "/summary",
            UsageKind::Search => "/search",
            UsageKind::GraphQuery => "/graph/query",
            UsageKind::Trace => "/trace",
            UsageKind::Review => "/review",
            UsageKind::Status => "/status",
            UsageKind::Decisions => "/decisions",
            UsageKind::EntityPartners => "/entity",
            UsageKind::Indexes => "/indexes",
            UsageKind::KnowledgeUnit => "/ku",
            UsageKind::SourceFacts => "/source",
            UsageKind::FileFacts => "/file",
        }
    }

    /// The counter table this kind's row lives in — the ONE place the routing is
    /// decided, so no caller can file a kind in the table its rows are not in.
    ///
    /// The seven frozen kinds of migration 011 keep their table (its CHECK list
    /// is frozen data, and no row of it is rewritten); everything else accrues in
    /// the free-form table of migration 015.
    fn table(self) -> &'static str {
        match self {
            UsageKind::Summary
            | UsageKind::Search
            | UsageKind::GraphQuery
            | UsageKind::Trace
            | UsageKind::Review
            | UsageKind::Status
            | UsageKind::Decisions => FROZEN_KINDS_TABLE,
            UsageKind::EntityPartners
            | UsageKind::Indexes
            | UsageKind::KnowledgeUnit
            | UsageKind::SourceFacts
            | UsageKind::FileFacts => FREE_KINDS_TABLE,
        }
    }
}

/// One scope's usage totals: `calls` served reads carrying `bytes_served`
/// payload bytes, summed over every kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsageTotals {
    pub calls: i64,
    pub bytes_served: i64,
}

/// Totals of one canonical scope id.
///
/// A scope with no counter row — and equally a scope id with no `mq_scopes` row
/// at all — answers [`UsageTotals::default`]: "nothing was served for it yet" is
/// an answer, not an error, so neither read surface has to special-case a fresh
/// project.
///
/// The two counter tables are summed as disjoint sets (`UNION ALL` over each
/// table's rows for the scope): the writer files a `(scope, kind)` pair in
/// exactly one of them (see `UsageKind::table`), so this is one number, never a
/// double count.
pub fn usage_totals(conn: &Connection, scope_id: &str) -> rusqlite::Result<UsageTotals> {
    // One aggregate over the upsert rows of the scope's integer row: the join
    // is on `mq_scopes.scope_id` (the canonical TEXT id) because that is what a
    // caller names. An unwritten scope matches no row and the COALESCEs answer
    // zeros — a scope nothing was served for reports zero, never an error.
    conn.query_row(
        "SELECT COALESCE(SUM(calls), 0), COALESCE(SUM(bytes_served), 0)
           FROM (SELECT u.calls, u.bytes_served
                   FROM mq_usage u
                   JOIN mq_scopes s ON s.id = u.scope_id
                  WHERE s.scope_id = ?1
                 UNION ALL
                 SELECT f.calls, f.bytes_served
                   FROM mq_usage_free f
                   JOIN mq_scopes s ON s.id = f.scope_id
                  WHERE s.scope_id = ?1)",
        params![scope_id],
        |row| {
            Ok(UsageTotals {
                calls: row.get(0)?,
                bytes_served: row.get(1)?,
            })
        },
    )
}

/// Per-kind totals of one canonical scope id, ordered by kind — what
/// `/status|summary` list beside the summed totals, so a caller reads WHERE the
/// scope's bytes went instead of only how many there were.
///
/// A scope with no counter row answers an empty list ("nothing was served yet"),
/// never an error and never a placeholder entry.
pub fn usage_by_kind(
    conn: &Connection,
    scope_id: &str,
) -> rusqlite::Result<Vec<(String, UsageTotals)>> {
    let mut statement = conn.prepare(
        "SELECT kind, SUM(calls), SUM(bytes_served)
           FROM (SELECT u.kind, u.calls, u.bytes_served
                   FROM mq_usage u
                   JOIN mq_scopes s ON s.id = u.scope_id
                  WHERE s.scope_id = ?1
                 UNION ALL
                 SELECT f.kind, f.calls, f.bytes_served
                   FROM mq_usage_free f
                   JOIN mq_scopes s ON s.id = f.scope_id
                  WHERE s.scope_id = ?1)
          GROUP BY kind
          ORDER BY kind",
    )?;
    let rows = statement.query_map(params![scope_id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            UsageTotals {
                calls: row.get(1)?,
                bytes_served: row.get(2)?,
            },
        ))
    })?;
    rows.collect()
}

impl Store {
    /// Record one served read: increment `calls` and add `bytes` to
    /// `bytes_served` for `(scope_id, kind)`.
    ///
    /// One `INSERT … ON CONFLICT … DO UPDATE` statement inside [`Store::write`]
    /// (`BEGIN IMMEDIATE`, the single writer channel), so concurrent reads can
    /// never lose an increment and no second connection is opened. The insert
    /// selects the existing `mq_scopes` row and therefore creates none: usage is
    /// attributed to a project that already exists, and accounting never writes
    /// to the graph.
    ///
    /// The table is `UsageKind::table`'s choice, never the caller's: the seven
    /// frozen kinds of migration 011 keep their table and a later kind accrues in
    /// the free-form table of migration 015, so one `(scope, kind)` row exists in
    /// exactly one place.
    pub fn record_usage(
        &self,
        scope_id: &str,
        kind: UsageKind,
        bytes: i64,
    ) -> Result<(), StoreError> {
        // The table name comes from the enum above (a closed match on a typed
        // value), so no caller-supplied text reaches this statement.
        let table = kind.table();
        self.write(|tx| {
            // One statement: the INSERT selects the existing scope row (so
            // accounting never creates a scope), and the upsert increments the
            // row it finds. `WHERE` before `ON CONFLICT` also settles SQLite's
            // INSERT…SELECT/upsert parsing ambiguity.
            tx.execute(
                &format!(
                    "INSERT INTO {table} (scope_id, kind, calls, bytes_served)
                     SELECT s.id, ?2, 1, ?3 FROM mq_scopes s WHERE s.scope_id = ?1
                     ON CONFLICT(scope_id, kind) DO UPDATE SET
                         calls = calls + 1,
                         bytes_served = bytes_served + excluded.bytes_served"
                ),
                params![scope_id, kind.as_str(), bytes],
            )?;
            Ok(())
        })
    }
}
