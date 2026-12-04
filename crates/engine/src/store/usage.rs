//! Usage counters (task C1 · S1) — migration 011 `mq_usage`.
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
//!   bounded by (scopes × vocabulary), not by traffic.
//! - **Accounting is not a graph write**: `record_usage` never creates a scope
//!   row. A read of a scope nothing was captured in is still served; it simply
//!   accrues nothing (the insert selects the existing scope row).
//! - **Best-effort by contract**: the daemon swallows the error of an append (a
//!   telemetry loss is never a failed read), so this is an `Err`-returning API
//!   the caller may — and does — ignore.
//! - **Writes ride the single writer channel** ([`Store::write`]: `BEGIN
//!   IMMEDIATE` on the one connection, D18), never a second connection.
//!
//! [`usage_totals`] takes a `&rusqlite::Connection` like the `freshness` helpers,
//! so `/summary` can read it inside the transaction it already opens and
//! `/status` inside its read channel — one implementation, two call sites.

use rusqlite::{Connection, params};

use super::{Store, StoreError};

/// The served-read vocabulary (S1): the read side of the eleven `quipu_*` tools
/// plus `/decisions`, named by the daemon's endpoint identity instead of a
/// second invented set of words.
///
/// The literals are the CHECK list of migration 011 (`mq_usage.kind`) and match
/// `endpoint_key` in the daemon, so one counter name cannot be spelled two
/// ways. Extending the vocabulary is a migration, never a caller's choice.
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
pub fn usage_totals(conn: &Connection, scope_id: &str) -> rusqlite::Result<UsageTotals> {
    // One aggregate over the upsert rows of the scope's integer row: the join
    // is on `mq_scopes.scope_id` (the canonical TEXT id) because that is what a
    // caller names. An unwritten scope matches no row and the COALESCEs answer
    // zeros — a scope nothing was served for reports zero, never an error.
    conn.query_row(
        "SELECT COALESCE(SUM(u.calls), 0), COALESCE(SUM(u.bytes_served), 0)
           FROM mq_usage u
           JOIN mq_scopes s ON s.id = u.scope_id
          WHERE s.scope_id = ?1",
        params![scope_id],
        |row| {
            Ok(UsageTotals {
                calls: row.get(0)?,
                bytes_served: row.get(1)?,
            })
        },
    )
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
    pub fn record_usage(
        &self,
        scope_id: &str,
        kind: UsageKind,
        bytes: i64,
    ) -> Result<(), StoreError> {
        self.write(|tx| {
            // One statement: the INSERT selects the existing scope row (so
            // accounting never creates a scope), and the upsert increments the
            // row it finds. `WHERE` before `ON CONFLICT` also settles SQLite's
            // INSERT…SELECT/upsert parsing ambiguity.
            tx.execute(
                "INSERT INTO mq_usage (scope_id, kind, calls, bytes_served)
                 SELECT s.id, ?2, 1, ?3 FROM mq_scopes s WHERE s.scope_id = ?1
                 ON CONFLICT(scope_id, kind) DO UPDATE SET
                     calls = calls + 1,
                     bytes_served = bytes_served + excluded.bytes_served",
                params![scope_id, kind.as_str(), bytes],
            )?;
            Ok(())
        })
    }
}
