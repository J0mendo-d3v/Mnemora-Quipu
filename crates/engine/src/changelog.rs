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
//! ## S3 version-drift coupling (task R2)
//!
//! [`couple_changelog_drift`] runs AFTER [`ingest_changelog`] and writes no
//! version row: it reads that observation back through the returned
//! `source_id` ([`versions_for_source`]) and compares the file's latest numeric
//! version with every effective adoption of the same scope (the
//! `mq_library_adoptions` row `registry::latest_adoptions` reads: latest per
//! `(manifest_path, library)`).
//!
//! **The latest numeric version** is the highest block in the file whose token
//! is numeric, compared by its numeric groups — the maximum, not the first
//! block, so an ascending `RELEASES` file is compared as honestly as a
//! newest-first `CHANGELOG.md`. A tie keeps the block that appears first. A
//! named block (`Unreleased`) carries no numeric group, so it is never the
//! latest numeric version: it cannot match and cannot look newer.
//!
//! **What "exceeds" means.** One leading `v`/`V` is dropped and the
//! `-prerelease` / `+build` suffix is dropped with it, then the dot-separated
//! groups are compared as integers with missing groups read as zero, so `18.2`
//! equals `18.2.0` and `v1.2.3` equals `1.2.3`. Pre-release **ordering** is out
//! of scope (there is no semver crate and the tag grammar carries no precedence
//! rules here): a suffix never makes a version newer or older, it only
//! disappears from the comparison, so `2.0.0-rc.1` equals `2.0.0`. An adoption
//! whose stored version is not a numeric token group (`^18.2.0`, `latest`, the
//! empty string of a manifest that declares no version) states no exact version
//! and is skipped, never guessed at.
//!
//! | comparison with the latest numeric version | effect |
//! | --- | --- |
//! | no comparable adoption is below it and at least one equals it | `matched`: freshness OK, no candidate, no write |
//! | at least one adoption is below it | ONE `fact_revalidation` candidate per library, naming the library, its adopted version(s), the seen version, the changelog path, the block's line range and the verbatim heading |
//! | every adoption is above it | nothing: a changelog behind its adoption is not drift |
//! | the file lists no numeric version | nothing: no coupling, no candidate (an unversioned changelog is not an error) |
//!
//! **Freshness OK is T7's own no-op arm.** The version_drift engine only ever
//! writes the negative state — a bumped adoption flags the facts citing that
//! library `at_review` / `needs_review` — so a version the changelog confirms
//! needs no new vocabulary and changes no row: it is the same "nothing to
//! propagate" state T7 reaches when a re-scanned manifest declares the adoption
//! it already has. Writing `derived_freshness = 'active'` from here would
//! silently clear a reviewer's flag, which D11 reserves for the human decision.
//!
//! **One typed kind, reused.** A drift is the candidate kind T7 already raises
//! for a version bump: [`CandidateKind::FactRevalidation`], provenance
//! `derived`, reason `version_drift <library> <adopted>→<seen>` (T7's exact
//! reason format), so the review queue keeps one vocabulary and
//! [`crate::store::freshness::decide_candidate`] treats it as before — a
//! payload without an integer `fact_id` moves no fact.
//!
//! **Ambiguity is carried, never guessed.** A library can be adopted at more
//! than one version in one scope (two manifests). Then no adoption is
//! authoritative, so the candidate names every effective adoption in its
//! payload (and puts all of them in the reason, comma-separated) instead of
//! picking one. **One pending candidate per drift:** a re-run of the same
//! coupling — the same library, adopted versions and seen version — reuses the
//! proposal that is still open instead of duplicating it, and a decided one is
//! never reused, so the next observation queues a fresh candidate (the same
//! `status = 'pending'` boundary `restamp_pending_candidate` draws).
//!
//! **Scope isolation** is the SQL filter, not a caller promise: adoptions are
//! read under the coupling's own scope, so one project's changelog can never
//! couple another project's adoption.
//!
//! RED STEP (done): the API shipped with empty parser results, an ingest that
//! wrote nothing and a coupling that returned an empty outcome, so
//! `tests/changelog.rs` and `tests/changelog_drift.rs` observed their intended
//! failures before these implementations landed.

use std::cmp::Ordering;

use rusqlite::{Connection, OptionalExtension, params};

use crate::knowledge::{EvidenceRef, json_string, resolve_source};
use crate::scope::{ScopeId, sha256};
use crate::store::freshness::{
    CandidateKind, CandidateProvenance, NewCandidate, propose_review_candidate,
};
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

// ---------------------------------------------------------------------------
// Version-drift coupling (S3, task R2)
// ---------------------------------------------------------------------------

/// One effective adoption of a library — the `mq_library_adoptions` row that
/// currently speaks for it in one manifest (latest by `declared_at`, the row
/// `registry::latest_adoptions` reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAdoption {
    pub manifest_path: String,
    /// The declared version verbatim (`18.2.0`, `^18.2.0`, `>=1.0`; the pin
    /// operator is already stripped by the registry parsers).
    pub version: String,
}

/// One library whose adopted version the changelog's latest numeric version
/// equals: freshness OK, so no candidate and no write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdoptionMatch {
    pub library: String,
    /// The adopted version the file confirms, verbatim.
    pub version: String,
}

/// One library the changelog lists a newer version of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenDrift {
    pub library: String,
    /// Ecosystem of the library identity (npm `react` is not cargo `react`).
    pub ecosystem: String,
    /// Every effective adoption the comparison saw, in manifest-path order.
    /// One entry is unambiguous; two or more ARE the ambiguity the candidate
    /// carries instead of picking one.
    pub adopted_versions: Vec<EffectiveAdoption>,
    /// The file's latest numeric version, verbatim (`1.3.0`, `v1.3.0`).
    pub seen_version: String,
    pub changelog_path: String,
    pub line_start: i64,
    pub line_end: i64,
    /// The block heading exactly as the file writes it.
    pub heading: String,
}

/// Outcome of [`couple_changelog_drift`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogDrift {
    /// The latest numeric version the file lists; `None` when it lists none.
    pub latest: Option<String>,
    /// Libraries the file confirms at their adopted version.
    pub matched: Vec<AdoptionMatch>,
    /// Libraries the file is ahead of, in library-name order.
    pub drifts: Vec<SeenDrift>,
    /// The `fact_revalidation` candidate that represents each drift — raised by
    /// this call, or the identical one still pending. Empty when nothing
    /// drifted.
    pub review_candidate_ids: Vec<i64>,
}

/// Couple one ingested changelog observation to the scope's adopted versions
/// (S3): confirm matches, raise one typed candidate per library the file is
/// ahead of. See the module docs for the comparison rule, the "freshness OK is
/// a no-op" decision and the pending-proposal boundary.
///
/// `content` is the same text that was handed to [`ingest_changelog`]: the
/// heading line is read from it at the stored 1-based `line_start`, so the
/// evidence in the candidate is what the file says, never a reconstruction.
/// A stored block whose line is absent from `content` names no heading, so the
/// coupling reports nothing rather than a fabricated one.
pub fn couple_changelog_drift(
    conn: &Connection,
    scope: &ScopeId,
    ingest: &ChangelogIngest,
    content: &str,
) -> rusqlite::Result<ChangelogDrift> {
    let mut outcome = ChangelogDrift {
        latest: None,
        matched: Vec::new(),
        drifts: Vec::new(),
        review_candidate_ids: Vec::new(),
    };
    // The observation, not "every row of the path": a re-ingested file is a
    // second observation, and only this one's blocks are compared.
    let rows = versions_for_source(conn, ingest.source_id)?;
    let Some((block, tokens)) = latest_numeric_block(&rows) else {
        return Ok(outcome);
    };
    outcome.latest = Some(block.version_label.clone());
    let Some(line_start) = block.line_start else {
        return Ok(outcome);
    };
    // No heading in the text this observation was parsed from means no
    // verbatim evidence; the coupling reports nothing rather than a fake one.
    let Some(heading) = heading_line(content, line_start) else {
        return Ok(outcome);
    };
    let line_end = block.line_end.unwrap_or(line_start);

    for (library, ecosystem, adoptions) in effective_adoptions(conn, scope)? {
        let mut below = false;
        let mut equal: Option<&EffectiveAdoption> = None;
        for adoption in &adoptions {
            // An adoption that states no exact version (`^18.2.0`, `latest`,
            // the empty string) is not comparable and is skipped.
            let Some(adopted_tokens) = numeric_tokens(&adoption.version) else {
                continue;
            };
            match compare_tokens(&adopted_tokens, &tokens) {
                Ordering::Less => below = true,
                Ordering::Equal => equal = equal.or(Some(adoption)),
                Ordering::Greater => {}
            }
        }
        if !below {
            // A file behind every adoption is not drift; a file equal to one
            // confirms that adoption as current (freshness OK, no write).
            if let Some(equal) = equal {
                outcome.matched.push(AdoptionMatch {
                    library: library.clone(),
                    version: equal.version.clone(),
                });
            }
            continue;
        }
        let drift = SeenDrift {
            library: library.clone(),
            ecosystem: ecosystem.clone(),
            adopted_versions: adoptions,
            seen_version: block.version_label.clone(),
            changelog_path: block.uri.clone(),
            line_start,
            line_end,
            heading: heading.clone(),
        };
        let reason = drift_reason(&drift);
        // One pending candidate per library and drift: a re-run reuses the open
        // proposal, a decided one is never rewritten (the boundary
        // `restamp_pending_candidate` draws).
        let candidate_id = match pending_drift_candidate(conn, scope, &library, &reason)? {
            Some(id) => id,
            None => {
                let payload = drift_payload(&drift);
                propose_review_candidate(
                    conn,
                    scope,
                    &NewCandidate {
                        kind: CandidateKind::FactRevalidation,
                        provenance: CandidateProvenance::Derived,
                        payload_json: &payload,
                        proposed_a: Some(&library),
                        proposed_b: None,
                        reason: Some(&reason),
                    },
                )?
                .id
            }
        };
        outcome.review_candidate_ids.push(candidate_id);
        outcome.drifts.push(drift);
    }
    Ok(outcome)
}

/// Every effective adoption of the scope, grouped by library identity
/// (`mq_libraries` row: name + ecosystem) and ordered by `(name, ecosystem,
/// manifest path)` — the same "latest per `(manifest_path, library)`" rows
/// `registry::latest_adoptions` reads, across every manifest of the scope.
fn effective_adoptions(
    conn: &Connection,
    scope: &ScopeId,
) -> rusqlite::Result<Vec<(String, String, Vec<EffectiveAdoption>)>> {
    let mut statement = conn.prepare(
        "SELECT l.name, l.ecosystem, a.manifest_path, a.version
         FROM mq_library_adoptions a
         JOIN mq_libraries l ON l.id = a.library_id
         WHERE a.scope_id = ?1
           AND a.id = (
               SELECT b.id FROM mq_library_adoptions b
               WHERE b.scope_id = a.scope_id
                 AND b.manifest_path = a.manifest_path
                 AND b.library_id = a.library_id
               ORDER BY b.declared_at DESC, b.id DESC
               LIMIT 1
           )
         ORDER BY l.name, l.ecosystem, a.manifest_path",
    )?;
    let rows = statement
        .query_map(params![scope.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut grouped: Vec<(String, String, Vec<EffectiveAdoption>)> = Vec::new();
    for (library, ecosystem, manifest_path, version) in rows {
        let adoption = EffectiveAdoption { manifest_path, version };
        match grouped.last_mut() {
            Some((name, group_ecosystem, adoptions))
                if *name == library && *group_ecosystem == ecosystem =>
            {
                adoptions.push(adoption);
            }
            _ => grouped.push((library, ecosystem, vec![adoption])),
        }
    }
    Ok(grouped)
}

/// The block with the highest numeric version; on a tie the first block in file
/// order. `None` when the file lists no numeric block.
fn latest_numeric_block(rows: &[StoredVersion]) -> Option<(&StoredVersion, Vec<u64>)> {
    let mut latest: Option<(&StoredVersion, Vec<u64>)> = None;
    for row in rows {
        let Some(tokens) = numeric_tokens(&row.version_label) else {
            continue;
        };
        match &latest {
            Some((_, best)) if compare_tokens(&tokens, best) != Ordering::Greater => {}
            _ => latest = Some((row, tokens)),
        }
    }
    latest
}

/// Numeric token groups of `version`: one leading `v`/`V` and any
/// `-prerelease` / `+build` suffix are dropped, then the dot-separated groups
/// are read as integers. `None` for a version that states no numeric groups
/// (`Unreleased`, `^18.2.0`, `latest`, the empty string).
fn numeric_tokens(version: &str) -> Option<Vec<u64>> {
    let core = without_v(version.trim());
    let core = &core[..core.find(['-', '+']).unwrap_or(core.len())];
    let mut tokens = Vec::new();
    for group in core.split('.') {
        if group.is_empty() || !group.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        tokens.push(group.parse::<u64>().ok()?);
    }
    (!tokens.is_empty()).then_some(tokens)
}

/// Compare two numeric token groups, a missing group reading as zero (so `18.2`
/// equals `18.2.0`).
fn compare_tokens(left: &[u64], right: &[u64]) -> Ordering {
    for index in 0..left.len().max(right.len()) {
        let ordering = left
            .get(index)
            .copied()
            .unwrap_or(0)
            .cmp(&right.get(index).copied().unwrap_or(0));
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    Ordering::Equal
}

/// The heading line of `content` at the stored 1-based `line_start`, trailing
/// whitespace trimmed — the line as the file writes it.
fn heading_line(content: &str, line_start: i64) -> Option<String> {
    let index = usize::try_from(line_start).ok()?.checked_sub(1)?;
    content.lines().nth(index).map(|line| line.trim_end().to_owned())
}

/// The candidate reason: T7's `version_drift <library> <from>→<to>` format, with
/// every adopted version (comma-separated, manifest-path order) when the library
/// is adopted more than once.
fn drift_reason(drift: &SeenDrift) -> String {
    let adopted = drift
        .adopted_versions
        .iter()
        .map(|adoption| adoption.version.as_str())
        .collect::<Vec<_>>()
        .join(",");
    format!("version_drift {} {}→{}", drift.library, adopted, drift.seen_version)
}

/// The candidate payload: the library identity, every effective adoption (one
/// entry = unambiguous, several = the ambiguity itself) and the evidence triple
/// (seen version, changelog path, line range, verbatim heading).
fn drift_payload(drift: &SeenDrift) -> String {
    let adoptions = drift
        .adopted_versions
        .iter()
        .map(|adoption| {
            format!(
                "{{\"manifest_path\":{},\"version\":{}}}",
                json_string(&adoption.manifest_path),
                json_string(&adoption.version)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"library\":{},\"ecosystem\":{},\"adopted_versions\":[{}],\"seen_version\":{},\"changelog_path\":{},\"line_start\":{},\"line_end\":{},\"heading\":{}}}",
        json_string(&drift.library),
        json_string(&drift.ecosystem),
        adoptions,
        json_string(&drift.seen_version),
        json_string(&drift.changelog_path),
        drift.line_start,
        drift.line_end,
        json_string(&drift.heading),
    )
}

/// The id of the still-pending proposal that already names this drift, if any.
/// The identity is the reason plus the proposed library — the same pair the
/// queue shows a reviewer.
fn pending_drift_candidate(
    conn: &Connection,
    scope: &ScopeId,
    library: &str,
    reason: &str,
) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM mq_review_candidates
          WHERE scope_id = ?1 AND kind = ?2 AND status = 'pending'
            AND COALESCE(proposed_a, '') = ?3 AND COALESCE(reason, '') = ?4
          ORDER BY id LIMIT 1",
        params![scope.to_string(), CandidateKind::FactRevalidation.as_str(), library, reason],
        |row| row.get(0),
    )
    .optional()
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
