//! Mnemora-Quipu context7 reader — native HTTP client for library docs
//! (task T11 prep [S10]; docs/plan.md §2 D26; isolated crate: no engine
//! dependency, the F7 mirror row is a pure duplicate in `model.rs`).
//!
//! Contracts (D26): `resolve-library-id` + `get-library-docs` over plain
//! HTTPS; version pinning recorded as requested + served (servida), with a
//! documented version-unknown banner when the provider reports none; egress
//! payload carries ONLY the documented parameters (asserted per test in
//! `src/lib.rs`); API keys are caller/env injected, never persisted (D26;
//! docs/plan.md §3: keys live in `~/.mnemora/config`, never in the DB).
//! Graceful degrade: every failure type in `error.rs`; no invented content ever
//! (D8-compatible: pure HTTP + JSON, zero ML/embeddings).
//!
//! Two endpoints, two contracts (live + OpenAPI, `model.rs` header):
//! - resolve: `GET {base}/v1/search?query=` → `{"results":[...]}`.
//! - docs: `GET {base}/v2/context?query=&libraryId=[&version][&type=json]` →
//!   the v2 snippet body. The v1 docs endpoint (`GET /v1/{library_id}`) is
//!   GONE from this client: it answers `text/plain` now, so it could only ever
//!   produce a schema mismatch. No v1 fallback exists — the live v2 endpoint is
//!   the one the provider serves (verified live 2026-12-06).
//!
//! Upstream README citations (single parent-authorized GET, branch `master`,
//! 2026-12-01; see `model.rs` header): line 59 — auth header form
//! `Authorization: Bearer YOUR_API_KEY`; lines 104/108–114 — library id
//! examples (`/mongodb/docs`, `/vercel/next.js`), `query` parameter meaning
//! for `resolve-library-id`. The base URL default below is the documented
//! production host (`context7.com`, README lines 7/59 — line 59 documents the
//! MCP transport path `/mcp`; this client speaks the REST host path `/api`).

#![forbid(unsafe_code)]

pub mod digest;
pub mod error;
pub mod model;
pub mod timefmt;

pub use error::Ctx7Error;
pub use model::{DocChunk, ResolvedLibrary, SourceEntryMirror, TopicCacheEntry, VersionedDoc};

use std::time::Duration;

use error::bound_excerpt;
use model::{parse_search, parse_versioned_doc};
use ureq::AgentBuilder;

/// Per-request overall timeout (connect+read): the reader must degrade, not
/// hang the daemon (D26 graceful degrade; D27 PA3: never network inside a
/// transaction). 30s balances mobile-ish links and rate-limited providers.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Default base URL: the README-documented production host (context7.com,
/// README lines 7/59; `/api` is the REST host path the documented MCP
/// transport sits alongside).
pub const DOCUMENTED_PRODUCTION_URL: &str = "https://context7.com/api";

/// URL path prefix for the v1 REST endpoints (`/api/v1/...` — resolve/search).
const V1_PATH: &str = "/v1";

/// URL path prefix for the v2 REST endpoints (`/api/v2/context` — docs).
const V2_PATH: &str = "/v2";

/// Redirect moves the client follows for one call. The provider's OpenAPI
/// document allows up to three (`301` + `redirectUrl`); a longer chain, a
/// repeated hop, or a redirect without a target fails legibly instead.
pub const MAX_REDIRECTS: usize = 3;

/// `version` values that mean "not pinned": they request no specific version,
/// so no `version` parameter is sent and the banner reports `(requested any)`.
const UNPINNED_VERSIONS: [&str; 2] = ["latest", "any"];

/// Native HTTP context7 client.
///
/// HTTP flows (resolve + docs) are one shared request path: the query set is
/// exactly the D26 allowlist and the `Authorization: Bearer` header is added
/// ONLY when an api_key was injected (README line 59 for the bearer form;
/// absent otherwise), asserted per test in the module tests below.
#[derive(Debug, Clone)]
pub struct Context7Client {
    agent: ureq::Agent,
    base_url: String,
    api_key: Option<String>,
}

impl Context7Client {
    /// Client against the documented production URL
    /// ([`DOCUMENTED_PRODUCTION_URL`]), no API key injected.
    pub fn new() -> Self {
        Self::with_base_url(DOCUMENTED_PRODUCTION_URL)
    }

    /// Client against an explicit base URL (tests inject the LOCAL
    /// tiny_http mock on `127.0.0.1:<ephemeral>`; zero network in tests).
    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            agent: AgentBuilder::new().timeout(REQUEST_TIMEOUT).build(),
            base_url: base_url.into(),
            api_key: None,
        }
    }

    /// Inject an API key (caller/env AUTH injection; the value is kept in
    /// memory only, never persisted, never rendered into the store — S10/D26
    /// and plan.md §3). Sent as `Authorization: Bearer <key>` (README:59).
    pub fn with_api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// `GET {base}/v1/search?query={query}` — resolve a general library name
    /// into Context7 library IDs (README lines 108-110: `query` is the
    /// user's question or task, used to rank results by relevance).
    ///
    /// Payload allowlist: `query` only.
    pub fn resolve_library_id(&self, query: &str) -> Result<Vec<ResolvedLibrary>, Ctx7Error> {
        let url = format!("{}{V1_PATH}/search", self.base_url.trim_end_matches('/'));
        let request = self.agent.get(&url).query("query", query);
        let (status, body) = self.get(&url, request)?;
        check_status(status, &body)?;
        parse_search(&body)
    }

    /// `GET {base}/v2/context?query=&libraryId=[&version][&type=json]` — fetch
    /// the full-topic documentation snapshot (full-topic cache record, S10).
    ///
    /// Payload allowlist (D26: the request carries exactly these, asserted per
    /// test):
    /// - `query`: always (the D26 topic axis; v2 names the topic `query`)
    /// - `libraryId`: always, as resolved from `resolve_library_id`
    /// - `type=json`: always — this client never parses the markdown default
    /// - `version`: only for a REAL version request; `latest`/`any` mean
    ///   "unpinned", so they send no parameter and the banner reports
    ///   `(requested any)`. When sent it WINS over a version embedded in
    ///   `libraryId`, per the OpenAPI note.
    ///
    /// `tokens_limit` is deliberately NOT a wire parameter: v2 exposes no token
    /// total, so the limit is applied client-side to the provider's own
    /// `codeTokens`/`contentTokens` ([`model::parse_versioned_doc`]).
    pub fn get_library_docs(
        &self,
        library_id: &str,
        topic: &str,
        requested_version: Option<String>,
        tokens_limit: Option<u64>,
    ) -> Result<VersionedDoc, Ctx7Error> {
        let url = format!("{}{V2_PATH}/context", self.base_url.trim_end_matches('/'));
        let request = self
            .agent
            .get(&url)
            .query("query", topic)
            .query("libraryId", library_id)
            .query("type", "json")
            .query_opt("version", pinned_version(requested_version.as_deref()));
        // Header discipline: `Authorization: Bearer <key>` ONLY when a key
        // was injected (README:59); no header otherwise (asserted per test).
        let request = match &self.api_key {
            Some(key) => request.set("Authorization", &format!("Bearer {key}")),
            None => request,
        };
        let (status, body) = self.get(&url, request)?;
        check_status(status, &body)?;
        parse_versioned_doc(&body, library_id, topic, requested_version, tokens_limit)
    }

    /// One GET with the documented redirect contract: a `301` (or any other
    /// redirect status) carries `redirectUrl` in its body, which is followed
    /// with the same GET, at most [`MAX_REDIRECTS`] moves. Anything beyond that
    /// — an exhausted budget, a hop that repeats, or a redirect with no target —
    /// fails with [`Ctx7Error::Redirect`] naming every hop, never a silent stop.
    fn get(&self, url: &str, request: ureq::Request) -> Result<(u16, String), Ctx7Error> {
        let mut chain: Vec<String> = vec![url.to_owned()];
        let mut next = request;
        loop {
            let (status, body) = send(next)?;
            if !is_redirect(status) {
                return Ok((status, body));
            }
            let Some(target) = redirect_target(&body) else {
                return Err(Ctx7Error::Redirect { chain: describe_chain(&chain, status, "no redirectUrl in the body") });
            };
            if chain.len() > MAX_REDIRECTS {
                return Err(Ctx7Error::Redirect {
                    chain: describe_chain(&chain, status, "more than three moves"),
                });
            }
            if chain.contains(&target) {
                return Err(Ctx7Error::Redirect {
                    chain: describe_chain(&chain, status, "a hop repeats"),
                });
            }
            chain.push(target.clone());
            next = self.agent.get(&target);
        }
    }
}

impl Default for Context7Client {
    fn default() -> Self {
        Self::new()
    }
}

trait QueryOptPrivate {
    /// `query` builder branch: append the parameter only when `Some`
    /// (keeps the wire payload exactly on the D26 allowlist).
    fn query_opt(self, name: &str, value: Option<String>) -> Self;
}

impl QueryOptPrivate for ureq::Request {
    fn query_opt(self, name: &str, value: Option<String>) -> Self {
        match value {
            Some(v) => self.query(name, &v),
            None => self,
        }
    }
}

/// The `version` query parameter for one request: a real request is sent as-is
/// (`version` wins over any version embedded in `libraryId`), while the unpinned
/// sentinels `latest`/`any` — and an empty string — send NO parameter, because
/// "not pinned" is exactly what they mean.
fn pinned_version(requested: Option<&str>) -> Option<String> {
    let value = requested?.trim();
    if value.is_empty() || UNPINNED_VERSIONS.iter().any(|sentinel| value.eq_ignore_ascii_case(sentinel)) {
        return None;
    }
    Some(value.to_owned())
}

/// Is `status` a redirect this client handles through `redirectUrl`?
fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// `redirectUrl` of a provider redirect body (`{"redirectUrl":"..."}`).
fn redirect_target(body: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        #[serde(default)]
        redirect_url: Option<String>,
    }
    serde_json::from_str::<Wire>(body)
        .ok()
        .and_then(|wire| wire.redirect_url)
        .map(|target| target.trim().to_owned())
        .filter(|target| !target.is_empty())
}

/// One legible redirect failure: every hop in order plus the provider status and
/// why the client stopped.
fn describe_chain(chain: &[String], status: u16, reason: &str) -> String {
    format!(
        "HTTP {status} after {} hop(s) [{reason}]: {}",
        chain.len() - 1,
        chain.join(" -> ")
    )
}

/// Send one prepared GET and return `(status, body)` for EVERY status, so the
/// caller maps the provider's status contract ([`check_status`]). ureq reports
/// non-2xx as an error, but the body still carries the provider's
/// `{error, message}`, so it is read exactly like a success body; transport
/// failures stay [`Ctx7Error::Offline`].
fn send(request: ureq::Request) -> Result<(u16, String), Ctx7Error> {
    match request.call() {
        Ok(response) => read_body(response),
        Err(ureq::Error::Status(_status, response)) => read_body(response),
        Err(ureq::Error::Transport(t)) => Err(Ctx7Error::Offline { cause: t.to_string() }),
    }
}

fn read_body(response: ureq::Response) -> Result<(u16, String), Ctx7Error> {
    let status = response.status();
    let body = response
        .into_string()
        .map_err(|e| Ctx7Error::Offline { cause: format!("read body: {e}") })?;
    Ok((status, body))
}

/// The provider's v2 status contract (there is no `error_code` envelope):
///
/// - `202` → [`Ctx7Error::NotReady`] (docs not finalized yet: retryable)
/// - `200..=299` → success, the body is the caller's to parse
/// - `429` → [`Ctx7Error::RateLimited`]
/// - anything else (400/401/402/403/404/500...) → [`Ctx7Error::Network`] naming
///   the status and the provider's `{error, message}` text
fn check_status(status: u16, body: &str) -> Result<(), Ctx7Error> {
    match status {
        202 => Err(Ctx7Error::NotReady { detail: provider_message(body) }),
        200..=299 => Ok(()),
        429 => Err(Ctx7Error::RateLimited),
        other => Err(Ctx7Error::Network { status: other, summary: provider_message(body) }),
    }
}

/// `{error, message}` provider error body → one legible summary line. A body
/// that is not that shape degrades to the bounded raw excerpt (never a guess).
fn provider_message(body: &str) -> String {
    #[derive(serde::Deserialize)]
    struct Wire {
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        message: Option<String>,
    }
    match serde_json::from_str::<Wire>(body) {
        Ok(Wire { error: Some(error), message: Some(message) }) => format!("{error}: {message}"),
        Ok(Wire { error: Some(error), message: None }) => error,
        Ok(Wire { error: None, message: Some(message) }) => message,
        _ => bound_excerpt(body),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Real live v2 body shape (`GET /v2/context?type=json` for
    /// `/serde-rs/serde`, captured 2026-12-06): `codeSnippets` ranks 1-3 and 5,
    /// one `infoSnippets` entry at rank 4, optional `version` object absent.
    /// Bodies are trimmed, the keys/types are the provider's.
    const V2_BODY: &str = r###"{"libraryId":"/serde-rs/serde","codeSnippets":[
      {"codeTitle":"Trait Deserialize<'de>","codeDescription":"A trait that deserializes a value.",
       "codeLanguage":"APIDOC","codeTokens":356,"codeId":"https://github.com/serde-rs/serde",
       "pageTitle":"serde::de - Deserialization Traits",
       "codeList":[{"language":"APIDOC","code":"## Trait Deserialize"}],
       "generationDate":"2026-11-10T00:19:30.080Z","rank":1},
      {"codeTitle":"Manual Deserialize implementation","codeDescription":"Shows a manual impl.",
       "codeLanguage":"rust","codeTokens":265,"codeId":"https://github.com/serde-rs/serde",
       "codeList":[{"language":"rust","code":"impl<'de> Deserialize<'de> for Ipv4Addr {}"}],"rank":2},
      {"codeTitle":"Description-only snippet","codeDescription":"Only a description, no code list.",
       "codeLanguage":"rust","codeTokens":100,"codeId":"https://github.com/serde-rs/serde/blob/master/x.md",
       "codeList":[],"rank":3},
      {"codeTitle":"Serialize and deserialize a Point","codeDescription":"Complete example.",
       "codeLanguage":"rust","codeTokens":256,"codeId":"https://github.com/serde-rs/serde/blob/master/crates-io.md",
       "codeList":[{"language":"rust","code":"let p = Point { x: 1, y: 2 };"}],"rank":5}],
     "infoSnippets":[
      {"pageId":"https://github.com/serde-rs/serde","breadcrumb":"Example: manual impl",
       "content":"## Example: manual `Deserialize` implementation","contentTokens":192,"rank":4}]}"###;

    /// One captured request: method, raw URL, Authorization header.
    #[derive(Debug, Clone, PartialEq)]
    struct Captured {
        method: String,
        url: String,
        authorization: Option<String>,
    }

    /// Local mock serving canned `(status, body)` replies in order.
    struct Mock {
        port: u16,
        captured: Arc<Mutex<Vec<Captured>>>,
    }

    fn start_mock(canned: Vec<(u16, String)>) -> Mock {
        let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind mock");
        let port = server.server_addr().to_ip().expect("tcp listener").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let canned = Arc::new(Mutex::new(canned));
        let recorded = Arc::clone(&captured);
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let authorization = request
                    .headers()
                    .iter()
                    .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case("authorization"))
                    .map(|h| h.value.as_str().to_string());
                recorded.lock().expect("captured lock").push(Captured {
                    method: request.method().to_string(),
                    url: request.url().to_string(),
                    authorization,
                });
                let (status, body) = canned
                    .lock()
                    .expect("canned lock")
                    .remove(0);
                request
                    .respond(tiny_http::Response::from_string(body).with_status_code(status))
                    .expect("respond");
            }
        });
        Mock { port, captured }
    }

    fn client(port: u16) -> Context7Client {
        Context7Client::with_base_url(format!("http://127.0.0.1:{port}"))
    }

    fn captured(mock: &Mock) -> Vec<Captured> {
        mock.captured.lock().expect("captured lock").clone()
    }

    /// (`path`, params) of one captured URL.
    fn split_url(url: &str) -> (String, Vec<(String, String)>) {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let params = query
            .split('&')
            .filter(|part| !part.is_empty())
            .map(|part| {
                let (k, v) = part.split_once('=').expect("param with '='");
                (k.to_string(), v.to_string())
            })
            .collect();
        (path.to_string(), params)
    }

    /// The docs call speaks the v2 contract: `GET {base}/v2/context` with
    /// `query`, `libraryId`, `type=json` and `version` only when one is
    /// requested; the token budget is a CLIENT-side cap, so it never travels as
    /// a parameter; the bearer header appears only when a key was injected.
    /// (v1 `GET /v1/{library_id}` is gone: it answers text/plain.)
    #[test]
    fn docs_request_targets_the_v2_context_endpoint() {
        let mock = start_mock(vec![
            (200, V2_BODY.to_string()),
            (200, V2_BODY.to_string()),
        ]);
        let plain = client(mock.port);
        let keyed = client(mock.port).with_api_key("ctx7-test-key");

        plain
            .get_library_docs("/serde-rs/serde", "deserialize", None, Some(900))
            .expect("first docs call");
        keyed
            .get_library_docs("/serde-rs/serde", "deserialize", Some("1.0.200".into()), Some(900))
            .expect("second docs call");

        let captured = captured(&mock);
        assert_eq!(captured.len(), 2);
        for request in &captured {
            assert_eq!(request.method, "GET");
        }
        let (path, params) = split_url(&captured[0].url);
        assert_eq!(path, "/v2/context", "the v2 context endpoint: {}", captured[0].url);
        assert_eq!(
            params,
            vec![
                ("query".to_string(), "deserialize".to_string()),
                ("libraryId".to_string(), "%2Fserde-rs%2Fserde".to_string()),
                ("type".to_string(), "json".to_string()),
            ],
            "no requested version, and the token budget is not a wire parameter"
        );
        let (path, params) = split_url(&captured[1].url);
        assert_eq!(path, "/v2/context");
        assert_eq!(
            params,
            vec![
                ("query".to_string(), "deserialize".to_string()),
                ("libraryId".to_string(), "%2Fserde-rs%2Fserde".to_string()),
                ("type".to_string(), "json".to_string()),
                ("version".to_string(), "1.0.200".to_string()),
            ],
            "a requested version travels as the `version` parameter"
        );
        assert_eq!(captured[0].authorization, None, "no key, no header");
        assert_eq!(
            captured[1].authorization.as_deref(),
            Some("Bearer ctx7-test-key"),
            "the documented bearer form when a key is injected (README:59)"
        );
    }

    /// A 404 with the v2 `{error, message}` body is a legible failure naming
    /// what the provider said (`version_not_found`), not a raw body dump and not
    /// a schema mismatch.
    #[test]
    fn docs_404_version_not_found_is_legible() {
        let mock = start_mock(vec![(
            404,
            r#"{"error":"version_not_found","message":"Requested version 0.9.9 is not available"}"#
                .to_string(),
        )]);
        let error = client(mock.port)
            .get_library_docs("/serde-rs/serde", "deserialize", Some("0.9.9".into()), None)
            .expect_err("404 must not produce docs");
        assert_eq!(
            error.to_string(),
            "context7 network failure (HTTP 404): version_not_found: \
             Requested version 0.9.9 is not available"
        );
    }

    /// Every documented error status is legible and names the provider's
    /// `{error, message}` (the v2 endpoint has no `error_code` envelope). 202 is
    /// its own retryable failure: docs not finalized yet.
    #[test]
    fn docs_status_contract_is_legible() {
        let mock = start_mock(vec![
            (400, r#"{"error":"invalid_format","message":"Invalid library format."}"#.to_string()),
            (401, r#"{"error":"unauthorized","message":"API key required"}"#.to_string()),
            (402, r#"{"error":"payment_required","message":"Plan limit reached"}"#.to_string()),
            (403, r#"{"error":"forbidden","message":"Not allowed"}"#.to_string()),
            (404, r#"{"error":"library_not_found","message":"No such library"}"#.to_string()),
            (429, r#"{"error":"rate_limited","message":"Slow down"}"#.to_string()),
            (500, r#"{"error":"internal","message":"Boom"}"#.to_string()),
            (202, r#"{"error":"not_ready","message":"Crawling in progress"}"#.to_string()),
        ]);
        let docs = client(mock.port);

        // The mock answers in this exact order.
        for expected in [
            "context7 network failure (HTTP 400): invalid_format: Invalid library format.",
            "context7 network failure (HTTP 401): unauthorized: API key required",
            "context7 network failure (HTTP 402): payment_required: Plan limit reached",
            "context7 network failure (HTTP 403): forbidden: Not allowed",
            "context7 network failure (HTTP 404): library_not_found: No such library",
        ] {
            let error = docs
                .get_library_docs("/serde-rs/serde", "deserialize", None, None)
                .expect_err("an error status must not produce docs");
            assert_eq!(error.to_string(), expected);
        }
        let limited = docs
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("429 must not produce docs");
        assert!(matches!(limited, Ctx7Error::RateLimited), "got: {limited:?}");
        let failed = docs
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("500 must not produce docs");
        assert_eq!(
            failed.to_string(),
            "context7 network failure (HTTP 500): internal: Boom"
        );

        let not_ready = docs
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("202 must not produce docs");
        match &not_ready {
            Ctx7Error::NotReady { detail } => assert_eq!(detail, "not_ready: Crawling in progress"),
            other => panic!("expected NotReady, got {other:?}"),
        }
        assert_eq!(
            not_ready.to_string(),
            "context7 library docs are not finalized yet (HTTP 202): not_ready: Crawling in \
             progress - retry later"
        );
    }

    /// A 301 is followed through its `redirectUrl`, and the redirect target is
    /// the request that actually answers (the provider canonicalizes library
    /// ids this way).
    #[test]
    fn docs_301_follows_the_redirect_url() {
        let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind mock");
        let port = server.server_addr().to_ip().expect("tcp listener").port();
        let canonical = format!(
            "http://127.0.0.1:{port}/v2/context?libraryId=%2Fserde-rs%2Fserde&type=json"
        );
        let redirect = format!(r#"{{"redirectUrl":"{canonical}"}}"#);
        let captured = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&captured);
        let answers = Arc::new(Mutex::new(vec![(301, redirect), (200, V2_BODY.to_string())]));
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                recorded
                    .lock()
                    .expect("captured lock")
                    .push(request.url().to_string());
                let (status, body) = answers.lock().expect("answers lock").remove(0);
                request
                    .respond(tiny_http::Response::from_string(body).with_status_code(status))
                    .expect("respond");
            }
        });

        let doc = client(port)
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect("the redirect is followed");
        assert_eq!(doc.chunks.len(), 5, "the redirected answer is the doc");

        let urls = captured.lock().expect("captured lock").clone();
        assert_eq!(urls.len(), 2, "the redirect and the followed target: {urls:?}");
        assert!(urls[0].starts_with("/v2/context?query="), "{}", urls[0]);
        assert_eq!(
            urls[1],
            "/v2/context?libraryId=%2Fserde-rs%2Fserde&type=json",
            "the redirect target is requested as given"
        );
    }

    /// A chain longer than the documented three moves fails legibly, naming every
    /// hop — it never loops and never pretends success.
    #[test]
    fn docs_redirect_chain_beyond_three_moves_fails_legibly() {
        let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind mock");
        let port = server.server_addr().to_ip().expect("tcp listener").port();
        let hop = |n: usize| format!(r#"{{"redirectUrl":"http://127.0.0.1:{port}/hop/{n}"}}"#);
        let answers = Arc::new(Mutex::new(vec![
            (301, hop(1)),
            (301, hop(2)),
            (301, hop(3)),
            (301, hop(4)),
        ]));
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let (status, body) = answers.lock().expect("answers lock").remove(0);
                request
                    .respond(tiny_http::Response::from_string(body).with_status_code(status))
                    .expect("respond");
            }
        });

        let error = client(port)
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("an endless redirect must not yield docs");
        match &error {
            Ctx7Error::Redirect { chain } => {
                assert!(chain.contains("/hop/1"), "{chain}");
                assert!(chain.contains("/hop/3"), "{chain}");
                assert!(chain.contains("more than three moves"), "{chain}");
            }
            other => panic!("expected Redirect, got {other:?}"),
        }
        assert!(error.to_string().starts_with("context7 redirect not followed: "));
    }

    /// The live v1 answer (`text/plain` markdown) is a schema mismatch with the
    /// raw excerpt — never parsed as content, never silently empty.
    #[test]
    fn docs_text_plain_body_is_a_schema_mismatch() {
        let mock = start_mock(vec![(
            200,
            format!("### MapAccessDeserializer::new\\n\\n{}", "deserialize body ".repeat(100)),
        )]);
        let error = client(mock.port)
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("markdown must not parse as docs");
        match &error {
            Ctx7Error::SchemaMismatch { detail } => {
                assert!(detail.contains("json parse failed"), "{detail}");
                assert!(detail.contains("MapAccessDeserializer"), "{detail}");
                assert!(detail.len() <= 1200, "bounded excerpt: {}", detail.len());
            }
            other => panic!("expected SchemaMismatch, got {other:?}"),
        }
    }

    /// `latest`/`any` are the documented unpinned sentinels: they send no
    /// `version` parameter (and the banner then reports `(requested any)`).
    #[test]
    fn unpinned_version_sentinels_send_no_parameter() {
        let mock = start_mock(vec![
            (200, V2_BODY.to_string()),
            (200, V2_BODY.to_string()),
            (200, V2_BODY.to_string()),
        ]);
        let docs = client(mock.port);
        for sentinel in ["latest", "any", "LATEST"] {
            docs.get_library_docs("/serde-rs/serde", "deserialize", Some(sentinel.into()), None)
                .expect("unpinned fetch");
        }
        for request in captured(&mock) {
            let (_, params) = split_url(&request.url);
            assert!(
                params.iter().all(|(name, _)| name != "version"),
                "no version parameter for an unpinned request: {}",
                request.url
            );
        }
    }

    /// 429 → RateLimited and a refused connection → Offline stay the documented
    /// graceful-degrade mapping (transport failures never invent docs).
    #[test]
    fn rate_limited_and_offline_map_gracefully() {
        let rate_limited = start_mock(vec![(429, "slow down".to_string())]);
        let error = client(rate_limited.port)
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("429 must not produce docs");
        assert!(matches!(error, Ctx7Error::RateLimited), "got: {error:?}");

        // Connection refused: bind, take the port, drop the listener.
        let dead = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind");
        let dead_port = dead.server_addr().to_ip().expect("tcp listener").port();
        drop(dead);
        let error = client(dead_port)
            .get_library_docs("/serde-rs/serde", "deserialize", None, None)
            .expect_err("refused connection must not produce docs");
        match error {
            Ctx7Error::Offline { cause } => assert!(!cause.is_empty(), "a cause is documented"),
            other => panic!("expected Offline, got {other:?}"),
        }
    }

    /// Resolve is UNCHANGED (the v1 search endpoint still answers JSON): one
    /// `GET /v1/search?query=` with no auth header by default.
    #[test]
    fn resolve_keeps_the_v1_search_endpoint() {
        let mock = start_mock(vec![(
            200,
            r#"{"results":[{"id":"/serde-rs/serde","title":"serde"}]}"#.to_string(),
        )]);
        let resolved = client(mock.port)
            .resolve_library_id("serde")
            .expect("resolve succeeds");
        assert_eq!(resolved[0].library_id, "/serde-rs/serde");

        let captured = captured(&mock);
        assert_eq!(captured.len(), 1);
        let (path, params) = split_url(&captured[0].url);
        assert_eq!(path, "/v1/search");
        assert_eq!(params, vec![("query".to_string(), "serde".to_string())]);
        assert_eq!(captured[0].authorization, None);
    }
}
