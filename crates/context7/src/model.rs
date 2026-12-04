//! Public value contracts and wire-parsing for the context7 reader (task
//! T11 prep [S10]; docs/plan.md §2 D26, D25, D28).
//!
//! Documentation source (D7a citation discipline). The upstream README was
//! fetched once (single parent-authorized read-only GET,
//! `raw.githubusercontent.com/Upstash/context7` branch `master`, since
//! branch `main` answers 404; 2026-12-01) and documents the contract:
//! - README line 59: server `https://mcp.context7.com/mcp`; API key is passed
//!   via the `Authorization: Bearer YOUR_API_KEY` header (the "exact bearer
//!   form").
//! - README lines 104/108–114: library IDs like `/mongodb/docs`,
//!   `/vercel/next.js`; `resolve-library-id` takes `query` = "The user's
//!   question or task (used to rank results by relevance)"; `query-docs`
//!   takes `libraryId` + `query` (+ optional `language`).
//! - README line 47: API keys come from the provider dashboard (caller/env
//!   injected here; NEVER persisted into the store, never in the DB).
//!
//! The README does NOT document the REST JSON bodies (line 122 defers to the
//! online API guide). The wire shapes below are therefore the parent task's
//! adopted T11 field contract; any structural deviation maps to
//! [`Ctx7Error::SchemaMismatch`] with a ≤1 KiB raw excerpt — the honesty
//! guarantee (D26: no invented content). Tolerant fields (`#[serde(default)]`
//! with honest `Option`/empty defaults) parse partial shapes; missing data
//! stays missing (banner + empty parts), it is never synthesized.

use crate::digest;
use crate::error::schema_mismatch_detail;
use crate::timefmt;
use crate::Ctx7Error;

/// Mirror source_type: every context7-backed source row emulates this value
/// (F7 wiring; engine `mq_sources.source_type`).
pub const SOURCE_TYPE_CONTEXT7: &str = "context7";

/// Locator template for chunks the provider did not annotate with a
/// `source_locator` (parent task T11 mirror field). Placeholders are filled
/// at runtime with the doc's library/topic/ordinal.
pub const LOCATOR_TEMPLATE: &str = "context7://{library_id}/{topic}#{ordinal}";

/// Banner served_version meaning: the provider reported which docs version it
/// served (requested vs servida pinning, S10/D26).
///
/// `served_version = None` means the provider did NOT report a version (or
/// does not version this library's docs). Callers MUST surface
/// `VersionedDoc::served_version_banner` (the documented templates in its
/// doc comment, asserted as exact strings in tests) instead of guessing —
/// version-unknown is captured as latest-at-fetch, not pinned (D25
/// version_drift input).
///
/// Banner template (documented, asserted as exact strings in tests):
///
/// The version-unknown banner MUST be read as exactly this string, filled by
/// `VersionedDoc::served_version_banner`:
///
///   "context7 {library_id} [{topic}]: VERSION UNKNOWN - provider did not
///   report a served version (requested {requested|any}); treat contents as
///   latest-at-fetch, not pinned"
///
/// (ASCII inside the template so telemetry/log pipelines stay plain.)
///
/// Filled banner for present `served_version`:
///   "context7 {library_id} [{topic}]: served version {v} (requested
///   {requested|any})"
///
/// Wire `{"results":[...]}` (resolved search, adopted contract above).
#[derive(serde::Deserialize)]
struct SearchWire {
    /// Required: a search response without `results` is a schema mismatch.
    results: Vec<SearchResultWire>,
}

#[derive(serde::Deserialize)]
struct SearchResultWire {
    /// Required: resolution result identity (`library_id`).
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    trust_score: Option<u64>,
    #[serde(default)]
    code_snippets: Option<u64>,
    #[serde(default)]
    versions: Vec<String>,
}

/// A resolved library entry (`resolve-library-id`; README lines 108-110:
/// ranked by query relevance).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ResolvedLibrary {
    /// Context7 library ID, e.g. `/mongodb/docs` (README lines 104/112).
    pub library_id: String,
    /// Display title, when the provider reports one.
    pub title: Option<String>,
    /// Short description, when the provider reports one.
    pub description: Option<String>,
    /// Provider trust score, when reported.
    pub trust_score: Option<u64>,
    /// Available code snippets count, when reported.
    pub code_snippets: Option<u64>,
    /// Known versions the provider lists (S10/D26 requested-version input).
    pub versions: Vec<String>,
}

/// Wire `{"error_code":..,"data":{...}}` (docs, adopted contract).
#[derive(serde::Deserialize)]
struct DocsWire {
    /// Provider result code; nonzero means the provider answered with an
    /// error payload → SchemaMismatch (honest, never our words for their
    /// failure).
    #[serde(default)]
    error_code: i64,
    #[serde(default)]
    error_message: Option<String>,
    /// Required: the docs body without `data` is a schema mismatch.
    data: DocsDataWire,
}

#[derive(serde::Deserialize)]
struct DocsDataWire {
    /// Documented version field if present (parent task: served_version
    /// source; absence → version-unknown banner).
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    chunks: Vec<ChunkWire>,
}

#[derive(serde::Deserialize)]
struct ChunkWire {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    code_language: Option<String>,
    #[serde(default)]
    source_locator: Option<String>,
    #[serde(default)]
    github_url: Option<String>,
}

/// One documentation chunk (parent task T11 field contract).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DocChunk {
    /// Provider-order index (0-based).
    pub ordinal: usize,
    /// Chunk title, when the provider reports one.
    pub title: Option<String>,
    /// Code snippet body, when reported.
    pub code: Option<String>,
    /// Language annotation for `code`, when reported.
    pub code_language: Option<String>,
    /// Provider locator (e.g. a docs page anchor) or — when the provider
    /// reports none — the deterministic [`LOCATOR_TEMPLATE`] fallback
    /// (a retrieval pointer, never invented content).
    pub source_locator: String,
    /// Provider GitHub URL, when reported.
    pub github_url: Option<String>,
}

/// Versioned documentation (parent task T11 field contract; S10/D26
/// requested+servida pinning): the complete fetch record for a topic.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct VersionedDoc {
    /// The requested library resource (README lines 104/112 id form).
    pub library_id: String,
    /// The topic echoed into the payload (D26: payload = library+topic only).
    pub topic: String,
    /// Version the caller requested, when any.
    pub requested_version: Option<String>,
    /// Version the provider served. `None` = documented version-unknown →
    /// readers MUST use the banner; contents are latest-at-fetch, not pinned.
    pub served_version: Option<String>,
    /// Chunks in provider order.
    pub chunks: Vec<DocChunk>,
    /// RFC3339 UTC fetch instant (engine D25/D28 timestamp shape).
    pub fetched_at: String,
}

impl VersionedDoc {
    /// Filled banner (requested+servida, S10): exact documented template.
    ///
    /// - served known: `context7 {library_id} [{topic}]: served version {v}
    ///   (requested {any|rv})`
    /// - unknown: `context7 {library_id} [{topic}]: VERSION UNKNOWN -
    ///   provider did not report a served version (requested {any|rv});
    ///   treat contents as latest-at-fetch, not pinned`
    pub fn served_version_banner(&self) -> String {
        match &self.served_version {
            Some(v) => format!(
                "context7 {} [{}]: served version {} (requested {})",
                self.library_id,
                self.topic,
                v,
                requested_label(&self.requested_version)
            ),
            None => version_unknown_banner(&self.library_id, &self.topic, &self.requested_version),
        }
    }

    /// [`LOCATOR_TEMPLATE`] filled for one chunk of this doc (mirror wiring).
    pub fn locator(&self, ordinal: usize) -> String {
        fill_locator(&self.library_id, &self.topic, ordinal)
    }

    /// Pure-mirror row for the engine (`mq_sources` shape, F7 wiring): keeps
    /// only what the engine stores; content_hash = [`crate::digest`]
    /// emulation of the raw provider body (see `digest.rs` for why).
    pub fn source_entry_mirror(&self, raw_body: &str) -> SourceEntryMirror {
        SourceEntryMirror {
            source_type: SOURCE_TYPE_CONTEXT7.to_string(),
            uri: self.library_id.clone(),
            content_hash: digest::fnv1a64_hex(raw_body.as_bytes()),
            version_label: self.served_version.clone(),
            fetched_at: self.fetched_at.clone(),
            locator_template: LOCATOR_TEMPLATE.to_string(),
        }
    }
}

/// `"any"` label for absent requested versions inside banner templates.
fn requested_label(requested: &Option<String>) -> &str {
    requested.as_deref().unwrap_or("any")
}

fn version_unknown_banner(
    library_id: &str,
    topic: &str,
    requested_version: &Option<String>,
) -> String {
    format!(
        "context7 {} [{}]: VERSION UNKNOWN - provider did not report a served version \
         (requested {}); treat contents as latest-at-fetch, not pinned",
        library_id,
        topic,
        requested_label(requested_version)
    )
}

/// Single [`LOCATOR_TEMPLATE`] fill implementation (used by docs parsing and
/// by `VersionedDoc::locator`) — the template stays in one place.
fn fill_locator(library_id: &str, topic: &str, ordinal: usize) -> String {
    format!("context7://{}/{}#{}", library_id, topic, ordinal)
}

/// Parse a search response body → resolved libraries.
pub(crate) fn parse_search(body: &str) -> Result<Vec<ResolvedLibrary>, Ctx7Error> {
    let wire: SearchWire = serde_json::from_str(body).map_err(|e| {
        Ctx7Error::SchemaMismatch {
            detail: schema_mismatch_detail(&format!("search: json parse failed: {e}"), body),
        }
    })?;
    Ok(wire
        .results
        .into_iter()
        .map(|r| ResolvedLibrary {
            library_id: r.id,
            title: r.title,
            description: r.description,
            trust_score: r.trust_score,
            code_snippets: r.code_snippets,
            versions: r.versions,
        })
        .collect())
}

/// Parse a docs response body → `VersionedDoc` (adds fetch timestamp,
/// ordinal, requested/served versions, formatter fallbacks).
pub(crate) fn parse_versioned_doc(
    body: &str,
    library_id: &str,
    topic: &str,
    requested_version: Option<String>,
) -> Result<VersionedDoc, Ctx7Error> {
    let wire: DocsWire = serde_json::from_str(body).map_err(|e| Ctx7Error::SchemaMismatch {
        detail: schema_mismatch_detail(&format!("docs: json parse failed: {e}"), body),
    })?;
    if wire.error_code != 0 {
        return Err(Ctx7Error::SchemaMismatch {
            detail: schema_mismatch_detail(
                &format!(
                    "docs: provider error_code={} error_message={:?}",
                    wire.error_code, wire.error_message
                ),
                body,
            ),
        });
    }
    let chunks = wire
        .data
        .chunks
        .into_iter()
        .enumerate()
        .map(|(ordinal, c)| DocChunk {
            title: c.title,
            code: c.code,
            code_language: c.code_language,
            // Provider locator or the deterministic documented template
            // fallback (a retrieval pointer, never invented content).
            source_locator: c
                .source_locator
                .unwrap_or_else(|| fill_locator(library_id, topic, ordinal)),
            ordinal,
            github_url: c.github_url,
        })
        .collect();
    Ok(VersionedDoc {
        library_id: library_id.to_string(),
        topic: topic.to_string(),
        requested_version,
        served_version: wire.data.version,
        chunks,
        fetched_at: timefmt::rfc3339_now(),
    })
}

/// Append-only full-topic cache record (S10/D26 full-topic cache; D25: no
/// auto-delete — callers append, nothing prunes here).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TopicCacheEntry {
    /// Library resource as requested.
    pub library_id: String,
    /// Topic fetched.
    pub topic: String,
    /// Requested version, when any (pinning input).
    pub requested_version: Option<String>,
    /// Served version (`None` = version-unknown banner path).
    pub served_version: Option<String>,
    /// RFC3339 UTC fetch instant.
    pub fetched_at: String,
    /// Byte size of the raw served doc body (D28-P5 budget input).
    pub doc_minsize: u64,
}

impl TopicCacheEntry {
    /// Cache record for one fetch record + its raw body size.
    pub fn from_versioned_doc(doc: &VersionedDoc, doc_minsize: u64) -> Self {
        Self {
            library_id: doc.library_id.clone(),
            topic: doc.topic.clone(),
            requested_version: doc.requested_version.clone(),
            served_version: doc.served_version.clone(),
            fetched_at: doc.fetched_at.clone(),
            doc_minsize,
        }
    }
}

/// Pure duplicate of the engine `mq_sources` row shape (columns
/// `source_type`, `uri`, `content_hash`, `version`, `first_seen_at`,
/// `last_seen_at`; engine migrations 001_initial_tables.sql) so F7 can wire
/// context7 evidence into the engine without touching `crates/engine`
/// (isolation boundary, parent task). The struct keeps the parent task's
/// minimal field set: `version_label` mirrors `mq_source_versions`, the
/// fetch instant is `fetched_at` (first/last_seen semantics land with F7),
/// and the locator template is stored for downstream derivation.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct SourceEntryMirror {
    /// Engine `mq_sources.source_type` — always [`SOURCE_TYPE_CONTEXT7`].
    pub source_type: String,
    /// Engine `mq_sources.uri` = the requested library resource.
    pub uri: String,
    /// Engine `mq_sources.content_hash` — deterministic hex of the raw body
    /// (`fnv1a64:<16 hex>`; see `digest.rs` dependency audit).
    pub content_hash: String,
    /// Engine `mq_source_versions.version_label` = served version.
    pub version_label: Option<String>,
    /// RFC3339 UTC fetch instant (first_seen/last_seen semantics land with F7).
    pub fetched_at: String,
    /// [`LOCATOR_TEMPLATE`] as stored for downstream locator derivation.
    pub locator_template: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ctx7Error;

    const DOC_BODY: &str = r#"{"error_code":0,"error_message":null,"data":{"id":"/mongodb/docs","title":"MongoDB Docs","topic":"connecting","version":"8.0","chunks":[
        {"title":"Queries","code":"db.find({})","code_language":"mongosh","source_locator":"docs/queries.md","github_url":"https://github.com/mongodb/docs"},
        {"code":"let uri = \"mongodb://...\";","code_language":"rust"}]}}"#;

    /// Docs parsing: full field mapping + tolerant chunk + locator fallback.
    #[test]
    fn docs_wire_maps_all_fields() {
        let doc = parse_versioned_doc(DOC_BODY, "/mongodb/docs", "connecting", Some("8.0".into()))
            .expect("parses");
        assert_eq!(doc.library_id, "/mongodb/docs");
        assert_eq!(doc.topic, "connecting");
        assert_eq!(doc.requested_version.as_deref(), Some("8.0"));
        assert_eq!(doc.served_version.as_deref(), Some("8.0"));
        assert_eq!(doc.chunks.len(), 2);
        assert_eq!(doc.chunks[0].ordinal, 0);
        assert_eq!(doc.chunks[0].source_locator, "docs/queries.md");
        assert_eq!(
            doc.chunks[0].github_url.as_deref(),
            Some("https://github.com/mongodb/docs")
        );
        assert_eq!(doc.chunks[1].ordinal, 1);
        assert_eq!(doc.chunks[1].code_language.as_deref(), Some("rust"));
        // Tolerant chunk: missing title/locator stay none / template-filled.
        assert_eq!(doc.chunks[1].title, None);
        assert_eq!(doc.locator(1), "context7:///mongodb/docs/connecting#1");
        // RFC3339 shape parity with timefmt (20 chars, ends with Z).
        assert_eq!(doc.fetched_at.len(), 20);
        assert!(doc.fetched_at.ends_with('Z'));
    }

    /// Nonzero provider error_code → SchemaMismatch with bounded excerpt.
    #[test]
    fn provider_error_code_is_schema_mismatch() {
        let err = parse_versioned_doc(
            r#"{"error_code":404,"error_message":"library not found","data":{"chunks":[]}}"#,
            "/mongodb/docs",
            "connecting",
            None,
        )
        .unwrap_err();
        assert!(matches!(err, Ctx7Error::SchemaMismatch { .. }));
        match err {
            Ctx7Error::SchemaMismatch { detail } => {
                assert!(detail.contains("error_code=404"), "detail: {detail}");
                assert!(detail.contains("library not found"));
                assert!(detail.contains("raw body excerpt"));
            }
            other => panic!("schema mismatch expected, got {other:?}"),
        }
    }

    /// Docs body missing `data` (or wrong type) → SchemaMismatch with excerpt.
    #[test]
    fn docs_missing_data_is_schema_mismatch() {
        for body in ["{\"results\":[{\"id\":\"/x\"}]}", "not json at all", "<html>five hundred"] {
            let err = parse_versioned_doc(body, "/mongodb/docs", "connecting", None).unwrap_err();
            match &err {
                Ctx7Error::SchemaMismatch { detail } => {
                    assert!(detail.contains("raw body excerpt"), "body {body:?}: {detail}");
                }
                other => panic!("schema mismatch for {body:?}, got {other:?}"),
            }
        }
    }

    /// Search parsing maps the documented result fields; missing `results`
    /// stays a mismatch.
    #[test]
    fn search_wire_maps_fields() {
        let body = r#"{"results":[
            {"id":"/mongodb/docs","title":"MongoDB Docs","description":"Official docs",
             "trust_score":9,"code_snippets":500,"versions":["8.0","7.0"]},
            {"id":"/vercel/next.js"}
        ]}"#;
        let libs = parse_search(body).expect("parses");
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0].library_id, "/mongodb/docs");
        assert_eq!(libs[0].title.as_deref(), Some("MongoDB Docs"));
        assert_eq!(libs[0].trust_score, Some(9));
        assert_eq!(libs[0].code_snippets, Some(500));
        assert_eq!(libs[0].versions, vec!["8.0", "7.0"]);
        // Tolerant entry: only the id is required.
        assert_eq!(libs[1].library_id, "/vercel/next.js");
        assert_eq!(libs[1].title, None);
        assert!(libs[1].versions.is_empty());

        let err = parse_search("{\"nope\":true}").unwrap_err();
        assert!(matches!(err, Ctx7Error::SchemaMismatch { .. }));
    }

    /// Banner templates are exactly the documented strings (S10/D26).
    #[test]
    fn banners_are_documented_templates() {
        let doc = VersionedDoc {
            library_id: "/mongodb/docs".into(),
            topic: "connecting".into(),
            requested_version: None,
            served_version: Some("8.0".into()),
            chunks: vec![],
            fetched_at: timefmt::rfc3339_from_unix(0),
        };
        assert_eq!(
            doc.served_version_banner(),
            "context7 /mongodb/docs [connecting]: served version 8.0 (requested any)"
        );
        let plain = VersionedDoc {
            requested_version: Some("8.0.1".into()),
            served_version: None,
            ..doc
        };
        assert_eq!(
            plain.served_version_banner(),
            "context7 /mongodb/docs [connecting]: VERSION UNKNOWN - provider did not report \
             a served version (requested 8.0.1); treat contents as latest-at-fetch, not pinned"
        );
    }

    /// Mirror + cache record constructors keep every documented field in
    /// sync with the doc + raw body (F7 wiring inputs).
    #[test]
    fn mirror_and_cache_entry_roundtrip() {
        let doc = parse_versioned_doc(DOC_BODY, "/mongodb/docs", "connecting", Some("8.0".into()))
            .expect("parses");
        let raw = "raw provider body bytes";
        let mirror = doc.source_entry_mirror(raw);
        assert_eq!(mirror.source_type, SOURCE_TYPE_CONTEXT7);
        assert_eq!(mirror.source_type, "context7");
        assert_eq!(mirror.uri, "/mongodb/docs");
        assert_eq!(mirror.version_label.as_deref(), Some("8.0"));
        assert_eq!(mirror.fetched_at, doc.fetched_at);
        assert_eq!(mirror.locator_template, LOCATOR_TEMPLATE);
        assert!(mirror.content_hash.starts_with("fnv1a64:"));
        assert_eq!(
            mirror.content_hash,
            crate::digest::fnv1a64_hex(raw.as_bytes()),
            "hash of the exact raw body"
        );

        let cache = TopicCacheEntry::from_versioned_doc(&doc, raw.len() as u64);
        assert_eq!(cache.library_id, "/mongodb/docs");
        assert_eq!(cache.topic, "connecting");
        assert_eq!(cache.requested_version.as_deref(), Some("8.0"));
        assert_eq!(cache.served_version.as_deref(), Some("8.0"));
        assert_eq!(cache.fetched_at, doc.fetched_at);
        assert_eq!(cache.doc_minsize, raw.len() as u64);
    }
}
