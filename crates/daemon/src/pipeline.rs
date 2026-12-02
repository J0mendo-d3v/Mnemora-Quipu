//! Post-commit pipelines (task T12; D13/D17/D25/D26/D27-PA3).
//!
//! ## `/sync` — one sequential, filesystem-first pipeline
//!
//! 1. [`codegraph::scan_changed_files`] hashes the indexable files (D13).
//! 2. The batch is parsed and persisted in one
//!    `BEGIN IMMEDIATE` transaction (rename-tolerant symbols, deferred refs).
//!    The engine's `persist_batch` fuses parse and persist, so the daemon
//!    mirrors that step here to time the two phases separately — and, because
//!    it owns that step, it reads the stored `mq_files` row *before* parsing: a
//!    file whose content hash, drift verdict and error count say its rows are
//!    still exact is neither parsed nor rewritten. A file that failed to parse
//!    (`errors > 0`) is retried even when its bytes are unchanged.
//! 3. [`codegraph::file_drift`] reconciles the stored rows against the
//!    filesystem (freshness, never deletion).
//! 4. Every manifest the registry parses is synced through
//!    [`registry::sync_manifest`] — adoption history plus the in-transaction
//!    `version_drift` propagation and the post-commit `evidence_fetch` enqueue.
//! 5. [`gitmeta::attribute`] runs one `git log` pass over the changed files and
//!    the manifests; manifest adoptions are enriched through
//!    [`registry::backfill_adopted_from_commit`]. Outside a repository the pass
//!    degrades to a reported note (never a failed sync).
//! 6. [`engram_reader::sweep_orphans`] refreshes the evidence chain; an offline
//!    reader is fail-open (reported note, nothing marked).
//!
//! Every `/sync` answer carries `timings`, one wall-clock measurement per
//! sequential phase (`scan_ms`, `parse_ms`, `persist_ms`, `drift_ms`,
//! `manifests_ms`, `git_ms`, `engram_sweep_ms`, `jobs_ms`) plus `total_ms`.
//! `parse_ms` measures the files this run actually parsed — a warm sync that
//! skips every unchanged file reports `0`, which is what makes the saving
//! visible. The file counts say the same in numbers: `files_scanned` is the
//! scan's batch, `files_parsed` the files handed to the parser,
//! `files_persisted` the files whose symbol rows were written and
//! `files_skipped` the files the persist step had nothing to write for (the
//! pre-parse skip below is the common case; a retried file whose rows the
//! engine still finds exact counts here too).
//! The same values are appended as `sync.phase.<name>.duration_ms` metrics;
//! `sync.duration_ms` stays the whole-pipeline total so history is comparable.
//! `jobs_ms` is zero on `/sync`: this request only enqueues `evidence_fetch`
//! rows (D27-PA3), while `/jobs/run` executes them.
//!
//! Network work is never inside a transaction: `/sync` only enqueues
//! `evidence_fetch` rows, and [`run_next_job`] executes a dequeued one after
//! its queue transaction committed (D27-PA3).
//!
//! ## `/jobs/run` — `evidence_fetch` against context7
//!
//! Takes the oldest queued job, fetches the topic through the context7 public
//! client (outside any transaction), then stores the classified source entry in
//! `mq_sources` + `mq_source_versions` and closes the job. **No fact is
//! created or mutated** (D24-H3: the reader feeds evidence, humans/agents
//! capture knowledge). The honest v1 scope is the full-topic document record;
//! per-chunk `mq_fact_evidence` binding for facts that already cite the library
//! is the T11-suffix follow-up.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use context7::Context7Client;
use engine::codegraph;
use engine::engram_reader;
use engine::gitmeta;
use engine::registry::{self, JobCompletion, SyncJob, parse_manifest};
use engine::scope::ScopeId;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::api::{ApiError, DaemonState};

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

/// One `/sync` phase's wall time. The phases run sequentially, so each span is
/// exclusive; `persist` includes the transaction envelope around the writes.
#[derive(Debug, Default, Clone, Copy)]
struct PhaseTimings {
    scan: Duration,
    parse: Duration,
    persist: Duration,
    drift: Duration,
    manifests: Duration,
    git: Duration,
    engram_sweep: Duration,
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
            "manifests_ms": Self::millis(self.manifests) as u64,
            "git_ms": Self::millis(self.git) as u64,
            "engram_sweep_ms": Self::millis(self.engram_sweep) as u64,
            "jobs_ms": Self::millis(self.jobs) as u64,
            "total_ms": Self::millis(total) as u64,
        })
    }
}

/// Parse + persist one scan batch inside the caller's transaction, returning
/// the parse span separately from the whole (persist) span plus the number of
/// files that were actually parsed.
///
/// Mirrors [`codegraph::persist_batch`] step for step — same cap, same Lang
/// filter, same summary accumulation — because that engine helper fuses
/// parsing and persistence; `/sync` must report both phases without changing
/// engine behavior. The one deliberate difference is order: this mirror reads
/// the stored `mq_files` row first and skips the parse when it proves the
/// rows are exact, so a warm sync never pays the parse of [`codegraph::persist`]'
/// post-parse churn check.
fn persist_scanned(
    tx: &rusqlite::Transaction<'_>,
    root: &Path,
    scope: &ScopeId,
    files: &[codegraph::ChangedFile],
) -> Result<(codegraph::SyncSummary, Duration, usize), codegraph::CodeGraphError> {
    if files.len() > codegraph::MAX_FILES_PER_SYNC {
        return Err(codegraph::CodeGraphError::TooManyFiles {
            count: files.len(),
            cap: codegraph::MAX_FILES_PER_SYNC,
        });
    }
    let mut summary = codegraph::SyncSummary {
        files_persisted: 0,
        files_skipped: 0,
        symbols: 0,
        unresolved: 0,
    };
    let mut parse_time = Duration::ZERO;
    let mut files_parsed = 0usize;
    let canonical = scope.to_string();
    for file in files {
        let Some(lang) = codegraph::Lang::from_path(Path::new(&file.path)) else {
            continue;
        };
        // Warm-sync fast path, checked *before* the parser runs: the scan just
        // hashed the bytes, so the stored row can prove the symbol rows are
        // still exact — same content hash, a `current` drift verdict, and no
        // recorded parse errors. A file that failed last time (`errors > 0`) is
        // retried instead: a stale failure is not a verdict about the current
        // parser, and skipping it would hide a file the graph is missing.
        let stored: Option<(String, String, i64)> = tx
            .query_row(
                "SELECT content_hash, drift, errors FROM mq_files
                 WHERE scope_id = ?1 AND path = ?2",
                params![canonical, &file.path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((stored_hash, drift, errors)) = stored
            && stored_hash == file.content_hash
            && drift == "current"
            && errors == 0
        {
            summary.files_skipped += 1;
            continue;
        }
        let parse_started = Instant::now();
        let parsed = codegraph::parse_file(&root.join(&file.path), &file.path, lang)?;
        parse_time += parse_started.elapsed();
        files_parsed += 1;
        let outcome = codegraph::persist(tx, scope, file, &parsed)?;
        if outcome.skipped {
            summary.files_skipped += 1;
        } else {
            summary.files_persisted += 1;
        }
        summary.symbols += outcome.symbols_written + outcome.reused;
        summary.unresolved += outcome.unresolved_written;
    }
    Ok((summary, parse_time, files_parsed))
}

/// `mode` is accepted for the T9 contract ("incremental" | "full"); both run
/// the same filesystem-first reconcile, and the per-file skip is driven by the
/// stored content hash (D13), never by the mode string.
pub fn run_sync(
    state: &DaemonState,
    scope: &ScopeId,
    root: &Path,
    mode: &str,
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

    // 1. Filesystem-first scan (D13: never `git status`).
    let scan_started = Instant::now();
    let scan = codegraph::scan_changed_files(root, &[])?;
    timings.scan = scan_started.elapsed();
    let files = scan.files;
    if scan.unreadable > 0 {
        notes.push(format!(
            "{} filesystem entries were unreadable and skipped",
            scan.unreadable
        ));
    }

    // 2. Parse + persist in one code-graph transaction. The parse span is the
    // file parsing itself; persist is the rest of the transaction envelope.
    let codegraph_started = Instant::now();
    let (summary, parse_time, files_parsed) = state
        .store
        .write_codegraph(|tx| persist_scanned(tx, root, scope, &files))?;
    let codegraph_time = codegraph_started.elapsed();
    timings.parse = parse_time;
    timings.persist = codegraph_time.saturating_sub(parse_time);

    // 3. Reconcile drift.
    let drift_started = Instant::now();
    let drift = state
        .store
        .write_codegraph(|tx| codegraph::file_drift(tx, scope, root))?;
    timings.drift = drift_started.elapsed();

    // 4. Manifests: adoption history + version_drift + job enqueue (one tx each).
    let manifests_started = Instant::now();
    let manifests = discover_manifests(root);
    let mut manifest_reports = Vec::new();
    let mut adoptions = 0usize;
    let mut adoptions_created = 0usize;
    let mut jobs_enqueued = 0usize;
    let mut changed_paths: Vec<PathBuf> = files
        .iter()
        .map(|file| PathBuf::from(&file.path))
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
    state.record_metric("sync.phase.jobs.duration_ms", PhaseTimings::millis(timings.jobs));
    state.record_metric("sync.files", summary.files_persisted as f64);
    state.record_metric("sync.symbols", summary.symbols as f64);
    state.record_metric("sync.adoptions", adoptions as f64);
    state.record_metric("sync.jobs_enqueued", jobs_enqueued as f64);
    state.record_metric("engram.call_ms", engram_call_ms);
    if engram_failed {
        state.record_metric("engram.error", 1.0);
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
        "notes": notes,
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
    // Network work happens here, outside every transaction (D27-PA3).
    let call_started = Instant::now();
    let fetched = client.get_library_docs(&library, &topic, requested_version.clone(), tokens);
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
                    "topic": topic,
                    "requested_version": requested_version,
                    "served_version": served_version,
                    "chunks": chunks,
                    "content_hash": content_hash,
                    "banner": banner,
                },
            }))
        }
        Err(error) => {
            let message = error.to_string();
            let failed = state.store.write(|tx| {
                registry::complete_job(tx, job.id, JobCompletion::Failed(&message))
            })?;
            state.record_metric("context7.error", 1.0);
            record_job_metrics(state, started, true);
            Ok(json!({
                "executed": 1,
                "job": job_json(&failed),
                "error": message,
            }))
        }
    }
}

/// One job's runtime plus its failure flag (best-effort telemetry).
fn record_job_metrics(state: &DaemonState, started: Instant, failed: bool) {
    state.record_metric("job.run_ms", started.elapsed().as_millis() as f64);
    if failed {
        state.record_metric("job.failed", 1.0);
    }
}
