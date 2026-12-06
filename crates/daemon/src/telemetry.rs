//! Per-endpoint telemetry for `/status` — round v1.7.0, T3 [S4,S5]
//! (`odd/tasks/v17-integrity-measure.md` S4; Mejora 15 of
//! `docs/review/MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md`, remainder).
//!
//! Two questions the daemon could already answer per *endpoint* but not per
//! *tool*: how slow is it (p50/p95), and how often does it answer with less than
//! was asked for (and in which way)?
//!
//! ## Where the numbers come from (no new storage, no new table)
//!
//! Latency is the series `api::route` already appends on every request
//! (`request.<endpoint>.duration_ms`, migration 009), so this module reads the
//! same rows `GET /metrics` reads and aggregates them with the same
//! [`Store::metric_summary`] — one definition of percentile (nearest-rank, see
//! `MetricSummary`), never a second one for `/status`.
//!
//! The answer verdicts are the one thing that had no series, so `api::route`
//! appends them where it already appends the latency: `truncated.<endpoint>` and
//! `partial.<endpoint>`, value `1.0` per occurrence. Both are counted from the
//! payload the caller actually received ([`answer_verdicts`]), never inferred
//! from a request parameter.
//!
//! ## The closed verdict vocabulary
//!
//! - **`truncated`** — the payload declared `truncated: true`: something was
//!   dropped to fit a budget (D28-P5). This is the shipped marker every budgeted
//!   page carries.
//! - **`partial`** — the payload reported a `max_bytes` it did not respect
//!   because it served the **floor** whole: `/indexes` and `/ku` document that a
//!   budget below the envelope returns the envelope, since an emptied answer
//!   would read as "this scope knows nothing" (the `/search`, `/entity` and
//!   `/graph/query?kind=code` pages report the same pair). Nothing was dropped,
//!   so it is not `truncated` — but the caller did not get what they asked for,
//!   and that is worth a counter.
//!
//!   Consequence worth stating: a page that does not report a `max_bytes` (like
//!   `/decisions`) cannot be counted here. That is an honest gap in the
//!   measurement, not a verdict inferred from a request parameter.
//!
//! Anything else is NOT counted, deliberately: an answer that fits its budget
//! counts nothing, and a refused read (4xx) never reaches the route's success arm
//! at all. Agent ROLE — the other half of Mejora 15 — is out of scope (S4): the
//! daemon cannot observe which role a caller has, and a field nobody can measure
//! is a claim rather than telemetry.

use std::collections::BTreeMap;

use engine::store::{Store, StoreError};
use serde_json::Value;

/// Prepended to the endpoint key of the latency series (recorded by
/// `api::route`).
pub(crate) const LATENCY_PREFIX: &str = "request.";
/// Appended to the endpoint key of the latency series.
pub(crate) const LATENCY_SUFFIX: &str = ".duration_ms";
/// Prepended to the endpoint key of the "something was dropped" series.
pub(crate) const TRUNCATED_PREFIX: &str = "truncated.";
/// Prepended to the endpoint key of the "floor was served over budget" series.
pub(crate) const PARTIAL_PREFIX: &str = "partial.";

/// Hard bound on how many endpoint families one `/status` read aggregates: the
/// endpoint map (`ENDPOINT_KEYS` in `api`) is a closed list, so this bound is
/// never reached by a correct build — it keeps a corrupted name space from
/// turning one status read into an unbounded scan.
pub(crate) const MAX_ENDPOINTS: usize = 64;

/// One endpoint's telemetry, as `/status` reports it.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct EndpointTelemetry {
    pub endpoint: String,
    /// Served requests observed in the window (the latency series' count).
    pub calls: i64,
    /// Nearest-rank median of the observed durations, in milliseconds.
    pub p50_ms: f64,
    /// Nearest-rank 95th percentile, in milliseconds.
    pub p95_ms: f64,
    /// Answers whose payload declared `truncated: true`.
    pub truncated: i64,
    /// Answers that served the documented floor over their reported budget.
    pub partial: i64,
}

/// Which verdict one served payload declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnswerVerdict {
    Truncated,
    Partial,
}

impl AnswerVerdict {
    /// The metric series this verdict accrues in for `endpoint`.
    pub(crate) fn series_name(self, endpoint: &str) -> String {
        match self {
            AnswerVerdict::Truncated => format!("{TRUNCATED_PREFIX}{endpoint}"),
            AnswerVerdict::Partial => format!("{PARTIAL_PREFIX}{endpoint}"),
        }
    }
}

/// The verdicts one served payload declares, read off the payload itself.
///
/// `bytes` is the payload's own measured length ([`crate::api`] measures it once
/// per answer), so `partial` needs no second serialisation. Both verdicts are
/// reported when both hold: a page that dropped rows AND still exceeds the
/// reported budget did both things.
pub(crate) fn answer_verdicts(payload: &Value, bytes: Option<usize>) -> Vec<AnswerVerdict> {
    let mut verdicts = Vec::new();
    if payload.get("truncated").and_then(Value::as_bool) == Some(true) {
        verdicts.push(AnswerVerdict::Truncated);
    }
    let reported_budget = payload.get("max_bytes").and_then(Value::as_u64);
    if let (Some(bytes), Some(max_bytes)) = (bytes, reported_budget)
        && bytes as u64 > max_bytes
    {
        verdicts.push(AnswerVerdict::Partial);
    }
    verdicts
}

/// Aggregate the window's telemetry per endpoint, in endpoint-name order.
///
/// An endpoint appears when it has any observation: a latency series gives
/// `calls`/percentiles, and a verdict series gives its count. Percentiles stay
/// zero for an endpoint that only ever reported a verdict (a caller cannot
/// observe that state today — the latency append happens on every successful
/// request — but the reader does not invent a duration it never measured).
pub(crate) fn per_endpoint(
    store: &Store,
    scope_id: &str,
    since_rfc3339: &str,
) -> Result<Vec<EndpointTelemetry>, StoreError> {
    let mut by_endpoint: BTreeMap<String, EndpointTelemetry> = BTreeMap::new();

    for name in store.metric_names_matching(
        scope_id,
        since_rfc3339,
        LATENCY_PREFIX,
        LATENCY_SUFFIX,
        MAX_ENDPOINTS,
    )? {
        let Some(endpoint) = endpoint_of_latency_series(&name) else {
            continue;
        };
        let summary = store.metric_summary(scope_id, &name, since_rfc3339)?;
        if summary.count == 0 {
            continue;
        }
        let entry = entry(&mut by_endpoint, endpoint);
        entry.calls = summary.count;
        entry.p50_ms = summary.p50;
        entry.p95_ms = summary.p95;
    }

    for name in store.metric_names_matching(
        scope_id,
        since_rfc3339,
        TRUNCATED_PREFIX,
        "",
        MAX_ENDPOINTS,
    )? {
        let Some(endpoint) = name.strip_prefix(TRUNCATED_PREFIX) else {
            continue;
        };
        let summary = store.metric_summary(scope_id, &name, since_rfc3339)?;
        if summary.count > 0 {
            entry(&mut by_endpoint, endpoint).truncated = summary.count;
        }
    }
    for name in
        store.metric_names_matching(scope_id, since_rfc3339, PARTIAL_PREFIX, "", MAX_ENDPOINTS)?
    {
        let Some(endpoint) = name.strip_prefix(PARTIAL_PREFIX) else {
            continue;
        };
        let summary = store.metric_summary(scope_id, &name, since_rfc3339)?;
        if summary.count > 0 {
            entry(&mut by_endpoint, endpoint).partial = summary.count;
        }
    }

    Ok(by_endpoint.into_values().collect())
}

/// One entry of the per-endpoint map, created with its endpoint name so the
/// value is never a nameless default.
fn entry<'a>(
    by_endpoint: &'a mut BTreeMap<String, EndpointTelemetry>,
    endpoint: &str,
) -> &'a mut EndpointTelemetry {
    by_endpoint
        .entry(endpoint.to_owned())
        .or_insert_with(|| EndpointTelemetry {
            endpoint: endpoint.to_owned(),
            ..EndpointTelemetry::default()
        })
}

/// The endpoint key of one latency series name: `request.<endpoint>.duration_ms`
/// → `<endpoint>`. `None` for a name outside the family (the caller filters with
/// SQL, so this is the shape check that keeps a hand-written row out).
fn endpoint_of_latency_series(name: &str) -> Option<&str> {
    name.strip_prefix(LATENCY_PREFIX)?
        .strip_suffix(LATENCY_SUFFIX)
}
