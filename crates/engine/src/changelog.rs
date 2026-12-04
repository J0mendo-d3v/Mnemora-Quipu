//! Changelog / release-notes version blocks — round `release-notes-ingestion`,
//! task R1 [S1,S2] (contracts in `odd/tasks/release-notes-ingestion.md`).
//!
//! Deterministic and dependency-free: no regex crate, no markdown crate, no
//! semver crate. The accepted heading subset is scanned by hand exactly like
//! the D26 manifest parsers in [`crate::registry`], and nothing here asks a
//! model, a network peer or a shell what a file says.
//!
//! ## S1 scope: the first-party file only
//!
//! This module is handed one repo-relative path plus its text; it never
//! discovers a file and never opens an URL. The committed engineering target is
//! a repository's own `CHANGELOG*.md` / `RELEASES` file at the repo root
//! (first-party, deterministic). A manifest-adopted library's changelog
//! (second-party) would arrive from a remote repository, so it stays a
//! **documented candidate**, not implemented scope (decision L1): nothing in
//! this module would have to change for it — the caller supplies the bytes —
//! but nothing here fetches them either.
//!
//! ## Accepted heading conventions
//!
//! A **version block** starts at an ATX heading of level 1 or 2 (`#`/`##`),
//! up to three spaces of indentation, with an optional closing `#` run. Level 3
//! and deeper headings are body sections (`### Added`, `### Fixed`), never
//! blocks. The heading is a version block when its text is one of:
//!
//! | heading | version string |
//! | --- | --- |
//! | `## [1.2.3] - 2024-01-15` (keep-a-changelog) | `1.2.3` |
//! | `## [v1.2.3]` / `## v1.2.3 - 2024-01-15` | `v1.2.3` |
//! | `## 1.2.3` | `1.2.3` |
//! | `# Version 1.2.3` | `1.2.3` |
//! | `# 1.2.3` (RELEASES convention) | `1.2.3` |
//! | `## [Unreleased]` / `## Unreleased` | `Unreleased` |
//!
//! The version string is stored **verbatim**: the brackets and the trailing
//! date are heading syntax and are dropped, but a `v` prefix is kept as
//! written and no component is normalized or padded. A `Version` word before
//! the token is heading syntax too (`# Version 1.2.3` → `1.2.3`).
//!
//! The version token grammar is the loose, semver-ish one S2 asks for:
//! `v?` then two to four dot-separated numeric components, then an optional
//! `-prerelease` and `+build` suffix of ASCII alphanumerics, `.`, `-`, `+`.
//! Two components are the minimum, so a bare number heading (`## 2024`, a
//! year, an issue count) is never mistaken for a version. Everything after the
//! token — `- 2024-01-15`, `(2024-01-15)`, a release name — is ignored.
//!
//! ### `Unreleased` is a block, not a version
//!
//! keep-a-changelog files start with `## [Unreleased]`. It is kept as a block
//! with the literal word as its version string (`Unreleased`, verbatim, as the
//! file wrote it) because S9/D25 never deletes evidence and the block is where
//! the next release's notes live. It is the ONE named word accepted; any other
//! unversioned heading (`## Release notes`, `## Changelog`) is not a block, so
//! prose headings cannot flood the table. Consumers comparing a block against
//! an adopted version compare numeric tokens, so a named block never matches
//! and never looks "newer" (S3, task R2).
//!
//! ## Block extent, body, footers
//!
//! A block runs from its heading to the next heading at the same or a shallower
//! level, or to the end of the file; deeper headings belong to it. So the
//! `### Added` list of a keep-a-changelog entry counts as that entry's body. A
//! link-reference definition line also ends the body: those definitions are
//! file-level footers, not content, and the last entry of a keep-a-changelog
//! file would otherwise swallow all of them into its line range.
//!
//! `body_bullets` counts body lines whose first non-blank character is `-`,
//! `*` or `+` followed by a space or tab. Fenced code blocks are not
//! special-cased (a `- ` line inside a fence counts): the count is a document
//! shape signal, not a rendering claim.
//!
//! `line_start` is the heading's line, `line_end` the last non-blank line of
//! the body (`line_start` itself when the body is empty). Both are 1-based.
//!
//! Link-reference footers (`[1.2.3]: https://.../compare/v1.2.2...v1.2.3`, the
//! keep-a-changelog convention) are parsed as **evidence only**: the
//! destination is stored verbatim next to the block it names and is never
//! requested — the engine performs no network I/O (D24-H3, D27-PA3). A footer
//! is matched to a block by its exact token first, then ignoring a single
//! leading `v`/`V`, so `## [v1.2.3]` finds `[1.2.3]:`.
//!
//! ## Storage (S2): provenance rows, never a paraphrase
//!
//! [`ingest_changelog`] writes one `mq_sources` row for the file
//! (`source_type = 'changelog'`, `uri` = the given path, `content_hash` =
//! SHA-256 of the whole text) and one `mq_source_versions` row per block
//! carrying the version string, the line range, the body bullet count and the
//! footer destination (migration 012). The row is the provenance: no summary,
//! no rewritten title, nothing that is not literally in the file.
//!
//! Identity is `(file hash, version)` through the migration-012 unique index,
//! so re-parsing the same content inserts **zero** new rows (S5 pin), while an
//! edited file — a new `mq_sources` row, because the source identity includes
//! the hash — appends a new observation instead of rewriting the old one.
//!
//! ## What R1 deliberately does NOT do
//!
//! `mq_library_adoptions` is untouched: mapping a block to an adopted library
//! version, and raising a `version_drift` candidate when a changelog is ahead
//! of the adoption, is S3 and belongs to task R2. This module stops at
//! parsing and storage.
//!
//! RED STEP (done): the API shipped with empty parser results and an
//! ingest that wrote nothing, so `tests/changelog.rs` observed its parser and
//! idempotency assertions failing before these implementations landed.

use rusqlite::{Connection, OptionalExtension, params};

use crate::knowledge::{EvidenceRef, resolve_source};
use crate::scope::{ScopeId, sha256};
use crate::store::scope_bindings::ensure_scope;

/// `mq_sources.source_type` of a changelog file observation (frozen literal).
pub const CHANGELOG_SOURCE_TYPE: &str = "changelog";

/// One version block found in a changelog file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogVersion {
    /// The version string exactly as the heading writes it (`1.2.3`,
    /// `v1.2.3`, `Unreleased`).
    pub version: String,
    /// 1-based line of the version heading.
    pub line_start: i64,
    /// 1-based last line of the block body (`>= line_start`).
    pub line_end: i64,
    /// Bullet lines in the block body (see the module docs for the rule).
    pub body_bullets: i64,
    /// Destination of the matching link-reference footer, verbatim. Evidence
    /// only: never fetched.
    pub link_url: Option<String>,
}

/// One link-reference definition line (`[token]: destination`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkReference {
    /// The bracketed token, verbatim.
    pub token: String,
    /// The destination, verbatim (`<...>` angle brackets stripped).
    pub url: String,
    /// 1-based line of the definition.
    pub line: i64,
}

/// Parse result of one changelog file: its version blocks in file order plus
/// every link-reference definition it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogParse {
    pub versions: Vec<ChangelogVersion>,
    pub link_references: Vec<LinkReference>,
}

/// One stored version row as the database renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredVersion {
    pub id: i64,
    pub source_id: i64,
    /// The changelog file path the row was derived from.
    pub uri: String,
    pub version_label: String,
    /// SHA-256 of the whole changelog file at parse time.
    pub content_hash: Option<String>,
    pub line_start: Option<i64>,
    pub line_end: Option<i64>,
    pub body_bullets: Option<i64>,
    pub link_url: Option<String>,
}

/// Outcome of one version insert: the stored row plus whether this call
/// inserted it (re-parsing the same content is idempotent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedVersion {
    pub version: StoredVersion,
    pub created: bool,
}

/// Outcome of [`ingest_changelog`]: the file observation plus one entry per
/// parsed block, in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogIngest {
    pub source_id: i64,
    /// SHA-256 of the text that was parsed.
    pub content_hash: String,
    pub recorded: Vec<RecordedVersion>,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Extract the version blocks of `content` in file order. A file with no
/// version block yields an empty `versions` list — an unversioned changelog is
/// a valid document, never an error.
pub fn parse_changelog(content: &str) -> ChangelogParse {
    let lines: Vec<&str> = content.lines().collect();
    let mut link_references = Vec::new();
    // 0-based index of every footer definition: a file-level footer ends the
    // body of the block it follows, so it is tracked next to the headings.
    let mut footer_lines = Vec::new();
    let mut headings = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(reference) = link_reference(line, index) {
            footer_lines.push(index);
            link_references.push(reference);
            continue;
        }
        let Some((level, text)) = atx_heading(line) else {
            continue;
        };
        // Level 3 and deeper headings are body sections (`### Added`): they
        // belong to the block they sit in and never open one.
        let token = if level <= 2 { version_token(text) } else { None };
        headings.push(Heading { index, level, token });
    }

    let mut versions = Vec::new();
    for (position, heading) in headings.iter().enumerate() {
        let Some(token) = heading.token.as_deref() else {
            continue;
        };
        let next_heading = headings[position + 1..]
            .iter()
            .find(|next| next.level <= heading.level)
            .map_or(lines.len(), |next| next.index);
        let next_footer = footer_lines
            .iter()
            .copied()
            .find(|footer| *footer > heading.index)
            .unwrap_or(lines.len());
        let body = heading.index + 1..next_heading.min(next_footer);
        let line_end = lines[body.clone()]
            .iter()
            .rposition(|line| !line.trim().is_empty())
            .map_or(heading.index, |offset| heading.index + 1 + offset);
        let body_bullets = lines[body].iter().filter(|line| is_bullet(line)).count();
        versions.push(ChangelogVersion {
            version: token.to_owned(),
            line_start: heading.index as i64 + 1,
            line_end: line_end as i64 + 1,
            body_bullets: body_bullets as i64,
            link_url: footer_url(token, &link_references),
        });
    }
    ChangelogParse { versions, link_references }
}

/// One ATX heading of the document: its 0-based line, level and — when the
/// heading opens a version block — the verbatim version string.
struct Heading {
    index: usize,
    level: usize,
    token: Option<String>,
}

/// The word a `# Version 1.2.3` heading puts before its version token.
const VERSION_WORD: &str = "version";

/// Level and text of an ATX heading; `None` for every other line.
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let content = line.trim_start_matches(' ');
    if line.len() - content.len() > 3 {
        return None;
    }
    let level = content.chars().take_while(|ch| *ch == '#').count();
    if level == 0 || level > 6 {
        return None;
    }
    let rest = &content[level..];
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    // A closing `#` run is heading syntax, not text.
    Some((level, rest.trim().trim_end_matches('#').trim_end()))
}

/// The version string of one heading text, verbatim, when the heading is a
/// version block (the shapes are listed in the module docs).
fn version_token(text: &str) -> Option<String> {
    let text = text.trim();
    let text = match text.get(..VERSION_WORD.len()) {
        Some(word)
            if word.eq_ignore_ascii_case(VERSION_WORD)
                && text[VERSION_WORD.len()..].starts_with([' ', '\t']) =>
        {
            text[VERSION_WORD.len()..].trim_start()
        }
        _ => text,
    };
    if let Some(inner) = text.strip_prefix('[') {
        let end = inner.find(']')?;
        return accepted_token(inner[..end].trim());
    }
    accepted_token(text.split_whitespace().next()?)
}

/// A heading token is a version when it is the loose dotted form or the single
/// accepted name `Unreleased`.
fn accepted_token(token: &str) -> Option<String> {
    if token.eq_ignore_ascii_case("unreleased") || is_version_token(token) {
        Some(token.to_owned())
    } else {
        None
    }
}

/// Loose, semver-ish token: `v?` then two to four dot-separated numeric
/// components, then an optional `-prerelease` / `+build` suffix.
fn is_version_token(token: &str) -> bool {
    let core_and_suffix = without_v(token);
    let core_end = core_and_suffix
        .find(['-', '+'])
        .unwrap_or(core_and_suffix.len());
    let (core, suffix) = core_and_suffix.split_at(core_end);
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 2 || parts.len() > 4 {
        return false;
    }
    if !parts
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    suffix
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '+' | '.'))
}

/// The token without one leading `v`/`V` (the prefix is kept in the stored
/// version string, but it is ignored when a footer is matched).
fn without_v(token: &str) -> &str {
    token
        .strip_prefix('v')
        .or_else(|| token.strip_prefix('V'))
        .unwrap_or(token)
}

/// A bullet line: `-`, `*` or `+` followed by a space or tab, after the
/// indentation.
fn is_bullet(line: &str) -> bool {
    let mut chars = line.trim_start().chars();
    matches!(chars.next(), Some('-' | '*' | '+'))
        && chars.next().is_some_and(|ch| ch == ' ' || ch == '\t')
}

/// One `[token]: destination` definition line (at most three spaces of
/// indentation). The destination is captured verbatim and never requested.
fn link_reference(line: &str, index: usize) -> Option<LinkReference> {
    let content = line.trim_start_matches(' ');
    if line.len() - content.len() > 3 {
        return None;
    }
    let rest = content.strip_prefix('[')?;
    let end = rest.find(']')?;
    let token = rest[..end].trim();
    if token.is_empty() {
        return None;
    }
    let destination = rest[end + 1..].trim_start().strip_prefix(':')?.trim_start();
    let destination = destination.split_whitespace().next()?;
    let url = destination
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_owned();
    Some(LinkReference { token: token.to_owned(), url, line: index as i64 + 1 })
}

/// Destination of the footer that names `token`: the exact token first, then
/// the same token ignoring a single leading `v`/`V` on either side.
fn footer_url(token: &str, references: &[LinkReference]) -> Option<String> {
    if let Some(reference) = references
        .iter()
        .find(|reference| reference.token == token)
    {
        return Some(reference.url.clone());
    }
    let bare = without_v(token);
    references
        .iter()
        .find(|reference| without_v(&reference.token) == bare)
        .map(|reference| reference.url.clone())
}

// ---------------------------------------------------------------------------
// Storage (S2)
// ---------------------------------------------------------------------------

/// Record every version block of one changelog file, all inside the caller's
/// transaction: one `mq_sources` observation for the file plus one
/// `mq_source_versions` row per block. Returns the same rows on a repeat with
/// the same content (`created = false`), which is the S5 idempotency pin.
pub fn ingest_changelog(
    conn: &Connection,
    scope: &ScopeId,
    path: &str,
    content: &str,
) -> rusqlite::Result<ChangelogIngest> {
    let content_hash = sha256::hex(content.as_bytes());
    let source_id = observe_file(conn, scope, path, &content_hash)?;
    let parse = parse_changelog(content);
    let mut recorded = Vec::with_capacity(parse.versions.len());
    for version in &parse.versions {
        recorded.push(record_version(conn, source_id, &content_hash, version)?);
    }
    Ok(ChangelogIngest { source_id, content_hash, recorded })
}

/// Stored version rows of one file observation, ordered by row id (file order
/// of the parse that produced them).
pub fn versions_for_source(
    conn: &Connection,
    source_id: i64,
) -> rusqlite::Result<Vec<StoredVersion>> {
    let mut statement = conn.prepare(
        "SELECT v.id, v.source_id, s.uri, v.version_label, v.content_hash,
                v.line_start, v.line_end, v.body_bullets, v.link_url
         FROM mq_source_versions v
         JOIN mq_sources s ON s.id = v.source_id
         WHERE v.source_id = ?1
         ORDER BY v.id",
    )?;
    let rows = statement
        .query_map(params![source_id], read_stored_version)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Resolve-or-create the `mq_sources` observation of one changelog file,
/// deduped by the shared writer's `(scope, source_type, uri, content_hash)`
/// identity (migration 004's unique index).
fn observe_file(
    conn: &Connection,
    scope: &ScopeId,
    path: &str,
    content_hash: &str,
) -> rusqlite::Result<i64> {
    let scope_row = ensure_scope(conn, scope)?;
    resolve_source(
        conn,
        scope_row,
        &EvidenceRef {
            source_type: CHANGELOG_SOURCE_TYPE,
            uri: path,
            locator: None,
            excerpt: None,
            content_hash: Some(content_hash),
            episode_ref_id: None,
        },
    )
}

/// Append one block under a resolved file observation; the migration-012
/// unique index makes a repeated `(hash, version)` a no-op instead of a
/// duplicate.
fn record_version(
    conn: &Connection,
    source_id: i64,
    content_hash: &str,
    version: &ChangelogVersion,
) -> rusqlite::Result<RecordedVersion> {
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO mq_source_versions
             (source_id, content_hash, version_label, line_start, line_end,
              body_bullets, link_url)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            source_id,
            content_hash,
            version.version,
            version.line_start,
            version.line_end,
            version.body_bullets,
            version.link_url,
        ],
    )?;
    let stored = conn
        .query_row(
            "SELECT v.id, v.source_id, s.uri, v.version_label, v.content_hash,
                    v.line_start, v.line_end, v.body_bullets, v.link_url
             FROM mq_source_versions v
             JOIN mq_sources s ON s.id = v.source_id
             WHERE v.source_id = ?1
               AND COALESCE(v.content_hash, '') = ?2
               AND v.version_label = ?3
             ORDER BY v.id LIMIT 1",
            params![source_id, content_hash, version.version],
            read_stored_version,
        )
        .optional()?
        .expect("the version row was just inserted or already existed");
    Ok(RecordedVersion { version: stored, created: inserted == 1 })
}

fn read_stored_version(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredVersion> {
    Ok(StoredVersion {
        id: row.get(0)?,
        source_id: row.get(1)?,
        uri: row.get(2)?,
        version_label: row.get(3)?,
        content_hash: row.get(4)?,
        line_start: row.get(5)?,
        line_end: row.get(6)?,
        body_bullets: row.get(7)?,
        link_url: row.get(8)?,
    })
}
