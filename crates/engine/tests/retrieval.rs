//! Integration tests for the F6 retrieval pipeline, `quipu_trace` and the
//! D28-P5 budgets (task T10 [S16,S3]). Each test names the contract rule it
//! covers:
//!
//! 1. migration 008 applies on top of 001-007 and backfills the FTS5 indexes
//!    for rows captured before F6 (schema version 8);
//! 2. the node index is kept by column-scoped triggers: insert, canonical-name
//!    update, unrelated-column update, delete (trigram partial matching);
//! 3. the fact and symbol indexes follow the same rules, including the NULL
//!    `fact_text` guard and the two-column symbol identity;
//! 4. lexical search is bm25-ordered, scope-isolated and row-budgeted;
//! 5. graph expansion respects depth, the 1000-row cap and excludes closed
//!    (invalidated / expired-window) edges;
//! 6. `rrf_fuse` is standard k=60 reciprocal rank fusion with deterministic
//!    ties;
//! 7. `act_r_bonus` is the D12 formula with a compile-time alpha, monotone in
//!    recency and total on no accesses;
//! 8. `combined_rank` implements the documented weighted fusion: a lexical hit
//!    beats a graph-only adjacency, agreement wins, salience is a tie-breaker;
//! 9. `search` fuses node/fact/symbol hits inside one budget and records the
//!    D27-PA5 access bookkeeping for returned facts;
//! 10. the D28-P5 row/byte clamp: truncation marker, serialized payload under
//!     the byte budget, and UTF-8-safe label previews;
//! 11. `trace_fact` maps evidence rows to present / stale_source / orphan /
//!     missing from current columns and renders the freshness verdict;
//! 12. a fact with no evidence is honestly `needs_review` / `no_evidence`;
//! 13. S1 — the lexical admission gate runs on the candidate list before
//!     fusion: a trigram-weak single-word hit is dropped when the gate is on,
//!     absent config leaves the pre-gate page byte for byte, the floor is a
//!     graded threshold, and the P2 keyword-bag queries are unchanged.
//! 14. HSI-001/002 (hindsight adoption round 1, S1) — the token budget is spent
//!     in **rank order**, so truncation hits the tail; one oversized fact skips
//!     itself only and never evicts the shorter facts behind it;
//! 15. HSI-003/004 — floor of one (nothing fits ⇒ the top-ranked fact, reported
//!     over budget) and `max_tokens = 0` meaning "no facts", never "no
//!     results";
//! 16. HSI-005 — `truncated` is a budget verdict: true exactly when something
//!     was discarded by budget, false when every ranked id reached the page;
//! 17. HSI-006 (S2) — the provenance map is filled to its own token budget, and
//!     a reference that did not fit is distinguishable from one that does not
//!     exist;
//! 18. HSI-007/008 (S3) — `cap_per_source` bounds each arm *before* fusion and
//!     `cap = 0` (the default) is the byte-identical pre-cap fusion;
//! 19. S5 — the `[retrieval]` keys of `RetrievalLimits` (config-driven budgets)
//!     resolve with the documented defaults and lenient parsing.
//!
//! Contracts: `docs/plan.md` §2 (D8, D12, D25, D28), §4; `odd/tasks/plan-v1.md`
//! T10; hindsight RE doc §4.8 (`fact_budget.py` / `source_facts.py`), §4.3
//! (`cap_per_source`), §9.2 candidates 1-3 and §11 HSI-001..008.
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, params};
use tempfile::{TempDir, tempdir};

use engine::query::{self, Budget, HitKind, HitKey, LexicalGate, LexicalHit, RetrievalLimits};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;
use engine::trace::{self, EvidenceState, Verdict};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// Fresh temp data dir + db path for one test (system temp dir, outside the
/// worktree).
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// Open store on a fresh temp database; the `TempDir` guard keeps the scratch
/// alive for the test body.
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

/// Integer `mq_scopes.id` channel every knowledge table uses.
fn scope_row_id(store: &Store, scope: &ScopeId) -> i64 {
    store.write(|tx| ensure_scope(tx, scope)).expect("scope row")
}

fn insert_node(store: &Store, scope_row: i64, name: &str) -> i64 {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                 VALUES (?1, 'technology', ?2, ?3)",
                params![scope_row, name, name.to_lowercase()],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("insert node")
}

fn insert_fact(
    store: &Store,
    scope_row: i64,
    subject: i64,
    object: Option<i64>,
    fact_text: Option<&str>,
    freshness: &str,
) -> i64 {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_facts
                     (scope_id, subject_node_id, predicate, object_node_id, fact_text,
                      confidence, derived_freshness)
                 VALUES (?1, ?2, 'uses', ?3, ?4, 0.9, ?5)",
                params![scope_row, subject, object, fact_text, freshness],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("insert fact")
}

fn insert_symbol(store: &Store, scope: &ScopeId, path: &str, name: &str, qualified: &str) -> i64 {
    let canonical = scope.to_string();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size)
                 VALUES (?1, ?2, 'h', 'typescript', 1)",
                params![canonical, path],
            )?;
            let file_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO mq_code_symbols
                     (scope_id, file_id, kind, name, qualified_name, body_hash,
                      start_line, end_line, start_col, end_col)
                 VALUES (?1, ?2, 'function', ?3, ?4, 'bh', 1, 2, 0, 5)",
                params![canonical, file_id, name, qualified],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("insert symbol")
}

fn insert_source(store: &Store, scope_row: i64, uri: &str, content_hash: &str) -> i64 {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_sources (scope_id, source_type, uri, content_hash)
                 VALUES (?1, 'file', ?2, ?3)",
                params![scope_row, uri, content_hash],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("insert source")
}

fn insert_source_version(store: &Store, source_id: i64, content_hash: &str) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_source_versions (source_id, content_hash, version_label)
                 VALUES (?1, ?2, 'v1')",
                params![source_id, content_hash],
            )
        })
        .expect("insert source version");
}

fn insert_evidence(
    store: &Store,
    fact_id: i64,
    source: Option<i64>,
    episode_ref: Option<i64>,
    locator: Option<&str>,
    role: &str,
) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_fact_evidence
                     (fact_id, source_id, episode_ref_id, evidence_kind, source_locator, role)
                 VALUES (?1, ?2, ?3, 'note', ?4, ?5)",
                params![
                    fact_id,
                    source,
                    episode_ref.map(|id| id.to_string()),
                    locator,
                    role
                ],
            )
        })
        .expect("insert evidence");
}

fn insert_edge(
    store: &Store,
    scope_row: i64,
    source: i64,
    target: i64,
    relation: &str,
    invalidated_at: Option<&str>,
    valid_to: Option<&str>,
) {
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type, provenance,
                      confidence, status, invalidated_at, valid_to)
                 VALUES (?1, ?2, ?3, ?4, 'curated', 1.0, 'active', ?5, ?6)",
                params![scope_row, source, target, relation, invalidated_at, valid_to],
            )
        })
        .expect("insert edge");
}

/// Row count of one table. Test-only trusted literals.
fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        })
        .expect("count rows")
}

/// Stored DDL of one trigger (`sqlite_master.sql`) — the schema-side proof that
/// a trigger is column-scoped.
fn trigger_sql(store: &Store, name: &str) -> String {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                params![name],
                |r| r.get(0),
            )
        })
        .expect("trigger sql")
}

/// `mq_scope_bindings`-style row id lookup for the raw FTS assertions.
fn fts_matches(store: &Store, table: &'static str, term: &str) -> Vec<i64> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT rowid FROM {table} WHERE {table} MATCH ?1 ORDER BY rowid"
            ))?;
            let rows = stmt
                .query_map(params![format!("\"{term}\"")], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("query fts table")
}

fn lexical(store: &Store, scope_row: i64, term: &str, budget: &Budget) -> Vec<LexicalHit> {
    store
        .with_connection(|conn| query::lexical(conn, scope_row, term, budget))
        .expect("lexical search")
}

/// Lexical page with an **explicit** gate, so no test reads the machine's
/// `~/.mnemora/config.toml` to decide what it asserts.
fn lexical_gated(
    store: &Store,
    scope_row: i64,
    term: &str,
    budget: &Budget,
    gate: &LexicalGate,
) -> Vec<LexicalHit> {
    store
        .with_connection(|conn| query::lexical_with_gate(conn, scope_row, term, budget, gate))
        .expect("gated lexical search")
}

/// Whole pipeline with an explicit gate (lexical page → gate → fusion → page).
fn search_gated(
    store: &Store,
    scope_row: i64,
    term: &str,
    budget: &Budget,
    gate: &LexicalGate,
) -> query::SearchReport {
    store
        .write(|tx| query::search_with_gate(tx, scope_row, budget, term, gate))
        .expect("gated search")
}

fn ids(hits: &[LexicalHit]) -> Vec<HitKey> {
    hits.iter().map(|hit| hit.key).collect()
}

fn assert_close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-12,
        "expected {expected} (got {actual})"
    );
}

// ---------------------------------------------------------------------------
// Migration 008 (F6 indexes)
// ---------------------------------------------------------------------------

/// The three FTS5 indexes are created by migration 008 on top of a 001-007
/// database, and — because a fresh FTS table starts empty — every row captured
/// before F6 is backfilled into it. Without the backfill a search would
/// silently miss all pre-F6 knowledge.
#[test]
fn migration_008_lands_on_top_of_007_and_backfills_prior_rows() {
    const PRIOR_MIGRATIONS: &[(i64, &str, &str)] = &[
        (
            1,
            "001_initial_tables",
            include_str!("../src/store/migrations/001_initial_tables.sql"),
        ),
        (
            2,
            "002_scope_bindings",
            include_str!("../src/store/migrations/002_scope_bindings.sql"),
        ),
        (
            3,
            "003_freshness_lifecycle",
            include_str!("../src/store/migrations/003_freshness_lifecycle.sql"),
        ),
        (
            4,
            "004_knowledge_identity",
            include_str!("../src/store/migrations/004_knowledge_identity.sql"),
        ),
        (
            5,
            "005_code_graph",
            include_str!("../src/store/migrations/005_code_graph.sql"),
        ),
        (
            6,
            "006_registry",
            include_str!("../src/store/migrations/006_registry.sql"),
        ),
        (
            7,
            "007_engram_reader",
            include_str!("../src/store/migrations/007_engram_reader.sql"),
        ),
    ];

    let (_dir, path) = temp_db();
    let canonical = acme().to_string();

    // Pre-existing 007 database: every prior migration applied by hand plus
    // the rows a running F1-F4 install would already hold.
    let conn = Connection::open(&path).expect("open raw db");
    for (version, name, sql) in PRIOR_MIGRATIONS {
        conn.execute_batch(sql).expect("apply prior migration");
        conn.execute(
            "INSERT INTO mq_schema_migrations (version, name) VALUES (?1, ?2)",
            params![version, name],
        )
        .expect("record prior migration");
    }
    conn.execute(
        "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy, scope_id)
         VALUES ('user-a', 'private', 'local', ?1)",
        params![canonical],
    )
    .expect("seed scope");
    conn.execute(
        "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
         VALUES (1, 'technology', 'PreExistingNode', 'preexistingnode')",
        [],
    )
    .expect("seed node");
    conn.execute(
        "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, fact_text, confidence)
         VALUES (1, 1, 'uses', 'pre-existing fact about auth', 0.9)",
        [],
    )
    .expect("seed fact");
    conn.execute(
        "INSERT INTO mq_files (scope_id, path, content_hash, language, size)
         VALUES (?1, 'src/legacy.ts', 'h', 'typescript', 1)",
        params![canonical],
    )
    .expect("seed file");
    conn.execute(
        "INSERT INTO mq_code_symbols
             (scope_id, file_id, kind, name, qualified_name, body_hash,
              start_line, end_line, start_col, end_col)
         VALUES (?1, 1, 'function', 'legacyGuard', 'src/legacy.ts#legacyGuard', 'bh', 1, 2, 0, 5)",
        params![canonical],
    )
    .expect("seed symbol");
    drop(conn);

    let store = Store::open(&path).expect("open upgrades the database");
    assert_eq!(store.schema_version().expect("schema version"), 15);
    let (migrations, recorded, indexes, triggers) = store
        .with_connection(|conn| {
            let migrations: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))?;
            let recorded: i64 = conn.query_row(
                "SELECT COUNT(*) FROM mq_schema_migrations WHERE version = 8 AND name = '008_retrieval'",
                [],
                |r| r.get(0),
            )?;
            let indexes: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('mq_nodes_fts','mq_facts_fts','mq_code_symbols_fts')",
                [],
                |r| r.get(0),
            )?;
            let triggers: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'trigger'
                   AND name IN ('mq_nodes_fts_ai','mq_nodes_fts_au','mq_nodes_fts_ad',
                                'mq_facts_fts_ai','mq_facts_fts_au','mq_facts_fts_ad',
                                'mq_code_symbols_fts_ai','mq_code_symbols_fts_au',
                                'mq_code_symbols_fts_ad')",
                [],
                |r| r.get(0),
            )?;
            Ok((migrations, recorded, indexes, triggers))
        })
        .expect("inspect retrieval schema");
    assert_eq!(migrations, 15, "001 through 015 are each recorded once");
    assert_eq!(recorded, 1, "migration 008 is recorded under its own name");
    assert_eq!(indexes, 3, "the three FTS5 virtual tables exist");
    assert_eq!(triggers, 9, "each index has insert/update/delete triggers");

    // Backfill rule: rows captured before F6 are searchable immediately.
    assert_eq!(
        ids(&lexical(&store, 1, "ExistingNod", &Budget::default())),
        vec![HitKey {
            kind: HitKind::Node,
            id: 1
        }],
        "a pre-F6 node is backfilled into the node index"
    );
    assert_eq!(
        ids(&lexical(&store, 1, "pre-existing fact", &Budget::default())),
        vec![HitKey {
            kind: HitKind::Fact,
            id: 1
        }],
        "a pre-F6 fact is backfilled into the fact index"
    );
    assert_eq!(
        ids(&lexical(&store, 1, "legacyGuard", &Budget::default())),
        vec![HitKey {
            kind: HitKind::Symbol,
            id: 1
        }],
        "a pre-F6 symbol is backfilled into the symbol index"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// FTS5 triggers (column-scoped; trigram partial matching)
// ---------------------------------------------------------------------------

/// The node index follows `mq_nodes` through its triggers: a new node is
/// searchable by a partial trigram, renaming updates exactly that index row
/// (old term gone, new term present), an unrelated-column update leaves the
/// index untouched, and deleting the node evicts the term.
#[test]
fn node_fts_triggers_are_column_scoped() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let node = insert_node(&store, scope_row, "PostgresAdapter");

    assert_eq!(
        fts_matches(&store, "mq_nodes_fts", "gres"),
        vec![node],
        "trigram tokenizer matches a substring inside the name"
    );

    // The cited claude-mem lesson is a DDL property: the update trigger names
    // the indexed column, so unrelated updates cannot churn (or lose) the row.
    let update_trigger = trigger_sql(&store, "mq_nodes_fts_au");
    assert!(
        update_trigger.contains("UPDATE OF canonical_name"),
        "update trigger must be column-scoped, got: {update_trigger}"
    );

    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_nodes SET canonical_name = 'RenamedThing' WHERE id = ?1",
                params![node],
            )
        })
        .expect("rename node");
    assert!(
        fts_matches(&store, "mq_nodes_fts", "gres").is_empty(),
        "the old name must leave the index on rename"
    );
    assert_eq!(
        fts_matches(&store, "mq_nodes_fts", "amedT"),
        vec![node],
        "the new name is indexed under the same rowid"
    );

    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_nodes SET summary = 'unrelated edit' WHERE id = ?1",
                params![node],
            )
        })
        .expect("edit unrelated column");
    assert_eq!(
        fts_matches(&store, "mq_nodes_fts", "amedT"),
        vec![node],
        "a non-indexed column update must not disturb the index entry"
    );

    store
        .write(|tx| tx.execute("DELETE FROM mq_nodes WHERE id = ?1", params![node]))
        .expect("delete node");
    assert!(
        fts_matches(&store, "mq_nodes_fts", "amedT").is_empty(),
        "the delete trigger evicts the term"
    );
    assert_eq!(count(&store, "mq_nodes_fts"), 0, "no orphaned index row remains");
    store.close().expect("close");
}

/// The fact and symbol indexes follow the same column-scoped discipline, with
/// the two extra rules the base tables demand: a NULL `fact_text` is never
/// indexed (and a NULL transition evicts the old text), and the symbol index
/// covers both halves of the D13 identity (`name` + `qualified_name`).
#[test]
fn fact_and_symbol_fts_index_and_match() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row_id(&store, &scope);
    let subject = insert_node(&store, scope_row, "SQLite");

    let indexed_fact = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some("SQLite persists facts"),
        "active",
    );
    let textless_fact = insert_fact(&store, scope_row, subject, None, None, "active");
    assert_eq!(
        count(&store, "mq_facts_fts"),
        1,
        "a NULL fact_text occupies no index row"
    );
    assert_eq!(
        fts_matches(&store, "mq_facts_fts", "persis"),
        vec![indexed_fact],
        "the rendered fact sentence is searchable"
    );
    assert!(
        trigger_sql(&store, "mq_facts_fts_au").contains("UPDATE OF fact_text"),
        "fact update trigger is column-scoped"
    );

    // text -> NULL evicts, NULL -> text indexes: the same rowid comes and goes.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_facts SET fact_text = NULL WHERE id = ?1",
                params![indexed_fact],
            )
        })
        .expect("clear fact text");
    assert_eq!(count(&store, "mq_facts_fts"), 0, "cleared text leaves the index");
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_facts SET fact_text = 'DuckDB persists facts' WHERE id = ?1",
                params![indexed_fact],
            )
        })
        .expect("restore fact text");
    assert_eq!(
        fts_matches(&store, "mq_facts_fts", "persis"),
        vec![indexed_fact],
        "a new fact_text is indexed again"
    );
    assert_eq!(
        count(&store, "mq_facts_fts"),
        1,
        "the textless fact still holds no index row"
    );
    let _ = textless_fact;

    // Symbols: both identity halves are indexed and separately maintained.
    let symbol = insert_symbol(&store, &scope, "src/auth.ts", "authGuard", "src/auth.ts#authGuard");
    assert_eq!(
        fts_matches(&store, "mq_code_symbols_fts", "authG"),
        vec![symbol],
        "the short symbol name is searchable"
    );
    assert_eq!(
        fts_matches(&store, "mq_code_symbols_fts", "auth.ts#"),
        vec![symbol],
        "the qualified name is searchable"
    );
    assert!(
        trigger_sql(&store, "mq_code_symbols_fts_au").contains("UPDATE OF name, qualified_name"),
        "symbol update trigger covers both indexed columns"
    );

    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_code_symbols SET qualified_name = 'src/session.ts#authGuard' WHERE id = ?1",
                params![symbol],
            )
        })
        .expect("rename symbol file");
    assert!(
        fts_matches(&store, "mq_code_symbols_fts", "auth.ts#").is_empty(),
        "the previous qualified name leaves the index"
    );
    assert_eq!(
        fts_matches(&store, "mq_code_symbols_fts", "session.ts"),
        vec![symbol],
        "the new qualified name is indexed"
    );
    assert_eq!(
        fts_matches(&store, "mq_code_symbols_fts", "authG"),
        vec![symbol],
        "the short name half is unchanged by the qualified-name edit"
    );

    store
        .write(|tx| tx.execute("DELETE FROM mq_code_symbols WHERE id = ?1", params![symbol]))
        .expect("delete symbol");
    assert_eq!(
        count(&store, "mq_code_symbols_fts"),
        0,
        "the symbol delete trigger evicts both columns"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// lexical search
// ---------------------------------------------------------------------------

/// Lexical search returns bm25 ranks (best first) inside the row budget, only
/// from the requested scope, and honestly returns nothing for terms the
/// trigram index cannot represent (fewer than 3 characters).
#[test]
fn lexical_returns_ranked_rows_within_budget() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row_id(&store, &scope);

    // bm25 rewards the shorter document among equally frequent matches, so
    // the long name is inserted first (id order must not decide the ranking).
    let long = insert_node(&store, scope_row, "auth-service-endpoint-handler");
    for filler in ["unrelated-one", "unrelated-two", "third-other", "fourth-other"] {
        insert_node(&store, scope_row, filler);
    }
    let short = insert_node(&store, scope_row, "auth");

    let hits = lexical(&store, scope_row, "auth", &Budget::default());
    assert_eq!(
        ids(&hits),
        vec![
            HitKey {
                kind: HitKind::Node,
                id: short
            },
            HitKey {
                kind: HitKind::Node,
                id: long
            }
        ],
        "bm25 ranks the shorter matching name first"
    );
    assert!(
        hits[0].bm25 <= hits[1].bm25,
        "FTS5 bm25 is ascending when more relevant: {:?}",
        hits.iter().map(|h| h.bm25).collect::<Vec<_>>()
    );
    assert_eq!(hits[0].label, "auth", "the label is the stored canonical name");

    // Row budget: one row is the whole page, best first.
    let tight = Budget {
        max_rows: 1,
        ..Budget::default()
    };
    assert_eq!(ids(&lexical(&store, scope_row, "auth", &tight)), vec![hits[0].key]);

    // Scope discipline (T2): another scope's name never leaks into the page.
    let beta_row = scope_row_id(&store, &beta());
    insert_node(&store, beta_row, "auth");
    assert_eq!(
        lexical(&store, scope_row, "auth", &Budget::default()).len(),
        2,
        "the other scope's node stays out of this page"
    );

    // Case-insensitive by tokenizer, and a <3-character term has no trigrams.
    assert_eq!(lexical(&store, scope_row, "AUTH", &Budget::default()).len(), 2);
    assert!(
        lexical(&store, scope_row, "au", &Budget::default()).is_empty(),
        "the trigram tokenizer cannot represent a 2-character term"
    );
    // FTS5 operators in user text are data, never syntax: stripping the quotes
    // keeps the term a plain phrase instead of a syntax error or a wider query.
    assert_eq!(
        lexical(&store, scope_row, "au\"th\"", &Budget::default()).len(),
        2,
        "quotes in the term cannot escape the phrase wrapper"
    );
    store.close().expect("close");
}

/// Dogfood P2 (S3/D8, T10): a caller's term is a *keyword bag*, not a sentence.
/// Every word must be present, but the words may appear anywhere, in any order:
/// `machine learning embeddings retrieval` finds the fact that says "uses no
/// machine learning and no embeddings: retrieval is FTS5 ..." because all four
/// words are in it.
///
/// The FTS5 index and the fact branch were never the break (`machine learning`
/// matched that same fact); wrapping the whole term in ONE phrase turned every
/// word after the first into a contiguity requirement, so a keyword bag found
/// nothing. This test is the rule: all words required (never OR), no contiguity
/// requirement, and the contiguous shape that already worked still works.
#[test]
fn search_matches_a_keyword_bag_that_is_not_one_contiguous_phrase() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());

    let sentence = "Mnemora Quipu uses no machine learning and no embeddings: \
                    retrieval is FTS5 plus graph traversal fused with RRF, entity \
                    resolution is fully deterministic, and ambiguity goes to a \
                    human-reviewed queue.";
    let subject = insert_node(&store, scope_row, "Mnemora Quipu");
    let fact = insert_fact(&store, scope_row, subject, None, Some(sentence), "active");
    // Shares two of the four words and is missing two: an AND query finds the
    // full sentence fact and never this one, so the shape cannot be an OR.
    let partial = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some("Quipu keeps machine learning out of the ranking"),
        "active",
    );

    let budget = Budget::default();
    let keyword_bag = lexical(&store, scope_row, "machine learning embeddings retrieval", &budget);
    assert_eq!(
        ids(&keyword_bag),
        vec![HitKey {
            kind: HitKind::Fact,
            id: fact
        }],
        "every keyword is present in the fact and none is contiguous with the next"
    );

    // Same words, opposite order: a keyword bag has no reading direction.
    assert_eq!(
        ids(&lexical(
            &store,
            scope_row,
            "retrieval embeddings learning machine",
            &budget
        )),
        vec![HitKey {
            kind: HitKind::Fact,
            id: fact
        }],
        "word order must not decide the result"
    );

    // The whole pipeline, not just the lexical stage: the fact is a result row
    // with its stored sentence as the preview.
    let report = store
        .write(|tx| {
            query::search(
                tx,
                scope_row,
                &budget,
                "machine learning embeddings retrieval",
            )
        })
        .expect("search");
    assert_eq!(
        report.rows.iter().map(|row| row.key).collect::<Vec<_>>(),
        vec![HitKey {
            kind: HitKind::Fact,
            id: fact
        }],
        "the daemon-visible page carries the fact: {:?}",
        report.rows
    );
    assert_eq!(
        report.rows[0].label,
        sentence
            .chars()
            .take(query::consts::PREVIEW_CHARS)
            .collect::<String>(),
        "the row previews the stored sentence (D28-P1)"
    );
    assert!(
        !report.rows.iter().any(|row| row.key
            == HitKey {
                kind: HitKind::Fact,
                id: partial
            }),
        "a fact missing any keyword is not a result (AND, never OR)"
    );

    // PRESERVE: the contiguous shape that already matched still matches.
    assert_eq!(
        ids(&lexical(
            &store,
            scope_row,
            "no machine learning and no embeddings",
            &budget
        )),
        vec![HitKey {
            kind: HitKind::Fact,
            id: fact
        }],
        "a contiguous run of words is still one match"
    );
    store.close().expect("close");
}

/// The second dogfood case, same root cause and not a lifecycle filter: a fact
/// captured a minute before the search carried every word of the term the
/// caller then typed, scattered and in another order — `/summary and /status
/// must honor a caller-named canonical scope ...` against the term
/// `caller-named canonical scope summary status`. A `candidate` fact is
/// retrievable by design: `LEXICAL_SQL` excludes only `expired` freshness and
/// invalidated/superseded rows (D25 "no auto-delete"), so this was the phrase
/// shape, not the fact's lifecycle state.
#[test]
fn search_matches_a_freshly_captured_fact_whose_words_are_scattered() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());

    let subject = insert_node(&store, scope_row, "quipu_brief");
    let fact = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some(
            "Unit P1 decision: /summary and /status must honor a caller-named canonical \
             scope (via existing scope_for); the extension merges the session scope into \
             them; an unnamed call keeps the daemon's own scope.",
        ),
        "active",
    );
    // The capture default, asserted rather than assumed: a new fact is a
    // candidate with active freshness, and retrieval serves it.
    let (lifecycle, freshness): (String, String) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
                params![fact],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .expect("read fact state");
    assert_eq!(
        (lifecycle.as_str(), freshness.as_str()),
        ("candidate", "active"),
        "a fresh capture is a searchable candidate"
    );

    let budget = Budget::default();
    assert_eq!(
        ids(&lexical(
            &store,
            scope_row,
            "caller-named canonical scope summary status",
            &budget
        )),
        vec![HitKey {
            kind: HitKind::Fact,
            id: fact
        }],
        "the words exist in the fact, so the term must find it"
    );
    assert_eq!(
        ids(&lexical(&store, scope_row, "caller-named canonical", &budget)),
        vec![HitKey {
            kind: HitKind::Fact,
            id: fact
        }],
        "the contiguous pair is still one match"
    );
    store.close().expect("close");
}

/// The word rule behind the fix, asserted on its own: words shorter than 3
/// characters have no trigrams at all, so they are dropped instead of zeroing
/// the whole term, and FTS5 operator words in a term stay data — `auth OR node`
/// is `auth AND node`, never a union (D28-P4: no `LIKE` widening, no syntax).
#[test]
fn search_ands_words_drops_sub_trigram_words_and_keeps_operators_as_data() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let subject = insert_node(&store, scope_row, "hub");

    let auth_only = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some("auth service signs"),
        "active",
    );
    let node_only = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some("node contract drifts"),
        "active",
    );
    let both = insert_fact(&store, scope_row, subject, None, Some("auth node pair"), "active");
    let budget = Budget::default();

    // The operator word is a word: it neither widens the term into a union nor
    // is it a matchable phrase, so only the row holding both words survives.
    assert_eq!(
        ids(&lexical(&store, scope_row, "auth OR node", &budget)),
        vec![HitKey {
            kind: HitKind::Fact,
            id: both
        }],
        "OR in a term is data, so a single-word row is not returned"
    );
    let page = ids(&lexical(&store, scope_row, "auth OR node", &budget));
    assert!(
        !page.contains(&HitKey {
            kind: HitKind::Fact,
            id: auth_only
        }) && !page.contains(&HitKey {
            kind: HitKind::Fact,
            id: node_only
        }),
        "neither single-word row leaks into the page: {page:?}"
    );

    // A 2-character word carries no trigrams: dropped, not fatal.
    let mut found: Vec<i64> = lexical(&store, scope_row, "auth of", &budget)
        .iter()
        .filter(|hit| hit.key.kind == HitKind::Fact)
        .map(|hit| hit.key.id)
        .collect();
    found.sort_unstable();
    let mut expected = vec![auth_only, both];
    expected.sort_unstable();
    assert_eq!(
        found, expected,
        "a sub-trigram word is dropped instead of zeroing the term"
    );

    // A term made only of such words still matches nothing, never everything.
    for short in ["of", "a b c", "  "] {
        assert!(
            lexical(&store, scope_row, short, &budget).is_empty(),
            "term {short:?} has no trigram and matches nothing"
        );
    }
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// graph expansion
// ---------------------------------------------------------------------------

/// Graph expansion walks `mq_edges` breadth-first from one node: it stops at
/// the requested depth, reports the shortest depth per node, never crosses an
/// invalidated edge or a closed validity window, and is capped at 1000 rows.
#[test]
fn graph_neighbors_respects_depth_cap_and_closed_edges() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());

    let a = insert_node(&store, scope_row, "node-a");
    let b = insert_node(&store, scope_row, "node-b");
    let c = insert_node(&store, scope_row, "node-c");
    let d = insert_node(&store, scope_row, "node-d");
    let invalidated = insert_node(&store, scope_row, "node-invalidated");
    let closed = insert_node(&store, scope_row, "node-closed");

    insert_edge(&store, scope_row, a, b, "relates_to", None, None);
    insert_edge(&store, scope_row, b, c, "relates_to", None, None);
    insert_edge(&store, scope_row, c, d, "relates_to", None, None);
    insert_edge(
        &store,
        scope_row,
        a,
        invalidated,
        "relates_to",
        Some("2026-01-01T00:00:00.000Z"),
        None,
    );
    insert_edge(
        &store,
        scope_row,
        a,
        closed,
        "relates_to",
        None,
        Some("2020-01-01T00:00:00.000Z"),
    );

    let walk = |depth: usize| {
        store
            .with_connection(|conn| query::graph_neighbors(conn, scope_row, a, depth))
            .expect("graph neighbors")
    };

    let one = walk(1);
    assert_eq!(
        one.iter().map(|h| (h.node_id, h.depth)).collect::<Vec<_>>(),
        vec![(b, 1)]
    );
    let two = walk(2);
    assert_eq!(
        two.iter().map(|h| (h.node_id, h.depth)).collect::<Vec<_>>(),
        vec![(b, 1), (c, 2)],
        "depth 2 reaches the grandchild, nearest first"
    );
    let three = walk(3);
    assert_eq!(
        three.iter().map(|h| (h.node_id, h.depth)).collect::<Vec<_>>(),
        vec![(b, 1), (c, 2), (d, 3)]
    );
    assert_eq!(three[2].label, "node-d", "the neighbor label comes from mq_nodes");
    assert!(
        three.iter().all(|h| h.node_id != invalidated && h.node_id != closed),
        "invalidated edges and closed validity windows are not traversed"
    );
    assert!(walk(0).is_empty(), "depth 0 reaches nothing");

    // Row cap (D13 traversal cap): a hub with more neighbors than the cap
    // returns exactly 1000 regardless of depth.
    let hub = insert_node(&store, scope_row, "cap-hub");
    store
        .write(|tx| {
            for index in 0..1040 {
                tx.execute(
                    "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                     VALUES (?1, 'technology', ?2, ?3)",
                    params![
                        scope_row,
                        format!("cap-target-{index:04}"),
                        format!("cap-target-{index:04}")
                    ],
                )?;
                let target = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO mq_edges
                         (scope_id, source_node_id, target_node_id, relation_type,
                          provenance, confidence, status)
                     VALUES (?1, ?2, ?3, 'relates_to', 'curated', 1.0, 'active')",
                    params![scope_row, hub, target],
                )?;
            }
            Ok(())
        })
        .expect("seed cap fixture");
    let capped = store
        .with_connection(|conn| query::graph_neighbors(conn, scope_row, hub, 2))
        .expect("capped neighbors");
    assert_eq!(
        capped.len(),
        query::consts::GRAPH_ROW_CAP,
        "the traversal is capped at 1000 rows"
    );
    assert!(capped.iter().all(|h| h.depth == 1), "all neighbors are direct");
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// pure ranking functions
// ---------------------------------------------------------------------------

/// `rrf_fuse` is standard reciprocal rank fusion at k=60: each list
/// contributes `1/(k + rank)` (rank starts at 1), a repeated id inside one
/// list counts once, and equal scores break by id ascending.
#[test]
fn rrf_fuse_is_standard_k60_with_deterministic_ties() {
    assert_eq!(query::consts::RRF_K, 60.0, "k is the compile-time constant");

    let fused = query::rrf_fuse(&[1i64, 2, 3], &[2i64, 3, 4]);
    let order: Vec<i64> = fused.iter().map(|(id, _)| *id).collect();
    assert_eq!(order, vec![2, 3, 1, 4], "fused order is by descending score");
    assert_close(fused[0].1, 1.0 / 62.0 + 1.0 / 61.0);
    assert_close(fused[1].1, 1.0 / 63.0 + 1.0 / 62.0);
    assert_close(fused[2].1, 1.0 / 61.0);
    assert_close(fused[3].1, 1.0 / 63.0);

    // Deterministic tie: both ids appear once, in different lists, at rank 1.
    let tie = query::rrf_fuse(&[7i64], &[3i64]);
    assert_eq!(
        tie.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![3, 7],
        "equal scores are ordered by id ascending"
    );
    assert_close(tie[0].1, 1.0 / 61.0);
    assert_close(tie[1].1, 1.0 / 61.0);

    // A repeated id inside one list is not counted twice.
    let repeated = query::rrf_fuse(&[5i64, 5, 5], &[]);
    assert_eq!(repeated.len(), 1);
    assert_close(repeated[0].1, 1.0 / 61.0);
    assert!(query::rrf_fuse::<i64>(&[], &[]).is_empty());
}

/// `act_r_bonus` is the D12 formula
/// `ln(1 + age^-0.5 + ALPHA * Σ age_k^-0.5)` with ages in days from the
/// recorded access timestamps, a fixed compile-time alpha, recency monotonicity
/// and a hard zero when nothing was ever accessed.
#[test]
fn act_r_bonus_is_the_d12_formula_with_fixed_alpha() {
    let now = "2026-12-01T00:00:00.000Z";
    let alpha = query::consts::ACT_R_ALPHA;
    assert_eq!(alpha, 0.5, "alpha is the fixed compile-time constant");

    assert_eq!(
        query::act_r_bonus(&[], now),
        0.0,
        "no recorded access means no salience"
    );

    let week = vec!["2026-11-24T00:00:00.000Z".to_owned()];
    let expected = (1.0 + 7f64.powf(-0.5) + alpha * 7f64.powf(-0.5)).ln();
    assert_close(query::act_r_bonus(&week, now), expected);
    assert_close(
        query::act_r_bonus(&week.clone(), now),
        query::act_r_bonus(&week, now),
    );

    // Two accesses: the newest age is the scalar term, both ages are summed.
    let two = vec![
        "2026-11-24T00:00:00.000Z".to_owned(),
        "2026-11-01T00:00:00.000Z".to_owned(),
    ];
    let expected_two =
        (1.0 + 7f64.powf(-0.5) + alpha * (7f64.powf(-0.5) + 30f64.powf(-0.5))).ln();
    assert_close(query::act_r_bonus(&two, now), expected_two);

    // Older record -> lower salience.
    let month = vec!["2026-11-01T00:00:00.000Z".to_owned()];
    assert!(
        query::act_r_bonus(&month, now) < query::act_r_bonus(&week, now),
        "an older access set must score lower"
    );

    // Clock skew: an access stamped after `now` clamps to zero age (1 ms
    // floor) instead of producing a NaN/infinite score.
    let future = vec!["2027-01-01T00:00:00.000Z".to_owned()];
    let skew = query::act_r_bonus(&future, now);
    assert!(skew.is_finite() && skew > 0.0, "skewed age stays finite: {skew}");

    // Unparseable timestamps are ignored, never guessed.
    assert_eq!(query::act_r_bonus(&["not-a-timestamp".to_owned()], now), 0.0);
    assert_eq!(query::act_r_bonus(&[], "also-not-a-time"), 0.0);
    // Offsets and malformed fractions are not the storage shape: a timestamp
    // that is not exactly RFC3339 UTC-millis contributes no age, and a
    // multi-byte string must not panic the parser.
    for rejected in [
        "2026-12-01T00:00:00.000+01:00",
        "2026-12-01T00:00:00.Z",
        "2ü26-12-01T00:00:00.000Z",
    ] {
        assert_eq!(
            query::act_r_bonus(&[rejected.to_owned()], now),
            0.0,
            "unparseable timestamp {rejected:?} contributes no age"
        );
    }
}

/// `combined_rank` is the documented product fusion:
/// `LEXICAL/(k+rank_lex) + GRAPH/(k+rank_graph) + SALIENCE * normalized_bonus`.
/// A lexical hit outranks a graph-only adjacency at the same rank, agreement
/// beats either signal alone, and the salience term is small enough to be a
/// tie-breaker (it can never invert two adjacent ranks).
#[test]
fn combined_rank_weights_lexical_above_graph_and_keeps_salience_small() {
    assert_eq!(query::consts::LEXICAL_WEIGHT, 1.0);
    assert_eq!(query::consts::GRAPH_WEIGHT, 0.5);

    let ranked = query::combined_rank(&[1i64, 2], &[3i64, 4], &[]);
    assert_eq!(
        ranked.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4],
        "a lexical hit beats a graph-only adjacency at the same rank"
    );
    assert_close(ranked[0].1, 1.0 / 61.0);
    assert_close(ranked[1].1, 1.0 / 62.0);
    assert_close(ranked[2].1, 0.5 / 61.0);
    assert_close(ranked[3].1, 0.5 / 62.0);

    // Agreement: a hit found by both signals outranks any single-signal hit.
    let agreement = query::combined_rank(&[1i64, 2], &[2i64], &[]);
    assert_eq!(agreement[0].0, 2, "lexical+graph agreement wins");
    assert_close(agreement[0].1, 1.0 / 62.0 + 0.5 / 61.0);

    // Salience is normalized to 0..1 and weighted by a constant below the
    // smallest adjacent-rank gap (1/61 - 1/62), so it only breaks near-ties.
    let with_bonus = query::combined_rank(&[1i64, 2], &[], &[(2, 1000.0)]);
    assert_eq!(
        with_bonus.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec![1, 2],
        "a saturated salience bonus cannot invert adjacent lexical ranks"
    );
    let delta = with_bonus[1].1 - 1.0 / 62.0;
    assert!(delta > 0.0, "the bonus is actually added");
    assert!(
        delta <= query::consts::SALIENCE_WEIGHT + 1e-12,
        "normalized bonus contributes at most SALIENCE_WEIGHT: {delta}"
    );
}

// ---------------------------------------------------------------------------
// search (fusion + bookkeeping + budgets)
// ---------------------------------------------------------------------------

/// End-to-end search: one scope with a node, a fact and a symbol all matching
/// the term returns all three within the default budget, serializes to the
/// budgeted payload, and records the D27-PA5 access bookkeeping for returned
/// facts (never for nodes or symbols).
#[test]
fn search_fuses_knowledge_and_code_hits_and_records_access() {
    let (_dir, store) = open_store();
    let scope = acme();
    let scope_row = scope_row_id(&store, &scope);

    let node = insert_node(&store, scope_row, "AuthService");
    let fact = insert_fact(
        &store,
        scope_row,
        node,
        None,
        Some("auth service signs tokens"),
        "active",
    );
    let symbol = insert_symbol(
        &store,
        &scope,
        "src/auth.ts",
        "authGuard",
        "src/auth.ts#authGuard",
    );

    let report = store
        .write(|tx| query::search(tx, scope_row, &Budget::default(), "auth"))
        .expect("search");
    let keys: Vec<HitKey> = report.rows.iter().map(|row| row.key).collect();
    assert!(
        keys.contains(&HitKey {
            kind: HitKind::Node,
            id: node
        }),
        "the node is returned: {keys:?}"
    );
    assert!(
        keys.contains(&HitKey {
            kind: HitKind::Fact,
            id: fact
        }),
        "the fact is returned: {keys:?}"
    );
    assert!(
        keys.contains(&HitKey {
            kind: HitKind::Symbol,
            id: symbol
        }),
        "the symbol is returned: {keys:?}"
    );
    assert!(!report.truncated, "everything fits the default budget");
    assert!(
        report.rows.len() <= Budget::default().max_rows,
        "row budget respected"
    );
    let payload = report.to_json();
    assert_eq!(payload.len(), report.bytes, "reported bytes are the payload size");
    assert!(
        payload.len() <= Budget::default().max_bytes,
        "byte budget respected: {} bytes",
        payload.len()
    );
    let fact_row = report
        .rows
        .iter()
        .find(|row| row.key == HitKey {
            kind: HitKind::Fact,
            id: fact,
        })
        .expect("fact row");
    assert_eq!(
        fact_row.label, "auth service signs tokens",
        "the fact row carries the stored sentence as its preview"
    );

    // D27-PA5: a returned fact gained exactly one access timestamp; the node
    // and symbol (no access log in the schema) gained nothing.
    assert_eq!(count(&store, "mq_access_log"), 1);
    let accessed: i64 = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_access_log WHERE fact_id = ?1",
                params![fact],
                |r| r.get(0),
            )
        })
        .expect("count access rows");
    assert_eq!(accessed, 1, "only the returned fact is bookkept");

    // A second call sees the recorded access without duplicating the row set.
    let again = store
        .write(|tx| query::search(tx, scope_row, &Budget::default(), "auth"))
        .expect("second search");
    assert_eq!(again.rows.len(), report.rows.len());
    assert_eq!(count(&store, "mq_access_log"), 2, "each read appends one access");

    // A term that matches nothing is an empty page, not an error.
    let empty = store
        .write(|tx| query::search(tx, scope_row, &Budget::default(), "zzzznotfound"))
        .expect("empty search");
    assert!(empty.rows.is_empty());
    assert!(!empty.truncated);
    assert_eq!(empty.to_json(), "[]");

    // Freshness gate (D25): an expired fact is not retrievable, the node stays.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_facts SET derived_freshness = 'expired' WHERE id = ?1",
                params![fact],
            )
        })
        .expect("expire fact");
    let after = store
        .write(|tx| query::search(tx, scope_row, &Budget::default(), "auth"))
        .expect("search after expiry");
    assert!(
        after.rows.iter().all(|row| row.key != HitKey {
            kind: HitKind::Fact,
            id: fact
        }),
        "expired facts leave lexical retrieval (no auto-delete, S9)"
    );
    assert_eq!(count(&store, "mq_facts"), 1, "expiry never deletes the fact");
    store.close().expect("close");
}

/// D28-P5 budget enforcement: with 1000 matching facts a default call returns
/// exactly `max_rows` rows with a truncation marker and a serialized payload
/// under `max_bytes`; a tight byte budget returns fewer rows and stays under
/// it; a zero row budget returns nothing; and long multi-byte labels are
/// previewed on a character boundary (UTF-8 safe).
#[test]
fn search_honors_row_and_byte_budgets_with_truncation_marker() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());

    let hub = insert_node(&store, scope_row, "auth-hub");
    store
        .write(|tx| {
            for index in 0..1000 {
                tx.execute(
                    "INSERT INTO mq_facts
                         (scope_id, subject_node_id, predicate, fact_text, confidence)
                     VALUES (?1, ?2, 'mentions', ?3, 0.9)",
                    params![scope_row, hub, format!("auth fact number {index:04}")],
                )?;
            }
            Ok(())
        })
        .expect("seed 1000 facts");

    let default_budget = Budget::default();
    let report = store
        .write(|tx| query::search(tx, scope_row, &default_budget, "auth"))
        .expect("default search");
    assert_eq!(
        report.rows.len(),
        default_budget.max_rows,
        "the row budget is exactly what a page holds"
    );
    assert!(report.truncated, "more matches existed than the page could hold");
    let payload = report.to_json();
    assert_eq!(payload.len(), report.bytes);
    assert!(
        payload.len() <= default_budget.max_bytes,
        "serialized payload stays under the byte budget: {} bytes",
        payload.len()
    );

    let tight = Budget {
        max_bytes: 400,
        max_rows: 25,
    };
    let report = store
        .write(|tx| query::search(tx, scope_row, &tight, "auth"))
        .expect("tight search");
    assert!(
        report.rows.len() < tight.max_rows,
        "the byte budget binds before the row budget: {} rows",
        report.rows.len()
    );
    assert!(report.truncated);
    assert!(
        report.to_json().len() <= tight.max_bytes,
        "tight payload: {} bytes",
        report.to_json().len()
    );

    let zero = Budget {
        max_bytes: 8192,
        max_rows: 0,
    };
    let report = store
        .write(|tx| query::search(tx, scope_row, &zero, "auth"))
        .expect("zero-row search");
    assert!(report.rows.is_empty());
    assert!(report.truncated, "an empty page from a matching query is truncated");
    assert_eq!(report.bytes, 2, "the empty JSON array is two bytes");

    // UTF-8-safe preview (D28-P5): the label stops at a char boundary, never
    // at a byte offset that would split a multi-byte sequence.
    let long_label = format!("multibyte-marker {}", "á".repeat(400));
    insert_fact(
        &store,
        scope_row,
        hub,
        None,
        Some(&long_label),
        "active",
    );
    let report = store
        .write(|tx| query::search(tx, scope_row, &Budget::default(), "multibyte-marker"))
        .expect("preview search");
    assert_eq!(report.rows.len(), 1, "only the unique marker fact matches");
    let label = &report.rows[0].label;
    assert_eq!(
        label.chars().count(),
        query::consts::PREVIEW_CHARS,
        "the label is cut to the preview budget"
    );
    assert!(
        long_label.starts_with(label),
        "the preview is a real prefix of the stored sentence"
    );
    assert_eq!(
        label.chars().last(),
        Some('á'),
        "the cut landed on a whole character"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// quipu_trace (D25)
// ---------------------------------------------------------------------------

/// `trace_fact` explains a fact from current columns only: each evidence line
/// is classified present / stale_source / orphan / missing, the fact's edges
/// are reported, and the verdict follows the stored freshness/lifecycle with a
/// stable reason literal.
#[test]
fn trace_fact_maps_evidence_states_and_freshness_verdicts() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());

    let subject = insert_node(&store, scope_row, "SQLite");
    let object = insert_node(&store, scope_row, "DuckDB");
    let fact = insert_fact(
        &store,
        scope_row,
        subject,
        Some(object),
        Some("SQLite persists facts"),
        "active",
    );

    // present: live source whose recorded version still matches its hash.
    let live = insert_source(&store, scope_row, "src/a.ts", "hash-live");
    insert_source_version(&store, live, "hash-live");
    // stale_source: the source was also observed in another content state.
    let drifting = insert_source(&store, scope_row, "src/b.ts", "hash-now");
    insert_source_version(&store, drifting, "hash-old");

    insert_evidence(&store, fact, Some(live), None, Some("src/a.ts:1"), "created_by");
    insert_evidence(&store, fact, Some(drifting), None, Some("src/b.ts:9"), "corroborative");
    insert_evidence(&store, fact, None, Some(999), None, "direct");
    insert_evidence(&store, fact, None, None, None, "derived");

    insert_edge(&store, scope_row, subject, object, "uses", None, None);
    insert_edge(
        &store,
        scope_row,
        object,
        subject,
        "derived_from",
        Some("2026-01-01T00:00:00.000Z"),
        None,
    );

    let report = store
        .with_connection(|conn| trace::trace_fact(conn, fact))
        .expect("trace");
    assert_eq!(report.fact_id, fact);
    assert_eq!(report.predicate, "uses");
    assert_eq!(report.fact_text.as_deref(), Some("SQLite persists facts"));
    assert_eq!(report.lifecycle_state, "candidate");
    assert_eq!(report.derived_freshness, "active");
    assert_eq!(report.verdict, Verdict::Active);
    assert_eq!(report.reason, "active");
    assert_eq!(
        report.evidences.iter().map(|e| e.state).collect::<Vec<_>>(),
        vec![
            EvidenceState::Present,
            EvidenceState::StaleSource,
            EvidenceState::Orphan,
            EvidenceState::Missing
        ],
        "evidence states are derived from the current joins"
    );
    assert_eq!(
        report.evidences.iter().map(|e| e.role.as_str()).collect::<Vec<_>>(),
        vec!["created_by", "corroborative", "direct", "derived"]
    );
    assert_eq!(report.evidences[0].locator.as_deref(), Some("src/a.ts:1"));
    assert_eq!(report.evidences[0].source_type, "file");
    assert_eq!(
        report.evidences[3].source_type, "note",
        "an unanchored evidence row falls back to its evidence kind"
    );
    assert_eq!(
        report.bridge.len(),
        2,
        "both edges the fact's subject/object participate in are reported"
    );
    assert_eq!(
        report.bridge.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        vec!["uses", "derived_from"]
    );
    assert!(!report.bridge[0].invalidated);
    assert!(report.bridge[1].invalidated, "an invalidated edge is flagged, not hidden");

    // Freshness verdicts: review states keep the fact visible but honest.
    for (freshness, verdict, reason) in [
        ("needs_review", Verdict::NeedsReview, "needs_review"),
        ("expired", Verdict::NeedsReview, "expired"),
        ("orphaned", Verdict::Orphaned, "orphaned"),
    ] {
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE mq_facts SET derived_freshness = ?2 WHERE id = ?1",
                    params![fact, freshness],
                )
            })
            .expect("set freshness");
        let report = store
            .with_connection(|conn| trace::trace_fact(conn, fact))
            .expect("trace freshness");
        assert_eq!(report.verdict, verdict, "freshness {freshness}");
        assert_eq!(report.reason, reason);
    }
    let orphaned = store
        .with_connection(|conn| trace::trace_fact(conn, fact))
        .expect("trace orphaned");
    assert!(
        orphaned.evidences.iter().all(|e| e.state == EvidenceState::Orphan),
        "an orphaned fact marks every evidence line orphaned"
    );

    // Superseded lifecycle outranks a residual orphaned freshness.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_facts SET lifecycle_state = 'superseded' WHERE id = ?1",
                params![fact],
            )
        })
        .expect("supersede");
    let superseded = store
        .with_connection(|conn| trace::trace_fact(conn, fact))
        .expect("trace superseded");
    assert_eq!(superseded.verdict, Verdict::Superseded);
    assert_eq!(superseded.reason, "superseded");
    assert_eq!(superseded.lifecycle_state, "superseded");

    // Missing fact id is an error, never an invented report.
    let missing = store
        .with_connection(|conn| trace::trace_fact(conn, 999_999))
        .expect_err("missing fact");
    assert!(
        matches!(
            missing,
            engine::store::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)
        ),
        "unexpected error: {missing:?}"
    );
    store.close().expect("close");
}

/// Honesty rule (D25 + S9, PA4/H1): a fact with no evidence at all is
/// `needs_review` / `no_evidence` even while its freshness column still says
/// `active` — "stored" is never reported as "verified", and tracing it mutates
/// nothing (no auto-delete, no silent lifecycle change).
#[test]
fn trace_fact_without_evidence_is_needs_review_no_evidence() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let subject = insert_node(&store, scope_row, "SQLite");
    let neighbor = insert_node(&store, scope_row, "DuckDB");
    let fact = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some("an unverified claim"),
        "active",
    );
    // A scalar-object fact participates through its subject alone: the bridge
    // lookup folds the absent object onto the subject instead of failing.
    insert_edge(&store, scope_row, subject, neighbor, "mentions", None, None);

    let report = store
        .with_connection(|conn| trace::trace_fact(conn, fact))
        .expect("trace");
    assert!(report.evidences.is_empty(), "the fixture really has no evidence");
    assert_eq!(report.derived_freshness, "active");
    assert_eq!(report.bridge.len(), 1, "the subject-only edge is reported");
    assert_eq!(report.bridge[0].target_node_id, neighbor);
    assert_eq!(report.bridge[0].kind, "mentions");
    assert_eq!(
        report.verdict,
        Verdict::NeedsReview,
        "a fact nobody can trace is never reported as active"
    );
    assert_eq!(report.reason, "no_evidence");
    assert_eq!(report.verdict.as_str(), "needs_review", "wire literal");

    // No state was rewritten by the read: the trace is honest, not corrective.
    let (lifecycle, freshness) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
                params![fact],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
        })
        .expect("read fact state");
    assert_eq!(lifecycle, "candidate");
    assert_eq!(freshness, "active");
    assert_eq!(count(&store, "mq_facts"), 1);
    assert_eq!(count(&store, "mq_fact_evidence"), 0);

    // Absent fact stays absent (the Optional lookup side of the same rule).
    let lookup: Option<i64> = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT id FROM mq_facts WHERE id = ?1",
                params![fact],
                |r| r.get(0),
            )
            .optional()
        })
        .expect("lookup");
    assert_eq!(lookup, Some(fact));
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// S1 — lexical admission gate before fusion
// ---------------------------------------------------------------------------

/// One gate fixture in its own database: a short fact that holds `auth` densely,
/// a long fact that holds it once (the trigram-weak hit the gate exists to
/// drop), four filler facts so the index has a realistic document count, and a
/// node whose name also matches — it lives in the *node* index, a different
/// bm25 scale (~1e-6 here against ~0.85 for the facts).
///
/// Each call builds an independent store, so two retrievals can be compared
/// exactly: a first call's D27-PA5 access rows would otherwise raise the second
/// call's salience and move the fused scores.
struct GateWorld {
    _dir: TempDir,
    store: Store,
    scope_row: i64,
    node: i64,
    dense: i64,
    diluted: i64,
}

fn gate_world() -> GateWorld {
    let (dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let node = insert_node(&store, scope_row, "auth-hub");
    let dense = insert_fact(
        &store,
        scope_row,
        node,
        None,
        Some("auth gate guards the endpoint"),
        "active",
    );
    let diluted_text = format!("{}auth", "filler ".repeat(80));
    let diluted = insert_fact(&store, scope_row, node, None, Some(&diluted_text), "active");
    for text in [
        "registry rows",
        "manifest parsers",
        "scope resolver",
        "budget page",
    ] {
        insert_fact(&store, scope_row, node, None, Some(text), "active");
    }
    GateWorld {
        _dir: dir,
        store,
        scope_row,
        node,
        dense,
        diluted,
    }
}

impl GateWorld {
    fn dense_key(&self) -> HitKey {
        HitKey {
            kind: HitKind::Fact,
            id: self.dense,
        }
    }

    fn diluted_key(&self) -> HitKey {
        HitKey {
            kind: HitKind::Fact,
            id: self.diluted,
        }
    }

    fn node_key(&self) -> HitKey {
        HitKey {
            kind: HitKind::Node,
            id: self.node,
        }
    }

    fn lexical(&self, gate: &LexicalGate) -> Vec<LexicalHit> {
        lexical_gated(&self.store, self.scope_row, "auth", &Budget::default(), gate)
    }

    fn search(&self, gate: &LexicalGate) -> query::SearchReport {
        search_gated(&self.store, self.scope_row, "auth", &Budget::default(), gate)
    }
}

/// Relevance (`-bm25`) of one hit, measured rather than assumed before a floor
/// is chosen against it.
fn relevance_of(page: &[LexicalHit], kind: HitKind, id: i64) -> f64 {
    let wanted = HitKey { kind, id };
    -page
        .iter()
        .find(|candidate| candidate.key == wanted)
        .unwrap_or_else(|| panic!("{wanted:?} is not in {page:?}"))
        .bm25
}

/// S1 + S3 (MNE-008 analog): the gate runs on the candidate list **before**
/// fusion, so a single-word query whose hit is trigram-weak (the query word
/// appears once inside a long document) is not a result when the gate is on,
/// while the dense hit of the same query survives.
///
/// The floor is relative to the best score of the hit's own kind, and the
/// fixture proves the separation it relies on instead of assuming it: the
/// diluted fact scores less than half the dense one, and the matching node — a
/// different FTS5 index, hence a different bm25 scale — is never compared
/// against the fact corpus.
#[test]
fn admission_gate_drops_a_diluted_single_word_hit_before_fusion() {
    let world = gate_world();
    let (dense_key, diluted_key, node_key) =
        (world.dense_key(), world.diluted_key(), world.node_key());

    // Gate OFF: the ungated page holds both facts, dense first (bm25), and the
    // node from its own index.
    let ungated = world.lexical(&LexicalGate::disabled());
    assert_eq!(ids(&ungated), vec![dense_key, diluted_key, node_key]);
    let dense_relevance = relevance_of(&ungated, HitKind::Fact, world.dense);
    let diluted_relevance = relevance_of(&ungated, HitKind::Fact, world.diluted);
    assert!(
        diluted_relevance * 2.0 < dense_relevance,
        "fixture precondition: the diluted hit is under half the dense one \
         (dense {dense_relevance}, diluted {diluted_relevance})"
    );

    // Gate ON at 0.5: the diluted fact is gone, the dense fact and the node hit
    // stay.
    let gate = LexicalGate::with_floor(0.5);
    assert!(gate.is_enabled());
    assert_eq!(gate.floor(), Some(0.5));
    let gated = world.lexical(&gate);
    assert_eq!(
        ids(&gated),
        vec![dense_key, node_key],
        "the diluted single-word hit is dropped before fusion: {gated:?}"
    );

    // The same verdict through the whole pipeline: the dropped candidate is not
    // ranked, not paged, and not access-bookkept (it is a fact, so the OFF page
    // would have booked it).
    let report = world.search(&gate);
    assert_eq!(
        report.rows.iter().map(|shown| shown.key).collect::<Vec<_>>(),
        vec![dense_key, node_key],
        "fused page: {report:?}"
    );
    assert_eq!(
        count(&world.store, "mq_access_log"),
        1,
        "only the returned fact is access-bookkept"
    );
    world.store.close().expect("close");
}

/// S1 compatibility pin: **absent config means the gate is OFF**, and the OFF
/// path is the pre-gate pipeline byte for byte (the P2 keyword-bag fix bea575c
/// is measured against exactly this). Resolution goes through the same pure
/// entry point production uses; only the file/env sources are supplied by the
/// test, so the machine's real `~/.mnemora/config.toml` cannot decide it.
#[test]
fn the_gate_is_off_without_config_so_the_page_is_the_pre_gate_pipeline() {
    // Absent config → OFF, and that is also the default and the explicit OFF.
    let absent = LexicalGate::from_sources(None, None);
    assert!(!absent.is_enabled(), "absent config must not invent a gate");
    assert_eq!(absent.floor(), None);
    assert_eq!(absent, LexicalGate::disabled());
    assert_eq!(absent, LexicalGate::default());
    // A config file without the keys (or with the switch on but no floor) is
    // still no gate.
    for text in [
        "",
        "[retrieval]",
        "# commented out\n[projects.acme]\npath = \"/work/acme\"",
        "[retrieval]\nlexical_gate = true\n",
    ] {
        assert!(
            !LexicalGate::from_sources(Some(text), None).is_enabled(),
            "config {text:?} must leave the gate OFF"
        );
    }

    // Byte-identical OFF path in two independent stores: same rows, same order,
    // same bm25 values, same page (score included).
    let resolved_world = gate_world();
    let explicit_world = gate_world();
    let (dense_key, diluted_key, node_key) = (
        resolved_world.dense_key(),
        resolved_world.diluted_key(),
        resolved_world.node_key(),
    );
    let resolved = resolved_world.lexical(&absent);
    assert_eq!(resolved, explicit_world.lexical(&LexicalGate::disabled()));
    assert_eq!(
        ids(&resolved),
        vec![dense_key, diluted_key, node_key],
        "the OFF path keeps every candidate the lexical stage returned"
    );
    assert_eq!(
        resolved_world.search(&absent),
        explicit_world.search(&LexicalGate::disabled()),
        "the whole page (rows, scores, truncation, byte count) is unchanged"
    );
    resolved_world.store.close().expect("close");
    explicit_world.store.close().expect("close");
}

/// S1 "graded, not binary": the gate is a threshold on a continuous score, so a
/// lower floor keeps strictly more candidates and the strictest floor keeps only
/// the best of each kind — it never becomes an all-or-nothing category.
#[test]
fn the_gate_is_a_threshold_so_a_lower_floor_keeps_more_candidates() {
    let world = gate_world();
    let (dense_key, diluted_key, node_key) =
        (world.dense_key(), world.diluted_key(), world.node_key());

    let strict = world.lexical(&LexicalGate::with_floor(0.5));
    let loose = world.lexical(&LexicalGate::with_floor(0.1));
    assert_eq!(ids(&strict), vec![dense_key, node_key]);
    assert_eq!(
        ids(&loose),
        vec![dense_key, diluted_key, node_key],
        "a floor below the diluted hit's fraction keeps it: {loose:?}"
    );

    // The strictest admissible floor keeps exactly the best of each kind.
    let top_only = world.lexical(&LexicalGate::with_floor(1.0));
    assert_eq!(ids(&top_only), vec![dense_key, node_key]);

    // Out-of-range floors are not a gate at all (never an emptied page).
    for bad in [0.0, -0.5, 1.5, f64::NAN, f64::INFINITY] {
        assert_eq!(
            LexicalGate::with_floor(bad),
            LexicalGate::disabled(),
            "floor {bad} must not be a gate"
        );
    }
    world.store.close().expect("close");
}

/// The two P2 dogfood facts in one database, in their own scope: the keyword
/// bag fact (bea575c) and the scattered-words fact. Two independent stores can
/// be compared exactly, so the gate-ON and gate-OFF pages (scores included) are
/// directly comparable.
struct P2World {
    _dir: TempDir,
    store: Store,
    scope_row: i64,
    bag_fact: i64,
    scope_fact: i64,
}

fn p2_world() -> P2World {
    let (dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let subject = insert_node(&store, scope_row, "Mnemora Quipu");
    let bag_fact = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some(
            "Mnemora Quipu uses no machine learning and no embeddings: retrieval is FTS5 \
             plus graph traversal fused with RRF, entity resolution is fully deterministic.",
        ),
        "active",
    );
    let scope_fact = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some(
            "Unit P1 decision: /summary and /status must honor a caller-named canonical \
             scope (via existing scope_for); an unnamed call keeps the daemon's scope.",
        ),
        "active",
    );
    P2World {
        _dir: dir,
        store,
        scope_row,
        bag_fact,
        scope_fact,
    }
}

impl P2World {
    fn lexical(&self, term: &str, gate: &LexicalGate) -> Vec<LexicalHit> {
        lexical_gated(&self.store, self.scope_row, term, &Budget::default(), gate)
    }

    fn search(&self, term: &str, gate: &LexicalGate) -> query::SearchReport {
        search_gated(&self.store, self.scope_row, term, &Budget::default(), gate)
    }
}

/// S1 + S3 (MNE-008 analog; the P2 regression set is the pin): the P2 dogfood
/// queries return **the same rows** with the gate ON and OFF — the gate cannot
/// touch a candidate that is the best of its kind, which is what makes the
/// AND-joined keyword bag safe — and a strong multi-word hit is unchanged.
#[test]
fn the_gate_keeps_the_p2_conversational_queries_unchanged() {
    let off_world = p2_world();
    let on_world = p2_world();
    let gate = LexicalGate::with_floor(0.9);
    assert!(gate.is_enabled());

    for (term, id) in [
        ("machine learning embeddings retrieval", off_world.bag_fact),
        (
            "caller-named canonical scope summary status",
            off_world.scope_fact,
        ),
    ] {
        let expected = HitKey {
            kind: HitKind::Fact,
            id,
        };
        let off = off_world.lexical(term, &LexicalGate::disabled());
        let on = on_world.lexical(term, &gate);
        assert_eq!(off, on, "gate ON must not change {term:?}: {on:?}");
        assert_eq!(ids(&on), vec![expected], "term {term:?} finds its fact");

        // The same through the whole pipeline (lexical → gate → fusion → page).
        let off_report = off_world.search(term, &LexicalGate::disabled());
        let on_report = on_world.search(term, &gate);
        assert_eq!(off_report, on_report, "fused page for {term:?}");
        assert_eq!(on_report.rows.len(), 1, "one strong multi-word hit");
        assert_eq!(on_report.rows[0].key, expected);
    }
    off_world.store.close().expect("close");
    on_world.store.close().expect("close");
}

/// S1 config plumbing: the documented keys of the `[retrieval]` section, the
/// operator switch, and their precedence — the kill switches win, and an
/// unrelated or mistyped value never switches the gate on.
#[test]
fn the_gate_resolves_from_config_and_env_with_the_kill_switch_winning() {
    let enabled = "[retrieval]\nmin_lexical_fraction = 0.5\n";
    assert_eq!(
        LexicalGate::from_sources(Some(enabled), None),
        LexicalGate::with_floor(0.5)
    );
    // Quoted value, trailing comment, and a real config file with other
    // sections (the layout the scope resolver reads).
    assert_eq!(
        LexicalGate::from_sources(
            Some(
                "# durable layout\n[projects.acme-platform]\npath = \"/work/acme\"\n\n\
                 [retrieval]\nmin_lexical_fraction = \"0.25\" # graded floor\n"
            ),
            None
        ),
        LexicalGate::with_floor(0.25)
    );
    // The keys belong to the `[retrieval]` section, not to any other table.
    assert!(
        !LexicalGate::from_sources(
            Some("[search]\nmin_lexical_fraction = 0.5\nlexical_gate = true"),
            None
        )
        .is_enabled()
    );
    // Explicit config kill switch beats the floor.
    assert_eq!(
        LexicalGate::from_sources(
            Some("[retrieval]\nmin_lexical_fraction = 0.5\nlexical_gate = false"),
            None
        ),
        LexicalGate::disabled()
    );
    // Operator switch beats the config file, in every documented spelling.
    for off in ["0", "off", "false", "no", "OFF", " False "] {
        assert_eq!(
            LexicalGate::from_sources(Some(enabled), Some(off)),
            LexicalGate::disabled(),
            "env {off:?} must kill the gate"
        );
    }
    // A value that is not an off-word never enables the gate by itself.
    for other in ["1", "on", "true", "yes", "", "maybe"] {
        assert_eq!(
            LexicalGate::from_sources(Some(enabled), Some(other)),
            LexicalGate::with_floor(0.5),
            "env {other:?} must not change the config verdict"
        );
        assert!(
            !LexicalGate::from_sources(None, Some(other)).is_enabled(),
            "env {other:?} alone must not enable the gate"
        );
    }
    // Unparseable or out-of-range floors leave the gate OFF.
    for bad in ["0", "-0.5", "1.5", "nan", "inf", "half", ""] {
        let text = format!("[retrieval]\nmin_lexical_fraction = {bad}");
        assert!(
            !LexicalGate::from_sources(Some(&text), None).is_enabled(),
            "floor {bad:?} must not be a gate"
        );
    }
}

// ---------------------------------------------------------------------------
// Hindsight adoption round 1 — token-ranked budget (S1), provenance budget
// (S2) and `cap_per_source` (S3)
//
// Source anchors: `docs/research/MNEMORA_QUIPU_HINDSIGHT_REVERSE_ENGINEERING.md`
// §4.8 (`fact_budget.py` five decisions, `source_facts.py` second application),
// §4.3 (`cap_per_source`, disabled by default), §9.2 candidates 1-3 and the
// §11 HSI-001..HSI-008 criteria. Every assertion below is made through the
// engine's public interface; no test reads internal storage to decide a
// budget verdict.
// ---------------------------------------------------------------------------

/// The query term every token-budget fixture matches on. Kept short (three
/// characters, the smallest trigram) so a fixture can hold many words inside
/// the `PREVIEW_CHARS` window the budget is measured on — a longer word would be
/// preview-cut and the cost would no longer be the fixture's word count.
const TOKEN_TERM: &str = "btk";

/// One fact whose label is `copies` repetitions of [`TOKEN_TERM`] followed by
/// `padding` filler words. Two independent knobs, which is what lets a fixture
/// separate **rank** (driven by term frequency) from **cost** (driven by the
/// word count the budget is estimated from): a fact can be expensive and
/// best-ranked, or cheap and worst-ranked.
fn sized_fact(store: &Store, scope_row: i64, hub: i64, copies: usize, padding: usize) -> i64 {
    let mut text = String::new();
    for _ in 0..copies {
        text.push_str(TOKEN_TERM);
        text.push(' ');
    }
    for _ in 0..padding {
        text.push_str("p ");
    }
    let text = text.trim_end().to_owned();
    insert_fact(store, scope_row, hub, None, Some(&text), "active")
}

/// Whole pipeline with explicit gate **and** explicit budgets, so no test reads
/// the machine's `~/.mnemora/config.toml` to decide what it asserts.
fn search_limited(
    store: &Store,
    scope_row: i64,
    term: &str,
    budget: &Budget,
    limits: &RetrievalLimits,
) -> query::SearchReport {
    store
        .write(|tx| {
            query::search_with_limits(
                tx,
                scope_row,
                budget,
                term,
                &LexicalGate::disabled(),
                limits,
            )
        })
        .expect("limited search")
}

/// The fact ids of one page, in page order.
fn page_ids(report: &query::SearchReport) -> Vec<i64> {
    report
        .rows
        .iter()
        .filter(|row| row.key.kind == HitKind::Fact)
        .map(|row| row.key.id)
        .collect()
}

/// Limits with a token budget that admits everything a fixture holds, so the
/// rank order can be read without a second mechanism in the way.
fn unlimited_tokens() -> RetrievalLimits {
    RetrievalLimits {
        max_tokens: 100_000,
        ..RetrievalLimits::default()
    }
}

/// HSI-001 (§11; §9.2 candidate 1 — "the budget is spent in rank order"): with
/// a budget that fits the top three of five, the page is the three **best
/// ranked** facts, not the three shortest.
///
/// The fixture makes the two rules disagree by construction: term frequency
/// orders the facts and the word count — the cost the budget is estimated from
/// — *decreases* along that order, so the three best-ranked facts are the three
/// most expensive ones. A size-first picker would return the tail.
#[test]
fn hsi_001_the_token_budget_spends_in_rank_order_not_size_order() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let hub = insert_node(&store, scope_row, "budget-hub");

    // (copies of the term, padding words) → cost = ceil(words / 4) tokens.
    let facts = [(11, 12), (9, 9), (7, 6), (5, 3), (3, 0)]
        .map(|(copies, padding)| sized_fact(&store, scope_row, hub, copies, padding));
    let costs: Vec<usize> = [23, 18, 13, 8, 3]
        .iter()
        .map(|words| query::estimate_tokens("x ".repeat(*words).as_str()))
        .collect();
    assert_eq!(costs, vec![6, 5, 4, 2, 1], "fixture costs");

    let baseline = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &unlimited_tokens(),
    );
    assert_eq!(
        page_ids(&baseline),
        facts.to_vec(),
        "fixture precondition: rank order follows term frequency, best first"
    );
    assert!(!baseline.truncated, "fixture precondition: every id fitted");

    // A budget of exactly the three best-ranked costs: 6 + 5 + 4 = 15 tokens.
    let top_three = costs[0] + costs[1] + costs[2];
    let report = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &RetrievalLimits {
            max_tokens: top_three,
            ..RetrievalLimits::default()
        },
    );
    assert_eq!(
        page_ids(&report),
        facts[..3].to_vec(),
        "the page is the best-ranked prefix, not the three shortest"
    );
    assert_eq!(report.tokens, top_three, "the reported cost is what was spent");
    assert!(report.truncated, "two ranked facts were discarded");
    let mut cheapest = facts.to_vec();
    cheapest.sort_by_key(|id| costs[facts.iter().position(|f| f == id).unwrap()]);
    assert_ne!(
        page_ids(&report),
        cheapest[..3].to_vec(),
        "fixture precondition: a size-first picker would answer differently"
    );
    store.close().expect("close");
}

/// HSI-002 (§11; §9.2 candidate 1 — "one oversized fact skips itself only"): an
/// enormous fact in position 2 does not stop the three shorter facts behind it
/// from being returned.
///
/// Exact count and the big fact absent: a `break`-on-first-miss budget would
/// return one row, a size-ordered one would return the tail without the
/// best-ranked fact.
#[test]
fn hsi_002_one_oversized_fact_skips_itself_without_evicting_shorter_ones() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let hub = insert_node(&store, scope_row, "budget-hub");

    let top = sized_fact(&store, scope_row, hub, 12, 0); // 12 words → 3 tokens
    let big = sized_fact(&store, scope_row, hub, 10, 30); // 40 words → 10 tokens
    let small = [
        sized_fact(&store, scope_row, hub, 1, 0),
        sized_fact(&store, scope_row, hub, 1, 0),
        sized_fact(&store, scope_row, hub, 1, 0),
    ];

    let baseline = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &unlimited_tokens(),
    );
    let expected_order = vec![top, big, small[0], small[1], small[2]];
    assert_eq!(
        page_ids(&baseline),
        expected_order,
        "fixture precondition: the oversized fact is ranked second"
    );

    // 3 + 1 + 1 + 1 tokens: the two best-ranked short facts behind the big one
    // and the top-ranked fact fit; the oversized fact never does.
    let report = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &RetrievalLimits {
            max_tokens: 6,
            ..RetrievalLimits::default()
        },
    );
    assert_eq!(
        page_ids(&report),
        vec![top, small[0], small[1], small[2]],
        "the big fact skips itself; the shorter facts behind it still fit"
    );
    assert!(
        !page_ids(&report).contains(&big),
        "the oversized fact is absent, not truncated mid-sentence"
    );
    assert_eq!(report.tokens, 6);
    assert!(report.truncated);
    store.close().expect("close");
}

/// HSI-003 (§11; §9.2 candidate 1 — floor of one): when no fact fits, the
/// **single best-ranked** fact is returned whole and the reported cost is over
/// the budget. An empty answer would read as "this scope knows nothing about
/// that".
#[test]
fn hsi_003_floor_of_one_returns_the_top_fact_over_budget() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let hub = insert_node(&store, scope_row, "budget-hub");
    // Identical labels: equal bm25, so the id tie-break fixes the rank order.
    let facts = [
        sized_fact(&store, scope_row, hub, 2, 6), // 8 words → 2 tokens
        sized_fact(&store, scope_row, hub, 2, 6),
        sized_fact(&store, scope_row, hub, 2, 6),
    ];

    let report = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &RetrievalLimits {
            max_tokens: 1,
            ..RetrievalLimits::default()
        },
    );
    assert_eq!(
        page_ids(&report),
        vec![facts[0]],
        "exactly one fact, and it is the best-ranked one"
    );
    assert!(
        report.tokens > 1,
        "the floor reports its real cost, over the 1-token budget: {}",
        report.tokens
    );
    assert!(report.truncated, "the other ranked facts were discarded");
    store.close().expect("close");
}

/// HSI-004 (§11; §9.2 candidate 1 — `max_tokens = 0` is "no facts"): a zero
/// token budget returns zero facts, applies no floor and is not an error.
#[test]
fn hsi_004_a_zero_token_budget_returns_no_facts_and_no_floor() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let hub = insert_node(&store, scope_row, "budget-hub");
    sized_fact(&store, scope_row, hub, 4, 0);
    sized_fact(&store, scope_row, hub, 3, 0);

    let report = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &RetrievalLimits {
            max_tokens: 0,
            ..RetrievalLimits::default()
        },
    );
    assert!(report.rows.is_empty(), "zero budget means zero facts");
    assert_eq!(report.tokens, 0, "nothing was spent");
    assert!(
        report.truncated,
        "the query matched and nothing was shown: an explicit truncation"
    );
    store.close().expect("close");
}

/// HSI-005 (§11; §9.2 candidate 1 — `truncated` is a budget verdict): true
/// exactly when something was discarded by budget, false when every ranked id
/// reached the page.
#[test]
fn hsi_005_truncated_is_true_only_when_a_budget_discarded_something() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let hub = insert_node(&store, scope_row, "budget-hub");
    let facts = [
        sized_fact(&store, scope_row, hub, 1, 3), // 4 words → 1 token each
        sized_fact(&store, scope_row, hub, 1, 3),
        sized_fact(&store, scope_row, hub, 1, 3),
    ];

    let roomy = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &RetrievalLimits {
            max_tokens: 3,
            ..RetrievalLimits::default()
        },
    );
    assert_eq!(page_ids(&roomy), facts.to_vec(), "all three fit");
    assert_eq!(roomy.tokens, 3);
    assert!(!roomy.truncated, "nothing was discarded, so nothing is truncated");

    let tight = search_limited(
        &store,
        scope_row,
        TOKEN_TERM,
        &Budget::default(),
        &RetrievalLimits {
            max_tokens: 2,
            ..RetrievalLimits::default()
        },
    );
    assert_eq!(page_ids(&tight), facts[..2].to_vec());
    assert_eq!(tight.tokens, 2);
    assert!(tight.truncated, "the third fact was discarded by the token budget");
    store.close().expect("close");
}

/// HSI-006 (§11; §9.2 candidate 2 — the same budget on the provenance map): the
/// map fills up to its own token budget in reference order, and a reference
/// that **did not fit** is reported separately from one that **does not
/// exist**, so a dangling reference is never mistaken for a budget cut (nor the
/// reverse).
#[test]
fn hsi_006_the_provenance_map_separates_budget_cuts_from_dangling_references() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let subject = insert_node(&store, scope_row, "SQLite");
    let fact = insert_fact(
        &store,
        scope_row,
        subject,
        None,
        Some("SQLite persists facts"),
        "active",
    );
    let first = insert_source(&store, scope_row, "src/a.ts", "hash-a");
    let second = insert_source(&store, scope_row, "src/b.ts", "hash-b");
    let third = insert_source(&store, scope_row, "src/c.ts", "hash-c");
    let dangling = 999_999;
    insert_evidence(&store, fact, Some(first), None, Some("L1"), "created_by");
    insert_evidence(&store, fact, Some(second), None, Some("L2"), "corroborative");
    // A reference to a source row that does not exist. Today's writes cannot
    // produce one (the schema's foreign key forbids it), which is exactly why
    // the case needs a test: it is the shape a store written before the key —
    // or an imported one — can hold, and the map must report it as *missing*
    // rather than as a budget cut.
    store
        .with_connection(|conn| {
            conn.pragma_update(None, "foreign_keys", "OFF")?;
            conn.execute(
                "INSERT INTO mq_fact_evidence (fact_id, source_id, evidence_kind, role)
                 VALUES (?1, ?2, 'note', 'direct')",
                params![fact, dangling],
            )?;
            conn.pragma_update(None, "foreign_keys", "ON")
        })
        .expect("insert a dangling evidence reference");
    insert_evidence(&store, fact, Some(third), None, Some("L3"), "corroborative");

    // One token per reference: only the first fits.
    let tight = store
        .with_connection(|conn| {
            trace::trace_fact_with_limits(
                conn,
                fact,
                &RetrievalLimits {
                    provenance_max_tokens: 1,
                    ..RetrievalLimits::default()
                },
            )
        })
        .expect("trace with a tight provenance budget");
    let map = &tight.provenance;
    assert_eq!(
        map.entries
            .iter()
            .map(|entry| (entry.source_id, entry.uri.as_str()))
            .collect::<Vec<_>>(),
        vec![(first, "src/a.ts")],
        "the map holds what its budget could carry, in reference order"
    );
    assert_eq!(map.tokens, 1);
    assert_eq!(
        map.omitted,
        vec![second, third],
        "references that did not fit are reported as budget cuts"
    );
    assert_eq!(
        map.missing,
        vec![dangling],
        "a reference whose source row does not exist is reported on its own"
    );
    assert!(
        !map.omitted.contains(&dangling),
        "a dangling reference is not a budget cut"
    );
    assert!(
        !map.missing.contains(&second),
        "a budget cut is not a dangling reference"
    );
    assert!(map.truncated, "the map was filled to a smaller budget");

    // The same fact with room for every reference: nothing is truncated, and —
    // the second half of the criterion — the dangling reference is still
    // reported, so \"missing\" never depends on the budget.
    let roomy = store
        .with_connection(|conn| {
            trace::trace_fact_with_limits(
                conn,
                fact,
                &RetrievalLimits {
                    provenance_max_tokens: 100,
                    ..RetrievalLimits::default()
                },
            )
        })
        .expect("trace with a roomy provenance budget");
    let map = &roomy.provenance;
    assert_eq!(
        map.entries.iter().map(|entry| entry.source_id).collect::<Vec<_>>(),
        vec![first, second, third]
    );
    assert_eq!(map.tokens, 3);
    assert!(map.omitted.is_empty());
    assert_eq!(map.missing, vec![dangling]);
    assert!(!map.truncated, "a complete map is not a truncated one");
    assert_eq!(
        roomy.evidences.len(),
        tight.evidences.len(),
        "budgeting the map never drops the evidence lines themselves"
    );
    store.close().expect("close");
}

/// HSI-007 (§11; §9.2 candidate 3 — `cap_per_source` before fusion): with an
/// arm returning 1.000 results and a cap of 50, the fusion sees at most 50 of
/// that arm and every other arm keeps its own quota.
#[test]
fn hsi_007_cap_per_source_bounds_each_arm_before_fusion() {
    let lexical: Vec<HitKey> = (0..1_000)
        .map(|index| HitKey {
            kind: HitKind::Fact,
            id: 1_000_000 + index,
        })
        .collect();
    let graph: Vec<HitKey> = (0..1_000)
        .map(|index| HitKey {
            kind: HitKind::Node,
            id: 2_000_000 + index,
        })
        .collect();

    let fused = query::combined_rank_with_cap(&lexical, &graph, &[], 50);
    assert_eq!(
        fused.len(),
        100,
        "each of the two arms contributes exactly its cap"
    );
    let lexical_ids: Vec<i64> = fused
        .iter()
        .filter(|(key, _)| key.kind == HitKind::Fact)
        .map(|(key, _)| key.id)
        .collect();
    let graph_ids: Vec<i64> = fused
        .iter()
        .filter(|(key, _)| key.kind == HitKind::Node)
        .map(|(key, _)| key.id)
        .collect();
    assert_eq!(
        lexical_ids,
        (1_000_000..1_000_050).collect::<Vec<_>>(),
        "the capped arm contributes its top 50, best-ranked first"
    );
    assert_eq!(
        graph_ids,
        (2_000_000..2_000_050).collect::<Vec<_>>(),
        "the other arm keeps its own quota instead of being crowded out"
    );
}

/// HSI-007 through the public entry point (S3 wiring): the per-arm cap reaches
/// the graph arm of a real search, so a hub with a wide neighbourhood cannot
/// fill the merged pool. `cap_per_source = 0` is the pre-cap page.
#[test]
fn hsi_007_cap_per_source_caps_the_graph_arm_of_a_real_search() {
    let (_dir, store) = open_store();
    let scope_row = scope_row_id(&store, &acme());
    let hub = insert_node(&store, scope_row, "cap-hub");
    for index in 0..5 {
        let neighbor = insert_node(&store, scope_row, &format!("neighbor {index}"));
        insert_edge(&store, scope_row, hub, neighbor, "mentions", None, None);
    }

    let graph_rows = |report: &query::SearchReport| {
        report
            .rows
            .iter()
            .filter(|row| row.key.kind == HitKind::Node && row.key.id != hub)
            .count()
    };
    let uncapped = search_limited(
        &store,
        scope_row,
        "cap-hub",
        &Budget::default(),
        &RetrievalLimits::default(),
    );
    assert_eq!(
        graph_rows(&uncapped),
        5,
        "the disabled cap keeps the whole graph arm: {uncapped:?}"
    );

    let capped = search_limited(
        &store,
        scope_row,
        "cap-hub",
        &Budget::default(),
        &RetrievalLimits {
            cap_per_source: 2,
            ..RetrievalLimits::default()
        },
    );
    assert_eq!(
        graph_rows(&capped),
        2,
        "the graph arm contributes at most its cap: {capped:?}"
    );
    assert!(
        capped.rows.iter().any(|row| row.key.id == hub),
        "the lexical hit of the same query is untouched by the arm cap"
    );
    store.close().expect("close");
}

/// HSI-008 (§11; §9.2 candidate 3 — `cap_per_source` disabled): with the cap at
/// 0 — the documented default — the fusion is the pre-cap fusion, byte for
/// byte, and a cap that does not bind changes nothing either.
#[test]
fn hsi_008_cap_zero_is_the_pre_cap_fusion() {
    let lexical: Vec<HitKey> = (0..5)
        .map(|index| HitKey {
            kind: HitKind::Fact,
            id: 100 + index,
        })
        .collect();
    let graph: Vec<HitKey> = (0..3)
        .map(|index| HitKey {
            kind: HitKind::Node,
            id: 200 + index,
        })
        .collect();
    let salience = vec![
        (
            HitKey {
                kind: HitKind::Fact,
                id: 103,
            },
            2.0,
        ),
        (
            HitKey {
                kind: HitKind::Node,
                id: 200,
            },
            1.0,
        ),
    ];

    let baseline = query::combined_rank(&lexical, &graph, &salience);
    assert_eq!(
        query::combined_rank_with_cap(&lexical, &graph, &salience, 0),
        baseline,
        "cap = 0 is the documented default and disables the cap entirely"
    );
    assert_eq!(
        RetrievalLimits::default().cap_per_source,
        0,
        "the shipped default is the disabled cap"
    );
    assert_eq!(
        query::combined_rank_with_cap(&lexical, &graph, &salience, 1_000),
        baseline,
        "a cap above every arm's length cannot change the result"
    );
    assert_eq!(baseline.len(), 8, "both arms contribute their every candidate");
}

/// Budget knobs of the `[retrieval]` section (S5: config-driven, one section,
/// the same lenient parser the gate uses). The defaults are the shipped budget;
/// invalid values keep the default instead of inventing one.
#[test]
fn retrieval_limits_resolve_from_the_documented_config_keys() {
    let defaults = RetrievalLimits::default();
    assert_eq!(defaults.max_tokens, query::consts::DEFAULT_MAX_TOKENS);
    assert_eq!(
        defaults.provenance_max_tokens,
        query::consts::DEFAULT_PROVENANCE_MAX_TOKENS
    );
    assert_eq!(defaults.cap_per_source, 0);
    assert_eq!(
        RetrievalLimits::from_sources(None),
        defaults,
        "absent config is the shipped budget, not an absent budget"
    );

    let text = "[retrieval]\nmax_tokens = 0\nprovenance_max_tokens = 12\ncap_per_source = 50\n";
    assert_eq!(
        RetrievalLimits::from_sources(Some(text)),
        RetrievalLimits {
            max_tokens: 0,
            provenance_max_tokens: 12,
            cap_per_source: 50,
        }
    );
    // Quoted values, trailing comments and a file with other sections: the same
    // lenient reading the scope resolver and the gate apply.
    assert_eq!(
        RetrievalLimits::from_sources(Some(
            "# durable layout\n[projects.acme-platform]\npath = \"/work/acme\"\n\n\
             [retrieval]\nmax_tokens = \"4096\" # page budget\ncap_per_source = 40\n"
        )),
        RetrievalLimits {
            max_tokens: 4096,
            cap_per_source: 40,
            ..RetrievalLimits::default()
        }
    );
    // The keys belong to `[retrieval]`, not to any other table.
    assert_eq!(
        RetrievalLimits::from_sources(Some("[search]\nmax_tokens = 7\ncap_per_source = 3")),
        defaults
    );
    // A malformed or negative number is not a budget.
    for bad in ["-1", "half", "", "1.5"] {
        let text = format!("[retrieval]\nmax_tokens = {bad}");
        assert_eq!(
            RetrievalLimits::from_sources(Some(&text)),
            defaults,
            "value {bad:?} must keep the default budget"
        );
    }
}

/// S1 unit: the budget is estimated as `ceil(words / 4)` — deterministic, no
/// model, and rounded **up**, so a one-word preview is never free.
#[test]
fn estimate_tokens_is_one_token_per_four_words_rounded_up() {
    assert_eq!(query::estimate_tokens(""), 0, "empty text costs nothing");
    assert_eq!(query::estimate_tokens("one"), 1, "a word rounds up to a token");
    assert_eq!(query::estimate_tokens("a b c d"), 1, "four words are one token");
    assert_eq!(query::estimate_tokens("a b c d e"), 2, "five words are two");
    assert_eq!(
        query::estimate_tokens("a b c d e f g h"),
        2,
        "eight words are two tokens"
    );
}
