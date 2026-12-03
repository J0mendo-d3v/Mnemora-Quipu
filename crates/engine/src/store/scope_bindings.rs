//! Scope row + external-project binding helpers (F1b, task T2 [S1,S4]).
//!
//! Contracts: `docs/plan.md` §2 (D5 real scopes — `owner/visibility/sync`
//! policies; D15 Engram binding fail-closed) and §4; migration
//! `002_scope_bindings.sql`. Every helper takes a `&rusqlite::Connection`, so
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

/// The frozen v1 `scope_kind` vocabulary (D15/PA9, migration 002 CHECK).
pub const ENGRAM_SCOPE_KIND: &str = "engram";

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

/// Write half of the D15 binding table (S17): map `scope` to `engram_project`.
///
/// This is the human-curated writer — nothing in the pipeline calls it, because
/// an invented binding would silently move every promoted episode ref. It is
/// the exact inverse of [`find_binding`]: after `bind`, that lookup resolves
/// `engram_project` to `scope`.
///
/// Rules, inside the caller's transaction ([`crate::store::Store::write`]):
///
/// - the `mq_scopes` row the binding's foreign key needs is created through
///   [`ensure_scope`], never hand-rolled here;
/// - one active binding per external project, so binding a project that is
///   already live under another scope supersedes that row into history instead
///   of leaving two active bindings for the same project;
/// - re-binding the same `(project, scope)` pair is idempotent: the unique row
///   is re-activated, so a repeated call neither fails nor duplicates history.
///
/// Overwrite consent (the CLI's `--force`) is a caller decision and stays there.
pub fn bind(
    conn: &Connection,
    scope: &ScopeId,
    engram_project: &str,
) -> rusqlite::Result<()> {
    ensure_scope(conn, scope)?;
    let canonical = scope.to_string();
    conn.execute(
        "UPDATE mq_scope_bindings SET binding_state = 'superseded'
         WHERE scope_kind = ?1 AND external_project = ?2 AND scope_id <> ?3
           AND binding_state = 'active'",
        params![ENGRAM_SCOPE_KIND, engram_project, canonical],
    )?;
    conn.execute(
        "INSERT INTO mq_scope_bindings (scope_id, scope_kind, external_project, binding_state)
         VALUES (?1, ?2, ?3, 'active')
         ON CONFLICT (scope_kind, external_project, scope_id)
         DO UPDATE SET binding_state = 'active'",
        params![canonical, ENGRAM_SCOPE_KIND, engram_project],
    )?;
    Ok(())
}

/// Engram projects actively bound to `scope`, sorted (`mnemora bind-scope
/// --show`): the read direction of [`find_binding`].
///
/// Superseded rows are history and stay invisible, so the listing always
/// describes the bindings the promotion pipeline resolves right now.
pub fn active_bindings(conn: &Connection, scope: &ScopeId) -> rusqlite::Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT external_project FROM mq_scope_bindings
         WHERE scope_kind = ?1 AND scope_id = ?2 AND binding_state = 'active'
         ORDER BY external_project",
    )?;
    let rows = statement.query_map(
        params![ENGRAM_SCOPE_KIND, scope.to_string()],
        |row| row.get::<_, String>(0),
    )?;
    rows.collect()
}
