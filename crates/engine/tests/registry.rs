//! Integration tests for the F3d manifest/git layer (task T7 [S15,S10]).
//! Each test names the contract rule it covers:
//! - migration 006: `mq_libraries` / `mq_library_adoptions` / `mq_sync_jobs`
//!   with their frozen CHECK vocabularies and the adoption FK;
//! - deterministic manifest parsers (D26 set): package.json, Cargo.toml,
//!   go.mod, pyproject/requirements, CMakeLists, pom.xml, build.gradle,
//!   composer.json, Gemfile — pinned vs range policy per format, unparseable
//!   lines skipped and counted;
//! - append-only adoption history with a latest-row query and idempotent
//!   re-scans (D25 spirit: no UPDATE, history preserved);
//! - version_drift propagation (D25/D26): facts go `at_review` +
//!   `needs_review`, a derived `fact_revalidation` candidate is queued and an
//!   `evidence_fetch` job is ENQUEUED — never executed in the transaction
//!   (D27-PA3);
//! - the post-commit job lifecycle: dequeue → running with `attempts + 1`,
//!   complete ok/failed, explicit re-enqueue of a failed job (no auto-retry);
//! - D17-S1 one-pass git attribution over a real temp repository, including
//!   the early stop that never walks the full history, and the
//!   `adopted_from_commit` backfill.
//!
//! Contracts: `docs/plan.md` §2 (D17/D25/D26/D27) and §4; T7 in
//! `odd/tasks/plan-v1.md`. Scratch state lives in the system temp dir, never
//! inside the worktree.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::gitmeta::{GitError, attribute};
use engine::registry::{
    Adoption, Ecosystem, JobCompletion, JobKind, ManifestEntry, NewAdoption, NewJob,
    RecordedAdoption, SyncJob, VersionPolicy, backfill_adopted_from_commit, complete_job,
    dequeue_next_job, ensure_library, enqueue_job, latest_adoption, latest_adoptions,
    parse_build_gradle, parse_cargo_toml, parse_cmake_lists, parse_composer_json, parse_gemfile,
    parse_go_mod, parse_manifest, parse_package_json, parse_pom_xml, parse_pyproject_toml,
    parse_requirements_txt, record_adoption, requeue_failed_job, sync_manifest,
};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;

/// Fresh temp data dir + db path for one test (system temp dir, outside the
/// worktree).
fn temp_db() -> (TempDir, PathBuf) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    (dir, path)
}

/// Open store on a fresh temp database; the `TempDir` guard keeps the scratch
/// alive for the test body.
fn open_store() -> (TempDir, Store) {
    let (dir, path) = temp_db();
    let store = Store::open(&path).expect("open");
    (dir, store)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

fn entry(library: &str, version: &str, policy: VersionPolicy) -> ManifestEntry {
    ManifestEntry { library: library.to_owned(), version: version.to_owned(), policy }
}

fn count(store: &Store, table: &'static str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        })
        .expect("count rows")
}

fn fact_state(store: &Store, fact_id: i64) -> (String, String) {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
                params![fact_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
        })
        .expect("read fact state")
}

/// `(kind, provenance, reason, status)` of every review candidate, by id.
fn candidates(store: &Store) -> Vec<(String, String, Option<String>, String)> {
    store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT kind, provenance, reason, status FROM mq_review_candidates ORDER BY id",
            )?;
            let rows = statement
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read candidates")
}

/// `(job_kind, payload_json, status, attempts, started_at)` per job, by id.
fn jobs(store: &Store) -> Vec<(String, String, String, i64, Option<String>)> {
    store
        .with_connection(|conn| {
            let mut statement = conn.prepare(
                "SELECT job_kind, payload_json, status, attempts, started_at
                 FROM mq_sync_jobs ORDER BY id",
            )?;
            let rows = statement
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .expect("read jobs")
}

/// One scope row plus two facts carrying a `library` attribute (the
/// deterministic bridge the version_drift engine reads), all committed through
/// the BEGIN IMMEDIATE write channel.
fn seed_adopted_fact(store: &Store) -> (i64, i64) {
    let scope = acme();
    store
        .write(|tx| {
            record_adoption(
                tx,
                &scope,
                &NewAdoption {
                    manifest_path: "package.json",
                    library: "react",
                    ecosystem: Ecosystem::Npm,
                    version: "18.2.0",
                    policy: VersionPolicy::Pinned,
                    adopted_from_commit: None,
                },
            )?;
            let scope_row = ensure_scope(tx, &scope)?;
            tx.execute(
                "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                 VALUES (?1, 'technology', 'React', 'react')",
                params![scope_row],
            )?;
            let node_id = tx.last_insert_rowid();
            let mut facts = [0i64; 2];
            for (index, attributes) in
                ["{\"library\":\"react\"}", "{\"library\":\"vue\"}"].iter().enumerate()
            {
                tx.execute(
                    "INSERT INTO mq_facts
                         (scope_id, subject_node_id, predicate, object_value, fact_text,
                          confidence, attributes_json)
                     VALUES (?1, ?2, 'documents', 'seeded', 'seeded claim', 1.0, ?3)",
                    params![scope_row, node_id, attributes],
                )?;
                facts[index] = tx.last_insert_rowid();
            }
            Ok((facts[0], facts[1]))
        })
        .expect("seed adoption + facts")
}

// ---------------------------------------------------------------------------
// Migration 006 (D26 registry tables, D27-PA3 job queue)
// ---------------------------------------------------------------------------

/// Migration rule (T7): 006 applies on top of 001–005 and provides the three
/// registry/job tables with their frozen vocabularies, the adoption FK and the
/// latest-row lookup identity.
#[test]
fn migration_006_adds_library_registry_and_job_queue() {
    let (_dir, store) = open_store();
    assert_eq!(
        store.schema_version().expect("schema version"),
        17,
        "migration 017 is the latest applied version"
    );
    let (migrations, tables, indexes) = store
        .with_connection(|conn| {
            let migrations: i64 =
                conn.query_row("SELECT COUNT(*) FROM mq_schema_migrations", [], |r| r.get(0))?;
            let tables: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'table'
                   AND name IN ('mq_libraries','mq_library_adoptions','mq_sync_jobs')",
                [],
                |r| r.get(0),
            )?;
            let indexes: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index'
                   AND name IN ('idx_mq_library_adoptions_latest','idx_mq_sync_jobs_queue')",
                [],
                |r| r.get(0),
            )?;
            Ok((migrations, tables, indexes))
        })
        .expect("inspect registry schema");
    assert_eq!(migrations, 17, "001 through 017 are each recorded once");
    assert_eq!(tables, 3, "migration 006 created its three tables");
    assert_eq!(indexes, 2, "migration 006 created its two lookup indexes");

    // Frozen vocabularies: unknown ecosystems, policies and job kinds are
    // rejected by the CHECK constraints instead of being stored.
    store
        .write(|tx| ensure_scope(tx, &acme()))
        .expect("scope row is the FK parent of the registry tables");
    for (ecosystem, accepted) in [("npm", true), ("nuget", false)] {
        let outcome = store.write(|tx| {
            tx.execute(
                "INSERT INTO mq_libraries (scope_id, name, ecosystem) VALUES (?1, ?2, ?3)",
                params![acme().to_string(), format!("lib-{ecosystem}"), ecosystem],
            )
        });
        assert_eq!(outcome.is_ok(), accepted, "ecosystem {ecosystem:?} acceptance");
    }

    let bad_policy = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_library_adoptions
                     (scope_id, library_id, manifest_path, version, version_policy)
                 VALUES (?1, 999_999, 'package.json', '1.0.0', 'exact')",
                params![acme().to_string()],
            )
        })
        .expect_err("unknown version policy and a dangling library are both rejected");
    assert!(
        bad_policy.to_string().contains("constraint failed"),
        "expected a constraint violation, got: {bad_policy}"
    );

    let default_job = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_sync_jobs (scope_id, job_kind, payload_json)
                 VALUES (?1, 'revalidation_sweep', '{}')",
                params![acme().to_string()],
            )?;
            tx.query_row(
                "SELECT status, attempts, started_at, completed_at, last_error
                 FROM mq_sync_jobs ORDER BY id DESC LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                },
            )
        })
        .expect("insert default job");
    assert_eq!(default_job, ("queued".to_owned(), 0, None, None, None));

    let bad_kind = store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_sync_jobs (scope_id, job_kind, payload_json)
                 VALUES (?1, 'sync_everything', '{}')",
                params![acme().to_string()],
            )
        })
        .expect_err("unknown job kind rejected");
    assert!(bad_kind.to_string().contains("constraint failed"));

    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// Manifest parsers (D26 manifest set)
// ---------------------------------------------------------------------------

/// Parser rule (npm): package.json dependencies + devDependencies, an exact
/// semver is `pinned` and any operator keeps the declared constraint as
/// `range`; a non-string version is skipped and counted.
#[test]
fn package_json_parser_extracts_dependencies_and_policies() {
    let content = r#"{
  "name": "demo",
  "version": "1.0.0",
  "scripts": { "build": "tsc" },
  "dependencies": {
    "react": "18.2.0",
    "zod": "^3.22.0",
    "@scope/pkg": "~1.2.3"
  },
  "devDependencies": {
    "typescript": "5.3.2",
    "vitest": ">=1.0.0"
  }
}"#;
    let parsed = parse_manifest("package.json", content).expect("package.json is a manifest");
    assert_eq!(parsed.ecosystem, Ecosystem::Npm);
    assert_eq!(
        parsed.entries,
        vec![
            entry("react", "18.2.0", VersionPolicy::Pinned),
            entry("zod", "^3.22.0", VersionPolicy::Range),
            entry("@scope/pkg", "~1.2.3", VersionPolicy::Range),
            entry("typescript", "5.3.2", VersionPolicy::Pinned),
            entry("vitest", ">=1.0.0", VersionPolicy::Range),
        ],
        "dependencies then devDependencies, in declaration order"
    );
    assert_eq!(parsed.skipped_lines, 0);

    // Error tolerance: a non-string version is skipped, not guessed.
    let broken = parse_package_json(r#"{"dependencies":{"ok":"1.0.0","bad":123}}"#);
    assert_eq!(broken.entries, vec![entry("ok", "1.0.0", VersionPolicy::Pinned)]);
    assert_eq!(broken.skipped_lines, 1, "the unparseable dependency is counted");
}

/// Parser rule (cargo): only `[dependencies]` and `[dev-dependencies]` count —
/// package metadata, workspace keys and target-specific sections are ignored.
/// Cargo's caret default is a range; an explicit `=` operator is a pin.
#[test]
fn cargo_toml_parser_skips_non_dependency_sections() {
    let content = r#"[package]
name = "demo"
version = "0.1.0"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
tree-sitter = "=0.25.10"
anyhow = "1.0.86"

[dev-dependencies]
tempfile = "3.10.1"

[target.'cfg(unix)'.dependencies]
libc = "0.2"

[workspace]
members = ["crates/*"]
"#;
    let parsed = parse_cargo_toml(content);
    assert_eq!(parsed.ecosystem, Ecosystem::Cargo);
    assert_eq!(
        parsed.entries,
        vec![
            entry("serde", "1.0", VersionPolicy::Range),
            entry("tree-sitter", "0.25.10", VersionPolicy::Pinned),
            entry("anyhow", "1.0.86", VersionPolicy::Range),
            entry("tempfile", "3.10.1", VersionPolicy::Range),
        ],
        "no package/workspace/target keys, and the `=` operator is not part of the version"
    );
    assert_eq!(parsed.skipped_lines, 0);

    // Error tolerance inside a dependency section.
    let broken = parse_cargo_toml("[dependencies]\nserde\nbroken =\nserde_json = \"1.0\"\n");
    assert_eq!(broken.entries, vec![entry("serde_json", "1.0", VersionPolicy::Range)]);
    assert_eq!(broken.skipped_lines, 2);
}

/// Parser rule (go): `require` blocks and single-line requires are pinned to
/// the module version; `// indirect` comments and replace directives are not
/// extra dependencies.
#[test]
fn go_mod_parser_reads_require_block_and_single_line() {
    let content = r#"module example.com/demo

go 1.22

require (
	github.com/gin-gonic/gin v1.9.1
	golang.org/x/text v0.3.7 // indirect
)

require github.com/pkg/errors v0.9.1

replace example.com/old => example.com/new v1.0.0
"#;
    let parsed = parse_go_mod(content);
    assert_eq!(parsed.ecosystem, Ecosystem::Go);
    assert_eq!(
        parsed.entries,
        vec![
            entry("github.com/gin-gonic/gin", "v1.9.1", VersionPolicy::Pinned),
            entry("golang.org/x/text", "v0.3.7", VersionPolicy::Pinned),
            entry("github.com/pkg/errors", "v0.9.1", VersionPolicy::Pinned),
        ],
        "require entries only, module version kept verbatim"
    );
    assert_eq!(parsed.skipped_lines, 0);
}

/// Parser rule (pip): pyproject `[project] dependencies` + the poetry
/// dependency table, and requirements.txt lines — extras and environment
/// markers are not part of the stored library, includes are skipped and
/// counted.
#[test]
fn pip_parsers_read_pyproject_and_requirements() {
    let pyproject = r#"[project]
name = "demo"
dependencies = [
  "requests>=2.31.0",
  "numpy==1.26.4",
  "click",
]

[tool.poetry.dependencies]
python = "^3.11"
httpx = "^0.27"
pydantic = { version = "2.6.1", optional = true }
"#;
    let parsed = parse_pyproject_toml(pyproject);
    assert_eq!(parsed.ecosystem, Ecosystem::Pip);
    assert_eq!(
        parsed.entries,
        vec![
            entry("requests", ">=2.31.0", VersionPolicy::Range),
            entry("numpy", "1.26.4", VersionPolicy::Pinned),
            entry("click", "", VersionPolicy::Range),
            entry("httpx", "^0.27", VersionPolicy::Range),
            entry("pydantic", "2.6.1", VersionPolicy::Pinned),
        ],
        "poetry's interpreter requirement (python) is not a library"
    );
    assert_eq!(parsed.skipped_lines, 0);

    let requirements = r#"# core
requests==2.31.0
numpy>=1.26
flask[async]~=3.0
-r dev-requirements.txt
pytest ; python_version >= "3.9"
"#;
    let parsed = parse_requirements_txt(requirements);
    assert_eq!(parsed.ecosystem, Ecosystem::Pip);
    assert_eq!(
        parsed.entries,
        vec![
            entry("requests", "2.31.0", VersionPolicy::Pinned),
            entry("numpy", ">=1.26", VersionPolicy::Range),
            entry("flask", "~=3.0", VersionPolicy::Range),
            entry("pytest", "", VersionPolicy::Range),
        ],
        "extras stripped, environment marker ignored, `==` pin stripped to the version"
    );
    assert_eq!(parsed.skipped_lines, 1, "the `-r` include line is not a requirement");
}

/// Parser rule (C family): the four remaining v1 formats parse their minimal
/// fixture — CMakeLists `find_package`, pom.xml `<dependency>` coordinates,
/// build.gradle coordinate strings and composer.json require tables.
#[test]
fn cmake_maven_gradle_composer_and_gemfile_parsers() {
    let cmake = parse_cmake_lists(
        "cmake_minimum_required(VERSION 3.20)\nproject(demo)\n\
         find_package(OpenSSL 3.0 REQUIRED)\n\
         find_package(Boost REQUIRED COMPONENTS system)\n",
    );
    assert_eq!(cmake.ecosystem, Ecosystem::Cmake);
    assert_eq!(
        cmake.entries,
        vec![
            entry("OpenSSL", "3.0", VersionPolicy::Pinned),
            entry("Boost", "", VersionPolicy::Range),
        ],
        "a find_package without a version carries no pin"
    );
    assert_eq!(cmake.skipped_lines, 0);

    let pom = parse_pom_xml(
        r#"<project>
  <dependencies>
    <dependency>
      <groupId>com.fasterxml.jackson.core</groupId>
      <artifactId>jackson-databind</artifactId>
      <version>2.17.0</version>
    </dependency>
    <dependency>
      <groupId>org.springframework</groupId>
      <artifactId>spring-core</artifactId>
      <version>${spring.version}</version>
    </dependency>
  </dependencies>
</project>"#,
    );
    assert_eq!(pom.ecosystem, Ecosystem::Maven);
    assert_eq!(
        pom.entries,
        vec![
            entry(
                "com.fasterxml.jackson.core:jackson-databind",
                "2.17.0",
                VersionPolicy::Pinned
            ),
            entry("org.springframework:spring-core", "${spring.version}", VersionPolicy::Range),
        ],
        "group:artifact coordinates; a property placeholder is not a pin"
    );
    assert_eq!(pom.skipped_lines, 0);

    let gradle = parse_build_gradle(
        "dependencies {\n\
             implementation \"org.springframework:spring-core:5.3.1\"\n\
             testImplementation 'junit:junit:4.13.2'\n\
             api(\"com.google.guava:guava:32.1.2-jre\")\n\
         }\n",
    );
    assert_eq!(gradle.ecosystem, Ecosystem::Gradle);
    assert_eq!(
        gradle.entries,
        vec![
            entry("org.springframework:spring-core", "5.3.1", VersionPolicy::Pinned),
            entry("junit:junit", "4.13.2", VersionPolicy::Pinned),
            entry("com.google.guava:guava", "32.1.2-jre", VersionPolicy::Pinned),
        ]
    );
    assert_eq!(gradle.skipped_lines, 0);

    let composer = parse_composer_json(
        r#"{
  "require": { "monolog/monolog": "^3.0", "php": ">=8.1" },
  "require-dev": { "phpunit/phpunit": "10.5.0" }
}"#,
    );
    assert_eq!(composer.ecosystem, Ecosystem::Composer);
    assert_eq!(
        composer.entries,
        vec![
            entry("monolog/monolog", "^3.0", VersionPolicy::Range),
            entry("phpunit/phpunit", "10.5.0", VersionPolicy::Pinned),
        ],
        "composer's php platform requirement is not a library"
    );
    assert_eq!(composer.skipped_lines, 0);

    let gemfile = parse_gemfile(
        "source \"https://rubygems.org\"\ngem 'rails', '7.0.4'\ngem \"pg\", \"~> 1.5\"\ngem 'rack'\n",
    );
    assert_eq!(gemfile.ecosystem, Ecosystem::Rubygems);
    assert_eq!(
        gemfile.entries,
        vec![
            entry("rails", "7.0.4", VersionPolicy::Pinned),
            entry("pg", "~> 1.5", VersionPolicy::Range),
            entry("rack", "", VersionPolicy::Range),
        ]
    );
    assert_eq!(gemfile.skipped_lines, 0);
}

/// Dispatch rule: the parser is chosen by file name at any directory depth,
/// and an unrecognized file name is not a manifest (`None`, never a guess).
#[test]
fn manifest_dispatch_matches_file_names_at_any_depth() {
    for (path, ecosystem) in [
        ("package.json", Ecosystem::Npm),
        ("web/package.json", Ecosystem::Npm),
        ("crates/engine/Cargo.toml", Ecosystem::Cargo),
        ("go.mod", Ecosystem::Go),
        ("requirements.txt", Ecosystem::Pip),
        ("pyproject.toml", Ecosystem::Pip),
        ("CMakeLists.txt", Ecosystem::Cmake),
        ("pom.xml", Ecosystem::Maven),
        ("build.gradle", Ecosystem::Gradle),
        ("composer.json", Ecosystem::Composer),
        ("Gemfile", Ecosystem::Rubygems),
    ] {
        let parsed = parse_manifest(path, "").unwrap_or_else(|| panic!("{path} must dispatch"));
        assert_eq!(parsed.ecosystem, ecosystem, "{path} ecosystem");
    }
    assert!(parse_manifest("README.md", "").is_none(), "not a manifest");
    assert!(parse_manifest("package-lock.json", "").is_none(), "lock files are not manifests");
}

// ---------------------------------------------------------------------------
// Adoption history (D25 spirit: append only, latest wins)
// ---------------------------------------------------------------------------

/// Adoption rule: `mq_libraries` is unique per (scope, ecosystem, name) and
/// adoptions are appended per version — the previous row stays as history and
/// the latest query reads the newest row. Re-recording the same version is
/// idempotent (no new row, no error).
#[test]
fn adoption_history_is_append_only_and_idempotent() {
    let (_dir, store) = open_store();
    let scope = acme();

    let first = store
        .write(|tx| {
            record_adoption(
                tx,
                &scope,
                &NewAdoption {
                    manifest_path: "package.json",
                    library: "react",
                    ecosystem: Ecosystem::Npm,
                    version: "18.2.0",
                    policy: VersionPolicy::Pinned,
                    adopted_from_commit: None,
                },
            )
        })
        .expect("record first adoption");
    assert!(first.created);
    assert_eq!(first.adoption.version, "18.2.0");
    assert_eq!(first.adoption.version_policy, "pinned");
    assert_eq!(first.adoption.adopted_from_commit, None);

    // Same (manifest, library, version): no new row, same stored row.
    let replay = store
        .write(|tx| {
            record_adoption(
                tx,
                &scope,
                &NewAdoption {
                    manifest_path: "package.json",
                    library: "react",
                    ecosystem: Ecosystem::Npm,
                    version: "18.2.0",
                    policy: VersionPolicy::Pinned,
                    adopted_from_commit: Some("ignored-on-replay"),
                },
            )
        })
        .expect("replay adoption");
    assert!(!replay.created, "a same-version re-scan must not add a row");
    assert_eq!(replay.adoption.id, first.adoption.id);

    let bumped = store
        .write(|tx| {
            record_adoption(
                tx,
                &scope,
                &NewAdoption {
                    manifest_path: "package.json",
                    library: "react",
                    ecosystem: Ecosystem::Npm,
                    version: "19.0.0",
                    policy: VersionPolicy::Range,
                    adopted_from_commit: None,
                },
            )
        })
        .expect("record version bump");
    assert!(bumped.created);
    assert_ne!(bumped.adoption.id, first.adoption.id);
    assert_eq!(
        bumped.adoption.library_id, first.adoption.library_id,
        "one mq_libraries row per (scope, ecosystem, name)"
    );

    let latest: Option<Adoption> = store
        .write(|tx| latest_adoption(tx, &scope, "package.json", "react"))
        .expect("latest adoption");
    let latest = latest.expect("react is adopted");
    assert_eq!(latest.version, "19.0.0", "the newest row wins");
    assert_eq!(latest.version_policy, "range");

    assert_eq!(count(&store, "mq_library_adoptions"), 2, "history preserved, no UPDATE");
    assert_eq!(count(&store, "mq_libraries"), 1, "library identity deduped");

    let per_manifest = store
        .write(|tx| latest_adoptions(tx, &scope, "package.json"))
        .expect("latest adoptions of one manifest");
    assert_eq!(per_manifest.len(), 1);
    assert_eq!(per_manifest[0].version, "19.0.0");

    // Library identity is ecosystem-scoped: a same-named crate is another row.
    let (npm_id, cargo_id) = store
        .write(|tx| {
            Ok((
                ensure_library(tx, &scope, "react", Ecosystem::Npm)?,
                ensure_library(tx, &scope, "react", Ecosystem::Cargo)?,
            ))
        })
        .expect("ensure libraries");
    assert_eq!(npm_id, first.adoption.library_id);
    assert_ne!(cargo_id, npm_id);

    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// version_drift propagation (D25/D26) + post-commit jobs (D27-PA3)
// ---------------------------------------------------------------------------

/// version_drift rule: a bump appends the new adoption, puts the affected
/// facts into `at_review` / `needs_review`, queues a derived
/// `fact_revalidation` candidate and ENQUEUES an `evidence_fetch` job with the
/// library + version pair. Nothing is executed and no network is touched in the
/// transaction (PA3): the job is still `queued` with zero attempts.
#[test]
fn version_bump_propagates_drift_and_enqueues_evidence_job() {
    let (_dir, store) = open_store();
    let scope = acme();
    let (react_fact, vue_fact) = seed_adopted_fact(&store);
    assert_eq!(fact_state(&store, react_fact), ("candidate".to_owned(), "active".to_owned()));

    let parsed = parse_package_json(r#"{"dependencies":{"react":"19.0.0"}}"#);
    let outcome = store
        .write(|tx| sync_manifest(tx, &scope, "package.json", &parsed))
        .expect("sync manifest");

    assert_eq!(outcome.changes.len(), 1);
    let change = &outcome.changes[0];
    assert_eq!(change.library, "react");
    assert_eq!(change.from_version, "18.2.0");
    assert_eq!(change.to_version, "19.0.0");
    assert_eq!(change.ecosystem, Ecosystem::Npm);
    assert_eq!(outcome.recorded.len(), 1);
    assert!(outcome.recorded[0].created);
    assert_eq!(outcome.recorded[0].adoption.version, "19.0.0");
    assert_eq!(outcome.affected_fact_ids, vec![react_fact]);
    assert_eq!(outcome.review_candidate_ids.len(), 1);
    assert_eq!(outcome.job_ids.len(), 1);

    assert_eq!(
        fact_state(&store, react_fact),
        ("at_review".to_owned(), "needs_review".to_owned()),
        "the drifted fact is flagged for review, never deleted"
    );
    assert_eq!(
        fact_state(&store, vue_fact),
        ("candidate".to_owned(), "active".to_owned()),
        "facts of another library are untouched"
    );

    assert_eq!(
        candidates(&store),
        vec![(
            "fact_revalidation".to_owned(),
            "derived".to_owned(),
            Some("version_drift react 18.2.0→19.0.0".to_owned()),
            "pending".to_owned(),
        )],
        "D11: the revalidation is a typed, derived proposal"
    );

    let jobs = jobs(&store);
    assert_eq!(jobs.len(), 1);
    let (kind, payload, status, attempts, started_at) = &jobs[0];
    assert_eq!(kind, "evidence_fetch");
    assert_eq!(status, "queued", "the job is never run inside the transaction (PA3)");
    assert_eq!(*attempts, 0);
    assert_eq!(*started_at, None, "no attempt was started");
    assert!(payload.contains("\"library\":\"react\""), "payload: {payload}");
    assert!(payload.contains("\"from_version\":\"18.2.0\""), "payload: {payload}");
    assert!(payload.contains("\"to_version\":\"19.0.0\""), "payload: {payload}");

    assert_eq!(count(&store, "mq_library_adoptions"), 2, "bump appended, history kept");
    store.close().expect("close");
}

/// Idempotency rule: rescanning an unchanged manifest records nothing new,
/// propagates no drift and enqueues no job — a sync loop cannot inflate the
/// review queue or the job queue.
#[test]
fn rescanning_unchanged_manifest_changes_nothing() {
    let (_dir, store) = open_store();
    let scope = acme();
    let (react_fact, _vue_fact) = seed_adopted_fact(&store);
    let parsed = parse_package_json(r#"{"dependencies":{"react":"19.0.0"}}"#);

    let first = store
        .write(|tx| sync_manifest(tx, &scope, "package.json", &parsed))
        .expect("first sync");
    assert_eq!(first.changes.len(), 1);
    let (adoptions, candidates_before, jobs_before) = (
        count(&store, "mq_library_adoptions"),
        count(&store, "mq_review_candidates"),
        count(&store, "mq_sync_jobs"),
    );

    let rescan = store
        .write(|tx| sync_manifest(tx, &scope, "package.json", &parsed))
        .expect("second sync");
    assert!(rescan.changes.is_empty(), "no version changed");
    assert_eq!(rescan.recorded.len(), 1);
    assert!(!rescan.recorded[0].created, "the adoption row already exists");
    assert!(rescan.affected_fact_ids.is_empty());
    assert!(rescan.review_candidate_ids.is_empty());
    assert!(rescan.job_ids.is_empty());

    assert_eq!(count(&store, "mq_library_adoptions"), adoptions);
    assert_eq!(count(&store, "mq_review_candidates"), candidates_before);
    assert_eq!(count(&store, "mq_sync_jobs"), jobs_before);
    assert_eq!(
        fact_state(&store, react_fact),
        ("at_review".to_owned(), "needs_review".to_owned()),
        "the rescan neither repeats nor reverts the drift verdict"
    );
    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// Post-commit job queue (D27-PA3)
// ---------------------------------------------------------------------------

/// Job lifecycle rule: enqueue leaves a job `queued` with zero attempts;
/// dequeue takes the oldest queued job, flips it `running` and counts the
/// attempt; completion records `done` or `failed` (+ `last_error`); a failed
/// job is re-enqueued only by an explicit caller action (no auto-retry) and the
/// payload survives for the retry.
#[test]
fn job_queue_lifecycle_dequeue_complete_and_requeue() {
    let (_dir, store) = open_store();
    let scope = acme();

    let (first_id, second_id) = store
        .write(|tx| {
            Ok((
                enqueue_job(
                    tx,
                    &scope,
                    &NewJob {
                        kind: JobKind::EvidenceFetch,
                        payload_json: "{\"library\":\"react\",\"from_version\":\"18.2.0\",\"to_version\":\"19.0.0\"}",
                    },
                )?,
                enqueue_job(
                    tx,
                    &scope,
                    &NewJob { kind: JobKind::RevalidationSweep, payload_json: "{}" },
                )?,
            ))
        })
        .expect("enqueue two jobs");
    assert_ne!(first_id, second_id);

    let dequeued: Option<SyncJob> = store
        .write(|tx| dequeue_next_job(tx, &scope))
        .expect("dequeue first job");
    let dequeued = dequeued.expect("a queued job exists");
    assert_eq!(dequeued.id, first_id, "FIFO: the oldest queued job runs first");
    assert_eq!(dequeued.status, "running");
    assert_eq!(dequeued.attempts, 1, "dequeue counts the attempt");
    assert!(dequeued.started_at.is_some(), "started_at is stamped at dequeue");
    assert_eq!(dequeued.completed_at, None);

    let done: SyncJob = store
        .write(|tx| complete_job(tx, dequeued.id, JobCompletion::Succeeded))
        .expect("complete ok");
    assert_eq!(done.status, "done");
    assert!(done.completed_at.is_some());
    assert_eq!(done.last_error, None);

    let second: SyncJob = store
        .write(|tx| dequeue_next_job(tx, &scope))
        .expect("dequeue second job")
        .expect("second job queued");
    assert_eq!(second.id, second_id);
    assert_eq!(second.attempts, 1);

    let failed: SyncJob = store
        .write(|tx| complete_job(tx, second.id, JobCompletion::Failed("context7 timeout")))
        .expect("complete failed");
    assert_eq!(failed.status, "failed");
    assert_eq!(failed.last_error.as_deref(), Some("context7 timeout"));
    assert!(failed.completed_at.is_some());

    // No auto-retry: the failed job stays failed until the caller re-enqueues.
    assert_eq!(
        store.write(|tx| dequeue_next_job(tx, &scope)).expect("dequeue when empty"),
        None,
        "a failed job is never picked up again without an explicit re-enqueue"
    );
    let requeue = store
        .write(|tx| requeue_failed_job(tx, failed.id))
        .expect("re-enqueue failed job");
    assert_eq!(requeue.status, "queued");
    assert_eq!(requeue.attempts, 1, "attempt history is kept");
    assert_eq!(requeue.started_at, None);
    assert_eq!(requeue.completed_at, None);
    assert_eq!(requeue.last_error, None);
    assert_eq!(requeue.payload_json, failed.payload_json, "the payload survives for the retry");

    let retried: SyncJob = store
        .write(|tx| dequeue_next_job(tx, &scope))
        .expect("dequeue retried job")
        .expect("re-enqueued job is queued again");
    assert_eq!(retried.id, failed.id);
    assert_eq!(retried.attempts, 2, "the retry is a new attempt");

    // Only a failed job can be re-enqueued.
    let rejected = store
        .write(|tx| requeue_failed_job(tx, retried.id))
        .expect_err("a running job is not re-enqueued");
    assert!(
        rejected.to_string().contains("Query returned no rows"),
        "expected the not-failed guard to reject, got: {rejected}"
    );

    store.close().expect("close");
}

// ---------------------------------------------------------------------------
// Git attribution (D17-S1)
// ---------------------------------------------------------------------------

/// One git command in `repo`, with the determinism knobs that keep the test
/// independent of the developer's git config. `None` means the git binary is
/// not available (the caller skips).
fn run_git(repo: &Path, date: Option<&str>, args: &[&str]) -> Option<Output> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Mnemora Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args);
    if let Some(date) = date {
        command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
    }
    command.output().ok()
}

/// Run a git command that must succeed.
fn git(repo: &Path, args: &[&str]) -> String {
    let output = run_git(repo, None, args).expect("git binary required");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// `git init` plus a commit at an explicit timestamp (commit dates make the
/// log order deterministic inside one test run).
fn init_repo(repo: &Path) -> Option<()> {
    run_git(repo, None, &["--version"])?;
    git(repo, &["init", "-q"]);
    Some(())
}

fn commit(repo: &Path, message: &str, date: &str) -> String {
    git(repo, &["add", "-A"]);
    let output = run_git(repo, Some(date), &["commit", "-q", "-m", message]).expect("git binary");
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(repo, &["rev-parse", "HEAD"])
}

/// Attribution rule (D17-S1): ONE `git log` pass attributes every queried path
/// to its newest commit with the number of commits that touched it; an
/// untracked path has no attribution; the walk stops as soon as every queried
/// path is matched and a commit touches none of them (the full history is
/// never walked). A missing git binary skips the test instead of failing it.
#[test]
fn git_attribution_reads_real_history_in_one_pass() {
    let repo = tempdir().expect("system temp dir");
    if init_repo(repo.path()).is_none() {
        eprintln!("SKIP git_attribution_reads_real_history_in_one_pass: git binary unavailable");
        return;
    }

    fs::write(repo.path().join("a.txt"), "v1").expect("write a.txt v1");
    let _v1 = commit(repo.path(), "first", "2026-01-01T00:00:01+0000");
    fs::write(repo.path().join("a.txt"), "v2").expect("edit a.txt");
    fs::write(repo.path().join("b.txt"), "created at v2").expect("write b.txt");
    let v2 = commit(repo.path(), "second", "2026-01-01T00:00:02+0000");

    let attribution = match attribute(
        repo.path(),
        &[PathBuf::from("a.txt"), PathBuf::from("b.txt"), PathBuf::from("untracked.txt")],
    ) {
        Ok(attribution) => attribution,
        Err(GitError::Unavailable(_)) => {
            eprintln!("SKIP git_attribution_reads_real_history_in_one_pass: git binary unavailable");
            return;
        }
        Err(error) => panic!("attribution failed: {error}"),
    };

    let a = attribution.per_path.get(Path::new("a.txt")).expect("a.txt is tracked");
    assert_eq!(a.last_commit.oid, v2, "a.txt points at the commit that changed it last");
    assert_eq!(a.commit_count, 2, "both commits touched a.txt");
    assert_eq!(a.last_commit.author, "Mnemora Test");
    assert_eq!(a.last_commit.subject, "second");
    assert_eq!(a.last_commit.short_oid, v2[..7], "short oid is the abbreviated commit id");
    assert!(a.last_commit.timestamp.is_some(), "the author timestamp is part of the delta");

    let b = attribution.per_path.get(Path::new("b.txt")).expect("b.txt is tracked");
    assert_eq!(b.last_commit.oid, v2);
    assert_eq!(b.commit_count, 1, "b.txt exists only since the second commit");
    assert!(
        !attribution.per_path.contains_key(Path::new("untracked.txt")),
        "an untracked path has no attribution"
    );
    assert_eq!(attribution.commits_walked, 2, "two commits exist");

    // Early stop: a path touched only by the newest commit must not force a
    // walk over the rest of the history.
    let early = tempdir().expect("system temp dir");
    init_repo(early.path()).expect("git was available above");
    fs::write(early.path().join("x.txt"), "x").expect("write x.txt");
    let _first = commit(early.path(), "one", "2026-01-01T00:00:01+0000");
    fs::write(early.path().join("y.txt"), "y").expect("write y.txt");
    let _second = commit(early.path(), "two", "2026-01-01T00:00:02+0000");
    fs::write(early.path().join("a.txt"), "a").expect("write a.txt");
    let newest = commit(early.path(), "three", "2026-01-01T00:00:03+0000");

    let walked = attribute(early.path(), &[PathBuf::from("a.txt")]).expect("attribution");
    let only = walked.per_path.get(Path::new("a.txt")).expect("a.txt is tracked");
    assert_eq!(only.last_commit.oid, newest);
    assert_eq!(only.commit_count, 1, "only the newest commit touched a.txt");
    let total: u64 = git(early.path(), &["rev-list", "--count", "HEAD"])
        .parse()
        .expect("commit count");
    assert_eq!(total, 3);
    assert_eq!(
        walked.commits_walked, 2,
        "the pass stops at the first commit that touches no requested path"
    );
    assert!(
        walked.commits_walked < total,
        "the full history is never walked when every path matched early"
    );

    // A repository without commits is an empty attribution, not an error.
    let empty = tempdir().expect("system temp dir");
    init_repo(empty.path()).expect("git was available above");
    let empty_attribution =
        attribute(empty.path(), &[PathBuf::from("a.txt")]).expect("empty repo tolerated");
    assert!(empty_attribution.per_path.is_empty());
}

/// Backfill rule (T7 integration of git attribution + adoptions): an adoption
/// recorded without commit provenance is filled from the attributed
/// `last_commit` of its manifest path, and a second backfill finds nothing left
/// to fill.
#[test]
fn adoption_commit_backfill_uses_git_attribution() {
    let repo = tempdir().expect("system temp dir");
    if init_repo(repo.path()).is_none() {
        eprintln!("SKIP adoption_commit_backfill_uses_git_attribution: git binary unavailable");
        return;
    }
    fs::write(repo.path().join("package.json"), "{\"dependencies\":{\"react\":\"18.2.0\"}}")
        .expect("write manifest");
    let manifest_commit = commit(repo.path(), "add manifest", "2026-01-01T00:00:01+0000");
    fs::write(repo.path().join("src.js"), "console.log(1);").expect("write source");
    let _later = commit(repo.path(), "unrelated change", "2026-01-01T00:00:02+0000");

    let (_dir, store) = open_store();
    let scope = acme();
    let recorded: RecordedAdoption = store
        .write(|tx| {
            record_adoption(
                tx,
                &scope,
                &NewAdoption {
                    manifest_path: "package.json",
                    library: "react",
                    ecosystem: Ecosystem::Npm,
                    version: "18.2.0",
                    policy: VersionPolicy::Pinned,
                    adopted_from_commit: None,
                },
            )
        })
        .expect("record unattributed adoption");
    assert_eq!(recorded.adoption.adopted_from_commit, None);

    let attribution = attribute(repo.path(), &[PathBuf::from("package.json")]).expect("attribute");
    let manifest_attribution =
        attribution.per_path.get(Path::new("package.json")).expect("manifest is tracked");
    assert_eq!(
        manifest_attribution.last_commit.oid, manifest_commit,
        "the later commit did not touch the manifest"
    );
    let commit = manifest_attribution.last_commit.short_oid.clone();

    let filled: usize = store
        .write(|tx| backfill_adopted_from_commit(tx, &scope, "package.json", &commit))
        .expect("backfill adoption commit");
    assert_eq!(filled, 1, "the unattributed adoption row is filled once");
    let latest = store
        .write(|tx| latest_adoption(tx, &scope, "package.json", "react"))
        .expect("latest adoption")
        .expect("react is adopted");
    assert_eq!(latest.adopted_from_commit.as_deref(), Some(commit.as_str()));

    let refilled: usize = store
        .write(|tx| backfill_adopted_from_commit(tx, &scope, "package.json", &commit))
        .expect("backfill again");
    assert_eq!(refilled, 0, "attributed rows are not rewritten");

    store.close().expect("close");
}
