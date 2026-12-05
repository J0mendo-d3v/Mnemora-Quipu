//! The incident ledger — migration 016 (round v1.5.x, T1 [S1,S2,S3];
//! `odd/tasks/incident-ledger.md`).
//!
//! A user of Mnemora records an INCIDENT from their own daily workflow: something
//! failed, something was missing, something was confusing (S1). This module is
//! that ledger's whole engine surface. It is not telemetry and it is not
//! auto-capture: a row exists because a human filed it, through
//! `mnemora incident` ([`crate`]'s CLI) or the `quipu_incident` tool — nothing
//! here runs on its own, and nothing here touches the network (S3).
//!
//! ## The rules this module owns
//!
//! - **A closed vocabulary, validated before the write.** [`CATEGORIES`] is the
//!   category list and the migration's CHECK repeats it in data; an omitted
//!   category defaults in ONE place ([`DEFAULT_CATEGORY`]), so neither the CLI
//!   nor the tool carries a second default.
//! - **The redaction gate runs first** ([`crate::knowledge::
//!   redact_declared_private`]): the text and every context value are rewritten
//!   before the row exists, so a declared-private span is never stored — and the
//!   empty text a redaction can leave behind is refused instead of filed.
//! - **Status moves only through [`resolve_incident`].** There is no trigger on
//!   the table and no automatic promotion (S2): `open` on arrival, `triaged`
//!   still waiting, and only `resolved`/`dismissed` leave the queue, at the
//!   moment a human decides.
//! - **The queue is a view, not a second table** (S5): [`waiting_count`] and
//!   [`waiting_by_category`] are what `/summary` reports as the `incident` kind
//!   beside the typed review candidates, so the developer reads ONE queue.
//! - **Nothing is deleted.** Closing seals a status; the text, the category, the
//!   context and the filing instant stay readable.
//!
//! Every function takes a `&rusqlite::Connection` like the other engine helpers,
//! so it composes inside [`crate::store::Store::write`] (one transaction) and the
//! daemon's `/summary` can read the counts inside the transaction it already
//! opens.

use rusqlite::{Connection, OptionalExtension, params};

use crate::knowledge::{json_string, redact_declared_private};
use crate::scope::ScopeId;
use crate::store::scope_bindings::ensure_scope;

/// The frozen category vocabulary (S1/S2). The migration's CHECK repeats it, so
/// a hand-written INSERT cannot store a word this list does not name.
pub const CATEGORIES: [&str; 4] = ["bug", "gap", "confusion", "perf"];

/// The category a filing that names none is stored under. One home: the CLI and
/// the tool both leave the choice to this module and read the stored value back.
pub const DEFAULT_CATEGORY: &str = "bug";

/// The frozen lifecycle vocabulary (S2), repeated by the migration's CHECK.
/// Only the first two wait; the last two are the decisions a human makes.
pub const STATUSES: [&str; 4] = ["open", "triaged", "resolved", "dismissed"];

/// The statuses that still wait on the developer — the queue's definition.
const WAITING: [&str; 2] = ["open", "triaged"];

/// One stored incident, as the database holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incident {
    pub id: i64,
    pub category: String,
    pub text: String,
    /// The session context the CLI cannot see, as stored JSON; `None` when the
    /// filing carried none.
    pub context_json: Option<String>,
    pub created_at: String,
    pub status: String,
}

/// The in-session context an agent can attach (S4): the tool that failed and the
/// query that answered nothing. The scope is not part of this struct — it is the
/// scope the row is filed in, added by [`file_incident`] so a caller cannot file
/// a context naming another project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IncidentContext<'a> {
    pub tool: Option<&'a str>,
    pub query: Option<&'a str>,
}

/// One incident to file. `category: None` takes [`DEFAULT_CATEGORY`].
#[derive(Debug, Clone, Copy)]
pub struct NewIncident<'a> {
    pub category: Option<&'a str>,
    pub text: &'a str,
    pub context: Option<IncidentContext<'a>>,
}

/// The two decisions that close an incident (S2). There is no third: a decision
/// is a typed value, never a free-form status string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// The incident was real and is handled.
    Resolved,
    /// The incident was recorded and needs no further work.
    Dismissed,
}

impl Resolution {
    fn as_str(self) -> &'static str {
        match self {
            Resolution::Resolved => "resolved",
            Resolution::Dismissed => "dismissed",
        }
    }
}

/// Everything this module refuses, each with the message the caller repeats (R2:
/// the refusal names the value and what to do about it).
#[derive(Debug, thiserror::Error)]
pub enum IncidentError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] crate::store::StoreError),
    #[error("incident text must not be empty (say what failed, was missing or was confusing)")]
    TextEmpty,
    #[error("category must be one of {vocabulary}, got {0:?}", vocabulary = CATEGORIES.join("|"))]
    UnknownCategory(String),
    #[error("incident {id} does not exist in scope {scope}")]
    NotFound { id: i64, scope: String },
    #[error("incident {id} is already {status}")]
    AlreadyClosed { id: i64, status: String },
}

/// File one incident (S1/S3): validate the category, redact, store, read back.
///
/// The order is the contract: nothing is written until both validations pass, so
/// a refused filing leaves not even a scope row behind.
pub fn file_incident(
    conn: &Connection,
    scope: &ScopeId,
    incident: &NewIncident<'_>,
) -> Result<Incident, IncidentError> {
    let category = incident.category.unwrap_or(DEFAULT_CATEGORY);
    if !CATEGORIES.contains(&category) {
        return Err(IncidentError::UnknownCategory(category.to_owned()));
    }
    // Redaction before the emptiness check: a text that was nothing but a
    // declared-private span is not an incident, it is an empty filing.
    let text = redact_declared_private(incident.text.trim());
    if text.trim().is_empty() {
        return Err(IncidentError::TextEmpty);
    }
    let context_json = incident
        .context
        .and_then(|context| context_json(context, &scope.to_string()));

    let scope_row = ensure_scope(conn, scope)?;
    conn.execute(
        "INSERT INTO mq_incidents (scope_id, category, text, context_json)
         VALUES (?1, ?2, ?3, ?4)",
        params![scope_row, category, text, context_json],
    )?;
    let id = conn.last_insert_rowid();
    read_incident(conn, scope_row, id)?
        .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows)
        .map_err(IncidentError::Sqlite)
}

/// The waiting incidents of one scope (S2/S4), in filing order. A scope nothing
/// was filed in answers an empty list and creates no row.
///
/// A plain `rusqlite::Result`, like the other read helpers: reading the ledger
/// has no domain refusal of its own, so it rides [`crate::store::Store::read`].
pub fn waiting_incidents(
    conn: &Connection,
    scope: &ScopeId,
) -> rusqlite::Result<Vec<Incident>> {
    let Some(scope_row) = find_scope_row(conn, scope)? else {
        return Ok(Vec::new());
    };
    let mut statement = conn.prepare(
        "SELECT id, category, text, context_json, created_at, status
           FROM mq_incidents
          WHERE scope_id = ?1 AND status IN ('open', 'triaged')
          ORDER BY id",
    )?;
    let rows = statement
        .query_map(params![scope_row], incident_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Close one incident with the human's decision (S2).
///
/// The ONLY status writer in the shipped surfaces: a waiting row becomes
/// `resolved` or `dismissed`, and a row that already left the queue is refused
/// with the status it holds — closing is not repeatable, and no other write path
/// touches `mq_incidents.status`.
pub fn resolve_incident(
    conn: &Connection,
    scope: &ScopeId,
    id: i64,
    resolution: Resolution,
) -> Result<Incident, IncidentError> {
    let canonical = scope.to_string();
    let Some(scope_row) = find_scope_row(conn, scope)? else {
        return Err(IncidentError::NotFound {
            id,
            scope: canonical,
        });
    };
    let Some(existing) = read_incident(conn, scope_row, id)? else {
        return Err(IncidentError::NotFound {
            id,
            scope: canonical,
        });
    };
    if !WAITING.contains(&existing.status.as_str()) {
        return Err(IncidentError::AlreadyClosed {
            id,
            status: existing.status,
        });
    }
    conn.execute(
        "UPDATE mq_incidents SET status = ?1
          WHERE id = ?2 AND scope_id = ?3 AND status IN ('open', 'triaged')",
        params![resolution.as_str(), id, scope_row],
    )?;
    read_incident(conn, scope_row, id)?
        .ok_or_else(|| rusqlite::Error::QueryReturnedNoRows)
        .map_err(IncidentError::Sqlite)
}

/// How many incidents still wait for one canonical scope id (the `incident`
/// queue kind `/summary` reports). A scope nothing was filed in answers `0`.
pub fn waiting_count(conn: &Connection, scope_id: &str) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*)
           FROM mq_incidents i JOIN mq_scopes s ON s.id = i.scope_id
          WHERE s.scope_id = ?1 AND i.status IN ('open', 'triaged')",
        params![scope_id],
        |row| row.get(0),
    )
}

/// The waiting incidents of one canonical scope id counted per category,
/// ordered by category — `/summary`'s `incidents_open` breakdown. A category
/// nothing waits under is simply absent here; the caller composes the full
/// vocabulary from [`CATEGORIES`], so the payload shape is stable.
pub fn waiting_by_category(
    conn: &Connection,
    scope_id: &str,
) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut statement = conn.prepare(
        "SELECT i.category, COUNT(*)
           FROM mq_incidents i JOIN mq_scopes s ON s.id = i.scope_id
          WHERE s.scope_id = ?1 AND i.status IN ('open', 'triaged')
          GROUP BY i.category ORDER BY i.category",
    )?;
    let rows = statement
        .query_map(params![scope_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect();
    rows
}

/// The stored row: the read every writer answers with, so a caller sees database
/// truth instead of the values it just sent.
fn read_incident(
    conn: &Connection,
    scope_row: i64,
    id: i64,
) -> rusqlite::Result<Option<Incident>> {
    conn.query_row(
        "SELECT id, category, text, context_json, created_at, status
           FROM mq_incidents WHERE id = ?1 AND scope_id = ?2",
        params![id, scope_row],
        incident_from_row,
    )
    .optional()
}

fn incident_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Incident> {
    Ok(Incident {
        id: row.get(0)?,
        category: row.get(1)?,
        text: row.get(2)?,
        context_json: row.get(3)?,
        created_at: row.get(4)?,
        status: row.get(5)?,
    })
}

/// The canonical scope's integer row, without creating one (a read never
/// writes).
fn find_scope_row(conn: &Connection, scope: &ScopeId) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM mq_scopes WHERE scope_id = ?1",
        params![scope.to_string()],
        |row| row.get(0),
    )
    .optional()
}

/// The stored `context_json` of one filing: the values the caller supplied,
/// each redacted, plus the scope the row belongs to. Absent (or empty) values are
/// omitted rather than stored as `null`, and a context with nothing to say is no
/// context at all (`None` → SQL NULL), so the CLI's filing and the tool's filing
/// differ by what they actually knew.
fn context_json(context: IncidentContext<'_>, scope: &str) -> Option<String> {
    let mut fields: Vec<String> = Vec::new();
    for (key, value) in [("tool", context.tool), ("query", context.query)] {
        let value = value.map(str::trim).filter(|value| !value.is_empty());
        if let Some(value) = value {
            fields.push(format!(
                "{}:{}",
                json_string(key),
                json_string(&redact_declared_private(value))
            ));
        }
    }
    if fields.is_empty() {
        return None;
    }
    fields.push(format!("{}:{}", json_string("scope"), json_string(scope)));
    Some(format!("{{{}}}", fields.join(",")))
}
