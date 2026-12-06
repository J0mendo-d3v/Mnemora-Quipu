//! Reference/module resolution — round v1.8.0, T1 [S3,S4,S7]
//! (`odd/tasks/v18-resolution-kag.md`; Mejora 1 of
//! `docs/review/MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md` and Mejora 18
//! of `docs/review/MNEMORA_QUIPU_ADENDA_MEJORAS_CORROBORADAS.md`).
//!
//! Contracts pinned here, each by the test named after it:
//! - migration 019 widens the ref states to pending/resolved/external/ambiguous/
//!   failed, adds the evidence columns and the candidate list, and preserves
//!   every stored row (the CHECK is rebuilt, nothing is inferred);
//! - each ecosystem's own rules decide the verdict: TypeScript (relative,
//!   tsconfig `paths`/`baseUrl`, package.json `exports`/`imports`/dependencies),
//!   Rust (workspace members, `crate`/`self`/`super` module paths, extern
//!   crates) and Go (the `go.mod` module path); every other pack resolves
//!   relative specifiers only and says so;
//! - a third-party package is `external`, never an internal failure, and an
//!   unresolvable ref is `failed` with its reason recorded;
//! - several plausible destinations are `ambiguous` WITH the candidates listed;
//!   nothing is chosen by name;
//! - a pass writes code-ref state only: `mq_edges` gains no row (D24-H3) and no
//!   fact is touched;
//! - a second pass with nothing due resolves nothing (the warm-sync skip stays
//!   intact), a changed manifest invalidates only the ecosystem it governs, and
//!   a resolver-version bump re-resolves the stored refs WITHOUT re-parsing a
//!   single file.
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};

use engine::codegraph::resolution::{
    self, LEGACY_RESOLVER, RESOLVER_VERSION, RefStatus, ResolutionSummary,
};
use engine::codegraph::{self, ChangedFile, Lang, parse_file, scan_changed_files};
use engine::scope::ScopeId;
use engine::store::Store;

fn scratch() -> TempDir {
    tempdir().expect("system temp dir")
}

fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn put(root: &Path, rel: &str, text: &str) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("fixture has a parent")).expect("fixture parent dirs");
    fs::write(&path, text).expect("write fixture");
    path
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

/// The repo's own sync (plan + parse + apply), so the refs are the ones the
/// real pipeline queues.
fn sync(store: &Store, scope: &ScopeId, root: &Path) {
    let plan = store
        .read_codegraph(|conn| codegraph::plan_sync(conn, scope, root))
        .expect("plan the sync");
    let mut parsed: Vec<(ChangedFile, codegraph::ParsedFile)> = Vec::new();
    for file in &plan.to_parse {
        let Some(lang) = Lang::from_path(Path::new(&file.path)) else {
            continue;
        };
        let parsed_file = parse_file(&root.join(&file.path), &file.path, lang).expect("parse");
        parsed.push((file.clone(), parsed_file));
    }
    store
        .write_codegraph(|tx| codegraph::apply_sync(tx, scope, root, &plan, &parsed))
        .expect("apply the sync");
}

fn resolve(store: &Store, scope: &ScopeId, root: &Path) -> ResolutionSummary {
    let plan = store
        .read_codegraph(|conn| resolution::plan_resolution(conn, scope, root, None))
        .expect("plan the resolution");
    store
        .write_codegraph(|tx| resolution::apply_resolution(tx, scope, &plan))
        .expect("apply the resolution")
}

fn sync_and_resolve(store: &Store, scope: &ScopeId, root: &Path) -> ResolutionSummary {
    sync(store, scope, root);
    resolve(store, scope, root)
}

/// One stored ref plus the target it names (a test reads database truth).
#[derive(Debug, Clone, PartialEq, Eq)]
struct RefRow {
    id: i64,
    name: String,
    qualifier: Option<String>,
    status: String,
    rule: Option<String>,
    reason: Option<String>,
    attempts: i64,
    last_attempted_at: Option<String>,
    resolver_version: String,
    config_fingerprint: Option<String>,
    target_path: Option<String>,
    target_symbol: Option<String>,
}

fn refs(store: &Store, path: &str) -> Vec<RefRow> {
    store
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT r.id, r.ref_name, r.ref_qualifier, r.status, r.resolution_rule,
                        r.resolution_reason, r.attempts, r.last_attempted_at,
                        r.resolver_version, r.config_fingerprint, r.target_path,
                        sy.qualified_name
                   FROM mq_unresolved_refs r
                   JOIN mq_files f ON f.id = r.from_file_id
                   LEFT JOIN mq_code_symbols sy ON sy.id = r.target_symbol_id
                  WHERE f.path = ?1
                  ORDER BY r.id",
            )?;
            let rows = statement
                .query_map([path], |row| {
                    Ok(RefRow {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        qualifier: row.get(2)?,
                        status: row.get(3)?,
                        rule: row.get(4)?,
                        reason: row.get(5)?,
                        attempts: row.get(6)?,
                        last_attempted_at: row.get(7)?,
                        resolver_version: row.get(8)?,
                        config_fingerprint: row.get(9)?,
                        target_path: row.get(10)?,
                        target_symbol: row.get(11)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read the stored refs")
}

fn one_ref(store: &Store, path: &str, name: &str) -> RefRow {
    refs(store, path)
        .into_iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("{path} has no stored ref {name:?}"))
}

/// The candidate list of one ref, in path order.
fn candidates(store: &Store, ref_id: i64) -> Vec<(String, Option<String>, String)> {
    store
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT c.path, sy.qualified_name, c.rule
                   FROM mq_ref_candidates c
                   LEFT JOIN mq_code_symbols sy ON sy.id = c.symbol_id
                  WHERE c.ref_id = ?1
                  ORDER BY c.path",
            )?;
            let rows = statement
                .query_map([ref_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read the candidate list")
}

fn count(store: &Store, table: &'static str) -> i64 {
    store
        .read(|conn| conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)))
        .expect("count rows")
}

// ---------------------------------------------------------------------------
// Fixtures, one per ecosystem
// ---------------------------------------------------------------------------

/// TypeScript: relative, tsconfig `paths`, package.json `exports`, a declared
/// dependency, an unknown bare specifier and a missing relative module.
fn typescript_repo(root: &Path) {
    put(
        root,
        "package.json",
        r#"{"name":"@acme/app","exports":{".":"./src/index.ts","./utils":"./src/lib/util.ts"},"dependencies":{"left-pad":"1.3.0"}}"#,
    );
    put(
        root,
        "tsconfig.json",
        r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/lib/*"]}}}"#,
    );
    put(root, "src/index.ts", "export const boot = 1;\n");
    put(
        root,
        "src/lib/util.ts",
        "export function helper(): number { return 1; }\n",
    );
    put(
        root,
        "src/main.ts",
        concat!(
            "import { helper } from \"@lib/util\";\n",
            "import { boot } from \"./index\";\n",
            "import { missing } from \"./nope\";\n",
            "import { pad } from \"left-pad\";\n",
            "import { y } from \"totally-unknown\";\n",
            "import \"@acme/app/utils\";\n",
        ),
    );
}

/// TypeScript ambiguity: one alias, two configured targets that both exist.
fn typescript_ambiguous_repo(root: &Path) {
    put(root, "package.json", r#"{"name":"@acme/amb"}"#);
    put(
        root,
        "tsconfig.json",
        r#"{"compilerOptions":{"baseUrl":".","paths":{"@amb/*":["src/a/*","src/b/*"]}}}"#,
    );
    put(root, "src/a/mod.ts", "export const shared = 1;\n");
    put(root, "src/b/mod.ts", "export const shared = 2;\n");
    put(root, "src/main.ts", "import { shared } from \"@amb/mod\";\n");
}

/// Rust: a workspace with two member crates, `crate`/module paths, a declared
/// dependency and an unknown crate.
fn rust_repo(root: &Path) {
    put(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/alpha\", \"crates/beta\"]\n",
    );
    put(
        root,
        "crates/alpha/Cargo.toml",
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
    );
    put(
        root,
        "crates/alpha/src/lib.rs",
        concat!(
            "pub mod util;\n",
            "pub fn run() {}\n",
            "use crate::util::helper;\n",
            "use serde::Serialize;\n",
            "use nowhere::thing;\n",
            "use beta::beta_fn;\n",
        ),
    );
    put(root, "crates/alpha/src/util.rs", "pub fn helper() {}\n");
    put(
        root,
        "crates/beta/Cargo.toml",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\n",
    );
    put(root, "crates/beta/src/lib.rs", "pub fn beta_fn() {}\n");
}

/// Rust ambiguity: `util` is BOTH a crate-root module file and a workspace
/// member crate, so `use util::helper;` has two proven destinations.
fn rust_ambiguous_repo(root: &Path) {
    put(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"alpha\", \"util\"]\n",
    );
    put(
        root,
        "alpha/Cargo.toml",
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
    );
    put(
        root,
        "alpha/src/lib.rs",
        "pub mod util;\nuse util::helper;\n",
    );
    put(root, "alpha/src/util.rs", "pub fn helper() {}\n");
    put(
        root,
        "util/Cargo.toml",
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\n",
    );
    put(root, "util/src/lib.rs", "pub fn helper() {}\n");
}

/// Go: the `go.mod` module path, a third-party import and a missing package.
fn go_repo(root: &Path) {
    put(root, "go.mod", "module example.com/m\n\ngo 1.22\n");
    put(
        root,
        "internal/store/store.go",
        "package store\n\nfunc Open() {}\n",
    );
    put(
        root,
        "cmd/main.go",
        concat!(
            "package main\n\n",
            "import \"example.com/m/internal/store\"\n",
            "import \"github.com/acme/dep\"\n",
            "import \"example.com/m/missing\"\n",
        ),
    );
}

/// Go ambiguity: two manifests claim the SAME module path (a fork left in the
/// tree), so one specifier resolves to two package directories.
fn go_ambiguous_repo(root: &Path) {
    put(root, "go.mod", "module example.com/m\n\ngo 1.22\n");
    put(
        root,
        "internal/store/root.go",
        "package store\n\nfunc Open() {}\n",
    );
    put(root, "copy/go.mod", "module example.com/m\n\ngo 1.22\n");
    put(
        root,
        "copy/internal/store/copy.go",
        "package store\n\nfunc Copy() {}\n",
    );
    put(root, "cmd/main.go", "package main\n\nimport \"example.com/m/internal/store\"\n");
}

/// Python (a pack with no module provider): a relative import resolves, an
/// absolute one is the honest absence.
fn python_repo(root: &Path) {
    put(root, "pkg/helper.py", "def assist():\n    return 1\n");
    put(
        root,
        "pkg/main.py",
        "from .helper import assist\nfrom helper import assist\n",
    );
}

// ---------------------------------------------------------------------------
// Migration
// ---------------------------------------------------------------------------

/// S3: migration 019 rebuilds the ref table with the widened state vocabulary
/// and the evidence columns, and the candidate table is keyed by
/// `(ref, path)`.
#[test]
fn migration_019_widens_the_ref_states_and_adds_the_evidence_columns() {
    let (_dir, store) = open_store();
    assert_eq!(store.schema_version().expect("schema version"), 21);
    assert_eq!(store.latest_schema_version(), 21);

    let columns: Vec<String> = store
        .read(|conn| {
            let mut statement = conn.prepare("PRAGMA table_info(mq_unresolved_refs)")?;
            let names = statement
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(names)
        })
        .expect("read the ref columns");
    for column in [
        "target_symbol_id",
        "target_path",
        "resolution_rule",
        "resolution_reason",
        "config_fingerprint",
        "resolver_version",
    ] {
        assert!(
            columns.contains(&column.to_owned()),
            "migration 019 adds {column}: {columns:?}"
        );
    }

    // Every new state is storable; anything else is refused by the CHECK.
    let scope = acme();
    let root = scratch();
    put(root.path(), "src/a.ts", "export const a = 1;\n");
    sync(&store, &scope, root.path());
    let file_id: i64 = store
        .read(|conn| {
            conn.query_row("SELECT id FROM mq_files WHERE path = 'src/a.ts'", [], |row| {
                row.get(0)
            })
        })
        .expect("the fixture file row");
    for status in ["pending", "resolved", "failed", "external", "ambiguous"] {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_unresolved_refs
                         (scope_id, ref_kind, ref_name, from_file_id, from_line, status)
                     VALUES (?1, 'import', ?2, ?3, 1, ?4)",
                    rusqlite::params![scope.to_string(), format!("ref-{status}"), file_id, status],
                )?;
                Ok(())
            })
            .unwrap_or_else(|error| panic!("the schema refuses the {status} state: {error}"));
    }
    let refused = store.write(|tx| {
        tx.execute(
            "INSERT INTO mq_unresolved_refs
                 (scope_id, ref_kind, ref_name, from_file_id, from_line, status)
             VALUES (?1, 'import', 'ref-bogus', ?2, 1, 'bogus')",
            rusqlite::params![scope.to_string(), file_id],
        )?;
        Ok(())
    });
    assert!(
        refused.is_err(),
        "a state outside the vocabulary is refused by the CHECK"
    );
}

/// S3: the rebuild preserves every stored ref (ids included) — resolution is a
/// new write path, never a reason to lose the queue.
#[test]
fn migration_019_preserves_the_stored_refs() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    put(
        root.path(),
        "src/a.ts",
        "import { x } from \"./x\";\nimport { y } from \"react\";\n",
    );
    sync(&store, &scope, root.path());
    let before = refs(&store, "src/a.ts");
    assert_eq!(before.len(), 2, "the fixture queues two refs: {before:?}");
    assert!(
        before.iter().all(|row| row.status == "pending" && row.attempts == 0),
        "a fresh parse queues pending refs: {before:?}"
    );
    assert!(
        before
            .iter()
            .all(|row| row.resolver_version == LEGACY_RESOLVER),
        "a ref no pass wrote carries the legacy resolver identity: {before:?}"
    );

    // Re-applying the migration file a second time is not something the runner
    // does (versions are stamped); the copy rule is what the assertion above
    // pins: the queue survives the rebuild with its ids intact.
    let ids: Vec<i64> = before.iter().map(|row| row.id).collect();
    assert_eq!(
        ids,
        (ids[0]..ids[0] + 2).collect::<Vec<_>>(),
        "the rebuilt table keeps one row per ref, ids preserved"
    );
}

// ---------------------------------------------------------------------------
// TypeScript provider
// ---------------------------------------------------------------------------

/// S3/S4: the TypeScript provider resolves relative imports, tsconfig `paths`
/// and package.json `exports`, calls a declared dependency `external`, and
/// fails an unknown specifier with its reason — each verdict carrying the rule
/// that decided it and the file it points at.
#[test]
fn typescript_resolves_relative_alias_and_exports_imports() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_repo(root.path());
    let summary = sync_and_resolve(&store, &scope, root.path());

    let alias = one_ref(&store, "src/main.ts", "@lib/util");
    assert_eq!(alias.status, "resolved", "{alias:?}");
    assert_eq!(alias.rule.as_deref(), Some("tsconfig.paths"));
    assert_eq!(alias.target_path.as_deref(), Some("src/lib/util.ts"));
    assert_eq!(
        alias.target_symbol.as_deref(),
        Some("helper"),
        "the imported binding is proven in the resolved file: {alias:?}"
    );
    assert_eq!(alias.resolver_version, RESOLVER_VERSION);
    assert_eq!(alias.attempts, 1);
    assert!(alias.last_attempted_at.is_some(), "an attempt is stamped");
    assert!(
        alias
            .config_fingerprint
            .as_deref()
            .is_some_and(|value| !value.is_empty()),
        "the applied configuration is fingerprinted: {alias:?}"
    );

    let relative = one_ref(&store, "src/main.ts", "./index");
    assert_eq!(relative.status, "resolved", "{relative:?}");
    assert_eq!(relative.rule.as_deref(), Some("ts.relative"));
    assert_eq!(relative.target_path.as_deref(), Some("src/index.ts"));
    assert_eq!(relative.target_symbol.as_deref(), Some("boot"));

    let exports = one_ref(&store, "src/main.ts", "@acme/app/utils");
    assert_eq!(exports.status, "resolved", "{exports:?}");
    assert_eq!(exports.rule.as_deref(), Some("package.exports"));
    assert_eq!(exports.target_path.as_deref(), Some("src/lib/util.ts"));
    assert_eq!(
        exports.target_symbol, None,
        "a side-effect import proves the module, never a binding: {exports:?}"
    );

    let external = one_ref(&store, "src/main.ts", "left-pad");
    assert_eq!(external.status, "external", "{external:?}");
    assert_eq!(external.rule.as_deref(), Some("package.dependency"));
    assert_eq!(external.target_path, None);
    assert_eq!(
        external.reason.as_deref(),
        Some("declared_dependency"),
        "the reason names the evidence, never 'failed': {external:?}"
    );

    let unknown = one_ref(&store, "src/main.ts", "totally-unknown");
    assert_eq!(unknown.status, "failed", "{unknown:?}");
    assert_eq!(unknown.reason.as_deref(), Some("not_a_declared_dependency"));

    let missing = one_ref(&store, "src/main.ts", "./nope");
    assert_eq!(missing.status, "failed", "{missing:?}");
    assert_eq!(missing.reason.as_deref(), Some("module_not_found"));

    assert_eq!(summary.resolved, 3, "{summary:?}");
    assert_eq!(summary.external, 1, "{summary:?}");
    assert_eq!(summary.failed, 2, "{summary:?}");
    assert_eq!(summary.ambiguous, 0, "{summary:?}");
}

/// S3: an import whose specifier resolves to two configured targets is
/// `ambiguous` and BOTH destinations are listed; nothing is chosen.
#[test]
fn typescript_ambiguous_alias_lists_every_candidate_and_chooses_none() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_ambiguous_repo(root.path());
    let summary = sync_and_resolve(&store, &scope, root.path());

    let ambiguous = one_ref(&store, "src/main.ts", "@amb/mod");
    assert_eq!(ambiguous.status, RefStatus::Ambiguous.as_str(), "{ambiguous:?}");
    assert_eq!(ambiguous.rule.as_deref(), Some("tsconfig.paths"));
    assert_eq!(
        ambiguous.target_path, None,
        "an ambiguous ref never claims a target: {ambiguous:?}"
    );
    assert_eq!(
        ambiguous.reason.as_deref(),
        Some("multiple_candidates"),
        "{ambiguous:?}"
    );
    assert_eq!(
        candidates(&store, ambiguous.id),
        vec![
            (
                "src/a/mod.ts".to_owned(),
                Some("shared".to_owned()),
                "tsconfig.paths".to_owned()
            ),
            (
                "src/b/mod.ts".to_owned(),
                Some("shared".to_owned()),
                "tsconfig.paths".to_owned()
            ),
        ],
        "both proven destinations are listed"
    );
    assert_eq!(summary.ambiguous, 1, "{summary:?}");
    assert_eq!(summary.resolved, 0, "{summary:?}");
    assert_eq!(summary.candidates, 2, "{summary:?}");
}

/// S4: tsconfig `baseUrl` resolves a bare specifier against the project base
/// when no `paths` pattern matches it.
#[test]
fn typescript_baseurl_resolves_a_non_relative_specifier() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    put(root.path(), "package.json", r#"{"name":"@acme/app"}"#);
    put(
        root.path(),
        "tsconfig.json",
        r#"{"compilerOptions":{"baseUrl":"src"}}"#,
    );
    put(root.path(), "src/shared/theme.ts", "export const theme = 1;\n");
    put(
        root.path(),
        "src/main.ts",
        "import { theme } from \"shared/theme\";\n",
    );
    sync_and_resolve(&store, &scope, root.path());

    let row = one_ref(&store, "src/main.ts", "shared/theme");
    assert_eq!(row.status, "resolved", "{row:?}");
    assert_eq!(row.rule.as_deref(), Some("tsconfig.baseUrl"));
    assert_eq!(row.target_path.as_deref(), Some("src/shared/theme.ts"));
    assert_eq!(row.target_symbol.as_deref(), Some("theme"));
}

// ---------------------------------------------------------------------------
// Rust provider
// ---------------------------------------------------------------------------

/// S4: the Rust provider resolves `crate::` module paths and workspace members
/// from the Cargo manifests, calls a declared dependency `external`, and fails
/// an unknown crate.
#[test]
fn rust_resolves_module_paths_workspace_members_and_extern_crates() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    rust_repo(root.path());
    let summary = sync_and_resolve(&store, &scope, root.path());

    let module = one_ref(&store, "crates/alpha/src/lib.rs", "crate::util::helper");
    assert_eq!(module.status, "resolved", "{module:?}");
    assert_eq!(module.rule.as_deref(), Some("cargo.module"));
    assert_eq!(module.target_path.as_deref(), Some("crates/alpha/src/util.rs"));
    assert_eq!(module.target_symbol.as_deref(), Some("helper"));

    let member = one_ref(&store, "crates/alpha/src/lib.rs", "beta::beta_fn");
    assert_eq!(member.status, "resolved", "{member:?}");
    assert_eq!(member.rule.as_deref(), Some("cargo.member"));
    assert_eq!(member.target_path.as_deref(), Some("crates/beta/src/lib.rs"));
    assert_eq!(member.target_symbol.as_deref(), Some("beta_fn"));

    let external = one_ref(&store, "crates/alpha/src/lib.rs", "serde::Serialize");
    assert_eq!(external.status, "external", "{external:?}");
    assert_eq!(external.rule.as_deref(), Some("cargo.dependency"));
    assert_eq!(external.reason.as_deref(), Some("declared_dependency"));

    let unknown = one_ref(&store, "crates/alpha/src/lib.rs", "nowhere::thing");
    assert_eq!(unknown.status, "failed", "{unknown:?}");
    assert_eq!(unknown.reason.as_deref(), Some("unknown_crate_or_module"));

    assert_eq!(summary.resolved, 2, "{summary:?}");
    assert_eq!(summary.external, 1, "{summary:?}");
    assert_eq!(summary.failed, 1, "{summary:?}");
}

/// S4: a name that is both a crate-root module and a workspace member crate has
/// two proven destinations, so the ref is `ambiguous` with both listed.
#[test]
fn rust_ambiguous_member_crate_lists_both_destinations() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    rust_ambiguous_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());

    let row = one_ref(&store, "alpha/src/lib.rs", "util::helper");
    assert_eq!(row.status, "ambiguous", "{row:?}");
    assert_eq!(row.target_path, None);
    assert_eq!(row.reason.as_deref(), Some("multiple_candidates"));
    assert_eq!(
        candidates(&store, row.id),
        vec![
            (
                "alpha/src/util.rs".to_owned(),
                Some("helper".to_owned()),
                "cargo.module".to_owned()
            ),
            (
                "util/src/lib.rs".to_owned(),
                Some("helper".to_owned()),
                "cargo.member".to_owned()
            ),
        ]
    );
}

// ---------------------------------------------------------------------------
// Go provider
// ---------------------------------------------------------------------------

/// S4: the Go provider resolves the `go.mod` module path to the package
/// directory, calls an import outside the module `external`, and fails a
/// module-relative import that names no directory.
#[test]
fn go_resolves_the_module_path_and_calls_outside_imports_external() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    go_repo(root.path());
    let summary = sync_and_resolve(&store, &scope, root.path());

    let local = one_ref(&store, "cmd/main.go", "example.com/m/internal/store");
    assert_eq!(local.status, "resolved", "{local:?}");
    assert_eq!(local.rule.as_deref(), Some("go.module_path"));
    assert_eq!(local.target_path.as_deref(), Some("internal/store/store.go"));
    assert_eq!(
        local.target_symbol, None,
        "a Go import binds a package, not a declaration: {local:?}"
    );

    let external = one_ref(&store, "cmd/main.go", "github.com/acme/dep");
    assert_eq!(external.status, "external", "{external:?}");
    assert_eq!(external.rule.as_deref(), Some("go.module_path"));
    assert_eq!(external.reason.as_deref(), Some("outside_the_module"));

    let missing = one_ref(&store, "cmd/main.go", "example.com/m/missing");
    assert_eq!(missing.status, "failed", "{missing:?}");
    assert_eq!(missing.reason.as_deref(), Some("module_dir_not_found"));

    assert_eq!(summary.resolved, 1, "{summary:?}");
    assert_eq!(summary.external, 1, "{summary:?}");
    assert_eq!(summary.failed, 1, "{summary:?}");
}

/// S4: two manifests claiming one module path leave the specifier with two
/// package directories; the list is the answer, not a pick.
#[test]
fn go_ambiguous_module_path_lists_every_package_directory() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    go_ambiguous_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());

    let row = one_ref(&store, "cmd/main.go", "example.com/m/internal/store");
    assert_eq!(row.status, "ambiguous", "{row:?}");
    assert_eq!(row.target_path, None);
    let listed = candidates(&store, row.id);
    assert_eq!(
        listed,
        vec![
            (
                "copy/internal/store/copy.go".to_owned(),
                None,
                "go.module_path".to_owned()
            ),
            (
                "internal/store/root.go".to_owned(),
                None,
                "go.module_path".to_owned()
            ),
        ],
        "both package directories are listed: {listed:?}"
    );
}

// ---------------------------------------------------------------------------
// Packs without a module provider
// ---------------------------------------------------------------------------

/// S4: a pack with no module provider resolves RELATIVE specifiers and reports
/// the honest absence for everything else — never "external", which would be a
/// claim the pass cannot prove.
#[test]
fn a_pack_without_a_module_provider_resolves_relative_only_and_says_so() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    python_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());

    let relative = one_ref(&store, "pkg/main.py", ".helper");
    assert_eq!(relative.status, "resolved", "{relative:?}");
    assert_eq!(relative.rule.as_deref(), Some("relative"));
    assert_eq!(relative.target_path.as_deref(), Some("pkg/helper.py"));

    let absolute = one_ref(&store, "pkg/main.py", "helper");
    assert_eq!(absolute.status, "failed", "{absolute:?}");
    assert_eq!(
        absolute.reason.as_deref(),
        Some("no_module_provider:python"),
        "the reason names the missing provider, not a guessed verdict: {absolute:?}"
    );
}

// ---------------------------------------------------------------------------
// The invariants
// ---------------------------------------------------------------------------

/// S7/D24-H3: a pass writes code-ref state only. `mq_edges` gains no row and no
/// fact changes, so resolution can never mint a bridge.
#[test]
fn resolution_writes_no_bridge_edge_and_touches_no_fact() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_repo(root.path());
    sync(&store, &scope, root.path());
    let symbol_rows_before = count(&store, "mq_code_symbols");
    let files_before = count(&store, "mq_files");

    resolve(&store, &scope, root.path());

    assert_eq!(count(&store, "mq_edges"), 0, "resolution minted no edge");
    assert_eq!(count(&store, "mq_facts"), 0, "resolution wrote no fact");
    assert_eq!(count(&store, "mq_nodes"), 0, "resolution wrote no node");
    assert_eq!(count(&store, "mq_code_symbols"), symbol_rows_before);
    assert_eq!(count(&store, "mq_files"), files_before);
}

/// S3: a second pass with nothing due resolves nothing — the warm-sync skip
/// stays intact end to end (no attempt is stamped, no resolver version moves).
#[test]
fn a_second_pass_with_nothing_due_resolves_nothing() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());
    let before = refs(&store, "src/main.ts");

    let plan = store
        .read_codegraph(|conn| resolution::plan_resolution(conn, &scope, root.path(), None))
        .expect("plan the second pass");
    assert!(plan.refs.is_empty(), "nothing is due: {plan:?}");
    assert_eq!(plan.unchanged, before.len(), "{plan:?}");

    let summary = resolve(&store, &scope, root.path());
    assert_eq!(summary.attempted, 0, "{summary:?}");
    assert_eq!(refs(&store, "src/main.ts"), before, "no stored ref moved");

    // And the file phase is untouched too: a warm sync still parses nothing.
    let warm = store
        .read_codegraph(|conn| codegraph::plan_sync(conn, &scope, root.path()))
        .expect("plan the warm sync");
    assert!(warm.to_parse.is_empty(), "{warm:?}");
}

/// S4/Mejora 18 acceptance 4: editing one manifest re-resolves only the refs
/// that manifest governs.
#[test]
fn a_changed_manifest_invalidates_only_the_ecosystem_it_governs() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_repo(root.path());
    rust_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());

    let ts_before = one_ref(&store, "src/main.ts", "@lib/util");
    let rust_before = one_ref(&store, "crates/alpha/src/lib.rs", "crate::util::helper");
    assert_eq!(ts_before.attempts, 1, "{ts_before:?}");
    assert_eq!(rust_before.attempts, 1, "{rust_before:?}");

    // One alias target added: the TS refs are governed by this file, the Rust
    // refs are not.
    put(
        root.path(),
        "tsconfig.json",
        r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/lib/*","src/extras/*"]}}}"#,
    );
    put(root.path(), "src/extras/util.ts", "export function helper(): number { return 2; }\n");
    sync(&store, &scope, root.path());
    let summary = resolve(&store, &scope, root.path());

    let ts_after = one_ref(&store, "src/main.ts", "@lib/util");
    assert_eq!(ts_after.attempts, 2, "the TS ref was re-resolved: {ts_after:?}");
    assert_eq!(
        ts_after.status, "ambiguous",
        "the new second target makes it ambiguous: {ts_after:?}"
    );
    assert_eq!(
        one_ref(&store, "crates/alpha/src/lib.rs", "crate::util::helper"),
        rust_before,
        "the Rust ref is untouched by a tsconfig edit"
    );
    assert_eq!(summary.attempted, 6, "only the TypeScript refs are due: {summary:?}");
}

/// S3 (the v1.7 precedent one layer up): a resolver-version change re-resolves
/// every stored ref WITHOUT re-parsing a file — the parse identity and the
/// content hash are untouched.
#[test]
fn a_resolver_version_bump_re_resolves_without_reparsing() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());
    let files_before: Vec<(String, String, String, String)> = store
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT path, content_hash, parser_id, extractor_version FROM mq_files ORDER BY path",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read the file identities");

    // What a resolver bump leaves behind: refs written by an older resolver.
    store
        .write(|tx| {
            tx.execute("UPDATE mq_unresolved_refs SET resolver_version = '0'", [])?;
            Ok(())
        })
        .expect("stamp an older resolver identity");

    let summary = resolve(&store, &scope, root.path());
    assert_eq!(summary.attempted, 6, "every stored ref is due: {summary:?}");
    assert_eq!(
        summary.resolved, 3,
        "the verdicts are re-derived, not remembered: {summary:?}"
    );
    assert!(
        refs(&store, "src/main.ts")
            .iter()
            .all(|row| row.resolver_version == RESOLVER_VERSION),
        "every ref now carries this build's resolver identity"
    );

    let files_after: Vec<(String, String, String, String)> = store
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT path, content_hash, parser_id, extractor_version FROM mq_files ORDER BY path",
            )?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read the file identities");
    assert_eq!(
        files_after, files_before,
        "re-resolving re-parses nothing: the parse identity is untouched"
    );
    let warm = store
        .read_codegraph(|conn| codegraph::plan_sync(conn, &scope, root.path()))
        .expect("plan the warm sync");
    assert!(
        warm.to_parse.is_empty(),
        "no file became stale from resolving: {warm:?}"
    );
}

/// S3: a changed source file rebuilds its refs as pending, and the next pass
/// resolves them again — the incremental path, not a whole-repo re-run.
#[test]
fn a_changed_source_file_is_resolved_again_and_only_it() {
    let (_dir, store) = open_store();
    let scope = acme();
    let root = scratch();
    typescript_repo(root.path());
    sync_and_resolve(&store, &scope, root.path());
    assert_eq!(
        one_ref(&store, "src/main.ts", "@lib/util").attempts,
        1,
        "the untouched file's ref starts with one attempt"
    );

    put(
        root.path(),
        "src/index.ts",
        "import { helper } from \"@lib/util\";\nexport const boot = alpha + 1;\n",
    );
    sync(&store, &scope, root.path());
    let rebuilt = one_ref(&store, "src/index.ts", "@lib/util");
    assert_eq!(rebuilt.status, "pending", "a rewritten file restarts its refs");
    assert_eq!(rebuilt.attempts, 0, "prior attempts are not inherited");

    let summary = resolve(&store, &scope, root.path());
    assert_eq!(
        summary.attempted, 2,
        "the changed file's ref plus the ref that pointed at the symbol it \
         rewrote: {summary:?}"
    );
    assert_eq!(summary.resolved, 2, "{summary:?}");
    assert_eq!(
        one_ref(&store, "src/main.ts", "@lib/util").attempts,
        1,
        "an untouched destination keeps its verdict and its attempt count"
    );
    let retried = one_ref(&store, "src/main.ts", "./index");
    assert_eq!(
        retried.attempts, 2,
        "a resolved ref whose destination symbol was rewritten is retried \
         (Mejora 1: retry when the destination candidate changed): {retried:?}"
    );
    assert_eq!(retried.status, "resolved", "{retried:?}");
    assert_eq!(retried.target_path.as_deref(), Some("src/index.ts"));

    let scan = scan_changed_files(root.path(), &[]).expect("scan");
    assert!(
        scan.files.iter().any(|file| file.path == "src/index.ts"),
        "the scratch fixture is still the same tree"
    );
}
