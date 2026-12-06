//! Language packs (D14) — one extractor per pack, all sharing the T5 anchor
//! contracts (task T6 [S11], F3b/c).
//!
//! The anchor pack (TS/TSX/JS, task T5) lives in [`crate::codegraph`] and is
//! always compiled. Every pack here is behind a Cargo feature so a release
//! build can drop the grammars it does not need (D14: lazy grammar packs):
//!
//! | feature  | packs                                            |
//! |----------|--------------------------------------------------|
//! | `pack-ts`| anchor marker — the TS/TSX/JS grammars are NOT optional |
//! | `pack-b` | Rust, Go, Python                                 |
//! | `pack-c` | C, C++, Java, C#, Ruby, PHP                      |
//!
//! `default = ["pack-ts", "pack-b", "pack-c"]`, which is what the test suite
//! builds. A lean build names the anchor explicitly so it cannot be lost:
//! `cargo build --no-default-features --features "pack-ts"`.
//!
//! A disabled pack is not merely unparsed: [`Lang::from_path`] stops
//! recognizing its extensions, so its files are never scanned, never hashed
//! and never create a `mq_files` row.
//!
//! Contracts shared by every pack (identical to the anchor — see the
//! [`crate::codegraph`] module docs for the full rule set):
//! - **canonical body text** ([`canonical_body`]): comments stripped, lines
//!   end-trimmed, comment-only lines dropped, inner whitespace significant.
//!   This is what `body_hash` hashes, so edits are detected per language by
//!   the same rule (D13).
//! - **qualified names**: the declaration's container chain (module / class /
//!   namespace nesting) when the language nests declarations, or
//!   `<relpath>::<name>` when a declaration has no name or container anchor of
//!   its own. Separators are the language's (`a.b`, `A::b`, `A#b`, `ns\A`) and
//!   documented in each pack.
//! - **deferred imports**: every import becomes one `pending`
//!   `mq_unresolved_refs` row (`ref_kind = 'import'`); nothing here resolves a
//!   target (D13).
//! - **error tolerance**: a malformed source parses to whatever the grammar
//!   recovered, with `errors_count` counting ERROR/MISSING nodes. The walk is
//!   depth-capped ([`MAX_WALK_DEPTH`]) and never panics.

use std::path::Path;

use tree_sitter::{Node, Tree};

use crate::codegraph::{ParsedFile, ParsedImport, ParsedSymbol, SymbolKind, Visibility};
use crate::scope::sha256;

#[cfg(feature = "pack-c")]
pub(crate) mod c_family;
#[cfg(feature = "pack-c")]
pub(crate) mod csharp;
#[cfg(feature = "pack-b")]
pub(crate) mod go;
#[cfg(feature = "pack-c")]
pub(crate) mod java;
#[cfg(feature = "pack-c")]
pub(crate) mod php;
#[cfg(feature = "pack-b")]
pub(crate) mod python;
#[cfg(feature = "pack-c")]
pub(crate) mod ruby;
#[cfg(feature = "pack-b")]
pub(crate) mod rust;

// Shared pack helpers are only reachable when at least one pack is compiled; an
// anchor-only (lean) build would otherwise report them as dead code.
#[cfg_attr(not(any(feature = "pack-b", feature = "pack-c")), allow(dead_code))]
/// Depth cap for the declaration walk. tree-sitter trees can nest as deep as
/// the source does; the cap keeps a pathological file from exhausting the
/// stack (the pack stops emitting at the cap, it never panics).
pub(crate) const MAX_WALK_DEPTH: usize = 512;

/// Name given to a declaration that carries no identifier of its own (e.g.
/// `typedef struct { ... } Name;`'s inner specifier, an anonymous namespace);
/// its qualified name anchors on the file.
pub(crate) const ANONYMOUS: &str = "<anonymous>";

/// Language of one source file — the grammar pack selector (D14).
///
/// The pack variants always exist; a pack whose Cargo feature is off is simply
/// never reached ([`Lang::from_path`] does not recognize its extensions and
/// [`Lang::language`] has no grammar to hand out).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    /// TypeScript (`.ts`).
    Ts,
    /// TSX (`.tsx`). `.jsx` maps here too: JSX syntax needs the JSX-capable
    /// grammar, and the TSX dialect is a superset of JS-with-JSX.
    Tsx,
    /// JavaScript (`.js`, `.mjs`, `.cjs`).
    Js,
    /// Rust (`.rs`) — pack B.
    Rust,
    /// Go (`.go`) — pack B.
    Go,
    /// Python (`.py`) — pack B.
    Python,
    /// C (`.c`, `.h`) — pack C. `.h` is claimed by C: C++ headers use `.hpp`
    /// in the pack's extension list, and the C grammar is the superset-free
    /// reading of an unqualified `.h`.
    C,
    /// C++ (`.cpp`, `.cc`, `.cxx`, `.hpp`) — pack C.
    Cpp,
    /// Java (`.java`) — pack C.
    Java,
    /// C# (`.cs`) — pack C.
    CSharp,
    /// Ruby (`.rb`) — pack C.
    Ruby,
    /// PHP (`.php`) — pack C.
    Php,
}

impl Lang {
    /// Grammar pack for a path, or `None` when the extension is outside the
    /// enabled packs' allow-lists (the file is then not indexed at all).
    ///
    /// The pack arms are `cfg`-gated: with `--no-default-features --features
    /// "pack-ts"` this function recognizes only the anchor extensions.
    pub fn from_path(path: &Path) -> Option<Lang> {
        match path.extension()?.to_str()? {
            "ts" => Some(Lang::Ts),
            "tsx" | "jsx" => Some(Lang::Tsx),
            "js" | "mjs" | "cjs" => Some(Lang::Js),
            #[cfg(feature = "pack-b")]
            "rs" => Some(Lang::Rust),
            #[cfg(feature = "pack-b")]
            "go" => Some(Lang::Go),
            #[cfg(feature = "pack-b")]
            "py" => Some(Lang::Python),
            #[cfg(feature = "pack-c")]
            "c" | "h" => Some(Lang::C),
            #[cfg(feature = "pack-c")]
            "cpp" | "cc" | "cxx" | "hpp" => Some(Lang::Cpp),
            #[cfg(feature = "pack-c")]
            "java" => Some(Lang::Java),
            #[cfg(feature = "pack-c")]
            "cs" => Some(Lang::CSharp),
            #[cfg(feature = "pack-c")]
            "rb" => Some(Lang::Ruby),
            #[cfg(feature = "pack-c")]
            "php" => Some(Lang::Php),
            _ => None,
        }
    }

    /// Database literal of the language (see the `mq_files.language` contract).
    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Ts => "ts",
            Lang::Tsx => "tsx",
            Lang::Js => "js",
            Lang::Rust => "rust",
            Lang::Go => "go",
            Lang::Python => "python",
            Lang::C => "c",
            Lang::Cpp => "cpp",
            Lang::Java => "java",
            Lang::CSharp => "csharp",
            Lang::Ruby => "ruby",
            Lang::Php => "php",
        }
    }

    /// Lazily loaded grammar for this pack (D14: only the requested language's
    /// tables are handed to the parser), or `None` when the pack's Cargo
    /// feature is off at build time.
    pub(crate) fn language(self) -> Option<tree_sitter::Language> {
        match self {
            Lang::Ts => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Lang::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            Lang::Js => Some(tree_sitter_javascript::LANGUAGE.into()),
            other => pack_b_language(other).or_else(|| pack_c_language(other)),
        }
    }

    /// The extractor identity this pack's parses are recorded under (migration
    /// 018, round v1.7.0 T1 [S2]): the grammar crate that read the file and the
    /// version of its tables.
    ///
    /// The two are declared HERE, beside the grammar selection itself, so a pack
    /// cannot be added (or re-pinned) without saying what identity its rows
    /// carry. `parser_id` is the crate name as it appears in `Cargo.lock`, and
    /// `grammar_revision` is that crate's version — `tests/codegraph.rs`
    /// (`migration_018_records_the_extractor_identity_of_every_file`) reads the
    /// lockfile and fails when one of these literals drifts from the dependency
    /// the workspace actually builds against, so the declaration cannot become
    /// fiction.
    ///
    /// The third identity dimension — our own extraction rules — is
    /// [`super::EXTRACTOR_VERSION`], one revision for the whole extractor layer.
    pub(crate) fn parser_id(self) -> &'static str {
        match self {
            Lang::Ts | Lang::Tsx => "tree-sitter-typescript",
            Lang::Js => "tree-sitter-javascript",
            Lang::Rust => "tree-sitter-rust",
            Lang::Go => "tree-sitter-go",
            Lang::Python => "tree-sitter-python",
            Lang::C => "tree-sitter-c",
            Lang::Cpp => "tree-sitter-cpp",
            Lang::Java => "tree-sitter-java",
            Lang::CSharp => "tree-sitter-c-sharp",
            Lang::Ruby => "tree-sitter-ruby",
            Lang::Php => "tree-sitter-php",
        }
    }

    /// Version of the grammar tables [`Lang::language`] loads, matching the
    /// workspace's `Cargo.lock` (see [`Lang::parser_id`] for the pin that keeps
    /// the two honest).
    pub(crate) fn grammar_revision(self) -> &'static str {
        match self {
            Lang::Ts | Lang::Tsx => "0.23.2",
            Lang::Js => "0.23.1",
            Lang::Rust => "0.24.2",
            Lang::Go => "0.25.0",
            Lang::Python => "0.25.0",
            Lang::C => "0.24.2",
            Lang::Cpp => "0.23.4",
            Lang::Java => "0.23.5",
            Lang::CSharp => "0.24.0",
            Lang::Ruby => "0.23.1",
            Lang::Php => "0.25.2",
        }
    }
}

/// Pack B grammars (Rust, Go, Python), feature-gated.
#[cfg(feature = "pack-b")]
fn pack_b_language(lang: Lang) -> Option<tree_sitter::Language> {
    match lang {
        Lang::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
        Lang::Go => Some(tree_sitter_go::LANGUAGE.into()),
        Lang::Python => Some(tree_sitter_python::LANGUAGE.into()),
        _ => None,
    }
}

/// Pack B disabled: no grammar to load.
#[cfg(not(feature = "pack-b"))]
fn pack_b_language(_lang: Lang) -> Option<tree_sitter::Language> {
    None
}

/// Pack C grammars (C family, JVM/.NET, scripting), feature-gated.
#[cfg(feature = "pack-c")]
fn pack_c_language(lang: Lang) -> Option<tree_sitter::Language> {
    match lang {
        Lang::C => Some(tree_sitter_c::LANGUAGE.into()),
        Lang::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
        Lang::Java => Some(tree_sitter_java::LANGUAGE.into()),
        Lang::CSharp => Some(tree_sitter_c_sharp::LANGUAGE.into()),
        Lang::Ruby => Some(tree_sitter_ruby::LANGUAGE.into()),
        // `LANGUAGE_PHP` is the PHP grammar with HTML/`<?php` support — the
        // whole-file dialect a `.php` source actually uses.
        Lang::Php => Some(tree_sitter_php::LANGUAGE_PHP.into()),
        _ => None,
    }
}

/// Pack C disabled: no grammar to load.
#[cfg(not(feature = "pack-c"))]
fn pack_c_language(_lang: Lang) -> Option<tree_sitter::Language> {
    None
}

/// Extract symbols + deferred imports from one parsed tree of a pack language.
///
/// The anchor pack dispatches to its own extractor in [`crate::codegraph`];
/// this entry only sees pack languages.
pub(crate) fn extract(source: &str, tree: &Tree, rel_path: &str, lang: Lang) -> ParsedFile {
    let parsed = pack_b_extract(source, tree, rel_path, lang)
        .or_else(|| pack_c_extract(source, tree, rel_path, lang));
    match parsed {
        Some(parsed) => parsed,
        // Unreachable through `parse_file` (a disabled pack has no grammar and
        // fails there first). Defensive: report the parse, claim no symbols.
        None => parse_tree(source, tree, rel_path, |_| {}),
    }
}

#[cfg(feature = "pack-b")]
fn pack_b_extract(source: &str, tree: &Tree, rel_path: &str, lang: Lang) -> Option<ParsedFile> {
    match lang {
        Lang::Rust => Some(rust::extract(source, tree, rel_path)),
        Lang::Go => Some(go::extract(source, tree, rel_path)),
        Lang::Python => Some(python::extract(source, tree, rel_path)),
        _ => None,
    }
}

#[cfg(not(feature = "pack-b"))]
fn pack_b_extract(_source: &str, _tree: &Tree, _rel_path: &str, _lang: Lang) -> Option<ParsedFile> {
    None
}

#[cfg(feature = "pack-c")]
fn pack_c_extract(source: &str, tree: &Tree, rel_path: &str, lang: Lang) -> Option<ParsedFile> {
    match lang {
        Lang::C => Some(c_family::extract_c(source, tree, rel_path)),
        Lang::Cpp => Some(c_family::extract_cpp(source, tree, rel_path)),
        Lang::Java => Some(java::extract(source, tree, rel_path)),
        Lang::CSharp => Some(csharp::extract(source, tree, rel_path)),
        Lang::Ruby => Some(ruby::extract(source, tree, rel_path)),
        Lang::Php => Some(php::extract(source, tree, rel_path)),
        _ => None,
    }
}

#[cfg(not(feature = "pack-c"))]
fn pack_c_extract(_source: &str, _tree: &Tree, _rel_path: &str, _lang: Lang) -> Option<ParsedFile> {
    None
}

/// Run a pack extraction over one tree: collect comments/errors, hand a fresh
/// [`Pack`] to `walk`, and assemble the result.
pub(crate) fn parse_tree(
    source: &str,
    tree: &Tree,
    rel_path: &str,
    walk: impl FnOnce(&mut Pack<'_>),
) -> ParsedFile {
    let mut comments = Vec::new();
    let mut errors_count = 0i64;
    collect_comments(tree.root_node(), &mut comments, &mut errors_count);
    comments.sort_unstable();
    let mut pack = Pack::new(source, rel_path, comments);
    walk(&mut pack);
    pack.finish(errors_count)
}

/// Extraction state shared by all packs: the source text, the file anchor, the
/// comment spans (docstrings + canonical body) and the rows being built.
pub(crate) struct Pack<'a> {
    source: &'a str,
    rel_path: &'a str,
    comments: Vec<CommentSpan>,
    symbols: Vec<ParsedSymbol>,
    imports: Vec<ParsedImport>,
}

impl<'a> Pack<'a> {
    pub(crate) fn new(source: &'a str, rel_path: &'a str, comments: Vec<CommentSpan>) -> Self {
        Pack {
            source,
            rel_path,
            comments,
            symbols: Vec::new(),
            imports: Vec::new(),
        }
    }

    /// Source text of one node.
    pub(crate) fn text(&self, node: Node<'_>) -> &'a str {
        &self.source[node.byte_range()]
    }

    /// Whole source text of the file (byte-range slicing in pack helpers).
    pub(crate) fn source(&self) -> &'a str {
        self.source
    }

    /// Qualified name from a container chain: `<containers><sep><name>`, or the
    /// `<relpath>::<name>` anchor for a declaration with no name of its own.
    ///
    /// `container_sep` joins the chain itself (`.` for most languages, `::` for
    /// a Ruby constant path) and `member_sep` joins the name to it (`#` for a
    /// Ruby method, `\` for PHP members).
    pub(crate) fn qualified(
        &self,
        containers: &[String],
        container_sep: &str,
        member_sep: &str,
        name: &str,
    ) -> String {
        if name == ANONYMOUS {
            format!("{}::{name}", self.rel_path)
        } else if containers.is_empty() {
            name.to_owned()
        } else {
            format!("{}{member_sep}{name}", containers.join(container_sep))
        }
    }

    /// Record one declaration. `node` supplies the source span (a decorator
    /// wrapper may widen it), `body` the canonical-body range when the grammar
    /// exposes one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_symbol(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        name: String,
        qualified_name: String,
        is_exported: bool,
        body: Option<Node<'_>>,
        visibility: Visibility,
    ) {
        let body_node = body.unwrap_or(node);
        let body_hash = sha256::hex(
            canonical_body(
                self.source,
                body_node.start_byte(),
                body_node.end_byte(),
                &self.comments,
            )
            .as_bytes(),
        );
        let start = node.start_position();
        let end = node.end_position();
        self.symbols.push(ParsedSymbol {
            kind,
            name,
            qualified_name,
            body_hash,
            start_line: start.row as i64 + 1,
            end_line: end.row as i64 + 1,
            start_col: start.column as i64,
            end_col: end.column as i64,
            docstring: self.docstring_for(start.row),
            signature: self.signature_for(node, body),
            visibility,
            is_exported,
        });
    }

    /// One deferred import ref, positioned at `node` (the specifier or the
    /// statement that carries it).
    pub(crate) fn push_import(
        &mut self,
        ref_name: String,
        ref_qualifier: Option<String>,
        node: Node<'_>,
    ) {
        if ref_name.is_empty() {
            return;
        }
        self.imports.push(ParsedImport {
            ref_kind: "import",
            ref_name,
            ref_qualifier,
            from_line: node.start_position().row as i64 + 1,
            from_col: node.start_position().column as i64,
        });
    }

    /// Text from the declaration start to its body (whitespace collapsed): the
    /// call-shaped part a reader scans, never the body itself. A decorator
    /// wrapper's span therefore carries its decorators into the signature.
    pub(crate) fn signature_for(&self, node: Node<'_>, body: Option<Node<'_>>) -> Option<String> {
        let start = node.start_byte();
        let end = match body {
            Some(body) => body.start_byte(),
            None => {
                let text = self.text(node);
                start + text.find('\n').unwrap_or(text.len())
            }
        };
        let signature = self.source[start..end.max(start)]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        (!signature.is_empty()).then_some(signature)
    }

    /// The comment block that ends on the line directly above the declaration
    /// (a trailing comment on that line is not a docstring).
    pub(crate) fn docstring_for(&self, row: usize) -> Option<String> {
        let (start, end, _, _) = *self.comments.iter().rev().find(|(start, _, _, end_row)| {
            *end_row + 1 == row && self.leading_on_line(*start)
        })?;
        let text = clean_comment(&self.source[start..end]);
        (!text.is_empty()).then_some(text)
    }

    /// Is `byte` the first non-whitespace byte of its line?
    fn leading_on_line(&self, byte: usize) -> bool {
        let line_start = self.source[..byte]
            .rfind('\n')
            .map(|index| index + 1)
            .unwrap_or(0);
        self.source[line_start..byte].trim().is_empty()
    }

    /// Declared visibility from a grammar's modifier nodes, or `default` when
    /// the declaration carries none.
    ///
    /// Covers the shapes the packs use: Rust `visibility_modifier` (`pub`,
    /// `pub(crate)`), Java/C# `modifiers`, single-word C# `modifier` nodes and
    /// PHP `visibility_modifier`. `pub(crate)`/`pub(super)`/`pub(in ...)` are
    /// crate-restricted, modelled as the closest existing literal `protected`.
#[cfg_attr(not(any(feature = "pack-b", feature = "pack-c")), allow(dead_code))]
    pub(crate) fn modifier_visibility(&self, node: Node<'_>, default: Visibility) -> Visibility {
        for index in 0..node.child_count() {
            let Some(child) = node.child(index) else {
                continue;
            };
            if !child.kind().contains("modifier") {
                continue;
            }
            let text = self.text(child);
            if text.contains("pub(") {
                return Visibility::Protected;
            }
            for word in text.split_whitespace() {
                match word {
                    "pub" | "public" => return Visibility::Public,
                    "protected" | "internal" => return Visibility::Protected,
                    "private" => return Visibility::Private,
                    _ => {}
                }
            }
        }
        default
    }

    pub(crate) fn finish(self, errors_count: i64) -> ParsedFile {
        ParsedFile {
            symbols: self.symbols,
            imports: self.imports,
            errors_count,
        }
    }
}

/// One comment range with its line positions (docstring lookup) — tree order,
/// so the vector is sorted by start byte.
pub(crate) type CommentSpan = (usize, usize, usize, usize);

/// Collect every comment span and count ERROR/MISSING nodes in one pass.
pub(crate) fn collect_comments(node: Node<'_>, comments: &mut Vec<CommentSpan>, errors: &mut i64) {
    if node.is_error() || node.is_missing() {
        *errors += 1;
    }
    if node.kind() == "comment" || node.kind() == "line_comment" {
        comments.push((
            node.start_byte(),
            node.end_byte(),
            node.start_position().row,
            node.end_position().row,
        ));
    }
    let mut cursor = node.walk();
    if cursor.goto_first_child() {
        loop {
            collect_comments(cursor.node(), comments, errors);
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
}

/// Canonical body text (the `body_hash` contract): comment ranges removed,
/// every line end-trimmed, lines that held only a comment dropped,
/// leading/trailing blank lines dropped. Whitespace inside the body is
/// preserved.
fn canonical_body(source: &str, start: usize, end: usize, comments: &[CommentSpan]) -> String {
    if start >= end {
        return String::new();
    }
    let first = comments.partition_point(|(_, comment_end, _, _)| *comment_end <= start);
    let last = comments.partition_point(|(comment_start, _, _, _)| *comment_start < end);
    let relevant = &comments[first..last];

    let mut lines: Vec<String> = Vec::new();
    let mut line_start = start;
    loop {
        let line_end = match source[line_start..end].find('\n') {
            Some(offset) => line_start + offset,
            None => end,
        };
        let mut visible = String::new();
        let mut covered = false;
        for (offset, ch) in source[line_start..line_end].char_indices() {
            let absolute = line_start + offset;
            let in_comment = relevant
                .iter()
                .any(|(comment_start, comment_end, _, _)| {
                    absolute >= *comment_start && absolute < *comment_end
                });
            if in_comment {
                covered = true;
            } else {
                visible.push(ch);
            }
        }
        let trimmed = visible.trim_end();
        if !(covered && trimmed.trim().is_empty()) {
            lines.push(trimmed.to_owned());
        }
        if line_end >= end {
            break;
        }
        line_start = line_end + 1;
        if line_start >= end {
            break;
        }
    }

    let start_of_text = lines
        .iter()
        .position(|line| !line.is_empty())
        .unwrap_or(lines.len());
    let end_of_text = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(start_of_text, |index| index + 1);
    lines[start_of_text..end_of_text].join("\n")
}

/// Docstring text of a comment node: marker and leading `*`/`//` gutters
/// stripped.
fn clean_comment(text: &str) -> String {
    let text = text.trim();
    let text = text
        .strip_prefix("/**")
        .or_else(|| text.strip_prefix("/*"))
        .or_else(|| text.strip_prefix("///"))
        .or_else(|| text.strip_prefix("//"))
        .unwrap_or(text);
    let text = text.strip_suffix("*/").unwrap_or(text);
    text.lines()
        .map(|line| {
            let line = line.trim();
            line.strip_prefix('*').unwrap_or(line).trim()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `body` field of a declaration, when the grammar has one.
pub(crate) fn body_of(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("body")
}

/// First direct named child whose kind is in `kinds`.
#[cfg_attr(not(any(feature = "pack-b", feature = "pack-c")), allow(dead_code))]
pub(crate) fn first_named_child_of<'t>(node: Node<'t>, kinds: &[&str]) -> Option<Node<'t>> {
    (0..node.child_count())
        .filter_map(|index| node.child(index))
        .find(|child| child.is_named() && kinds.contains(&child.kind()))
}

/// Import specifier without its quotes.
pub(crate) fn unquote(text: &str) -> String {
    text.trim_matches(|ch| ch == '"' || ch == '\'' || ch == '`')
        .to_owned()
}

/// Last path-like segment of a name (`std::collections::HashMap<T>` ->
/// `HashMap`, `App\Support\Helper` -> `Helper`): the anchor a qualified name
/// can use. Generic arguments are dropped.
#[cfg_attr(not(any(feature = "pack-b", feature = "pack-c")), allow(dead_code))]
pub(crate) fn simple_name(text: &str) -> String {
    let text = text.trim();
    let text = text.split('<').next().unwrap_or(text);
    let tail = text
        .rsplit([':', '\\', '.', '/'])
        .next()
        .unwrap_or(text);
    tail.trim().to_owned()
}
