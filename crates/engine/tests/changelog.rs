//! Integration tests for the R1 changelog parser and its provenance rows
//! (round `release-notes-ingestion` [S1,S2,S5-parts],
//! `odd/tasks/release-notes-ingestion.md`). Each test names the rule it covers:
//! - S2 heading conventions, one fixture each: keep-a-changelog
//!   (`## [1.2.3] - 2024-01-15` with `###` sections and footer definitions),
//!   plain `## 1.2.3`, `# Version 1.2.3`, `## [v1.2.3]`/`## v1.2.3`, and the
//!   keep-a-changelog footer block — pinned by exact version strings, exact
//!   line ranges and exact body bullet counts (verbatim, never normalized);
//! - a file with NO version block parses to an empty list, never an error, and
//!   a prose or bare-number heading is not a block;
//! - the `## Unreleased` design decision: recorded as a block with the literal
//!   word as its version string, while a sibling unversioned heading (`## Fixed`)
//!   is not a block and still terminates the block before it;
//! - link-reference footers are evidence only: the destination is stored
//!   verbatim next to its block and nothing is ever fetched (the engine has no
//!   network path in this round);
//! - S2 storage: one `mq_sources` observation of the file (path + whole-file
//!   hash) plus one `mq_source_versions` row per block carrying the line range,
//!   the verbatim version string and the body bullet count;
//! - S5 idempotency pin: re-parsing the same content inserts zero new rows,
//!   while an edited file appends a new observation instead of rewriting the old
//!   one;
//! - migration 012: the nullable provenance columns and the
//!   `(source, file hash, version)` identity index that makes the pin
//!   structural, plus the PRESERVE check that the daemon pipeline's
//!   context7 served-version rows still store exactly as before.
//!
//! Contracts: `odd/tasks/release-notes-ingestion.md` S1/S2/S5 and
//! `docs/plan.md` §2 (D9 deterministic parsers, D24-H3/D27-PA3 no network in
//! the engine, D25 append-only history). Scratch state lives in the system temp
//! dir, never inside the worktree.

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::changelog::{
    CHANGELOG_SOURCE_TYPE, ChangelogParse, ingest_changelog, parse_changelog, versions_for_source,
};
use engine::scope::ScopeId;
use engine::store::{Store, StoreError};

// ---------------------------------------------------------------------------
// Fixtures (the T6 corpus convention: the document is inline, one per
// convention, and the tests assert against its literal line numbers)
// ---------------------------------------------------------------------------

/// keep-a-changelog: an `Unreleased` entry, a dated `## [x.y.z]` entry, a
/// second dated entry, `###` body sections, and the footer definitions the
/// convention emits.
const KEEP_A_CHANGELOG: &str = "\
# Changelog

All notable changes to this project are documented in this file.

## [Unreleased]
- nothing yet

## [1.2.3] - 2024-01-15
### Added
- deterministic changelog parser
- fixture corpus
### Fixed
- endless rewrite loop

## [1.2.2] - 2024-01-01
- first release of the parser

[Unreleased]: https://example.test/compare/v1.2.3...HEAD
[1.2.3]: https://example.test/compare/v1.2.2...v1.2.3
[1.2.2]: https://example.test/releases/tag/v1.2.2
";

/// Plain headings: `## 1.2.3`, and a level-1 prose title that is not a block.
const PLAIN_HEADINGS: &str = "\
# Release notes

## 1.4.0
- plain heading block
- second bullet

## 1.3.0
- older block
";

/// The `# Version 1.2.3` convention.
const VERSION_WORD: &str = "\
# Version 2.0.0
- breaking rewrite

# Version 1.9.1
- patch release
";

/// `v`-prefixed variants, plus a footer whose token has no `v`.
const V_PREFIXED: &str = "\
## [v3.1.0] - 2024-05-01
- v-prefixed keep-a-changelog heading

## v3.0.0
- v-prefixed plain heading

[3.1.0]: https://example.test/compare/v3.0.0...v3.1.0
";

/// No version block at all: prose, a prose section and a bare-number heading.
const NO_VERSIONS: &str = "\
# Contributing

Pull requests are welcome.

## Notes
- be kind

## 2024
- a bare number is not a version
";

/// A single block whose footer carries an angle-bracketed destination and a
/// title, and whose definition must never be read as a heading.
const FOOTER_ONLY: &str = "\
## [2.0.0] - 2024-06-01
- release with a footer

[2.0.0]: <https://example.test/releases/tag/v2.0.0> \"Release 2.0.0\"
";

/// Mixed headings: an unversioned `## Unreleased`, and an unversioned
/// same-level `## Fixed` section that terminates the block before it.
const MIXED_HEADINGS: &str = "\
# Changelog

## Unreleased
### Added
- something new

## 1.0.0
- first cut

## Fixed
- not a version block
";

// ---------------------------------------------------------------------------
// Helpers (same shape as `tests/registry.rs`)
// ---------------------------------------------------------------------------

/// Fresh temp database handle.
fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

/// The assertion view of a parse: `(version, line_start, line_end, bullets,
/// link_url)` per block, in file order.
type BlockView = (String, i64, i64, i64, Option<String>);

fn blocks(parse: &ChangelogParse) -> Vec<BlockView> {
    parse
        .versions
        .iter()
        .map(|version| {
            (
                version.version.clone(),
                version.line_start,
                version.line_end,
                version.body_bullets,
                version.link_url.clone(),
            )
        })
        .collect()
}

/// The assertion view of the footer definitions: `(token, url, line)`.
fn footers(parse: &ChangelogParse) -> Vec<(String, String, i64)> {
    parse
        .link_references
        .iter()
        .map(|reference| (reference.token.clone(), reference.url.clone(), reference.line))
        .collect()
}

fn block(version: &str, line_start: i64, line_end: i64, body_bullets: i64, url: Option<&str>) -> BlockView {
    (version.to_owned(), line_start, line_end, body_bullets, url.map(str::to_owned))
}

fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
        })
        .expect("count rows")
}

fn assert_unique_violation(err: &StoreError) {
    match err {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(ffi, _)) => {
            assert_eq!(ffi.code, rusqlite::ErrorCode::ConstraintViolation);
            assert_eq!(ffi.extended_code, rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE);
        }
        other => panic!("expected a UNIQUE violation, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Parser conventions (S2)
// ---------------------------------------------------------------------------

/// S2 keep-a-changelog rule: `## [1.2.3] - 2024-01-15` is a block whose version
/// string is the bracketed token with the date dropped, `###` sections belong
/// to the entry, and the footer definitions are captured as evidence without
/// being counted as body or fetched.
#[test]
fn keep_a_changelog_blocks_are_exact() {
    let parse = parse_changelog(KEEP_A_CHANGELOG);
    assert_eq!(
        blocks(&parse),
        vec![
            block("Unreleased", 5, 6, 1, Some("https://example.test/compare/v1.2.3...HEAD")),
            block("1.2.3", 8, 13, 3, Some("https://example.test/compare/v1.2.2...v1.2.3")),
            block("1.2.2", 15, 16, 1, Some("https://example.test/releases/tag/v1.2.2")),
        ],
        "version strings verbatim, exact line ranges, `###` sections counted as body, \
         footer definitions excluded from the last block"
    );
    assert_eq!(
        footers(&parse),
        vec![
            (
                "Unreleased".to_owned(),
                "https://example.test/compare/v1.2.3...HEAD".to_owned(),
                18
            ),
            (
                "1.2.3".to_owned(),
                "https://example.test/compare/v1.2.2...v1.2.3".to_owned(),
                19
            ),
            (
                "1.2.2".to_owned(),
                "https://example.test/releases/tag/v1.2.2".to_owned(),
                20
            ),
        ],
        "every footer definition is captured verbatim with its line"
    );
}

/// S2 plain-heading rule: `## 1.2.3` is a block, and the level-1 prose title of
/// the same file is not.
#[test]
fn plain_headings_parse_and_prose_titles_do_not() {
    let parse = parse_changelog(PLAIN_HEADINGS);
    assert_eq!(
        blocks(&parse),
        vec![block("1.4.0", 3, 5, 2, None), block("1.3.0", 7, 8, 1, None)],
        "`## 1.2.3` headings are blocks; `# Release notes` is not"
    );
    assert_eq!(footers(&parse), Vec::new(), "this file declares no footer");
}

/// S2 `# Version 1.2.3` rule: the `Version` word is heading syntax, the version
/// string is the token after it.
#[test]
fn version_word_heading_parses() {
    let parse = parse_changelog(VERSION_WORD);
    assert_eq!(
        blocks(&parse),
        vec![block("2.0.0", 1, 2, 1, None), block("1.9.1", 4, 5, 1, None)],
        "`# Version x.y.z` yields the bare token, not the whole heading text"
    );
}

/// S2 `v`-prefix rule: the prefix is part of the stored version string, and a
/// footer whose token omits the `v` still matches its block.
#[test]
fn v_prefixed_headings_keep_the_prefix_verbatim() {
    let parse = parse_changelog(V_PREFIXED);
    assert_eq!(
        blocks(&parse),
        vec![
            block("v3.1.0", 1, 2, 1, Some("https://example.test/compare/v3.0.0...v3.1.0")),
            block("v3.0.0", 4, 5, 1, None),
        ],
        "a `v` prefix is kept as written; `[3.1.0]:` matches `## [v3.1.0]`"
    );
    assert_eq!(
        footers(&parse),
        vec![(
            "3.1.0".to_owned(),
            "https://example.test/compare/v3.0.0...v3.1.0".to_owned(),
            7
        )],
        "the footer token is stored as written, not rewritten to match the heading"
    );
}

/// S2/S5 rule: a document with no version block is a valid changelog, not an
/// error — the parser returns an empty list.
#[test]
fn a_file_without_version_blocks_parses_to_an_empty_list() {
    let parse = parse_changelog(NO_VERSIONS);
    assert_eq!(parse.versions, Vec::new(), "prose and `## 2024` are not version blocks");
    assert_eq!(parse.link_references, Vec::new(), "no footer definitions either");
}

/// S2 footer rule: a link-reference definition is evidence for its block and is
/// never read as a heading or as a body bullet; the destination is stored
/// verbatim with its angle brackets stripped and is never requested.
#[test]
fn footer_definitions_are_evidence_and_never_headings() {
    let parse = parse_changelog(FOOTER_ONLY);
    assert_eq!(
        blocks(&parse),
        vec![block(
            "2.0.0",
            1,
            2,
            1,
            Some("https://example.test/releases/tag/v2.0.0")
        )],
        "the definition line ends the body instead of extending it"
    );
    assert_eq!(
        footers(&parse),
        vec![(
            "2.0.0".to_owned(),
            "https://example.test/releases/tag/v2.0.0".to_owned(),
            4
        )],
        "destination captured verbatim, title and angle brackets dropped"
    );
}

/// The documented `Unreleased` decision: an unversioned `Unreleased` heading is
/// kept as a block with the literal word as its version string, while any other
/// unversioned heading (`## Fixed`) is skipped and still ends the block before
/// it.
#[test]
fn unversioned_headings_are_kept_only_for_unreleased() {
    let parse = parse_changelog(MIXED_HEADINGS);
    assert_eq!(
        blocks(&parse),
        vec![block("Unreleased", 3, 5, 1, None), block("1.0.0", 7, 8, 1, None)],
        "`## Unreleased` is a block; `## Fixed` is not, and terminates the one before it"
    );
}

// ---------------------------------------------------------------------------
// Storage (S2) and idempotency (S5)
// ---------------------------------------------------------------------------

/// S2 storage rule: one `mq_sources` observation of the file (path + whole-file
/// hash) and one provenance-bearing `mq_source_versions` row per block — the
/// line range, the verbatim version string and the body bullet count, never a
/// paraphrase.
#[test]
fn ingest_stores_one_provenance_row_per_block() {
    let (_dir, store) = open_store();
    let ingest = store
        .write(|tx| ingest_changelog(tx, &acme(), "CHANGELOG.md", KEEP_A_CHANGELOG))
        .expect("ingest");

    assert_eq!(ingest.recorded.len(), 3, "one row per version block");
    assert!(ingest.recorded.iter().all(|record| record.created), "a first parse inserts");
    assert_eq!(
        ingest
            .recorded
            .iter()
            .map(|record| (
                record.version.version_label.clone(),
                record.version.line_start,
                record.version.line_end,
                record.version.body_bullets,
                record.version.link_url.clone(),
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                "Unreleased".to_owned(),
                Some(5),
                Some(6),
                Some(1),
                Some("https://example.test/compare/v1.2.3...HEAD".to_owned()),
            ),
            (
                "1.2.3".to_owned(),
                Some(8),
                Some(13),
                Some(3),
                Some("https://example.test/compare/v1.2.2...v1.2.3".to_owned()),
            ),
            (
                "1.2.2".to_owned(),
                Some(15),
                Some(16),
                Some(1),
                Some("https://example.test/releases/tag/v1.2.2".to_owned()),
            ),
        ],
        "stored rows carry the parser's line ranges and verbatim version strings"
    );
    assert!(
        ingest
            .recorded
            .iter()
            .all(|record| record.version.uri == "CHANGELOG.md"),
        "every row names the file it was derived from"
    );
    assert!(
        ingest
            .recorded
            .iter()
            .all(|record| record.version.content_hash.as_deref() == Some(ingest.content_hash.as_str())),
        "every row carries the whole-file hash of the parse"
    );

    let (source_type, uri, file_hash) = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT source_type, uri, content_hash FROM mq_sources WHERE id = ?1",
                params![ingest.source_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
            )
        })
        .expect("read the file observation");
    assert_eq!(source_type, CHANGELOG_SOURCE_TYPE, "the file is its own source row");
    assert_eq!(uri, "CHANGELOG.md", "the source uri is the repo-relative path");
    assert_eq!(file_hash, ingest.content_hash, "the source remembers the hash it was parsed at");
    assert_eq!(ingest.content_hash.len(), 64, "the file hash is a full sha256 hex digest");
}

/// S5 idempotency pin: re-parsing the SAME content adds zero rows — the second
/// parse answers with the rows the first one stored, not with new ones.
#[test]
fn reparsing_the_same_content_adds_zero_rows() {
    let (_dir, store) = open_store();
    let first = store
        .write(|tx| ingest_changelog(tx, &acme(), "CHANGELOG.md", KEEP_A_CHANGELOG))
        .expect("first ingest");
    let rows_after_first = count(&store, "mq_source_versions");
    let sources_after_first = count(&store, "mq_sources");

    let second = store
        .write(|tx| ingest_changelog(tx, &acme(), "CHANGELOG.md", KEEP_A_CHANGELOG))
        .expect("second ingest");

    assert_eq!(second.source_id, first.source_id, "the same content is the same observation");
    assert_eq!(second.content_hash, first.content_hash, "the file hash is unchanged");
    assert!(second.recorded.iter().all(|record| !record.created), "no row is created");
    assert_eq!(
        second.recorded.iter().map(|record| record.version.id).collect::<Vec<_>>(),
        first.recorded.iter().map(|record| record.version.id).collect::<Vec<_>>(),
        "the same stored rows are answered back"
    );
    assert_eq!(count(&store, "mq_source_versions"), rows_after_first, "zero new version rows");
    assert_eq!(count(&store, "mq_sources"), sources_after_first, "zero new source rows");

    let stored = store
        .with_connection(|conn| versions_for_source(conn, second.source_id))
        .expect("read back");
    assert_eq!(stored.len(), 3, "the file still holds exactly three versions");
}

/// S2/S5 boundary: an edited changelog is a NEW observation (its source
/// identity includes the content hash), so its versions are appended instead of
/// overwriting the observation of the older text — history is never rewritten.
#[test]
fn an_edited_changelog_appends_a_new_observation() {
    let (_dir, store) = open_store();
    let first = store
        .write(|tx| ingest_changelog(tx, &acme(), "CHANGELOG.md", KEEP_A_CHANGELOG))
        .expect("first ingest");

    let edited = KEEP_A_CHANGELOG.replace("1.2.3", "1.2.4");
    let second = store
        .write(|tx| ingest_changelog(tx, &acme(), "CHANGELOG.md", &edited))
        .expect("edited ingest");

    assert_ne!(second.content_hash, first.content_hash, "different text, different hash");
    assert_ne!(second.source_id, first.source_id, "a new file state is a new observation");
    assert!(
        second.recorded.iter().all(|record| record.created),
        "the new observation's rows are inserted"
    );

    let old_rows = store
        .with_connection(|conn| versions_for_source(conn, first.source_id))
        .expect("read the old observation");
    let new_rows = store
        .with_connection(|conn| versions_for_source(conn, second.source_id))
        .expect("read the new observation");
    assert_eq!(old_rows.len(), 3, "the older text keeps its rows");
    assert_eq!(
        new_rows.iter().map(|row| row.version_label.as_str()).collect::<Vec<_>>(),
        vec!["Unreleased", "1.2.4", "1.2.2"],
        "the new text is recorded as written"
    );
}

// ---------------------------------------------------------------------------
// Migration 012
// ---------------------------------------------------------------------------

/// Migration 012 rule: the provenance columns are nullable (they describe a
/// block inside a file, which a served library version row does not), and the
/// `(source, file hash, version)` identity index makes the S5 idempotency pin
/// structural — a direct SQL writer cannot store the same block twice either.
#[test]
fn migration_012_adds_provenance_columns_and_identity_backstop() {
    let (_dir, store) = open_store();
    assert_eq!(
        store.schema_version().expect("schema version"),
        14,
        "migrations 001-014 are applied (012 added the provenance columns)"
    );

    let (columns, index) = store
        .with_connection(|conn| {
            let columns: i64 = conn.query_row(
                "SELECT COUNT(*) FROM pragma_table_info('mq_source_versions')
                 WHERE name IN ('line_start','line_end','body_bullets','link_url')
                   AND \"notnull\" = 0",
                [],
                |row| row.get(0),
            )?;
            let index: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_mq_source_versions_identity'",
                [],
                |row| row.get(0),
            )?;
            Ok((columns, index))
        })
        .expect("inspect the source-versions schema");
    assert_eq!(columns, 4, "the four provenance columns are added and nullable");
    assert_eq!(index, 1, "the identity index exists");

    let source_id = store
        .write(|tx| {
            engine::store::scope_bindings::ensure_scope(tx, &acme())?;
            tx.execute(
                "INSERT INTO mq_sources (scope_id, source_type, uri, content_hash)
                 VALUES ((SELECT id FROM mq_scopes WHERE scope_id = ?1), ?2, ?3, ?4)",
                params![acme().to_string(), CHANGELOG_SOURCE_TYPE, "CHANGELOG.md", "hash-a"],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("seed the file observation");
    let insert = |store: &Store, source_id: i64| {
        store.write(move |tx| {
            tx.execute(
                "INSERT INTO mq_source_versions
                     (source_id, content_hash, version_label, line_start, line_end, body_bullets)
                 VALUES (?1, 'hash-a', '1.2.3', 1, 2, 1)",
                params![source_id],
            )
            .map(|_| ())
        })
    };
    insert(&store, source_id).expect("the first block row inserts");
    let duplicate = insert(&store, source_id).expect_err("the same (source, hash, version) is unique");
    assert_unique_violation(&duplicate);
    assert_eq!(count(&store, "mq_source_versions"), 1, "the duplicate never landed");
}

/// PRESERVE: the daemon pipeline's context7 rows share this table. They carry a
/// served version and a content hash but no line range, so they must keep
/// storing and reading exactly as they did before migration 012.
#[test]
fn a_served_library_version_row_still_stores_without_provenance() {
    let (_dir, store) = open_store();
    let source_id = store
        .write(|tx| {
            engine::store::scope_bindings::ensure_scope(tx, &acme())?;
            tx.execute(
                "INSERT INTO mq_sources (scope_id, source_type, uri, content_hash, version)
                 VALUES ((SELECT id FROM mq_scopes WHERE scope_id = ?1), 'context7', 'react',
                         'served-hash', '18.2.0')",
                params![acme().to_string()],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .expect("seed the library source");

    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_source_versions (source_id, content_hash, version_label)
                 VALUES (?1, 'served-hash', '18.2.0')",
                params![source_id],
            )
            .map(|_| ())
        })
        .expect("the served version row inserts without block provenance");

    let stored = store
        .with_connection(|conn| versions_for_source(conn, source_id))
        .expect("read the served row back");
    assert_eq!(stored.len(), 1, "one served version");
    assert_eq!(stored[0].version_label, "18.2.0", "the served version is unchanged");
    assert_eq!(
        (
            stored[0].line_start,
            stored[0].line_end,
            stored[0].body_bullets,
            stored[0].link_url.clone()
        ),
        (None, None, None, None),
        "a served version describes no block, so every provenance column stays NULL"
    );
}
