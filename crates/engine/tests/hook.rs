//! Hook-commit tests (task C2 [S2]): the deterministic post-commit hook.
//!
//! Two rules are pinned here, each through the public engine API:
//!
//! - `gitmeta::last_commit` reads HEAD's changed paths in ONE locale-independent
//!   `git` pass, reports an empty repository as `Ok(None)` and fails closed
//!   outside a repository;
//! - `hook::enqueue_commit_candidates` maps those paths to code symbols, follows
//!   the bridge edges that touch them to the facts on the other end, and queues
//!   one typed `fact_revalidation` candidate per `(fact, symbol, relation)` —
//!   inside the caller's single write transaction, idempotently, and without
//!   mutating the graph (D24-H3: the hook proposes, `quipu_review` decides);
//! - S1 coalescing: a later commit that touches a triple the queue already holds
//!   as *pending* updates that proposal (the newer commit stamped, the
//!   `affected_commits` counter raised) instead of queueing a duplicate, while a
//!   decided proposal never coalesces and replaying one commit changes nothing.
//!
//! Contracts: `odd/tasks/usage-metrics-and-hooks.md` S2/S4; D4 bridge
//! vocabulary; D27-PA7 typed candidates; D27-PA3 (nothing here enqueues or
//! executes a job). Scratch state lives in the system temp dir, never in the
//! worktree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::gitmeta::{GitError, LastCommit, last_commit};
use engine::hook::enqueue_commit_candidates;
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::freshness::{Decision, decide_candidate};
use engine::store::scope_bindings::ensure_scope;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// One open store on a fresh temp database plus the scope the hook proposes
/// into.
struct Fixture {
    _dir: TempDir,
    store: Store,
    scope: ScopeId,
}

fn fixture() -> Fixture {
    let dir = tempdir().expect("system temp dir");
    let store = Store::open(dir.path().join("mnemora.db")).expect("open the store");
    Fixture {
        _dir: dir,
        store,
        scope: ScopeId::from_identity("hook-fixture", "/work/hook-fixture"),
    }
}

/// Index one file with its top-level declarations (the rows `codegraph::persist`
/// writes) and return the `mq_files` row id.
fn index_file(fixture: &Fixture, path: &str, symbols: &[(&str, &str)]) -> i64 {
    let canonical = fixture.scope.to_string();
    fixture
        .store
        .write(|tx| {
            // The canonical scope row is the FK parent of every code-graph row.
            ensure_scope(tx, &fixture.scope)?;
            tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size)
                 VALUES (?1, ?2, 'hash-1', 'typescript', 42)",
                params![canonical, path],
            )?;
            let file_id = tx.last_insert_rowid();
            for (index, (name, qualified_name)) in symbols.iter().enumerate() {
                let line = index as i64 + 1;
                tx.execute(
                    "INSERT INTO mq_code_symbols
                         (scope_id, file_id, kind, name, qualified_name, body_hash,
                          start_line, end_line, start_col, end_col)
                     VALUES (?1, ?2, 'function', ?3, ?4, 'body-1', ?5, ?5, 0, 10)",
                    params![canonical, file_id, name, qualified_name, line],
                )?;
            }
            Ok(file_id)
        })
        .expect("index the fixture file")
}

/// Create one `mq_nodes` row (INTEGER scope row, migration 001).
fn node(fixture: &Fixture, node_type: &str, canonical_name: &str, attributes: &str) -> i64 {
    fixture
        .store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &fixture.scope)?;
            tx.execute(
                "INSERT INTO mq_nodes
                     (scope_id, node_type, canonical_name, normalized_name, attributes_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    scope_row,
                    node_type,
                    canonical_name,
                    canonical_name.to_lowercase(),
                    attributes
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("create the fixture node")
}

/// The `code_symbol` node `quipu_link` projects for a symbol end: the frozen
/// v1.1 identity is `canonical_name = qualified_name`, with the symbol identity
/// in `attributes_json` (daemon `/link`, `project_code_symbol`).
fn projected_symbol_node(fixture: &Fixture, file_id: i64, qualified_name: &str) -> i64 {
    let attributes = format!(
        "{{\"symbol_id\":1,\"file_id\":{file_id},\"kind\":\"function\",\"path\":\"src/a.ts\"}}"
    );
    node(fixture, "code_symbol", qualified_name, &attributes)
}

/// One knowledge node with one fact about it; returns `(fact_id, node_id)`.
fn fact_about(fixture: &Fixture, subject: &str) -> (i64, i64) {
    let node_id = node(fixture, "entity", subject, "{}");
    let fact_id = fixture
        .store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &fixture.scope)?;
            tx.execute(
                "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, fact_text, confidence)
                 VALUES (?1, ?2, 'implemented_as', ?3, 0.9)",
                params![scope_row, node_id, format!("{subject} is implemented")],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("create the fixture fact");
    (fact_id, node_id)
}

/// Author one bridge edge (the shape `quipu_link` writes).
fn bridge(fixture: &Fixture, source: i64, target: i64, relation: &str) -> i64 {
    fixture
        .store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &fixture.scope)?;
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type,
                      attributes_json, provenance, confidence, status)
                 VALUES (?1, ?2, ?3, ?4, '{}', 'curated', 1.0, 'active')",
                params![scope_row, source, target, relation],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("author the bridge edge")
}

/// The commit the single-commit tests read (a real git oid has 40 hex chars).
const FIRST_OID: &str = "0123456789abcdef0123456789abcdef01234567";

/// The commit that follows it in the two-commit (S1 coalescing) histories.
const SECOND_OID: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// A commit value the engine accepts as "the last commit" — no git binary
/// involved, so the enqueue tests stay pure store tests.
fn commit_at(oid: &str, paths: &[&str]) -> LastCommit {
    LastCommit {
        oid: oid.to_owned(),
        short_oid: oid[..7].to_owned(),
        root: PathBuf::from("/work/hook-fixture"),
        paths: paths.iter().map(|path| (*path).to_owned()).collect(),
    }
}

fn commit(paths: &[&str]) -> LastCommit {
    commit_at(FIRST_OID, paths)
}

/// One stored candidate row, read with the columns the queue caller sees.
#[derive(Debug)]
struct StoredCandidate {
    id: i64,
    kind: String,
    status: String,
    provenance: String,
    payload_json: String,
    proposed_a: Option<String>,
    reason: Option<String>,
}

fn candidates(fixture: &Fixture) -> Vec<StoredCandidate> {
    fixture
        .store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, kind, status, provenance, payload_json, proposed_a, reason
                   FROM mq_review_candidates ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(StoredCandidate {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    status: row.get(2)?,
                    provenance: row.get(3)?,
                    payload_json: row.get(4)?,
                    proposed_a: row.get(5)?,
                    reason: row.get(6)?,
                })
            })?;
            rows.collect()
        })
        .expect("read the review queue")
}

/// The versioned payload of one stored candidate, parsed for assertions.
fn payload(candidate: &StoredCandidate) -> ureq::serde_json::Value {
    ureq::serde_json::from_str(&candidate.payload_json).expect("payload is JSON")
}

/// `(fact_id, relation)` of one stored candidate's payload — the coalescing
/// identity a proposal records (S1).
fn triple(candidate: &StoredCandidate) -> (i64, String) {
    let payload = payload(candidate);
    (
        payload["fact_id"].as_i64().expect("fact id"),
        payload["relation"].as_str().expect("relation").to_owned(),
    )
}

/// Row count of one schema table (test-only trusted literals).
fn count(fixture: &Fixture, table: &'static str) -> i64 {
    fixture
        .store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
        })
        .expect("count rows")
}

/// `(lifecycle_state, derived_freshness)` of one fact.
fn fact_state(fixture: &Fixture, fact_id: i64) -> (String, String) {
    fixture
        .store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
                params![fact_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .expect("read the fact state")
}

// ---------------------------------------------------------------------------
// `gitmeta::last_commit` (S2: locale-independent, fail-closed)
// ---------------------------------------------------------------------------

/// One git command in `repo`, with the determinism knobs that keep the test
/// independent of the developer's git config. `None` means the git binary is
/// not available (the caller skips).
fn run_git(repo: &Path, date: Option<&str>, args: &[&str]) -> Option<Output> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Mnemora Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args);
    if let Some(date) = date {
        command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
    }
    command.output().ok()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = run_git(repo, None, args).expect("git binary required");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// `git init`; `None` when the git binary is unavailable (the caller skips).
fn init_repo(repo: &Path) -> Option<()> {
    run_git(repo, None, &["--version"])?;
    git(repo, &["init", "-q"]);
    Some(())
}

fn commit_all(repo: &Path, message: &str, date: &str) -> String {
    git(repo, &["add", "-A"]);
    let output = run_git(repo, Some(date), &["commit", "-q", "-m", message]).expect("git binary");
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(repo, &["rev-parse", "HEAD"])
}

/// S2: the last commit is read in one pass — full and short oid, the repository
/// top level, and exactly the paths that commit changed (sorted, deduplicated,
/// repo-relative), whatever the caller's rename/quotepath config says.
#[test]
fn last_commit_reads_the_changed_paths_of_head() {
    let repo = tempdir().expect("system temp dir");
    if init_repo(repo.path()).is_none() {
        eprintln!("SKIP last_commit_reads_the_changed_paths_of_head: git binary unavailable");
        return;
    }
    fs::create_dir_all(repo.path().join("src")).expect("create src");
    fs::write(repo.path().join("src/a.ts"), "export const a = 1;\n").expect("write a.ts");
    fs::write(repo.path().join("package.json"), "{}\n").expect("write package.json");
    let first = commit_all(repo.path(), "first", "2026-01-01T00:00:01+0000");

    // The last commit changed one of the two files of the first commit.
    fs::write(repo.path().join("src/a.ts"), "export const a = 2;\n").expect("edit a.ts");
    fs::write(repo.path().join("src/b.ts"), "export const b = 3;\n").expect("write b.ts");
    let second = commit_all(repo.path(), "second", "2026-01-01T00:00:02+0000");

    let head = last_commit(repo.path())
        .expect("read the last commit")
        .expect("a repository with commits has a HEAD");
    assert_eq!(head.oid, second, "the full commit id of HEAD");
    assert_ne!(head.oid, first, "HEAD moved past the first commit");
    assert_eq!(head.short_oid, git(repo.path(), &["rev-parse", "--short", "HEAD"]));
    assert_eq!(
        head.root,
        PathBuf::from(git(repo.path(), &["rev-parse", "--show-toplevel"])),
        "the repository top level the paths are relative to"
    );
    assert_eq!(
        head.paths,
        vec!["src/a.ts".to_owned(), "src/b.ts".to_owned()],
        "exactly the paths the last commit touched, sorted"
    );

    // A root below the top level resolves up to the same repository.
    let nested = repo.path().join("src");
    let from_nested = last_commit(&nested)
        .expect("read the last commit from a subdirectory")
        .expect("HEAD exists");
    assert_eq!(from_nested.oid, second, "{from_nested:?}");
}

/// S2: a repository without commits is an empty read, not a failure (
/// `gitmeta`'s established rule for the attribution pass).
#[test]
fn last_commit_reports_an_empty_repository_as_none() {
    let repo = tempdir().expect("system temp dir");
    if init_repo(repo.path()).is_none() {
        eprintln!("SKIP last_commit_reports_an_empty_repository_as_none: git binary unavailable");
        return;
    }
    assert_eq!(
        last_commit(repo.path()).expect("an empty repository is not a failure"),
        None
    );
}

/// S2: outside a repository the read fails closed — the caller must be able to
/// print why, so the error names the root it was given.
#[test]
fn last_commit_fails_closed_outside_a_repository() {
    let dir = tempdir().expect("system temp dir");
    if run_git(dir.path(), None, &["--version"]).is_none() {
        eprintln!("SKIP last_commit_fails_closed_outside_a_repository: git binary unavailable");
        return;
    }
    let error = last_commit(dir.path()).expect_err("not a repository");
    assert!(
        matches!(error, GitError::NotARepository { .. }),
        "typed refusal, got {error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("not a git repository"), "{message}");
    assert!(message.contains(&dir.path().display().to_string()), "{message}");
}

// ---------------------------------------------------------------------------
// `hook::enqueue_commit_candidates` (S2 enqueue semantics)
// ---------------------------------------------------------------------------

/// S2: one bridged fact reached from the changed path is one `fact_revalidation`
/// candidate whose versioned payload names the fact, the symbol, the bridge
/// relation and the surfaced commit — and the enqueue mutates nothing else.
#[test]
fn hook_commit_enqueues_one_candidate_for_a_bridged_fact() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (fact_id, subject_node) = fact_about(&fixture, "Alpha Subject");
    let edge_id = bridge(&fixture, subject_node, symbol_node, "implemented_as");
    let nodes_before = count(&fixture, "mq_nodes");
    let edges_before = count(&fixture, "mq_edges");
    let facts_before = count(&fixture, "mq_facts");
    let state_before = fact_state(&fixture, fact_id);

    let outcome = fixture
        .store
        .write(|tx| enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts"])))
        .expect("enqueue the candidates");

    assert_eq!(outcome.short_commit, "0123456");
    assert_eq!(outcome.changed_paths, 1);
    assert_eq!(outcome.facts, vec![fact_id], "the fact the bridge reaches");
    assert_eq!(outcome.enqueued.len(), 1);
    assert_eq!(outcome.already_proposed, 0);

    let rows = candidates(&fixture);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let candidate = &rows[0];
    assert_eq!(candidate.id, outcome.enqueued[0]);
    assert_eq!(candidate.kind, "fact_revalidation", "D27-PA7 kind, no new enum");
    assert_eq!(candidate.status, "pending");
    assert_eq!(candidate.provenance, "deterministic", "no LLM, no heuristic");
    assert_eq!(candidate.proposed_a.as_deref(), Some("alpha"));
    assert_eq!(
        candidate.reason.as_deref(),
        Some("hook_commit 0123456 implemented_as alpha"),
        "the reviewer sees which commit and edge proposed it"
    );
    let payload: ureq::serde_json::Value =
        ureq::serde_json::from_str(&candidate.payload_json).expect("payload is JSON");
    assert_eq!(
        payload,
        ureq::serde_json::json!({
            "payload_version": 1,
            "fact_id": fact_id,
            "symbol": "alpha",
            "relation": "implemented_as",
            "path": "src/a.ts",
            "commit": "0123456789abcdef0123456789abcdef01234567",
        }),
        "the versioned payload shape"
    );

    // The proposal is only a proposal (D24-H3, S9): no node, edge or fact is
    // written, and the fact keeps its freshness.
    assert_eq!(count(&fixture, "mq_nodes"), nodes_before);
    assert_eq!(count(&fixture, "mq_edges"), edges_before);
    assert_eq!(count(&fixture, "mq_facts"), facts_before);
    assert_eq!(fact_state(&fixture, fact_id), state_before);
    assert_eq!(
        fixture
            .store
            .with_connection(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM mq_edges WHERE id = ?1",
                    params![edge_id],
                    |row| row.get::<_, i64>(0),
                )
            })
            .expect("count the authored edge"),
        1,
        "the authored bridge edge survives untouched"
    );
}

/// S2: a symbol end may sit at either side of the bridge (the frozen vocabulary
/// is authored by `quipu_link`, whose canonical form is knowledge → symbol), so
/// a symbol that is the edge's *target* still surfaces its fact.
#[test]
fn hook_commit_follows_a_bridge_whose_symbol_end_is_the_target() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (fact_id, subject_node) = fact_about(&fixture, "Target End Subject");
    bridge(&fixture, subject_node, symbol_node, "observed_in");

    let outcome = fixture
        .store
        .write(|tx| enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts"])))
        .expect("enqueue the candidates");

    assert_eq!(outcome.facts, vec![fact_id]);
    let rows = candidates(&fixture);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let payload: ureq::serde_json::Value =
        ureq::serde_json::from_str(&rows[0].payload_json).expect("payload is JSON");
    assert_eq!(payload["relation"], "observed_in");
    assert_eq!(payload["fact_id"], fact_id);
}

/// S2 idempotency: running the hook twice for the same commit queues one
/// candidate, never two — the second run reports the proposal it already found.
#[test]
fn hook_commit_is_idempotent_for_the_same_commit() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (fact_id, subject_node) = fact_about(&fixture, "Alpha Subject");
    bridge(&fixture, subject_node, symbol_node, "implemented_as");

    let first = fixture
        .store
        .write(|tx| enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts"])))
        .expect("first enqueue");
    let second = fixture
        .store
        .write(|tx| enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts"])))
        .expect("second enqueue");

    assert_eq!(first.enqueued.len(), 1);
    assert_eq!(second.enqueued, Vec::<i64>::new(), "no duplicate row");
    assert_eq!(second.already_proposed, 1, "the replay is reported, not hidden");
    assert_eq!(second.facts, vec![fact_id], "the touched fact is still named");
    assert_eq!(candidates(&fixture).len(), 1, "one proposal for one commit");
}

/// S2 edge case: a commit that touches only unbridged symbols queues nothing and
/// is not an error (the caller prints "0 candidates").
#[test]
fn hook_commit_enqueues_nothing_for_an_unbridged_symbol() {
    let fixture = fixture();
    // Indexed, but no bridge edge touches it.
    index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    // A bridged fact exists, but on another path of the tree.
    let other_file = index_file(&fixture, "src/b.ts", &[("beta", "beta")]);
    let symbol_node = projected_symbol_node(&fixture, other_file, "beta");
    let (_, subject_node) = fact_about(&fixture, "Beta Subject");
    bridge(&fixture, subject_node, symbol_node, "implemented_as");

    let outcome = fixture
        .store
        .write(|tx| {
            enqueue_commit_candidates(
                tx,
                &fixture.scope,
                &commit(&["src/a.ts", "README.md"]),
            )
        })
        .expect("an unbridged commit is not an error");

    assert!(outcome.enqueued.is_empty(), "{outcome:?}");
    assert!(outcome.facts.is_empty(), "{outcome:?}");
    assert_eq!(outcome.already_proposed, 0);
    assert_eq!(outcome.changed_paths, 2, "both paths were inspected");
    assert!(candidates(&fixture).is_empty(), "nothing queued");
}

/// S2 scope discipline: a bridge authored in another scope never proposes into
/// this one — the hook reads its own scope's rows only.
#[test]
fn hook_commit_ignores_another_scopes_bridge() {
    let fixture = fixture();
    index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);

    // The same symbol path indexed in another scope, bridged to its own fact.
    let other = ScopeId::from_identity("other-fixture", "/work/other");
    let other_canonical = other.to_string();
    let other_file = fixture
        .store
        .write(|tx| {
            let other_row = ensure_scope(tx, &other)?;
            tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size)
                 VALUES (?1, 'src/a.ts', 'hash-other', 'typescript', 42)",
                params![other_canonical],
            )?;
            let file_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO mq_code_symbols
                     (scope_id, file_id, kind, name, qualified_name, body_hash,
                      start_line, end_line, start_col, end_col)
                 VALUES (?1, ?2, 'function', 'alpha', 'alpha', 'body-other', 1, 1, 0, 10)",
                params![other_canonical, file_id],
            )?;
            tx.execute(
                "INSERT INTO mq_nodes
                     (scope_id, node_type, canonical_name, normalized_name, attributes_json)
                 VALUES (?1, 'code_symbol', 'alpha', 'alpha', '{}')",
                params![other_row],
            )?;
            let symbol_node = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO mq_nodes
                     (scope_id, node_type, canonical_name, normalized_name, attributes_json)
                 VALUES (?1, 'entity', 'Other Subject', 'other-subject', '{}')",
                params![other_row],
            )?;
            let subject_node = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO mq_facts (scope_id, subject_node_id, predicate, confidence)
                 VALUES (?1, ?2, 'implemented_as', 0.9)",
                params![other_row, subject_node],
            )?;
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type,
                      attributes_json, provenance, confidence, status)
                 VALUES (?1, ?2, ?3, 'implemented_as', '{}', 'curated', 1.0, 'active')",
                params![other_row, subject_node, symbol_node],
            )?;
            Ok(file_id)
        })
        .expect("seed the other scope");

    assert!(other_file > 0);
    let outcome = fixture
        .store
        .write(|tx| enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts"])))
        .expect("enqueue for this scope");
    assert!(outcome.enqueued.is_empty(), "{outcome:?}");
    assert!(candidates(&fixture).is_empty(), "no cross-scope proposal");
}

/// S2 atomicity: the helper writes inside the caller's transaction, so a caller
/// that rolls back leaves no candidate behind.
#[test]
fn hook_commit_candidates_roll_back_with_the_callers_transaction() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (_, subject_node) = fact_about(&fixture, "Alpha Subject");
    bridge(&fixture, subject_node, symbol_node, "implemented_as");

    let rolled_back = fixture.store.write(|tx| {
        let outcome = enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts"]))?;
        assert_eq!(outcome.enqueued.len(), 1, "queued inside the transaction");
        Err::<(), _>(rusqlite::Error::InvalidQuery)
    });
    assert!(rolled_back.is_err(), "the caller's rollback is honored");
    assert!(
        candidates(&fixture).is_empty(),
        "an aborted hook run leaves no candidate"
    );
}

/// S2: the path filter is exact — a commit that touches `src/other.ts` never
/// reaches the symbols of `src/a.ts` (no prefix or suffix guessing).
#[test]
fn hook_commit_matches_paths_exactly() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (_, subject_node) = fact_about(&fixture, "Alpha Subject");
    bridge(&fixture, subject_node, symbol_node, "implemented_as");

    let outcome = fixture
        .store
        .write(|tx| enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/other.ts"])))
        .expect("a commit on another path enqueues nothing");
    assert!(outcome.enqueued.is_empty(), "{outcome:?}");

    // The same fact reached through two symbols is still two proposals and one
    // fact id: the summary names each affected fact once.
    let file_b = index_file(&fixture, "src/b.ts", &[("beta", "beta")]);
    let beta_node = projected_symbol_node(&fixture, file_b, "beta");
    fixture
        .store
        .write(|tx| {
            let scope_row = ensure_scope(tx, &fixture.scope)?;
            tx.execute(
                "INSERT INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type,
                      attributes_json, provenance, confidence, status)
                 VALUES (?1, ?2, ?3, 'justifies', '{}', 'curated', 1.0, 'active')",
                params![scope_row, subject_node, beta_node],
            )?;
            Ok(())
        })
        .expect("second bridge relation");

    let two = fixture
        .store
        .write(|tx| {
            enqueue_commit_candidates(tx, &fixture.scope, &commit(&["src/a.ts", "src/b.ts"]))
        })
        .expect("both paths in one commit");
    assert_eq!(two.enqueued.len(), 2, "one proposal per symbol/relation");
    assert_eq!(two.facts.len(), 1, "the summary names the fact once");
}

// ---------------------------------------------------------------------------
// S1 cross-commit coalescing: one open proposal per (fact, symbol, relation)
// ---------------------------------------------------------------------------

/// S1: a second commit touching the same bridged symbol does not queue a
/// duplicate — the *pending* proposal is updated in place (same id), its payload
/// stamps the newer commit and its `affected_commits` counter reads two. A
/// replay of the newest commit is still a replay: nothing is restamped.
#[test]
fn hook_commit_coalesces_a_pending_candidate_across_commits() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (fact_id, subject_node) = fact_about(&fixture, "Alpha Subject");
    bridge(&fixture, subject_node, symbol_node, "implemented_as");
    let enqueue = |oid: &str| {
        fixture
            .store
            .write(|tx| {
                enqueue_commit_candidates(tx, &fixture.scope, &commit_at(oid, &["src/a.ts"]))
            })
            .expect("enqueue the candidates")
    };

    let first = enqueue(FIRST_OID);
    assert_eq!(first.enqueued.len(), 1, "{first:?}");
    let second = enqueue(SECOND_OID);
    assert_eq!(
        second.enqueued,
        Vec::<i64>::new(),
        "the open proposal absorbs the touch instead of duplicating it: {second:?}"
    );
    assert_eq!(
        second.already_proposed, 0,
        "a new commit is a new touch, not a replay: {second:?}"
    );
    assert_eq!(second.facts, vec![fact_id], "the touched fact is still named");

    let rows = candidates(&fixture);
    assert_eq!(rows.len(), 1, "one open proposal for one triple: {rows:?}");
    assert_eq!(
        rows[0].id, first.enqueued[0],
        "the pending row was updated, no second row was created"
    );
    assert_eq!(rows[0].kind, "fact_revalidation");
    assert_eq!(rows[0].status, "pending", "a proposal stays unreviewed");
    assert_eq!(rows[0].proposed_a.as_deref(), Some("alpha"));
    assert_eq!(
        rows[0].reason.as_deref(),
        Some("hook_commit 89abcde implemented_as alpha"),
        "the reviewer sees the latest commit of the open proposal"
    );
    let stamps = payload(&rows[0]);
    assert_eq!(stamps["commit"], SECOND_OID, "the latest commit is stamped");
    assert_eq!(stamps["affected_commits"], 2, "two commits, one proposal");
    assert_eq!(stamps["fact_id"], fact_id);
    assert_eq!(stamps["symbol"], "alpha");
    assert_eq!(stamps["relation"], "implemented_as");
    assert_eq!(stamps["path"], "src/a.ts");
    assert_eq!(stamps["payload_version"], 1);

    // Replaying the commit the proposal already stamps changes nothing: the
    // counter does not move and no row appears (the C2 idempotency pin, in the
    // coalesced state).
    let replay = enqueue(SECOND_OID);
    assert_eq!(replay.enqueued, Vec::<i64>::new(), "{replay:?}");
    assert_eq!(replay.already_proposed, 1, "the replay is reported, not hidden");
    let rows = candidates(&fixture);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(payload(&rows[0])["affected_commits"], 2);
}

/// S1 boundary: coalescing is only ever a *pending* proposal's fate. Once the
/// reviewer decided candidate A, the next commit on the same triple queues a
/// fresh pending candidate instead of rewriting the verdict.
#[test]
fn hook_commit_never_coalesces_a_decided_candidate() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (fact_id, subject_node) = fact_about(&fixture, "Alpha Subject");
    bridge(&fixture, subject_node, symbol_node, "implemented_as");
    let enqueue = |oid: &str| {
        fixture
            .store
            .write(|tx| {
                enqueue_commit_candidates(tx, &fixture.scope, &commit_at(oid, &["src/a.ts"]))
            })
            .expect("enqueue the candidates")
    };

    let first = enqueue(FIRST_OID);
    assert_eq!(first.enqueued.len(), 1, "{first:?}");
    let decided = fixture
        .store
        .write(|tx| decide_candidate(tx, first.enqueued[0], Decision::Approve, "reviewer"))
        .expect("decide the first proposal");
    assert_eq!(decided.status, "approved");

    let second = enqueue(SECOND_OID);
    assert_eq!(
        second.enqueued.len(),
        1,
        "a commit after the review queues a fresh proposal: {second:?}"
    );
    assert_ne!(second.enqueued[0], first.enqueued[0], "a new row, not the decided one");
    assert_eq!(second.already_proposed, 0);

    let rows = candidates(&fixture);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].id, first.enqueued[0]);
    assert_eq!(rows[0].status, "approved", "the verdict is untouched");
    assert_eq!(
        payload(&rows[0])["commit"], FIRST_OID,
        "the approved proposal keeps the commit the reviewer saw"
    );
    assert_eq!(rows[1].id, second.enqueued[0]);
    assert_eq!(rows[1].status, "pending");
    assert_eq!(
        payload(&rows[1])["commit"], SECOND_OID,
        "the fresh proposal names its own commit"
    );
    assert!(
        payload(&rows[1]).get("affected_commits").is_none(),
        "a fresh proposal is a first touch, not a coalesced one: {}",
        rows[1].payload_json
    );
    assert_eq!(payload(&rows[1])["fact_id"], fact_id);
}

/// S1 identity: coalescing keys on the whole `(fact_id, symbol, relation)`
/// triple, so one symbol bridged to two facts (and two relations) keeps two
/// proposals, each coalesced on its own.
#[test]
fn hook_commit_keeps_distinct_triples_as_separate_candidates() {
    let fixture = fixture();
    let file_id = index_file(&fixture, "src/a.ts", &[("alpha", "alpha")]);
    let symbol_node = projected_symbol_node(&fixture, file_id, "alpha");
    let (implemented_fact, implemented_subject) = fact_about(&fixture, "Alpha Subject");
    bridge(&fixture, implemented_subject, symbol_node, "implemented_as");
    let (justifies_fact, justifies_subject) = fact_about(&fixture, "Alpha Rationale");
    bridge(&fixture, justifies_subject, symbol_node, "justifies");
    let enqueue = |oid: &str| {
        fixture
            .store
            .write(|tx| {
                enqueue_commit_candidates(tx, &fixture.scope, &commit_at(oid, &["src/a.ts"]))
            })
            .expect("enqueue the candidates")
    };

    let first = enqueue(FIRST_OID);
    assert_eq!(first.enqueued.len(), 2, "one proposal per triple: {first:?}");
    let second = enqueue(SECOND_OID);
    assert_eq!(second.enqueued, Vec::<i64>::new(), "{second:?}");
    assert_eq!(second.already_proposed, 0, "{second:?}");

    let rows = candidates(&fixture);
    assert_eq!(rows.len(), 2, "two triples, two proposals: {rows:?}");
    let mut identities = rows.iter().map(triple).collect::<Vec<_>>();
    identities.sort();
    assert_eq!(
        identities,
        vec![
            (implemented_fact, "implemented_as".to_owned()),
            (justifies_fact, "justifies".to_owned()),
        ],
        "the triples never merge across facts or relations"
    );
    for row in &rows {
        assert_eq!(row.status, "pending");
        let stamps = payload(row);
        assert_eq!(stamps["commit"], SECOND_OID, "{stamps}");
        assert_eq!(stamps["affected_commits"], 2, "{stamps}");
    }
}
