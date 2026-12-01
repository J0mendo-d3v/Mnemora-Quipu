//! Integration tests for the T2 canonical scope resolver + Engram bindings
//! (task T2 [S1,S4], F1b). Contracts: docs/plan.md §2 (D10 canonical resolver
//! config → git → fail-closed, worktrees share identity; D15 binding table
//! fail-closed) and §4 (`mq_scope_bindings`); task registry
//! `odd/tasks/plan-v1.md` T2; Engram RE doc §8 (canonical project resolution).
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::params;
use tempfile::{tempdir, TempDir};

use engine::scope::{resolve, ConfigBindings, ScopeError, ScopeId};
use engine::store::scope_bindings::{ensure_scope, find_binding};
use engine::store::Store;

/// Fresh temp scratch dir (system temp dir, outside the worktree).
fn scratch() -> TempDir {
    tempdir().expect("system temp dir")
}

/// `.git` marker directory: the resolver's git anchor needs no git binary, so
/// non-git tests stay independent of the installed toolchain.
fn fake_git_marker(repo_root: &Path) {
    fs::create_dir_all(repo_root.join(".git")).expect("create .git marker dir");
}

/// Real git binary availability — only the worktree identity test needs it.
fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        cwd.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).expect("canonicalize scratch path")
}

/// 8 lowercase hex digits (the `sha256-8hex` digest half of a ScopeId).
fn assert_eight_hex_digits(digest: &str) {
    assert_eq!(digest.len(), 8, "digest '{digest}' must be 8 hex digits");
    assert!(
        digest.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "digest '{digest}' must be lowercase hex"
    );
}

// ---------------------------------------------------------------------------
// Resolver chain (D10)
// ---------------------------------------------------------------------------

/// Rule 1/2 vs 3 (D10): an explicit override wins over everything; a config
/// binding wins over a git binding; without config the same directory resolves
/// through git to a different scope. Also proves the digest is really the
/// sha256 prefix (known vector) and that the config parser is the documented
/// minimal `[projects.<name>] path = "..."` subset.
#[test]
fn explicit_beats_config_and_config_beats_git() {
    let scratch = scratch();
    let repo = scratch.path().join("acme-api");
    fs::create_dir_all(&repo).expect("create repo dir");
    fake_git_marker(&repo); // git binding present

    // Known vector: sha256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
    assert_eq!(
        ScopeId::from_identity("probe", "abc").digest(),
        "ba7816bf",
        "the digest half must be the first 8 hex digits of sha256(identity)"
    );

    // Rule 2: config binding, with a project name that differs from the dir
    // name so the "config won" assertion cannot be satisfied by accident.
    let config = ConfigBindings::from_toml(&format!(
        "[projects.acme-platform]\npath = \"{}\"\n",
        repo.display()
    ));
    let from_config = resolve(&repo, &config, None).expect("config binding resolves");
    assert_eq!(from_config.project(), "acme-platform");
    assert_eq!(
        from_config,
        ScopeId::from_identity_path("acme-platform", &canonical(&repo)),
        "config identity is the bound directory"
    );

    // Rule 3: the git binding for the same directory is a different identity
    // (`.git` common dir), so the config scope provably overrode it.
    let from_git = resolve(&repo, &ConfigBindings::empty(), None).expect("git binding resolves");
    assert_eq!(from_git.project(), "acme-api");
    assert_ne!(from_config, from_git, "config binding must win over git");

    // Rule 1: explicit override short-circuits config and git.
    let explicit = ScopeId::from_identity("manual-scope", "/declared/identity");
    let overridden =
        resolve(&repo, &config, Some(&explicit)).expect("explicit override resolves");
    assert_eq!(overridden, explicit);
}

/// Rule 3 (D10, Engram RE §8): a git repo and its linked worktree share one
/// identity — the worktree's `.git` file points into the main repo's common
/// dir, which is hashed after stripping the `/worktrees/<name>` suffix, so the
/// main repo, the worktree and any nested directory agree.
///
/// Requires the `git` binary; when it is absent the test reports the skip
/// instead of failing (documented environment note).
#[test]
fn git_repo_and_linked_worktree_share_scope_identity() {
    if !git_available() {
        eprintln!(
            "SKIP git_repo_and_linked_worktree_share_scope_identity: no `git` binary in PATH — \
             the worktree identity rule stays unexercised in this environment"
        );
        return;
    }

    let scratch = scratch();
    let main_repo = scratch.path().join("shared-repo");
    fs::create_dir_all(&main_repo).expect("create main repo dir");
    run_git(&main_repo, &["init", "-q", "-b", "main"]);
    run_git(
        &main_repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    );
    let worktree = scratch.path().join("linked-worktree");
    run_git(
        &main_repo,
        &["worktree", "add", "-q", worktree.to_str().expect("utf-8 scratch path")],
    );

    assert!(
        worktree.join(".git").is_file(),
        "a linked worktree carries a .git file, not a directory"
    );

    let empty = ConfigBindings::empty();
    let main_scope = resolve(&main_repo, &empty, None).expect("resolve main repo");
    let worktree_scope = resolve(&worktree, &empty, None).expect("resolve linked worktree");
    assert_eq!(
        main_scope, worktree_scope,
        "linked worktrees share the common-dir identity (D10)"
    );
    assert_eq!(
        main_scope.project(),
        "shared-repo",
        "scope name comes from the main repo dir, not the worktree dir"
    );
    assert_eight_hex_digits(main_scope.digest());

    let nested = main_repo.join("crates").join("deep");
    fs::create_dir_all(&nested).expect("create nested dir");
    assert_eq!(
        resolve(&nested, &empty, None).expect("resolve nested dir"),
        main_scope,
        "a nested directory resolves through the same ancestor anchor"
    );
}

/// Rule 4/5 (D10 fail-closed): a directory that is not itself inside a repo but
/// holds exactly one candidate repo promotes to that repo; with two candidates
/// the resolver fails closed and names both in the error.
#[test]
fn ambiguity_fails_closed_and_single_child_promotes() {
    let scratch = scratch();
    let empty = ConfigBindings::empty();

    let workspace = scratch.path().join("workspace");
    let alpha = workspace.join("alpha");
    let beta = workspace.join("beta");
    fake_git_marker(&alpha);
    fake_git_marker(&beta);

    let err = resolve(&workspace, &empty, None).expect_err("two candidate repos must fail closed");
    let ScopeError::Ambiguous { parent, candidates } = &err;
    let mut got = candidates.clone();
    got.sort();
    assert_eq!(
        got,
        vec![canonical(&alpha), canonical(&beta)],
        "both candidates, sorted and canonicalized"
    );
    assert_eq!(canonical(parent), canonical(&workspace));
    let message = err.to_string();
    assert!(
        message.contains(&canonical(&alpha).display().to_string())
            && message.contains(&canonical(&beta).display().to_string()),
        "the error message lists every candidate: {message}"
    );

    // Rule 4: exactly one candidate repo under the parent → promote to it.
    let single = scratch.path().join("single-child");
    let only_repo = single.join("only-repo");
    fake_git_marker(&only_repo);
    let promoted = resolve(&single, &empty, None).expect("single child promotes");
    assert_eq!(promoted.project(), "only-repo");
    assert_eq!(
        promoted,
        resolve(&only_repo, &empty, None).expect("direct resolve of the promoted repo")
    );
}

/// Rule 6 (D10): no git anchor and no config binding falls back to a
/// deterministic auto scope built from the normalized directory name.
#[test]
fn auto_scope_fallback_is_deterministic() {
    let scratch = scratch();
    let project = scratch.path().join("My Project_Name");
    fs::create_dir_all(&project).expect("create project dir");
    let empty = ConfigBindings::empty();

    let first = resolve(&project, &empty, None).expect("auto scope");
    let second = resolve(&project, &empty, None).expect("auto scope, second call");
    assert_eq!(first, second, "auto scope is deterministic");
    assert_eq!(
        first.project(),
        "my-project-name",
        "name is lowercased with dashes collapsed"
    );
    assert_eq!(
        first,
        ScopeId::from_identity_path("my-project-name", &canonical(&project))
    );
    assert_eight_hex_digits(first.digest());
}

/// Rule 3/6 (D10): the digest depends only on the canonical identity, so the
/// traversal order (root vs. deep subdirectory) never changes it.
#[test]
fn digest_is_stable_across_traversal_order() {
    let scratch = scratch();
    let repo = scratch.path().join("stable-repo");
    fake_git_marker(&repo);
    let deep = repo.join("src").join("nested").join("deeper");
    fs::create_dir_all(&deep).expect("create deep dir");
    let empty = ConfigBindings::empty();

    let from_root = resolve(&repo, &empty, None).expect("resolve from root");
    let from_deep = resolve(&deep, &empty, None).expect("resolve from deep dir");
    assert_eq!(from_root, from_deep);
    assert_eq!(
        from_root,
        ScopeId::from_identity_path("stable-repo", &canonical(&repo.join(".git"))),
        "identity hashes the canonical git common dir"
    );

    // Rebuilding the id from the canonical identity text is idempotent: same
    // bytes in, same digest out (no ordering/cwd leakage).
    let rebuilt = ScopeId::from_identity(
        "stable-repo",
        &canonical(&repo.join(".git")).display().to_string(),
    );
    assert_eq!(rebuilt.digest(), from_root.digest());
    assert_eight_hex_digits(from_root.digest());
}

// ---------------------------------------------------------------------------
// Migration 002 + bindings (D15)
// ---------------------------------------------------------------------------

/// Upgrade rule (T2): migration 002 applies on a database that already holds
/// 001 + data, the 001 rows stay intact and the new binding table appears.
/// (The additive migrations 003, 004 and 005 also land on this open, so
/// "latest" is now 5 — the 002-specific assertions are unchanged.)
#[test]
fn migration_002_upgrades_an_existing_001_database() {
    let scratch = scratch();
    let path = scratch.path().join("mnemora.db");

    // Pre-existing v1 database: 001 applied by hand plus one live scope row.
    let conn = rusqlite::Connection::open(&path).expect("open raw db");
    conn.execute_batch(include_str!("../src/store/migrations/001_initial_tables.sql"))
        .expect("apply 001 by hand");
    conn.execute(
        "INSERT INTO mq_schema_migrations (version, name) VALUES (1, '001_initial_tables')",
        [],
    )
    .expect("record 001");
    conn.execute(
        "INSERT INTO mq_scopes (owner_user_id, visibility_policy, sync_policy)
         VALUES ('user-a', 'private', 'local')",
        [],
    )
    .expect("seed pre-existing scope row");
    drop(conn);

    let store = Store::open(&path).expect("open upgrades the database");
    assert_eq!(
        store.schema_version().expect("schema version"),
        5,
        "002 plus the later additive migrations apply to a 001 database"
    );
    let (migrations, scopes, bindings_table, scope_columns) = store
        .with_connection(|conn| {
            let migrations: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))?;
            let scopes: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get(0))?;
            let bindings_table: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'mq_scope_bindings'",
                [],
                |r| r.get(0),
            )?;
            let scope_columns: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('mq_scopes') WHERE name = 'scope_id'",
                [],
                |r| r.get(0),
            )?;
            Ok((migrations, scopes, bindings_table, scope_columns))
        })
        .expect("inspect upgraded schema");
    assert_eq!(migrations, 5, "001 through 005 are each recorded once");
    assert_eq!(scopes, 1, "pre-existing 001 data survives the upgrade");
    assert_eq!(bindings_table, 1, "migration 002 created mq_scope_bindings");
    assert_eq!(scope_columns, 1, "migration 002 added mq_scopes.scope_id");
    store.close().expect("close");
}

/// `ensure_scope` (T2/D5): the canonical ScopeId maps to exactly one
/// `mq_scopes` row — repeated calls reuse it — with the v0 owner/visibility/
/// sync defaults.
#[test]
fn ensure_scope_is_idempotent() {
    let scratch = scratch();
    let store = Store::open(scratch.path().join("mnemora.db")).expect("open");
    let scope = ScopeId::from_identity("acme", "/work/acme");

    let (first, second) = store
        .write(|tx| Ok((ensure_scope(tx, &scope)?, ensure_scope(tx, &scope)?)))
        .expect("ensure scope twice");
    assert_eq!(first, second, "the same ScopeId maps to the same row id");

    let (rows, scope_id, owner, visibility, sync) = store
        .with_connection(|conn| {
            let rows: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_scopes", [], |r| r.get(0))?;
            conn.query_row(
                "SELECT scope_id, owner_user_id, visibility_policy, sync_policy
                 FROM mq_scopes WHERE id = ?1",
                params![first],
                |r| {
                    Ok((
                        rows,
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
        })
        .expect("read scope row");
    assert_eq!(rows, 1, "idempotent ensure_scope keeps a single row");
    assert_eq!(scope_id, "acme@".to_owned() + scope.digest());
    assert_eq!(owner, "local-user");
    assert_eq!(visibility, "scope-local");
    assert_eq!(sync, "none");
    store.close().expect("close");
}

/// Engram binding rule (T2/D15): `find_binding` returns only the active
/// binding; superseding a binding (old row → 'superseded', new row inserted)
/// makes the lookup return the newest scope while the history row survives.
#[test]
fn binding_supersede_returns_newest_active() {
    let scratch = scratch();
    let store = Store::open(scratch.path().join("mnemora.db")).expect("open");
    let old_identity = scratch.path().join("old-location");
    let new_identity = scratch.path().join("new-location");
    let old_scope = ScopeId::from_identity_path("acme", &old_identity);
    let new_scope = ScopeId::from_identity_path("acme", &new_identity);
    let external_project = "engram-project-acme";

    store
        .write(|tx| {
            ensure_scope(tx, &old_scope)?;
            ensure_scope(tx, &new_scope)?;
            tx.execute(
                "INSERT INTO mq_scope_bindings (scope_id, scope_kind, external_project, binding_state)
                 VALUES (?1, 'engram', ?2, 'active')",
                params![old_scope.to_string(), external_project],
            )?;
            Ok(())
        })
        .expect("register first binding");

    let bound = store
        .with_connection(|conn| find_binding(conn, "engram", external_project))
        .expect("find first binding");
    assert_eq!(bound.as_deref(), Some(old_scope.to_string().as_str()));

    // Bound external project moves to the new scope: supersede + insert.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_scope_bindings SET binding_state = 'superseded'
                 WHERE scope_kind = 'engram' AND external_project = ?1 AND scope_id = ?2",
                params![external_project, old_scope.to_string()],
            )?;
            tx.execute(
                "INSERT INTO mq_scope_bindings (scope_id, scope_kind, external_project, binding_state)
                 VALUES (?1, 'engram', ?2, 'active')",
                params![new_scope.to_string(), external_project],
            )?;
            Ok(())
        })
        .expect("supersede binding");

    let bound = store
        .with_connection(|conn| find_binding(conn, "engram", external_project))
        .expect("find active binding");
    assert_eq!(
        bound.as_deref(),
        Some(new_scope.to_string().as_str()),
        "lookup returns the newest active binding"
    );
    let states = store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT binding_state FROM mq_scope_bindings
                 WHERE scope_kind = 'engram' AND external_project = ?1 ORDER BY id",
            )?;
            let rows = stmt
                .query_map(params![external_project], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read binding history");
    assert_eq!(states, vec!["superseded".to_owned(), "active".to_owned()]);

    // D15 fail-closed constraints: unknown kind/state and a duplicate
    // (kind, external_project, scope_id) triple are rejected.
    for (case, kind, state) in [
        ("unknown-kind", "engram-v2", "active"),
        ("unknown-state", "engram", "pending"),
    ] {
        let rejected = store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_scope_bindings (scope_id, scope_kind, external_project, binding_state)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![old_scope.to_string(), kind, "other-project", state],
                )?;
                Ok(())
            })
            .expect_err(format!("{case} binding must be rejected").as_str());
        assert!(
            rejected.to_string().contains("CHECK constraint failed"),
            "{case}: {rejected}"
        );
    }
    let duplicate = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_scope_bindings (scope_id, scope_kind, external_project, binding_state)
                 VALUES (?1, 'engram', ?2, 'active')",
                params![old_scope.to_string(), external_project],
            )?;
            Ok(())
        })
        .expect_err("duplicate (kind, external_project, scope_id) must be rejected");
    assert!(
        duplicate.to_string().contains("UNIQUE constraint failed"),
        "{duplicate}"
    );
    store.close().expect("close");
}
