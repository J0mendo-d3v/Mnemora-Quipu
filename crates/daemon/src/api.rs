//! HTTP endpoint handlers over the frozen T9 endpoint map (task T12; PA10).
//!
//! The daemon **posts** engine behavior, it never duplicates it: capture goes
//! through [`engine::knowledge::capture_fact`], retrieval through
//! [`engine::query::search`], tracing through [`engine::trace::trace_fact`],
//! review decisions through [`engine::store::freshness::decide_candidate`],
//! sync/jobs through [`crate::pipeline`]. The only daemon-owned SQL is the
//! read-only `/summary`/`/status` aggregation (the engine exposes no aggregate
//! query) and the lifecycle transition path, which has no public engine API
//! yet (see [`lifecycle`]).
//!
//! Wire shapes follow the T9 client (`tools/typescript/src/daemon.js` +
//! `types.d.ts`) and the T12 handoff:
//!
//! - every envelope is a JSON object; errors are `{"error": "..."}` with
//!   `400` (bad request), `404` (unknown path/id), `405` (wrong method),
//!   `409` (operation-id conflict) or `500` (internal);
//! - `/summary` carries the aggregate totals the handoff names
//!   (`facts_total`, `facts_unvalidated`, `symbols_total`, `by_lang`,
//!   `stale_count`, `pending_review`, `last_sync{ts,files,delta}`) **and** the
//!   T9 widget aliases (`facts`, `nodes`, `edges`, `sources`,
//!   `pending_reviews`, `last_sync{at,age_seconds}`), because the frozen T9
//!   widget reads the aliases while the T12 contract names the aggregates;
//!   it also serves the `release_notes` counter (`files_seen`,
//!   `versions_found`, `drift_candidates`) of the release-notes stage the sync
//!   pipeline runs over root-level `CHANGELOG*.md` / `RELEASES` files (S4,
//!   round `release-notes-ingestion`);
//! - `/summary?compass=full` additionally serves the **compass** artifact under
//!   the sibling `compass` key (round `v1.3-dogfood`, [S2,S3,S4]): the
//!   standing question materialized as a deterministic totals-only projection
//!   over a delta watermark ([`engine::compass`]), refreshed by the read itself
//!   with `mode`, the named `reason` when it degraded to a full refresh, and
//!   the exact `bytes`/`hash` of the document it carries. The key is additive:
//!   the five-key totals block above stays byte-identical in shape, and
//!   `compass=full` is the only request parameter that forces a full refresh
//!   (the default arm is the delta);
//! - search rows carry both the engine shape (`kind`, `id`, `label`, `score`)
//!   and the handoff aliases (`kind_label`, `title`, `preview`, `truncated`);
//! - scope: the daemon never guesses a caller's scope over HTTP (it cannot see
//!   the caller's cwd). A request may **name** one through the existing `scope`
//!   query/body parameter, in the canonical `<project>@<8hex>` form; a
//!   well-formed name is served (an unwritten scope answers empty on reads and
//!   gets its scope row on the first write), an omitted name is the daemon's own
//!   canonical scope (v1-compatible), and only a malformed id is a `400` — fail
//!   closed, D10/D15 (F1/F2/F4).
//!
//!   A caller that cannot see the daemon's cwd (the service daemon's unnamed
//!   scope is its systemd working directory) asks `GET /scope?root=<path>` for
//!   the name to send; that probe is read-only and creates no scope row
//!   (unit G5, F1).
//!
//!   `GET /decisions?scope=<id>&max_bytes=<n>` is the opposite case on purpose:
//!   it serves one scope's decision briefing (validated, fresh facts in
//!   salience order) and refuses an unnamed request, because a briefing about
//!   the wrong project is worse than none (unit G6, F1).
//!
//!   `GET /entity/<id>/partners?scope=<id>&max_rows=<n>&max_bytes=<n>` serves one
//!   entity's co-occurrence partners (round `cooccurrence-seq4`, T2 [S1,S3]):
//!   count descending, ties by partner id, capped and byte-budgeted like every
//!   reading surface, and a `404` naming both the entity and the scope when the
//!   id is not an entity of that scope. The table behind it is an exploration
//!   structure — it never feeds fusion or ranking (S5), and `/summary` is
//!   untouched by it.
//!
//!   `GET /indexes?max_bytes=<n>` serves the DECLARED index registry (round
//!   v1.6.0, T1 [S2,S5]): one row per index saying what key it orders by, what
//!   query it serves, its freshness contract and that it never feeds ranking.
//!   The registry is schema data, not a per-scope lookup, so the endpoint has no
//!   404 arm: it always answers, and `/summary` grows the additive `indexes`
//!   count beside it. `GET /ku/<fact_id>?scope=<id>&max_bytes=<n>` serves the
//!   Knowledge Unit (round v1.6.0, T2 [S3,S4,S5]): ONE budgeted payload carrying
//!   the fact, its evidence, its version history, the code symbols bridged to it
//!   and the trace verdict — the multi-index entry point, with the same legible
//!   404 an unknown fact has on `/trace`.
//!
//!   `GET /source/<id>/facts?scope=<id>&max_rows=&max_bytes=` and
//!   `GET /file/facts?path=<repo-relative>&scope=<id>&max_rows=&max_bytes=` are
//!   the REVERSE index (round v1.8.0, T2 [S5]): which facts cite a source, and
//!   which facts a path reaches through its evidence locators and its
//!   bridge-linked symbols. Both are read-only, budgeted, and accrue under their
//!   own usage kinds; the source arm has a legible 404, the path arm answers an
//!   empty page because a path is not an identity of the store.
//!
//!   `POST /review` accepts one new candidate kind, `ontology_term` (round
//!   v1.8.0, T3 [S6]): accepting it DECLARES the predicate/node-type term, or —
//!   with `synonym_of` — records it as a declared synonym of the term it names.
//!   `POST /capture` reports the proposals it queued under the additive
//!   `ontology_review_ids` key, per item and at the top level.
//!
//! Observability surfaces (T12 hardening):
//!
//! - `GET /metrics?since=<rfc3339>` reports persisted behaviour aggregates
//!   (D28: aggregates only, never raw rows), defaulting to the last 24 h and
//!   capped at 40 operations;
//! - `GET /doctor` runs the self-diagnosis checks and is the exact payload
//!   `mnemora doctor` prints;
//! - instrumentation: every routed request appends
//!   `request.<endpoint>.duration_ms` (endpoint normalised, ids removed) and an
//!   error response appends `error.<endpoint> = 1`; `/sync`, `/search` and
//!   `/jobs/run` add their own series. Every append is best-effort — a metrics
//!   failure never changes the answer the caller already earned.
//! - usage accounting (C1/S1): every served reading endpoint also accrues
//!   `calls` / `bytes_served` for its scope through
//!   [`engine::store::Store::record_usage`] — the same single writer channel —
//!   with the bytes measured on the returned payload by the D28-P5 rule
//!   ([`payload_bytes`]). `/summary` and `/status` report the totals of the
//!   scope they resolved, and an accounting failure never fails a read.
//!
//! Concurrency: all handlers share one [`engine::Store`], whose single
//! `BEGIN IMMEDIATE` writer connection serializes every write (D18
//! single-writer). `/search` in particular runs inside `Store::write` because
//! the ACT-R access bookkeeping is a write.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use engine::compass::{self, CompassConfig, CompassRefresh, DegradeReason, ReleaseNotesCounts};
use engine::engram_reader::ReaderConfig;
// The frozen bridge vocabulary (D4; the sole author is `quipu_link`) lives in
// the engine because the hook reads the same set this handler authorizes: one
// copy, so the reader can never accept a relation the writer refuses.
use engine::hook::BRIDGE_RELATIONS;
use engine::knowledge::{
    self, BatchReference, ConflictClass, CuratedFact, EvidenceRef, FactObject, MemoryReview,
    NewNode, SupersedeRef,
};
use engine::ku::{self, UnitObject};
use engine::query::{self, Budget};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::cooccurrence;
use engine::store::freshness::Decision;
use engine::store::indexes;
use engine::store::usage::{UsageKind, UsageTotals, usage_by_kind, usage_totals};
use engine::trace;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::Logger;
use crate::Level;
use crate::http::{Request, Response};
use crate::pipeline;
use crate::telemetry;

/// Shared daemon state: one engine store (single writer, D18) and the
/// canonical scope this process serves.
pub struct DaemonState {
    pub store: Arc<Store>,
    pub scope: ScopeId,
    pub started: Instant,
    pub db_path: PathBuf,
    pub port: u16,
    /// Default filesystem root for `/sync` (the daemon's working directory).
    pub root: PathBuf,
    pub engram: ReaderConfig,
    pub logger: Logger,
}

impl DaemonState {
    /// Append one metric observation for the served scope, best-effort.
    ///
    /// Telemetry never becomes a failure mode: an unwritable metric (a busy
    /// writer, a store error, a re-entrant call site) is dropped silently,
    /// exactly like a log line that cannot be written.
    pub(crate) fn record_metric(&self, name: &str, value: f64) {
        let scope = self.scope.to_string();
        let _ = self.store.record_metric(&scope, name, value);
    }

    /// Account one served read for `scope` (C1/S1), best-effort.
    ///
    /// `payload` is the exact value the caller receives — [`Response::ok`]
    /// writes `serde_json::to_vec` of it — so the byte count is measured on the
    /// returned payload by the same rule the D28-P5 budget checks use
    /// ([`payload_bytes`]).
    ///
    /// Fail-open is the whole contract: the append is `let _ = …` on the store's
    /// single writer channel, its outcome is never returned, and the read answer
    /// is already built by the time it runs, so a busy writer, a read-only store
    /// or a refused counter write leaves the counter untouched and the answer
    /// byte-identical.
    pub(crate) fn record_usage(&self, scope: &ScopeId, kind: UsageKind, payload: &Value) {
        let Some(bytes) = payload_bytes(payload) else {
            return;
        };
        let _ = self.store.record_usage(&scope.to_string(), kind, bytes as i64);
    }
}

/// One endpoint failure, rendered as the `{"error": "..."}` envelope.
#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    NotFound(String),
    MethodNotAllowed(String),
    Conflict(String),
    Internal(String),
}

impl ApiError {
    fn status(&self) -> u16 {
        match self {
            ApiError::BadRequest(_) => 400,
            ApiError::NotFound(_) => 404,
            ApiError::MethodNotAllowed(_) => 405,
            ApiError::Conflict(_) => 409,
            ApiError::Internal(_) => 500,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            ApiError::BadRequest(message)
            | ApiError::NotFound(message)
            | ApiError::MethodNotAllowed(message)
            | ApiError::Conflict(message)
            | ApiError::Internal(message) => message,
        }
    }

    pub fn into_response(self) -> Response {
        Response::error(self.status(), self.message())
    }
}

impl From<engine::store::StoreError> for ApiError {
    fn from(error: engine::store::StoreError) -> Self {
        ApiError::Internal(format!("store: {error}"))
    }
}

impl From<engine::codegraph::CodeGraphError> for ApiError {
    fn from(error: engine::codegraph::CodeGraphError) -> Self {
        ApiError::Internal(format!("code graph: {error}"))
    }
}

/// Deterministic knowledge rejections are client errors; the store wrapper is
/// an internal failure. `OperationConflict` is a `409` (idempotency-key reuse).
fn knowledge_error(error: engine::knowledge::KnowledgeError) -> ApiError {
    use engine::knowledge::KnowledgeError;
    let message = error.to_string();
    match error {
        KnowledgeError::Store(_) | KnowledgeError::Sqlite(_) => ApiError::Internal(message),
        KnowledgeError::OperationConflict { .. } => ApiError::Conflict(message),
        KnowledgeError::NodeNotFound(_)
        | KnowledgeError::NodeNotInScope(_)
        | KnowledgeError::AmbiguousNodeName { .. }
        | KnowledgeError::FactNotFound(_)
        | KnowledgeError::FactNotInScope(_)
        | KnowledgeError::EpisodeRefNotInScope(_)
        | KnowledgeError::CodeSymbolNotFound { .. } => ApiError::BadRequest(message),
    }
}

/// Declared-vocabulary rejections (round v1.8.0, S6): a synonym that names no
/// declared term, and a proposal whose payload does not name a term, are `400`s
/// that say why — a reviewer's decision is never silently approximated.
fn ontology_error(error: engine::ontology::OntologyError) -> ApiError {
    use engine::ontology::OntologyError;
    let message = error.to_string();
    match error {
        OntologyError::Sqlite(_) | OntologyError::Store(_) => ApiError::Internal(message),
        OntologyError::NotAnOntologyCandidate(_)
        | OntologyError::MalformedPayload(_)
        | OntologyError::UnknownSynonym(..) => ApiError::BadRequest(message),
    }
}

/// Cold-archive rejections (S2/S4): a fact of another scope is a `404`, and
/// every deterministic refusal (a live fact, a fact still referenced by a hot
/// row, a revert with nothing to revert) is a `400` whose body says why.
fn archive_error(error: engine::store::archive::ArchiveError) -> ApiError {
    use engine::store::archive::ArchiveError;
    let message = error.to_string();
    match error {
        ArchiveError::Sqlite(_) | ArchiveError::Store(_) => ApiError::Internal(message),
        ArchiveError::FactNotFound(_) | ArchiveError::FactNotInScope(_) => {
            ApiError::NotFound(message)
        }
        ArchiveError::FactNotInvalidated { .. }
        | ArchiveError::AlreadyArchived(_)
        | ArchiveError::NotArchived(_)
        | ArchiveError::ReferencedByHotFact { .. }
        | ArchiveError::ReplacementArchived { .. } => ApiError::BadRequest(message),
    }
}

pub fn route(request: &Request, state: &DaemonState) -> Response {
    let started = Instant::now();
    let endpoint = endpoint_key(&request.path);
    let result = match request.path.as_str() {
        "/health" => method(request, "GET").and_then(|()| health(state)),
        "/summary" => method(request, "GET").and_then(|()| summary(request, state)),
        "/capture" => method(request, "POST").and_then(|()| capture(request, state)),
        "/link" => method(request, "POST").and_then(|()| link(request, state)),
        "/search" => method(request, "GET").and_then(|()| search(request, state)),
        "/graph/query" => method(request, "GET").and_then(|()| graph_query(request, state)),
        "/sync" => method(request, "POST").and_then(|()| sync(request, state)),
        "/review" => method(request, "POST").and_then(|()| review(request, state)),
        "/incident" => method(request, "POST").and_then(|()| incident(request, state)),
        "/status" => method(request, "GET").and_then(|()| status(request, state)),
        "/scope" => method(request, "GET").and_then(|()| scope_of_root(request)),
        "/decisions" => method(request, "GET").and_then(|()| decisions(request, state)),
        "/jobs/run" => method(request, "POST").and_then(|()| jobs_run(request, state)),
        "/metrics" => method(request, "GET").and_then(|()| metrics(request, state)),
        "/doctor" => method(request, "GET").and_then(|()| doctor(state)),
        "/indexes" => method(request, "GET").and_then(|()| index_registry(request, state)),
        path if path.starts_with("/trace/") => method(request, "GET")
            .and_then(|()| trace_fact(request, state, path.trim_start_matches("/trace/"))),
        path if path.starts_with("/ku/") => method(request, "GET")
            .and_then(|()| knowledge_unit(request, state, path.trim_start_matches("/ku/"))),
        path if path.starts_with("/source/") => {
            method(request, "GET").and_then(|()| source_facts(request, state, path))
        }
        "/file/facts" => method(request, "GET").and_then(|()| file_facts(request, state)),
        path if path.starts_with("/entity/") => {
            method(request, "GET").and_then(|()| entity_partners(request, state, path))
        }
        other => Err(ApiError::NotFound(format!("unknown endpoint {other}"))),
    };

    // Observability, both best-effort: a metrics append or a log write never
    // changes the answer the caller already earned. `/metrics` therefore
    // reports its own duration only for LATER requests (it is recorded after
    // the payload is built).
    let duration_ms = started.elapsed().as_millis();
    state.record_metric(&format!("request.{endpoint}.duration_ms"), duration_ms as f64);
    let request_id = next_request_id();
    match result {
        Ok(value) => {
            // S4 (round v1.7.0, T3): the answer verdicts this payload declares,
            // measured on the payload the caller receives — the same bytes the
            // D28-P5 budget was checked against. `truncated` is the page's own
            // cut marker and `partial` is the documented floor (the envelope
            // returned whole over the budget it reports); anything else counts
            // nothing. Recorded here, at the one seam every endpoint crosses, so
            // no handler can accrue a verdict it did not actually produce. The
            // bytes are measured only for a page that reports a budget — never a
            // second serialisation of every answer in the daemon.
            let bytes = if value.get("max_bytes").is_some() {
                payload_bytes(&value)
            } else {
                None
            };
            for verdict in telemetry::answer_verdicts(&value, bytes) {
                state.record_metric(&verdict.series_name(endpoint), 1.0);
            }
            state.logger.log_at(
                Level::Info,
                &request_id,
                &format!(
                    "{} {endpoint} status=200 duration_ms={duration_ms}",
                    request.method
                ),
            );
            Response::ok(value)
        }
        Err(error) => {
            let status = error.status();
            state.record_metric(&format!("error.{endpoint}"), 1.0);
            let level = if status >= 500 { Level::Error } else { Level::Warn };
            let message = format!(
                "{} {endpoint} status={status} duration_ms={duration_ms} error={}",
                request.method,
                error.message()
            );
            state.logger.log_at(level, &request_id, &message);
            error.into_response()
        }
    }
}

/// Endpoints that own a metric/log identity. `/trace/{id}` collapses to
/// `/trace` and `/entity/{id}/partners` to `/entity` (see [`endpoint_key`]), and
/// any path outside this map to `unknown`, so caller-supplied paths cannot
/// inflate the metric series (no ids, bounded cardinality).
const ENDPOINT_KEYS: &[&str] = &[
    "/health",
    "/summary",
    "/capture",
    "/link",
    "/search",
    "/graph/query",
    "/sync",
    "/review",
    "/incident",
    "/status",
    "/scope",
    "/decisions",
    "/jobs/run",
    "/metrics",
    "/doctor",
    "/indexes",
    "/source",
    "/file",
];

fn endpoint_key(path: &str) -> &'static str {
    if path.starts_with("/trace/") {
        return "/trace";
    }
    if path.starts_with("/entity/") {
        return "/entity";
    }
    if path.starts_with("/ku/") {
        return "/ku";
    }
    if path.starts_with("/source/") {
        return "/source";
    }
    if path == "/file/facts" {
        return "/file";
    }
    ENDPOINT_KEYS
        .iter()
        .copied()
        .find(|key| *key == path)
        .unwrap_or("unknown")
}

/// Process-wide request counter: the `request_id` column of the structured
/// log line, so the lines of one request can be told apart.
static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_request_id() -> String {
    format!("r{}", REQUEST_SEQ.fetch_add(1, Ordering::Relaxed))
}

fn method(request: &Request, expected: &str) -> Result<(), ApiError> {
    if request.method == expected {
        Ok(())
    } else {
        Err(ApiError::MethodNotAllowed(format!(
            "{} only accepts {expected}",
            request.path
        )))
    }
}

/// Name of the scope a request carries, if any: the existing `scope` query
/// parameter first, then the body field of the same name (F2).
fn named_scope(request: &Request, body: Option<&Value>) -> Option<String> {
    request.query("scope").map(str::to_owned).or_else(|| {
        body.and_then(|body| body.get("scope"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

/// Parse a named scope (F2): only a canonical `<project>@<8 lowercase hex>` id is
/// accepted. Nothing is normalized and nothing is guessed, and the refusal names
/// the value that was sent.
fn parse_scope(raw: &str) -> Result<ScopeId, ApiError> {
    raw.parse::<ScopeId>().map_err(|_| {
        ApiError::BadRequest(format!(
            "scope must be a canonical <project>@<8 lowercase hex> id, got {raw:?}"
        ))
    })
}

/// Resolve the scope one request is served for (F1/F2/F4).
///
/// No scope named means the daemon's own canonical scope, which is what keeps a
/// v1 caller byte-identical. A named scope is served exactly as named: reads
/// answer its data (empty when nothing was captured yet) and writes create its
/// scope row on demand through the engine's `ensure_scope`.
fn scope_for(
    request: &Request,
    body: Option<&Value>,
    state: &DaemonState,
) -> Result<ScopeId, ApiError> {
    match named_scope(request, body) {
        None => Ok(state.scope.clone()),
        Some(raw) => parse_scope(&raw),
    }
}

fn usizefield(request: &Request, names: &[&str], default: usize) -> Result<usize, ApiError> {
    for name in names {
        if let Some(raw) = request.query(name) {
            return raw.parse::<usize>().map_err(|_| {
                ApiError::BadRequest(format!("{name} must be a non-negative integer, got {raw:?}"))
            });
        }
    }
    Ok(default)
}

fn intfield(request: &Request, names: &[&str]) -> Result<Option<i64>, ApiError> {
    for name in names {
        if let Some(raw) = request.query(name) {
            return raw.parse::<i64>().map_err(|_| {
                ApiError::BadRequest(format!("{name} must be an integer, got {raw:?}"))
            }).map(Some);
        }
    }
    Ok(None)
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// Byte length of one returned payload, measured exactly once for the whole
/// daemon: the D28-P5 budget rule (`serde_json::to_vec` of the value) is also
/// what [`Response::json`] writes as the body, so a budget check, a `bytes`
/// field and the `bytes_served` counter all mean the same thing.
/// `None` is "could not serialise": callers that trim fall back to their own
/// sentinel and usage accounting skips the append rather than recording a
/// number it did not measure.
fn payload_bytes(value: &Value) -> Option<usize> {
    serde_json::to_vec(value).ok().map(|encoded| encoded.len())
}

/// The same measurement for a row page: the budget loops trim a `[Value]`
/// page, which serialises as the JSON array the caller receives, so the
/// truncated page and the served payload are measured by one rule.
fn rows_bytes(rows: &[Value]) -> Option<usize> {
    serde_json::to_vec(rows).ok().map(|encoded| encoded.len())
}

/// The `compass` section of `/summary` (round `v1.3-dogfood`, [S2,S3,S4]).
///
/// `mode` and `reason` are the HSI-019 pair: a `full` refresh always names why
/// it was taken, and a `delta` refresh names nothing. `refreshed` says whether
/// THIS read wrote a new artifact, so a caller can tell "the same answer served
/// again" (byte-identical `hash`, stable `materialized_at`) from "the answer
/// moved". `bytes` is the exact length of the document the payload carries, so
/// the artifact pays the D28-P5 budget like every other reading surface.
///
/// A disabled compass (`[compass] enabled = false`) materializes nothing and
/// serves the switch alone: `{"enabled": false}` and no document key, because
/// an artifact nobody refreshed must not read as a current answer.
fn compass_json(refresh: Option<CompassRefresh>) -> Result<Value, ApiError> {
    let Some(refresh) = refresh else {
        return Ok(json!({"enabled": false}));
    };
    let artifact = &refresh.artifact;
    let document: Value = serde_json::from_str(&artifact.document).map_err(|error| {
        ApiError::Internal(format!("the compass document is not the JSON it promised: {error}"))
    })?;
    Ok(json!({
        "enabled": true,
        "mode": refresh.mode.as_str(),
        "reason": refresh.reason.map(DegradeReason::as_str),
        "refreshed": refresh.refreshed,
        "watermark": artifact.watermark,
        "materialized_at": artifact.materialized_at,
        "bytes": artifact.bytes(),
        "hash": artifact.hash(),
        "document": document,
    }))
}

/// The `usage` section of `/summary` and `/status` (C1/S1): the served-read
/// totals of the scope the request resolved, plus the S4 label that says in
/// words what those numbers are, plus the per-kind listing of the same counters
/// (`kinds`, round v1.5.0 T1 (S3)) so a caller reads where the bytes went
/// instead of only how many there were. The kind names are the daemon's endpoint
/// identities (`/search`, `/entity`, …), the same spelling the counters and the
/// 009 metric series use.
///
/// `kinds` is ADDITIVE: every key the section had keeps its name and meaning, so
/// a reader of the totals is unaffected by the listing.
fn usage_json(totals: UsageTotals, by_kind: &[(String, UsageTotals)]) -> Value {
    let mut kinds = serde_json::Map::with_capacity(by_kind.len());
    for (kind, kind_totals) in by_kind {
        kinds.insert(
            kind.clone(),
            json!({
                "calls": kind_totals.calls,
                "bytes_served": kind_totals.bytes_served,
            }),
        );
    }
    json!({
        "calls": totals.calls,
        "bytes_served": totals.bytes_served,
        "label": usage_label(totals),
        "kinds": Value::Object(kinds),
    })
}

/// S4 / `/status` usage label: served reads and the bytes they carried, in the
/// `·`-joined style of the existing chip/summary copy. It deliberately says
/// "served", never "saved": no counter measures a saving, and a counterfactual
/// estimate is a deferred decision (L2).
fn usage_label(totals: UsageTotals) -> String {
    format!(
        "served {} {} · {} {}",
        totals.calls,
        if totals.calls == 1 { "read" } else { "reads" },
        totals.bytes_served,
        if totals.bytes_served == 1 { "byte" } else { "bytes" },
    )
}

/// The value a `400` rejected, described in bounded form: a scalar is echoed,
/// a container is counted instead of dumped, so every refusal can name what it
/// got without repeating an arbitrarily large body.
fn describe_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("{text:?}"),
        Value::Array(items) => format!("an array of {} item(s)", items.len()),
        Value::Object(map) => format!("an object with {} key(s)", map.len()),
    }
}

// ---------------------------------------------------------------------------
// GET /health, /summary, /status
// ---------------------------------------------------------------------------

fn health(state: &DaemonState) -> Result<Value, ApiError> {
    Ok(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "schema_version": state.store.schema_version()?,
    }))
}

fn summary(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    // Aggregation semantics (documented so the widget contract is inspectable):
    // - `facts_unvalidated` = candidate/disputed/at_review lifecycle rows;
    // - `stale_count` = facts whose derived freshness is not `active`;
    // - `by_lang` = indexed files per language (`mq_files.language`);
    // - `last_sync.delta` = files whose drift is not `current` (D13 fileDrift);
    // - `last_sync.age_seconds` is computed by SQLite from `last_sync.ts`.
    //
    // The scope is the request's (F1/F2/F4): a caller outside the service
    // daemon's cwd names its project and reads that project's totals, while an
    // unnamed request still answers the daemon's own scope.
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    let value = state.store.write(|tx| {
        let scope_row = engine::store::scope_bindings::ensure_scope(tx, &scope)?;
        // C1/S1: the usage totals of the same scope, read inside the transaction
        // this handler already opens (one scope, one read). They cover the reads
        // served BEFORE this one: the payload is built first and the counter
        // appended afterwards, so the numbers match the bytes they counted. The
        // per-kind listing is the same counters, so both payloads describe the
        // same accrual (round v1.5.0 S3, including `/entity`).
        let usage = usage_totals(tx, &canonical)?;
        let usage_kinds = usage_by_kind(tx, &canonical)?;

        let facts_total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_facts WHERE scope_id = ?1",
            params![scope_row],
            |row| row.get(0),
        )?;
        let facts_unvalidated: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_facts
             WHERE scope_id = ?1 AND lifecycle_state IN ('candidate','disputed','at_review')",
            params![scope_row],
            |row| row.get(0),
        )?;
        let stale_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_facts
             WHERE scope_id = ?1 AND derived_freshness IN ('needs_review','expired','orphaned')",
            params![scope_row],
            |row| row.get(0),
        )?;
        let nodes: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_nodes WHERE scope_id = ?1",
            params![scope_row],
            |row| row.get(0),
        )?;
        let edges: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_edges WHERE scope_id = ?1",
            params![scope_row],
            |row| row.get(0),
        )?;
        let sources: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_sources WHERE scope_id = ?1",
            params![scope_row],
            |row| row.get(0),
        )?;
        let symbols_total: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_code_symbols WHERE scope_id = ?1",
            params![&canonical],
            |row| row.get(0),
        )?;
        let pending_review: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_review_candidates
             WHERE scope_id = ?1 AND status = 'pending'",
            params![&canonical],
            |row| row.get(0),
        )?;
        // S2 (round v1.6.0, T1): the count of DECLARED indexes. The registry is
        // schema data, not per-scope data, so this is one number the same for
        // every scope; per-index state belongs to `GET /indexes`, never here.
        let declared_indexes: i64 =
            tx.query_row("SELECT COUNT(*) FROM mq_indexes", [], |row| row.get(0))?;

        let mut by_lang = serde_json::Map::new();
        {
            let mut statement = tx.prepare(
                "SELECT language, COUNT(*) FROM mq_files
                 WHERE scope_id = ?1 GROUP BY language ORDER BY language",
            )?;
            let rows = statement
                .query_map(params![&canonical], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (language, count) in rows {
                by_lang.insert(language, json!(count));
            }
        }

        // S13 queue composition: the pending queue counted by kind, so a
        // reviewer reads what waits without opening it. A scope with nothing
        // waiting is `{}` (the map is never absent), never an empty count.
        let mut pending_reviews_by_kind = serde_json::Map::new();
        {
            let mut statement = tx.prepare(
                "SELECT kind, COUNT(*) FROM mq_review_candidates
                 WHERE scope_id = ?1 AND status = 'pending' GROUP BY kind ORDER BY kind",
            )?;
            let rows = statement
                .query_map(params![&canonical], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for (kind, count) in rows {
                pending_reviews_by_kind.insert(kind, json!(count));
            }
        }

        // The incident ledger joins that same queue (round v1.5.x, T1 [S2,S5]):
        // one read of the ledger serves both numbers below, so the queue total
        // and the per-category breakdown can never disagree. `open` and `triaged`
        // rows both wait; a resolved or dismissed one leaves both. ADDITIVE by
        // contract: the typed candidate kinds keep their entries byte for byte.
        let waiting_by_category = engine::incidents::waiting_by_category(tx, &canonical)?;
        let waiting_incidents: i64 = waiting_by_category.iter().map(|(_, count)| *count).sum();
        if waiting_incidents > 0 {
            pending_reviews_by_kind.insert("incident".to_owned(), json!(waiting_incidents));
        }
        // The breakdown is always the full frozen vocabulary, zeros included, so
        // a caller reads a stable shape instead of a map whose keys depend on
        // what happens to wait today.
        let mut incidents_open = serde_json::Map::new();
        for category in engine::incidents::CATEGORIES {
            let waiting = waiting_by_category
                .iter()
                .find(|(name, _)| name == category)
                .map(|(_, count)| *count)
                .unwrap_or(0);
            incidents_open.insert(category.to_owned(), json!(waiting));
        }

        let files: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_files WHERE scope_id = ?1",
            params![&canonical],
            |row| row.get(0),
        )?;
        let delta: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mq_files WHERE scope_id = ?1 AND drift <> 'current'",
            params![&canonical],
            |row| row.get(0),
        )?;
        let last_ts: Option<String> = tx.query_row(
            "SELECT MAX(indexed_at) FROM mq_files WHERE scope_id = ?1",
            params![&canonical],
            |row| row.get(0),
        )?;
        let age_seconds: Option<i64> = match &last_ts {
            Some(stamp) => tx
                .query_row(
                    "SELECT strftime('%s','now') - strftime('%s', ?1)",
                    params![stamp],
                    |row| row.get(0),
                )
                .optional()?,
            None => None,
        };

        // S4: the release-notes stage's own record of its last run (see
        // `pipeline::ChangelogStatus`). A scope where the stage has never found
        // a release-notes file holds no record and reports zeros, never an
        // absent key — the counter is always readable.
        let stage = pipeline::read_changelog_status(tx, &scope)?;
        let release_notes = stage.clone().unwrap_or_default();

        // S2/S3 (round `v1.3-dogfood`): the compass artifact, refreshed by this
        // read. The projection is handed the stage record the counter above
        // already reads (one reader of that row), the caller's clock comes from
        // SQLite like every other stored instant, and `?compass=full` is the
        // documented way to ask for a full refresh instead of the delta arm.
        // A disabled compass materializes nothing and serves no artifact.
        let now: String = tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |row| {
            row.get(0)
        })?;
        let compass = compass::refresh(
            tx,
            &scope,
            &CompassConfig::load(),
            request.query("compass") == Some("full"),
            &now,
            stage.map(|status| ReleaseNotesCounts {
                files_seen: status.files_seen,
                versions_found: status.versions_found,
                drift_candidates: status.drift_candidates,
            }),
        )?;

        let value = json!({
            "scope": canonical,
            "usage": usage_json(usage, &usage_kinds),
            // ADDITIVE (round v1.6.0, T1): how many indexes the registry
            // DECLARES. The frozen totals block below keeps its shape byte for
            // byte — this key is a sibling of it, like `compass`.
            "indexes": declared_indexes,
            "totals": {
                // T12 aggregate names.
                "facts_total": facts_total,
                "facts_unvalidated": facts_unvalidated,
                "symbols_total": symbols_total,
                "by_lang": by_lang,
                "stale_count": stale_count,
                "pending_review": pending_review,
                "pending_reviews_by_kind": pending_reviews_by_kind,
                // v1.5.x T4: how many incidents wait, per category. The two
                // queue scalars above keep meaning the typed candidates; the
                // by-kind map is what composes the whole queue.
                "incidents_open": incidents_open,
                // T9 widget aliases (tools/typescript/src/widget.js).
                "facts": facts_total,
                "nodes": nodes,
                "edges": edges,
                "sources": sources,
                "pending_reviews": pending_review,
            },
            "last_sync": {
                // T12 shape.
                "ts": last_ts.clone(),
                "files": files,
                "delta": delta,
                // T9 widget shape (formatAge reads age_seconds).
                "at": last_ts,
                "age_seconds": age_seconds,
            },
            // S4 (round `release-notes-ingestion`): what the release-notes
            // stage of the last sync saw at the repo root. Files seen and
            // versions found are that run's parse outcome (a re-parse of the
            // same content finds the same versions and stores nothing new),
            // and `drift_candidates` counts the version-drift candidates the
            // coupling raised or reused for them.
            "release_notes": {
                "files_seen": release_notes.files_seen,
                "versions_found": release_notes.versions_found,
                "drift_candidates": release_notes.drift_candidates,
            },
        });
        // The compass is a sibling key of the payload built inside the
        // transaction (its own document is the artifact's), so the totals block
        // above keeps its frozen shape and the artifact is attached after the
        // counts were read — an ADDITIVE surface, never a reshaped one.
        Ok((value, compass))
    })?;
    let (mut payload, compass) = value;
    payload["compass"] = compass_json(compass)?;
    state.record_usage(&scope, UsageKind::Summary, &payload);
    Ok(payload)
}

fn status(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    // Per-request like `/summary`: the payload echoes the scope it counted, so a
    // caller reads back the project it named (and the daemon's own when it
    // named none).
    //
    // S14 (honest label): the echo also says where that scope came from, so the
    // label never implies a provenance the request did not have.
    // `scope_origin` is `"named"` when the request carried a `scope` and
    // `"daemon_default"` when it named none (the daemon's own cwd scope). It is
    // deliberately *not* `scope_kind`: that name is the frozen
    // `mq_scope_bindings` column vocabulary (Engram bindings), and this field
    // answers a different question.
    let scope = scope_for(request, None, state)?;
    let origin = match named_scope(request, None) {
        Some(_) => "named",
        None => "daemon_default",
    };
    let canonical = scope.to_string();
    let schema_version = state.store.schema_version()?;
    let (queued, running, failed, last_run_at) = state.store.with_connection(|conn| {
        let queued: i64 = conn.query_row(
            "SELECT COUNT(*) FROM mq_sync_jobs WHERE scope_id = ?1 AND status = 'queued'",
            params![&canonical],
            |row| row.get(0),
        )?;
        let running: i64 = conn.query_row(
            "SELECT COUNT(*) FROM mq_sync_jobs WHERE scope_id = ?1 AND status = 'running'",
            params![&canonical],
            |row| row.get(0),
        )?;
        let failed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM mq_sync_jobs WHERE scope_id = ?1 AND status = 'failed'",
            params![&canonical],
            |row| row.get(0),
        )?;
        let last_run_at: Option<String> = conn
            .query_row(
                "SELECT MAX(last_run_at) FROM mq_reader_state WHERE scope_id = ?1",
                params![&canonical],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        Ok((queued, running, failed, last_run_at))
    })?;
    // C1/S1: the same scope's served-read totals, so `quipu_status` reports
    // usage beside the health facts it already carries — summed and per kind, so
    // the partnerships reads (`/entity`, round v1.5.0) are named beside the
    // frozen ones instead of being absorbed into a single number.
    let (usage, usage_kinds) = state.store.with_connection(|conn| {
        Ok((
            usage_totals(conn, &canonical)?,
            usage_by_kind(conn, &canonical)?,
        ))
    })?;
    // S4 (round v1.7.0, T3): per-endpoint latency and answer verdicts over the
    // same documented window `/metrics` defaults to. Read after the store
    // accesses above (a metric read takes the connection again) and before the
    // payload is built, so the numbers describe the calls served BEFORE this
    // one — exactly like `usage`, which the current read also does not count.
    let since = state.store.read(|conn| {
        conn.query_row(
            "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now', ?1)",
            params![METRICS_DEFAULT_WINDOW],
            |row| row.get::<_, String>(0),
        )
    })?;
    let endpoints = telemetry::per_endpoint(&state.store, &canonical, &since)?;
    let value = json!({
        "ok": true,
        "daemon": "mnemora",
        "version": env!("CARGO_PKG_VERSION"),
        "db_path": state.db_path.to_string_lossy(),
        "scope": canonical,
        "scope_origin": origin,
        "healthy": true,
        "port": state.port,
        "uptime": state.started.elapsed().as_secs(),
        "migrations_applied": schema_version,
        "jobs": {"queued": queued, "running": running, "failed": failed},
        "engram": {"last_run_at": last_run_at},
        "usage": usage_json(usage, &usage_kinds),
        // ADDITIVE (round v1.7.0, T3 [S4]): what each endpoint COST and what it
        // had to leave out. A sibling key, never a reshaped payload: every key
        // above keeps its name, type and meaning, so an existing reader of
        // `/status` is unaffected. Agent ROLE is deliberately absent — the
        // daemon cannot observe it, and S4 forbids claiming it.
        "telemetry": {
            "window": METRICS_DEFAULT_WINDOW,
            "endpoints": endpoints
                .iter()
                .map(|endpoint| {
                    json!({
                        "endpoint": endpoint.endpoint,
                        "calls": endpoint.calls,
                        "p50_ms": endpoint.p50_ms,
                        "p95_ms": endpoint.p95_ms,
                        "truncated": endpoint.truncated,
                        "partial": endpoint.partial,
                    })
                })
                .collect::<Vec<Value>>(),
        },
    });
    state.record_usage(&scope, UsageKind::Status, &value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// POST /incident — the incident ledger's in-session entrance (T3 [S4])
// ---------------------------------------------------------------------------

/// `POST /incident` — the human's report, filed from inside a session.
///
/// The body is `{text, category?, context?, scope?}`. `text` is required and is
/// what the human said failed, was missing or was confusing; `category` is the
/// frozen vocabulary and is DEFAULTED BY THE ENGINE, which is why this handler
/// forwards `None` instead of repeating a default of its own; and `context` is
/// the one thing the CLI cannot see — the tool that failed and the query that
/// answered nothing — carried as a JSON object whose values are redacted at the
/// same write boundary (S3).
///
/// The answer is the stored row plus the scope it was filed in: the agent reads
/// back the category, the status and the id the human may later `--resolve`. No
/// network, no job, no second write: one `INSERT` inside the store's single
/// writer, and a refusal (an unknown category, an empty text) writes nothing.
fn incident(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    use engine::incidents::{CATEGORIES, IncidentContext, NewIncident};

    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    let text = body.get("text").and_then(Value::as_str).ok_or_else(|| {
        ApiError::BadRequest(
            "incident needs a text (what failed, was missing or was confusing)".to_owned(),
        )
    })?;
    let category = match body.get("category") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.as_str()),
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "category must be one of {}, got {}",
                CATEGORIES.join("|"),
                describe_json(other)
            )));
        }
    };
    // A context that names neither `tool` nor `query` is no context: the engine
    // stores the absence instead of an empty object.
    let context = match body.get("context") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(IncidentContext {
            tool: map.get("tool").and_then(Value::as_str),
            query: map.get("query").and_then(Value::as_str),
        }),
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "context must be an object with tool and/or query, got {}",
                describe_json(other)
            )));
        }
    };

    let filed = state
        .store
        .write_incidents(|tx| {
            engine::incidents::file_incident(
                tx,
                &scope,
                &NewIncident {
                    category,
                    text,
                    context,
                },
            )
        })
        .map_err(incident_error)?;

    Ok(json!({
        "scope": scope.to_string(),
        "incident": incident_json(&filed),
    }))
}

/// The stored incident as a payload: `context_json` is parsed back so a caller
/// reads the object it supplied instead of a JSON string inside JSON (the value
/// is this engine's own output, so the parse cannot surprise it).
fn incident_json(row: &engine::incidents::Incident) -> Value {
    let context = row
        .context_json
        .as_deref()
        .map(|raw| serde_json::from_str::<Value>(raw).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    json!({
        "id": row.id,
        "category": row.category,
        "status": row.status,
        "text": row.text,
        "context_json": context,
        "created_at": row.created_at,
    })
}

/// Ledger rejections: every deterministic refusal is a `400` whose body says
/// why, and only the store itself is a `500`.
fn incident_error(error: engine::incidents::IncidentError) -> ApiError {
    use engine::incidents::IncidentError;
    let message = error.to_string();
    match error {
        IncidentError::Sqlite(_) | IncidentError::Store(_) => ApiError::Internal(message),
        IncidentError::TextEmpty | IncidentError::UnknownCategory(_) => ApiError::BadRequest(message),
        IncidentError::NotFound { .. } => ApiError::NotFound(message),
        IncidentError::AlreadyClosed { .. } => ApiError::Conflict(message),
    }
}

// ---------------------------------------------------------------------------
// GET /scope — the caller's scope name for one filesystem root (unit G5)
// ---------------------------------------------------------------------------

/// `GET /scope?root=<path>` answers the canonical scope of `root` (unit G5, F1).
///
/// This is the probe a caller outside the daemon's own working directory uses to
/// learn the name it must send: the service daemon's unnamed default scope is
/// its systemd cwd, which is not the caller's project. Resolution is the engine's,
/// through the same `ConfigBindings::load()` the `/sync` root path uses, so the
/// probe and the sync can never disagree about a root's scope.
///
/// Read-only by construction: it never calls `scope_for`, never ensures a scope
/// row and never reads the store — asking a question creates nothing. A relative
/// `root` is canonicalized against the daemon's cwd (honest: it answers for the
/// path it names). A root that is not there is a `400` naming the path instead of
/// the auto scope the resolver would otherwise invent, because that invented
/// scope is exactly the junk this endpoint exists to avoid.
fn scope_of_root(request: &Request) -> Result<Value, ApiError> {
    let Some(raw) = request.query("root") else {
        return Err(ApiError::BadRequest("root is required".to_owned()));
    };
    let canonical = std::fs::canonicalize(raw).map_err(|error| {
        ApiError::BadRequest(format!("cannot resolve the scope of root {raw:?}: {error}"))
    })?;
    let resolved = engine::scope::resolve(
        &canonical,
        &engine::scope::ConfigBindings::load(),
        None,
    )
    .map_err(|error| {
        ApiError::BadRequest(format!("cannot resolve the scope of root {raw:?}: {error}"))
    })?;
    Ok(json!({
        "scope": resolved.to_string(),
        "root": canonical.to_string_lossy(),
    }))
}

// ---------------------------------------------------------------------------
// GET /decisions — the decision briefing (unit G6: F1, S7/S8)
// ---------------------------------------------------------------------------

/// Characters kept from one fact's text in a briefing (F1): one stored claim
/// cannot dominate the injected context.
const DECISIONS_TEXT_CHARS: usize = 240;

fn decisions(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    // F1/S8: the daemon cannot see the caller's cwd, and a briefing about the
    // wrong project is worse than none, so an unnamed scope is refused by name
    // instead of falling back to the daemon's own canonical one.
    let Some(raw) = named_scope(request, None) else {
        return Err(ApiError::BadRequest(
            "scope is required for decisions".to_owned(),
        ));
    };
    let scope = parse_scope(&raw)?;
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;
    let canonical = scope.to_string();

    // A pure read (F1): the scope row is looked up, never created, so a briefing
    // for a project nothing was captured in answers empty and writes nothing.
    // Salience is the PA5 evidence-merge counter (never the access log, D27-PA5)
    // and `id ASC` breaks ties, so two calls answer in the same order.
    let rows: Vec<(i64, String, String)> = state.store.read(|conn| {
        let scope_row: Option<i64> = conn
            .query_row(
                "SELECT id FROM mq_scopes WHERE scope_id = ?1",
                params![&canonical],
                |row| row.get(0),
            )
            .optional()?;
        let Some(scope_row) = scope_row else {
            return Ok(Vec::new());
        };
        let mut statement = conn.prepare(
            "SELECT id, predicate, COALESCE(fact_text, '') FROM mq_facts
              WHERE scope_id = ?1
                AND lifecycle_state = 'validated'
                AND derived_freshness = 'active'
              ORDER BY occurrence_count DESC, id ASC",
        )?;
        let rows = statement.query_map(params![scope_row], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        rows.collect()
    })?;

    let mut facts: Vec<Value> = rows
        .into_iter()
        .map(|(id, predicate, text)| {
            json!({
                "id": id,
                "class": predicate,
                "text": text.chars().take(DECISIONS_TEXT_CHARS).collect::<String>(),
            })
        })
        .collect();

    // The same whole-row trim `/graph/query?kind=code` uses (D28-P5): a row is
    // dropped, never sliced, and `truncated` reports every drop.
    let mut truncated = false;
    while !facts.is_empty() {
        let bytes = rows_bytes(&facts).unwrap_or(usize::MAX);
        if bytes <= max_bytes {
            break;
        }
        facts.pop();
        truncated = true;
    }

    let value = json!({
        "scope": canonical,
        "count": facts.len(),
        "facts": facts,
        "truncated": truncated,
    });
    state.record_usage(&scope, UsageKind::Decisions, &value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// GET /entity/<id>/partners — materialized entity co-occurrence (T2)
// ---------------------------------------------------------------------------

/// `GET /entity/<id>/partners?scope=<id>&max_rows=<n>&max_bytes=<n>` — one
/// entity's partners, ordered by `cooccurrence_count` descending with the
/// partner id breaking ties (round `cooccurrence-seq4`, T2 [S1,S3]).
///
/// It is an **exploration** read: the count is a count (a tope), the table
/// either is or is not written (a switch), and nothing here or in the engine's
/// retrieval pipeline scores with it (S5, pinned byte-identically by
/// `crates/engine/tests/cooccurrence.rs`).
///
/// Budgets are the D28-P5 pair every reading surface carries: `max_rows`
/// (default 25) caps the list at the engine, `max_bytes` (default 8192) trims
/// whole rows from the serialized page — a row is dropped, never sliced — and
/// `truncated` reports every cut, from either budget. An id that is not an
/// entity of the resolved scope is a `404` naming both, because an empty
/// partnership list would read as "this entity has no partners".
///
/// Counting (round v1.5.0, T1 (S1,S3)): a served partnership read accrues
/// `calls` + its measured payload bytes under [`UsageKind::EntityPartners`]
/// (`/entity`), fail-open like every other reading surface — the `404` above is
/// not a served read and accrues nothing. The kind lives in migration 015's
/// free-form counter table, because migration 011's CHECK list does not hold it
/// and rewriting that list would have meant a destructive rebuild.
fn entity_partners(
    request: &Request,
    state: &DaemonState,
    path: &str,
) -> Result<Value, ApiError> {
    let Some(id_text) = path
        .strip_prefix("/entity/")
        .and_then(|rest| rest.strip_suffix("/partners"))
    else {
        return Err(ApiError::NotFound(format!("unknown endpoint {path}")));
    };
    let entity_id = id_text.parse::<i64>().map_err(|_| {
        ApiError::BadRequest(format!("entity id must be an integer, got {id_text:?}"))
    })?;
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    let max_rows = usizefield(request, &["max_rows"], query::consts::DEFAULT_MAX_ROWS)?;
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;

    // A read never creates the scope row: a scope nothing was captured in holds
    // no entity, and that is the same 404 as an id outside the scope.
    let found = state.store.read(|conn| {
        let scope_row: Option<i64> = conn
            .query_row(
                "SELECT id FROM mq_scopes WHERE scope_id = ?1",
                params![&canonical],
                |row| row.get(0),
            )
            .optional()?;
        let Some(scope_row) = scope_row else {
            return Ok(None);
        };
        cooccurrence::entity_partners(conn, scope_row, entity_id, max_rows)
    })?;
    let Some(page) = found else {
        return Err(ApiError::NotFound(format!(
            "entity {entity_id} does not exist in scope {canonical}"
        )));
    };

    let mut partners: Vec<Value> = page
        .partners
        .iter()
        .map(|partner| {
            json!({
                "id": partner.node_id,
                "name": partner.canonical_name,
                "cooccurrence_count": partner.cooccurrence_count,
            })
        })
        .collect();
    // The same whole-row trim `/decisions` and `/graph/query?kind=code` use
    // (D28-P5): the page is cut, never rewritten, and every drop is reported.
    let mut truncated = page.truncated;
    while !partners.is_empty() {
        let bytes = rows_bytes(&partners).unwrap_or(usize::MAX);
        if bytes <= max_bytes {
            break;
        }
        partners.pop();
        truncated = true;
    }

    let value = json!({
        "scope": canonical,
        "entity": {"id": page.node_id, "name": page.canonical_name},
        "count": partners.len(),
        "partners": partners,
        "truncated": truncated,
        "max_rows": max_rows,
        "max_bytes": max_bytes,
    });
    // C1/S1 (round v1.5.0): the partnership read is a served read, so it accrues
    // under its own kind, measured on the payload the caller receives. The
    // append is the daemon's best-effort one: a counter that cannot be written
    // never fails a read, and the 404 arms above never reach this line.
    state.record_usage(&scope, UsageKind::EntityPartners, &value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// GET /source/<id>/facts and GET /file/facts — the reverse index (T2, v1.8.0)
// ---------------------------------------------------------------------------

/// `GET /source/<id>/facts?scope=<id>&max_rows=<n>&max_bytes=<n>` — which facts
/// cite one source (round v1.8.0, T2 [S5]; KAG §5.5's fragment → knowledge
/// direction, read from the evidence rows this graph already stores).
///
/// The answer is the inverse of `/trace`'s evidence list and `/ku`'s unit: every
/// fact whose `mq_fact_evidence.source_id` is this source, with the locators that
/// cited it. An id that names no source of the resolved scope is a `404` naming
/// both — never an empty page that would read as "nothing cites it".
///
/// Budgets are the D28-P5 pair every reading surface carries: `max_rows`
/// (default 25) caps the list, `max_bytes` (default 8192) trims whole rows from
/// the serialized page — a row is dropped, never sliced — and `truncated`
/// reports every cut, from either budget.
fn source_facts(request: &Request, state: &DaemonState, path: &str) -> Result<Value, ApiError> {
    let Some(id_text) = path
        .strip_prefix("/source/")
        .and_then(|rest| rest.strip_suffix("/facts"))
    else {
        return Err(ApiError::NotFound(format!("unknown endpoint {path}")));
    };
    let source_id = id_text.parse::<i64>().map_err(|_| {
        ApiError::BadRequest(format!(
            "source id must be an integer, got {id_text:?}"
        ))
    })?;
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    let max_rows = usizefield(request, &["max_rows"], query::consts::DEFAULT_MAX_ROWS)?;
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;

    let found = state
        .store
        .read(|conn| engine::reverse::facts_for_source(conn, &canonical, source_id))?;
    let Some(found) = found else {
        return Err(ApiError::NotFound(format!(
            "source {source_id} does not exist in scope {canonical}"
        )));
    };
    let value = reverse_page(
        &canonical,
        json!({
            "id": found.source.id,
            "source_type": found.source.source_type,
            "uri": found.source.uri,
        }),
        found.page,
        max_rows,
        max_bytes,
    );
    state.record_usage(&scope, UsageKind::SourceFacts, &value);
    Ok(value)
}

/// `GET /file/facts?path=<repo-relative path>&scope=<id>&max_rows=&max_bytes=`
/// — which facts a file reaches, through BOTH stored relations (round v1.8.0,
/// T2 [S5]): the evidence rows whose source uri is that path, and the bridge
/// edges of the symbols the file declares.
///
/// A path is not an identity of the store, so a path nothing reaches answers an
/// empty page instead of a `404` — the inventory of what a repo contains belongs
/// to `/sync`, not here. A missing `path` is a `400` naming the parameter.
fn file_facts(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let Some(path) = request.query("path").map(str::to_owned) else {
        return Err(ApiError::BadRequest(
            "path is required for /file/facts (a repo-relative path)".to_owned(),
        ));
    };
    let path = path.trim_start_matches('/').to_owned();
    if path.is_empty() || path.split('/').any(|segment| segment == "..") {
        return Err(ApiError::BadRequest(format!(
            "path must be a repo-relative path, got {path:?}"
        )));
    }
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    let max_rows = usizefield(request, &["max_rows"], query::consts::DEFAULT_MAX_ROWS)?;
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;

    let page = state
        .store
        .read(|conn| engine::reverse::facts_for_path(conn, &canonical, &path))?;
    let value = reverse_page(&canonical, json!({ "path": path }), page, max_rows, max_bytes);
    state.record_usage(&scope, UsageKind::FileFacts, &value);
    Ok(value)
}

/// The shared envelope of the two reverse reads: the reached facts, the row cap
/// and the byte budget applied in that order (whole rows only), and the
/// truncation flag either cut sets.
fn reverse_page(
    canonical: &str,
    target: Value,
    page: engine::reverse::FactsPage,
    max_rows: usize,
    max_bytes: usize,
) -> Value {
    let mut truncated = page.truncated;
    let mut rows: Vec<Value> = page.rows.iter().map(citing_fact_json).collect();
    if rows.len() > max_rows {
        rows.truncate(max_rows);
        truncated = true;
    }
    while !rows.is_empty() {
        let bytes = rows_bytes(&rows).unwrap_or(usize::MAX);
        if bytes <= max_bytes {
            break;
        }
        rows.pop();
        truncated = true;
    }
    let mut envelope = json!({
        "scope": canonical,
        "count": rows.len(),
        "total": page.total,
        "facts": rows,
        "truncated": truncated,
        "max_rows": max_rows,
        "max_bytes": max_bytes,
    });
    if let (Some(object), Value::Object(target)) = (envelope.as_object_mut(), target) {
        for (key, value) in target {
            object.insert(key, value);
        }
    }
    envelope
}

/// One reached fact as the wire renders it. The two proof arrays are kept apart
/// on purpose: `locators` come from the evidence rows, `symbols` from the bridge,
/// and a caller can tell which relation reached the fact.
fn citing_fact_json(row: &engine::reverse::CitingFact) -> Value {
    json!({
        "fact_id": row.fact_id,
        "predicate": row.predicate,
        "fact_text": row.fact_text,
        "lifecycle_state": row.lifecycle_state,
        "derived_freshness": row.derived_freshness,
        "locators": row.locators,
        "symbols": row.symbols,
    })
}

// ---------------------------------------------------------------------------
// GET /indexes — the declared index registry (round v1.6.0, T1 [S2,S5])
// ---------------------------------------------------------------------------

/// `GET /indexes?max_bytes=<n>` — the deterministic multi-index, as declared
/// (round `kag-lite-v16`, T1 [S2]). One row per index, each answering the four
/// S2 questions: what key it orders by, what query it serves, its freshness
/// contract, and that it never feeds ranking.
///
/// It is a REGISTRY, not a lookup: the rows are schema data (migration 017), the
/// same for every scope, so this endpoint has **no 404 arm** — a caller that can
/// reach the daemon reads what the store declares, and an empty registry would
/// answer an empty list instead of inventing an error.
///
/// The anti-pattern rule is data here, not prose: `ranking_never` is a CHECK in
/// the schema (only `1` is storable), so the payload reports what the store could
/// not have allowed to be false. The D28-P5 budget trims whole declarations from
/// the tail, never slices one, and reports every cut.
fn index_registry(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    // A read never creates the scope row; the resolved scope is only the
    // accounting identity of this served read (the registry itself is global).
    let scope = scope_for(request, None, state)?;
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;
    let declared = state.store.read(indexes::index_registry)?;

    let mut declarations: Vec<Value> = declared
        .iter()
        .map(|index| {
            json!({
                "name": index.name,
                "key_shape": index.key_shape,
                "serves_query": index.serves_query,
                "freshness_contract": index.freshness_contract,
                "ranking_never": index.ranking_never,
            })
        })
        .collect();
    // The same whole-row trim `/decisions` and `/entity` use (D28-P5): rows are
    // dropped, never rewritten, and every drop is reported.
    let mut truncated = false;
    while !declarations.is_empty() {
        let bytes = rows_bytes(&declarations).unwrap_or(usize::MAX);
        if bytes <= max_bytes {
            break;
        }
        declarations.pop();
        truncated = true;
    }

    let value = json!({
        "count": declarations.len(),
        "indexes": declarations,
        "truncated": truncated,
        "max_bytes": max_bytes,
    });
    // C1/S1 (round v1.6.0): the registry read accrues under its own kind, in the
    // free-form counter table (a kind outside migration 011's CHECK list),
    // measured on the payload the caller receives.
    state.record_usage(&scope, UsageKind::Indexes, &value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// GET /ku/<fact_id> — the Knowledge Unit (round v1.6.0, T2 [S3,S4,S5])
// ---------------------------------------------------------------------------

/// `GET /ku/<fact_id>?scope=<id>&max_bytes=<n>` — ONE budgeted payload that is
/// the unit of retrieval (round `kag-lite-v16`, T2 [S3,S4]): the fact row, its
/// evidence rows, the version history of the sources it cites, the code symbols
/// bridged to it (both ends) and its freshness verdict, plus the topic/scope
/// context.
///
/// The verdict is [`engine::trace`]'s, produced by the same call `/trace` makes,
/// so a unit and a trace of one fact cannot disagree. An id that names no fact of
/// the resolved scope is a `404` naming both (R2) — never an empty unit that
/// would read as "this fact asserts nothing".
///
/// Budget (D28-P5): the collectable rows are trimmed in a documented order —
/// linked symbols first, then version rows, then evidence rows, whole rows only —
/// until the payload fits. The fact row and its verdict are the answer and are
/// never dropped, so a budget below the envelope returns the envelope with
/// `truncated: true` (the same floor `/decisions` documents).
fn knowledge_unit(
    request: &Request,
    state: &DaemonState,
    raw_id: &str,
) -> Result<Value, ApiError> {
    let fact_id: i64 = raw_id
        .parse()
        .map_err(|_| ApiError::BadRequest(format!("ku id must be a fact id, got {raw_id:?}")))?;
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;

    // A per-scope read (F4): a fact id is global, so the scope is checked before
    // the unit is built (a pure read — no scope row is created here).
    let owner: Option<String> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT s.scope_id FROM mq_facts f JOIN mq_scopes s ON s.id = f.scope_id
              WHERE f.id = ?1",
            params![fact_id],
            |row| row.get(0),
        )
        .optional()
    })?;
    if owner.as_deref() != Some(canonical.as_str()) {
        return Err(ApiError::NotFound(format!(
            "fact {fact_id} not found in scope {canonical}"
        )));
    }
    let unit = match state.store.with_connection(|conn| ku::knowledge_unit(conn, fact_id)) {
        Ok(unit) => unit,
        Err(engine::store::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)) => {
            return Err(ApiError::NotFound(format!(
                "fact {fact_id} not found in scope {canonical}"
            )));
        }
        Err(error) => return Err(error.into()),
    };

    let object = match &unit.object {
        UnitObject::Node(node) => json!({
            "kind": "node",
            "id": node.id,
            "node_type": node.node_type,
            "name": node.name,
        }),
        UnitObject::Value(value) => json!({"kind": "value", "value": value}),
    };
    let mut evidences: Vec<Value> = unit
        .evidences
        .iter()
        .map(|line| {
            json!({
                "role": line.role,
                "source_type": line.source_type,
                "locator": line.locator,
                "excerpt_hash": line.excerpt_hash,
                "state": line.state.as_str(),
            })
        })
        .collect();
    let mut versions: Vec<Value> = unit
        .versions
        .iter()
        .map(|version| {
            json!({
                "id": version.id,
                "source_id": version.source_id,
                "uri": version.uri,
                "version_label": version.version_label,
                "content_hash": version.content_hash,
                "line_start": version.line_start,
                "line_end": version.line_end,
                "body_bullets": version.body_bullets,
                "link_url": version.link_url,
            })
        })
        .collect();
    let mut symbols: Vec<Value> = unit
        .symbols
        .iter()
        .map(|symbol| {
            json!({
                "edge_id": symbol.edge_id,
                "relation": symbol.relation,
                "end": symbol.end,
                "node_id": symbol.node_id,
                "qualified_name": symbol.qualified_name,
                "symbol_id": symbol.symbol_id,
                "kind": symbol.kind,
                "path": symbol.path,
                "start_line": symbol.start_line,
                "end_line": symbol.end_line,
            })
        })
        .collect();

    let envelope = |evidences: &[Value], versions: &[Value], symbols: &[Value], truncated: bool| {
        json!({
            "scope": unit.scope,
            "fact": {
                "id": unit.fact_id,
                "predicate": unit.predicate,
                "fact_text": unit.fact_text,
                "lifecycle_state": unit.lifecycle_state,
                "derived_freshness": unit.derived_freshness,
                "expires_at": unit.expires_at,
                "superseded_by": unit.superseded_by,
                "recorded_at": unit.recorded_at,
                "attributes_json": unit.attributes_json,
            },
            "topic": {
                "id": unit.topic.id,
                "node_type": unit.topic.node_type,
                "name": unit.topic.name,
            },
            "object": object,
            "evidences": evidences,
            "versions": versions,
            "symbols": symbols,
            "verdict": unit.verdict.as_str(),
            "reason": unit.reason,
            "truncated": truncated,
            "max_bytes": max_bytes,
        })
    };

    // Whole rows pay the budget, in the documented order: the peripheral links
    // first, then the version history, then the evidence. The fact and its
    // verdict stay, so the answer is never emptied.
    let mut truncated = false;
    let value = loop {
        let candidate = envelope(&evidences, &versions, &symbols, truncated);
        if payload_bytes(&candidate).unwrap_or(usize::MAX) <= max_bytes {
            break candidate;
        }
        if symbols.pop().is_some() || versions.pop().is_some() || evidences.pop().is_some() {
            truncated = true;
            continue;
        }
        // Nothing left to trim: the envelope IS the answer.
        break candidate;
    };
    state.record_usage(&scope, UsageKind::KnowledgeUnit, &value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// GET /metrics — persisted aggregates (D28: aggregates only, never raw rows)
// ---------------------------------------------------------------------------

/// Operations returned at most by one `/metrics` answer (D28 reading budget:
/// the busiest series win, then the series name breaks ties).
const METRICS_MAX_OPERATIONS: usize = 40;
/// Default `/metrics` window when `since` is omitted (documented: the last 24 h).
const METRICS_DEFAULT_WINDOW: &str = "-24 hours";

fn metrics(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    let since = metrics_since(request, state)?;
    let names = state
        .store
        .metric_names(&canonical, &since, METRICS_MAX_OPERATIONS)?;
    let mut operations = Vec::new();
    for name in names {
        let summary = state.store.metric_summary(&canonical, &name, &since)?;
        // A series enumerated by `metric_names` always has rows, but keeping the
        // guard makes the payload honest if a row disappears mid-read.
        if summary.count == 0 {
            continue;
        }
        operations.push(json!({
            "name": name,
            "count": summary.count,
            "avg": summary.avg,
            "p50": summary.p50,
            "p95": summary.p95,
            "max": summary.max,
        }));
    }
    Ok(json!({
        "scope": canonical,
        "since": since,
        "operations": operations,
    }))
}

/// `since` normalised to the store's RFC3339 UTC millisecond shape.
///
/// Normalising through SQLite (rather than trusting the string) keeps
/// `recorded_at >= since` a valid range comparison for every accepted input
/// form, and turns an unparseable value into a `400` instead of a quietly
/// empty answer.
fn metrics_since(request: &Request, state: &DaemonState) -> Result<String, ApiError> {
    match request.query("since") {
        Some(raw) => {
            let normalised = state.store.read(|conn| {
                conn.query_row(
                    "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', ?1)",
                    params![raw],
                    |row| row.get::<_, Option<String>>(0),
                )
            })?;
            normalised.ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "since must be an RFC3339 timestamp (e.g. 2026-12-01T00:00:00Z), got {raw:?}"
                ))
            })
        }
        None => Ok(state.store.read(|conn| {
            conn.query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now', ?1)",
                params![METRICS_DEFAULT_WINDOW],
                |row| row.get(0),
            )
        })?),
    }
}

// ---------------------------------------------------------------------------
// GET /doctor — self-diagnosis (same payload as `mnemora doctor`)
// ---------------------------------------------------------------------------

/// Free space below which `/doctor` warns on the data-dir volume (100 MiB).
const DISK_WARN_BYTES: u64 = 100 * 1024 * 1024;
/// A `running` sync job older than this is reported as stuck.
const STUCK_JOB_WINDOW: &str = "-10 minutes";
/// Optional-dependency probe budget: a diagnostic never waits on a peer.
const OPTIONAL_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// Environment override of the context7 base the doctor probe targets.
const CONTEXT7_URL_ENV: &str = "MNEMORA_CONTEXT7_URL";

/// Everything the diagnostic payload reads, so the HTTP endpoint and the CLI
/// build the SAME payload from one implementation.
pub struct DoctorContext<'a> {
    pub store: &'a Store,
    pub db_path: &'a Path,
    pub scope: &'a ScopeId,
    pub engram_base_url: &'a str,
    pub context7_base_url: &'a str,
}

/// One check of the `/doctor` payload.
#[derive(Debug)]
struct Check {
    name: &'static str,
    status: &'static str,
    detail: String,
}

impl Check {
    fn ok(name: &'static str, detail: impl Into<String>) -> Check {
        Check { name, status: "ok", detail: detail.into() }
    }

    fn warn(name: &'static str, detail: impl Into<String>) -> Check {
        Check { name, status: "warn", detail: detail.into() }
    }

    fn fail(name: &'static str, detail: impl Into<String>) -> Check {
        Check { name, status: "fail", detail: detail.into() }
    }
}

/// Base URL the `/doctor` context7 probe and the startup job drain target: the
/// documented production base unless an operator points `MNEMORA_CONTEXT7_URL`
/// at a local mirror.
///
/// context7 has no per-scope base in v1 (`/jobs/run` takes `base_url` per
/// request), so this is the only configured value the two request-less callers
/// can resolve.
pub fn context7_probe_url() -> String {
    std::env::var(CONTEXT7_URL_ENV)
        .map(|value| value.trim().to_owned())
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| context7::DOCUMENTED_PRODUCTION_URL.to_owned())
}

/// Build the `/doctor` payload: one check per rule, `ok` false only when a
/// check is `fail` (an optional dependency can warn, never fail).
///
/// Never returns an error: each check reports its own failure as a status, so a
/// diagnostic never fails to run because the thing it diagnoses is broken.
pub fn doctor_report(context: &DoctorContext<'_>) -> Value {
    let canonical = context.scope.to_string();
    let data_dir = context.db_path.parent().unwrap_or(context.db_path);
    let checks = vec![
        db_integrity_check(context.store),
        migrations_check(context.store),
        stale_lock_check(context.db_path),
        orphan_refs_check(context.store, context.scope),
        stuck_jobs_check(context.store, &canonical),
        changelog_check(context.store, context.scope),
        dependency_check("engram", context.engram_base_url),
        dependency_check("context7", context.context7_base_url),
        disk_check(data_dir),
    ];
    let ok = !checks.iter().any(|check| check.status == "fail");
    let checks: Vec<Value> = checks
        .iter()
        .map(|check| {
            json!({
                "name": check.name,
                "status": check.status,
                "detail": check.detail,
            })
        })
        .collect();
    json!({"ok": ok, "scope": canonical, "checks": checks})
}

/// `mnemora doctor` summary of that payload (`--json` prints it raw).
pub fn format_doctor(payload: &Value) -> String {
    let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let scope = payload
        .get("scope")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let verdict = if ok { "ok" } else { "FAILED" };
    let mut out = format!("doctor: {verdict} (scope {scope})\n");
    for check in payload
        .get("checks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        out.push_str(&format!(
            "  {:<5} {:<13} {}\n",
            check.get("status").and_then(Value::as_str).unwrap_or("?"),
            check.get("name").and_then(Value::as_str).unwrap_or("?"),
            check.get("detail").and_then(Value::as_str).unwrap_or("")
        ));
    }
    out
}

/// `PRAGMA integrity_check`: `fail` on anything but `ok` (a corrupt store is the
/// one thing this payload must never soften).
fn db_integrity_check(store: &Store) -> Check {
    match store.read(|conn| conn.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))) {
        Ok(result) if result == "ok" => Check::ok("db_integrity", "PRAGMA integrity_check returned ok"),
        Ok(result) => Check::fail("db_integrity", format!("PRAGMA integrity_check reported: {result}")),
        Err(error) => Check::fail("db_integrity", format!("PRAGMA integrity_check failed: {error}")),
    }
}

/// Applied schema version against the compiled latest: `fail` in both
/// directions (behind = pending migration, ahead = binary downgrade).
fn migrations_check(store: &Store) -> Check {
    let latest = store.latest_schema_version();
    match store.schema_version() {
        Ok(applied) if applied == latest => {
            Check::ok("migrations", format!("applied schema {applied} is the latest"))
        }
        Ok(applied) if applied < latest => Check::fail(
            "migrations",
            format!("applied schema {applied} is behind the compiled latest {latest}; the next open migrates"),
        ),
        Ok(applied) => Check::fail(
            "migrations",
            format!("applied schema {applied} is newer than this binary's latest {latest}; upgrade mnemora"),
        ),
        Err(error) => Check::fail("migrations", format!("cannot read the applied schema version: {error}")),
    }
}

/// A leftover startup lock whose owner is dead or older than the staleness cap
/// is a `warn`: the next open breaks it, but it means a migrator died.
fn stale_lock_check(db_path: &Path) -> Check {
    let path = engine::store::migrate_lock_path(db_path);
    if !path.exists() {
        return Check::ok("stale_lock", "no migrate.lock at startup");
    }
    if engine::store::migrate_lock_is_stale(&path) {
        return Check::warn(
            "stale_lock",
            format!(
                "{} looks abandoned (owner dead or older than the staleness cap); the next open breaks it",
                path.display()
            ),
        );
    }
    Check::ok("stale_lock", format!("{} is held by a live migrator", path.display()))
}

/// Episode refs in the `evidence_orphan` class: neither cited by a live fact
/// (the citation is the `mq_fact_evidence` row) nor waiting on a review
/// decision. The classification is the engine's U4 rule, so this warning and
/// the sweep that queues promotion candidates cannot disagree about what an
/// orphan is (D25).
fn orphan_refs_check(store: &Store, scope: &ScopeId) -> Check {
    let counted = store.read(|conn| engine::engram_reader::classify_orphan_refs(conn, scope));
    match counted {
        Ok(classes) if classes.evidence_orphan == 0 => Check::ok(
            "orphan_refs",
            "every episode ref is cited by a live fact or in review",
        ),
        Ok(classes) if classes.in_review > 0 => Check::warn(
            "orphan_refs",
            format!(
                "{} episode ref(s) are not cited by any live fact; {} in review",
                classes.evidence_orphan, classes.in_review
            ),
        ),
        Ok(classes) => Check::warn(
            "orphan_refs",
            format!(
                "{} episode ref(s) are not cited by any live fact",
                classes.evidence_orphan
            ),
        ),
        Err(error) => Check::warn("orphan_refs", format!("cannot count orphan refs: {error}")),
    }
}

/// `running` jobs older than the documented window (`warn`); a stuck job holds
/// the queue head, it never corrupts the store.
fn stuck_jobs_check(store: &Store, canonical: &str) -> Check {
    let counted = store.read(|conn| {
        conn.query_row(
            "SELECT COUNT(*) FROM mq_sync_jobs
             WHERE scope_id = ?1 AND status = 'running'
               AND COALESCE(started_at, created_at) < strftime('%Y-%m-%dT%H:%M:%fZ','now', ?2)",
            params![canonical, STUCK_JOB_WINDOW],
            |row| row.get::<_, i64>(0),
        )
    });
    match counted {
        Ok(0) => Check::ok("stuck_jobs", "no sync job has been running past the window"),
        Ok(count) => Check::warn(
            "stuck_jobs",
            format!("{count} sync job(s) have been 'running' for more than 10 minutes"),
        ),
        Err(error) => Check::warn("stuck_jobs", format!("cannot count stuck jobs: {error}")),
    }
}

/// The release-notes stage's last parse (S4, round
/// `release-notes-ingestion`): the file, how many versions it found, its content
/// hash and the last error when the run had one. A scope with no record simply
/// synced a repo without a release-notes file, which is `ok` (a project may
/// ship none); a read failure is a `warn`, because an unparsed changelog
/// misinforms the version picture without breaking the store.
fn changelog_check(store: &Store, scope: &ScopeId) -> Check {
    match store.read(|conn| pipeline::read_changelog_status(conn, scope)) {
        Ok(None) => Check::ok(
            "changelog_parse",
            "no release-notes file seen yet (CHANGELOG, CHANGELOG*.md, RELEASES or RELEASES.md at the repo root)",
        ),
        Ok(Some(status)) => {
            let path = status.path.as_deref().unwrap_or("release notes");
            match status.error.as_deref() {
                Some(error) => Check::warn(
                    "changelog_parse",
                    format!(
                        "{path}: {error} (last parse: {} version(s) from {} file(s))",
                        status.versions_found, status.files_seen
                    ),
                ),
                None => {
                    let hash = status.content_hash.as_deref().unwrap_or("unhashed");
                    Check::ok(
                        "changelog_parse",
                        format!(
                            "{path}: {} version(s) from {} file(s), hash {hash}",
                            status.versions_found, status.files_seen
                        ),
                    )
                }
            }
        }
        Err(error) => Check::warn(
            "changelog_parse",
            format!("cannot read the changelog parse status: {error}"),
        ),
    }
}

/// Optional dependency: reachable → `ok`, anything else → `warn` (never
/// `fail`; Engram and context7 are optional, the brain works without them).
fn dependency_check(name: &'static str, base_url: &str) -> Check {
    if base_url.starts_with("https://") {
        // The probe is hand-rolled over std, which has no TLS: an https base is
        // reported unprobed rather than guessed (and never opens a DNS lookup a
        // diagnostic would have to wait on).
        return Check::ok(
            name,
            format!("{base_url} is https; the std-only probe cannot speak TLS (not probed)"),
        );
    }
    match probe_http(base_url) {
        Ok(detail) => Check::ok(name, format!("{base_url}: {detail}")),
        Err(detail) => Check::warn(name, format!("{base_url} unreachable: {detail}")),
    }
}

/// Short, bounded `GET /health` probe over std: TCP reachability is the answer,
/// the HTTP status line is extra detail. `Err` carries a readable reason.
fn probe_http(base_url: &str) -> Result<String, String> {
    let rest = base_url
        .strip_prefix("http://")
        .ok_or_else(|| format!("unsupported scheme in {base_url:?} (http:// only)"))?;
    let host_port = rest.split('/').next().unwrap_or(rest);
    if host_port.is_empty() {
        return Err(format!("no host in {base_url:?}"));
    }
    let address = host_port
        .to_socket_addrs()
        .map_err(|error| format!("cannot resolve {host_port}: {error}"))?
        .next()
        .ok_or_else(|| format!("{host_port} resolved to no address"))?;
    let mut stream = TcpStream::connect_timeout(&address, OPTIONAL_PROBE_TIMEOUT)
        .map_err(|error| format!("connect {host_port}: {error}"))?;
    let _ = stream.set_read_timeout(Some(OPTIONAL_PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(OPTIONAL_PROBE_TIMEOUT));
    let request = format!("GET /health HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("send to {host_port}: {error}"))?;
    let mut buffer = [0u8; 256];
    let read = stream.read(&mut buffer).unwrap_or(0);
    let first_line = String::from_utf8_lossy(&buffer[..read])
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned();
    if first_line.is_empty() {
        return Ok(format!("connected to {host_port} (no HTTP status within {OPTIONAL_PROBE_TIMEOUT:?})"));
    }
    Ok(first_line)
}

/// Free space on the data-dir volume (`warn` below 100 MiB).
#[cfg(unix)]
fn disk_check(data_dir: &Path) -> Check {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(path) = CString::new(data_dir.as_os_str().as_bytes()) else {
        return Check::warn("disk", format!("data dir path {:?} is not a valid C string", data_dir));
    };
    // SAFETY: `statvfs` only writes into the zeroed struct we own, and `path` is
    // a valid NUL-terminated C string for the whole call.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let status = unsafe { libc::statvfs(path.as_ptr(), &mut stats) };
    if status != 0 {
        return Check::warn(
            "disk",
            format!("statvfs {}: {}", data_dir.display(), std::io::Error::last_os_error()),
        );
    }
    let block_size = if stats.f_frsize > 0 { stats.f_frsize } else { stats.f_bsize } as u64;
    let free = (stats.f_bavail as u64).saturating_mul(block_size);
    let free_mib = free / (1024 * 1024);
    if free < DISK_WARN_BYTES {
        return Check::warn(
            "disk",
            format!("{free_mib} MiB free on {}, below the 100 MiB floor", data_dir.display()),
        );
    }
    Check::ok("disk", format!("{free_mib} MiB free on {}", data_dir.display()))
}

/// Non-Unix: no `statvfs` here, so the check reports itself as unsupported
/// instead of inventing a number (and never fails).
#[cfg(not(unix))]
fn disk_check(data_dir: &Path) -> Check {
    Check::ok(
        "disk",
        format!("free-space probe is not implemented on this platform ({})", data_dir.display()),
    )
}

fn doctor(state: &DaemonState) -> Result<Value, ApiError> {
    let context7_base_url = context7_probe_url();
    Ok(doctor_report(&DoctorContext {
        store: &state.store,
        db_path: &state.db_path,
        scope: &state.scope,
        engram_base_url: &state.engram.base_url,
        context7_base_url: &context7_base_url,
    }))
}

// ---------------------------------------------------------------------------
// POST /capture
// ---------------------------------------------------------------------------

struct OwnedEvidence {
    source_type: String,
    uri: String,
    locator: Option<String>,
    excerpt: Option<String>,
    content_hash: Option<String>,
    episode_ref_id: Option<i64>,
}

enum OwnedObject {
    Node(i64),
    /// Node named by the caller; resolved/created inside the capture tx.
    NodeName(String),
    Value(String),
}

struct OwnedAnchor {
    node_id: Option<i64>,
    node: Option<String>,
    predicate: String,
    object: OwnedObject,
    text: Option<String>,
    /// Position of the item in this same batch whose fact this item replaces
    /// (`supersedes_anchor`); resolved by the engine's batch plan, never by
    /// counting survivors.
    supersedes_anchor: Option<usize>,
}

struct CaptureRequest {
    what: Option<String>,
    why: Option<String>,
    where_text: Option<String>,
    expires_at: Option<String>,
    operation_id: Option<String>,
    evidence: Vec<OwnedEvidence>,
    anchors: Vec<OwnedAnchor>,
    /// Per-item reviewer verdicts (S1); `None` keeps every item.
    verdicts: Option<Vec<MemoryReview>>,
}

fn parse_object(value: &Value) -> Result<OwnedObject, ApiError> {
    match value {
        Value::String(text) => Ok(OwnedObject::Value(text.clone())),
        Value::Number(number) => number
            .as_i64()
            .filter(|id| *id > 0)
            .map(OwnedObject::Node)
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "numeric object {number} must be a positive node id (e.g. 42)"
                ))
            }),
        Value::Object(map) => {
            if let Some(id) = map.get("node_id").and_then(Value::as_i64) {
                return Ok(OwnedObject::Node(id));
            }
            if let Some(name) = map.get("node").and_then(Value::as_str) {
                return Ok(OwnedObject::NodeName(name.to_owned()));
            }
            Err(ApiError::BadRequest(format!(
                "object needs a string value, a node id, or {{\"node_id\":N}}/{{\"node\":\"name\"}}, got {}",
                describe_json(value)
            )))
        }
        other => Err(ApiError::BadRequest(format!(
            "object needs a string value or a node reference (a node id or {{\"node_id\":N}}), got {}",
            describe_json(other)
        ))),
    }
}

fn parse_anchor(item: &Value) -> Result<OwnedAnchor, ApiError> {
    let object = item
        .get("object")
        .ok_or_else(|| {
            ApiError::BadRequest(
                "anchor needs an object (a string value, a node id, or {\"node_id\":N}/{\"node\":\"name\"})"
                    .to_owned(),
            )
        })?;
    let predicate = item
        .get("predicate")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|predicate| !predicate.is_empty())
        .ok_or_else(|| {
            ApiError::BadRequest("anchor needs a predicate (e.g. \"stated_as\")".to_owned())
        })?;
    let node_id = item
        .get("node_id")
        .and_then(Value::as_i64)
        .or_else(|| item.get("node").and_then(Value::as_i64));
    let node = item
        .get("node")
        .and_then(Value::as_str)
        .or_else(|| item.get("subject").and_then(Value::as_str))
        .map(str::to_owned);
    let supersedes_anchor = item
        .get("supersedes_anchor")
        .map(|value| match value.as_u64() {
            Some(index) => Ok(index as usize),
            None => Err(ApiError::BadRequest(format!(
                "supersedes_anchor must be the batch position of the item this one replaces (a non-negative integer), got {}",
                describe_json(value)
            ))),
        })
        .transpose()?;
    Ok(OwnedAnchor {
        node_id,
        node,
        predicate: predicate.to_owned(),
        object: parse_object(object)?,
        text: item.get("text").and_then(Value::as_str).map(str::to_owned),
        supersedes_anchor,
    })
}

fn parse_evidence(item: &Value) -> Result<OwnedEvidence, ApiError> {
    match item {
        Value::String(uri) if !uri.is_empty() => Ok(OwnedEvidence {
            source_type: "note".to_owned(),
            uri: uri.clone(),
            locator: None,
            excerpt: None,
            content_hash: None,
            episode_ref_id: None,
        }),
        Value::Object(map) => {
            let uri = map
                .get("uri")
                .and_then(Value::as_str)
                .filter(|uri| !uri.is_empty())
                .ok_or_else(|| {
                    ApiError::BadRequest(
                        "evidence object needs a uri (a non-empty string, e.g. \"file:///src/a.ts\")"
                            .to_owned(),
                    )
                })?;
            Ok(OwnedEvidence {
                source_type: map
                    .get("source_type")
                    .and_then(Value::as_str)
                    .unwrap_or("note")
                    .to_owned(),
                uri: uri.to_owned(),
                locator: map.get("locator").and_then(Value::as_str).map(str::to_owned),
                excerpt: map.get("excerpt").and_then(Value::as_str).map(str::to_owned),
                content_hash: map
                    .get("content_hash")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                episode_ref_id: map.get("episode_ref_id").and_then(Value::as_i64),
            })
        }
        other => Err(ApiError::BadRequest(format!(
            "evidence entries are strings or {{source_type, uri, locator?, excerpt?, content_hash?}}, got {}",
            describe_json(other)
        ))),
    }
}

fn parse_capture(body: &Value) -> Result<CaptureRequest, ApiError> {
    let evidence = match body.get("evidence") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(parse_evidence)
            .collect::<Result<Vec<_>, _>>()?,
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "evidence must be an array of strings or evidence objects, got {}",
                describe_json(other)
            )));
        }
    };

    let anchors = match body.get("anchors") {
        Some(Value::Array(items)) => {
            if items.is_empty() {
                return Err(ApiError::BadRequest("anchors must not be empty".to_owned()));
            }
            items
                .iter()
                .map(parse_anchor)
                .collect::<Result<Vec<_>, _>>()?
        }
        Some(other) => {
            return Err(ApiError::BadRequest(format!(
                "anchors must be an array of {{node_id|node, predicate, object}}, got {}",
                describe_json(other)
            )));
        }
        // T9 flat capture shape: {text, why, where, evidence, operation_id}.
        // A text-only capture has no explicit entity/predicate pair, so it maps
        // to the scope's project node with the documented `stated_as` predicate
        // and the text as the scalar object; `anchors` remains the rich path.
        None => {
            let text = string_field(body, "text");
            let object = match body.get("object") {
                Some(value) => parse_object(value)?,
                None => match &text {
                    Some(text) => OwnedObject::Value(text.clone()),
                    None => {
                        return Err(ApiError::BadRequest(
                            "capture needs anchors[{node_id|node, predicate, object}] or a text"
                                .to_owned(),
                        ));
                    }
                },
            };
            vec![OwnedAnchor {
                node_id: body
                    .get("subject_node_id")
                    .and_then(Value::as_i64)
                    .or_else(|| body.get("node_id").and_then(Value::as_i64)),
                node: string_field(body, "subject")
                    .or_else(|| string_field(body, "node")),
                predicate: string_field(body, "predicate")
                    .unwrap_or_else(|| "stated_as".to_owned()),
                object,
                text,
                supersedes_anchor: None,
            }]
        }
    };

    Ok(CaptureRequest {
        what: string_field(body, "what"),
        why: string_field(body, "why"),
        where_text: string_field(body, "where"),
        expires_at: string_field(body, "expires_at"),
        operation_id: string_field(body, "operation_id"),
        evidence,
        anchors,
        verdicts: parse_verdicts(body)?,
    })
}

/// The per-item verdicts of a batch write (S1, HSI-011/012/013).
///
/// Each entry is index-tagged (`{"index":N,"keep":bool}`), so the reviewer's
/// answer is a verdict *about an item* and never a positional guess about which
/// item survived. An absent list keeps every item; the cardinality check
/// belongs to [`engine::knowledge::plan_batch`], so the engine owns the rule and
/// the daemon only refuses what it cannot even read.
fn parse_verdicts(body: &Value) -> Result<Option<Vec<MemoryReview>>, ApiError> {
    let Some(value) = body.get("verdicts") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let entries = value.as_array().ok_or_else(|| {
        ApiError::BadRequest(format!(
            "verdicts must be an array of {{index, keep}}, got {}",
            describe_json(value)
        ))
    })?;
    let mut verdicts = Vec::with_capacity(entries.len());
    for entry in entries {
        let index = entry.get("index").and_then(Value::as_u64).ok_or_else(|| {
            ApiError::BadRequest(format!(
                "every verdict needs the index of the batch item it is about (e.g. {{\"index\":0,\"keep\":true}}), got {}",
                describe_json(entry)
            ))
        })?;
        let keep = match entry.get("keep") {
            None => true,
            Some(Value::Bool(keep)) => *keep,
            Some(other) => {
                return Err(ApiError::BadRequest(format!(
                    "verdict {index} needs a boolean keep, got {}",
                    describe_json(other)
                )));
            }
        };
        verdicts.push(MemoryReview {
            index: index as usize,
            keep,
        });
    }
    Ok(Some(verdicts))
}

fn dedup_outcome(result: &engine::knowledge::CaptureResult) -> &'static str {
    if result.created {
        "created"
    } else if result.class == ConflictClass::Supporting {
        "merged"
    } else {
        "duplicate"
    }
}

fn capture(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    let capture = parse_capture(&body)?;

    // S1: the write boundary resolves the per-item verdicts and the intra-batch
    // references **before** the transaction opens, so a malformed verdict map
    // costs nothing (HSI-012: an error, never "accept the whole batch").
    let references: Vec<BatchReference> = capture
        .anchors
        .iter()
        .enumerate()
        .filter_map(|(item, anchor)| {
            anchor
                .supersedes_anchor
                .map(|target| BatchReference { item, target })
        })
        .collect();
    let plan = knowledge::plan_batch(
        capture.anchors.len(),
        capture.verdicts.as_deref(),
        &references,
    )
    .map_err(|error| ApiError::BadRequest(error.to_string()))?;

    let evidence: Vec<EvidenceRef<'_>> = capture
        .evidence
        .iter()
        .map(|reference| EvidenceRef {
            source_type: &reference.source_type,
            uri: &reference.uri,
            locator: reference.locator.as_deref(),
            excerpt: reference.excerpt.as_deref(),
            content_hash: reference.content_hash.as_deref(),
            episode_ref_id: reference.episode_ref_id,
        })
        .collect();

    // Fact ids of the kept items written so far, by batch position: a reference
    // is resolved through the plan, never by counting survivors.
    let mut written: Vec<Option<i64>> = vec![None; capture.anchors.len()];
    let results = state
        .store
        .write_knowledge(|tx| {
            let mut results: Vec<(usize, i64, engine::knowledge::CaptureResult)> =
                Vec::with_capacity(plan.write_order.len());
            for &item in &plan.write_order {
                let anchor = &capture.anchors[item];
                let subject_node_id = match (anchor.node_id, anchor.node.as_deref()) {
                    (Some(node_id), _) => node_id,
                    (None, Some(name)) => knowledge::upsert_node(
                        tx,
                        &scope,
                        &NewNode {
                            node_id: None,
                            node_type: "topic",
                            canonical_name: name,
                            attributes_json: None,
                        },
                    )?
                    .node_id,
                    (None, None) => knowledge::upsert_node(
                        tx,
                        &scope,
                        &NewNode {
                            node_id: None,
                            node_type: "topic",
                            canonical_name: scope.project(),
                            attributes_json: None,
                        },
                    )?
                    .node_id,
                };
                let object = match &anchor.object {
                    OwnedObject::Node(node_id) => FactObject::Node(*node_id),
                    OwnedObject::NodeName(name) => FactObject::Node(
                        knowledge::upsert_node(
                            tx,
                            &scope,
                            &NewNode {
                                node_id: None,
                                node_type: "entity",
                                canonical_name: name,
                                attributes_json: None,
                            },
                        )?
                        .node_id,
                    ),
                    OwnedObject::Value(value) => FactObject::Value(value.as_str()),
                };
                // An intra-batch reference lands on the fact the target item
                // wrote, or it is dropped because that item was rejected — it is
                // never re-pointed at a surviving neighbour (HSI-013).
                let supersedes = match plan.supersedes[item] {
                    Some(SupersedeRef::Kept(target)) => written[target],
                    Some(SupersedeRef::Dropped(_)) | None => None,
                };
                let result = knowledge::capture_fact(
                    tx,
                    &scope,
                    &CuratedFact {
                        subject_node_id,
                        predicate: &anchor.predicate,
                        object,
                        fact_text: anchor.text.as_deref(),
                        confidence: 1.0,
                        evidence: evidence.clone(),
                        what: capture.what.as_deref(),
                        why: capture.why.as_deref(),
                        where_text: capture.where_text.as_deref(),
                        valid_from: None,
                        expires_at: capture.expires_at.as_deref(),
                        operation_id: capture.operation_id.as_deref(),
                        supersedes,
                    },
                )?;
                written[item] = Some(result.fact_id);
                results.push((item, subject_node_id, result));
            }
            Ok(results)
        })
        .map_err(knowledge_error)?;

    let created_count = results
        .iter()
        .filter(|(_, _, result)| result.created)
        .count();
    let items_total = plan.reviews.len();
    let items_kept = results.len();
    let facts: Vec<Value> = results
        .iter()
        .map(|(item, subject_node_id, result)| {
            // Reported per item so a caller can verify the reference rule
            // itself: "kept" carries the id it landed on, "dropped" says the
            // item it named was rejected.
            let supersedes = match plan.supersedes[*item] {
                Some(SupersedeRef::Kept(target)) => json!({
                    "anchor_index": target,
                    "fact_id": written[target],
                }),
                Some(SupersedeRef::Dropped(target)) => json!({
                    "anchor_index": target,
                    "dropped": true,
                }),
                None => Value::Null,
            };
            json!({
                "item_index": item,
                "fact_id": result.fact_id,
                "class": result.class.as_str(),
                "created": result.created,
                "lifecycle_state": result.lifecycle_state,
                "derived_freshness": result.derived_freshness,
                "occurrence_count": result.occurrence_count,
                "review_candidate_id": result.review_candidate_id,
                "ontology_review_ids": result.ontology_candidate_ids,
                "counts_written": usize::from(result.created),
                "dedup_outcome": dedup_outcome(result),
                "subject_node_id": subject_node_id,
                "supersedes": supersedes,
            })
        })
        .collect();
    let outcome = if results.is_empty() {
        "rejected".to_owned()
    } else if results.len() == 1 {
        dedup_outcome(&results[0].2).to_owned()
    } else if created_count > 0 {
        "created".to_owned()
    } else {
        "duplicate".to_owned()
    };
    // A batch whose every item was rejected writes nothing: the per-item fields
    // are null rather than a fact the caller would now believe in.
    let first = results.first();
    Ok(json!({
        "fact_id": first.map(|(_, _, result)| Value::from(result.fact_id)).unwrap_or(Value::Null),
        "class": first.map(|(_, _, result)| Value::from(result.class.as_str())).unwrap_or(Value::Null),
        "created": first.map(|(_, _, result)| Value::from(result.created)).unwrap_or(Value::Null),
        "lifecycle_state": first.map(|(_, _, result)| Value::from(result.lifecycle_state.clone())).unwrap_or(Value::Null),
        "derived_freshness": first.map(|(_, _, result)| Value::from(result.derived_freshness.clone())).unwrap_or(Value::Null),
        "occurrence_count": first.map(|(_, _, result)| Value::from(result.occurrence_count)).unwrap_or(Value::Null),
        "review_candidate_id": first.map(|(_, _, result)| Value::from(result.review_candidate_id)).unwrap_or(Value::Null),
        "ontology_review_ids": first.map(|(_, _, result)| Value::from(result.ontology_candidate_ids.clone())).unwrap_or(Value::Null),
        "counts_written": created_count,
        "dedup_outcome": outcome,
        "subject_node_id": first.map(|(_, subject, _)| Value::from(*subject)).unwrap_or(Value::Null),
        "items_total": items_total,
        "items_kept": items_kept,
        "items_rejected": items_total - items_kept,
        "facts": facts,
    }))
}

// ---------------------------------------------------------------------------
// POST /link
// ---------------------------------------------------------------------------

enum NodeRef {
    Id(i64),
    Name(String),
    /// A `mq_code_symbols.qualified_name` end (D-S1/D-S2).
    SymbolName(String),
}

/// Which reference family one bridge-end body key carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    /// The pre-existing `mq_nodes` id / canonical name forms.
    Node,
    /// One code symbol by qualified name.
    SymbolName,
}

/// Keys of the `from` end, in resolution order (D-S1: explicit id form, then
/// the name form, then the symbol form).
const FROM_REF_KEYS: &[(&str, RefKind)] = &[
    ("from_node", RefKind::Node),
    ("source_id", RefKind::Node),
    ("source_symbol", RefKind::SymbolName),
];

/// Keys of the `to` end, same order as [`FROM_REF_KEYS`].
const TO_REF_KEYS: &[(&str, RefKind)] = &[
    ("to_node", RefKind::Node),
    ("target_id", RefKind::Node),
    ("target_symbol", RefKind::SymbolName),
];

/// The retired shared symbol keys of commit 19de738.
///
/// One flat key fed both ends, so a body naming two symbols silently resolved
/// both ends to the same symbol and stored a self-edge instead of the requested
/// bridge. Removed in D-S1; a body carrying one is refused, never re-read.
const REMOVED_REF_KEYS: &[&str] = &["symbol", "symbol_id"];

/// Refuse the retired shared symbol keys, naming the per-end replacement.
fn reject_removed_ref_keys(body: &Value) -> Result<(), ApiError> {
    let present: Vec<String> = REMOVED_REF_KEYS
        .iter()
        .filter(|key| body.get(**key).is_some_and(|value| !value.is_null()))
        .map(|key| format!("\"{key}\""))
        .collect();
    if present.is_empty() {
        return Ok(());
    }
    Err(ApiError::BadRequest(format!(
        "link end {} is removed: use source_symbol or target_symbol",
        present.join(" and ")
    )))
}

fn node_ref(body: &Value, keys: &[(&str, RefKind)]) -> Result<NodeRef, ApiError> {
    for (key, kind) in keys {
        match (kind, body.get(*key)) {
            (_, None | Some(Value::Null)) => {}
            (RefKind::Node, Some(Value::Number(number))) => {
                if let Some(id) = number.as_i64() {
                    return Ok(NodeRef::Id(id));
                }
                return Err(ApiError::BadRequest(format!(
                    "{key} must be a node id or name, got {number}"
                )));
            }
            (RefKind::Node, Some(Value::String(name))) if !name.trim().is_empty() => {
                return Ok(NodeRef::Name(name.clone()));
            }
            (RefKind::Node, Some(other)) => {
                return Err(ApiError::BadRequest(format!(
                    "{key} must be a node id or a non-empty name, got {}",
                    describe_json(other)
                )));
            }
            (RefKind::SymbolName, Some(Value::String(name))) if !name.trim().is_empty() => {
                return Ok(NodeRef::SymbolName(name.clone()));
            }
            (RefKind::SymbolName, Some(other)) => {
                return Err(ApiError::BadRequest(format!(
                    "{key} must be a non-empty code symbol qualified name, got {}",
                    describe_json(other)
                )));
            }
        }
    }
    Err(ApiError::BadRequest(format!(
        "link needs {}",
        keys.iter().map(|(key, _)| *key).collect::<Vec<_>>().join(" or ")
    )))
}

/// The selected columns of one resolved code symbol (see [`CodeSymbol`]).
const CODE_SYMBOL_COLUMNS: &str = "s.id, s.file_id, s.kind, s.name, s.qualified_name, f.path";

/// One resolved `mq_code_symbols` row plus the path of its file.
struct CodeSymbol {
    id: i64,
    file_id: i64,
    kind: String,
    name: String,
    qualified_name: String,
    path: String,
}

fn read_code_symbol(row: &rusqlite::Row<'_>) -> rusqlite::Result<CodeSymbol> {
    Ok(CodeSymbol {
        id: row.get(0)?,
        file_id: row.get(1)?,
        kind: row.get(2)?,
        name: row.get(3)?,
        qualified_name: row.get(4)?,
        path: row.get(5)?,
    })
}

/// Look one code symbol up by qualified name inside `scope`.
///
/// A qualified name is the symbol's identity (`alpha` at the top level,
/// `Beta.run` for a member), so it is the only name a bridge end accepts.
/// Overloads legitimately share a qualified name, and the projection's identity
/// is that name, so every match would land on the same node row anyway: the
/// lowest id is the deterministic pick (never a guess between outcomes).
fn code_symbol_by_qualified_name(
    tx: &rusqlite::Connection,
    scope: &ScopeId,
    qualified_name: &str,
) -> Result<Option<CodeSymbol>, rusqlite::Error> {
    tx.query_row(
        &format!(
            "SELECT {CODE_SYMBOL_COLUMNS}
               FROM mq_code_symbols s JOIN mq_files f ON f.id = s.file_id
              WHERE s.scope_id = ?1 AND s.qualified_name = ?2
              ORDER BY s.id LIMIT 1"
        ),
        params![scope.to_string(), qualified_name],
        read_code_symbol,
    )
    .optional()
}

/// Project a resolved code symbol onto its `mq_nodes` row and return the id.
///
/// The frozen v1.1 projection: `node_type = 'code_symbol'`,
/// `canonical_name` = the qualified name (falling back to the bare name), and
/// `attributes_json` recording the symbol identity ("symbol_id", "file_id",
/// "kind", "path"). [`knowledge::upsert_node`] owns the identity precedence,
/// so projecting the same symbol twice reuses the row (idempotent) and a name
/// already stored as another node type is updated in place instead of
/// duplicated.
///
/// Lingering projections: re-indexing a symbol away (or deleting its file)
/// leaves this node row behind. That is accepted v1.1 behavior (D25: history is
/// never deleted); no sweep pass exists and none is built here.
fn project_code_symbol(
    tx: &rusqlite::Connection,
    scope: &ScopeId,
    symbol: &CodeSymbol,
) -> Result<i64, engine::knowledge::KnowledgeError> {
    let canonical_name = if symbol.qualified_name.trim().is_empty() {
        symbol.name.as_str()
    } else {
        symbol.qualified_name.as_str()
    };
    let attributes = json!({
        "symbol_id": symbol.id,
        "file_id": symbol.file_id,
        "kind": symbol.kind,
        "path": symbol.path,
    })
    .to_string();
    Ok(knowledge::upsert_node(
        tx,
        scope,
        &NewNode {
            node_id: None,
            node_type: "code_symbol",
            canonical_name,
            attributes_json: Some(&attributes),
        },
    )?
    .node_id)
}

fn resolve_link_node(
    tx: &rusqlite::Connection,
    scope: &ScopeId,
    scope_row: i64,
    node: &NodeRef,
) -> Result<i64, engine::knowledge::KnowledgeError> {
    match node {
        NodeRef::Name(name) => Ok(knowledge::upsert_node(
            tx,
            scope,
            &NewNode {
                node_id: None,
                node_type: "entity",
                canonical_name: name,
                attributes_json: None,
            },
        )?
        .node_id),
        NodeRef::Id(node_id) => {
            let stored: Option<i64> = tx
                .query_row(
                    "SELECT scope_id FROM mq_nodes WHERE id = ?1",
                    params![node_id],
                    |row| row.get(0),
                )
                .optional()?;
            match stored {
                None => Err(engine::knowledge::KnowledgeError::NodeNotFound(*node_id)),
                Some(row) if row != scope_row => {
                    Err(engine::knowledge::KnowledgeError::NodeNotInScope(*node_id))
                }
                Some(_) => Ok(*node_id),
            }
        }
        NodeRef::SymbolName(qualified_name) => {
            let symbol = code_symbol_by_qualified_name(tx, scope, qualified_name)?.ok_or_else(|| {
                engine::knowledge::KnowledgeError::CodeSymbolNotFound {
                    reference: format!("qualified name {qualified_name:?}"),
                }
            })?;
            project_code_symbol(tx, scope, &symbol)
        }
    }
}

fn link(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    reject_removed_ref_keys(&body)?;
    let scope = scope_for(request, Some(&body), state)?;
    let from = node_ref(&body, FROM_REF_KEYS)?;
    let to = node_ref(&body, TO_REF_KEYS)?;
    let kind = string_field(&body, "kind")
        .or_else(|| string_field(&body, "relation"))
        .ok_or_else(|| {
            ApiError::BadRequest(format!("link needs a kind, one of {BRIDGE_RELATIONS:?}"))
        })?;
    if !BRIDGE_RELATIONS.contains(&kind.as_str()) {
        return Err(ApiError::BadRequest(format!(
            "bridge kind {kind:?} is not in the frozen vocabulary {BRIDGE_RELATIONS:?}"
        )));
    }
    let note = string_field(&body, "note")
        .or_else(|| string_field(&body, "justification"))
        .unwrap_or_default();
    let attributes = json!({"note": note}).to_string();

    let value = state
        .store
        .write_knowledge(|tx| {
            let scope_row = engine::store::scope_bindings::ensure_scope(tx, &scope)?;
            let source_id = resolve_link_node(tx, &scope, scope_row, &from)?;
            let target_id = resolve_link_node(tx, &scope, scope_row, &to)?;
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO mq_edges
                     (scope_id, source_node_id, target_node_id, relation_type, fact_text,
                      attributes_json, provenance, confidence, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'curated', 1.0, 'active')",
                params![scope_row, source_id, target_id, kind, note, attributes],
            )?;
            let edge_id: i64 = tx.query_row(
                "SELECT id FROM mq_edges
                 WHERE source_node_id = ?1 AND target_node_id = ?2 AND relation_type = ?3",
                params![source_id, target_id, kind],
                |row| row.get(0),
            )?;
            Ok(json!({
                "edge_id": edge_id,
                "bridge_edges": 1,
                "created": inserted == 1,
                "from_node_id": source_id,
                "to_node_id": target_id,
                "kind": kind,
            }))
        })
        .map_err(knowledge_error)?;
    Ok(value)
}

// ---------------------------------------------------------------------------
// GET /search, /graph/query, /trace/{id}
// ---------------------------------------------------------------------------

fn requested_kinds(request: &Request) -> Result<Option<Vec<&'static str>>, ApiError> {
    let raw = request
        .query("kind")
        .or_else(|| request.query("kinds"));
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut kinds = Vec::new();
    for name in raw.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        match name.to_ascii_lowercase().as_str() {
            "fact" | "facts" => kinds.push("fact"),
            "node" | "nodes" => kinds.push("node"),
            "symbol" | "symbols" => kinds.push("symbol"),
            // T9 allows "edge" in its kind enum; the engine index has no edge
            // rows, so the filter is accepted and matches nothing.
            "edge" | "edges" => {}
            other => {
                return Err(ApiError::BadRequest(format!(
                    "unknown kind {other:?} (fact|node|symbol)"
                )));
            }
        }
    }
    Ok(Some(kinds))
}

fn search(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let started = Instant::now();
    let scope = scope_for(request, None, state)?;
    let term = request
        .query("q")
        .or_else(|| request.query("query"))
        .ok_or_else(|| {
            ApiError::BadRequest("q is required (the text to search for)".to_owned())
        })?
        .to_owned();
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;
    let max_rows = usizefield(
        request,
        &["max_rows", "limit"],
        query::consts::DEFAULT_MAX_ROWS,
    )?;
    let kinds = requested_kinds(request)?;
    let budget = Budget { max_bytes, max_rows };

    let report = state.store.write(|tx| {
        let scope_row = engine::store::scope_bindings::ensure_scope(tx, &scope)?;
        query::search(tx, scope_row, &budget, &term)
    })?;

    let mut rows: Vec<Value> = report
        .rows
        .iter()
        .filter(|hit| match &kinds {
            None => true,
            Some(kinds) => kinds.contains(&hit.key.kind.as_str()),
        })
        .map(|hit| {
            let label = hit.label.as_str();
            json!({
                "id": hit.key.id,
                "kind": hit.key.kind.as_str(),
                "kind_label": hit.key.kind.as_str(),
                "label": label,
                "preview": label,
                "title": label,
                "score": hit.score,
                // Engine previews are char-capped at PREVIEW_CHARS without a
                // marker; a full-width preview is reported as possibly cut.
                "truncated": label.chars().count() >= query::consts::PREVIEW_CHARS,
            })
        })
        .collect();

    // The engine measured its own row shape; the daemon's richer row shape is
    // re-trimmed here so the caller-visible payload stays inside the same
    // budget. Rows are dropped whole, never sliced.
    let mut truncated = report.truncated || rows.len() < report.rows.len();
    loop {
        let bytes = rows_bytes(&rows).unwrap_or(usize::MAX);
        if bytes <= max_bytes || rows.is_empty() {
            let row_count = rows.len();
            // Recorded after every store access finished: `record_metric` takes
            // the same writer mutex, so it must not run inside one.
            state.record_metric("search.duration_ms", started.elapsed().as_millis() as f64);
            state.record_metric("search.rows", row_count as f64);
            let value = json!({
                "rows": rows,
                "truncated": truncated,
                "bytes": bytes,
                // S1: what the delivered page cost in estimated tokens, so the
                // caller can tell "there is no more" from "it did not fit".
                // Additive to the D28-P5 byte/row ceiling above, never instead
                // of it; the engine is the one that spends the budget.
                "tokens": report.tokens,
                "max_bytes": max_bytes,
                "max_rows": max_rows,
            });
            // C1/S1: the searched scope's usage, measured on this payload.
            state.record_usage(&scope, UsageKind::Search, &value);
            return Ok(value);
        }
        rows.pop();
        truncated = true;
    }
}

/// Default page of a `kind=code` listing (D1).
const CODE_MAP_DEFAULT_LIMIT: usize = 100;

/// `GET /graph/query?kind=code&path=<prefix>` — the read side of the code graph
/// (D1/D2, unit D).
///
/// `kind=code` is a different question on the same endpoint (which symbols live
/// under this path?), so it is answered **instead of** the node lookup, before
/// any node resolution: a symbol listing over `mq_code_symbols` joined to its
/// `mq_files` row. The only filter this branch honors is the repo-relative path
/// **prefix** (`crates` or `crates/engine/src`); symbol name search is not
/// implemented, so a path-less request fails honestly (D3) rather than listing
/// the whole scope.
///
/// Determinism: the order is `path, start_line, name`, so two calls on the same
/// graph answer byte for byte. Bounds: `limit` caps the page (default 100, the
/// endpoint's D13 row cap applies) and the payload is re-trimmed to the D28-P5
/// byte budget by dropping rows whole — never slicing one.
fn code_map_listing(
    request: &Request,
    state: &DaemonState,
    scope: &ScopeId,
) -> Result<Value, ApiError> {
    // D3: symbol name search is not implemented, so the prefix is the only
    // filter this branch honors and a path-less request is refused by name. An
    // empty `path=` is no prefix at all — it would list the whole scope, which
    // is exactly what the rule refuses.
    let prefix = request
        .query("path")
        .filter(|path| !path.is_empty())
        .map(str::to_owned);
    let Some(prefix) = prefix else {
        return Err(ApiError::BadRequest(
            "kind=code needs a path prefix".to_owned(),
        ));
    };
    let limit = usizefield(request, &["limit"], CODE_MAP_DEFAULT_LIMIT)?
        .min(query::consts::GRAPH_ROW_CAP);
    let max_bytes = usizefield(request, &["max_bytes"], query::consts::DEFAULT_MAX_BYTES)?;

    // The code-graph tables key their scope by the canonical TEXT id (unlike
    // the knowledge tables' integer scope row), and this is a pure read: no
    // ensure_scope write, no mutation of the code data.
    let canonical = scope.to_string();
    // One row over `limit` is fetched to tell "exactly a full page" apart from
    // "there is more"; the prefix match is `substr`, so a `%` or `_` in the
    // caller's path stays a literal character instead of a LIKE wildcard.
    let rows: Vec<(i64, String, String, String, String, i64)> = state.store.with_connection(
        |conn| {
            let mut statement = conn.prepare(
                "SELECT s.id, s.name, s.qualified_name, s.kind, f.path, s.start_line
                   FROM mq_code_symbols s
                   JOIN mq_files f ON f.id = s.file_id
                  WHERE s.scope_id = ?1 AND substr(f.path, 1, length(?2)) = ?2
                  ORDER BY f.path ASC, s.start_line ASC, s.name ASC
                  LIMIT ?3",
            )?;
            let rows = statement.query_map(
                params![canonical, prefix, (limit + 1) as i64],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )?;
            rows.collect()
        },
    )?;

    let mut truncated = rows.len() > limit;
    let mut symbols: Vec<Value> = rows
        .into_iter()
        .take(limit)
        .map(|(id, name, qualified_name, kind, path, start_line)| {
            json!({
                "id": id,
                "name": name,
                "qualified_name": qualified_name,
                "kind": kind,
                "path": path,
                "start_line": start_line,
            })
        })
        .collect();

    // The richer row shape may exceed the caller's budget even when the engine
    // row cap did not: drop trailing rows whole until the page fits (D28-P5).
    while !symbols.is_empty() {
        let bytes = rows_bytes(&symbols).unwrap_or(usize::MAX);
        if bytes <= max_bytes {
            break;
        }
        symbols.pop();
        truncated = true;
    }

    let value = json!({
        "kind": "code",
        "root": state.root.to_string_lossy(),
        "path": prefix,
        "count": symbols.len(),
        "symbols": symbols,
        "truncated": truncated,
    });
    // C1/S1: `quipu_code_map` reads this endpoint, so its served reads accrue
    // under the endpoint's own kind, measured on the returned listing.
    state.record_usage(scope, UsageKind::GraphQuery, &value);
    Ok(value)
}

fn graph_query(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let scope = scope_for(request, None, state)?;
    // D1: `kind=code` asks the code graph for a symbol listing, so it is
    // answered before any node resolution (id, name and the depth bound below
    // belong to the knowledge walk, not to this branch).
    if request.query("kind") == Some("code") {
        return code_map_listing(request, state, &scope);
    }
    let requested_depth = match request.query("depth") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| ApiError::BadRequest(format!("depth must be an integer, got {raw:?}")))?,
        None => query::consts::GRAPH_MAX_DEPTH,
    };
    // D13 traversal bound: the daemon never accepts an unbounded depth.
    let depth = requested_depth.min(query::consts::GRAPH_MAX_DEPTH);
    let limit = usizefield(request, &["limit"], query::consts::GRAPH_ROW_CAP)?
        .min(query::consts::GRAPH_ROW_CAP);
    let node_id = intfield(request, &["node", "node_id"])?;
    let name = request.query("query").map(str::to_owned);
    if node_id.is_none() && name.is_none() {
        return Err(ApiError::BadRequest(
            "node (id) or query (node name) is required".to_owned(),
        ));
    }

    // Scope rows are created by the ensure helper (write channel); the graph
    // walk itself is a read on the same single-writer connection.
    let scope_row =
        state
            .store
            .write(|tx| engine::store::scope_bindings::ensure_scope(tx, &scope))?;
    let value = state.store.with_connection(|conn| {
        let resolved = match node_id {
            Some(id) => Some(id),
            None => {
                let normalized = knowledge::normalize_node_name(name.as_deref().unwrap_or_default());
                conn.query_row(
                    "SELECT id FROM mq_nodes
                     WHERE scope_id = ?1 AND normalized_name = ?2
                     ORDER BY id LIMIT 1",
                    params![scope_row, normalized],
                    |row| row.get(0),
                )
                .optional()?
            }
        };
        let Some(node_id) = resolved else {
            return Ok(None);
        };
        let neighbors = query::graph_neighbors(conn, scope_row, node_id, depth)?;
        let rows: Vec<Value> = neighbors
            .iter()
            .take(limit)
            .map(|hit| {
                json!({
                    "id": hit.node_id,
                    "node_id": hit.node_id,
                    "kind": "node",
                    "label": hit.label,
                    "depth": hit.depth,
                })
            })
            .collect();
        let truncated = neighbors.len() > rows.len();
        let bytes = rows_bytes(&rows).unwrap_or(0);
        Ok(Some(json!({
            "rows": rows,
            "node_id": node_id,
            "depth": depth,
            "requested_depth": requested_depth,
            "truncated": truncated,
            "bytes": bytes,
        })))
    })?;
    let value = value.ok_or_else(|| {
        ApiError::NotFound(format!(
            "node name {:?} not found in scope",
            name.unwrap_or_default()
        ))
    })?;
    // C1/S1: only a served walk accrues; a 404 above is not a served read.
    state.record_usage(&scope, UsageKind::GraphQuery, &value);
    Ok(value)
}

fn trace_fact(request: &Request, state: &DaemonState, raw_id: &str) -> Result<Value, ApiError> {
    let fact_id: i64 = raw_id
        .parse()
        .map_err(|_| ApiError::BadRequest(format!("trace id must be a fact id, got {raw_id:?}")))?;
    let scope = scope_for(request, None, state)?;
    let canonical = scope.to_string();
    // F4: a per-scope read. A fact id is global, so the scope is checked before
    // the report is built (a pure read — no scope row is created here): a fact of
    // another scope is `not found` for this one.
    let owner: Option<String> = state.store.with_connection(|conn| {
        conn.query_row(
            "SELECT s.scope_id FROM mq_facts f JOIN mq_scopes s ON s.id = f.scope_id
              WHERE f.id = ?1",
            params![fact_id],
            |row| row.get(0),
        )
        .optional()
    })?;
    if owner.as_deref() != Some(canonical.as_str()) {
        return Err(ApiError::NotFound(format!(
            "fact {fact_id} not found in scope {canonical}"
        )));
    }
    let report = match state
        .store
        .with_connection(|conn| trace::trace_fact(conn, fact_id))
    {
        Ok(report) => report,
        Err(engine::store::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)) => {
            return Err(ApiError::NotFound(format!("fact {fact_id} not found")));
        }
        Err(error) => return Err(error.into()),
    };
    let evidences: Vec<Value> = report
        .evidences
        .iter()
        .map(|line| {
            json!({
                "role": line.role,
                "source_type": line.source_type,
                "locator": line.locator,
                "excerpt_hash": line.excerpt_hash,
                "state": line.state.as_str(),
            })
        })
        .collect();
    let bridge: Vec<Value> = report
        .bridge
        .iter()
        .map(|line| {
            json!({
                "edge_id": line.edge_id,
                "kind": line.kind,
                "source_node_id": line.source_node_id,
                "target_node_id": line.target_node_id,
                "provenance": line.provenance,
                "invalidated": line.invalidated,
            })
        })
        .collect();
    let provenance = json!({
        "entries": report
            .provenance
            .entries
            .iter()
            .map(|entry| json!({
                "source_id": entry.source_id,
                "uri": entry.uri,
                "tokens": entry.tokens,
            }))
            .collect::<Vec<Value>>(),
        "omitted": report.provenance.omitted,
        "missing": report.provenance.missing,
        "tokens": report.provenance.tokens,
        "truncated": report.provenance.truncated,
    });
    let value = json!({
        "fact_id": report.fact_id,
        "predicate": report.predicate,
        "fact_text": report.fact_text,
        "lifecycle_state": report.lifecycle_state,
        "derived_freshness": report.derived_freshness,
        "expires_at": report.expires_at,
        "superseded_by": report.superseded_by,
        "recorded_at": report.recorded_at,
        "attributes_json": report.attributes_json,
        "evidences": evidences,
        "bridge": bridge,
        // S2: the budgeted provenance map, mirroring the engine's three states
        // apart (resolved / did not fit / does not exist) plus its own cost.
        "provenance": provenance,
        "verdict": report.verdict.as_str(),
        "reason": report.reason,
    });
    // C1/S1: the trace a caller received is a served read of this scope; the
    // `not found` paths above returned early and accrued nothing.
    state.record_usage(&scope, UsageKind::Trace, &value);
    Ok(value)
}

// ---------------------------------------------------------------------------
// POST /sync, /jobs/run
// ---------------------------------------------------------------------------

/// Resolve the scope one `/sync` request syncs into (F3).
///
/// An explicit `scope` is the caller's choice and always wins, `root` or not.
/// Without one, a named `root` is resolved through the engine resolver
/// (config binding, then git anchor, then auto scope), so a project under a
/// `~/.mnemora/config.toml` binding or a git root is synced into its canonical
/// scope. A request that names neither keeps the daemon's own canonical scope,
/// which is what makes a v1 `/sync` byte-compatible.
fn sync_scope(request: &Request, body: &Value, state: &DaemonState) -> Result<ScopeId, ApiError> {
    if let Some(raw) = named_scope(request, Some(body)) {
        return parse_scope(&raw);
    }
    let Some(raw_root) = body.get("root").and_then(Value::as_str) else {
        return Ok(state.scope.clone());
    };
    // The same loader `mnemora run` uses at startup (`ConfigBindings::load()`
    // reads `$HOME/.mnemora/config.toml`): the daemon keeps no second copy, and
    // one root resolution reads it once.
    engine::scope::resolve(
        Path::new(raw_root),
        &engine::scope::ConfigBindings::load(),
        None,
    )
    .map_err(|error| {
        ApiError::BadRequest(format!(
            "cannot resolve the scope of sync root {raw_root:?}: {error}"
        ))
    })
}

fn sync(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = sync_scope(request, &body, state)?;
    let root = match body.get("root").and_then(Value::as_str) {
        Some(root) => PathBuf::from(root),
        None => state.root.clone(),
    };
    let mode = string_field(&body, "mode").unwrap_or_else(|| "incremental".to_owned());
    let paths = sync_paths(&body)?;
    pipeline::run_sync(state, &scope, &root, &mode, paths.as_deref())
}

/// The `paths` filter of one `/sync` request, normalized, or `None` when the
/// body carries no filter (a missing key and an empty array are the same
/// request: today's whole-repo sync).
///
/// Path hygiene fails closed, because a prefix is matched literally against the
/// repo-relative paths the scan reports: an entry with a `..` segment and an
/// empty entry are `400`s that name the entry, and a leading `/` is stripped
/// (the chosen behavior: `"/crates/x"` means `"crates/x"`, never a path outside
/// the served root).
fn sync_paths(body: &Value) -> Result<Option<Vec<String>>, ApiError> {
    let Some(value) = body.get("paths") else {
        return Ok(None);
    };
    let Some(entries) = value.as_array() else {
        return Err(ApiError::BadRequest(format!(
            "paths must be a JSON array of repo-relative strings, got {}",
            describe_json(value)
        )));
    };
    if entries.is_empty() {
        return Ok(None);
    }
    let mut paths = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(raw) = entry.as_str() else {
            return Err(ApiError::BadRequest(format!(
                "paths entry {entry} is not a string"
            )));
        };
        // Absolute-looking entries are normalized by stripping the leading
        // slash, so a filter can only ever name a path inside the served root.
        let path = raw.trim_start_matches('/');
        if path.is_empty() {
            return Err(ApiError::BadRequest(format!(
                "paths entry \"{raw}\" is empty"
            )));
        }
        if path.split('/').any(|segment| segment == "..") {
            return Err(ApiError::BadRequest(format!(
                "paths entry \"{raw}\" contains a .. segment"
            )));
        }
        paths.push(path.to_owned());
    }
    Ok(Some(paths))
}

fn jobs_run(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    pipeline::run_next_job(state, &scope, &body)
}

// ---------------------------------------------------------------------------
// POST /review (typed candidates + T9 lifecycle routing)
// ---------------------------------------------------------------------------

/// The review list's `status` filter (R3/S11): `pending` when the body names
/// none, so a filter-less list stays today's queue byte for byte. A value
/// outside the four stored `mq_review_candidates.status` values is a `400`
/// naming it and the options.
fn requested_status(body: &Value) -> Result<String, ApiError> {
    let Some(raw) = string_field(body, "status") else {
        return Ok("pending".to_owned());
    };
    if matches!(
        raw.as_str(),
        "pending" | "approved" | "rejected" | "dismissed"
    ) {
        return Ok(raw);
    }
    Err(ApiError::BadRequest(format!(
        "unknown status {raw:?} (pending|approved|rejected|dismissed)"
    )))
}

fn review(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    let kind = string_field(&body, "kind");
    let action = string_field(&body, "action");
    let decision = string_field(&body, "decision").or_else(|| action.clone());
    let candidate_id = body
        .get("id")
        .and_then(Value::as_i64)
        .or_else(|| body.get("candidate_id").and_then(Value::as_i64));
    let fact_id = body.get("fact_id").and_then(Value::as_i64);

    if kind.as_deref() == Some("lifecycle")
        || (fact_id.is_some()
            && matches!(
                action.as_deref(),
                Some("expire" | "revalidate" | "supersede")
            ))
    {
        return lifecycle(
            state,
            &scope,
            fact_id,
            action.as_deref(),
            body.get("superseded_by").and_then(Value::as_i64),
            body.get("note").and_then(Value::as_str),
        );
    }

    if let Some(id) = candidate_id {
        let decision = decision.ok_or_else(|| {
            ApiError::BadRequest(
                "decision (approve|reject|dismiss) or action (accept|reject) is required"
                    .to_owned(),
            )
        })?;
        let mapped = match decision.as_str() {
            "approve" | "accept" => Decision::Approve,
            "reject" => Decision::Reject,
            "dismiss" => Decision::Dismiss,
            other => {
                return Err(ApiError::BadRequest(format!(
                    "unknown decision {other:?} (approve|reject|dismiss)"
                )));
            }
        };
        let decided_by = string_field(&body, "decided_by").unwrap_or_else(|| "reviewer".to_owned());
        let canonical = scope.to_string();
        let owner: Option<(String, String)> = state.store.with_connection(|conn| {
            conn.query_row(
                "SELECT scope_id, kind FROM mq_review_candidates WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
        })?;
        if owner.as_ref().map(|(owner, _)| owner.as_str()) != Some(canonical.as_str()) {
            return Err(ApiError::NotFound(format!(
                "review candidate {id} not found in this scope"
            )));
        }
        // S6 (round v1.8.0): accepting an ontology proposal DECLARES the term —
        // or, with `synonym_of`, records it as a declared synonym of an existing
        // one (D15: the human decides which). Every other kind keeps the shared
        // decision path untouched.
        let is_ontology = owner
            .as_ref()
            .is_some_and(|(_, kind)| kind == "ontology_term");
        let synonym_of = string_field(&body, "synonym_of");
        let candidate = if is_ontology {
            state
                .store
                .write_ontology(|tx| {
                    engine::ontology::decide(
                        tx,
                        id,
                        mapped,
                        &decided_by,
                        synonym_of.as_deref(),
                    )
                })
                .map_err(ontology_error)?
        } else {
            state
                .store
                .write(|tx| {
                    engine::store::freshness::decide_candidate(tx, id, mapped, &decided_by)
                })?
        };
        return Ok(json!({
            "reviewed": 1,
            "candidate": candidate_json(&candidate),
        }));
    }

    // List the queue (optionally filtered by kind and status). This is the T9
    // panel/gateway shape; a typed kind other than "lifecycle" is accepted.
    // `status` defaults to `pending`, which is the queue a reviewer works
    // through; naming a decided status shows those past decisions instead
    // (R3/S11), and kind+status AND.
    let status = requested_status(&body)?;
    let canonical = scope.to_string();
    let candidates: Vec<Value> = state.store.with_connection(|conn| {
        let mut statement = conn.prepare(
            "SELECT id, kind, status, provenance, payload_json, proposed_a, proposed_b,
                    reason, created_at, decided_at, decided_by
             FROM mq_review_candidates
             WHERE scope_id = ?1 AND status = ?2
               AND (?3 IS NULL OR kind = ?3)
             ORDER BY id",
        )?;
        let rows = statement
            .query_map(params![canonical, status, kind], |row| {
                let proposed_a: Option<String> = row.get(5)?;
                let reason: Option<String> = row.get(7)?;
                let kind: String = row.get(1)?;
                let label = proposed_a.clone().or_else(|| reason.clone()).unwrap_or_else(|| kind.clone());
                Ok(json!({
                    "id": row.get::<_, i64>(0)?,
                    "kind": kind,
                    "status": row.get::<_, String>(2)?,
                    "provenance": row.get::<_, String>(3)?,
                    "payload_json": row.get::<_, String>(4)?,
                    "proposed_a": proposed_a,
                    "proposed_b": row.get::<_, Option<String>>(6)?,
                    "reason": reason,
                    "created_at": row.get::<_, String>(8)?,
                    "decided_at": row.get::<_, Option<String>>(9)?,
                    "decided_by": row.get::<_, Option<String>>(10)?,
                    "label": label,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let value = json!({
        "reviewed": 0,
        "candidates": candidates,
        "rows": candidates,
    });
    // C1/S1: listing the queue is `quipu_review`'s read side, so it accrues as a
    // served read; the decision and lifecycle branches above are writes and
    // return before here.
    state.record_usage(&scope, UsageKind::Review, &value);
    Ok(value)
}

fn candidate_json(candidate: &engine::store::freshness::ReviewCandidate) -> Value {
    json!({
        "id": candidate.id,
        "kind": candidate.kind,
        "status": candidate.status,
        "provenance": candidate.provenance,
        "payload_json": candidate.payload_json,
        "decided_at": candidate.decided_at,
        "decided_by": candidate.decided_by,
        "label": candidate.kind,
    })
}

/// Lifecycle transitions (T9 `quipu_lifecycle` rides `POST /review
/// kind=lifecycle`). The engine exposes no public lifecycle writer yet, so the
/// daemon issues the minimal UPDATE through [`Store::write`] — the same
/// `BEGIN IMMEDIATE` single-writer channel, keeping the D18 invariant and the
/// D25 rule that a transition flags history and never deletes it.
fn lifecycle(
    state: &DaemonState,
    scope: &ScopeId,
    fact_id: Option<i64>,
    action: Option<&str>,
    superseded_by: Option<i64>,
    note: Option<&str>,
) -> Result<Value, ApiError> {
    let fact_id = fact_id.ok_or_else(|| {
        ApiError::BadRequest("lifecycle needs fact_id (the id a capture returned)".to_owned())
    })?;
    let action = action
        .filter(|action| {
            matches!(
                *action,
                "expire" | "revalidate" | "supersede" | "archive" | "restore"
            )
        })
        .ok_or_else(|| {
            ApiError::BadRequest(
                "lifecycle needs action expire|revalidate|supersede|archive|restore".to_owned(),
            )
        })?
        .to_owned();
    if action == "supersede" && superseded_by.is_none() {
        return Err(ApiError::BadRequest(
            "supersede needs superseded_by (the replacement fact id)".to_owned(),
        ));
    }
    let target = scope.clone();
    // S2/S4: the cold archive is engine-owned (one move, one revert, both in
    // the caller's transaction), so the daemon only routes the action. Our D25
    // ordering is kept: a fact is invalidated first (the verdict stays readable
    // through /trace) and archiving is the reversible storage move that follows.
    if matches!(action.as_str(), "archive" | "restore") {
        let reason = note.unwrap_or("lifecycle").to_owned();
        let archived = action == "archive";
        let outcome = if archived {
            state
                .store
                .write_archive(|tx| {
                    engine::store::archive::archive_fact(tx, &target, fact_id, &reason)
                })
                .map(|archived| {
                    json!({
                        "fact_id": archived.fact_id,
                        "action": action,
                        "archived": true,
                        "lifecycle_state": archived.lifecycle_state,
                        "evidence_rows": archived.evidence_rows,
                        "access_rows": archived.access_rows,
                        "archived_at": archived.archived_at,
                        "archive_reason": archived.archive_reason,
                    })
                })
        } else {
            state
                .store
                .write_archive(|tx| engine::store::archive::restore_fact(tx, &target, fact_id))
                .map(|restored| {
                    json!({
                        "fact_id": restored.fact_id,
                        "action": action,
                        "archived": false,
                        "lifecycle_state": restored.lifecycle_state,
                        "evidence_rows": restored.evidence_rows,
                        "access_rows": restored.access_rows,
                    })
                })
        };
        return match outcome {
            Ok(fact) => Ok(json!({"reviewed": 1, "fact": fact})),
            Err(error) => Err(archive_error(error)),
        };
    }
    let value = state.store.write(|tx| {
        let scope_row = engine::store::scope_bindings::ensure_scope(tx, &target)?;
        let stored_scope: Option<i64> = tx
            .query_row(
                "SELECT scope_id FROM mq_facts WHERE id = ?1",
                params![fact_id],
                |row| row.get(0),
            )
            .optional()?;
        match stored_scope {
            None => return Err(rusqlite::Error::QueryReturnedNoRows),
            Some(row) if row != scope_row => return Err(rusqlite::Error::QueryReturnedNoRows),
            Some(_) => {}
        }
        match action.as_str() {
            "expire" => {
                tx.execute(
                    "UPDATE mq_facts
                     SET derived_freshness = 'expired',
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1",
                    params![fact_id],
                )?;
            }
            "revalidate" => {
                tx.execute(
                    "UPDATE mq_facts
                     SET derived_freshness = 'active',
                         lifecycle_state = CASE
                             WHEN lifecycle_state = 'superseded' THEN lifecycle_state
                             ELSE 'validated'
                         END,
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1",
                    params![fact_id],
                )?;
            }
            _ => {
                let replacement = superseded_by.expect("validated before the transaction");
                let replacement_scope: Option<i64> = tx
                    .query_row(
                        "SELECT scope_id FROM mq_facts WHERE id = ?1",
                        params![replacement],
                        |row| row.get(0),
                    )
                    .optional()?;
                if replacement_scope != Some(scope_row) {
                    return Err(rusqlite::Error::QueryReturnedNoRows);
                }
                tx.execute(
                    "UPDATE mq_facts
                     SET lifecycle_state = 'superseded',
                         superseded_by = ?2,
                         invalidated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                         updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                     WHERE id = ?1",
                    params![fact_id, replacement],
                )?;
            }
        }
        let (lifecycle_state, derived_freshness): (String, String) = tx.query_row(
            "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
            params![fact_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(json!({
            "fact_id": fact_id,
            "action": action,
            "lifecycle_state": lifecycle_state,
            "derived_freshness": derived_freshness,
            "note": note,
        }))
    });
    match value {
        Ok(value) => Ok(json!({"reviewed": 1, "fact": value})),
        Err(engine::store::StoreError::Sqlite(rusqlite::Error::QueryReturnedNoRows)) => {
            Err(ApiError::NotFound(format!("fact {fact_id} not found in this scope")))
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_store() -> (tempfile::TempDir, Store, ScopeId, PathBuf) {
        let dir = tempfile::tempdir().expect("system temp dir");
        let path = dir.path().join("mnemora.db");
        let store = Store::open(&path).expect("open the fixture store");
        let scope = ScopeId::from_identity("doctor-fixture", "/tmp/doctor-fixture");
        store
            .write(|tx| engine::store::scope_bindings::ensure_scope(tx, &scope))
            .expect("ensure the scope row");
        (dir, store, scope, path)
    }

    /// `/doctor` rule: a healthy store reports `ok` on the store and host
    /// checks, and the two data-shaped warnings only fire when the data they
    /// describe is actually there (orphan refs, stuck jobs).
    #[test]
    fn doctor_checks_warn_only_on_the_data_they_describe() {
        let (_dir, store, scope, db_path) = fixture_store();
        let canonical = scope.to_string();

        assert_eq!(db_integrity_check(&store).status, "ok");
        assert_eq!(migrations_check(&store).status, "ok");
        assert_eq!(stale_lock_check(&db_path).status, "ok");
        assert_eq!(orphan_refs_check(&store, &scope).status, "ok");
        assert_eq!(stuck_jobs_check(&store, &canonical).status, "ok");
        assert_eq!(changelog_check(&store, &scope).status, "ok");

        // An episode ref no surviving fact cites: the observable orphan shape.
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_episode_refs
                         (scope_id, engram_observation_id, engram_sync_id, engram_project)
                     VALUES (?1, 1, 'sync-1', 'fixture')",
                    params![canonical],
                )
            })
            .expect("seed an uncited episode ref");
        let orphans = orphan_refs_check(&store, &scope);
        assert_eq!(orphans.status, "warn", "{orphans:?}");
        assert!(orphans.detail.contains('1'), "{}", orphans.detail);

        // A job stuck in `running` past the window.
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_sync_jobs
                         (scope_id, job_kind, payload_json, status, started_at)
                     VALUES (?1, 'evidence_fetch', '{}', 'running',
                             strftime('%Y-%m-%dT%H:%M:%fZ','now','-20 minutes'))",
                    params![canonical],
                )
            })
            .expect("seed a stuck job");
        let stuck = stuck_jobs_check(&store, &canonical);
        assert_eq!(stuck.status, "warn", "{stuck:?}");
        assert!(stuck.detail.contains('1'), "{}", stuck.detail);

        // Close that job, then a fresh `running` one is not stuck yet.
        store
            .write(|tx| tx.execute("UPDATE mq_sync_jobs SET status = 'failed'", []))
            .expect("close the stuck job");
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_sync_jobs
                         (scope_id, job_kind, payload_json, status, started_at)
                     VALUES (?1, 'evidence_fetch', '{}', 'running',
                             strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                    params![canonical],
                )
            })
            .expect("seed a fresh running job");
        assert_eq!(stuck_jobs_check(&store, &canonical).status, "ok");

        // The whole payload stays `ok: true`: warnings never fail the report.
        let payload = doctor_report(&DoctorContext {
            store: &store,
            db_path: &db_path,
            scope: &scope,
            engram_base_url: "http://127.0.0.1:1",
            context7_base_url: "https://context7.com/api",
        });
        assert_eq!(payload["ok"], Value::Bool(true), "{payload}");
        let checks = payload["checks"].as_array().expect("checks");
        assert_eq!(checks.len(), 9, "{payload}");
        let summary = format_doctor(&payload);
        assert!(summary.starts_with("doctor: ok"), "{summary}");
        assert!(summary.contains("warn  orphan_refs"), "{summary}");
        assert!(summary.contains("ok    stuck_jobs"), "{summary}");
        // An unreachable optional dependency is a warning, never a failure.
        let engram = checks
            .iter()
            .find(|check| check["name"] == "engram")
            .expect("engram check")
            .clone();
        assert_ne!(engram["status"], "fail", "{engram}");
    }

    /// S4 rule (round `release-notes-ingestion`): `changelog_parse` reports the
    /// last release-notes parse as one row in the existing per-stage convention —
    /// `ok` before anything was ingested and for a clean parse (file, versions,
    /// hash), `warn` when the recorded run failed to read its file.
    #[test]
    fn changelog_parse_reports_the_last_file_versions_and_error() {
        let (_dir, store, scope, _db_path) = fixture_store();

        let idle = changelog_check(&store, &scope);
        assert_eq!(idle.status, "ok", "{idle:?}");
        assert!(
            idle.detail.contains("no release-notes file"),
            "{}",
            idle.detail
        );

        store
            .write(|tx| {
                crate::pipeline::write_changelog_status(
                    tx,
                    &scope,
                    &crate::pipeline::ChangelogStatus {
                        files_seen: 1,
                        versions_found: 3,
                        drift_candidates: 1,
                        path: Some("CHANGELOG.md".to_owned()),
                        content_hash: Some("abc123".to_owned()),
                        error: None,
                    },
                )
            })
            .expect("record a clean parse");
        let parsed = changelog_check(&store, &scope);
        assert_eq!(parsed.status, "ok", "{parsed:?}");
        assert!(parsed.detail.contains("CHANGELOG.md"), "{}", parsed.detail);
        assert!(parsed.detail.contains("3 version"), "{}", parsed.detail);
        assert!(parsed.detail.contains("abc123"), "{}", parsed.detail);

        store
            .write(|tx| {
                crate::pipeline::write_changelog_status(
                    tx,
                    &scope,
                    &crate::pipeline::ChangelogStatus {
                        files_seen: 1,
                        versions_found: 0,
                        drift_candidates: 0,
                        path: Some("RELEASES".to_owned()),
                        content_hash: None,
                        error: Some("RELEASES: permission denied".to_owned()),
                    },
                )
            })
            .expect("record a failed parse");
        let failed = changelog_check(&store, &scope);
        assert_eq!(failed.status, "warn", "{failed:?}");
        assert!(failed.detail.contains("permission denied"), "{}", failed.detail);
    }

    /// The store lives at `<data>/mnemora.db` in this fixture; `/doctor` reads
    /// the migrate lock next to it.
    #[test]
    fn stale_lock_warns_and_a_live_looking_lock_does_not() {
        let dir = tempfile::tempdir().expect("system temp dir");
        let db_path = dir.path().join("mnemora.db");
        let lock = engine::store::migrate_lock_path(&db_path);

        assert_eq!(stale_lock_check(&db_path).status, "ok");
        std::fs::write(&lock, "1 0\n").expect("seed a stale lock");
        let stale = stale_lock_check(&db_path);
        assert_eq!(stale.status, "warn", "{stale:?}");
        assert!(stale.detail.contains("migrate.lock"), "{}", stale.detail);
    }
}
