//! Mnemora-Quipu context7 reader — native HTTP client for library docs
//! (task T11 prep [S10]; docs/plan.md §2 D26; isolated crate: no engine
//! dependency, the F7 mirror row is a pure duplicate in `model.rs`).
//!
//! Contracts (D26): `resolve-library-id` + `get-library-docs` over plain
//! HTTPS; version pinning recorded as requested + served (servida), with a
//! documented version-unknown banner when the provider reports none; egress
//! payload carries ONLY `library_id`, `topic`, `tokens` (+ `version` when
//! provided — assertions in `tests/http.rs`); API keys are caller/env
//! injected, never persisted (D26; docs/plan.md §3: keys live in
//! `~/.mnemora/config`, never in the DB). Graceful degrade: every failure
//! type in `error.rs`; no invented content ever (D8-compatible: pure HTTP +
//! JSON, zero ML/embeddings).
//!
//! Upstream README citations (single parent-authorized GET, branch `master`,
//! 2026-12-01; see `model.rs` header): line 59 — auth header form
//! `Authorization: Bearer YOUR_API_KEY`; lines 104/108–114 — library id
//! examples (`/mongodb/docs`, `/vercel/next.js`), `query` parameter meaning
//! for `resolve-library-id`. The README does not document REST JSON bodies;
//! wire shapes follow the parent task's T11 field contract (`model.rs`).
//! The base URL default below is the documented production host
//! (`context7.com`, README lines 7/59 — line 59 documents the MCP transport
//! path `/mcp`; this client speaks the REST host path `/api`).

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

/// URL path prefix for the v1 REST endpoints (`/api/v1/...`).
const V1_PATH: &str = "/v1";

/// Native HTTP context7 client.
///
/// HTTP flows (resolve + docs) are one shared request path: the query set is
/// exactly the D26 allowlist and the `Authorization: Bearer` header is added
/// ONLY when an api_key was injected (README line 59 for the bearer form;
/// absent otherwise), asserted per test in `tests/http.rs`.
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
        let (_status, body) = dispatch(request)?;
        parse_search(&body)
    }

    /// `GET {base}/v1/{library_id}?topic={topic}[&tokens][&version]` — fetch
    /// the full-topic documentation snapshot (full-topic cache record, S10).
    ///
    /// Payload allowlist (D26: library+topic only, asserted per test):
    /// - `topic`: always (the D26 topic axis)
    /// - `tokens`: when `tokens_limit` is provided
    /// - `version`: when `requested_version` is provided
    pub fn get_library_docs(
        &self,
        library_id: &str,
        topic: &str,
        requested_version: Option<String>,
        tokens_limit: Option<u64>,
    ) -> Result<VersionedDoc, Ctx7Error> {
        let url = format!(
            "{}{V1_PATH}/{}",
            self.base_url.trim_end_matches('/'),
            library_id.trim_start_matches('/')
        );
        let request = self
            .agent
            .get(&url)
            .query("topic", topic)
            .query_opt("tokens", tokens_limit.as_ref().map(|t| t.to_string()))
            .query_opt("version", requested_version.as_ref().map(|v| v.to_string()));
        // Header discipline: `Authorization: Bearer <key>` ONLY when a key
        // was injected (README:59); no header otherwise (asserted per test).
        let request = match &self.api_key {
            Some(key) => request.set("Authorization", &format!("Bearer {key}")),
            None => request,
        };
        let (_status, body) = dispatch(request)?;
        parse_versioned_doc(&body, library_id, topic, requested_version)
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

/// ureq request → (status, body string) with the documented error mapping.
/// Any `ureq::Error::Status(429, _)` maps to [`Ctx7Error::RateLimited`];
/// other error statuses → [`Ctx7Error::Network`] (tiny bounded summary);
/// transport errors → [`Ctx7Error::Offline`] (cause string).
fn dispatch(request: ureq::Request) -> Result<(u16, String), Ctx7Error> {
    let response = request.call().map_err(|e| match e {
        ureq::Error::Status(429, _) => Ctx7Error::RateLimited,
        ureq::Error::Status(status, resp) => {
            let summary = resp
                .into_string()
                .map(|b| bound_excerpt(&b))
                .unwrap_or_default();
            Ctx7Error::Network {
                status,
                summary,
            }
        }
        ureq::Error::Transport(t) => Ctx7Error::Offline { cause: t.to_string() },
    })?;
    let status = response.status();
    let body = response
        .into_string()
        .map_err(|e| Ctx7Error::Offline { cause: format!("read body: {e}") })?;
    Ok((status, body))
}
