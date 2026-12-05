//! Incident-ledger tests — migration 016 and [`engine::incidents`]
//! (`odd/tasks/incident-ledger.md` T1 [S1,S2,S3]).
//!
//! Each test names the rule it covers:
//!
//! - an incident is a local row the human filed, `open` on arrival, with the
//!   category it was filed under and the scope it belongs to (S1);
//! - the category is validated against the frozen vocabulary (the migration's
//!   CHECK is the second layer) and an omitted one defaults in ONE place;
//! - the redaction gate runs before the row is stored: a declared-private span
//!   never reaches the database, in the text or in the session context (S3);
//! - the queue count is the waiting rows (open + triaged) and a closed incident
//!   leaves it (S2);
//! - status moves only through the explicit transition function — there is no
//!   trigger and no automatic path (S2), and the schema's CHECK refuses any
//!   other word.
//!
//! Contracts: `docs/plan.md` D15/D27-PA3/D28-P3; scratch state lives in the
//! system temp dir, never in the worktree.

use std::path::PathBuf;

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::incidents::{
    self, IncidentError, NewIncident, Resolution, DEFAULT_CATEGORY, STATUSES,
};
use engine::knowledge::redact_declared_private;
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;

/// Fresh temp data dir + db path for one test (system temp dir).
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

fn open_store() -> (TempDir, Store) {
    let (dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn beta() -> ScopeId {
    ScopeId::from_identity("beta", "/work/beta")
}

/// File one incident through the public writer.
fn file(
    store: &Store,
    scope: &ScopeId,
    category: Option<&str>,
    text: &str,
) -> Result<incidents::Incident, IncidentError> {
    store.write_incidents(|tx| {
        incidents::file_incident(
            tx,
            scope,
            &NewIncident {
                category,
                text,
                context: None,
            },
        )
    })
}

/// Every stored row of one scope, oldest first (a fresh connection: the store is
/// the writer).
fn stored_rows(store: &Store, scope: &ScopeId) -> Vec<(i64, String, String, String, Option<String>)> {
    let canonical = scope.to_string();
    store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT i.id, i.category, i.text, i.status, i.context_json
                   FROM mq_incidents i JOIN mq_scopes s ON s.id = i.scope_id
                  WHERE s.scope_id = ?1 ORDER BY i.id",
            )?;
            let rows = statement.query_map(params![canonical], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?;
            rows.collect()
        })
        .expect("read the incident rows")
}

fn waiting_count(store: &Store, scope: &ScopeId) -> i64 {
    let canonical = scope.to_string();
    store
        .with_connection(|conn| incidents::waiting_count(conn, &canonical))
        .expect("read the waiting count")
}

// ---------------------------------------------------------------------------
// Filing
// ---------------------------------------------------------------------------

/// S1: the human files one incident; it lands in that scope, `open`, with the
/// category it was filed under and the moment it was filed.
#[test]
fn an_incident_is_filed_open_and_reads_back_verbatim() {
    let (_dir, store) = open_store();
    let scope = acme();

    let filed = file(
        &store,
        &scope,
        Some("gap"),
        "no CLI command told me which scope my search used",
    )
    .expect("file the incident");

    assert_eq!(filed.category, "gap");
    assert_eq!(filed.status, "open");
    assert_eq!(
        filed.text,
        "no CLI command told me which scope my search used"
    );
    assert_eq!(filed.context_json, None);
    assert!(
        filed.created_at.len() == 24 && filed.created_at.ends_with('Z'),
        "a stored RFC3339 UTC instant: {}",
        filed.created_at
    );

    // The row is read back by the waiting listing, not by the return value alone.
    let waiting = store
        .read(|conn| incidents::waiting_incidents(conn, &scope))
        .expect("list the waiting incidents");
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0], filed);
}

/// S1/S2: the category is a closed vocabulary. An omitted category defaults in
/// one place (the engine's [`DEFAULT_CATEGORY`]), and an unknown one is refused
/// with nothing written.
#[test]
fn the_category_is_validated_and_an_omitted_one_defaults_once() {
    let (_dir, store) = open_store();
    let scope = acme();

    let defaulted = file(&store, &scope, None, "it broke").expect("file without a category");
    assert_eq!(defaulted.category, DEFAULT_CATEGORY);
    assert_eq!(DEFAULT_CATEGORY, "bug");

    for category in incidents::CATEGORIES {
        let filed = file(&store, &scope, Some(category), "one per category").expect("known category");
        assert_eq!(filed.category, category);
    }

    let refused = file(&store, &scope, Some("wish"), "not a category").expect_err("refused");
    match &refused {
        IncidentError::UnknownCategory(got) => assert_eq!(got, "wish"),
        other => panic!("expected UnknownCategory, got {other:?}"),
    }
    assert!(
        refused.to_string().contains("bug|gap|confusion|perf"),
        "the refusal names the vocabulary: {refused}"
    );

    // Nothing was written by the refusal: one defaulted + one per category.
    let rows = stored_rows(&store, &scope);
    assert_eq!(rows.len(), 1 + incidents::CATEGORIES.len(), "{rows:?}");
    assert!(rows.iter().all(|row| row.1 != "wish"), "{rows:?}");
}

/// S3: the redaction gate runs at the write boundary — a declared-private span
/// never reaches the database, however the caller supplied it.
#[test]
fn declared_private_spans_are_redacted_before_the_row_is_stored() {
    let (_dir, store) = open_store();
    let scope = acme();

    let filed = file(
        &store,
        &scope,
        Some("bug"),
        "link failed with token <private>sk-live-1234</private> while syncing",
    )
    .expect("file the incident");
    assert_eq!(
        filed.text,
        "link failed with token [REDACTED] while syncing"
    );
    assert!(!filed.text.contains("sk-live-1234"), "{filed:?}");

    // An unterminated span is redacted to the end (fail-closed), and the tags
    // are matched case-insensitively like every declared-private filter.
    let unclosed = file(&store, &scope, Some("bug"), "then <PRIVATE>everything after")
        .expect("file the unclosed-span incident");
    assert_eq!(unclosed.text, "then [REDACTED]");
    assert!(!unclosed.text.contains("everything after"), "{unclosed:?}");

    // The database holds what the return value reported, not the raw input.
    let rows = stored_rows(&store, &scope);
    assert!(rows.iter().all(|row| !row.2.contains("sk-live-1234")), "{rows:?}");
    assert!(rows.iter().all(|row| !row.2.contains("everything after")), "{rows:?}");

    // The same rule applied to the text, applied to every part of the context.
    let with_context = store
        .write_incidents(|tx| {
            incidents::file_incident(
                tx,
                &scope,
                &NewIncident {
                    category: Some("confusion"),
                    text: "the query answered nothing",
                    context: Some(incidents::IncidentContext {
                        tool: Some("quipu_search"),
                        query: Some("stale lock <private>hunter2</private>"),
                    }),
                },
            )
        })
        .expect("file with context");
    let context = with_context.context_json.expect("a context object");
    assert!(!context.contains("hunter2"), "{context}");
    assert!(context.contains("[REDACTED]"), "{context}");
    assert!(context.contains("quipu_search"), "{context}");
}

/// S3: empty text is refused — an incident nobody can read is not one.
#[test]
fn empty_text_is_refused() {
    let (_dir, store) = open_store();
    let scope = acme();

    for text in ["", "   ", "\n\t"] {
        let refused = file(&store, &scope, Some("bug"), text).expect_err("refused");
        assert!(
            matches!(refused, IncidentError::TextEmpty),
            "expected TextEmpty for {text:?}, got {refused:?}"
        );
    }
    assert!(stored_rows(&store, &scope).is_empty(), "nothing written");
}

/// S4: the agent's in-session context rides `context_json` — the tool, the query
/// and the scope the CLI cannot see — and a filing without one stores none.
#[test]
fn context_json_records_the_tool_the_query_and_the_scope() {
    let (_dir, store) = open_store();
    let scope = acme();

    let filed = store
        .write_incidents(|tx| {
            incidents::file_incident(
                tx,
                &scope,
                &NewIncident {
                    category: None,
                    text: "search returned zero rows for a fact I know exists",
                    context: Some(incidents::IncidentContext {
                        tool: Some("quipu_search"),
                        query: Some("pending reviews by kind"),
                    }),
                },
            )
        })
        .expect("file with context");

    let context = filed.context_json.expect("a context object");
    assert!(context.contains("\"tool\":\"quipu_search\""), "{context}");
    assert!(
        context.contains("\"query\":\"pending reviews by kind\""),
        "{context}"
    );
    assert!(
        context.contains(&format!("\"scope\":\"{}\"", scope)),
        "the scope the row belongs to: {context}"
    );

    // An empty context is no context: the CLI's filing stores NULL, never `{}`.
    let plain = file(&store, &scope, None, "filed from the CLI").expect("file without context");
    assert_eq!(plain.context_json, None);
}

// ---------------------------------------------------------------------------
// The queue (S2)
// ---------------------------------------------------------------------------

/// S2: the queue count is the waiting rows; a closed incident leaves it, and the
/// per-category listing says which kind waits.
#[test]
fn waiting_incidents_are_counted_by_category_and_closed_ones_leave_the_count() {
    let (_dir, store) = open_store();
    let scope = acme();

    let first = file(&store, &scope, Some("bug"), "the first one").expect("file");
    let second = file(&store, &scope, Some("bug"), "the second one").expect("file");
    let third = file(&store, &scope, Some("perf"), "search is slow").expect("file");
    assert_eq!(waiting_count(&store, &scope), 3);

    store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, first.id, Resolution::Resolved))
        .expect("resolve the first");
    store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, second.id, Resolution::Dismissed))
        .expect("dismiss the second");

    assert_eq!(
        waiting_count(&store, &scope),
        1,
        "resolved and dismissed incidents leave the queue"
    );
    let canonical = scope.to_string();
    let by_category = store
        .with_connection(|conn| incidents::waiting_by_category(conn, &canonical))
        .expect("read the per-category counts");
    assert_eq!(by_category, vec![("perf".to_owned(), 1)], "{by_category:?}");

    let waiting = store
        .read(|conn| incidents::waiting_incidents(conn, &scope))
        .expect("list");
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].id, third.id);

    // The closed rows are still there: closing seals a status, it never deletes.
    let rows = stored_rows(&store, &scope);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].3, "resolved");
    assert_eq!(rows[1].3, "dismissed");
    assert_eq!(rows[2].3, "open");

    // Another scope's queue is its own.
    assert_eq!(waiting_count(&store, &beta()), 0);
}

/// S2: `triaged` is the third waiting state — an acknowledged incident has not
/// left the developer's queue until it is resolved or dismissed.
#[test]
fn a_triaged_incident_stays_in_the_queue_until_it_is_closed() {
    let (_dir, store) = open_store();
    let scope = acme();

    let filed = file(&store, &scope, Some("confusion"), "triage me").expect("file");
    // `triaged` is the migration's own vocabulary; it is set here directly
    // because the shipped surfaces file and close (T2's minimal CLI), and the
    // engine still has to count and close such a row correctly.
    let canonical = scope.to_string();
    store
        .with_connection(|conn| {
            conn.execute(
                "UPDATE mq_incidents SET status = 'triaged'
                  WHERE id = ?1 AND scope_id = (SELECT id FROM mq_scopes WHERE scope_id = ?2)",
                params![filed.id, canonical],
            )
        })
        .expect("mark the incident triaged");

    assert_eq!(waiting_count(&store, &scope), 1, "triaged still waits");
    let closed = store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, filed.id, Resolution::Resolved))
        .expect("a triaged incident is still closable");
    assert_eq!(closed.status, "resolved");
    assert_eq!(waiting_count(&store, &scope), 0);
}

// ---------------------------------------------------------------------------
// Transitions (S2: explicit, never automatic)
// ---------------------------------------------------------------------------

/// S2: status moves only through the explicit transition function. There is no
/// trigger on the table, a closed incident is refused, and an id that is not a
/// waiting incident of THIS scope is refused by name.
#[test]
fn status_moves_only_through_the_explicit_transition_function() {
    let (_dir, store) = open_store();
    let scope = acme();

    // The schema carries no trigger: a status change is a command, never a side
    // effect of some other write.
    let triggers: Vec<String> = store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'trigger' AND sql LIKE '%mq_incidents%'",
            )?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect()
        })
        .expect("list the triggers");
    assert!(triggers.is_empty(), "no trigger may touch mq_incidents: {triggers:?}");

    let filed = file(&store, &scope, Some("bug"), "close me").expect("file");
    let resolved = store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, filed.id, Resolution::Resolved))
        .expect("resolve");
    assert_eq!(resolved.status, "resolved");

    let again = store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, filed.id, Resolution::Dismissed))
        .expect_err("a closed incident cannot be closed again");
    match &again {
        IncidentError::AlreadyClosed { id, status } => {
            assert_eq!(*id, filed.id);
            assert_eq!(status, "resolved");
        }
        other => panic!("expected AlreadyClosed, got {other:?}"),
    }
    assert!(again.to_string().contains("already resolved"), "{again}");

    // The stored status is untouched by the refused call.
    let rows = stored_rows(&store, &scope);
    assert_eq!(rows[0].3, "resolved", "{rows:?}");

    let missing = store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, 999, Resolution::Resolved))
        .expect_err("an unknown id is refused");
    match &missing {
        IncidentError::NotFound { id, .. } => assert_eq!(*id, 999),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert!(missing.to_string().contains("999"), "{missing}");

    // Ownership: another scope's id is not this scope's incident.
    let other = file(&store, &beta(), Some("gap"), "beta's incident").expect("file in beta");
    let stolen = store
        .write_incidents(|tx| incidents::resolve_incident(tx, &scope, other.id, Resolution::Resolved))
        .expect_err("another scope's incident is not reachable");
    assert!(matches!(stolen, IncidentError::NotFound { .. }), "{stolen:?}");
    assert_eq!(waiting_count(&store, &beta()), 1, "beta's queue is intact");
}

/// S2/S3: the table itself is the second gate — the migration's CHECKs refuse a
/// category and a status the code vocabulary does not name.
#[test]
fn the_migration_checks_refuse_a_category_and_a_status_outside_the_vocabulary() {
    let (_dir, store) = open_store();
    let scope = acme();
    let filed = file(&store, &scope, Some("bug"), "checked row").expect("file");

    let scope_row = store
        .write(|tx| ensure_scope(tx, &scope))
        .expect("the scope row");

    let bad_category = store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO mq_incidents (scope_id, category, text) VALUES (?1, 'wish', 'x')",
                params![scope_row],
            )
        })
        .expect_err("the CHECK refuses an unknown category");
    assert!(
        bad_category.to_string().contains("CHECK"),
        "the refusal is the schema's CHECK: {bad_category}"
    );

    let bad_status = store
        .with_connection(|conn| {
            conn.execute(
                "UPDATE mq_incidents SET status = 'closed' WHERE id = ?1",
                params![filed.id],
            )
        })
        .expect_err("the CHECK refuses an unknown status");
    assert!(
        bad_status.to_string().contains("CHECK"),
        "the refusal is the schema's CHECK: {bad_status}"
    );

    let empty_text = store
        .with_connection(|conn| {
            conn.execute(
                "INSERT INTO mq_incidents (scope_id, category, text) VALUES (?1, 'bug', '')",
                params![scope_row],
            )
        })
        .expect_err("the CHECK refuses an empty text");
    assert!(empty_text.to_string().contains("CHECK"), "{empty_text}");
}

/// S2: the migration is the sixteenth, and the table it adds is the incident
/// ledger the backup list names.
#[test]
fn migration_016_creates_the_incident_ledger() {
    let (_dir, store) = open_store();
    assert_eq!(store.schema_version().expect("schema version"), 16);
    assert_eq!(store.latest_schema_version(), 16);

    let columns: Vec<(String, String, Option<String>)> = store
        .with_connection(|conn| {
            let mut statement = conn.prepare("PRAGMA table_info(mq_incidents)")?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?;
            rows.collect()
        })
        .expect("read the incident columns");
    let names: Vec<&str> = columns.iter().map(|(name, _, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec!["id", "scope_id", "category", "text", "context_json", "created_at", "status"],
        "{columns:?}"
    );
    let status_default = columns
        .iter()
        .find(|(name, _, _)| name == "status")
        .and_then(|(_, _, default)| default.clone());
    assert_eq!(status_default.as_deref(), Some("'open'"), "a filed incident is open");
    assert_eq!(STATUSES, ["open", "triaged", "resolved", "dismissed"]);
}

// ---------------------------------------------------------------------------
// The redaction rule itself (the one engine-side home)
// ---------------------------------------------------------------------------

/// S3: the rule capture and the ledger share is deterministic and total: it
/// rewrites declared-private spans and nothing else — no guess at what "looks
/// like" a secret.
#[test]
fn the_redactor_rewrites_only_declared_private_spans() {
    assert_eq!(redact_declared_private("nothing declared"), "nothing declared");
    assert_eq!(
        redact_declared_private("a <private>b</private> c"),
        "a [REDACTED] c"
    );
    assert_eq!(
        redact_declared_private("<private>one</private> and <private>two</private>"),
        "[REDACTED] and [REDACTED]"
    );
    assert_eq!(redact_declared_private("<Private>x</PRIVATE>"), "[REDACTED]");
    assert_eq!(redact_declared_private("open <private>never closed"), "open [REDACTED]");
    // Undeclared text is stored as typed, including things that merely look
    // sensitive: redaction is a declaration, not a heuristic (D8).
    assert_eq!(
        redact_declared_private("export API_KEY=abc123"),
        "export API_KEY=abc123"
    );
    assert_eq!(
        redact_declared_private("closing a stray </private> tag"),
        "closing a stray </private> tag"
    );
}
