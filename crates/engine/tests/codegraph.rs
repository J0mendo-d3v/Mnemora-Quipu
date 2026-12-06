//! Integration tests for the T5 code-graph anchor (task T5 [S11,S15], F3a).
//! Each test names the contract rule it covers (D13/D14, `docs/plan.md` §2):
//! - migration 005 lands on top of 004 with the files/symbols/unresolved DDL;
//! - filesystem-first scan with the vendored-dir exclude set and the TS/JS
//!   extension allow-list (never `git status`, D13);
//! - the TS anchor pack's symbol kinds, container nesting and relpath fallback;
//! - canonical body hashing (comments excluded, whitespace inside the body
//!   counts) and its role in the rename-tolerant identity `(qualified_name,
//!   body_hash)`;
//! - content-hash churn detection: unchanged file ⇒ zero symbol churn;
//! - edit ⇒ that file's symbols/unresolved refs are rebuilt, siblings untouched;
//! - deferred resolution: imports are recorded `pending`/`attempts = 0`;
//! - `fileDrift` reconcile over `current`/`changed`/`missing`/`unknown`;
//! - result caps reject honestly with no partial rows;
//! - TSX components + export flags; `.mjs` via the JavaScript grammar.
//!
//! Contracts: `docs/plan.md` §2 (D13/D14) and §4; `odd/tasks/plan-v1.md` T5.
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::codegraph::{
    ChangedFile, CodeGraphError, Lang, MAX_FILES_PER_SYNC, MAX_SYMBOLS_PER_FILE,
    MAX_UNRESOLVED_PER_FILE, ParsedFile, ParsedImport, ParsedSymbol, SymbolKind, SyncApplied,
    SyncPlan, Visibility, apply_drift, apply_sync, file_drift, is_excluded, parse_file, persist,
    persist_batch, plan_sync, scan_changed_files,
};
use engine::scope::ScopeId;
use engine::store::Store;

/// Fresh temp scratch dir (system temp dir, outside the worktree).
fn scratch() -> TempDir {
    tempdir().expect("system temp dir")
}

/// Fresh temp database handle.
fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

/// Write one fixture file, creating its parent directories.
fn put(root: &Path, rel: &str, text: &str) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("fixture has a parent")).expect("fixture parent dirs");
    fs::write(&path, text).expect("write fixture");
    path
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

/// Scan a tree with the default exclude set.
fn scan(root: &Path) -> engine::codegraph::ScanOutcome {
    scan_changed_files(root, &[]).expect("scan tree")
}

/// The scanned entry for one repo-relative path.
fn changed_file(root: &Path, rel: &str) -> ChangedFile {
    scan(root)
        .files
        .into_iter()
        .find(|file| file.path == rel)
        .unwrap_or_else(|| panic!("{rel} missing from the scan of {root:?}"))
}

/// Parse one tree file through the public API, with the rel path as identity
/// anchor.
fn parse(root: &Path, rel: &str, lang: Lang) -> ParsedFile {
    parse_file(&root.join(rel), rel, lang).expect("parse fixture")
}

/// Parse + persist one file inside the store's single write channel.
fn persist_one(store: &Store, scope: &ScopeId, root: &Path, rel: &str, lang: Lang) -> ParsedFile {
    let file = changed_file(root, rel);
    let parsed = parse(root, rel, lang);
    let outcome = store
        .write_codegraph(|tx| persist(tx, scope, &file, &parsed))
        .expect("persist one file");
    assert!(outcome.file_id > 0, "persist returns the mq_files row id");
    parsed
}

/// One stored symbol row as the database renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SymbolRow {
    id: i64,
    kind: String,
    name: String,
    qualified_name: String,
    body_hash: String,
    start_line: i64,
    end_line: i64,
    is_exported: i64,
    docstring: Option<String>,
    signature: Option<String>,
    visibility: Option<String>,
    last_verified: Option<String>,
}

/// Stored symbols of one file, ordered by position.
fn symbols(store: &Store, scope: &ScopeId, path: &str) -> Vec<SymbolRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.id, s.kind, s.name, s.qualified_name, s.body_hash, s.start_line,
                        s.end_line, s.is_exported, s.docstring, s.signature, s.visibility,
                        s.last_verified
                 FROM mq_code_symbols s
                 JOIN mq_files f ON f.id = s.file_id
                 WHERE s.scope_id = ?1 AND f.path = ?2
                 ORDER BY s.start_line, s.qualified_name, s.kind",
            )?;
            let rows = stmt
                .query_map(params![scope.to_string(), path], |row| {
                    Ok(SymbolRow {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        name: row.get(2)?,
                        qualified_name: row.get(3)?,
                        body_hash: row.get(4)?,
                        start_line: row.get(5)?,
                        end_line: row.get(6)?,
                        is_exported: row.get(7)?,
                        docstring: row.get(8)?,
                        signature: row.get(9)?,
                        visibility: row.get(10)?,
                        last_verified: row.get(11)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read symbols")
}

/// One stored unresolved ref as the database renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RefRow {
    ref_kind: String,
    ref_name: String,
    ref_qualifier: Option<String>,
    from_line: i64,
    from_col: Option<i64>,
    status: String,
    attempts: i64,
    last_attempted_at: Option<String>,
}

/// Unresolved refs recorded for one file, ordered by position.
fn unresolved(store: &Store, scope: &ScopeId, path: &str) -> Vec<RefRow> {
    store
        .with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT u.ref_kind, u.ref_name, u.ref_qualifier, u.from_line, u.from_col,
                        u.status, u.attempts, u.last_attempted_at
                 FROM mq_unresolved_refs u
                 JOIN mq_files f ON f.id = u.from_file_id
                 WHERE u.scope_id = ?1 AND f.path = ?2
                 ORDER BY u.from_line, u.ref_name",
            )?;
            let rows = stmt
                .query_map(params![scope.to_string(), path], |row| {
                    Ok(RefRow {
                        ref_kind: row.get(0)?,
                        ref_name: row.get(1)?,
                        ref_qualifier: row.get(2)?,
                        from_line: row.get(3)?,
                        from_col: row.get(4)?,
                        status: row.get(5)?,
                        attempts: row.get(6)?,
                        last_attempted_at: row.get(7)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read unresolved refs")
}

/// Stored drift of one file (`None` when the file was never indexed).
fn drift(store: &Store, scope: &ScopeId, path: &str) -> Option<String> {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT drift FROM mq_files WHERE scope_id = ?1 AND path = ?2",
                params![scope.to_string(), path],
                |row| row.get(0),
            )
            .map(Some)
            .or_else(|err| match err {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                other => Err(other),
            })
        })
        .expect("read drift")
}

/// Row count of one schema table. Test-only trusted literals.
fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
        })
        .expect("count rows")
}

/// Stored parse-error count of one file.
fn stored_errors(store: &Store, scope: &ScopeId, path: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT errors FROM mq_files WHERE scope_id = ?1 AND path = ?2",
                params![scope.to_string(), path],
                |row| row.get(0),
            )
        })
        .expect("read stored errors")
}

/// Stored `(size, modified_at)` stat of one file.
fn stored_stat(store: &Store, scope: &ScopeId, path: &str) -> (i64, Option<i64>) {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT size, modified_at FROM mq_files WHERE scope_id = ?1 AND path = ?2",
                params![scope.to_string(), path],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .expect("read stored stat")
}

/// mtime of one file in nanoseconds since the Unix epoch (what the scan stores).
fn mtime_nanos(path: &Path) -> i64 {
    fs::metadata(path)
        .expect("stat the fixture")
        .modified()
        .expect("mtime")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_nanos() as i64
}

/// One full engine sync: plan on the read channel, parse outside every
/// transaction, apply in one write transaction (the `/sync` sequence).
fn sync_once(store: &Store, scope: &ScopeId, root: &Path) -> (SyncPlan, SyncApplied) {
    let plan = store
        .read_codegraph(|conn| plan_sync(conn, scope, root))
        .expect("plan the sync");
    let parsed: Vec<(ChangedFile, ParsedFile)> = plan
        .to_parse
        .iter()
        .filter_map(|file| {
            let lang = Lang::from_path(Path::new(&file.path))?;
            let parsed = parse_file(&root.join(&file.path), &file.path, lang).expect("parse file");
            Some((file.clone(), parsed))
        })
        .collect();
    let applied = store
        .write_codegraph(|tx| apply_sync(tx, scope, root, &plan, &parsed))
        .expect("apply the sync");
    (plan, applied)
}

// ---------------------------------------------------------------------------
// Migration 005
// ---------------------------------------------------------------------------

/// Migration 005 applies on top of 004 and adds the code-graph DDL with its
/// frozen vocabularies (D13: `fileDrift` states, deferred-ref lifecycle).
/// Migrations 010/011 add the scan's stat column and the usage counters on top
/// of it.
#[test]
fn migration_005_lands_on_top_of_004() {
    let (_dir, store) = open_store();
    assert_eq!(
        store.schema_version().expect("schema version"),
        21,
        "005 is applied (later additive migrations such as 006/007/008/009/010/011/012/013/014/015/016/017/018/019/020/021 also land on this open)"
    );

    let (migrations, tables, mutation_indexes, stat_columns) = store
        .with_connection(|conn| {
            let migrations: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))?;
            let tables: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('mq_files','mq_code_symbols','mq_unresolved_refs')",
                [],
                |r| r.get(0),
            )?;
            let mutation_indexes: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index'
                   AND name IN ('idx_mq_code_symbols_qualified','idx_mq_code_symbols_kind',
                                'idx_mq_code_symbols_file','idx_mq_unresolved_refs_queue')",
                [],
                |r| r.get(0),
            )?;
            let stat_columns: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('mq_files')
                 WHERE name = 'modified_at' AND \"notnull\" = 0",
                [],
                |r| r.get(0),
            )?;
            Ok((migrations, tables, mutation_indexes, stat_columns))
        })
        .expect("inspect code-graph schema");
    assert_eq!(migrations, 21, "001 through 021 are each recorded once");
    assert_eq!(tables, 3, "migration 005 created mq_files, mq_code_symbols, mq_unresolved_refs");
    assert_eq!(mutation_indexes, 4, "migration 005 created its four lookup indexes");
    assert_eq!(
        stat_columns, 1,
        "migration 010 added the nullable mq_files.modified_at stat column"
    );

    // Frozen vocabularies: a stored file starts `unknown` and any drift state
    // outside the four-value domain is rejected by the CHECK constraint.
    store
        .write(|tx| {
            engine::store::scope_bindings::ensure_scope(tx, &acme())?;
            tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size)
                 VALUES (?1, 'src/a.ts', 'hash-a', 'ts', 12)",
                params![acme().to_string()],
            )?;
            let seeded: String = tx.query_row(
                "SELECT drift FROM mq_files WHERE path = 'src/a.ts'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(seeded, "unknown", "unindexed files start in drift 'unknown'");
            let rejected = tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size, drift)
                 VALUES (?1, 'src/b.ts', 'hash-b', 'ts', 12, 'stale')",
                params![acme().to_string()],
            );
            assert!(
                rejected.is_err(),
                "drift vocabulary is frozen to current/changed/missing/unknown"
            );
            let rejected_kind = tx.execute(
                "INSERT INTO mq_code_symbols
                     (scope_id, file_id, kind, name, qualified_name, body_hash,
                      start_line, end_line, start_col, end_col)
                 VALUES (?1, 1, 'lambda', 'x', 'x', 'h', 1, 1, 0, 1)",
                params![acme().to_string()],
            );
            assert!(
                rejected_kind.is_err(),
                "symbol kinds are a frozen CHECK vocabulary"
            );
            Ok(())
        })
        .expect("seed and reject");
}

// ---------------------------------------------------------------------------
// Scan (D13 filesystem-first, never `git status`)
// ---------------------------------------------------------------------------

/// Exclusion + extension rules: vendored/build dirs are skipped at any depth
/// (caller overrides included) and only `.ts/.tsx/.js/.jsx/.mjs/.cjs` are
/// indexable, with the content hash computed over the raw file bytes.
#[test]
fn scan_excludes_vendored_dirs_and_keeps_source_extensions_only() {
    let root = scratch();
    let root = root.path();
    put(root, "src/app.ts", "abc");
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        root.join("src/does-not-exist.ts"),
        root.join("src/broken.ts"),
    )
    .expect("dangling symlink fixture");
    put(root, "src/deep/nested/mod.mjs", "export const a = 1;\n");
    put(root, "src/view.tsx", "export const b = <p />;\n");
    put(root, "src/legacy.jsx", "export const c = <p />;\n");
    put(root, "packages/web/node_modules/dep/index.ts", "export const d = 1;\n");
    put(root, "node_modules/top/index.js", "module.exports = 1;\n");
    put(root, "target/debug/build.ts", "export const e = 1;\n");
    put(root, "dist/bundle.mjs", "export const f = 1;\n");
    put(root, ".git/hooks/hook.ts", "export const g = 1;\n");
    put(root, "vendor/lib.ts", "export const h = 1;\n");
    put(root, "venv/lib.js", "export const i = 1;\n");
    put(root, "__pycache__/cached.js", "export const j = 1;\n");
    put(root, "caches/k.js", "export const l = 1;\n");
    put(root, "src/styles.css", ".a { color: red }\n");
    put(root, "src/README", "no extension\n");
    put(root, "custom_out/gen.ts", "export const m = 1;\n");

    let scanned = scan(root);
    let mut paths: Vec<&str> = scanned.files.iter().map(|file| file.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        vec![
            "custom_out/gen.ts",
            "src/app.ts",
            "src/deep/nested/mod.mjs",
            "src/legacy.jsx",
            "src/view.tsx",
        ],
        "only source extensions outside the excluded dirs are indexed"
    );
    #[cfg(unix)]
    assert_eq!(
        scanned.unreadable, 1,
        "an unreadable entry (dangling symlink) is skipped silently and only counted"
    );
    #[cfg(not(unix))]
    assert_eq!(scanned.unreadable, 0, "a clean tree reports no unreadable entries");
    assert!(
        scanned.files.iter().all(|file| file.path != "src/broken.ts"),
        "an unreadable entry never becomes an indexed file"
    );

    let app = changed_file(root, "src/app.ts");
    assert_eq!(app.size, 3, "size is the raw byte length of the file");
    assert_eq!(
        app.content_hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        "content hash is sha256 of the raw file bytes (known-answer vector sha256(\"abc\"))"
    );

    // Caller override: one extra excluded directory name, the default set kept.
    let overridden = scan_changed_files(root, &["custom_out"]).expect("scan with overrides");
    assert!(
        overridden.files.iter().all(|file| file.path != "custom_out/gen.ts"),
        "caller overrides extend the exclude set"
    );
    assert!(
        overridden.files.iter().any(|file| file.path == "src/app.ts"),
        "defaults stay in force when overrides are supplied"
    );
    assert!(is_excluded(Path::new("packages/web/node_modules/dep/index.ts"), &[]));
    assert!(is_excluded(Path::new("src/generated/custom.ts"), &["generated"]));
    assert!(!is_excluded(Path::new("src/node_modules_notes.ts"), &[]));
}

// ---------------------------------------------------------------------------
// TS parse (kinds, nesting, fallback identity)
// ---------------------------------------------------------------------------

/// TS pack: every anchor declaration kind, dotted container nesting, the
/// `<relpath>::<name>` fallback for an anonymous declaration, and the
/// signature/docstring metadata (comments excluded from the body hash).
#[test]
fn typescript_parse_extracts_kinds_nesting_and_path_fallback() {
    let root = scratch();
    let path = root.path();
    let source = "\
/** Greeter greets people. */
export class Greeter {
  greet(name: string): string {
    return `hi ${name}`;
  }
}

export function top(a: number): number {
  return a + 1;
}

export interface Options {
  retries: number;
  run(): void;
}

export enum Mode { Fast, Slow }

export type Alias = string | number;

namespace NS {
  export const inner = 1;
}

export default function () {
  return 1;
}
";
    put(path, "src/app.ts", source);
    let parsed = parse(path, "src/app.ts", Lang::Ts);
    assert_eq!(parsed.errors_count, 0, "the anchor fixture parses without ERROR nodes");

    let by_qualified = |name: &str| -> ParsedSymbol {
        parsed
            .symbols
            .iter()
            .find(|symbol| symbol.qualified_name == name)
            .unwrap_or_else(|| panic!("no symbol {name}; have {:?}", qualified(&parsed)))
            .clone()
    };

    // Kinds required by S11/D13: class + method + function + interface + enum +
    // type_alias, plus the interface members and the namespace constant.
    assert_eq!(by_qualified("Greeter").kind, SymbolKind::Class);
    assert_eq!(by_qualified("Greeter.greet").kind, SymbolKind::Method);
    assert_eq!(by_qualified("top").kind, SymbolKind::Function);
    assert_eq!(by_qualified("Options").kind, SymbolKind::Interface);
    assert_eq!(by_qualified("Options.retries").kind, SymbolKind::Property);
    assert_eq!(by_qualified("Options.run").kind, SymbolKind::Method);
    assert_eq!(by_qualified("Mode").kind, SymbolKind::Enum);
    assert_eq!(by_qualified("Alias").kind, SymbolKind::TypeAlias);
    assert_eq!(by_qualified("NS").kind, SymbolKind::Namespace);
    assert_eq!(by_qualified("NS.inner").kind, SymbolKind::Constant);

    // Container nesting: `Container.name`, and the anonymous default export
    // anchors on the file path instead.
    let anonymous = parsed
        .symbols
        .iter()
        .find(|symbol| symbol.name == "<anonymous>")
        .expect("the anonymous default export is a symbol");
    assert_eq!(anonymous.kind, SymbolKind::Function);
    assert_eq!(anonymous.qualified_name, "src/app.ts::<anonymous>");

    // Position + metadata (1-based lines, 0-based byte columns).
    let greet = by_qualified("Greeter.greet");
    assert_eq!(greet.start_line, 3, "the method starts on its declaration line");
    assert_eq!(greet.end_line, 5, "the method span closes on its closing brace");
    assert_eq!(greet.start_col, 2, "columns are 0-based byte offsets");
    assert!(!greet.is_exported, "only the exported declaration carries the flag");
    assert_eq!(greet.visibility, Visibility::Public);

    let greeter = by_qualified("Greeter");
    assert!(greeter.is_exported, "the `export class` declaration is exported");
    assert_eq!(greeter.start_line, 2);
    assert_eq!(greeter.end_line, 6);
    assert_eq!(
        greeter.docstring.as_deref(),
        Some("Greeter greets people."),
        "the leading doc comment is attached as the symbol docstring"
    );

    // Signature is the declaration text up to its body, whitespace collapsed.
    assert_eq!(by_qualified("top").signature.as_deref(), Some("function top(a: number): number"));

    // Full symbol list (guards against accidental extra/missing rows).
    assert_eq!(
        qualified(&parsed),
        vec![
            "Greeter".to_owned(),
            "Greeter.greet".to_owned(),
            "top".to_owned(),
            "Options".to_owned(),
            "Options.retries".to_owned(),
            "Options.run".to_owned(),
            "Mode".to_owned(),
            "Alias".to_owned(),
            "NS".to_owned(),
            "NS.inner".to_owned(),
            "src/app.ts::<anonymous>".to_owned(),
        ],
        "the anchor pack extracts declarations only (no locals, no parameters)"
    );
}

fn qualified(parsed: &ParsedFile) -> Vec<String> {
    parsed
        .symbols
        .iter()
        .map(|symbol| symbol.qualified_name.clone())
        .collect()
}

// ---------------------------------------------------------------------------
// Canonical body hash (D13 rename-tolerant identity)
// ---------------------------------------------------------------------------

/// Canonical body text: comments are excluded, everything else inside the body
/// span counts (line content is end-trimmed, inner whitespace is significant).
#[test]
fn body_hash_ignores_comments_and_tracks_body_edges() {
    let root = scratch();
    let path = root.path();
    put(path, "plain.ts", "export function f() {\n  return 1;\n}\n");
    put(
        path,
        "commented.ts",
        "export function f() {\n  // why we return 1\n  return 1;\n}\n",
    );
    put(
        path,
        "inline.ts",
        "export function f() {\n  return 1; // trailing note\n}\n",
    );
    put(path, "edited.ts", "export function f() {\n  return 2;\n}\n");
    put(path, "spaced.ts", "export function f() {\n  return 1 ;\n}\n");

    let body_hash = |rel: &str| -> String {
        let parsed = parse(path, rel, Lang::Ts);
        parsed.symbols[0].body_hash.clone()
    };

    let plain = body_hash("plain.ts");
    assert_eq!(plain.len(), 64, "the body hash is a full sha256 hex digest");
    assert_eq!(
        body_hash("commented.ts"),
        plain,
        "a comment-only change keeps the body hash (comments are excluded)"
    );
    assert_eq!(
        body_hash("inline.ts"),
        plain,
        "a trailing comment keeps the body hash (line content is end-trimmed)"
    );
    assert_ne!(
        body_hash("edited.ts"),
        plain,
        "a body edit changes the body hash (rename-tolerant identity, D13)"
    );
    assert_ne!(
        body_hash("spaced.ts"),
        plain,
        "whitespace INSIDE the body counts (canonical-body rule)"
    );
}

// ---------------------------------------------------------------------------
// Persist + churn detection
// ---------------------------------------------------------------------------

/// Same content hash + drift `current` ⇒ zero symbol churn: row ids survive and
/// the reported outcome is a skip.
#[test]
fn reindex_of_an_unchanged_file_keeps_symbol_rows_and_drift_current() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(path, "src/app.ts", "export function keep() {\n  return 1;\n}\n");
    let file = changed_file(path, "src/app.ts");

    let parsed = parse(path, "src/app.ts", Lang::Ts);
    let first = store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &parsed))
        .expect("first persist");
    assert!(!first.skipped, "the first index writes the symbols");
    assert_eq!(first.symbols_written, 1);
    let before = symbols(&store, &acme(), "src/app.ts");
    assert_eq!(before.len(), 1);
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("current"));

    let second = store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &parsed))
        .expect("re-persist unchanged");
    assert!(second.skipped, "same content hash + current drift skips the rewrite");
    assert_eq!(second.symbols_written, 0, "no symbol rows are rewritten");
    assert_eq!(
        symbols(&store, &acme(), "src/app.ts"),
        before,
        "symbol rows (including ids and body hashes) are untouched"
    );
    assert_eq!(
        drift(&store, &acme(), "src/app.ts").as_deref(),
        Some("current"),
        "an unchanged file stays drift 'current'"
    );
}

/// An edit rebuilds only that file's symbols and unresolved refs, and the
/// rebuilt refs start over as `pending` (deferred resolution, D13).
#[test]
fn persist_after_an_edit_rebuilds_only_that_files_rows() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(
        path,
        "src/a.ts",
        "import { old } from \"./old\";\nexport function oldFn() {\n  return 1;\n}\n",
    );
    put(path, "src/b.ts", "export function keepMe() {\n  return 2;\n}\n");
    let a_parsed = persist_one(&store, &acme(), path, "src/a.ts", Lang::Ts);
    persist_one(&store, &acme(), path, "src/b.ts", Lang::Ts);
    assert_eq!(a_parsed.symbols.len(), 1);
    let b_before = symbols(&store, &acme(), "src/b.ts");
    assert_eq!(b_before.len(), 1, "the sibling file has its own symbol row");

    // Simulate a failed resolution attempt on the sibling: an edit of a.ts must
    // never touch b.ts's ref bookkeeping.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_unresolved_refs SET status = 'failed', attempts = 3,
                        last_attempted_at = '2026-12-01T00:00:00.000Z'
                 WHERE ref_name = './old'",
                [],
            )?;
            Ok(())
        })
        .expect("stamp a failed attempt");

    put(
        path,
        "src/a.ts",
        "import { bar } from \"./bar\";\nexport function newFn() {\n  return 3;\n}\n",
    );
    let file = changed_file(path, "src/a.ts");
    let parsed = parse(path, "src/a.ts", Lang::Ts);
    let outcome = store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &parsed))
        .expect("persist the edited file");
    assert!(!outcome.skipped, "a new content hash is not a skip");

    let a_after = symbols(&store, &acme(), "src/a.ts");
    assert_eq!(
        a_after.iter().map(|row| row.qualified_name.as_str()).collect::<Vec<_>>(),
        vec!["newFn"],
        "the old symbol is gone and the new one is indexed"
    );
    assert!(
        a_after.iter().all(|row| row.qualified_name != "oldFn"),
        "no stale symbol row survives the rebuild"
    );
    let refs = unresolved(&store, &acme(), "src/a.ts");
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].ref_name, "./bar", "the new import replaced the old ref");
    assert_eq!(refs[0].status, "pending", "rebuilt refs restart as pending");
    assert_eq!(refs[0].attempts, 0, "the retry counter restarts at zero");
    assert_eq!(refs[0].last_attempted_at, None, "no attempt is recorded yet");

    assert_eq!(symbols(&store, &acme(), "src/b.ts"), b_before, "the sibling file is untouched");

    assert_eq!(
        unresolved(&store, &acme(), "src/b.ts").len(),
        0,
        "the sibling had no imports and gained none"
    );
}

// ---------------------------------------------------------------------------
// Deferred resolution bookkeeping (D13)
// ---------------------------------------------------------------------------

/// Imports are recorded as `pending` unresolved refs with the module specifier
/// as `ref_name`, the imported binding as `ref_qualifier`, and the statement
/// position — never resolved inside the anchor pack.
#[test]
fn unresolved_imports_are_recorded_pending() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(
        path,
        "src/app.ts",
        "import { useState } from \"react\";\nimport \"./global.css\";\nexport const ready = true;\n",
    );
    let parsed = persist_one(&store, &acme(), path, "src/app.ts", Lang::Ts);
    assert_eq!(parsed.imports.len(), 2, "both import statements are parsed");

    let refs = unresolved(&store, &acme(), "src/app.ts");
    assert_eq!(refs.len(), 2);
    assert_eq!(
        refs[0],
        RefRow {
            ref_kind: "import".to_owned(),
            ref_name: "react".to_owned(),
            ref_qualifier: Some("useState".to_owned()),
            from_line: 1,
            from_col: Some(25),
            status: "pending".to_owned(),
            attempts: 0,
            last_attempted_at: None,
        }
    );
    assert_eq!(
        refs[1],
        RefRow {
            ref_kind: "import".to_owned(),
            ref_name: "./global.css".to_owned(),
            ref_qualifier: None,
            from_line: 2,
            from_col: Some(7),
            status: "pending".to_owned(),
            attempts: 0,
            last_attempted_at: None,
        }
    );
    let stored = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_unresolved_refs
                 WHERE from_file_id IS NOT NULL AND ref_kind IN ('import','symbol','type')",
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .expect("count typed refs");
    assert_eq!(stored, 2, "every ref row is typed and bound to its file");
}

// ---------------------------------------------------------------------------
// fileDrift reconcile (D13 filesystem-first)
// ---------------------------------------------------------------------------

/// `file_drift` reconciles stored rows against the filesystem: `current` when
/// the hash matches, `changed` on an edit, `missing` when the file is gone,
/// `unknown` when the path cannot be read as a file.
#[test]
fn file_drift_reconciles_current_changed_missing_and_unknown() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(path, "src/app.ts", "export function f() {\n  return 1;\n}\n");
    put(path, "src/other.ts", "export function g() {\n  return 2;\n}\n");
    persist_one(&store, &acme(), path, "src/app.ts", Lang::Ts);
    persist_one(&store, &acme(), path, "src/other.ts", Lang::Ts);

    let report = store
        .write_codegraph(|tx| file_drift(tx, &acme(), path))
        .expect("reconcile an untouched tree");
    assert_eq!(report.current, 2, "both files match their stored hash");
    assert_eq!((report.changed, report.missing, report.unknown), (0, 0, 0));
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("current"));

    put(path, "src/app.ts", "export function f() {\n  return 111;\n}\n");
    let report = store
        .write_codegraph(|tx| file_drift(tx, &acme(), path))
        .expect("reconcile after an edit");
    assert_eq!(report.changed, 1, "an on-disk edit is drift 'changed'");
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("changed"));
    assert_eq!(
        drift(&store, &acme(), "src/other.ts").as_deref(),
        Some("current"),
        "untouched files stay current in the same pass"
    );

    fs::remove_file(path.join("src/other.ts")).expect("remove fixture");
    let report = store
        .write_codegraph(|tx| file_drift(tx, &acme(), path))
        .expect("reconcile after a delete");
    assert_eq!(report.missing, 1, "a deleted file is drift 'missing'");
    assert_eq!(drift(&store, &acme(), "src/other.ts").as_deref(), Some("missing"));

    // Re-persist the changed file: the reconcile reports current again.
    let file = changed_file(path, "src/app.ts");
    let parsed = parse(path, "src/app.ts", Lang::Ts);
    store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &parsed))
        .expect("re-persist the edited file");
    let report = store
        .write_codegraph(|tx| file_drift(tx, &acme(), path))
        .expect("reconcile after a re-index");
    assert_eq!(report.current, 1, "the re-indexed file is current again");
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("current"));

    // A path that can no longer be read as a file (here: a directory) is
    // `unknown`, never silently reported as missing or changed.
    fs::create_dir_all(path.join("src/other.ts")).expect("turn the path into a directory");
    let report = store
        .write_codegraph(|tx| file_drift(tx, &acme(), path))
        .expect("reconcile an unreadable path");
    assert_eq!(report.unknown, 1, "unreadable paths are drift 'unknown'");
    assert_eq!(drift(&store, &acme(), "src/other.ts").as_deref(), Some("unknown"));
}

// ---------------------------------------------------------------------------
// Stat gate (D13 "size/mtime → sha256") and the one-hash-pass sync
// ---------------------------------------------------------------------------

/// The stat gate: when the stored `size` AND `modified_at` still match, the
/// stored content hash is carried forward and the file is never read — and the
/// moment the stat differs, the hash is recomputed and the edit is seen.
#[test]
fn stat_gate_carries_the_stored_hash_without_reading_the_file() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    // `return 1;` and `return 2;` are the same length: the rewrite below keeps
    // the size identical, so only the stat gate can hide it.
    put(path, "src/app.ts", "export function f() {\n  return 1;\n}\n");
    let (cold, applied) = sync_once(&store, &acme(), path);
    assert_eq!(cold.to_parse.len(), 1, "a cold sync parses the file: {cold:?}");
    assert_eq!(applied.summary.files_persisted, 1, "the cold sync writes the rows");
    let stored_hash = cold.scan.files[0].content_hash.clone();
    assert_eq!(
        stored_stat(&store, &acme(), "src/app.ts").1,
        cold.scan.files[0].modified_at,
        "the cold sync recorded the stat the gate will compare next time"
    );
    let symbols_before = symbols(&store, &acme(), "src/app.ts");
    assert_eq!(symbols_before.len(), 1);

    // Rewrite the file with the same byte length, then force the STORED stat to
    // the new values while the stored hash keeps describing the old content:
    // exactly the "size and mtime unchanged" state the gate is allowed to
    // trust, and the only way to reach it deterministically in a test.
    put(path, "src/app.ts", "export function f() {\n  return 2;\n}\n");
    let disk_size = fs::metadata(path.join("src/app.ts")).expect("stat").len() as i64;
    let disk_mtime = mtime_nanos(&path.join("src/app.ts"));
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_files SET size = ?1, modified_at = ?2
                 WHERE scope_id = ?3 AND path = 'src/app.ts'",
                params![disk_size, disk_mtime, acme().to_string()],
            )?;
            Ok(())
        })
        .expect("force the stored stat to match the disk");

    let (warm, applied) = sync_once(&store, &acme(), path);
    assert_eq!(
        warm.scan.files[0].content_hash, stored_hash,
        "the gate carried the stored hash forward instead of reading the bytes"
    );
    assert_eq!(
        warm.to_parse.len(),
        0,
        "the stored hash still matches the row, so nothing is parsed: {warm:?}"
    );
    assert_eq!(applied.summary.files_skipped, 1, "the file is reported as skipped");
    assert_eq!(applied.summary.files_persisted, 0);
    assert_eq!(
        symbols(&store, &acme(), "src/app.ts"),
        symbols_before,
        "a gated file rewrites no symbol row"
    );

    // The documented trade-off is bounded: as soon as the stat differs, the
    // hash is the authority and the edit is detected.
    put(path, "src/app.ts", "export function f() {\n  return 222;\n}\n");
    let ungated = changed_file(path, "src/app.ts");
    let (edited, applied) = sync_once(&store, &acme(), path);
    assert_eq!(
        edited.scan.files[0].content_hash, ungated.content_hash,
        "a changed stat is re-hashed (the gated scan agrees with a full read)"
    );
    assert_ne!(
        edited.scan.files[0].content_hash, stored_hash,
        "the real edit is detected"
    );
    assert_eq!(edited.to_parse.len(), 1, "the edited file is parsed again: {edited:?}");
    assert_eq!(applied.summary.files_persisted, 1, "its rows are rewritten");
}

/// `modified_at` is persisted on the file row (the next run's gate input) and
/// is the file's mtime in nanoseconds since the Unix epoch.
#[test]
fn modified_at_is_persisted_on_the_file_row() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(path, "src/app.ts", "export function f() { return 1; }\n");

    let (plan, _applied) = sync_once(&store, &acme(), path);
    let scanned = plan.scan.files[0].modified_at.expect("the scan records the mtime");
    assert_eq!(
        scanned,
        mtime_nanos(&path.join("src/app.ts")),
        "the scan reports the mtime in nanoseconds since the epoch"
    );
    let (size, stored) = stored_stat(&store, &acme(), "src/app.ts");
    assert_eq!(stored, Some(scanned), "the scan's mtime is persisted on the file row");
    assert_eq!(
        size,
        fs::metadata(path.join("src/app.ts")).expect("stat").len() as i64,
        "the stored size is the raw byte length"
    );
}

/// The drift reconcile uses the hashes the scan already computed instead of
/// re-reading the tree: a scan hash that differs from the stored one is
/// `changed`, one that matches is `current`, and a stored row the scan did not
/// see is `missing` — all without a second hash pass.
#[test]
fn drift_uses_the_scan_hashes_without_re_hashing_the_tree() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(path, "src/app.ts", "export function f() { return 1; }\n");
    let (plan, _applied) = sync_once(&store, &acme(), path);
    let scanned = plan.scan.files[0].clone();

    // The bytes on disk no longer match the stored hash, but this run's scan
    // says they do: a reconcile that re-read the file would answer `changed`.
    put(path, "src/app.ts", "export function f() { return 999; }\n");
    let report = store
        .write_codegraph(|tx| apply_drift(tx, &acme(), path, std::slice::from_ref(&scanned)))
        .expect("reconcile from the scan hashes");
    assert_eq!(report.current, 1, "the scan's hash is the verdict: {report:?}");
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("current"));

    // The other direction: a scan hash that differs from the stored one is
    // `changed` while the disk still holds the indexed bytes.
    let differing = vec![ChangedFile {
        content_hash: "0".repeat(64),
        ..scanned.clone()
    }];
    let report = store
        .write_codegraph(|tx| apply_drift(tx, &acme(), path, &differing))
        .expect("reconcile a differing scan hash");
    assert_eq!(report.changed, 1, "a differing hash is drift 'changed': {report:?}");
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("changed"));

    // A stored row the scan did not see and that is gone from disk is `missing`:
    // the scan's absence is the delete evidence, so no extra read is needed.
    fs::remove_file(path.join("src/app.ts")).expect("remove the fixture");
    let report = store
        .write_codegraph(|tx| apply_drift(tx, &acme(), path, &[]))
        .expect("reconcile an unseen stored row");
    assert_eq!(report.missing, 1, "a stored row absent from the scan is 'missing': {report:?}");
    assert_eq!(drift(&store, &acme(), "src/app.ts").as_deref(), Some("missing"));
}

/// A stored parse failure is retried, the successful re-parse clears
/// `mq_files.errors`, and the retry then converges: the next sync does not
/// parse the file again.
#[test]
fn a_successful_reparse_clears_the_error_count_and_converges() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(path, "src/app.ts", "export function f() { return 1; }\n");
    let (cold, applied) = sync_once(&store, &acme(), path);
    assert_eq!(cold.to_parse.len(), 1);
    assert_eq!(applied.summary.files_persisted, 1);
    assert_eq!(stored_errors(&store, &acme(), "src/app.ts"), 0);

    // A row that failed last time must not be trusted as exact.
    store
        .write(|tx| {
            tx.execute("UPDATE mq_files SET errors = 3 WHERE path = 'src/app.ts'", [])?;
            Ok(())
        })
        .expect("seed a stored parse failure");

    let (retried, applied) = sync_once(&store, &acme(), path);
    assert_eq!(
        retried.to_parse.len(),
        1,
        "a stored parse failure is retried even when the hash matches: {retried:?}"
    );
    assert_eq!(
        applied.summary.files_persisted, 1,
        "the successful re-parse writes the file row instead of skipping it"
    );
    assert_eq!(
        stored_errors(&store, &acme(), "src/app.ts"),
        0,
        "the successful re-parse clears the stored error count"
    );
    assert_eq!(symbols(&store, &acme(), "src/app.ts").len(), 1, "the fresh symbol row is kept");

    // Convergence: the retry no longer loops, because the counter is gone.
    let (converged, applied) = sync_once(&store, &acme(), path);
    assert_eq!(
        converged.to_parse.len(),
        0,
        "a second sync does NOT re-parse the recovered file: {converged:?}"
    );
    assert_eq!(applied.summary.files_skipped, 1);
    assert_eq!(applied.summary.files_persisted, 0);
}

// ---------------------------------------------------------------------------
// Rename-tolerant identity (D13)
// ---------------------------------------------------------------------------

/// The same declaration (same `qualified_name` + `body_hash`) moved to another
/// line keeps its row id: line/column are metadata, never identity.
#[test]
fn rename_tolerant_identity_reuses_the_row_when_the_body_moves() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(
        path,
        "src/app.ts",
        "export function stable() {\n  return 42;\n}\n",
    );
    persist_one(&store, &acme(), path, "src/app.ts", Lang::Ts);
    let before = symbols(&store, &acme(), "src/app.ts");
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].start_line, 1);

    put(
        path,
        "src/app.ts",
        "\n\n\n\n\nexport function stable() {\n  return 42;\n}\n",
    );
    let file = changed_file(path, "src/app.ts");
    let parsed = parse(path, "src/app.ts", Lang::Ts);
    let outcome = store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &parsed))
        .expect("re-persist the moved declaration");
    assert_eq!(outcome.reused, 1, "the moved declaration reuses its identity");
    assert_eq!(outcome.symbols_written, 0, "no new symbol row is needed");

    let after = symbols(&store, &acme(), "src/app.ts");
    assert_eq!(after.len(), 1);
    assert_eq!(
        after[0].id, before[0].id,
        "identity is (qualified_name, body_hash): the row id survives the move"
    );
    assert_eq!(
        after[0].body_hash, before[0].body_hash,
        "the body hash is unchanged by the move"
    );
    assert_eq!(after[0].start_line, 6, "line and column are refreshed metadata");
}

// ---------------------------------------------------------------------------
// Result caps (D13)
// ---------------------------------------------------------------------------

/// Caps reject honestly before writing anything: no partial rows survive a
/// rejected sync, and the typed errors carry the observed count and the cap.
#[test]
fn caps_reject_honestly_without_partial_rows() {
    let (_dir, store) = open_store();
    let parsed = |symbols: Vec<ParsedSymbol>, imports: Vec<ParsedImport>| ParsedFile {
        symbols,
        imports,
        errors_count: 0,
    };
    let symbol = |i: usize| ParsedSymbol {
        kind: SymbolKind::Function,
        name: format!("f{i}"),
        qualified_name: format!("f{i}"),
        body_hash: format!("{:064x}", i),
        start_line: i as i64 + 1,
        end_line: i as i64 + 1,
        start_col: 0,
        end_col: 1,
        docstring: None,
        signature: None,
        visibility: Visibility::Public,
        is_exported: false,
    };
    let import = |i: usize| ParsedImport {
        ref_kind: "import",
        ref_name: format!("./m{i}"),
        ref_qualifier: None,
        from_line: i as i64 + 1,
        from_col: 0,
    };
    let file = ChangedFile {
        path: "src/big.ts".to_owned(),
        size: 10,
        content_hash: "hash-big".to_owned(),
        modified_at: None,
    };

    let over_symbols = parsed(
        (0..=MAX_SYMBOLS_PER_FILE).map(symbol).collect(),
        Vec::new(),
    );
    let error = store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &over_symbols))
        .expect_err("501 symbols over the cap is rejected");
    assert!(
        matches!(
            error,
            CodeGraphError::TooManySymbols { count, cap, .. }
                if count == MAX_SYMBOLS_PER_FILE + 1 && cap == MAX_SYMBOLS_PER_FILE
        ),
        "the cap error is typed and carries the observed count and the cap: {error}"
    );
    assert_eq!(count(&store, "mq_code_symbols"), 0, "a capped file writes no symbol rows");
    assert_eq!(count(&store, "mq_files"), 0, "a capped file writes no file row");

    let over_refs = parsed(
        vec![symbol(0)],
        (0..=MAX_UNRESOLVED_PER_FILE).map(import).collect(),
    );
    let error = store
        .write_codegraph(|tx| persist(tx, &acme(), &file, &over_refs))
        .expect_err("2001 unresolved refs over the cap is rejected");
    assert!(
        matches!(error, CodeGraphError::TooManyUnresolvedRefs { .. }),
        "the ref cap error is typed: {error}"
    );
    assert_eq!(count(&store, "mq_unresolved_refs"), 0, "a capped file writes no ref rows");
    assert_eq!(count(&store, "mq_files"), 0, "a capped file writes no file row");

    let too_many_files: Vec<ChangedFile> = (0..=MAX_FILES_PER_SYNC)
        .map(|i| ChangedFile {
            path: format!("src/f{i}.ts"),
            size: 0,
            content_hash: String::new(),
            modified_at: None,
        })
        .collect();
    let error = store
        .write_codegraph(|tx| persist_batch(tx, &temp_root(), &acme(), &too_many_files))
        .expect_err("a batch over the file cap is rejected");
    assert!(
        matches!(error, CodeGraphError::TooManyFiles { count, cap }
            if count == MAX_FILES_PER_SYNC + 1 && cap == MAX_FILES_PER_SYNC),
        "the file cap error is typed: {error}"
    );
    assert_eq!(count(&store, "mq_files"), 0, "a rejected batch writes nothing");
}

/// A scratch root for the batch-cap check (the cap fires before any read).
fn temp_root() -> PathBuf {
    std::env::temp_dir()
}

// ---------------------------------------------------------------------------
// TSX + JavaScript grammars
// ---------------------------------------------------------------------------

/// TSX: declarations returning JSX are `component`s, and the export flag comes
/// from the `export` statement rather than from the name.
#[test]
fn tsx_detects_components_and_export_flags() {
    let root = scratch();
    let path = root.path();
    put(
        path,
        "src/ui.tsx",
        "export function Card({ title }: { title: string }) {\n  return <section>{title}</section>;\n}\n\nconst Badge = () => <span>new</span>;\n\nexport const Helper = (n: number) => n * 2;\n",
    );
    let parsed = parse(path, "src/ui.tsx", Lang::Tsx);
    assert_eq!(parsed.errors_count, 0);

    let card = parsed
        .symbols
        .iter()
        .find(|symbol| symbol.name == "Card")
        .expect("Card is a symbol");
    assert_eq!(card.kind, SymbolKind::Component, "a JSX-returning declaration is a component");
    assert!(card.is_exported, "the export statement sets is_exported");

    let badge = parsed
        .symbols
        .iter()
        .find(|symbol| symbol.name == "Badge")
        .expect("Badge is a symbol");
    assert_eq!(badge.kind, SymbolKind::Component, "an arrow component is a component too");
    assert!(!badge.is_exported, "a non-exported declaration keeps is_exported = 0");
    assert_eq!(badge.start_line, 5);

    let helper = parsed
        .symbols
        .iter()
        .find(|symbol| symbol.name == "Helper")
        .expect("Helper is a symbol");
    assert_eq!(
        helper.kind,
        SymbolKind::Function,
        "an exported arrow without JSX stays a function"
    );
    assert!(helper.is_exported);
}

/// `.mjs` parses through the JavaScript grammar; an extension outside the
/// allow-list is never scanned and therefore creates no rows.
#[test]
fn mjs_uses_the_javascript_grammar_and_unknown_extensions_write_nothing() {
    let (_dir, store) = open_store();
    let root = scratch();
    let path = root.path();
    put(
        path,
        "src/mod.mjs",
        "// plain module\nexport function mjsFn(a) {\n  return a;\n}\n\nexport class Box {\n  field = 1;\n  method() {}\n}\n",
    );
    put(path, "src/styles.css", ".a { color: red }\n");

    assert_eq!(Lang::from_path(Path::new("src/mod.mjs")), Some(Lang::Js));
    assert_eq!(Lang::from_path(Path::new("src/styles.css")), None);
    assert_eq!(
        Lang::from_path(Path::new("src/view.tsx")),
        Some(Lang::Tsx),
        "TSX gets the JSX-capable grammar"
    );

    let scanned = scan(path);
    assert_eq!(
        scanned.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(),
        vec!["src/mod.mjs"],
        "the CSS file is not an indexable source file"
    );

    let parsed = persist_one(&store, &acme(), path, "src/mod.mjs", Lang::Js);
    assert_eq!(parsed.errors_count, 0, "the JavaScript grammar parses the module cleanly");
    let names: Vec<&str> = parsed
        .symbols
        .iter()
        .map(|symbol| symbol.qualified_name.as_str())
        .collect();
    assert!(names.contains(&"mjsFn"), "export function via the JS grammar: {names:?}");
    assert!(names.contains(&"Box"), "class declaration via the JS grammar: {names:?}");
    assert!(names.contains(&"Box.method"), "class method via the JS grammar: {names:?}");

    assert_eq!(symbols(&store, &acme(), "src/styles.css").len(), 0);
    let css_rows = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_files WHERE path LIKE '%.css'",
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .expect("count css rows");
    assert_eq!(css_rows, 0, "an ignored extension creates no rows at all");
}

// ---------------------------------------------------------------------------
// Migration 018 — extractor identity and re-parse invalidation (round v1.7.0,
// T1 [S2,S5]; odd/tasks/v17-integrity-measure.md S2)
// ---------------------------------------------------------------------------

/// The extractor identity one stored file records, as the database renders it:
/// `(parser_id, grammar_revision, extractor_version)`.
fn stored_identity(store: &Store, scope: &ScopeId, path: &str) -> (String, String, String) {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT parser_id, grammar_revision, extractor_version
                   FROM mq_files WHERE scope_id = ?1 AND path = ?2",
                params![scope.to_string(), path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
        })
        .expect("read the stored extractor identity")
}

/// Version of one crate as the workspace's own `Cargo.lock` pins it.
///
/// The test reads the lockfile instead of trusting a constant the production
/// code declares: the shipped `grammar_revision` is only honest if it names the
/// grammar version this binary was actually built against, and the lockfile is
/// that fact's single source.
fn locked_grammar_revision(crate_name: &str) -> String {
    let lock = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock"),
    )
    .expect("the workspace Cargo.lock");
    let mut name: Option<String> = None;
    for line in lock.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("name = ") {
            name = Some(rest.trim_matches('"').to_owned());
        } else if let Some(rest) = line.strip_prefix("version = ")
            && name.as_deref() == Some(crate_name)
        {
            return rest.trim_matches('"').to_owned();
        }
    }
    panic!("Cargo.lock has no package {crate_name:?}");
}

/// T1/S2: every indexed file records the extractor identity that produced its
/// symbols — the parser, the grammar revision (the version the workspace locks)
/// and the extractor's own rule revision.
#[test]
fn migration_018_records_the_extractor_identity_of_every_file() {
    let (_dir, store) = open_store();
    let root = scratch();
    put(
        root.path(),
        "src/app.ts",
        "export function f() {\n  return 1;\n}\n",
    );
    put(root.path(), "src/main.rs", "pub fn g() -> i32 { 1 }\n");
    let (_plan, applied) = sync_once(&store, &acme(), root.path());
    assert_eq!(applied.summary.files_persisted, 2, "both packs indexed a file");

    assert_eq!(
        store.schema_version().expect("schema version"),
        21,
        "migration 019 is the latest applied version"
    );
    assert_eq!(
        stored_identity(&store, &acme(), "src/app.ts"),
        (
            "tree-sitter-typescript".to_owned(),
            locked_grammar_revision("tree-sitter-typescript"),
            "1".to_owned()
        ),
        "the anchor pack's identity is the grammar the lockfile pins"
    );
    assert_eq!(
        stored_identity(&store, &acme(), "src/main.rs"),
        (
            "tree-sitter-rust".to_owned(),
            locked_grammar_revision("tree-sitter-rust"),
            "1".to_owned()
        ),
        "each pack declares its own parser"
    );
}

/// T1/S2 (Mejora 24 acceptance): a row written before migration 018 is
/// `legacy/unknown`, never silently "current" — the schema default is what an
/// old row takes, and nothing in the sync path guesses an identity for it.
#[test]
fn migration_018_defaults_existing_rows_to_legacy_unknown() {
    let (_dir, store) = open_store();
    // A row of the pre-018 shape: every NOT NULL column of 005/010 present, the
    // three identity columns omitted exactly like a migrated row.
    let scope = acme();
    store
        .write(|tx| {
            engine::store::scope_bindings::ensure_scope(tx, &scope)?;
            tx.execute(
                "INSERT INTO mq_files (scope_id, path, content_hash, language, size)
                 VALUES (?1, 'src/old.ts', 'deadbeef', 'ts', 3)",
                params![scope.to_string()],
            )?;
            Ok(())
        })
        .expect("insert a pre-018 file row");

    assert_eq!(
        stored_identity(&store, &scope, "src/old.ts"),
        (
            "legacy/unknown".to_owned(),
            "legacy/unknown".to_owned(),
            "legacy/unknown".to_owned()
        ),
        "a migrated row says it is legacy instead of claiming a current parse"
    );
}

/// T1/S2: the identity mismatch is the invalidation rule. An unchanged file
/// (same bytes, same stat, same content hash) whose stored identity is not the
/// running extractor's is re-parsed, and the rewrite reuses every symbol body
/// (identity is `(qualified_name, body_hash)`) while recording the new
/// identity. PRESERVE: an unchanged identity keeps the warm-sync gate skipping.
#[test]
fn changed_extractor_identity_reparses_an_unchanged_file() {
    let (_dir, store) = open_store();
    let root = scratch();
    put(
        root.path(),
        "src/app.ts",
        "export function f() {\n  return 1;\n}\n",
    );
    let (cold, applied) = sync_once(&store, &acme(), root.path());
    assert_eq!(cold.to_parse.len(), 1, "a cold sync parses the file");
    assert_eq!(applied.summary.files_persisted, 1);
    let symbols_before = symbols(&store, &acme(), "src/app.ts");

    // PRESERVE (warm-sync stat gate): same content, same identity ⇒ skipped.
    let (warm, applied) = sync_once(&store, &acme(), root.path());
    assert_eq!(
        warm.to_parse.len(),
        0,
        "an unchanged identity is still skipped: {warm:?}"
    );
    assert_eq!(applied.summary.files_skipped, 1);
    assert_eq!(applied.summary.files_persisted, 0);

    // The running extractor moves to a revision this row never saw. The file's
    // bytes, size and mtime are untouched — nothing content-based can notice.
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_files SET extractor_version = '0'
                 WHERE scope_id = ?1 AND path = 'src/app.ts'",
                params![acme().to_string()],
            )
        })
        .expect("move the stored extractor revision back");

    let (moved, applied) = sync_once(&store, &acme(), root.path());
    assert_eq!(
        moved.to_parse.len(),
        1,
        "an identity mismatch marks the file stale even when the content hash and stat match: {moved:?}"
    );
    assert_eq!(applied.summary.files_persisted, 1, "the file is re-parsed and rewritten");
    assert_eq!(applied.summary.files_skipped, 0);
    assert_eq!(
        stored_identity(&store, &acme(), "src/app.ts").2,
        "1",
        "the re-parse records the running extractor's revision"
    );
    let symbols_after = symbols(&store, &acme(), "src/app.ts");
    assert_eq!(
        symbols_after.iter().map(|row| row.id).collect::<Vec<_>>(),
        symbols_before.iter().map(|row| row.id).collect::<Vec<_>>(),
        "the unchanged bodies are reused by (qualified_name, body_hash), so the rows keep their ids"
    );
    assert_eq!(
        symbols_after
            .iter()
            .map(|row| row.body_hash.clone())
            .collect::<Vec<_>>(),
        symbols_before
            .iter()
            .map(|row| row.body_hash.clone())
            .collect::<Vec<_>>(),
        "a re-parse under a new identity re-derives the same bodies"
    );

    // Convergence: once the stored identity is current the file is skipped
    // again, so a moved revision costs exactly one re-parse.
    let (converged, applied) = sync_once(&store, &acme(), root.path());
    assert_eq!(
        converged.to_parse.len(),
        0,
        "a matching identity converges back to the warm path: {converged:?}"
    );
    assert_eq!(applied.summary.files_skipped, 1);
}

/// T1/S2: the `legacy/unknown` rows of a migrated database are re-parsed on the
/// first sync that sees them — the same mismatch rule, with the state the
/// migration itself writes.
#[test]
fn legacy_rows_are_reparsed_on_the_first_sync_that_sees_them() {
    let (_dir, store) = open_store();
    let root = scratch();
    put(
        root.path(),
        "src/app.ts",
        "export function f() {\n  return 1;\n}\n",
    );
    sync_once(&store, &acme(), root.path());
    store
        .write(|tx| {
            tx.execute(
                "UPDATE mq_files
                    SET parser_id = 'legacy/unknown',
                        grammar_revision = 'legacy/unknown',
                        extractor_version = 'legacy/unknown'
                  WHERE scope_id = ?1",
                params![acme().to_string()],
            )
        })
        .expect("put the row in the state migration 018 leaves an old row in");

    let (plan, applied) = sync_once(&store, &acme(), root.path());
    assert_eq!(
        plan.to_parse.len(),
        1,
        "a legacy row is not provably current, so it is parsed: {plan:?}"
    );
    assert_eq!(applied.summary.files_persisted, 1);
    assert_eq!(
        stored_identity(&store, &acme(), "src/app.ts").0,
        "tree-sitter-typescript",
        "the re-parse replaces the placeholder with the real parser identity"
    );
}
