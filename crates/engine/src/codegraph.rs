//! Code-graph anchor — F3a, task T5 [S11,S15] (decisions D13, D14; D8: no ML
//! anywhere).
//!
//! Scope of this module (the v1 *anchor pack*): filesystem-first discovery and
//! content hashing of TypeScript/TSX/JavaScript sources, a tree-sitter parse of
//! each file into declarations (`mq_code_symbols`) plus deferred import refs
//! (`mq_unresolved_refs`), the per-file write path with content-hash churn
//! detection, and the `fileDrift` reconcile. Nothing here resolves an import
//! or draws an edge — resolution is deferred (D13).
//!
//! Round v1.8.0 (task T1 [S3,S4,S7]) adds the resolution pass over the pending
//! queue: [`resolution::plan_resolution`] decides, per ecosystem's own rules,
//! whether a ref is resolved / external / ambiguous / failed, and
//! [`resolution::apply_resolution`] writes that verdict — code-ref state only,
//! never a bridge edge (D24-H3). See the module docs for the four states, the
//! per-ecosystem providers, and the resolver identity that makes a rule change
//! re-resolve without re-parsing.
//!
//! Task T6 (F3b/c) adds the remaining D14 language packs beside the anchor:
//! [`langs`] holds the shared extraction state ([`Pack`], canonical body,
//! comments/docstrings, qualified names) plus one extractor per pack — Rust,
//! Go, Python (Cargo feature `pack-b`) and C/C++, Java, C#, Ruby, PHP
//! (`pack-c`). The anchor's TS/TSX/JS walker stays in this module and is never
//! feature-gated. Each pack's conventions (kinds, separators, visibility) are
//! documented in its own module.
//!
//! Contracts
//! - **Filesystem-first change detection** (D13): [`scan_changed_files`] walks
//!   the tree and hashes file bytes. `git status` is never consulted, so the
//!   code graph stays correct for untracked, ignored or generated trees.
//!   `(size, mtime)` is a cheap pre-filter in front of that hash, never a
//!   replacement for it: [`scan_changed_files_with_stored`] carries the stored
//!   hash forward only when both stat values still match, and the trade-off it
//!   accepts — a content change that preserves both is invisible until either
//!   changes — is documented on that function. One sync is one hash pass:
//!   [`plan_sync`] produces the batch (and the churn verdict) and
//!   [`apply_sync`] reconciles drift from those same hashes, so no caller has
//!   to hash the tree twice.
//! - **Deferred resolution** (D13): an import is stored as a `pending`
//!   `mq_unresolved_refs` row (`attempts = 0`, `last_attempted_at = NULL`).
//!   Resolving it to a target file/symbol happens in a later pass; the anchor
//!   pack never guesses a target.
//! - **Rename-tolerant identity** (D13): a symbol's identity is
//!   `(qualified_name, body_hash)` — never its position. Moving a declaration
//!   to another line keeps its row (line/column are refreshed metadata), and a
//!   rename without a body change stays linkable through the same hash. The
//!   review queue's `rename_merge` candidate kind (T3) is the human path for a
//!   rename *with* a body change.
//! - **Canonical body text** (D13 identity rule, documented here because it is
//!   the hash's contract): the body bytes come from the AST node span (the
//!   declaration's `body` child when it has one, otherwise the declaration
//!   itself). Comments are excluded — a line whose only content is a comment
//!   disappears, and every line's trailing whitespace is trimmed. Everything
//!   else counts, including the whitespace *inside* the body (indentation and
//!   spacing changes are edits, not noise).
//! - **Result caps** (D13 result caps, cited from the codegraph review):
//!   [`MAX_SYMBOLS_PER_FILE`], [`MAX_UNRESOLVED_PER_FILE`],
//!   [`MAX_FILES_PER_SYNC`]. A capped input is rejected with a typed error
//!   *before* the first row is written, so a rejected file never leaves a
//!   partial graph.
//! - **Drift vocabulary** (D13 `fileDrift`, cited from the codegraph review):
//!   `current` / `changed` / `missing` / `unknown`. `unknown` means "the path
//!   exists but cannot be read as a file" (permissions, a directory at that
//!   path) — never folded into `missing`, because a stale row must not look
//!   deleted (S9/D25: freshness never deletes).
//!
//! Every helper takes `&rusqlite::Connection`, so it composes inside
//! [`crate::store::Store::write_codegraph`] (a `Transaction` derefs to the
//! connection) and keeps the one-writer `BEGIN IMMEDIATE` discipline (D18).
//!
//! Grammar packs (D14) are selected lazily by [`Lang`]: a parser is only
//! instantiated when a file of that language is parsed, so adding a pack never
//! loads another grammar's tables. A pack whose Cargo feature is off is not
//! recognized at all — see the [`langs`] docs for the lean-build command.
//!
//! Symbol scope: declarations are extracted from the module, namespace, type
//! and class containers. Function bodies are leaves — locals and parameters are
//! not navigable code-graph nodes (they are not addressable across files, and
//! the D13 caps count declarations).
//!
//! RED STEP (done): the API shapes below first shipped as stubs returning
//! `rusqlite::Error::InvalidQuery` / empty values; `tests/codegraph.rs` then
//! observed 0/12 passing (schema_version 4 ≠ 5 plus the stub errors) before
//! these implementations landed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};
use tree_sitter::{Node, Parser, Tree};

mod langs;

pub mod resolution;

pub use crate::codegraph::langs::Lang;
use crate::codegraph::langs::{ANONYMOUS, Pack, body_of, collect_comments, unquote};
use crate::scope::sha256;
use crate::scope::ScopeId;
use crate::store::scope_bindings::ensure_scope;

/// Directory names never descended into, at any depth (D13: vendored/build
/// output is not project source). Callers may extend the set per scan with the
/// `overrides` argument of [`scan_changed_files`].
pub const DEFAULT_EXCLUDE_DIRS: &[&str] = &[
    "target",
    "dist",
    "node_modules",
    ".git",
    "vendor",
    "venv",
    "__pycache__",
    "caches",
];

/// D13 result cap: symbols stored per file. A file above the cap is rejected
/// whole ([`CodeGraphError::TooManySymbols`]) — never silently truncated.
pub const MAX_SYMBOLS_PER_FILE: usize = 5000;

/// D13 result cap: deferred import refs stored per file.
pub const MAX_UNRESOLVED_PER_FILE: usize = 2000;

/// D13 result cap: files one [`persist_batch`] sync may index.
pub const MAX_FILES_PER_SYNC: usize = 10000;

/// Revision of this crate's **extraction rules** (migration 018, round v1.7.0
/// T1 [S2]): the third dimension of a parse's identity, beside the parser and
/// its grammar ([`ParserIdentity`]).
///
/// Bump it — by hand, in the same commit — whenever a pack's OUTPUT changes
/// without its grammar moving: a new symbol kind, a different qualified name, a
/// change to the canonical body text or to the deferred-import rules. That bump
/// is what invalidates every stored file of this scope on the next sync, which
/// is exactly what it is for; a grammar or crate version bump is NOT this
/// column's business (the grammar revision already covers it, and a release
/// that changes no rule must not force a re-parse).
pub const EXTRACTOR_VERSION: &str = "1";

/// The identity of a row no extractor of this build produced: what migration
/// 018 backfills into a file indexed before it (Mejora 24: migrated rows say
/// `legacy/unknown` instead of falsely reading as current).
pub const LEGACY_IDENTITY: &str = "legacy/unknown";

/// The extractor identity that produced a file's symbols (migration 018).
///
/// Three dimensions, each answering a different question, all immutable for one
/// parse: [`parser_id`](ParserIdentity::parser_id) (which parser read the
/// grammar), [`grammar_revision`](ParserIdentity::grammar_revision) (which
/// version of those grammar tables) and
/// [`extractor_version`](ParserIdentity::extractor_version) (which revision of
/// our own rules named and hashed what the parse produced).
///
/// The sync rule is the comparison: a stored identity equal to the running one
/// proves the stored symbols were produced by this build; any difference — a
/// moved reinterpretation of the same bytes — marks the file stale and the next
/// sync re-parses it, content hash and stat notwithstanding. [`LEGACY_IDENTITY`]
/// is what every pre-018 row holds, so it matches nothing and is always
/// re-parsed.
///
/// The per-pack literals live with the packs ([`Lang::parser_id`],
/// [`Lang::grammar_revision`]); this type only assembles them, so no caller can
/// invent an identity its parser does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParserIdentity {
    /// The parser that read the grammar (the tree-sitter grammar crate).
    pub parser_id: String,
    /// The version of that crate's grammar tables.
    pub grammar_revision: String,
    /// [`EXTRACTOR_VERSION`]: the revision of this crate's extraction rules.
    pub extractor_version: String,
}

impl ParserIdentity {
    /// The identity [`parse_file`]'s output is recorded under: this build's
    /// rules over `lang`'s declared grammar.
    pub fn current(lang: Lang) -> ParserIdentity {
        ParserIdentity {
            parser_id: lang.parser_id().to_owned(),
            grammar_revision: lang.grammar_revision().to_owned(),
            extractor_version: EXTRACTOR_VERSION.to_owned(),
        }
    }

    /// The identity of one repo-relative path: the current one when a pack
    /// claims the extension, [`LEGACY_IDENTITY`] when none does (a path the scan
    /// never yields; keeping this total is what lets the comparison in
    /// [`persist`] have no `unwrap`).
    pub fn for_path(path: &str) -> ParserIdentity {
        match Lang::from_path(Path::new(path)) {
            Some(lang) => ParserIdentity::current(lang),
            None => ParserIdentity::legacy(),
        }
    }

    /// The pre-018 identity: nothing this build produced.
    pub fn legacy() -> ParserIdentity {
        ParserIdentity {
            parser_id: LEGACY_IDENTITY.to_owned(),
            grammar_revision: LEGACY_IDENTITY.to_owned(),
            extractor_version: LEGACY_IDENTITY.to_owned(),
        }
    }
}

/// Deterministic code-graph failure (no guessing, fail closed).
#[derive(Debug, thiserror::Error)]
pub enum CodeGraphError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("store: {0}")]
    Store(#[from] crate::store::StoreError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("tree-sitter: {0}")]
    Parser(String),
    #[error(
        "file {path} has {count} symbols, over the cap of {cap} (MAX_SYMBOLS_PER_FILE, D13 result caps)"
    )]
    TooManySymbols {
        path: String,
        count: usize,
        cap: usize,
    },
    #[error(
        "file {path} has {count} unresolved refs, over the cap of {cap} (MAX_UNRESOLVED_PER_FILE, D13 result caps)"
    )]
    TooManyUnresolvedRefs {
        path: String,
        count: usize,
        cap: usize,
    },
    #[error("sync of {count} files is over the cap of {cap} (MAX_FILES_PER_SYNC, D13 result caps)")]
    TooManyFiles { count: usize, cap: usize },
}

// `Lang` is re-exported from the shared pack layer (`langs`), which owns the
// anchor grammars together with every T6 pack and their feature gates.

/// Frozen v1 symbol-kind vocabulary the packs produce (migration 005 CHECK
/// list). `struct`, `trait` and `module` join the anchor's kinds for the T6
/// packs; the DDL already carries them, so no migration is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Interface,
    Trait,
    Enum,
    TypeAlias,
    Variable,
    Constant,
    Namespace,
    Module,
    Field,
    Property,
    Component,
}

impl SymbolKind {
    /// Database literal of the kind (migration 005 CHECK vocabulary).
    pub fn as_str(self) -> &'static str {
        match self {
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Class => "class",
            SymbolKind::Struct => "struct",
            SymbolKind::Interface => "interface",
            SymbolKind::Trait => "trait",
            SymbolKind::Enum => "enum",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Variable => "variable",
            SymbolKind::Constant => "constant",
            SymbolKind::Namespace => "namespace",
            SymbolKind::Module => "module",
            SymbolKind::Field => "field",
            SymbolKind::Property => "property",
            SymbolKind::Component => "component",
        }
    }
}

/// Declared-visibility of a symbol; TS/JS default is [`Visibility::Public`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Public,
    Protected,
    Private,
}

impl Visibility {
    /// Database literal of the visibility.
    pub fn as_str(self) -> &'static str {
        match self {
            Visibility::Public => "public",
            Visibility::Protected => "protected",
            Visibility::Private => "private",
        }
    }
}

/// One declaration extracted from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSymbol {
    pub kind: SymbolKind,
    pub name: String,
    /// Container-qualified name (`Foo.bar`), or `<relpath>::<name>` when the
    /// declaration has no name/container anchor at all.
    pub qualified_name: String,
    /// sha256 of the canonical body text (see the module docs).
    pub body_hash: String,
    /// 1-based first line.
    pub start_line: i64,
    /// 1-based last line.
    pub end_line: i64,
    /// 0-based byte column of the declaration start.
    pub start_col: i64,
    /// 0-based byte column just past the declaration end.
    pub end_col: i64,
    pub docstring: Option<String>,
    pub signature: Option<String>,
    pub visibility: Visibility,
    pub is_exported: bool,
}

/// One deferred import reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedImport {
    /// Ref kind literal — always `"import"` for the anchor pack (migration 005
    /// CHECK vocabulary: `import` / `symbol` / `type`).
    pub ref_kind: &'static str,
    /// The module specifier that must be resolved (`./util`, `react`).
    pub ref_name: String,
    /// The imported binding (`useState`), or `None` for a side-effect import.
    pub ref_qualifier: Option<String>,
    /// 1-based line of the module specifier.
    pub from_line: i64,
    /// 0-based byte column of the module specifier.
    pub from_col: i64,
}

/// Everything the anchor pack extracts from one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFile {
    pub symbols: Vec<ParsedSymbol>,
    pub imports: Vec<ParsedImport>,
    /// ERROR/MISSING node count of the parse (stored in `mq_files.errors`).
    pub errors_count: i64,
}

/// One indexed file as discovery sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// Repo-relative path, `/`-separated (the `mq_files.path` identity).
    pub path: String,
    /// Raw byte length.
    pub size: i64,
    /// sha256 hex of the raw bytes (drift detection, never mtime).
    pub content_hash: String,
    /// Modification time in nanoseconds since the Unix epoch: the stat gate's
    /// comparison value on the next run. `None` when the platform cannot
    /// report one (or the timestamp precedes the epoch).
    pub modified_at: Option<i64>,
}

/// One stored `mq_files` row as the planning step reads it: the stat gate's
/// comparison values plus the churn verdict's inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub path: String,
    /// Raw byte length recorded by the last index of this file.
    pub size: i64,
    /// mtime in nanoseconds since the Unix epoch (`None` when never recorded).
    pub modified_at: Option<i64>,
    pub content_hash: String,
    pub drift: String,
    pub errors: i64,
    /// The extractor identity the stored symbols were produced under (migration
    /// 018). A row predating it holds [`LEGACY_IDENTITY`].
    pub identity: ParserIdentity,
}

/// Result of one tree scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOutcome {
    pub files: Vec<ChangedFile>,
    /// Entries skipped because they could not be read (reported, never fatal).
    pub unreadable: usize,
}

/// Result of one file write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistOutcome {
    pub file_id: i64,
    /// Symbol rows inserted.
    pub symbols_written: i64,
    /// Deferred ref rows inserted.
    pub unresolved_written: i64,
    /// Symbol rows reused by `(qualified_name, body_hash)` (rename tolerance).
    pub reused: i64,
    /// True when the content hash and drift said "nothing to do".
    pub skipped: bool,
}

/// Result of one batch sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncSummary {
    pub files_persisted: usize,
    pub files_skipped: usize,
    pub symbols: i64,
    pub unresolved: i64,
}

/// One sync run as the engine decided it *before* any file was parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPlan {
    /// The scan batch: every indexable file in scope with this run's hash.
    pub scan: ScanOutcome,
    /// Files whose stored rows are not provably exact, in scan order.
    pub to_parse: Vec<ChangedFile>,
    /// Files the churn check proved exact (never parsed).
    pub files_skipped: usize,
    /// The `paths` prefixes this plan applied to the file phase, normalized by
    /// the caller. `None` is a whole-repo plan; the same filter bounds the drift
    /// reconcile inside [`apply_sync`], so a subset run never re-verdicts a
    /// stored row outside its subset.
    pub paths: Option<Vec<String>>,
    /// The repo-relative paths of the whole scan batch, before the filter, in
    /// scan order: what git attribution runs on, so a subset sync attributes
    /// the same paths a whole-repo sync would (the filter bounds the file phase
    /// only). Their count is the "M files" a caller reports. Equal to
    /// `scan.files`' paths without a filter.
    pub scan_paths: Vec<String>,
}

/// Result of applying one [`SyncPlan`]: the summary, the drift reconcile and
/// the span the caller reports as `drift_ms` (measured around the reconcile
/// itself, so it stays a real measurement of the now stat-only drift instead of
/// a share of the apply transaction).
#[derive(Debug, Clone, PartialEq)]
pub struct SyncApplied {
    pub summary: SyncSummary,
    pub drift: DriftReport,
    /// Wall time of the drift reconcile itself.
    pub drift_time: Duration,
}

/// Per-state counts of one `fileDrift` reconcile pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriftReport {
    pub current: i64,
    pub changed: i64,
    pub missing: i64,
    pub unknown: i64,
}

/// Is `path` excluded from indexing? True when any path component is in
/// [`DEFAULT_EXCLUDE_DIRS`] or in the caller `overrides`.
pub fn is_excluded(path: &Path, overrides: &[&str]) -> bool {
    path.components().any(|component| match component {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            DEFAULT_EXCLUDE_DIRS
                .iter()
                .chain(overrides.iter())
                .any(|excluded| *excluded == name)
        }
        _ => false,
    })
}

/// Walk `root` filesystem-first and hash every indexable source file (D13),
/// with no prior knowledge: every file is read and hashed.
///
/// Directory symlinks are not followed (they would allow cycles), unreadable
/// entries are skipped silently and only counted in
/// [`ScanOutcome::unreadable`], and the returned paths are sorted so two scans
/// of one tree are byte-identical.
pub fn scan_changed_files(root: &Path, overrides: &[&str]) -> Result<ScanOutcome, CodeGraphError> {
    scan_changed_files_with_stored(root, overrides, &HashMap::new())
}

/// Same walk, gated by the `(size, modified_at, content_hash)` a previous sync
/// stored for the scope (D13 "size/mtime → sha256").
///
/// One `stat` per candidate decides first: when the stored size AND mtime still
/// match, the stored `content_hash` is carried forward and the bytes are never
/// read; otherwise the file is read and hashed exactly as before, so the hash
/// remains the authority whenever the stat differs. Every scanned file reports
/// its `modified_at` so the next run can gate on it.
///
/// Trade-off, stated plainly: a content change that preserves BOTH size and
/// mtime is invisible until either of them changes. Linux reports mtime with
/// nanosecond resolution, so an edit in place almost always moves it; a tool
/// that rewrites a file and restores its timestamp cannot be noticed by any
/// stat-gated scan.
pub fn scan_changed_files_with_stored(
    root: &Path,
    overrides: &[&str],
    stored: &HashMap<String, StoredFile>,
) -> Result<ScanOutcome, CodeGraphError> {
    let mut files = Vec::new();
    let mut unreadable = 0usize;
    let mut pending: Vec<std::path::PathBuf> = vec![root.to_path_buf()];

    while let Some(dir) = pending.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                unreadable += 1;
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            let path = entry.path();
            if is_excluded(&path, overrides) {
                continue;
            }
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            if Lang::from_path(&path).is_none() {
                continue;
            }
            // One `stat` per candidate: it settles "is this a regular file"
            // (followed file links included, directory links never followed)
            // and it is the stat gate's input.
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            if !metadata.is_file() {
                continue;
            }
            let size = metadata.len() as i64;
            let modified_at = modified_at_nanos(&metadata);
            let relative = relative_path(root, &path);
            // Stat gate (D13 "size/mtime → sha256"): an unchanged `(size,
            // mtime)` means the only thing a re-read could reveal is a change
            // that preserved both — see the trade-off above. Otherwise the
            // bytes are read and hashed, and THAT hash is the verdict.
            let content_hash = match stored.get(&relative) {
                Some(entry)
                    if modified_at.is_some()
                        && entry.modified_at == modified_at
                        && entry.size == size =>
                {
                    entry.content_hash.clone()
                }
                _ => match fs::read(&path) {
                    Ok(bytes) => sha256::hex(&bytes),
                    Err(_) => {
                        unreadable += 1;
                        continue;
                    }
                },
            };
            files.push(ChangedFile {
                path: relative,
                size,
                content_hash,
                modified_at,
            });
        }
    }

    files.sort_by(|left, right| left.path.cmp(&right.path));
    files.dedup_by(|left, right| left.path == right.path);
    Ok(ScanOutcome { files, unreadable })
}

/// Modification time of one file in nanoseconds since the Unix epoch (`None`
/// when the platform cannot report one, so the stat gate never matches).
fn modified_at_nanos(metadata: &fs::Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    let since_epoch = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_nanos()).ok()
}

/// `/`-joined path of `path` relative to `root` (the `mq_files.path` form).
fn relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Parse one file with its language pack.
///
/// `rel_path` is the file's repo-relative identity (the same string
/// [`scan_changed_files`] reports): the anonymous-declaration fallback needs a
/// stable file anchor, and a temp absolute path would make the qualified name
/// machine-dependent.
pub fn parse_file(path: &Path, rel_path: &str, lang: Lang) -> Result<ParsedFile, CodeGraphError> {
    let bytes = fs::read(path)?;
    // Sources are UTF-8 text; a file that is not is reported, never mangled.
    let source = String::from_utf8(bytes)
        .map_err(|err| CodeGraphError::Parser(format!("{}: {err}", path.display())))?;

    let mut parser = Parser::new();
    let language = lang.language().ok_or_else(|| {
        CodeGraphError::Parser(format!(
            "{}: language pack {} is not enabled at build time",
            path.display(),
            lang.as_str()
        ))
    })?;
    parser
        .set_language(&language)
        .map_err(|err| CodeGraphError::Parser(err.to_string()))?;
    let tree = parser
        .parse(&source, None)
        .ok_or_else(|| CodeGraphError::Parser("tree-sitter returned no tree".to_owned()))?;

    Ok(extract(&source, &tree, rel_path, lang))
}

/// Extract symbols + deferred imports from one parsed tree: the anchor pack's
/// own walker for TS/TSX/JS, the shared pack layer for every T6 language.
fn extract(source: &str, tree: &Tree, rel_path: &str, lang: Lang) -> ParsedFile {
    if !matches!(lang, Lang::Ts | Lang::Tsx | Lang::Js) {
        return langs::extract(source, tree, rel_path, lang);
    }

    let mut comments = Vec::new();
    let mut errors_count = 0i64;
    collect_comments(tree.root_node(), &mut comments, &mut errors_count);
    comments.sort_unstable();

    let mut walker = Walker {
        pack: Pack::new(source, rel_path, comments),
        lang,
    };
    let mut containers = Vec::new();
    walker.walk(tree.root_node(), &mut containers, false);
    walker.pack.finish(errors_count)
}

/// Anchor-pack declaration walker: container tracking + export propagation
/// over the shared [`Pack`] extraction state.
struct Walker<'a> {
    pack: Pack<'a>,
    lang: Lang,
}

impl Walker<'_> {
    fn text(&self, node: Node<'_>) -> &str {
        self.pack.text(node)
    }

    fn walk(&mut self, node: Node<'_>, containers: &mut Vec<String>, exported: bool) {
        match node.kind() {
            // The export keyword is a wrapper, not a symbol: its declaration (or
            // default value) is the declaration, flagged as exported.
            "export_statement" => {
                for index in 0..node.child_count() {
                    let Some(child) = node.child(index) else {
                        continue;
                    };
                    if matches!(
                        node.field_name_for_child(index as u32),
                        Some("declaration") | Some("value")
                    ) {
                        self.walk(child, containers, true);
                    }
                }
            }
            "import_statement" => self.record_import(node),
            "function_declaration" | "generator_function_declaration" | "function_expression" => {
                let name = self.declaration_name(node);
                let kind = self.function_kind(node);
                self.push_symbol(node, kind, name, containers, exported, body_of(node));
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                self.push_container(node, SymbolKind::Class, containers, exported)
            }
            "interface_declaration" => {
                self.push_container(node, SymbolKind::Interface, containers, exported)
            }
            "internal_module" | "module" => {
                self.push_container(node, SymbolKind::Namespace, containers, exported)
            }
            "enum_declaration" => {
                let name = self.declaration_name(node);
                self.push_symbol(node, SymbolKind::Enum, name, containers, exported, body_of(node));
            }
            "type_alias_declaration" => {
                let name = self.declaration_name(node);
                self.push_symbol(
                    node,
                    SymbolKind::TypeAlias,
                    name,
                    containers,
                    exported,
                    body_of(node),
                );
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                let name = self.declaration_name(node);
                self.push_symbol(node, SymbolKind::Method, name, containers, exported, body_of(node));
            }
            "public_field_definition" | "field_definition" => {
                let name = self.declaration_name(node);
                self.push_symbol(node, SymbolKind::Field, name, containers, exported, body_of(node));
            }
            "property_signature" | "abstract_property_signature" => {
                let name = self.declaration_name(node);
                self.push_symbol(
                    node,
                    SymbolKind::Property,
                    name,
                    containers,
                    exported,
                    body_of(node),
                );
            }
            "lexical_declaration" | "variable_declaration" => {
                self.push_variables(node, containers, exported)
            }
            // Transparent wrappers (expression_statement, ambient_declaration,
            // statement_block, class_body ...): keep walking unchanged.
            _ => {
                for index in 0..node.child_count() {
                    if let Some(child) = node.child(index)
                        && child.is_named()
                    {
                        self.walk(child, containers, exported);
                    }
                }
            }
        }
    }

    /// One import statement becomes one deferred ref: the module specifier is
    /// what a later resolution pass has to resolve, and the first imported
    /// binding rides along as the qualifier.
    fn record_import(&mut self, node: Node<'_>) {
        let Some(source) = node.child_by_field_name("source") else {
            return;
        };
        let specifier = unquote(self.text(source));
        if specifier.is_empty() {
            return;
        }
        let qualifier = first_binding(node, self.pack.source());
        self.pack.push_import(specifier, qualifier, source);
    }

    /// `const|let|var` statement: one symbol per declarator. A function or class
    /// initializer takes its declaration kind (and name) from the binding.
    fn push_variables(&mut self, node: Node<'_>, containers: &mut [String], exported: bool) {
        let kind_node = node.child_by_field_name("kind");
        let statement_kind = match kind_node.map(|kind| self.text(kind)) {
            Some("const") => SymbolKind::Constant,
            _ => SymbolKind::Variable,
        };
        for index in 0..node.child_count() {
            let Some(declarator) = node.child(index) else {
                continue;
            };
            if declarator.kind() != "variable_declarator" {
                continue;
            }
            let Some(name_node) = declarator.child_by_field_name("name") else {
                continue;
            };
            // Destructuring patterns have no single identity name.
            let name = match name_node.kind() {
                "identifier" | "property_identifier" => self.text(name_node).to_owned(),
                _ => continue,
            };
            let value = declarator.child_by_field_name("value");
            let (kind, body) = match value {
                Some(node)
                    if matches!(
                        node.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    ) =>
                {
                    (self.function_kind(node), body_of(node))
                }
                Some(node) if node.kind() == "class" => (SymbolKind::Class, body_of(node)),
                _ => (statement_kind, None),
            };
            self.push_symbol(declarator, kind, name, containers, exported, body);
        }
    }

    /// A container declaration: emit the symbol, then extract its members with
    /// the container name in scope.
    fn push_container(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        containers: &mut Vec<String>,
        exported: bool,
    ) {
        let name = self.declaration_name(node);
        let body = body_of(node);
        self.push_symbol(node, kind, name.clone(), containers, exported, body);
        let Some(body) = body else {
            return;
        };
        containers.push(name);
        for index in 0..body.child_count() {
            if let Some(child) = body.child(index)
                && child.is_named()
            {
                self.walk(child, containers, false);
            }
        }
        containers.pop();
    }

    /// JSX-returning functions in a TSX file are components (S11 component kind;
    /// the JSX subtree is the deterministic signal).
    fn function_kind(&self, node: Node<'_>) -> SymbolKind {
        if self.lang == Lang::Tsx && contains_jsx(node) {
            SymbolKind::Component
        } else {
            SymbolKind::Function
        }
    }

    /// Declared name of a declaration node, falling back to [`ANONYMOUS`].
    fn declaration_name(&self, node: Node<'_>) -> String {
        node.child_by_field_name("name")
            // JS class fields expose their name as `property`.
            .or_else(|| node.child_by_field_name("property"))
            .map(|name| unquote(self.text(name)))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned())
    }

    fn push_symbol(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        name: String,
        containers: &[String],
        exported: bool,
        body: Option<Node<'_>>,
    ) {
        let qualified_name = self.pack.qualified(containers, ".", ".", &name);
        let visibility = self.visibility_for(node, &name);
        self.pack
            .push_symbol(node, kind, name, qualified_name, exported, body, visibility);
    }

    /// TS/JS visibility: `#private` members plus TS accessibility modifiers.
    fn visibility_for(&self, node: Node<'_>, name: &str) -> Visibility {
        if name.starts_with('#') {
            return Visibility::Private;
        }
        for index in 0..node.child_count() {
            let Some(child) = node.child(index) else {
                continue;
            };
            if child.kind() != "accessibility_modifier" {
                continue;
            }
            return match self.text(child).trim() {
                "private" => Visibility::Private,
                "protected" => Visibility::Protected,
                _ => Visibility::Public,
            };
        }
        Visibility::Public
    }
}

/// Does this subtree contain a JSX element (component detection, TSX pack)?
fn contains_jsx(node: Node<'_>) -> bool {
    if matches!(
        node.kind(),
        "jsx_element" | "jsx_self_closing_element" | "jsx_fragment"
    ) {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if contains_jsx(child) {
            return true;
        }
    }
    false
}

/// First imported binding of an import statement (`import x`, `{ a }`,
/// `* as ns`), used as the deferred ref's qualifier.
fn first_binding(node: Node<'_>, source: &str) -> Option<String> {
    let clause = (0..node.child_count())
        .filter_map(|index| node.child(index))
        .find(|child| child.kind() == "import_clause")?;
    find_identifier(clause, source)
}

fn find_identifier(node: Node<'_>, source: &str) -> Option<String> {
    for index in 0..node.child_count() {
        let Some(child) = node.child(index) else {
            continue;
        };
        match child.kind() {
            "identifier" | "property_identifier" => {
                return Some(source[child.byte_range()].to_owned());
            }
            "import_specifier" => {
                if let Some(name) = child.child_by_field_name("name") {
                    return Some(source[name.byte_range()].to_owned());
                }
            }
            "string" | "comment" => {}
            _ => {
                if let Some(found) = find_identifier(child, source) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Store one parsed file: churn detection, symbol reuse, deferred refs.
///
/// Runs inside the caller's `BEGIN IMMEDIATE` transaction
/// ([`crate::store::Store::write_codegraph`]); the caps are checked before the
/// first write so a rejected file leaves no rows behind.
pub fn persist(
    conn: &Connection,
    scope: &ScopeId,
    file: &ChangedFile,
    parsed: &ParsedFile,
) -> Result<PersistOutcome, CodeGraphError> {
    // D13 result caps, checked up front: reject whole, never truncate.
    if parsed.symbols.len() > MAX_SYMBOLS_PER_FILE {
        return Err(CodeGraphError::TooManySymbols {
            path: file.path.clone(),
            count: parsed.symbols.len(),
            cap: MAX_SYMBOLS_PER_FILE,
        });
    }
    if parsed.imports.len() > MAX_UNRESOLVED_PER_FILE {
        return Err(CodeGraphError::TooManyUnresolvedRefs {
            path: file.path.clone(),
            count: parsed.imports.len(),
            cap: MAX_UNRESOLVED_PER_FILE,
        });
    }

    ensure_scope(conn, scope)?;
    let canonical = scope.to_string();
    let identity = ParserIdentity::for_path(&file.path);
    let existing: Option<(i64, String, String, i64, ParserIdentity)> = conn
        .query_row(
            "SELECT id, content_hash, drift, errors, parser_id, grammar_revision, extractor_version
               FROM mq_files WHERE scope_id = ?1 AND path = ?2",
            params![canonical, file.path],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    ParserIdentity {
                        parser_id: row.get(4)?,
                        grammar_revision: row.get(5)?,
                        extractor_version: row.get(6)?,
                    },
                ))
            },
        )
        .optional()?;

    // Churn detection (codegraph review: one-pass filesystem reconcile): the
    // same content hash on a file the last reconcile called current means the
    // symbol rows are still exact — never rewrite them. A stored parse failure
    // (`errors > 0`) is never "exact": the caller has just re-parsed the file,
    // so this write is exactly what clears the counter and lets the retry
    // converge instead of re-parsing the file on every sync forever. The
    // extractor identity is the third condition (migration 018, S2): the same
    // bytes under different extraction rules are a different answer, so a
    // mismatch is written, never skipped.
    if let Some((file_id, stored_hash, drift, errors, stored_identity)) = &existing
        && stored_hash == &file.content_hash
        && drift == "current"
        && *errors == 0
        && stored_identity == &identity
    {
        return Ok(PersistOutcome {
            file_id: *file_id,
            symbols_written: 0,
            unresolved_written: 0,
            reused: 0,
            skipped: true,
        });
    }

    let language = Lang::from_path(Path::new(&file.path))
        .map(Lang::as_str)
        .unwrap_or("unknown");
    let file_id = match &existing {
        Some((file_id, ..)) => {
            conn.execute(
                "UPDATE mq_files
                 SET content_hash = ?2, language = ?3, size = ?4, errors = ?5,
                     modified_at = ?6, drift = 'current',
                     parser_id = ?7, grammar_revision = ?8, extractor_version = ?9,
                     indexed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id = ?1",
                params![
                    file_id,
                    file.content_hash,
                    language,
                    file.size,
                    parsed.errors_count,
                    file.modified_at,
                    identity.parser_id,
                    identity.grammar_revision,
                    identity.extractor_version
                ],
            )?;
            *file_id
        }
        None => {
            conn.execute(
                "INSERT INTO mq_files
                     (scope_id, path, content_hash, language, size, drift, errors, modified_at,
                      parser_id, grammar_revision, extractor_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'current', ?6, ?7, ?8, ?9, ?10)",
                params![
                    canonical,
                    file.path,
                    file.content_hash,
                    language,
                    file.size,
                    parsed.errors_count,
                    file.modified_at,
                    identity.parser_id,
                    identity.grammar_revision,
                    identity.extractor_version
                ],
            )?;
            conn.last_insert_rowid()
        }
    };

    // Rename-tolerant rewrite (D13): reuse a row that already carries the same
    // identity `(qualified_name, body_hash)` and refresh its metadata; insert
    // only genuinely new identities; drop the leftovers of this file.
    let existing_symbols: Vec<(i64, String, String)> = {
        let mut statement = conn.prepare(
            "SELECT id, qualified_name, body_hash FROM mq_code_symbols
             WHERE file_id = ?1 ORDER BY id",
        )?;
        statement
            .query_map(params![file_id], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut reusable: HashMap<(String, String), VecDeque<i64>> = HashMap::new();
    for (id, qualified_name, body_hash) in &existing_symbols {
        reusable
            .entry((qualified_name.clone(), body_hash.clone()))
            .or_default()
            .push_back(*id);
    }

    let mut kept: HashSet<i64> = HashSet::new();
    let mut seen: HashSet<(String, &'static str, i64)> = HashSet::new();
    // Phase 1 — match every parsed symbol against an existing row by identity
    // `(qualified_name, body_hash)` before touching the table: the schema's
    // UNIQUE key is `(scope, file, qualified_name, kind, start_line)`, so an
    // edited symbol keeps the same line and would collide with its own stale
    // row if that row were still present (D13: position is metadata, the hash
    // is identity, and the stale row is the one that must go).
    let mut planned: Vec<(&ParsedSymbol, Option<i64>)> = Vec::new();
    for symbol in &parsed.symbols {
        // The UNIQUE key is the row identity; a duplicate in the parse result is
        // a pack artifact and must not abort the whole file.
        if !seen.insert((
            symbol.qualified_name.clone(),
            symbol.kind.as_str(),
            symbol.start_line,
        )) {
            continue;
        }
        let identity = (symbol.qualified_name.clone(), symbol.body_hash.clone());
        let reused_id = reusable.get_mut(&identity).and_then(VecDeque::pop_front);
        if let Some(id) = reused_id {
            kept.insert(id);
        }
        planned.push((symbol, reused_id));
    }

    // Phase 2 — drop this file's stale rows (and only this file's).
    for (id, _, _) in &existing_symbols {
        if !kept.contains(id) {
            conn.execute("DELETE FROM mq_code_symbols WHERE id = ?1", params![id])?;
        }
    }

    // Phase 3 — refresh the reused rows, insert the genuinely new ones.
    let mut symbols_written = 0i64;
    let mut reused = 0i64;
    for (symbol, reused_id) in planned {
        match reused_id {
            Some(id) => {
                conn.execute(
                    "UPDATE mq_code_symbols
                     SET kind = ?2, name = ?3, start_line = ?4, end_line = ?5,
                         start_col = ?6, end_col = ?7, docstring = ?8, signature = ?9,
                         visibility = ?10, is_exported = ?11,
                         last_verified = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1",
                    params![
                        id,
                        symbol.kind.as_str(),
                        symbol.name,
                        symbol.start_line,
                        symbol.end_line,
                        symbol.start_col,
                        symbol.end_col,
                        symbol.docstring,
                        symbol.signature,
                        symbol.visibility.as_str(),
                        symbol.is_exported as i64,
                    ],
                )?;
                kept.insert(id);
                reused += 1;
            }
            None => {
                conn.execute(
                    "INSERT INTO mq_code_symbols
                         (scope_id, file_id, kind, name, qualified_name, body_hash,
                          start_line, end_line, start_col, end_col, docstring, signature,
                          visibility, is_exported, last_verified)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                             strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                    params![
                        canonical,
                        file_id,
                        symbol.kind.as_str(),
                        symbol.name,
                        symbol.qualified_name,
                        symbol.body_hash,
                        symbol.start_line,
                        symbol.end_line,
                        symbol.start_col,
                        symbol.end_col,
                        symbol.docstring,
                        symbol.signature,
                        symbol.visibility.as_str(),
                        symbol.is_exported as i64,
                    ],
                )?;
                symbols_written += 1;
            }
        }
    }

    // Deferred resolution (D13): rebuilt refs restart as pending — a rewritten
    // import is a new question, so prior attempts are not inherited.
    conn.execute(
        "DELETE FROM mq_unresolved_refs WHERE from_file_id = ?1",
        params![file_id],
    )?;
    let mut unresolved_written = 0i64;
    let mut seen_refs: HashSet<(&'static str, String, i64)> = HashSet::new();
    for import in &parsed.imports {
        if !seen_refs.insert((import.ref_kind, import.ref_name.clone(), import.from_line)) {
            continue;
        }
        conn.execute(
            "INSERT INTO mq_unresolved_refs
                 (scope_id, ref_kind, ref_name, ref_qualifier, from_file_id, from_line,
                  from_col, status, attempts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0)",
            params![
                canonical,
                import.ref_kind,
                import.ref_name,
                import.ref_qualifier,
                file_id,
                import.from_line,
                import.from_col,
            ],
        )?;
        unresolved_written += 1;
    }

    Ok(PersistOutcome {
        file_id,
        symbols_written,
        unresolved_written,
        reused,
        skipped: false,
    })
}

/// Parse + persist up to [`MAX_FILES_PER_SYNC`] files inside one transaction.
///
/// This is the fused convenience path (one call does both phases, without the
/// stat gate or the pre-parse churn check); [`plan_sync`] + [`apply_sync`] is
/// the sequence a sync should use, because it plans outside the transaction and
/// hashes the tree once. Files outside the anchor pack's allow-list are ignored
/// (they can only reach this helper through a caller that bypassed
/// [`scan_changed_files`]) and never create rows.
pub fn persist_batch(
    conn: &Connection,
    root: &Path,
    scope: &ScopeId,
    files: &[ChangedFile],
) -> Result<SyncSummary, CodeGraphError> {
    if files.len() > MAX_FILES_PER_SYNC {
        return Err(CodeGraphError::TooManyFiles {
            count: files.len(),
            cap: MAX_FILES_PER_SYNC,
        });
    }
    let mut summary = SyncSummary {
        files_persisted: 0,
        files_skipped: 0,
        symbols: 0,
        unresolved: 0,
    };
    for file in files {
        let Some(lang) = Lang::from_path(Path::new(&file.path)) else {
            continue;
        };
        let parsed = parse_file(&root.join(&file.path), &file.path, lang)?;
        let outcome = persist(conn, scope, file, &parsed)?;
        if outcome.skipped {
            summary.files_skipped += 1;
        } else {
            summary.files_persisted += 1;
        }
        summary.symbols += outcome.symbols_written + outcome.reused;
        summary.unresolved += outcome.unresolved_written;
    }
    Ok(summary)
}

/// Read the scope's stored file rows in path order: the planning step's prior
/// knowledge (the stat gate's comparison values and the churn verdict's
/// inputs).
fn stored_files(conn: &Connection, scope: &ScopeId) -> Result<Vec<StoredFile>, CodeGraphError> {
    let canonical = scope.to_string();
    let mut statement = conn.prepare(
        "SELECT path, size, modified_at, content_hash, drift, errors,
                parser_id, grammar_revision, extractor_version
         FROM mq_files WHERE scope_id = ?1 ORDER BY path",
    )?;
    let rows = statement.query_map(params![canonical], |row| {
        Ok(StoredFile {
            path: row.get(0)?,
            size: row.get(1)?,
            modified_at: row.get(2)?,
            content_hash: row.get(3)?,
            drift: row.get(4)?,
            errors: row.get(5)?,
            identity: ParserIdentity {
                parser_id: row.get(6)?,
                grammar_revision: row.get(7)?,
                extractor_version: row.get(8)?,
            },
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Is `path` inside the file phase the `paths` prefixes select? A prefix is a
/// repo-relative file-or-directory prefix: the path matches when it equals the
/// prefix or starts with the prefix followed by `/`. A prefix that matches
/// nothing contributes nothing.
fn path_in_scope(path: &str, paths: &[String]) -> bool {
    paths.iter().any(|prefix| {
        path == prefix
            || path
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Planning step of one sync (D13 stat gate + churn check): read the scope's
/// stored rows, scan the tree gated by them, and split the batch into the files
/// that must be parsed and the files the stored rows prove exact.
///
/// Read-only by construction: nothing is written and no transaction is opened,
/// so a caller can plan, parse outside any write lock, then hand both to
/// [`apply_sync`] — file I/O never runs inside `BEGIN IMMEDIATE`.
///
/// The exclude set is [`DEFAULT_EXCLUDE_DIRS`]; a caller that needs per-scan
/// overrides walks the tree with [`scan_changed_files`] itself.
pub fn plan_sync(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
) -> Result<SyncPlan, CodeGraphError> {
    plan_sync_paths(conn, scope, root, None)
}

/// [`plan_sync`] bounded to the `paths` prefixes (an empty slice and `None` are
/// both the whole repo).
///
/// The filter belongs to planning, not to the caller: the plan's scan batch is
/// what [`apply_sync`] reconciles drift from, so a subset that was filtered
/// after planning would leave every out-of-scope stored row unseen and re-verdict
/// it as `unknown`/`missing`. The walk itself is unchanged — one pass, the same
/// stat gate — and the filter bounds what the run then parses, persists and
/// reconciles.
pub fn plan_sync_paths(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
    paths: Option<&[String]>,
) -> Result<SyncPlan, CodeGraphError> {
    let stored = stored_files(conn, scope)?;
    let by_path: HashMap<String, StoredFile> = stored
        .into_iter()
        .map(|row| (row.path.clone(), row))
        .collect();
    let mut scan = scan_changed_files_with_stored(root, &[], &by_path)?;
    // Captured before the filter: git attribution is not part of the file phase.
    let scan_paths: Vec<String> = scan.files.iter().map(|file| file.path.clone()).collect();
    let paths = paths.filter(|paths| !paths.is_empty());
    if let Some(prefixes) = paths {
        scan.files.retain(|file| path_in_scope(&file.path, prefixes));
    }
    if scan.files.len() > MAX_FILES_PER_SYNC {
        // Checked before a single file is parsed (D13 result caps).
        return Err(CodeGraphError::TooManyFiles {
            count: scan.files.len(),
            cap: MAX_FILES_PER_SYNC,
        });
    }

    let mut to_parse = Vec::new();
    let mut files_skipped = 0usize;
    for file in &scan.files {
        // Churn check (D13 one-pass reconcile): the same content hash, a
        // `current` drift verdict and no recorded parse errors mean the stored
        // symbol rows are still exact, so the file is never handed to a parser.
        // A stored failure (`errors > 0`) is retried instead — a stale failure
        // is not a verdict about the current parser. And the extractor identity
        // must be THIS build's (migration 018, S2): identical bytes parsed by
        // different rules are a different answer, so a mismatch is parsed again
        // even though nothing content-based moved.
        let exact = by_path.get(&file.path).is_some_and(|row| {
            row.content_hash == file.content_hash
                && row.drift == "current"
                && row.errors == 0
                && row.identity == ParserIdentity::for_path(&file.path)
        });
        if exact {
            files_skipped += 1;
        } else {
            to_parse.push(file.clone());
        }
    }
    Ok(SyncPlan {
        scan,
        to_parse,
        files_skipped,
        paths: paths.map(<[String]>::to_vec),
        scan_paths,
    })
}

/// Apply step of one sync: persist the parsed files, reconcile drift from the
/// hashes this run's scan already computed, and return the summary — inside the
/// caller's single `BEGIN IMMEDIATE` transaction (D18).
///
/// `parsed` is what the caller produced from `plan.to_parse` (pure file work,
/// no DB). No file content is read here: the only filesystem access is the
/// `stat` that tells a `missing` stored row from an `unknown` one.
pub fn apply_sync(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
    plan: &SyncPlan,
    parsed: &[(ChangedFile, ParsedFile)],
) -> Result<SyncApplied, CodeGraphError> {
    let mut summary = SyncSummary {
        files_persisted: 0,
        files_skipped: plan.files_skipped,
        symbols: 0,
        unresolved: 0,
    };
    for (file, parsed_file) in parsed {
        let outcome = persist(conn, scope, file, parsed_file)?;
        if outcome.skipped {
            summary.files_skipped += 1;
        } else {
            summary.files_persisted += 1;
        }
        summary.symbols += outcome.symbols_written + outcome.reused;
        summary.unresolved += outcome.unresolved_written;
    }
    let drift_started = Instant::now();
    let drift = apply_drift_filtered(conn, scope, root, &plan.scan.files, plan.paths.as_deref())?;
    let drift_time = drift_started.elapsed();

    Ok(SyncApplied {
        summary,
        drift,
        drift_time,
    })
}

/// Reconcile the scope's stored drift verdicts against the hashes one scan
/// already computed (D13 `fileDrift`).
///
/// Deterministic (one ordered pass over the scope's rows) and git-free. The
/// verdict never comes from `git status`, from mtime, or from a second read of
/// the tree: a stored row the scan saw takes its verdict from the scan hash
/// versus the stored hash, and a stored row the scan did not see is reconciled
/// with one `stat` (no bytes are read), which distinguishes a deleted path
/// (`missing`) from a path that is no longer readable as a file (`unknown`).
pub fn apply_drift(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
    scanned: &[ChangedFile],
) -> Result<DriftReport, CodeGraphError> {
    apply_drift_filtered(conn, scope, root, scanned, None)
}

/// [`apply_drift`] bounded to the `paths` prefixes: a stored row outside every
/// prefix is this run's business to leave alone, not to re-verdict, so it keeps
/// its stored verdict and its row is not written.
fn apply_drift_filtered(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
    scanned: &[ChangedFile],
    paths: Option<&[String]>,
) -> Result<DriftReport, CodeGraphError> {
    let canonical = scope.to_string();
    let files: Vec<(i64, String, String)> = {
        let mut statement = conn.prepare(
            "SELECT id, path, content_hash FROM mq_files WHERE scope_id = ?1 ORDER BY path",
        )?;
        statement
            .query_map(params![canonical], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let scanned: HashMap<&str, &str> = scanned
        .iter()
        .map(|file| (file.path.as_str(), file.content_hash.as_str()))
        .collect();

    let mut report = DriftReport {
        current: 0,
        changed: 0,
        missing: 0,
        unknown: 0,
    };
    for (id, path, stored_hash) in files {
        if let Some(prefixes) = paths
            && !path_in_scope(&path, prefixes)
        {
            continue;
        }
        let drift = match scanned.get(path.as_str()) {
            Some(scan_hash) if *scan_hash == stored_hash.as_str() => "current",
            Some(_) => "changed",
            // Not an indexable file this run. One `stat` — never a read — says
            // whether it is gone or merely unreadable as a file.
            None => match fs::metadata(root.join(&path)) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => "missing",
                Ok(metadata) if metadata.is_file() => {
                    // A regular file the scan did not report: the scan is this
                    // run's authority, so there is no honest verdict. Never
                    // `missing` (that would read as "deleted").
                    "unknown"
                }
                // A directory (or anything else) at a stored file's path, and
                // any unreadable path: `unknown`, never `missing`.
                _ => "unknown",
            },
        };
        conn.execute(
            "UPDATE mq_files SET drift = ?2 WHERE id = ?1",
            params![id, drift],
        )?;
        match drift {
            "current" => report.current += 1,
            "changed" => report.changed += 1,
            "missing" => report.missing += 1,
            _ => report.unknown += 1,
        }
    }
    Ok(report)
}

/// Standalone reconcile for a caller that has no scan batch of its own: it
/// scans the tree first, then applies that batch's hashes.
///
/// `/sync` never comes through here (its planning step already hashed the tree,
/// and [`apply_sync`] applies those hashes), so a request still hashes the tree
/// exactly once.
pub fn file_drift(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
) -> Result<DriftReport, CodeGraphError> {
    let scan = scan_changed_files(root, &[])?;
    apply_drift(conn, scope, root, &scan.files)
}
