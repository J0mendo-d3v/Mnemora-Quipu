//! Public value contracts and wire-parsing for the context7 reader (task
//! T11 prep [S10]; docs/plan.md §2 D26, D25, D28).
//!
//! Documentation sources (D7a citation discipline):
//! - Upstream README, fetched once (single parent-authorized read-only GET,
//!   `raw.githubusercontent.com/Upstash/context7` branch `master`, since branch
//!   `main` answers 404; 2026-12-01): line 59 — server
//!   `https://mcp.context7.com/mcp`, API key via
//!   `Authorization: Bearer YOUR_API_KEY`; lines 104/108–114 — library IDs like
//!   `/mongodb/docs`, `/vercel/next.js`, `resolve-library-id` takes `query` =
//!   "The user's question or task (used to rank results by relevance)"; line 47
//!   — API keys come from the provider dashboard (caller/env injected here;
//!   NEVER persisted into the store, never in the DB).
//! - The v2 docs contract below comes from the provider's own OpenAPI document
//!   (`https://context7.com/openapi.json`) plus one live response for
//!   `/serde-rs/serde` captured by the parent task on 2026-12-06:
//!   `GET {base}/v2/context?query=&libraryId=[&version][&type=json]` answers
//!   `{libraryId, codeSnippets:[{codeTitle, codeDescription, codeLanguage,
//!   codeTokens, codeId, pageTitle, codeList:[{language,code}], rank}],
//!   infoSnippets:[{pageId, breadcrumb, content, contentTokens, rank}],
//!   version?:{libraryId, requested, served, status}}`. There is NO
//!   `error_code` envelope: errors are HTTP status codes (400/401/402/403/404,
//!   202 accepted, 301 redirect), so `error.rs` owns that mapping and this
//!   module owns the body.
//! - The v1 docs endpoint (`GET /v1/{library_id}`) is DROPPED: it answers
//!   `text/plain` by default now (live: `content-type: text/plain; nosniff`, a
//!   markdown body), which is exactly the schema mismatch that made the first
//!   real `evidence_fetch` fail. Nothing falls back to it; the v1 *search*
//!   endpoint (`/v1/search`) is unchanged and still resolves library ids.
//!
//! Any structural deviation from the v2 shape maps to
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
/// served AND whether it verified the pin (`version.status`, S10/D26).
///
/// Three documented banner paths (exact strings asserted in tests):
///
/// - `served_version = Some(v)` and verified (`status` absent or `verified`) →
///   a real pin, naming requested and served so a mismatch is visible:
///   "context7 {library_id} [{topic}]: served version {v} (requested
///   {requested|any})"
/// - `served_version = Some(v)` and NOT verified (e.g. `unverified`) → the
///   mismatch banner: the provider's word for a version it did not verify is
///   never presented as a pin:
///   "context7 {library_id} [{topic}]: served version {v} is UNVERIFIED
///   (requested {requested|any}); treat contents as latest-at-fetch, not
///   pinned"
/// - `served_version = None` (no `version` block, or a block without `served`)
///   → version-unknown: "context7 {library_id} [{topic}]: VERSION UNKNOWN -
///   provider did not report a served version (requested {requested|any});
///   treat contents as latest-at-fetch, not pinned"
///
/// (ASCII inside the templates so telemetry/log pipelines stay plain.)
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

/// Wire `GET /v2/context?type=json` (live shape + OpenAPI, module header).
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct DocsV2Wire {
    /// Required: the resource the provider answered for. A v2 body without it
    /// is a schema mismatch (a `text/plain` body lands here, which is exactly
    /// the live v1 defect this endpoint replaces).
    library_id: String,
    /// Code snippets, ranked by the provider (`rank`, 1-based).
    #[serde(default)]
    code_snippets: Vec<CodeSnippetWire>,
    /// Prose snippets (page content without code), ranked in the SAME sequence
    /// as `codeSnippets` — both lists share one rank space.
    #[serde(default)]
    info_snippets: Vec<InfoSnippetWire>,
    /// Optional requested/served version block; absence → version-unknown.
    #[serde(default)]
    version: Option<VersionWire>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodeSnippetWire {
    #[serde(default)]
    code_title: Option<String>,
    #[serde(default)]
    code_description: Option<String>,
    #[serde(default)]
    code_language: Option<String>,
    /// Provider token cost of this snippet (the client-side budget unit).
    #[serde(default)]
    code_tokens: Option<u64>,
    /// Provider snippet identity, e.g. a GitHub docs URL.
    #[serde(default)]
    code_id: Option<String>,
    /// The snippet's code blocks; the first one is the snippet's code.
    #[serde(default)]
    code_list: Vec<CodeLineWire>,
    /// Provider 1-based ordering rank across BOTH snippet lists.
    #[serde(default)]
    rank: Option<u64>,
}

#[derive(serde::Deserialize)]
struct CodeLineWire {
    #[serde(default)]
    code: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InfoSnippetWire {
    /// Provider page identity of the prose snippet.
    #[serde(default)]
    page_id: Option<String>,
    /// The snippet's heading inside its page (our chunk title).
    #[serde(default)]
    breadcrumb: Option<String>,
    /// Prose body.
    #[serde(default)]
    content: Option<String>,
    /// Provider token cost of this snippet (the client-side budget unit).
    #[serde(default)]
    content_tokens: Option<u64>,
    #[serde(default)]
    rank: Option<u64>,
}

/// The v2 `version` block (requested/served pinning, S10/D26). `status` is the
/// provider's verification verdict: a `verified` served version is a pin;
/// anything else (`unverified`) is disclosed by the banner, never presented as
/// pinned. The block also echoes `libraryId`/`requested`; both are ignored on
/// purpose — `VersionedDoc` records what the CALLER requested, so a provider
/// echo can never rewrite our pin record.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionWire {
    #[serde(default)]
    served: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

/// One documentation chunk (parent task T11 field contract, v2 mapping).
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DocChunk {
    /// Provider ordering index: `rank - 1` (the provider's own 1-based rank
    /// across both snippet lists), or the merged position when a snippet ships
    /// no rank.
    pub ordinal: usize,
    /// Chunk title: a code snippet's `codeTitle`, a prose snippet's breadcrumb.
    pub title: Option<String>,
    /// Snippet body: a code snippet's first `codeList[].code` (the
    /// `codeDescription` when it ships no code block), a prose snippet's
    /// `content`.
    pub code: Option<String>,
    /// Language annotation for `code`, when reported (`codeLanguage`).
    pub code_language: Option<String>,
    /// Provider locator (`codeId` for code, `pageId` for prose) or — when the
    /// provider reports none — the deterministic [`LOCATOR_TEMPLATE`] fallback
    /// (a retrieval pointer, never invented content).
    pub source_locator: String,
    /// Provider URL of the snippet (`codeId`; prose snippets carry none).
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
    /// Version the provider served, as the provider reported it. `None` =
    /// documented version-unknown → readers MUST use the banner; contents are
    /// latest-at-fetch, not pinned.
    pub served_version: Option<String>,
    /// The provider's verdict on that served version (v2 `version.status`, e.g.
    /// `verified` / `unverified`). `None` when the provider reported no status;
    /// a non-verified value makes the banner disclose the mismatch instead of
    /// presenting the version as pinned.
    pub served_version_status: Option<String>,
    /// Chunks in provider rank order.
    pub chunks: Vec<DocChunk>,
    /// RFC3339 UTC fetch instant (engine D25/D28 timestamp shape).
    pub fetched_at: String,
}

impl VersionedDoc {
    /// Filled banner (requested+servida, S10): the three exact documented
    /// templates from the module header (verified pin / unverified mismatch /
    /// version unknown).
    pub fn served_version_banner(&self) -> String {
        match &self.served_version {
            Some(v) if self.is_verified_version() => format!(
                "context7 {} [{}]: served version {} (requested {})",
                self.library_id,
                self.topic,
                v,
                requested_label(&self.requested_version)
            ),
            Some(v) => format!(
                "context7 {} [{}]: served version {} is UNVERIFIED (requested {}); \
                 treat contents as latest-at-fetch, not pinned",
                self.library_id,
                self.topic,
                v,
                requested_label(&self.requested_version)
            ),
            None => version_unknown_banner(&self.library_id, &self.topic, &self.requested_version),
        }
    }

    /// Did the provider VERIFY the served version? A reported version without a
    /// status is a pin (the provider said nothing against it); any status other
    /// than `verified` is not.
    fn is_verified_version(&self) -> bool {
        match self.served_version_status.as_deref() {
            None => true,
            Some(status) => status.trim().eq_ignore_ascii_case("verified"),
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

/// Parse a docs response body (v2 `GET /v2/context?type=json`) →
/// `VersionedDoc`.
///
/// Mapping (documented, asserted in tests): `codeSnippets` and `infoSnippets`
/// share ONE provider rank space, so both become [`DocChunk`]s ordered by
/// `rank` (ties keep the provider's listing order) with `ordinal = rank - 1`;
/// a snippet without a rank falls back to its position.
///
/// `tokens_limit` is a CLIENT-side budget: v2 has no server parameter for a
/// token total, so the provider's own costs
/// (`codeTokens`/`contentTokens`) are summed in rank order and everything past
/// the budget is dropped entirely (never truncated mid-snippet — no invented
/// content). The best-ranked snippet is always kept, because a budget too small
/// for one snippet would otherwise return an empty (indistinguishable from
/// failed) document.
pub(crate) fn parse_versioned_doc(
    body: &str,
    library_id: &str,
    topic: &str,
    requested_version: Option<String>,
    tokens_limit: Option<u64>,
) -> Result<VersionedDoc, Ctx7Error> {
    let wire: DocsV2Wire = serde_json::from_str(body).map_err(|e| Ctx7Error::SchemaMismatch {
        detail: schema_mismatch_detail(&format!("docs: json parse failed: {e}"), body),
    })?;
    // `DocsV2Wire::library_id` is required for exactly this check — a
    // `text/plain` body (the live v1 answer, and the defect this endpoint
    // replaces) has no `libraryId` and fails above.
    let DocsV2Wire { library_id: _answered_for, code_snippets, info_snippets, version } = wire;
    let mut ranked: Vec<(u64, u64, DocChunk)> = Vec::new();
    for snippet in code_snippets {
        // Provider cost, and `codeList[0].code` as the snippet's code (the
        // description is the fallback when the snippet ships no code block).
        let tokens = snippet.code_tokens.unwrap_or(0);
        let code = snippet
            .code_list
            .into_iter()
            .next()
            .and_then(|line| line.code)
            .or_else(|| snippet.code_description.clone());
        ranked.push((
            snippet.rank.unwrap_or(u64::MAX),
            tokens,
            DocChunk {
                // Filled below, once the rank order is known.
                ordinal: 0,
                title: snippet.code_title,
                code,
                code_language: snippet.code_language,
                source_locator: snippet.code_id.clone().unwrap_or_default(),
                github_url: snippet.code_id,
            },
        ));
    }
    for snippet in info_snippets {
        ranked.push((
            snippet.rank.unwrap_or(u64::MAX),
            snippet.content_tokens.unwrap_or(0),
            DocChunk {
                ordinal: 0,
                // A prose snippet's heading is the breadcrumb; its body is the
                // content. No language: it is not a code block.
                title: snippet.breadcrumb,
                code: snippet.content,
                code_language: None,
                source_locator: snippet.page_id.unwrap_or_default(),
                github_url: None,
            },
        ));
    }
    // Provider rank order; `sort_by_key` is stable, so equal ranks keep the
    // order the provider listed them in.
    ranked.sort_by_key(|(rank, ..)| *rank);

    let mut chunks: Vec<DocChunk> = Vec::new();
    let mut spent = 0u64;
    for (position, (rank, tokens, mut chunk)) in ranked.into_iter().enumerate() {
        // `ordinal = rank - 1` (the provider's own 1-based ordering); a snippet
        // without a rank falls back to its position in the merged order.
        chunk.ordinal = if rank == u64::MAX {
            position
        } else {
            rank.saturating_sub(1) as usize
        };
        if let Some(limit) = tokens_limit
            && !chunks.is_empty()
            && spent + tokens > limit
        {
            break;
        }
        spent += tokens;
        // A snippet with no provider locator gets the deterministic documented
        // template (a retrieval pointer, never invented content).
        if chunk.source_locator.is_empty() {
            chunk.source_locator = fill_locator(library_id, topic, chunk.ordinal);
        }
        chunks.push(chunk);
    }
    let (served_version, served_version_status) = match version {
        Some(version) => (version.served, version.status),
        None => (None, None),
    };
    Ok(VersionedDoc {
        library_id: library_id.to_string(),
        topic: topic.to_string(),
        requested_version,
        served_version,
        served_version_status,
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

    /// Real live v2 docs shape (`GET /v2/context?type=json` for
    /// `/serde-rs/serde`, captured 2026-12-06): `codeSnippets` ranks 1, 2, 3, 5
    /// and one `infoSnippets` entry at rank 4 — the two lists share ONE rank
    /// space — plus a `version` block, one snippet that ships no `codeList`, and
    /// one whose snippet carries tokens.
    const DOC_BODY: &str = r####"{"libraryId":"/serde-rs/serde",
      "codeSnippets":[
        {"codeTitle":"Trait Deserialize","codeDescription":"A trait that deserializes a value.",
         "codeLanguage":"APIDOC","codeTokens":356,"codeId":"https://github.com/serde-rs/serde",
         "pageTitle":"serde::de","codeList":[{"language":"APIDOC","code":"## Trait Deserialize"}],
         "generationDate":"2026-11-10T00:19:30.080Z","rank":1},
        {"codeTitle":"Manual Deserialize implementation","codeDescription":"Shows a manual impl.",
         "codeLanguage":"rust","codeTokens":265,"codeId":"https://github.com/serde-rs/serde",
         "codeList":[{"language":"rust","code":"impl<'de> Deserialize<'de> for Ipv4Addr {}"}],"rank":2},
        {"codeTitle":"Description-only snippet","codeDescription":"Only a description, no code list.",
         "codeLanguage":"rust","codeTokens":100,
         "codeId":"https://github.com/serde-rs/serde/blob/master/x.md","codeList":[],"rank":3},
        {"codeTitle":"Serialize and deserialize a Point","codeDescription":"Complete example.",
         "codeLanguage":"rust","codeTokens":256,
         "codeId":"https://github.com/serde-rs/serde/blob/master/crates-io.md",
         "codeList":[{"language":"rust","code":"let p = Point { x: 1, y: 2 };"}],"rank":5}],
      "infoSnippets":[
        {"pageId":"https://github.com/serde-rs/serde","breadcrumb":"Example: manual impl",
         "content":"## Example: manual Deserialize implementation","contentTokens":192,"rank":4}],
      "version":{"libraryId":"/serde-rs/serde","requested":"1.0.200","served":"1.0.200",
                 "status":"verified"}}"####;

    /// v2 mapping: both snippet lists become chunks in ONE rank order
    /// (`ordinal = rank - 1`), the code is `codeList[0].code`, the description
    /// is the code fallback, locators come from `codeId`/`pageId`, and the
    /// version block fills served/status.
    #[test]
    fn docs_v2_body_maps_snippets_in_rank_order() {
        let doc = parse_versioned_doc(DOC_BODY, "/serde-rs/serde", "deserialize", Some("1.0.200".into()), None)
            .expect("parses");
        assert_eq!(doc.library_id, "/serde-rs/serde");
        assert_eq!(doc.topic, "deserialize");
        assert_eq!(doc.requested_version.as_deref(), Some("1.0.200"));
        assert_eq!(doc.served_version.as_deref(), Some("1.0.200"));
        assert_eq!(doc.served_version_status.as_deref(), Some("verified"));
        assert_eq!(doc.chunks.len(), 5, "four code snippets + one prose snippet");

        // Provider rank order, not list order: the prose snippet (rank 4) sits
        // between rank 3 and rank 5.
        let titles: Vec<&str> = doc.chunks.iter().map(|c| c.title.as_deref().unwrap_or("")).collect();
        assert_eq!(
            titles,
            vec![
                "Trait Deserialize",
                "Manual Deserialize implementation",
                "Description-only snippet",
                "Example: manual impl",
                "Serialize and deserialize a Point",
            ]
        );
        let ordinals: Vec<usize> = doc.chunks.iter().map(|c| c.ordinal).collect();
        assert_eq!(ordinals, vec![0, 1, 2, 3, 4], "ordinal = rank - 1");

        // Code snippet: first codeList entry is the code, codeId is both the
        // locator and the reported URL, codeLanguage is carried.
        assert_eq!(doc.chunks[0].code.as_deref(), Some("## Trait Deserialize"));
        assert_eq!(doc.chunks[0].code_language.as_deref(), Some("APIDOC"));
        assert_eq!(doc.chunks[0].source_locator, "https://github.com/serde-rs/serde");
        assert_eq!(
            doc.chunks[0].github_url.as_deref(),
            Some("https://github.com/serde-rs/serde")
        );
        // No codeList → the description is the snippet's code.
        assert_eq!(
            doc.chunks[2].code.as_deref(),
            Some("Only a description, no code list.")
        );
        // Prose snippet: breadcrumb is the title, pageId the locator, no URL and
        // no code language (it is not a code block).
        assert_eq!(doc.chunks[3].code.as_deref(), Some("## Example: manual Deserialize implementation"));
        assert_eq!(doc.chunks[3].source_locator, "https://github.com/serde-rs/serde");
        assert_eq!(doc.chunks[3].github_url, None);
        assert_eq!(doc.chunks[3].code_language, None);

        // RFC3339 shape parity with timefmt (20 chars, ends with Z).
        assert_eq!(doc.fetched_at.len(), 20);
        assert!(doc.fetched_at.ends_with('Z'));

        // Mirror + cache records keep tracking the same doc.
        let raw = "raw provider body bytes";
        let mirror = doc.source_entry_mirror(raw);
        assert_eq!(mirror.source_type, "context7");
        assert_eq!(mirror.uri, "/serde-rs/serde");
        assert_eq!(mirror.version_label.as_deref(), Some("1.0.200"));
        assert_eq!(mirror.locator_template, LOCATOR_TEMPLATE);
        assert_eq!(mirror.content_hash, crate::digest::fnv1a64_hex(raw.as_bytes()));
        let cache = TopicCacheEntry::from_versioned_doc(&doc, raw.len() as u64);
        assert_eq!(cache.served_version.as_deref(), Some("1.0.200"));
        assert_eq!(cache.doc_minsize, raw.len() as u64);
    }

    /// Empty v2 arrays are a valid (empty) topic, not a mismatch; a snippet
    /// without a locator gets the deterministic template.
    #[test]
    fn docs_v2_empty_and_unlocated_snippets_stay_honest() {
        let body = r#"{"libraryId":"/x/y","codeSnippets":[
            {"codeTitle":"No id","code":null,"codeDescription":null,"rank":1,"codeList":[]}],
            "infoSnippets":[]}"#;
        let doc = parse_versioned_doc(body, "/x/y", "topic", None, None).expect("parses");
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].source_locator, "context7:///x/y/topic#0");
        assert_eq!(doc.chunks[0].code, None);
        assert_eq!(doc.served_version, None, "no version block → version unknown");
        assert_eq!(doc.served_version_status, None);

        let empty = parse_versioned_doc(
            r#"{"libraryId":"/x/y","codeSnippets":[],"infoSnippets":[]}"#,
            "/x/y",
            "topic",
            None,
            None,
        )
        .expect("an empty topic parses");
        assert!(empty.chunks.is_empty());
    }

    /// A `text/plain` body (the live v1 answer this endpoint replaces) and a
    /// JSON body without `libraryId` are schema mismatches carrying the bounded
    /// raw excerpt.
    #[test]
    fn non_v2_bodies_are_schema_mismatch() {
        let markdown = format!("### MapAccessDeserializer::new\n\n{}", "body ".repeat(400));
        for body in [
            markdown.as_str(),
            r#"{"results":[{"id":"/x"}]}"#,
            "not json at all",
            "<html>five hundred",
        ] {
            let err = parse_versioned_doc(body, "/x/y", "topic", None, None).unwrap_err();
            match &err {
                Ctx7Error::SchemaMismatch { detail } => {
                    assert!(detail.contains("raw body excerpt"), "body {body:?}: {detail}");
                    assert!(detail.len() <= 1200, "the excerpt stays bounded: {}", detail.len());
                }
                other => panic!("schema mismatch for {body:?}, got {other:?}"),
            }
        }
    }

    /// The client-side token budget: v2 has no server token parameter, so the
    /// provider's own `codeTokens`/`contentTokens` are summed IN RANK ORDER and
    /// everything past the budget is dropped whole. The best-ranked snippet is
    /// always kept, so a tiny budget never returns an empty topic.
    #[test]
    fn tokens_limit_caps_the_snippet_sum() {
        // Ranks 1..5 cost 356, 265, 100, 192, 256 tokens.
        let under = parse_versioned_doc(DOC_BODY, "/serde-rs/serde", "deserialize", None, Some(700))
            .expect("parses");
        assert_eq!(under.chunks.len(), 2, "356 + 265 fits in 700, +100 does not");
        assert_eq!(under.chunks[1].ordinal, 1);

        let exact = parse_versioned_doc(DOC_BODY, "/serde-rs/serde", "deserialize", None, Some(913))
            .expect("parses");
        assert_eq!(exact.chunks.len(), 4, "356 + 265 + 100 + 192 = 913 fits exactly");

        let all = parse_versioned_doc(DOC_BODY, "/serde-rs/serde", "deserialize", None, Some(5000))
            .expect("parses");
        assert_eq!(all.chunks.len(), 5, "a generous budget keeps everything");

        let tiny = parse_versioned_doc(DOC_BODY, "/serde-rs/serde", "deserialize", None, Some(1))
            .expect("parses");
        assert_eq!(tiny.chunks.len(), 1, "the best-ranked snippet is always kept");
        assert_eq!(tiny.chunks[0].ordinal, 0);
    }

    /// Banner templates are exactly the documented strings (S10/D26), and the
    /// provider's `status` decides between a pin and the mismatch disclosure.
    #[test]
    fn banners_are_documented_templates() {
        let verified = VersionedDoc {
            library_id: "/mongodb/docs".into(),
            topic: "connecting".into(),
            requested_version: None,
            served_version: Some("8.0".into()),
            served_version_status: Some("verified".into()),
            chunks: vec![],
            fetched_at: timefmt::rfc3339_from_unix(0),
        };
        assert_eq!(
            verified.served_version_banner(),
            "context7 /mongodb/docs [connecting]: served version 8.0 (requested any)"
        );

        // A reported version with NO status is still a pin.
        let no_status = VersionedDoc { served_version_status: None, ..verified.clone() };
        assert_eq!(
            no_status.served_version_banner(),
            "context7 /mongodb/docs [connecting]: served version 8.0 (requested any)"
        );

        // Unverified → the mismatch banner: never presented as pinned.
        let unverified = VersionedDoc {
            requested_version: Some("8.0.1".into()),
            served_version_status: Some("unverified".into()),
            ..verified.clone()
        };
        assert_eq!(
            unverified.served_version_banner(),
            "context7 /mongodb/docs [connecting]: served version 8.0 is UNVERIFIED \
             (requested 8.0.1); treat contents as latest-at-fetch, not pinned"
        );

        let unknown = VersionedDoc {
            requested_version: Some("8.0.1".into()),
            served_version: None,
            served_version_status: None,
            ..verified
        };
        assert_eq!(
            unknown.served_version_banner(),
            "context7 /mongodb/docs [connecting]: VERSION UNKNOWN - provider did not report \
             a served version (requested 8.0.1); treat contents as latest-at-fetch, not pinned"
        );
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
}
