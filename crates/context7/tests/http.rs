//! Integration tests for the T11 context7 reader (task T11 prep [S10];
//! contracts: docs/plan.md §2 D26, D28; odd/tasks/plan-v1.md T11, S10).
//!
//! ZERO-NETWORK DISCIPLINE (parent task): every HTTP test here talks to a
//! LOCAL tiny_http mock bound to `127.0.0.1:0`; the real context7 host is
//! never contacted by tests. The README-documented library IDs
//! (`/mongodb/docs`, `/vercel/next.js` — README lines 104/112) and the
//! documented bearer form (`Authorization: Bearer YOUR_API_KEY` — README
//! line 59) are used verbatim in the served examples.
//!
//! TWO ENDPOINTS (live + OpenAPI, `src/model.rs` header): resolve is
//! `GET /v1/search?query=` (unchanged), docs are
//! `GET /v2/context?query=&libraryId=[&version][&type=json]`. The v1 docs
//! endpoint answers `text/plain` now and is gone from the client, so every docs
//! fixture below is the v2 snippet shape (derived from the live
//! `/serde-rs/serde` response the parent captured on 2026-12-06: same keys,
//! same ordering space, trimmed content).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use context7::{Ctx7Error, Context7Client};

/// README-documented search example (adopted wire shape: `model.rs` header).
const SEARCH_BODY: &str = r#"{"results":[
  {"id":"/mongodb/docs","title":"MongoDB Docs","description":"Official MongoDB documentation",
   "trust_score":9,"code_snippets":500,"versions":["8.0","7.0"]},
  {"id":"/vercel/next.js","title":"Next.js","description":"The React framework",
   "trust_score":9,"code_snippets":1000,"versions":["16","15"]}
]}"#;

/// v2 docs example: two ranked code snippets, one ranked prose snippet in the
/// SAME rank space (ranks 1, 2, 3), the second code snippet carrying no
/// `codeId` (locator-template path), and a VERIFIED version block whose served
/// version equals the requested one.
const DOC_BODY: &str = r#"{"libraryId":"/mongodb/docs",
  "codeSnippets":[
    {"codeTitle":"Queries","codeDescription":"Find documents with db.find({}).",
     "codeLanguage":"mongosh","codeTokens":120,"codeId":"https://github.com/mongodb/docs",
     "pageTitle":"Querying","codeList":[{"language":"mongosh","code":"db.find({})"}],
     "generationDate":"2026-11-10T00:19:30.080Z","rank":1},
    {"codeTitle":"Connection string","codeDescription":"Connect with the Rust driver.",
     "codeLanguage":"rust","codeTokens":90,
     "pageTitle":"Connecting","codeList":[{"language":"rust","code":"let uri = \"mongodb://localhost:27017\";"}],
     "rank":2}],
  "infoSnippets":[
    {"pageId":"https://github.com/mongodb/docs","breadcrumb":"Connecting overview",
     "content":"The driver opens one connection pool per client.","contentTokens":60,"rank":3}],
  "version":{"libraryId":"/mongodb/docs","requested":"8.0","served":"8.0",
             "status":"verified"}}"#;

/// The same v2 shape with NO `version` block → the version-unknown path.
const DOC_BODY_NO_VERSION: &str = r#"{"libraryId":"/mongodb/docs",
  "codeSnippets":[
    {"codeTitle":"Queries","codeDescription":"Find documents with db.find({}).",
     "codeLanguage":"mongosh","codeTokens":120,"codeId":"https://github.com/mongodb/docs",
     "pageTitle":"Querying","codeList":[{"language":"mongosh","code":"db.find({})"}],"rank":1}],
  "infoSnippets":[]}"#;

/// A reported but UNVERIFIED version → the mismatch banner, never a pin.
const DOC_BODY_UNVERIFIED: &str = r#"{"libraryId":"/mongodb/docs",
  "codeSnippets":[
    {"codeTitle":"Queries","codeDescription":"Find documents with db.find({}).",
     "codeLanguage":"mongosh","codeTokens":120,"codeId":"https://github.com/mongodb/docs",
     "codeList":[{"language":"mongosh","code":"db.find({})"}],"rank":1}],
  "infoSnippets":[],
  "version":{"libraryId":"/mongodb/docs","requested":"8.0.1","served":"8.0",
             "status":"unverified"}}"#;

/// Malformed body (3KiB of an HTML error page) for the SchemaMismatch case.
fn malformed_body() -> String {
    format!("{}{}", "<html>gateway oops: ".repeat(150), "</html>")
}

/// One captured request: enough to assert method/URL/Authorization exactly.
#[derive(Debug, Clone, PartialEq)]
struct CapturedRequest {
    method: String,
    url: String,
    authorization: Option<String>,
}

/// Local mock: serves `canned` responses in order, capturing every request.
struct MockServer {
    port: u16,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
    _handle: JoinHandle<()>,
}

fn start_mock(canned: Vec<(u16, String)>) -> MockServer {
    let server = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind mock to localhost");
    let port = server.server_addr().to_ip().expect("tcp listener").port();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let canned = Arc::new(Mutex::new(VecDeque::from(canned)));

    let captured_for_thread = Arc::clone(&captured);
    let canned_for_thread = Arc::clone(&canned);
    let handle = std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let authorization = request
                .headers()
                .iter()
                .find(|h| h.field.as_str().to_ascii_lowercase() == "authorization")
                .map(|h| h.value.as_str().to_string());
            captured_for_thread.lock().expect("captured lock").push(CapturedRequest {
                method: request.method().to_string(),
                url: request.url().to_string(),
                authorization,
            });
            let (status, body) = canned_for_thread
                .lock()
                .expect("canned lock")
                .pop_front()
                .expect("mock received an unserved request");
            let response = tiny_http::Response::from_string(body).with_status_code(status);
            request
                .respond(response)
                .expect("mock respond on live connection");
        }
    });

    MockServer { port, captured, _handle: handle }
}

/// Client pointed at the LOCAL mock (zero network in tests).
fn client(port: u16) -> Context7Client {
    Context7Client::with_base_url(format!("http://127.0.0.1:{port}"))
}

/// Assert `s` is an RFC3339 UTC instant of the documented shape
/// `YYYY-MM-DDTHH:MM:SSZ` with legal ranges, without a regex/time dep.
fn assert_rfc3339(s: &str) {
    let b = s.as_bytes();
    assert_eq!(s.len(), 20, "RFC3339 second shape: {s}");
    for i in [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18] {
        assert!(b[i].is_ascii_digit(), "digit at {i}: {s}");
    }
    assert_eq!(b[4], b'-');
    assert_eq!(b[7], b'-');
    assert_eq!(b[10], b'T');
    assert_eq!(b[13], b':');
    assert_eq!(b[16], b':');
    assert_eq!(b[19], b'Z');
    let month: u8 = s[5..7].parse().expect("month digits");
    assert!((1..=12).contains(&month), "month range {month}: {s}");
    let day: u8 = s[8..10].parse().expect("day digits");
    assert!((1..=31).contains(&day), "day range {day}: {s}");
    let hour: u8 = s[11..13].parse().expect("hour digits");
    assert!(hour <= 23, "hour range {hour}: {s}");
    let minute: u8 = s[14..16].parse().expect("minute digits");
    assert!(minute <= 59, "minute range {minute}: {s}");
    let second: u8 = s[17..19].parse().expect("second digits");
    assert!(second <= 59, "second range {second}: {s}");
}

/// (`path`, params) decomposition of the captured URL.
fn split_captured_url(url: &str) -> (String, Vec<(String, String)>) {
    let (path, query) = url
        .split_once('?')
        .map(|(p, q)| (p.to_string(), q.to_string()))
        .unwrap_or_else(|| (url.to_string(), String::new()));
    let params = query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let (k, v) = part
                .split_once('=')
                .unwrap_or_else(|| panic!("mock query param without '=': {part:?}"));
            (k.to_string(), v.to_string())
        })
        .collect();
    (path, params)
}

/// 1. resolve parses the documented shape (mock serves the README-documented
///    example) and the request payload carries the allowlisted `query` only.
#[test]
fn resolve_parses_documented_shape() {
    let mock = start_mock(vec![(200, SEARCH_BODY.to_string())]);

    let resolved = client(mock.port)
        .resolve_library_id("mongodb connecting")
        .expect("resolve succeeds against local mock");

    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].library_id, "/mongodb/docs");
    assert_eq!(resolved[0].title.as_deref(), Some("MongoDB Docs"));
    assert_eq!(resolved[0].description.as_deref(), Some("Official MongoDB documentation"));
    assert_eq!(resolved[0].trust_score, Some(9));
    assert_eq!(resolved[0].code_snippets, Some(500));
    assert_eq!(resolved[0].versions, vec!["8.0", "7.0"]);
    assert_eq!(resolved[1].library_id, "/vercel/next.js");
    assert_eq!(resolved[1].versions, vec!["16", "15"]);

    // Payload allowlist for resolve: `query` only, no auth by default.
    let captured = mock.captured.lock().expect("captured lock").clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].method, "GET");
    let (path, params) = split_captured_url(&captured[0].url);
    assert_eq!(path, "/v1/search");
    assert_eq!(
        params,
        vec![("query".to_string(), "mongodb+connecting".to_string())],
        "resolve payload carries the allowlisted query only (ureq encodes \n         form-urlencoded spaces as `+`; server decodes back to 'mongodb connecting')"
    );
    assert_eq!(captured[0].authorization, None, "no Authorization header by default");
}

/// 2. v2 docs fetch → VersionedDoc fields complete: both snippet lists merged in
///    provider rank order (`ordinal = rank - 1`), `codeList[0].code` as the
///    code, `codeId`/`pageId` as the locator, `codeDescription` for a snippet
///    with no code block, and the `version` block feeding the served pin.
#[test]
fn docs_fetch_maps_versioned_doc_fields() {
    let mock = start_mock(vec![(200, DOC_BODY.to_string())]);

    let doc = client(mock.port)
        .get_library_docs("/mongodb/docs", "connecting", Some("8.0".to_string()), Some(4096))
        .expect("docs fetch succeeds against local mock");

    assert_eq!(doc.library_id, "/mongodb/docs");
    assert_eq!(doc.topic, "connecting");
    assert_eq!(doc.requested_version.as_deref(), Some("8.0"));
    assert_eq!(doc.served_version.as_deref(), Some("8.0"));
    assert_eq!(doc.served_version_status.as_deref(), Some("verified"));
    assert_eq!(doc.chunks.len(), 3, "two code snippets + one prose snippet");

    // Ranked code snippet: title, first code block, language, locator + URL.
    assert_eq!(doc.chunks[0].ordinal, 0);
    assert_eq!(doc.chunks[0].title.as_deref(), Some("Queries"));
    assert_eq!(doc.chunks[0].code.as_deref(), Some("db.find({})"));
    assert_eq!(doc.chunks[0].code_language.as_deref(), Some("mongosh"));
    assert_eq!(doc.chunks[0].source_locator, "https://github.com/mongodb/docs");
    assert_eq!(
        doc.chunks[0].github_url.as_deref(),
        Some("https://github.com/mongodb/docs")
    );

    // Second code snippet ships no `codeId` → documented locator-template
    // fallback (a retrieval pointer, never invented content).
    assert_eq!(doc.chunks[1].ordinal, 1);
    assert_eq!(doc.chunks[1].title.as_deref(), Some("Connection string"));
    assert_eq!(
        doc.chunks[1].code.as_deref(),
        Some("let uri = \"mongodb://localhost:27017\";")
    );
    assert_eq!(doc.chunks[1].code_language.as_deref(), Some("rust"));
    assert_eq!(
        doc.chunks[1].source_locator,
        "context7:///mongodb/docs/connecting#1",
        "locator template fallback (documented, never invented content)"
    );
    assert_eq!(doc.chunks[1].github_url, None);

    // Prose snippet: breadcrumb is the title, `content` the body, `pageId` the
    // locator, no code language and no URL (it is not a code block).
    assert_eq!(doc.chunks[2].ordinal, 2, "the prose snippet is rank 3");
    assert_eq!(doc.chunks[2].title.as_deref(), Some("Connecting overview"));
    assert_eq!(
        doc.chunks[2].code.as_deref(),
        Some("The driver opens one connection pool per client.")
    );
    assert_eq!(doc.chunks[2].code_language, None);
    assert_eq!(doc.chunks[2].source_locator, "https://github.com/mongodb/docs");
    assert_eq!(doc.chunks[2].github_url, None);
    assert_rfc3339(&doc.fetched_at);
}

/// 3. The v2 `version` block decides the banner: a VERIFIED pin (served ==
///    requested) reports the served version with no mismatch/unknown banner, an
///    UNVERIFIED served version is disclosed as a mismatch, and an absent
///    version block stays the documented version-unknown banner.
#[test]
fn served_version_banner_both_paths() {
    let mock = start_mock(vec![
        (200, DOC_BODY.to_string()),
        (200, DOC_BODY_UNVERIFIED.to_string()),
        (200, DOC_BODY_NO_VERSION.to_string()),
    ]);
    let docs_client = client(mock.port);

    let doc = docs_client
        .get_library_docs("/mongodb/docs", "connecting", Some("8.0".to_string()), None)
        .expect("verified docs fetch");
    assert_eq!(doc.served_version.as_deref(), Some("8.0"));
    assert_eq!(
        doc.served_version_banner(),
        "context7 /mongodb/docs [connecting]: served version 8.0 (requested 8.0)",
        "a verified pin reports the served version, never a mismatch banner"
    );
    assert!(!doc.served_version_banner().contains("UNVERIFIED"));

    let doc_unverified = docs_client
        .get_library_docs("/mongodb/docs", "connecting", Some("8.0.1".to_string()), None)
        .expect("unverified docs fetch");
    assert_eq!(doc_unverified.served_version.as_deref(), Some("8.0"));
    assert_eq!(doc_unverified.served_version_status.as_deref(), Some("unverified"));
    assert_eq!(
        doc_unverified.served_version_banner(),
        "context7 /mongodb/docs [connecting]: served version 8.0 is UNVERIFIED (requested \
         8.0.1); treat contents as latest-at-fetch, not pinned",
        "an unverified served version is never presented as pinned"
    );

    let doc_unknown = docs_client
        .get_library_docs("/mongodb/docs", "connecting", Some("8.0.1".to_string()), None)
        .expect("version-less docs fetch");
    assert_eq!(doc_unknown.served_version, None);
    assert_eq!(doc_unknown.served_version_status, None);
    assert_eq!(
        doc_unknown.served_version_banner(),
        "context7 /mongodb/docs [connecting]: VERSION UNKNOWN - provider did not report \
         a served version (requested 8.0.1); treat contents as latest-at-fetch, not pinned"
    );
}

/// 4. Payload discipline: docs requests carry ONLY the v2 allowlist (`query`,
///    `libraryId`, `type=json`, plus `version` when one is pinned), on the v2
///    path. The token budget is a CLIENT-side cap now, so it never travels —
///    and the library id goes in the `libraryId` parameter, not the path.
#[test]
fn docs_payload_carries_only_allowed_params() {
    let mock = start_mock(vec![
        (200, DOC_BODY.to_string()),
        (200, DOC_BODY.to_string()),
    ]);
    let docs_client = client(mock.port);

    docs_client
        .get_library_docs("/mongodb/docs", "connecting", None, Some(4096))
        .expect("first docs fetch");
    docs_client
        .get_library_docs("/mongodb/docs", "connecting", Some("8.0".to_string()), Some(512))
        .expect("second docs fetch");

    let captured = mock.captured.lock().expect("captured lock").clone();
    assert_eq!(captured.len(), 2);
    let (path, params) = split_captured_url(&captured[0].url);
    assert_eq!(path, "/v2/context");
    assert_eq!(
        params,
        vec![
            ("query".to_string(), "connecting".to_string()),
            ("libraryId".to_string(), "%2Fmongodb%2Fdocs".to_string()),
            ("type".to_string(), "json".to_string()),
        ],
        "no version requested → no version param, and the token budget is not a wire parameter"
    );
    let (path, params) = split_captured_url(&captured[1].url);
    assert_eq!(path, "/v2/context");
    assert_eq!(
        params,
        vec![
            ("query".to_string(), "connecting".to_string()),
            ("libraryId".to_string(), "%2Fmongodb%2Fdocs".to_string()),
            ("type".to_string(), "json".to_string()),
            ("version".to_string(), "8.0".to_string()),
        ],
        "version requested → exact version param appended"
    );
}

/// 5. Authorization: absent by default; exact `Bearer <key>` when injected
///    (README:59 documents the bearer form).
#[test]
fn auth_header_absent_by_default_bearer_when_injected() {
    let mock = start_mock(vec![
        (200, DOC_BODY.to_string()),
        (200, DOC_BODY.to_string()),
    ]);
    let plain = client(mock.port);
    let keyed = client(mock.port).with_api_key("ctx7-test-key");

    plain
        .get_library_docs("/mongodb/docs", "connecting", None, Some(4096))
        .expect("plain docs fetch");
    keyed
        .get_library_docs("/mongodb/docs", "connecting", None, Some(4096))
        .expect("keyed docs fetch");

    let captured = mock.captured.lock().expect("captured lock").clone();
    assert_eq!(captured.len(), 2);
    for request in &captured {
        let (path, _params) = split_captured_url(&request.url);
        assert_eq!(path, "/v2/context", "both calls use the v2 docs endpoint");
    }
    assert_eq!(
        captured[0].authorization, None,
        "no Authorization header unless an api_key was injected"
    );
    assert_eq!(
        captured[1].authorization.as_deref(),
        Some("Bearer ctx7-test-key"),
        "exact documented bearer form when injected"
    );
}

/// 6. 429 → RateLimited; connection refused → Offline; in both failure cases
///    the answer carries no invented docs (an Err, nothing else).
#[test]
fn rate_limited_and_offline_map_gracefully() {
    let rate_limited_mock = start_mock(vec![(429, "slow down".to_string())]);
    let err = client(rate_limited_mock.port)
        .get_library_docs("/mongodb/docs", "connecting", None, Some(4096))
        .expect_err("429 must not produce docs");
    assert!(matches!(err, Ctx7Error::RateLimited), "got: {err:?}");

    // Connection refused: bind, take the port, drop the listener.
    let dead_bind = tiny_http::Server::http(("127.0.0.1", 0)).expect("bind");
    let dead_port = dead_bind.server_addr().to_ip().expect("tcp listener").port();
    drop(dead_bind);

    let err = client(dead_port)
        .get_library_docs("/mongodb/docs", "connecting", None, Some(4096))
        .expect_err("refused connection must not produce docs");
    match err {
        Ctx7Error::Offline { cause } => {
            assert!(!cause.is_empty(), "cause documented for the honest banner");
        }
        other => panic!("expected Offline, got {other:?}"),
    }
}

/// 7. Schema mismatch → `Ctx7Error::SchemaMismatch` whose detail carries the
///    ≤1KiB raw body excerpt for the honest banner (bound pinned by unit
///    tests on `bound_excerpt`).
#[test]
fn schema_mismatch_carries_bounded_excerpt() {
    let mock = start_mock(vec![(200, malformed_body())]);

    let err = client(mock.port)
        .get_library_docs("/mongodb/docs", "connecting", None, Some(4096))
        .expect_err("malformed body must not produce docs");

    match err {
        Ctx7Error::SchemaMismatch { detail } => {
            assert!(
                detail.contains("json parse failed"),
                "cause named for the honest banner: {detail}"
            );
            assert!(detail.contains("<html>gateway oops"), "raw excerpt included: {detail}");
            assert!(
                detail.len() <= 1024 + 200,
                "excerpt kept bounded (unit test pins the exact 1KiB cap): len={}",
                detail.len()
            );
        }
        other => panic!("expected SchemaMismatch, got {other:?}"),
    }
}
