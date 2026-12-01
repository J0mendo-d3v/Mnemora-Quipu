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

use rusqlite::{Connection, OptionalExtension, params};
use tree_sitter::{Node, Parser, Tree};

mod langs;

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

/// Walk `root` filesystem-first and hash every indexable source file (D13).
///
/// Directory symlinks are not followed (they would allow cycles), unreadable
/// entries are skipped silently and only counted in
/// [`ScanOutcome::unreadable`], and the returned paths are sorted so two scans
/// of one tree are byte-identical.
pub fn scan_changed_files(root: &Path, overrides: &[&str]) -> Result<ScanOutcome, CodeGraphError> {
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
            let is_file = if file_type.is_file() {
                true
            } else if file_type.is_symlink() {
                // Follow file links (a linked source file is still source);
                // never follow directory links, and count dangling links.
                match fs::metadata(&path) {
                    Ok(metadata) => metadata.is_file(),
                    Err(_) => {
                        unreadable += 1;
                        continue;
                    }
                }
            } else {
                false
            };
            if !is_file || Lang::from_path(&path).is_none() {
                continue;
            }
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(_) => {
                    unreadable += 1;
                    continue;
                }
            };
            files.push(ChangedFile {
                path: relative_path(root, &path),
                size: bytes.len() as i64,
                content_hash: sha256::hex(&bytes),
            });
        }
    }

    files.sort_by(|left, right| left.path.cmp(&right.path));
    files.dedup_by(|left, right| left.path == right.path);
    Ok(ScanOutcome { files, unreadable })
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
    fn push_variables(&mut self, node: Node<'_>, containers: &mut Vec<String>, exported: bool) {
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
        self.push_symbol(node.clone(), kind, name.clone(), containers, exported, body);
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
    let existing: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT id, content_hash, drift FROM mq_files WHERE scope_id = ?1 AND path = ?2",
            params![canonical, file.path],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;

    // Churn detection (codegraph review: one-pass filesystem reconcile): the
    // same content hash on a file the last reconcile called current means the
    // symbol rows are still exact — never rewrite them.
    if let Some((file_id, stored_hash, drift)) = &existing
        && stored_hash == &file.content_hash
        && drift == "current"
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
                     drift = 'current',
                     indexed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id = ?1",
                params![file_id, file.content_hash, language, file.size, parsed.errors_count],
            )?;
            *file_id
        }
        None => {
            conn.execute(
                "INSERT INTO mq_files
                     (scope_id, path, content_hash, language, size, drift, errors)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'current', ?6)",
                params![
                    canonical,
                    file.path,
                    file.content_hash,
                    language,
                    file.size,
                    parsed.errors_count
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
/// Files outside the anchor pack's allow-list are ignored (they can only reach
/// this helper through a caller that bypassed [`scan_changed_files`]) and never
/// create rows.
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

/// Reconcile stored files against the filesystem (D13 `fileDrift`).
///
/// Deterministic (one ordered pass over the scope's files) and git-free: the
/// verdict comes from re-hashing the file bytes, never from `git status`.
pub fn file_drift(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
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

    let mut report = DriftReport {
        current: 0,
        changed: 0,
        missing: 0,
        unknown: 0,
    };
    for (id, path, stored_hash) in files {
        let absolute = root.join(&path);
        let drift = match fs::read(&absolute) {
            Ok(bytes) => {
                if sha256::hex(&bytes) == stored_hash {
                    "current"
                } else {
                    "changed"
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => "missing",
            // Unreadable as a file (permissions, a directory at this path):
            // never folded into `missing`, which would read as "deleted".
            Err(_) => "unknown",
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
