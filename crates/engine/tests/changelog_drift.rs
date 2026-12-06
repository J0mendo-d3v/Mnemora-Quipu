//! Integration tests for the R2 version-drift coupling ([S3], round
//! `release-notes-ingestion`, `odd/tasks/release-notes-ingestion.md`). Each test
//! names the rule it covers:
//! - S3 match rule: a changelog whose latest numeric version equals an adopted
//!   library version confirms freshness — no candidate, no write;
//! - S3 drift rule: a changelog whose latest numeric version exceeds the
//!   adopted one raises ONE typed `fact_revalidation` candidate (the T7 kind,
//!   T7's `version_drift <library> <adopted>→<seen>` reason) whose payload names
//!   the library, its adopted version, the seen version and the block's path,
//!   line range and verbatim heading;
//! - S3 one-pending-proposal rule: re-running the same coupling reuses the
//!   proposal that is still open instead of duplicating it;
//! - S3 `Unreleased` guard: a `## [Unreleased]` block is never the latest
//!   numeric version, so it can neither match nor look newer;
//! - S5 pin: a changelog with no version block couples nothing — no version
//!   row, no candidate;
//! - S3 ambiguity rule: a library adopted at two versions is one candidate that
//!   names every adoption instead of picking one;
//! - S3 scope rule: one project's changelog never couples another project's
//!   adoption;
//! - the frozen "exceeds" rule: numeric token groups only (`v` prefix dropped,
//!   missing groups read as zero, a pre-release suffix never reorders), the
//!   latest numeric block being the HIGHEST one rather than the first, and an
//!   adoption whose stored version is not numeric being not comparable.
//!
//! Contracts: `odd/tasks/release-notes-ingestion.md` S3/S5 and `docs/plan.md` §2
//! (D9 deterministic parsers, D11 review-only propagation, D25 freshness,
//! D26/D27-PA7 the typed candidate vocabulary). Scratch state lives in the
//! system temp dir, never inside the worktree.

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::changelog::{
    AdoptionMatch, ChangelogDrift, EffectiveAdoption, SeenDrift, couple_changelog_drift,
    ingest_changelog, parse_changelog,
};
use engine::registry::{Ecosystem, NewAdoption, VersionPolicy, record_adoption};
use engine::scope::ScopeId;
use engine::store::Store;

// ---------------------------------------------------------------------------
// Fixtures (the T6 corpus convention: the document is inline and the tests
// assert against its literal line numbers)
// ---------------------------------------------------------------------------

/// A file whose latest numeric block equals the adopted version.
const MATCHING: &str = "\
## [1.2.3] - 2024-01-15
- fix

## [1.2.2] - 2024-01-01
- older
";

/// A file whose latest numeric block is ahead of the adopted version: the
/// block runs from its heading (line 1) to its last bullet (line 4).
const NEWER: &str = "\
## [1.3.0] - 2024-02-01
### Added
- new feature
- second bullet

## [1.2.3] - 2024-01-15
- fix
";

/// A newest-first file that opens with `## [Unreleased]` and then lists the
/// adopted version.
const UNRELEASED_LATEST: &str = "\
## [Unreleased]
- work in progress

## [1.2.3] - 2024-01-15
- released
";

/// A document with no version block at all.
const NO_BLOCKS: &str = "\
# Contributing

## Notes
- be kind
";

// ---------------------------------------------------------------------------
// Helpers (same shape as `tests/changelog.rs` and `tests/registry.rs`)
// ---------------------------------------------------------------------------

/// Open a store on a fresh temp database; the `TempDir` guard keeps the scratch
/// alive for the test body.
fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn other() -> ScopeId {
    ScopeId::from_identity("other", "/work/other")
}

/// Record one adoption through the registry writer (the table this coupling
/// reads), so the test never hand-writes the shared state.
fn adopt_with_policy(
    store: &Store,
    scope: &ScopeId,
    manifest: &str,
    library: &str,
    version: &str,
    policy: VersionPolicy,
) {
    store
        .write(|tx| {
            record_adoption(
                tx,
                scope,
                &NewAdoption {
                    manifest_path: manifest,
                    library,
                    ecosystem: Ecosystem::Npm,
                    version,
                    policy,
                    adopted_from_commit: None,
                },
            )
            .map(|_| ())
        })
        .expect("record adoption");
}

fn adopt(store: &Store, scope: &ScopeId, manifest: &str, library: &str, version: &str) {
    adopt_with_policy(store, scope, manifest, library, version, VersionPolicy::Pinned);
}

/// Ingest one changelog and couple it, exactly as a caller does: the coupling
/// goes after `ingest_changelog` and reads the observation it returned.
fn couple(store: &Store, scope: &ScopeId, path: &str, content: &str) -> ChangelogDrift {
    store
        .write(|tx| {
            let ingest = ingest_changelog(tx, scope, path, content)?;
            couple_changelog_drift(tx, scope, &ingest, content)
        })
        .expect("ingest + couple")
}

fn adoption(manifest: &str, version: &str) -> EffectiveAdoption {
    EffectiveAdoption {
        manifest_path: manifest.to_owned(),
        version: version.to_owned(),
    }
}

fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
        })
        .expect("count rows")
}

/// One review-queue row as the test asserts it:
/// `(id, kind, provenance, reason, payload_json, proposed_a, status)`.
type CandidateRow = (i64, String, String, String, String, String, String);

fn candidates_in(store: &Store, scope: &ScopeId) -> Vec<CandidateRow> {
    store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT id, kind, provenance, COALESCE(reason,''), payload_json,
                        COALESCE(proposed_a,''), status
                 FROM mq_review_candidates
                 WHERE scope_id = ?1
                 ORDER BY id",
            )?;
            let rows = statement
                .query_map(params![scope.to_string()], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read candidates")
}

// ---------------------------------------------------------------------------
// S3 matching
// ---------------------------------------------------------------------------

/// S3 match rule: the changelog's latest numeric version equals the adopted
/// version, so the adoption is current — the coupling reports the match and
/// raises no candidate. "Freshness OK" is T7's own no-op arm (the engine only
/// ever writes the negative state), so nothing is written at all: no version
/// row, no candidate, no fact flag.
#[test]
fn matching_adopted_version_raises_no_candidate() {
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "react", "1.2.3");
    let ingest = store
        .write(|tx| ingest_changelog(tx, &scope, "CHANGELOG.md", MATCHING))
        .expect("ingest");
    let version_rows_before = count(&store, "mq_source_versions");
    let adoptions_before = count(&store, "mq_library_adoptions");

    let outcome = store
        .write(|tx| couple_changelog_drift(tx, &scope, &ingest, MATCHING))
        .expect("couple");

    assert_eq!(outcome.latest.as_deref(), Some("1.2.3"), "the file's latest numeric version");
    assert_eq!(
        outcome.matched,
        vec![AdoptionMatch { library: "react".to_owned(), version: "1.2.3".to_owned() }],
        "the adopted version is confirmed as current"
    );
    assert_eq!(outcome.drifts, Vec::<SeenDrift>::new(), "no drift");
    assert_eq!(outcome.review_candidate_ids, Vec::<i64>::new(), "no candidate raised");
    assert_eq!(candidates_in(&store, &scope), Vec::<CandidateRow>::new(), "the queue stays empty");

    assert_eq!(
        count(&store, "mq_source_versions"),
        version_rows_before,
        "a match writes no version row"
    );
    assert_eq!(
        count(&store, "mq_library_adoptions"),
        adoptions_before,
        "a match rewrites no adoption (append-only history, D25)"
    );
    assert_eq!(count(&store, "mq_sources"), 1, "only the ingest's own file observation");
}

// ---------------------------------------------------------------------------
// S3 drift
// ---------------------------------------------------------------------------

/// S3 drift rule: the latest numeric version exceeds the adopted one, so ONE
/// typed candidate is raised with the full evidence payload — library, adopted
/// version, seen version, changelog path, line range and the verbatim heading.
/// A second run of the same coupling reuses the proposal that is still pending
/// ("one candidate per library per drift") instead of duplicating it.
#[test]
fn newer_changelog_version_raises_one_drift_candidate() {
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "react", "1.2.3");

    let outcome = couple(&store, &scope, "CHANGELOG.md", NEWER);

    assert_eq!(outcome.latest.as_deref(), Some("1.3.0"));
    assert_eq!(outcome.matched, Vec::<AdoptionMatch>::new(), "nothing matches a newer file");
    assert_eq!(
        outcome.drifts,
        vec![SeenDrift {
            library: "react".to_owned(),
            ecosystem: "npm".to_owned(),
            adopted_versions: vec![adoption("package.json", "1.2.3")],
            seen_version: "1.3.0".to_owned(),
            changelog_path: "CHANGELOG.md".to_owned(),
            line_start: 1,
            line_end: 4,
            heading: "## [1.3.0] - 2024-02-01".to_owned(),
        }],
        "the drift names the block's own line range and its heading as written"
    );

    let candidates = candidates_in(&store, &scope);
    assert_eq!(candidates.len(), 1, "one candidate, not one per block");
    let (candidate_id, kind, provenance, reason, payload, proposed_a, status) = &candidates[0];
    assert_eq!(outcome.review_candidate_ids, vec![*candidate_id]);
    assert_eq!(kind, "fact_revalidation", "the T7 typed kind, no new vocabulary");
    assert_eq!(provenance, "derived", "a proposal, never an applied change (D11)");
    assert_eq!(status, "pending");
    assert_eq!(proposed_a, "react");
    assert_eq!(reason, "version_drift react 1.2.3→1.3.0", "T7's exact reason format");
    assert_eq!(
        payload,
        "{\"library\":\"react\",\"ecosystem\":\"npm\",\
         \"adopted_versions\":[{\"manifest_path\":\"package.json\",\"version\":\"1.2.3\"}],\
         \"seen_version\":\"1.3.0\",\"changelog_path\":\"CHANGELOG.md\",\
         \"line_start\":1,\"line_end\":4,\"heading\":\"## [1.3.0] - 2024-02-01\"}",
        "the payload carries the whole evidence triple: adopted, seen, file:line"
    );

    let rerun = couple(&store, &scope, "CHANGELOG.md", NEWER);
    assert_eq!(rerun.drifts, outcome.drifts, "the drift is re-observed");
    assert_eq!(
        rerun.review_candidate_ids,
        vec![*candidate_id],
        "the pending proposal is reused, not duplicated"
    );
    assert_eq!(
        candidates_in(&store, &scope).len(),
        1,
        "a re-run cannot inflate the review queue"
    );
}

// ---------------------------------------------------------------------------
// The `Unreleased` guard
// ---------------------------------------------------------------------------

/// The documented `Unreleased` decision carried into S3: a `## [Unreleased]`
/// block has no numeric groups, so it is never the file's latest numeric
/// version — it cannot read as drift and cannot match. The block after it is
/// compared instead.
#[test]
fn an_unreleased_latest_block_never_reads_as_drift() {
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "react", "1.2.3");

    let outcome = couple(&store, &scope, "CHANGELOG.md", UNRELEASED_LATEST);

    assert_eq!(outcome.latest.as_deref(), Some("1.2.3"), "`Unreleased` is skipped, not read as newer");
    assert_eq!(
        outcome.matched,
        vec![AdoptionMatch { library: "react".to_owned(), version: "1.2.3".to_owned() }],
        "the numeric block after it confirms the adoption"
    );
    assert_eq!(outcome.drifts, Vec::<SeenDrift>::new());
    assert_eq!(candidates_in(&store, &scope), Vec::<CandidateRow>::new(), "no drift candidate");
}

// ---------------------------------------------------------------------------
// S5 pin: no version block
// ---------------------------------------------------------------------------

/// S5 pin: a changelog with no version block is a valid document, and coupling
/// it is a no-op — zero version rows and zero candidates. The ingest's own file
/// observation still lands (it is how the file is known at all).
#[test]
fn a_changelog_without_version_blocks_couples_nothing() {
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "react", "1.2.3");

    let outcome = couple(&store, &scope, "CHANGELOG.md", NO_BLOCKS);

    assert_eq!(outcome.latest, None, "the file lists no numeric version");
    assert_eq!(outcome.matched, Vec::<AdoptionMatch>::new());
    assert_eq!(outcome.drifts, Vec::<SeenDrift>::new());
    assert_eq!(outcome.review_candidate_ids, Vec::<i64>::new());
    assert_eq!(count(&store, "mq_source_versions"), 0, "zero version rows");
    assert_eq!(count(&store, "mq_sources"), 1, "the file observation itself is fine");
    assert_eq!(candidates_in(&store, &scope), Vec::<CandidateRow>::new(), "zero candidates");
}

// ---------------------------------------------------------------------------
// Ambiguity
// ---------------------------------------------------------------------------

/// S3 ambiguity rule: the same library adopted at two versions in one scope (two
/// manifests) leaves no authoritative adoption, so the coupling never guesses —
/// one candidate names every adoption in its payload and in its reason.
#[test]
fn ambiguous_adoptions_are_named_in_the_payload() {
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "react", "1.2.3");
    adopt(&store, &scope, "legacy/package.json", "react", "1.1.0");

    let outcome = couple(&store, &scope, "CHANGELOG.md", NEWER);

    assert_eq!(
        outcome.drifts,
        vec![SeenDrift {
            library: "react".to_owned(),
            ecosystem: "npm".to_owned(),
            adopted_versions: vec![
                adoption("legacy/package.json", "1.1.0"),
                adoption("package.json", "1.2.3"),
            ],
            seen_version: "1.3.0".to_owned(),
            changelog_path: "CHANGELOG.md".to_owned(),
            line_start: 1,
            line_end: 4,
            heading: "## [1.3.0] - 2024-02-01".to_owned(),
        }],
        "both adoptions are carried, in manifest-path order"
    );

    let candidates = candidates_in(&store, &scope);
    assert_eq!(candidates.len(), 1, "ambiguity is one proposal, not one per adoption");
    let (_, _, _, reason, payload, _, _) = &candidates[0];
    assert_eq!(
        reason,
        "version_drift react 1.1.0,1.2.3→1.3.0",
        "every adopted version is named in the reason, comma-separated"
    );
    assert_eq!(
        payload,
        "{\"library\":\"react\",\"ecosystem\":\"npm\",\
         \"adopted_versions\":[{\"manifest_path\":\"legacy/package.json\",\"version\":\"1.1.0\"},\
         {\"manifest_path\":\"package.json\",\"version\":\"1.2.3\"}],\
         \"seen_version\":\"1.3.0\",\"changelog_path\":\"CHANGELOG.md\",\
         \"line_start\":1,\"line_end\":4,\"heading\":\"## [1.3.0] - 2024-02-01\"}",
        "the payload names both adoptions and picks neither"
    );
}

// ---------------------------------------------------------------------------
// Scope isolation
// ---------------------------------------------------------------------------

/// S3 scope rule: only the coupling's own scope is compared. Project A's
/// changelog sees A's adoption (1.0.0), never project B's (1.2.3), and B's
/// review queue stays untouched.
#[test]
fn a_changelog_never_couples_another_scope_adoption() {
    let (_dir, store) = open_store();
    let a = acme();
    let b = other();
    adopt(&store, &b, "package.json", "react", "1.2.3");
    adopt(&store, &a, "package.json", "react", "1.0.0");

    let outcome = couple(&store, &a, "CHANGELOG.md", NEWER);

    assert_eq!(
        outcome.drifts.len(),
        1,
        "A's own adoption is behind, so A gets the drift"
    );
    assert_eq!(
        outcome.drifts[0].adopted_versions,
        vec![adoption("package.json", "1.0.0")],
        "B's newer adoption is not compared and not named"
    );
    assert_eq!(candidates_in(&store, &a).len(), 1, "A's queue holds A's candidate");
    assert_eq!(candidates_in(&store, &b), Vec::<CandidateRow>::new(), "B is untouched");
}

// ---------------------------------------------------------------------------
// The frozen "exceeds" rule
// ---------------------------------------------------------------------------

/// One comparison scenario: adopt `react` at `adopted` in a fresh store, couple
/// a one-block changelog and hand back the outcome plus the scope's candidates.
fn compare_case(
    adopted: &str,
    policy: VersionPolicy,
    changelog: &str,
) -> (ChangelogDrift, Vec<CandidateRow>) {
    let (_dir, store) = open_store();
    let scope = acme();
    adopt_with_policy(&store, &scope, "package.json", "react", adopted, policy);
    let outcome = couple(&store, &scope, "CHANGELOG.md", changelog);
    let candidates = candidates_in(&store, &scope);
    (outcome, candidates)
}

/// The comparison freezes in tests: numeric token groups only. A leading `v` is
/// dropped, missing groups read as zero and a pre-release suffix never reorders
/// (it only disappears from the comparison), so each of these files EQUALS its
/// adopted version — no candidate. A file whose numeric core is higher still
/// drifts across a suffix. An adoption whose stored version is not numeric
/// states no exact version and is not comparable at all.
#[test]
fn version_comparison_is_numeric_tokens_only() {
    // `v1.2.3` (adopted) vs `1.2.3` (changelog): the prefix is not a group.
    let (outcome, candidates) =
        compare_case("v1.2.3", VersionPolicy::Pinned, "## 1.2.3\n- body\n");
    assert_eq!(outcome.latest.as_deref(), Some("1.2.3"));
    assert_eq!(
        outcome.matched,
        vec![AdoptionMatch { library: "react".to_owned(), version: "v1.2.3".to_owned() }],
        "a leading `v` on either side is ignored"
    );
    assert_eq!(candidates, Vec::<CandidateRow>::new());

    // `18.2` vs `18.2.0`: a missing group reads as zero.
    let (outcome, candidates) =
        compare_case("18.2", VersionPolicy::Pinned, "## [18.2.0]\n- body\n");
    assert_eq!(
        outcome.matched,
        vec![AdoptionMatch { library: "react".to_owned(), version: "18.2".to_owned() }],
        "a missing trailing group is zero, never older"
    );
    assert_eq!(candidates, Vec::<CandidateRow>::new());

    // `2.0.0` vs `2.0.0-rc.1`: pre-release ordering is out of scope.
    let (outcome, candidates) =
        compare_case("2.0.0", VersionPolicy::Pinned, "## [2.0.0-rc.1]\n- body\n");
    assert_eq!(
        outcome.matched,
        vec![AdoptionMatch { library: "react".to_owned(), version: "2.0.0".to_owned() }],
        "a pre-release suffix never makes a version newer"
    );
    assert_eq!(candidates, Vec::<CandidateRow>::new());

    // `1.9.0` vs `2.0.0-rc.1`: dropping the suffix does not hide the higher core.
    let (outcome, candidates) =
        compare_case("1.9.0", VersionPolicy::Pinned, "## [2.0.0-rc.1]\n- body\n");
    assert_eq!(outcome.drifts.len(), 1, "the numeric core still exceeds the adoption");
    assert_eq!(outcome.drifts[0].seen_version, "2.0.0-rc.1");
    assert_eq!(candidates.len(), 1);

    // The latest numeric block is the HIGHEST one, not the first: an ascending
    // `RELEASES` file is compared as honestly as a newest-first `CHANGELOG.md`.
    let (outcome, candidates) = compare_case(
        "18.2.0",
        VersionPolicy::Pinned,
        "# 18.2.0\n- current\n\n# 17.9.0\n- older\n",
    );
    assert_eq!(outcome.latest.as_deref(), Some("18.2.0"));
    assert_eq!(outcome.drifts, Vec::<SeenDrift>::new(), "the newest block is not newer than itself");
    assert_eq!(candidates, Vec::<CandidateRow>::new());

    // A range states no exact version, so it is skipped rather than "below".
    let (outcome, candidates) =
        compare_case("^1.2.3", VersionPolicy::Range, "## [1.3.0]\n- body\n");
    assert_eq!(outcome.latest.as_deref(), Some("1.3.0"));
    assert_eq!(outcome.matched, Vec::<AdoptionMatch>::new(), "a range confirms no version");
    assert_eq!(outcome.drifts, Vec::<SeenDrift>::new(), "and is not drift either");
    assert_eq!(candidates, Vec::<CandidateRow>::new());
}

// ---------------------------------------------------------------------------
// T1 dogfood (round `v1.3-dogfood`, S1): this repository's own root changelog
// ---------------------------------------------------------------------------

/// The root `CHANGELOG.md`, compiled in so editing either file re-runs this
/// verifier: the release-notes stage must parse OUR OWN document on the next
/// sync, and the coupling must read it like any other changelog.
const OWN_CHANGELOG: &str = include_str!("../../../CHANGELOG.md");

/// S1: our own file is a well-formed input for the parser — newest-first
/// blocks, `Unreleased` kept as a block (never a numeric version), and every
/// released block carrying the body the stage counts.
#[test]
fn our_own_changelog_parses_to_its_version_blocks() {
    let parse = parse_changelog(OWN_CHANGELOG);
    let labels: Vec<&str> = parse
        .versions
        .iter()
        .map(|block| block.version.as_str())
        .collect();
    assert_eq!(
        labels,
        vec!["Unreleased", "1.8.0", "1.7.0", "1.6.0", "1.5.1", "1.5.0", "1.4.0", "1.3.0", "1.2.0", "1.0.0"],
        "the root changelog opens with Unreleased and lists its releases newest-first"
    );
    assert!(
        parse.versions.len() >= 3,
        "the release-notes stage reports at least three versions, found {}",
        parse.versions.len()
    );
    for block in parse.versions.iter().filter(|block| block.version != "Unreleased") {
        assert!(block.body_bullets > 0, "{} carries no bullets", block.version);
        assert!(block.line_end > block.line_start, "{} has a body", block.version);
    }
}

/// S1 + S3: the same file confirms the adoption its own release states, and
/// flags the previous release as the adopted one it is ahead of — the two arms
/// of the coupling over the real document, not a fixture.
#[test]
fn our_own_changelog_confirms_and_flags_our_own_release() {
    // (a) adopted at 1.8.0: the file confirms it, nothing drifts.
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "mnemora-quipu", "1.8.0");
    let outcome = couple(&store, &scope, "CHANGELOG.md", OWN_CHANGELOG);
    assert_eq!(outcome.latest.as_deref(), Some("1.8.0"), "the latest numeric block");
    assert_eq!(
        outcome.matched,
        vec![AdoptionMatch { library: "mnemora-quipu".to_owned(), version: "1.8.0".to_owned() }],
        "our own release is the adopted version the file confirms"
    );
    assert_eq!(outcome.review_candidate_ids, Vec::<i64>::new());

    // (b) adopted at the previous release: the 1.7.0 block IS the adopted one,
    // and the file is ahead of it by exactly one release (1.8.0).
    let (_dir, store) = open_store();
    let scope = acme();
    adopt(&store, &scope, "package.json", "mnemora-quipu", "1.7.0");
    let outcome = couple(&store, &scope, "CHANGELOG.md", OWN_CHANGELOG);
    assert_eq!(outcome.latest.as_deref(), Some("1.8.0"));
    assert_eq!(outcome.matched, Vec::<AdoptionMatch>::new(), "1.7.0 is not current");
    assert_eq!(outcome.drifts.len(), 1, "one library, one drift: {:?}", outcome.drifts);
    let drift = &outcome.drifts[0];
    assert_eq!(drift.library, "mnemora-quipu");
    assert_eq!(drift.adopted_versions, vec![adoption("package.json", "1.7.0")]);
    assert_eq!(drift.seen_version, "1.8.0");
    assert_eq!(drift.changelog_path, "CHANGELOG.md");
    let heading = OWN_CHANGELOG
        .lines()
        .nth(drift.line_start as usize - 1)
        .expect("the heading line exists");
    assert_eq!(drift.heading, heading, "the evidence is the line the file writes");
    assert_eq!(outcome.review_candidate_ids.len(), 1, "one derived candidate, D11 decides");
    let candidate = &candidates_in(&store, &scope)[0];
    assert_eq!(
        candidate.3, "version_drift mnemora-quipu 1.7.0→1.8.0",
        "the reason names the adopted and the seen release"
    );
}
