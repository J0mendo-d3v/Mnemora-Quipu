//! Scope row + external-project binding helpers (F1b, task T2 [S1,S4]).
//!
//! Contracts: `docs/plan.md` §2 (D5 real scopes — `owner/visibility/sync`
//! policies; D15 Engram binding fail-closed) and §4; migration
//! `002_scope_bindings.sql`. Both helpers take a `&rusqlite::Connection`, so
//! they compose inside [`crate::store::Store::write`] /
//! [`crate::store::Store::with_connection`] (a `Transaction` derefs to the
//! connection) and keep the one-writer discipline intact.

use rusqlite::{Connection, OptionalExtension, params};

use crate::scope::ScopeId;

/// v0 local-first scope policies (D5/D20): one local user, scope-local
/// visibility, no external sync. Scope is a data-partitioning key, never an
/// authorization decision.
const SCOPE_OWNER: &str = "local-user";
const SCOPE_VISIBILITY: &str = "scope-local";
const SCOPE_SYNC: &str = "none";

/// Row id of the `mq_scopes` row for `scope`, creating it on first use
/// (idempotent: the scope_id UNIQUE index makes repeated calls reuse the row).
pub fn ensure_scope(conn: &Connection, scope: &ScopeId) -> rusqlite::Result<i64> {
    let canonical = scope.to_string();
    conn.execute(
        "INSERT OR IGNORE INTO mq_scopes (scope_id, owner_user_id, visibility_policy, sync_policy)
         VALUES (?1, ?2, ?3, ?4)",
        params![canonical, SCOPE_OWNER, SCOPE_VISIBILITY, SCOPE_SYNC],
    )?;
    conn.query_row(
        "SELECT id FROM mq_scopes WHERE scope_id = ?1",
        params![canonical],
        |row| row.get(0),
    )
}

/// Active canonical scope id bound to an external project, if any (D15).
///
/// `scope_kind` is the frozen v1 vocabulary — `"engram"` (the table's CHECK
/// constraint rejects anything else). Only `binding_state = 'active'` rows are
/// visible; when history somehow holds several active rows the newest one wins,
/// and a missing or superseded binding stays `None` so the caller fails closed
/// instead of inventing a scope.
pub fn find_binding(
    conn: &Connection,
    scope_kind: &str,
    external_project: &str,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT scope_id FROM mq_scope_bindings
         WHERE scope_kind = ?1 AND external_project = ?2 AND binding_state = 'active'
         ORDER BY id DESC LIMIT 1",
        params![scope_kind, external_project],
        |row| row.get(0),
    )
    .optional()
}
