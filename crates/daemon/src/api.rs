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
//! - search rows carry both the engine shape (`kind`, `id`, `label`, `score`)
//!   and the handoff aliases (`kind_label`, `title`, `preview`, `truncated`);
//! - scope: this daemon serves exactly one canonical scope (resolved at
//!   startup). A request may pass that same scope or omit it; any other scope
//!   is a `400` (multi-scope serving is outside v1 — fail closed, D10/D15).
//!
//! Concurrency: all handlers share one [`engine::Store`], whose single
//! `BEGIN IMMEDIATE` writer connection serializes every write (D18
//! single-writer). `/search` in particular runs inside `Store::write` because
//! the ACT-R access bookkeeping is a write.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use engine::engram_reader::ReaderConfig;
use engine::knowledge::{
    self, ConflictClass, CuratedFact, EvidenceRef, FactObject, NewNode,
};
use engine::query::{self, Budget};
use engine::scope::ScopeId;
use engine::store::Store;
use engine::store::freshness::Decision;
use engine::trace;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::Logger;
use crate::http::{Request, Response};
use crate::pipeline;

/// Frozen bridge vocabulary (D4; the sole author is `quipu_link`).
const BRIDGE_RELATIONS: &[&str] = &["justifies", "affects", "implemented_as", "observed_in"];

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

    fn message(&self) -> &str {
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
        | KnowledgeError::EpisodeRefNotInScope(_) => ApiError::BadRequest(message),
    }
}

pub fn route(request: &Request, state: &DaemonState) -> Response {
    let result = match request.path.as_str() {
        "/health" => method(request, "GET").and_then(|()| health(state)),
        "/summary" => method(request, "GET").and_then(|()| summary(state)),
        "/capture" => method(request, "POST").and_then(|()| capture(request, state)),
        "/link" => method(request, "POST").and_then(|()| link(request, state)),
        "/search" => method(request, "GET").and_then(|()| search(request, state)),
        "/graph/query" => method(request, "GET").and_then(|()| graph_query(request, state)),
        "/sync" => method(request, "POST").and_then(|()| sync(request, state)),
        "/review" => method(request, "POST").and_then(|()| review(request, state)),
        "/status" => method(request, "GET").and_then(|()| status(state)),
        "/jobs/run" => method(request, "POST").and_then(|()| jobs_run(request, state)),
        path if path.starts_with("/trace/") => method(request, "GET")
            .and_then(|()| trace_fact(state, path.trim_start_matches("/trace/"))),
        other => Err(ApiError::NotFound(format!("unknown endpoint {other}"))),
    };
    match result {
        Ok(value) => Response::ok(value),
        Err(error) => error.into_response(),
    }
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

/// Resolve the request scope. One daemon = one canonical scope (fail closed).
fn scope_for(
    request: &Request,
    body: Option<&Value>,
    state: &DaemonState,
) -> Result<ScopeId, ApiError> {
    let requested = request
        .query("scope")
        .map(str::to_owned)
        .or_else(|| body.and_then(|body| body.get("scope")).and_then(Value::as_str).map(str::to_owned));
    match requested {
        None => Ok(state.scope.clone()),
        Some(scope) if scope == state.scope.to_string() => Ok(state.scope.clone()),
        Some(scope) => Err(ApiError::BadRequest(format!(
            "this daemon serves scope {} only (requested {scope:?}); multi-scope serving is outside v1",
            state.scope
        ))),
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

fn summary(state: &DaemonState) -> Result<Value, ApiError> {
    // Aggregation semantics (documented so the widget contract is inspectable):
    // - `facts_unvalidated` = candidate/disputed/at_review lifecycle rows;
    // - `stale_count` = facts whose derived freshness is not `active`;
    // - `by_lang` = indexed files per language (`mq_files.language`);
    // - `last_sync.delta` = files whose drift is not `current` (D13 fileDrift);
    // - `last_sync.age_seconds` is computed by SQLite from `last_sync.ts`.
    let scope = state.scope.clone();
    let canonical = scope.to_string();
    let value = state.store.write(|tx| {
        let scope_row = engine::store::scope_bindings::ensure_scope(tx, &scope)?;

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

        Ok(json!({
            "scope": canonical,
            "totals": {
                // T12 aggregate names.
                "facts_total": facts_total,
                "facts_unvalidated": facts_unvalidated,
                "symbols_total": symbols_total,
                "by_lang": by_lang,
                "stale_count": stale_count,
                "pending_review": pending_review,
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
        }))
    })?;
    Ok(value)
}

fn status(state: &DaemonState) -> Result<Value, ApiError> {
    let canonical = state.scope.to_string();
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
    Ok(json!({
        "ok": true,
        "daemon": "mnemora",
        "version": env!("CARGO_PKG_VERSION"),
        "db_path": state.db_path.to_string_lossy(),
        "scope": canonical,
        "healthy": true,
        "port": state.port,
        "uptime": state.started.elapsed().as_secs(),
        "migrations_applied": schema_version,
        "jobs": {"queued": queued, "running": running, "failed": failed},
        "engram": {"last_run_at": last_run_at},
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
}

struct CaptureRequest {
    what: Option<String>,
    why: Option<String>,
    where_text: Option<String>,
    expires_at: Option<String>,
    operation_id: Option<String>,
    evidence: Vec<OwnedEvidence>,
    anchors: Vec<OwnedAnchor>,
}

fn parse_object(value: &Value) -> Result<OwnedObject, ApiError> {
    match value {
        Value::String(text) => Ok(OwnedObject::Value(text.clone())),
        Value::Number(number) => number
            .as_i64()
            .filter(|id| *id > 0)
            .map(OwnedObject::Node)
            .ok_or_else(|| ApiError::BadRequest("numeric objects must be positive node ids".to_owned())),
        Value::Object(map) => {
            if let Some(id) = map.get("node_id").and_then(Value::as_i64) {
                return Ok(OwnedObject::Node(id));
            }
            if let Some(name) = map.get("node").and_then(Value::as_str) {
                return Ok(OwnedObject::NodeName(name.to_owned()));
            }
            Err(ApiError::BadRequest(
                "object needs a string value, a node id, or {\"node_id\":N}/{\"node\":\"name\"}"
                    .to_owned(),
            ))
        }
        _ => Err(ApiError::BadRequest(
            "object needs a string value or a node reference".to_owned(),
        )),
    }
}

fn parse_anchor(item: &Value) -> Result<OwnedAnchor, ApiError> {
    let object = item
        .get("object")
        .ok_or_else(|| ApiError::BadRequest("anchor needs an object".to_owned()))?;
    let predicate = item
        .get("predicate")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|predicate| !predicate.is_empty())
        .ok_or_else(|| ApiError::BadRequest("anchor needs a predicate".to_owned()))?;
    let node_id = item
        .get("node_id")
        .and_then(Value::as_i64)
        .or_else(|| item.get("node").and_then(Value::as_i64));
    let node = item
        .get("node")
        .and_then(Value::as_str)
        .or_else(|| item.get("subject").and_then(Value::as_str))
        .map(str::to_owned);
    Ok(OwnedAnchor {
        node_id,
        node,
        predicate: predicate.to_owned(),
        object: parse_object(object)?,
        text: item.get("text").and_then(Value::as_str).map(str::to_owned),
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
                .ok_or_else(|| ApiError::BadRequest("evidence object needs a uri".to_owned()))?;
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
        _ => Err(ApiError::BadRequest(
            "evidence entries are strings or {source_type, uri, locator?, excerpt?, content_hash?}"
                .to_owned(),
        )),
    }
}

fn parse_capture(body: &Value) -> Result<CaptureRequest, ApiError> {
    let evidence = match body.get("evidence") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(parse_evidence)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(ApiError::BadRequest(
                "evidence must be an array".to_owned(),
            ));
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
        Some(_) => return Err(ApiError::BadRequest("anchors must be an array".to_owned())),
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
    })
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

    let results = state
        .store
        .write_knowledge(|tx| {
            let mut results = Vec::with_capacity(capture.anchors.len());
            for anchor in &capture.anchors {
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
                        supersedes: None,
                    },
                )?;
                results.push((result, subject_node_id));
            }
            Ok(results)
        })
        .map_err(knowledge_error)?;

    let created_count = results.iter().filter(|(result, _)| result.created).count();
    let (first, first_subject) = results
        .first()
        .expect("parse_capture always yields at least one anchor");
    let facts: Vec<Value> = results
        .iter()
        .map(|(result, subject_node_id)| {
            json!({
                "fact_id": result.fact_id,
                "class": result.class.as_str(),
                "created": result.created,
                "lifecycle_state": result.lifecycle_state,
                "derived_freshness": result.derived_freshness,
                "occurrence_count": result.occurrence_count,
                "review_candidate_id": result.review_candidate_id,
                "counts_written": usize::from(result.created),
                "dedup_outcome": dedup_outcome(result),
                "subject_node_id": subject_node_id,
            })
        })
        .collect();
    let outcome = if results.len() == 1 {
        dedup_outcome(first).to_owned()
    } else if created_count > 0 {
        "created".to_owned()
    } else {
        "duplicate".to_owned()
    };
    Ok(json!({
        "fact_id": first.fact_id,
        "class": first.class.as_str(),
        "created": first.created,
        "lifecycle_state": first.lifecycle_state,
        "derived_freshness": first.derived_freshness,
        "occurrence_count": first.occurrence_count,
        "review_candidate_id": first.review_candidate_id,
        "counts_written": created_count,
        "dedup_outcome": outcome,
        "subject_node_id": first_subject,
        "facts": facts,
    }))
}

// ---------------------------------------------------------------------------
// POST /link
// ---------------------------------------------------------------------------

enum NodeRef {
    Id(i64),
    Name(String),
}

fn node_ref(body: &Value, keys: &[&str]) -> Result<NodeRef, ApiError> {
    for key in keys {
        match body.get(*key) {
            None | Some(Value::Null) => {}
            Some(Value::Number(number)) => {
                if let Some(id) = number.as_i64() {
                    return Ok(NodeRef::Id(id));
                }
                return Err(ApiError::BadRequest(format!("{key} must be a node id or name")));
            }
            Some(Value::String(name)) if !name.trim().is_empty() => {
                return Ok(NodeRef::Name(name.clone()));
            }
            Some(_) => {
                return Err(ApiError::BadRequest(format!(
                    "{key} must be a node id or a non-empty name"
                )));
            }
        }
    }
    Err(ApiError::BadRequest(format!(
        "link needs {}",
        keys.join(" or ")
    )))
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
    }
}

fn link(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    let from = node_ref(&body, &["from_node", "source_id"])?;
    let to = node_ref(&body, &["to_node", "target_id"])?;
    let kind = string_field(&body, "kind")
        .or_else(|| string_field(&body, "relation"))
        .ok_or_else(|| ApiError::BadRequest("link needs a kind".to_owned()))?;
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
    let scope = scope_for(request, None, state)?;
    let term = request
        .query("q")
        .or_else(|| request.query("query"))
        .ok_or_else(|| ApiError::BadRequest("q is required".to_owned()))?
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
        let bytes = serde_json::to_vec(&rows)
            .map(|encoded| encoded.len())
            .unwrap_or(usize::MAX);
        if bytes <= max_bytes || rows.is_empty() {
            return Ok(json!({
                "rows": rows,
                "truncated": truncated,
                "bytes": bytes,
                "max_bytes": max_bytes,
                "max_rows": max_rows,
            }));
        }
        rows.pop();
        truncated = true;
    }
}

fn graph_query(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let scope = scope_for(request, None, state)?;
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
        let bytes = serde_json::to_vec(&rows)
            .map(|encoded| encoded.len())
            .unwrap_or(0);
        Ok(Some(json!({
            "rows": rows,
            "node_id": node_id,
            "depth": depth,
            "requested_depth": requested_depth,
            "truncated": truncated,
            "bytes": bytes,
        })))
    })?;
    value.ok_or_else(|| {
        ApiError::NotFound(format!(
            "node name {:?} not found in scope",
            name.unwrap_or_default()
        ))
    })
}

fn trace_fact(state: &DaemonState, raw_id: &str) -> Result<Value, ApiError> {
    let fact_id: i64 = raw_id
        .parse()
        .map_err(|_| ApiError::BadRequest(format!("trace id must be a fact id, got {raw_id:?}")))?;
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
    Ok(json!({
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
        "verdict": report.verdict.as_str(),
        "reason": report.reason,
    }))
}

// ---------------------------------------------------------------------------
// POST /sync, /jobs/run
// ---------------------------------------------------------------------------

fn sync(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    let root = match body.get("root").and_then(Value::as_str) {
        Some(root) => PathBuf::from(root),
        None => state.root.clone(),
    };
    let mode = string_field(&body, "mode").unwrap_or_else(|| "incremental".to_owned());
    pipeline::run_sync(state, &scope, &root, &mode)
}

fn jobs_run(request: &Request, state: &DaemonState) -> Result<Value, ApiError> {
    let body = request.json().map_err(ApiError::BadRequest)?;
    let scope = scope_for(request, Some(&body), state)?;
    pipeline::run_next_job(state, &scope, &body)
}

// ---------------------------------------------------------------------------
// POST /review (typed candidates + T9 lifecycle routing)
// ---------------------------------------------------------------------------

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
        let owner: Option<String> = state.store.with_connection(|conn| {
            conn.query_row(
                "SELECT scope_id FROM mq_review_candidates WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
        })?;
        if owner.as_deref() != Some(canonical.as_str()) {
            return Err(ApiError::NotFound(format!(
                "review candidate {id} not found in this scope"
            )));
        }
        let candidate = state
            .store
            .write(|tx| {
                engine::store::freshness::decide_candidate(tx, id, mapped, &decided_by)
            })?;
        return Ok(json!({
            "reviewed": 1,
            "candidate": candidate_json(&candidate),
        }));
    }

    // List the pending queue (optionally filtered by kind). This is the T9
    // panel/gateway shape; a typed kind other than "lifecycle" is accepted.
    let canonical = scope.to_string();
    let candidates: Vec<Value> = state.store.with_connection(|conn| {
        let mut statement = conn.prepare(
            "SELECT id, kind, status, provenance, payload_json, proposed_a, proposed_b,
                    reason, created_at, decided_at, decided_by
             FROM mq_review_candidates
             WHERE scope_id = ?1 AND status = 'pending'
               AND (?2 IS NULL OR kind = ?2)
             ORDER BY id",
        )?;
        let rows = statement
            .query_map(params![canonical, kind], |row| {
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
    Ok(json!({
        "reviewed": 0,
        "candidates": candidates,
        "rows": candidates,
    }))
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
        ApiError::BadRequest("lifecycle needs fact_id".to_owned())
    })?;
    let action = action
        .filter(|action| matches!(*action, "expire" | "revalidate" | "supersede"))
        .ok_or_else(|| {
            ApiError::BadRequest(
                "lifecycle needs action expire|revalidate|supersede".to_owned(),
            )
        })?
        .to_owned();
    if action == "supersede" && superseded_by.is_none() {
        return Err(ApiError::BadRequest(
            "supersede needs superseded_by".to_owned(),
        ));
    }
    let target = scope.clone();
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
