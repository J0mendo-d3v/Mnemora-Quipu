//! Post-commit pipelines (task T12; D13/D17/D25/D26/D27-PA3).
//!
//! ## `/sync` — one sequential, filesystem-first pipeline
//!
//! 1. [`codegraph::plan_sync`] reads the scope's stored rows and scans the tree
//!    through the engine's stat gate (D13): a file whose stored `(size, mtime)`
//!    still matches keeps its stored hash without being read, and a file whose
//!    stored hash, drift verdict and error count prove its rows exact is not
//!    scheduled for parsing at all. Nothing is written and no transaction is
//!    open during planning.
//! 2. The daemon parses only `plan.to_parse`, outside every transaction (pure
//!    file work), so no file I/O ever runs inside `BEGIN IMMEDIATE`.
//! 3. [`codegraph::apply_sync`] persists the parsed files and reconciles drift
//!    from the hashes the scan already computed — one hash pass per request,
//!    inside a single `BEGIN IMMEDIATE` transaction (rename-tolerant symbols,
//!    deferred refs, `files_persisted`/`files_skipped`).
//!
//! 3b. Resolution (round v1.8.0, T1 [S3,S4]): [`resolution::plan_resolution`]
//!    decides, per ecosystem's declared rules, where every DUE ref points
//!    (pending, stale resolver version, changed governing manifest, or a
//!    destination that stopped being true); [`resolution::apply_resolution`]
//!    writes those verdicts in one short transaction. Planning is read-only and
//!    reads the manifests from disk, so no file I/O runs inside the write
//!    transaction; a warm sync leaves every stored verdict alone. Resolution
//!    writes code-ref state only — never a bridge edge (D24-H3).
//! 4. Every manifest the registry parses is synced through
//!    [`registry::sync_manifest`] — adoption history plus the in-transaction
//!    `version_drift` propagation and the post-commit `evidence_fetch` enqueue.
//!
//! 4b. Release notes (S4, round `release-notes-ingestion`): the repo-root
//!    release-notes files are parsed by the deterministic changelog parser and
//!    coupled to the adoptions the step above just recorded. No new tool, no
//!    new phase command: this is a stage of the one sync (the "Release-notes
//!    stage (S4)" section below is its contract).
//! 5. [`gitmeta::attribute`] runs one `git log` pass over the changed files and
//!    the manifests; manifest adoptions are enriched through
//!    [`registry::backfill_adopted_from_commit`]. Outside a repository the pass
//!    degrades to a reported note (never a failed sync).
//! 6. [`engram_reader::sweep_orphans`] refreshes the evidence chain; an offline
//!    reader is fail-open (reported note, nothing marked).
//! 7. [`engram_reader::promote_candidate`] (S15) pulls one bounded compact
//!    search page for the scope's Engram project and upserts one episode ref
//!    per hit — refs only (`promote_full_text` stays false, D24-H3), and
//!    offline-safe exactly like the sweep: transport trouble logs one line,
//!    the sync continues and `last_run_at` does not advance.
//!
//! Every `/sync` answer carries `timings`, one wall-clock measurement per
//! sequential phase (`scan_ms`, `parse_ms`, `persist_ms`, `drift_ms`,
//! `resolve_ms`, `manifests_ms`, `git_ms`, `engram_sweep_ms`,
//! `engram_promote_ms`, `jobs_ms`) plus `total_ms`.
//! `scan_ms` covers the plan (stored-row read + stat-gated scan), `parse_ms`
//! the files this run actually parsed — a warm sync that skips every unchanged
//! file reports `0`, which is what makes the saving visible — and `drift_ms`
//! the reconcile the engine measures inside the apply transaction. `manifests_ms`
//! is the adoption phase: the manifest sync of step 4 plus, right after it, the
//! release-notes stage of step 4b. The file
//! counts say the same in numbers: `files_scanned` is the scan's batch,
//! `files_parsed` the files handed to the parser, `files_persisted` the files
//! whose symbol rows were written and `files_skipped` the files the plan (and,
//! if it comes to that, the persist step) had nothing to write for.
//! The same values are appended as `sync.phase.<name>.duration_ms` metrics;
//! `sync.duration_ms` stays the whole-pipeline total so history is comparable.
//! `jobs_ms` is zero on `/sync`: this request only enqueues `evidence_fetch`
//! rows (D27-PA3), while `/jobs/run` executes them.
//!
//! Network work is never inside a transaction: `/sync` only enqueues
//! `evidence_fetch` rows, and [`run_next_job`] executes a dequeued one after
//! its queue transaction committed (D27-PA3).
//!
//! ## Release-notes stage (S4)
//!
//! The stage reads **repo-root** release notes only — first-party and
//! deterministic (S1), never recursive. The accepted names are exactly
//! `CHANGELOG`, `CHANGELOG*.md` (the `CHANGELOG` prefix with any suffix and the
//! `.md` extension, so `CHANGELOG.md`, `CHANGELOG-2024.md` and
//! `CHANGELOG_v2.md` all match), `RELEASES` and `RELEASES.md`, matched
//! case-sensitively against the file name of a regular file in `root` itself. A
//! `sub/dir/CHANGELOG.md` is therefore never read, and no walk descends.
//!
//! Per file it calls [`changelog::ingest_changelog`] and immediately
//! [`changelog::couple_changelog_drift`] with the SAME text (R2's caller
//! contract: the coupling reads its evidence — the heading line — out of the
//! bytes that were parsed). Both run inside the stage's one write transaction,
//! with every file read BEFORE `BEGIN IMMEDIATE`, so the file phase keeps its
//! "no file I/O inside a transaction" discipline. Files are independent: no
//! file's parse or coupling reads another's state, and a file that cannot be
//! read is reported in `notes`, skipped, and its error recorded for
//! `/doctor`.
//!
//! The stage performs **no network work**: coupling only compares stored
//! adoptions and enqueues review candidates (D11/D27-PA3), and the
//! `evidence_fetch` jobs of a version bump stay the manifest stage's.
//!
//! Its outcome is recorded once per scope in `mq_reader_state` (stream key
//! `changelog`) as a [`ChangelogStatus`]: the files seen, the version blocks
//! found, the drift candidates raised and the LAST file's path, content hash and
//! error. `/summary` reports that record as the `release_notes` counter and
//! `mnemora doctor` as its `changelog_parse` row — one writer, two readers, so
//! the two surfaces can never disagree. A repo without release notes leaves no
//! status row at all and both surfaces report zeros.
//!
//! ## `/jobs/run` — `evidence_fetch` against context7 (resolve, then fetch)
//!
//! Takes the oldest queued job, RESOLVES the manifest library name to a context7
//! library id ([`resolve_library`]), fetches the docs for that id through
//! the context7 public client (both calls outside any transaction), then stores
//! the classified source entry in `mq_sources` + `mq_source_versions` and closes
//! the job. **No fact is created or mutated** (D24-H3: the reader feeds
//! evidence, humans/agents capture knowledge). The honest v1 scope is the
//! full-topic document record; per-chunk `mq_fact_evidence` binding for facts
//! that already cite the library is the T11-suffix follow-up.
//!
//! Resolving first is not optional: context7's docs endpoint takes a library
//! RESOURCE (`username/library[/version]`), so the bare manifest name (`serde`,
//! `left-pad`) is answered with `400 invalid_format` — the live defect this
//! flow fixes. The id the job resolved to is written back into the job payload
//! (`resolved_library_id`) and reported in the run's outcome, so a
//! resolved-then-fetched job stays distinguishable from the old failed one.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use context7::Context7Client;
use engine::changelog;
use engine::codegraph;
use engine::engram_reader;
use engine::gitmeta;
use engine::registry::{self, JobCompletion, SyncJob, parse_manifest};
use engine::scope::ScopeId;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::api::{ApiError, DaemonState};

/// `mq_reader_state` stream name of the post-sync promotion cursor (S15).
const PROMOTE_STATE_KEY: &str = "engram-promote";

/// `mq_reader_state` stream name of the last release-notes parse (S4).
const CHANGELOG_STATE_KEY: &str = "changelog";

/// Manifest file names the registry knows (D26 list; mirrors
/// `registry::parse_manifest`). Discovery never guesses by extension.
const MANIFEST_NAMES: &[&str] = &[
    "package.json",
    "Cargo.toml",
    "go.mod",
    "requirements.txt",
    "pyproject.toml",
    "CMakeLists.txt",
    "pom.xml",
    "build.gradle",
    "composer.json",
    "Gemfile",
];

/// Walk `root` filesystem-first for known manifests, honoring the engine's
/// excluded directories (`.git`, `node_modules`, `target`, ...). Symlinked
/// files are not followed, so the set is deterministic.
fn discover_manifests(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if codegraph::is_excluded(&path, &[]) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                pending.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let known = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| MANIFEST_NAMES.contains(&name));
            if known
                && let Ok(relative) = path.strip_prefix(root)
            {
                found.push(relative.to_path_buf());
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn relative_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Whether one file NAME is a release-notes file the stage accepts (S1):
/// `CHANGELOG`, `CHANGELOG*.md`, `RELEASES` or `RELEASES.md`, matched
/// case-sensitively. The exact set is documented on the module's
/// "Release-notes stage (S4)" section.
fn is_changelog_name(name: &str) -> bool {
    name == "CHANGELOG"
        || name == "RELEASES"
        || name == "RELEASES.md"
        || (name.starts_with("CHANGELOG") && name.ends_with(".md"))
}

/// Root-level release-notes files of `root`, sorted, as repo-relative names.
///
/// One `read_dir` of `root` and nothing else: the stage is root-level only
/// (S1), so no directory is entered, no symlink is followed and a nested
/// changelog can never be discovered.
fn discover_changelogs(root: &Path) -> Vec<String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    let mut found: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_changelog_name(&name) {
            found.push(name);
        }
    }
    found.sort();
    found
}

/// One `/sync` phase's wall time. The phases run sequentially, so each span is
/// exclusive; `persist` includes the transaction envelope around the writes.
#[derive(Debug, Default, Clone, Copy)]
struct PhaseTimings {
    scan: Duration,
    parse: Duration,
    persist: Duration,
    drift: Duration,
    resolve: Duration,
    manifests: Duration,
    git: Duration,
    engram_sweep: Duration,
    engram_promote: Duration,
    jobs: Duration,
}

impl PhaseTimings {
    fn millis(duration: Duration) -> f64 {
        duration.as_millis() as f64
    }

    /// The documented additive `/sync` field; existing keys are untouched.
    /// Integer milliseconds match the existing `sync.duration_ms` resolution.
    fn json(self, total: Duration) -> Value {
        json!({
            "scan_ms": Self::millis(self.scan) as u64,
            "parse_ms": Self::millis(self.parse) as u64,
            "persist_ms": Self::millis(self.persist) as u64,
            "drift_ms": Self::millis(self.drift) as u64,
            "resolve_ms": Self::millis(self.resolve) as u64,
            "manifests_ms": Self::millis(self.manifests) as u64,
            "git_ms": Self::millis(self.git) as u64,
            "engram_sweep_ms": Self::millis(self.engram_sweep) as u64,
            "engram_promote_ms": Self::millis(self.engram_promote) as u64,
            "jobs_ms": Self::millis(self.jobs) as u64,
            "total_ms": Self::millis(total) as u64,
        })
    }
}

/// `mode` is accepted for the T9 contract ("incremental" | "full"); both run
/// the same filesystem-first reconcile, and the per-file skip is driven by the
/// stored content hash (D13), never by the mode string.
///
/// `paths` is the normalized `paths` filter of one request (repo-relative
/// file-or-directory prefixes), or `None` for the whole repo. It bounds the
/// file phase only — scan, drift, parse, persist — so git attribution,
/// manifests and the Engram orphan sweep keep their whole-repo behavior; the
/// response's `notes` says so (F3), so a caller never reads a subset sync as a
/// whole-repo one.
pub fn run_sync(
    state: &DaemonState,
    scope: &ScopeId,
    root: &Path,
    mode: &str,
    paths: Option<&[String]>,
) -> Result<Value, ApiError> {
    if !root.is_dir() {
        return Err(ApiError::BadRequest(format!(
            "sync root {} is not a directory",
            root.display()
        )));
    }
    let started = Instant::now();
    let mut notes: Vec<String> = Vec::new();
    let mut timings = PhaseTimings::default();

    // 1. Plan: the stored rows plus one stat-gated scan; the churn verdict
    // splits the batch without opening a transaction or reading file bytes a
    // matching `(size, mtime)` lets us trust (D13).
    let plan_started = Instant::now();
    let plan = state
        .store
        .read_codegraph(|conn| codegraph::plan_sync_paths(conn, scope, root, paths))?;
    timings.scan = plan_started.elapsed();
    let files = &plan.scan.files;
    if plan.paths.is_some() {
        // F3: the filter is not silent, and it is not the whole pipeline.
        notes.push(format!(
            "paths filter applied to the file phase only ({} of {} files in scope)",
            files.len(),
            plan.scan_paths.len()
        ));
    }
    if plan.scan.unreadable > 0 {
        notes.push(format!(
            "{} filesystem entries were unreadable and skipped",
            plan.scan.unreadable
        ));
    }

    // 2. Parse outside every transaction: `plan.to_parse` is exactly the files
    // whose stored rows are not provably exact.
    let parse_started = Instant::now();
    let mut parsed: Vec<(codegraph::ChangedFile, codegraph::ParsedFile)> =
        Vec::with_capacity(plan.to_parse.len());
    for file in &plan.to_parse {
        let Some(lang) = codegraph::Lang::from_path(Path::new(&file.path)) else {
            continue;
        };
        let parsed_file = codegraph::parse_file(&root.join(&file.path), &file.path, lang)?;
        parsed.push((file.clone(), parsed_file));
    }
    timings.parse = parse_started.elapsed();
    let files_parsed = parsed.len();

    // 3. Apply: persist the parsed files and reconcile drift from the hashes
    // the scan already computed, in one write transaction. The engine measures
    // the drift span itself, so `drift_ms` stays a real measurement of the
    // (now stat-only) reconcile instead of a share of the persist step.
    let apply_started = Instant::now();
    let applied = state
        .store
        .write_codegraph(|tx| codegraph::apply_sync(tx, scope, root, &plan, &parsed))?;
    timings.drift = applied.drift_time;
    timings.persist = apply_started.elapsed().saturating_sub(applied.drift_time);
    let summary = applied.summary;
    let drift = applied.drift;

    // 3b. Resolve: the refs this run made due, decided by the project's own
    // rules. Planning reads the manifests (file I/O outside every transaction)
    // and the apply writes the verdicts in one short transaction; a warm sync
    // finds nothing due and resolves nothing.
    let resolve_started = Instant::now();
    let resolution_plan = state
        .store
        .read_codegraph(|conn| codegraph::resolution::plan_resolution(conn, scope, root, paths))?;
    let resolution = state.store.write_codegraph(|tx| {
        codegraph::resolution::apply_resolution(tx, scope, &resolution_plan)
    })?;
    timings.resolve = resolve_started.elapsed();

    // 4. Manifests: adoption history + version_drift + job enqueue (one tx each).
    let manifests_started = Instant::now();
    let manifests = discover_manifests(root);
    let mut manifest_reports = Vec::new();
    let mut adoptions = 0usize;
    let mut adoptions_created = 0usize;
    let mut jobs_enqueued = 0usize;
    let mut changed_paths: Vec<PathBuf> = plan
        .scan_paths
        .iter()
        .map(PathBuf::from)
        .collect();

    for manifest in &manifests {
        let relative = relative_string(manifest);
        let content = match fs::read_to_string(root.join(manifest)) {
            Ok(content) => content,
            Err(error) => {
                notes.push(format!("manifest {relative} unreadable: {error}"));
                continue;
            }
        };
        let Some(parse) = parse_manifest(&relative, &content) else {
            notes.push(format!("manifest {relative} has no registry parser"));
            continue;
        };
        let entries = parse.entries.len();
        let outcome = state
            .store
            .write(|tx| registry::sync_manifest(tx, scope, &relative, &parse))?;
        adoptions += outcome.recorded.len();
        adoptions_created += outcome.recorded.iter().filter(|row| row.created).count();
        jobs_enqueued += outcome.job_ids.len();
        manifest_reports.push(json!({
            "path": relative,
            "ecosystem": parse.ecosystem.as_str(),
            "entries": entries,
            "recorded": outcome.recorded.len(),
            "changed": outcome.changes.len(),
            "jobs": outcome.job_ids.len(),
            "review_candidates": outcome.review_candidate_ids.len(),
        }));
        changed_paths.push(manifest.clone());
    }
    timings.manifests = manifests_started.elapsed();

    // 4b. Release notes (S4): every repo-root `CHANGELOG*.md` / `RELEASES` file
    // is parsed by the deterministic changelog parser and coupled to the
    // adoptions step 4 just recorded. The contents are read here, outside every
    // transaction (the file phase never does I/O inside `BEGIN IMMEDIATE`); the
    // ingest of each file and its coupling then share the stage's ONE write
    // transaction, so a stored version row never exists without its drift
    // verdict. The outcome becomes the scope's [`ChangelogStatus`]: the
    // `release_notes` counter `/summary` serves and the `changelog_parse` row
    // `mnemora doctor` prints.
    let changelogs = discover_changelogs(root);
    if !changelogs.is_empty() {
        let mut documents: Vec<(String, String)> = Vec::with_capacity(changelogs.len());
        let mut last_error: Option<String> = None;
        for path in &changelogs {
            match fs::read_to_string(root.join(path)) {
                Ok(content) => documents.push((path.clone(), content)),
                Err(error) => {
                    // One unreadable file never blocks the others, and the
                    // failure is reported instead of being swallowed.
                    notes.push(format!("changelog {path} unreadable: {error}"));
                    last_error = Some(format!("{path}: {error}"));
                }
            }
        }
        let files_seen = changelogs.len() as i64;
        state.store.write(|tx| {
            let mut status = ChangelogStatus {
                files_seen,
                error: last_error,
                ..ChangelogStatus::default()
            };
            for (path, content) in &documents {
                let ingest = changelog::ingest_changelog(tx, scope, path, content)?;
                status.versions_found += ingest.recorded.len() as i64;
                // R2's caller contract: the coupling is handed the SAME text
                // that was just parsed, so its evidence is the file's own line.
                let drift = changelog::couple_changelog_drift(tx, scope, &ingest, content)?;
                status.drift_candidates += drift.review_candidate_ids.len() as i64;
                status.path = Some(path.clone());
                status.content_hash = Some(ingest.content_hash);
            }
            write_changelog_status(tx, scope, &status)?;
            Ok(())
        })?;
    }

    // 5. One git pass over the changed files + manifests (D17-S1). Outside a
    // repository this degrades to a note; attribution is never invented.
    let git_started = Instant::now();
    let git = match gitmeta::attribute(root, &changed_paths) {
        Ok(attribution) => {
            let mut adoptions_attributed = 0usize;
            for manifest in &manifests {
                let relative = relative_string(manifest);
                if let Some(entry) = attribution.per_path.get(Path::new(&relative)) {
                    adoptions_attributed += state.store.write(|tx| {
                        registry::backfill_adopted_from_commit(
                            tx,
                            scope,
                            &relative,
                            &entry.last_commit.short_oid,
                        )
                    })?;
                }
            }
            json!({
                "commits_walked": attribution.commits_walked,
                "attributed_paths": attribution.per_path.len(),
                "adoptions_attributed": adoptions_attributed,
            })
        }
        Err(error) => {
            let note = format!("git attribution skipped: {error}");
            notes.push(note.clone());
            json!({
                "commits_walked": 0,
                "attributed_paths": 0,
                "adoptions_attributed": 0,
                "note": note,
            })
        }
    };
    timings.git = git_started.elapsed();

    // 6. Engram orphan sweep (D25 evidence_orphan), fail-open: transport
    // trouble skips the run and marks nothing.
    let engram_started = Instant::now();
    let sweep = engram_reader::sweep_orphans(&state.store, &state.engram, scope);
    timings.engram_sweep = engram_started.elapsed();
    let engram_call_ms = PhaseTimings::millis(timings.engram_sweep);
    let mut engram_failed = false;
    let orphan_sweep = match sweep {
        Ok(report) => {
            let note = if report.skipped_offline_or_schema > 0 {
                "engram offline or schema mismatch: sweep skipped (no obsolescence invented)"
            } else if report.checked == 0 {
                "no cited observations to check (the reader was not contacted)"
            } else {
                "sweep complete"
            };
            json!({
                "checked": report.checked,
                "orphaned": report.orphaned,
                "skipped_offline_or_schema": report.skipped_offline_or_schema,
                "note": note,
            })
        }
        Err(error) => {
            engram_failed = true;
            let note = format!("engram sweep skipped: {error}");
            notes.push(note.clone());
            json!({
                "checked": 0,
                "orphaned": 0,
                "skipped_offline_or_schema": 0,
                "note": note,
            })
        }
    };

    // 7. Engram reader promotion (S15): one bounded compact search pull for
    // this scope's Engram project, then one `mq_episode_refs` row per hit
    // (identity: sync id + scope). Reaching this point proves the code-graph
    // half succeeded (every earlier `?` returned). The pull is offline-safe
    // like the sweep: transport trouble logs one line and the sync continues,
    // while `last_run_at` advances only on a run that actually happened, so
    // /status never reports a pull nobody made. Refs only (D24-H3):
    // `promote_full_text` stays false, so no detail GET is issued.
    let promote_started = Instant::now();
    let mut policy = engram_reader::PromotePolicy::default();
    policy.filter.project = Some(scope.project().to_owned());
    let mut engram_promote_failed = false;
    let mut promoted_total = 0usize;
    let engram_promote = match engram_reader::promote_candidate(
        &state.store,
        &state.engram,
        scope,
        &policy,
    ) {
        Ok(report) => {
            promoted_total = report.promoted.len();
            let note = format!(
                "promoted {promoted_total} of {} candidates",
                report.candidates
            );
            // Bookkeeping is best-effort: a failed cursor write must not turn
            // an ingested run into a failed sync, and the note says so.
            let recorded = state.store.write(|tx| {
                let run_at: String = tx.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",
                    [],
                    |row| row.get(0),
                )?;
                engram_reader::update_reader_state(
                    tx,
                    scope,
                    &engram_reader::ReaderCursor {
                        key: PROMOTE_STATE_KEY,
                        last_cursor: None,
                        last_run_at: Some(&run_at),
                        notes: Some(&note),
                    },
                )?;
                Ok(())
            });
            let note = match recorded {
                Ok(()) => note,
                Err(error) => format!("{note}; last_run_at not recorded: {error}"),
            };
            json!({
                "candidates": report.candidates,
                "promoted": promoted_total,
                "note": note,
            })
        }
        Err(error) => {
            engram_promote_failed = true;
            let note = format!("engram promotion skipped: {error}");
            state.logger.log(&note);
            notes.push(note.clone());
            json!({"candidates": 0, "promoted": 0, "note": note})
        }
    };
    timings.engram_promote = promote_started.elapsed();

    // `/sync` only enqueues `evidence_fetch` rows (D27-PA3); execution belongs
    // to `/jobs/run`, so this request spends no wall time in a jobs phase.
    timings.jobs = Duration::ZERO;
    let total_time = started.elapsed();
    let total_ms = PhaseTimings::millis(total_time);

    // Behavior telemetry, best-effort and after every store access: the answer
    // below is already assembled, so a failed metric append cannot change it.
    state.record_metric("sync.duration_ms", total_ms);
    state.record_metric("sync.phase.scan.duration_ms", PhaseTimings::millis(timings.scan));
    state.record_metric("sync.phase.parse.duration_ms", PhaseTimings::millis(timings.parse));
    state.record_metric(
        "sync.phase.persist.duration_ms",
        PhaseTimings::millis(timings.persist),
    );
    state.record_metric(
        "sync.phase.resolve.duration_ms",
        PhaseTimings::millis(timings.resolve),
    );
    state.record_metric("sync.phase.drift.duration_ms", PhaseTimings::millis(timings.drift));
    state.record_metric(
        "sync.phase.manifests.duration_ms",
        PhaseTimings::millis(timings.manifests),
    );
    state.record_metric("sync.phase.git.duration_ms", PhaseTimings::millis(timings.git));
    state.record_metric(
        "sync.phase.engram_sweep.duration_ms",
        PhaseTimings::millis(timings.engram_sweep),
    );
    state.record_metric(
        "sync.phase.engram_promote.duration_ms",
        PhaseTimings::millis(timings.engram_promote),
    );
    state.record_metric("sync.phase.jobs.duration_ms", PhaseTimings::millis(timings.jobs));
    state.record_metric("sync.files", summary.files_persisted as f64);
    state.record_metric("sync.symbols", summary.symbols as f64);
    state.record_metric("sync.adoptions", adoptions as f64);
    state.record_metric("sync.jobs_enqueued", jobs_enqueued as f64);
    state.record_metric("engram.call_ms", engram_call_ms);
    state.record_metric("engram.promoted", promoted_total as f64);
    if engram_failed {
        state.record_metric("engram.error", 1.0);
    }
    if engram_promote_failed {
        state.record_metric("engram.promote_error", 1.0);
    }

    Ok(json!({
        "root": root.to_string_lossy(),
        "mode": mode,
        "timings": timings.json(total_time),
        "files_scanned": files.len(),
        "files_parsed": files_parsed,
        "files_persisted": summary.files_persisted,
        "files_skipped": summary.files_skipped,
        "symbols": summary.symbols,
        "unresolved": summary.unresolved,
        "resolution": {
            "attempted": resolution.attempted,
            "unchanged": resolution.unchanged,
            "resolved": resolution.resolved,
            "external": resolution.external,
            "ambiguous": resolution.ambiguous,
            "failed": resolution.failed,
            "candidates": resolution.candidates,
        },
        "drift": {
            "current": drift.current,
            "changed": drift.changed,
            "missing": drift.missing,
            "unknown": drift.unknown,
        },
        "manifest_count": manifest_reports.len(),
        "manifests": manifest_reports,
        "adoptions": adoptions,
        "adoptions_created": adoptions_created,
        "jobs_enqueued": jobs_enqueued,
        "git": git,
        "orphan_sweep": orphan_sweep,
        "engram_promote": engram_promote,
        "notes": notes,
    }))
}

/// What the last release-notes stage run saw (S4), the one record `/summary`
/// and `mnemora doctor` both read.
///
/// `/summary` serves it as the `release_notes` counter (`files_seen`,
/// `versions_found`, `drift_candidates`) and `/doctor` as its
/// `changelog_parse` row (the same counts plus the LAST file's path, content
/// hash and error). A scope whose sync never found a release-notes file has no
/// record at all, which both surfaces report as zeros rather than inventing a
/// status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangelogStatus {
    /// Release-notes files the stage found at the repo root of this run.
    pub files_seen: i64,
    /// Version blocks those files yielded — parsed, not necessarily new (a
    /// re-parse of the same content stores nothing new, S5).
    pub versions_found: i64,
    /// Drift candidates the coupling raised or reused for those blocks.
    pub drift_candidates: i64,
    /// The LAST file the stage parsed, repo-relative.
    pub path: Option<String>,
    /// SHA-256 of that file's content at parse time.
    pub content_hash: Option<String>,
    /// The last read failure of the run, verbatim, when there was one.
    pub error: Option<String>,
}

/// Record the stage's outcome for `scope` (one row per scope, upserted through
/// the shared reader-state writer, so the `(scope, key)` identity and the
/// canonical-scope FK parent are the writer's own invariants).
pub(crate) fn write_changelog_status(
    conn: &Connection,
    scope: &ScopeId,
    status: &ChangelogStatus,
) -> rusqlite::Result<()> {
    let notes = json!({
        "files_seen": status.files_seen,
        "versions_found": status.versions_found,
        "drift_candidates": status.drift_candidates,
        "path": status.path.as_deref(),
        "error": status.error.as_deref(),
    })
    .to_string();
    engram_reader::update_reader_state(
        conn,
        scope,
        &engram_reader::ReaderCursor {
            key: CHANGELOG_STATE_KEY,
            // The hash IS the cursor-shaped value here: the content the last
            // parse saw.
            last_cursor: status.content_hash.as_deref(),
            // Deliberately empty: `/status` reads `MAX(last_run_at)` over this
            // table as "the last Engram pull", and parsing a changelog is not
            // an Engram read, so it must not advance that field.
            last_run_at: None,
            notes: Some(&notes),
        },
    )?;
    Ok(())
}

/// The last [`ChangelogStatus`] recorded for `scope`; `None` when the stage has
/// never found a release-notes file there.
pub fn read_changelog_status(
    conn: &Connection,
    scope: &ScopeId,
) -> rusqlite::Result<Option<ChangelogStatus>> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT last_cursor, notes FROM mq_reader_state
             WHERE scope_id = ?1 AND \"key\" = ?2",
            params![scope.to_string(), CHANGELOG_STATE_KEY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((content_hash, notes)) = row else {
        return Ok(None);
    };
    let fields: Value = notes
        .as_deref()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    let count = |name: &str| fields.get(name).and_then(Value::as_i64).unwrap_or(0);
    let text = |name: &str| {
        fields
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    Ok(Some(ChangelogStatus {
        files_seen: count("files_seen"),
        versions_found: count("versions_found"),
        drift_candidates: count("drift_candidates"),
        path: text("path"),
        content_hash,
        error: text("error"),
    }))
}

fn job_json(job: &SyncJob) -> Value {
    json!({
        "id": job.id,
        "kind": job.job_kind,
        "status": job.status,
        "attempts": job.attempts,
        "started_at": job.started_at,
        "completed_at": job.completed_at,
        "last_error": job.last_error,
    })
}

/// Execute the oldest queued job of `scope`. The HTTP response is always 200
/// once a job was dequeued: a provider failure is the job's `failed` outcome,
/// not a daemon error.
pub fn run_next_job(
    state: &DaemonState,
    scope: &ScopeId,
    body: &Value,
) -> Result<Value, ApiError> {
    let started = Instant::now();
    let base_url = body.get("base_url").and_then(Value::as_str).map(str::to_owned);
    let tokens = body.get("tokens").and_then(Value::as_u64);
    let job = state.store.write(|tx| registry::dequeue_next_job(tx, scope))?;
    let Some(job) = job else {
        return Ok(json!({"executed": 0, "job": null}));
    };

    let payload: Value = serde_json::from_str(&job.payload_json).unwrap_or_else(|_| json!({}));
    let library = payload
        .get("library")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if library.is_empty() {
        let failed = state.store.write(|tx| {
            registry::complete_job(
                tx,
                job.id,
                JobCompletion::Failed("job payload has no library"),
            )
        })?;
        record_job_metrics(state, started, true);
        return Ok(json!({
            "executed": 1,
            "job": job_json(&failed),
            "error": "job payload has no library",
        }));
    }
    let topic = body
        .get("topic")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| library.clone());
    let requested_version = body
        .get("requested_version")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| payload.get("to_version").and_then(Value::as_str).map(str::to_owned));

    let client = match &base_url {
        Some(base_url) => Context7Client::with_base_url(base_url),
        None => Context7Client::new(),
    };
    // Network work happens here, outside every transaction (D27-PA3): the
    // resolve call, then the docs fetch for the id it returned.
    let call_started = Instant::now();
    let (resolved_id, rule) = match resolve_library(&client, &library) {
        Resolution::Resolved { library_id, rule } => (library_id, rule),
        Resolution::Unresolved(message) => {
            // Measured like the fetch: a refused resolve still cost its latency.
            state.record_metric("context7.call_ms", call_started.elapsed().as_millis() as f64);
            return fail_job(state, &job, &payload, None, &message, started);
        }
    };
    let fetched = client.get_library_docs(&resolved_id, &topic, requested_version.clone(), tokens);
    // Measured on both outcomes: a failed call still cost its latency.
    state.record_metric("context7.call_ms", call_started.elapsed().as_millis() as f64);
    match fetched {
        Ok(document) => {
            let encoded = serde_json::to_vec(&document)
                .map_err(|error| ApiError::Internal(format!("cannot encode the document: {error}")))?;
            let content_hash = context7::digest::fnv1a64_hex(&encoded);
            let served_version = document.served_version.clone();
            let chunks = document.chunks.len();
            let banner = document.served_version_banner();
            let (source_id, completed) = state
                .store
                .write(|tx| {
                    let scope_row =
                        engine::store::scope_bindings::ensure_scope(tx, scope)?;
                    let existing: Option<i64> = match tx
                        .query_row(
                            "SELECT id FROM mq_sources
                             WHERE scope_id = ?1 AND source_type = 'context7' AND uri = ?2
                               AND COALESCE(content_hash,'') = ?3
                             ORDER BY id LIMIT 1",
                            params![scope_row, &library, &content_hash],
                            |row| row.get(0),
                        )
                        .optional()?
                    {
                        // Same content already stored: refresh the bookkeeping.
                        Some(source_id) => Some(source_id),
                        None => tx
                            .query_row(
                                "SELECT id FROM mq_sources
                                 WHERE scope_id = ?1 AND source_type = 'context7' AND uri = ?2
                                 ORDER BY id LIMIT 1",
                                params![scope_row, &library],
                                |row| row.get(0),
                            )
                            .optional()?,
                    };
                    let source_id = match existing {
                        Some(source_id) => {
                            tx.execute(
                                "UPDATE mq_sources
                                 SET content_hash = ?2, version = ?3,
                                     last_seen_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                                 WHERE id = ?1",
                                params![source_id, &content_hash, &served_version],
                            )?;
                            source_id
                        }
                        None => {
                            tx.execute(
                                "INSERT INTO mq_sources
                                     (scope_id, source_type, uri, content_hash, version)
                                 VALUES (?1, 'context7', ?2, ?3, ?4)",
                                params![scope_row, &library, &content_hash, &served_version],
                            )?;
                            tx.last_insert_rowid()
                        }
                    };
                    let known: bool = tx.query_row(
                        "SELECT EXISTS(
                             SELECT 1 FROM mq_source_versions
                             WHERE source_id = ?1 AND COALESCE(content_hash,'') = ?2
                         )",
                        params![source_id, &content_hash],
                        |row| row.get(0),
                    )?;
                    if !known {
                        tx.execute(
                            "INSERT INTO mq_source_versions (source_id, content_hash, version_label)
                             VALUES (?1, ?2, ?3)",
                            params![source_id, &content_hash, &served_version],
                        )?;
                    }
                    record_resolved_library_id(tx, job.id, &payload, &resolved_id)?;
                    let completed =
                        registry::complete_job(tx, job.id, JobCompletion::Succeeded)?;
                    Ok((source_id, completed))
                })?;
            record_job_metrics(state, started, false);
            Ok(json!({
                "executed": 1,
                "job": job_json(&completed),
                "result": {
                    "source_id": source_id,
                    "library": library,
                    "resolved_library_id": resolved_id,
                    "topic": topic,
                    "requested_version": requested_version,
                    "served_version": served_version,
                    "chunks": chunks,
                    "content_hash": content_hash,
                    "banner": banner,
                },
            }))
        }
        Err(error) => fail_job(
            state,
            &job,
            &payload,
            Some(&resolved_id),
            &format!(
                "context7 docs fetch failed for `{library}` resolved to `{resolved_id}` \
                 (via {rule}): {error}"
            ),
            started,
        ),
    }
}

/// One job's runtime plus its failure flag (best-effort telemetry).
fn record_job_metrics(state: &DaemonState, started: Instant, failed: bool) {
    state.record_metric("job.run_ms", started.elapsed().as_millis() as f64);
    if failed {
        state.record_metric("job.failed", 1.0);
    }
}

/// Close a dequeued job as `failed` with one legible message, recording the
/// resolved library id when the job got that far. The HTTP answer stays 200: a
/// provider failure is the job's outcome, not a daemon error.
fn fail_job(
    state: &DaemonState,
    job: &SyncJob,
    payload: &Value,
    resolved_library_id: Option<&str>,
    message: &str,
    started: Instant,
) -> Result<Value, ApiError> {
    let failed = state.store.write(|tx| {
        if let Some(library_id) = resolved_library_id {
            record_resolved_library_id(tx, job.id, payload, library_id)?;
        }
        registry::complete_job(tx, job.id, JobCompletion::Failed(message))
    })?;
    state.record_metric("context7.error", 1.0);
    record_job_metrics(state, started, true);
    Ok(json!({
        "executed": 1,
        "job": job_json(&failed),
        "error": message,
    }))
}

/// One job's library resolution: the context7 id to fetch (plus the rule that
/// chose it), or the legible reason no fetch may happen.
enum Resolution {
    Resolved { library_id: String, rule: &'static str },
    Unresolved(String),
}

/// Resolve the manifest library name through context7's search endpoint and
/// apply [`pick_resolved_library`], then refuse any id the docs endpoint cannot
/// take ([`is_documented_library_id`]). Every refusal names the library, what
/// was tried and what the provider requires — a legible failure, never a silent
/// fallback to the raw manifest name the live API rejects with
/// `400 invalid_format`.
fn resolve_library(client: &Context7Client, library: &str) -> Resolution {
    let candidates = match client.resolve_library_id(library) {
        Ok(candidates) => candidates,
        Err(error) => {
            return Resolution::Unresolved(format!(
                "context7 could not resolve `{library}` to a library id: the search query \
                 `{library}` failed ({error}), so nothing was fetched"
            ));
        }
    };
    let Some((picked, rule)) = pick_resolved_library(library, &candidates) else {
        return Resolution::Unresolved(format!(
            "context7 could not resolve `{library}` to a library id: the search query \
             `{library}` returned 0 results, so nothing was fetched"
        ));
    };
    let library_id = picked.library_id.trim().to_owned();
    if !is_documented_library_id(&library_id) {
        return Resolution::Unresolved(format!(
            "context7 resolved `{library}` to `{library_id}` (via {rule}), which is not a \
             usable library id: the docs endpoint requires `username/library[/version]`, \
             so nothing was fetched"
        ));
    }
    Resolution::Resolved { library_id, rule }
}

/// The deterministic resolution rule — the job has no human in the loop, so the
/// choice is stated once, here:
///
/// 1. An EXACT title match wins: context7's display title is the library the
///    manifest names (`left-pad`), compared case-insensitively with surrounding
///    whitespace trimmed. The FIRST such result wins a tie.
/// 2. Otherwise the FIRST result is taken: search ranks by the query's relevance
///    (README lines 108-114), so the provider's order IS the deterministic
///    answer to an inexact name.
///
/// Reason: the manifest names a PACKAGE, the provider lists REPOSITORIES; the
/// title is the package-ish name a manifest can spell exactly, while provider
/// order already carries the relevance ranking we would otherwise re-invent.
fn pick_resolved_library<'a>(
    library: &str,
    candidates: &'a [context7::ResolvedLibrary],
) -> Option<(&'a context7::ResolvedLibrary, &'static str)> {
    let query = library.trim();
    if let Some(exact) = candidates.iter().find(|candidate| {
        candidate
            .title
            .as_deref()
            .is_some_and(|title| title.trim().eq_ignore_ascii_case(query))
    }) {
        return Some((exact, "exact title match"));
    }
    candidates.first().map(|first| (first, "provider order"))
}

/// Is `library_id` the `username/library[/version]` resource context7's docs
/// endpoint accepts? Any other form is answered with
/// `400 {"error":"invalid_format","message":"Invalid library format.
/// Expected: username/library[/version]"}` (live), which is the defect this
/// flow exists to stop — so such an id is never requested.
fn is_documented_library_id(library_id: &str) -> bool {
    let trimmed = library_id.trim().trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    matches!(parts.len(), 2 | 3) && parts.iter().all(|part| !part.is_empty())
}

/// Persist the resolved context7 id into the job payload — durable
/// observability, so a job that resolved before fetching is distinguishable
/// from the one that never got a library id (today's failure). One UPDATE inside
/// the transaction that closes the job; every other payload key is preserved.
fn record_resolved_library_id(
    conn: &Connection,
    job_id: i64,
    payload: &Value,
    library_id: &str,
) -> rusqlite::Result<()> {
    let mut merged = payload.clone();
    if let Value::Object(fields) = &mut merged {
        fields.insert("resolved_library_id".to_owned(), json!(library_id));
    }
    conn.execute(
        "UPDATE mq_sync_jobs SET payload_json = ?2 WHERE id = ?1",
        params![job_id, merged.to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use context7::ResolvedLibrary;

    /// One resolve candidate with just the identity + title the rule reads.
    fn candidate(library_id: &str, title: Option<&str>) -> ResolvedLibrary {
        ResolvedLibrary {
            library_id: library_id.to_owned(),
            title: title.map(str::to_owned),
            description: None,
            trust_score: None,
            code_snippets: None,
            versions: Vec::new(),
        }
    }

    /// The documented rule, branch by branch: an exact title match beats
    /// provider order (case-insensitively, whitespace trimmed, first one wins a
    /// tie), and with no exact title the provider's first result is the answer.
    #[test]
    fn pick_resolved_library_applies_the_documented_rule() {
        let fork_first = [
            candidate("/someone/left-pad-ng", Some("left-pad-ng")),
            candidate("/left-pad/left-pad", Some("left-pad")),
        ];
        let (picked, rule) = pick_resolved_library("left-pad", &fork_first).expect("a pick");
        assert_eq!(picked.library_id, "/left-pad/left-pad");
        assert_eq!(rule, "exact title match");

        let padded = [
            candidate("/a/x", Some("  LEFT-PAD ")),
            candidate("/left-pad/left-pad", Some("left-pad")),
        ];
        let (picked, _) = pick_resolved_library(" left-pad ", &padded).expect("a pick");
        assert_eq!(
            picked.library_id, "/a/x",
            "case-insensitive and trimmed; the first match wins the tie"
        );

        let inexact = [
            candidate("/a/first", Some("something else")),
            candidate("/b/second", Some("left-pad")),
        ];
        let (picked, rule) = pick_resolved_library("left-pad-for-js", &inexact).expect("a pick");
        assert_eq!(picked.library_id, "/a/first", "no exact title → provider order");
        assert_eq!(rule, "provider order");

        assert!(
            pick_resolved_library("left-pad", &[]).is_none(),
            "no candidate is not a pick"
        );
        // A result without a title cannot be an exact title match.
        let untitled = [candidate("/a/x", None), candidate("/b/y", None)];
        let (picked, _) = pick_resolved_library("x", &untitled).expect("a pick");
        assert_eq!(picked.library_id, "/a/x");
    }

    /// The live `400 invalid_format` guard: only `username/library[/version]`
    /// passes (a leading `/` allowed, empty segments not).
    #[test]
    fn is_documented_library_id_accepts_only_the_resource_form() {
        for accepted in [
            "/left-pad/left-pad",
            "left-pad/left-pad",
            "/vercel/next.js/v15",
            " /a/b ",
        ] {
            assert!(is_documented_library_id(accepted), "{accepted}");
        }
        for rejected in ["left-pad", "serde", "/left-pad", "", "/", "a//b", "/a/b/c/d"] {
            assert!(!is_documented_library_id(rejected), "{rejected}");
        }
    }
}
