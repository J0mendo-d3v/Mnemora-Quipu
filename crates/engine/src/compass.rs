//! Compass — the standing question as a refreshed artifact over a delta
//! watermark (round `v1.3-dogfood`, task T2 [S2,S3,S4,S5];
//! `odd/tasks/v13-dogfood.md`, RE doc §6.6 / §9.2-8 / §11 HSI-018/019).
//!
//! The standing question is declared once — "what does the brain hold now" —
//! and the answer is a **deterministic projection** of the graph, never a
//! written answer: counts, per-kind totals, the pending-review count, the
//! release-notes status and the scope's canonical id. No free text, no model,
//! no summary of what the facts say (D8/D9). It is `quipu_brief`'s
//! totals/scoped-state materialized so a new session reads it in one bounded
//! payload instead of recomputing it.
//!
//! ## What is adapted, and what is refused
//!
//! RE doc §6.6: Hindsight's `mental_models` row holds a question
//! (`source_query`) plus an answer written by a model, refreshed by a delta
//! anchored on `updated_at`, with a **closed list of named reasons** for
//! degrading to a full refresh. §9.2-8 lens verdict ADAPTAR: the question, the
//! materialization, the delta watermark and the named degradation are inherited;
//! the model-written answer is refused — here the materialized answer is a
//! projection (D24-H3: a *copy* of a written answer would make the artifact a
//! second source of truth, a *projection* cannot).
//!
//! ## The watermark (HSI-018)
//!
//! The watermark is the artifact's `MAX(mq_facts.updated_at)` at
//! materialization time. A refresh reads whether any fact of the scope was
//! written after it:
//!
//! | state | mode | `refreshed` | effect on the stored document |
//! | --- | --- | --- | --- |
//! | no fact above the watermark | `delta` | `false` | byte-identical: nothing is read again, nothing is written |
//! | a fact above the watermark | `delta` | `true` | re-materialized, watermark advanced |
//!
//! One documented subtlety Hindsight states too (§6.6, the `created_before`
//! comment): the comparison is strict (`>`), and `updated_at` is SQLite's
//! millisecond clock, so a fact written in the *same millisecond* as the
//! materialization it followed is picked up by the next write's refresh, and a
//! forced full refresh (`GET /summary?compass=full`) or an `max_age_seconds`
//! window picks it up immediately. Losing a refresh is not losing data.
//!
//! **A delta re-projects instead of patching counts.** The counters are not
//! monotone — the review queue drains, the cold archive moves a fact out and a
//! revert moves it back (migration 013) — so adding a delta's counts to a stored
//! total would drift away from the graph with nothing to detect it. The delta
//! therefore decides *whether* to re-project (the observable HSI-018 contract)
//! and leaves the projection itself one deterministic computation over the
//! scope, which is what makes "the same rows produce the same bytes" true.
//!
//! ## The named degradation (HSI-019)
//!
//! Every full refresh records why, and nothing degrades silently:
//!
//! | reason | when |
//! | --- | --- |
//! | `no_baseline_artifact` | the scope has never materialized one |
//! | `structured_doc_unreadable` | the stored row exists but its document does not parse |
//! | `forced_refresh` | the caller asked (`?compass=full`) |
//! | `schema_version_changed` | the artifact was materialized on an older schema (an upgrade) |
//! | `artifact_expired` | the artifact is older than `[compass] max_age_seconds` **and** no delta activity is pending |
//!
//! Precedence runs down that table: a missing or unreadable artifact first
//! (there is no baseline to trust), then an explicit `forced_refresh`, then
//! `schema_version_changed` (the stored document was built on a schema that no
//! longer describes it), and last the clock. `max_age_seconds = 0` (the
//! default) is the documented "delta only": the clock alone never revalidates.
//! An expired artifact that DOES have delta activity takes the delta arm — the
//! watermark is what the artifact is for, not the clock.
//!
//! ## Storage: the existing reader-state stream, no migration
//!
//! The artifact rides `mq_reader_state` (migration 007) through the shared
//! [`crate::engram_reader::update_reader_state`] writer — one row per
//! `(scope, key)`, `key = "compass"`, the watermark in `last_cursor` (the
//! cursor-shaped value this table exists for) and the document plus the
//! schema/instant pair in `notes`. `last_run_at` stays NULL on purpose: `/status`
//! reads `MAX(last_run_at)` as "the last Engram pull", and materializing a
//! projection is not an Engram read. No column, no table and no schema change
//! was needed — migration 14 does not exist for this round.
//!
//! ## What it never does
//!
//! It reads the graph and writes only its own bookkeeping row: no edge is
//! minted or deleted (`quipu_link` remains the sole bridge author, D24-H3 —
//! S5), no fact is written, and no candidate is raised. The document measures
//! its own bytes ([`CompassArtifact::bytes`]) so the surface serving it pays the
//! D28-P5 budget for exactly what it carried.

use rusqlite::{Connection, OptionalExtension, params};
use ureq::serde_json::{Map, Value, json};

use crate::engram_reader::{ReaderCursor, update_reader_state};
use crate::query::{entry, home_config, parse_count, parse_switch, rfc3339_millis, section_entries};
use crate::scope::ScopeId;
use crate::store::migrations;
use crate::store::scope_bindings::ensure_scope;

/// `mq_reader_state` stream name of the materialized artifact (frozen literal).
pub const COMPASS_STATE_KEY: &str = "compass";

/// How the materialization of one call was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    /// The projection was recomputed because an artifact could not be used as
    /// is (see [`DegradeReason`]).
    Full,
    /// The projection was refreshed against the delta watermark.
    Delta,
}

impl RefreshMode {
    /// The stored/served literal (`full`, `delta`).
    pub fn as_str(self) -> &'static str {
        match self {
            RefreshMode::Full => "full",
            RefreshMode::Delta => "delta",
        }
    }
}

/// The named reason a full refresh was taken (HSI-019). The vocabulary is
/// closed: a full refresh always names one of these, and nothing else can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DegradeReason {
    /// The scope has never materialized an artifact.
    NoBaselineArtifact,
    /// The stored row exists, but its document does not parse.
    StructuredDocUnreadable,
    /// The caller explicitly asked for a full refresh.
    ForcedRefresh,
    /// The artifact was materialized on an older schema.
    SchemaVersionChanged,
    /// The artifact is older than `max_age_seconds` with no delta activity.
    ArtifactExpired,
}

impl DegradeReason {
    /// The served literal (`schema_version_changed`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            DegradeReason::NoBaselineArtifact => "no_baseline_artifact",
            DegradeReason::StructuredDocUnreadable => "structured_doc_unreadable",
            DegradeReason::ForcedRefresh => "forced_refresh",
            DegradeReason::SchemaVersionChanged => "schema_version_changed",
            DegradeReason::ArtifactExpired => "artifact_expired",
        }
    }
}

/// The `[compass]` section of `$HOME/.mnemora/config.toml` (hand-parsed by the
/// same line scanner the `[retrieval]` keys use; the daemon never writes it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompassConfig {
    /// Serve and refresh the artifact at all (default `true`).
    pub enabled: bool,
    /// Age after which an artifact with no delta activity revalidates in full;
    /// `0` (default) = never on the clock alone, delta only.
    pub max_age_seconds: u64,
}

impl Default for CompassConfig {
    fn default() -> CompassConfig {
        CompassConfig { enabled: true, max_age_seconds: 0 }
    }
}

impl CompassConfig {
    /// Config section name (`[compass]`).
    pub const CONFIG_SECTION: &'static str = "compass";
    /// Config key of [`CompassConfig::enabled`].
    pub const CONFIG_ENABLED: &'static str = "enabled";
    /// Config key of [`CompassConfig::max_age_seconds`].
    pub const CONFIG_MAX_AGE_SECONDS: &'static str = "max_age_seconds";

    /// Resolve the section from a config file body. Pure: the caller supplies
    /// the body, so the rule is testable without the user's home directory. A
    /// missing key or an unparseable value keeps its default.
    pub fn from_sources(config: Option<&str>) -> CompassConfig {
        let defaults = CompassConfig::default();
        let Some(text) = config else {
            return defaults;
        };
        let entries = section_entries(text, Self::CONFIG_SECTION);
        CompassConfig {
            enabled: entry(&entries, Self::CONFIG_ENABLED)
                .and_then(parse_switch)
                .unwrap_or(defaults.enabled),
            max_age_seconds: entry(&entries, Self::CONFIG_MAX_AGE_SECONDS)
                .and_then(parse_count)
                .map(|seconds| seconds as u64)
                .unwrap_or(defaults.max_age_seconds),
        }
    }

    /// Resolve the section from `$HOME/.mnemora/config.toml`.
    pub fn load() -> CompassConfig {
        CompassConfig::from_sources(home_config().as_deref())
    }
}

/// One materialized artifact: its identity plus the deterministic document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompassArtifact {
    /// Canonical scope id the projection counted.
    pub scope: String,
    /// `mq_schema_migrations` version the projection was built on.
    pub schema_version: i64,
    /// `MAX(mq_facts.updated_at)` at materialization time (`None` for an empty
    /// scope).
    pub watermark: Option<String>,
    /// RFC3339 UTC instant the caller's clock reported for the materialization.
    pub materialized_at: String,
    /// The projection itself: compact, key-sorted JSON, counts only.
    pub document: String,
}

impl CompassArtifact {
    /// SHA-256 of the document — the identity a reader compares to tell "the
    /// same answer" from "a new answer".
    pub fn hash(&self) -> String {
        crate::scope::sha256::hex(self.document.as_bytes())
    }

    /// Exact byte length of the document (the served-payload measurement).
    pub fn bytes(&self) -> usize {
        self.document.len()
    }
}

/// The release-notes counter the projection carries — the daemon's own stage
/// record (`pipeline::ChangelogStatus`), passed in so the engine keeps one
/// reader of that row instead of a second copy of its parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseNotesCounts {
    pub files_seen: i64,
    pub versions_found: i64,
    pub drift_candidates: i64,
}

/// Outcome of one [`refresh`]: the artifact plus how this call reached it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompassRefresh {
    pub artifact: CompassArtifact,
    pub mode: RefreshMode,
    /// The named reason, present exactly when `mode == Full` (HSI-019).
    pub reason: Option<DegradeReason>,
    /// Whether this call wrote a new artifact (`false` = the delta served the
    /// stored one byte-identically).
    pub refreshed: bool,
}

/// The artifact a scope holds, as the table stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredArtifact {
    schema_version: i64,
    materialized_at: String,
    watermark: Option<String>,
    document: String,
}

/// What the store had to offer before this call.
enum Baseline {
    Absent,
    Unreadable,
    Artifact(StoredArtifact),
}

/// Refresh (or serve) the compass artifact of `scope`.
///
/// Returns `Ok(None)` when the compass is disabled by config (nothing is
/// materialized and nothing is served). The caller supplies the clock (`now`)
/// and the release-notes counter, so the projection is a pure function of the
/// graph: one database and one timestamp always yield one artifact.
pub fn refresh(
    conn: &Connection,
    scope: &ScopeId,
    config: &CompassConfig,
    forced: bool,
    now: &str,
    release_notes: Option<ReleaseNotesCounts>,
) -> rusqlite::Result<Option<CompassRefresh>> {
    if !config.enabled {
        return Ok(None);
    }
    let canonical = scope.to_string();
    let scope_row = ensure_scope(conn, scope)?;
    let schema_version = schema_version(conn)?;
    let baseline = read_baseline(conn, scope)?;
    let pending = delta_pending(conn, scope_row, baseline.watermark())?;

    let degrade = match &baseline {
        Baseline::Absent => Some(DegradeReason::NoBaselineArtifact),
        Baseline::Unreadable => Some(DegradeReason::StructuredDocUnreadable),
        Baseline::Artifact(stored) => {
            if forced {
                Some(DegradeReason::ForcedRefresh)
            } else if stored.schema_version != schema_version {
                Some(DegradeReason::SchemaVersionChanged)
            } else if !pending && expired(config, stored, now) {
                Some(DegradeReason::ArtifactExpired)
            } else {
                None
            }
        }
    };

    // The delta arm with nothing to see: serve the stored artifact exactly as
    // materialized (byte-identical, same instant) and write nothing.
    if degrade.is_none()
        && !pending
        && let Baseline::Artifact(stored) = baseline
    {
        return Ok(Some(CompassRefresh {
            artifact: CompassArtifact {
                scope: canonical,
                schema_version: stored.schema_version,
                watermark: stored.watermark,
                materialized_at: stored.materialized_at,
                document: stored.document,
            },
            mode: RefreshMode::Delta,
            reason: None,
            refreshed: false,
        }));
    }

    let (document, watermark) = project(conn, scope_row, &canonical, release_notes)?;
    let artifact = CompassArtifact {
        scope: canonical,
        schema_version,
        watermark,
        materialized_at: now.to_owned(),
        document,
    };
    write_artifact(conn, scope, &artifact)?;
    Ok(Some(CompassRefresh {
        artifact,
        mode: if degrade.is_some() { RefreshMode::Full } else { RefreshMode::Delta },
        reason: degrade,
        refreshed: true,
    }))
}

impl Baseline {
    fn watermark(&self) -> Option<&str> {
        match self {
            Baseline::Artifact(stored) => stored.watermark.as_deref(),
            Baseline::Absent | Baseline::Unreadable => None,
        }
    }
}

/// The projection: `mq_facts.updated_at`'s maximum plus the document.
///
/// Every number is one aggregate over the caller's scope — the same aggregates
/// `/summary` serves, so the artifact and the live payload cannot disagree
/// about what a count means. Maps are key-sorted by the JSON writer, so equal
/// rows always produce equal bytes.
fn project(
    conn: &Connection,
    scope_row: i64,
    canonical: &str,
    release_notes: Option<ReleaseNotesCounts>,
) -> rusqlite::Result<(String, Option<String>)> {
    // Knowledge tables key the INTEGER scope row; the code graph and the
    // review queue key the canonical TEXT id — the two channels `/summary`
    // already draws, in the same place, so a count means one thing in both
    // surfaces.
    let counting = |sql: &'static str, keyed_by_row: bool| -> rusqlite::Result<i64> {
        if keyed_by_row {
            conn.query_row(sql, params![scope_row], |row| row.get(0))
        } else {
            conn.query_row(sql, params![canonical], |row| row.get(0))
        }
    };
    let facts_total = counting("SELECT COUNT(*) FROM mq_facts WHERE scope_id = ?1", true)?;
    let facts_unvalidated = counting(
        "SELECT COUNT(*) FROM mq_facts
         WHERE scope_id = ?1 AND lifecycle_state IN ('candidate','disputed','at_review')",
        true,
    )?;
    let stale_count = counting(
        "SELECT COUNT(*) FROM mq_facts
         WHERE scope_id = ?1 AND derived_freshness IN ('needs_review','expired','orphaned')",
        true,
    )?;
    let nodes = counting("SELECT COUNT(*) FROM mq_nodes WHERE scope_id = ?1", true)?;
    let edges = counting("SELECT COUNT(*) FROM mq_edges WHERE scope_id = ?1", true)?;
    let sources = counting("SELECT COUNT(*) FROM mq_sources WHERE scope_id = ?1", true)?;
    let symbols_total =
        counting("SELECT COUNT(*) FROM mq_code_symbols WHERE scope_id = ?1", false)?;
    let pending_review = counting(
        "SELECT COUNT(*) FROM mq_review_candidates
         WHERE scope_id = ?1 AND status = 'pending'",
        false,
    )?;
    let mut pending_reviews_by_kind = Map::new();
    {
        let mut statement = conn.prepare(
            "SELECT kind, COUNT(*) FROM mq_review_candidates
             WHERE scope_id = ?1 AND status = 'pending' GROUP BY kind ORDER BY kind",
        )?;
        let rows = statement
            .query_map(params![canonical], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (kind, pending) in rows {
            pending_reviews_by_kind.insert(kind, json!(pending));
        }
    }
    // The incident ledger is part of the same queue (round v1.5.x, T1 [S2,S5]):
    // waiting incidents are counted under the `incident` kind here too, so the
    // artifact and the live `/summary` that served it never disagree about the
    // queue's composition. Like every count in this document it describes the
    // scope at materialization time; the artifact is a refreshed projection, not
    // a live read.
    let waiting_incidents = crate::incidents::waiting_count(conn, canonical)?;
    if waiting_incidents > 0 {
        pending_reviews_by_kind.insert("incident".to_owned(), json!(waiting_incidents));
    }
    let watermark: Option<String> = conn.query_row(
        "SELECT MAX(updated_at) FROM mq_facts WHERE scope_id = ?1",
        params![scope_row],
        |row| row.get(0),
    )?;

    // No stage record is `{}` — the key is always readable, and "the stage
    // never ran" is not the same statement as "it found zero versions".
    let release_notes: Value = match release_notes {
        Some(counts) => json!({
            "files_seen": counts.files_seen,
            "versions_found": counts.versions_found,
            "drift_candidates": counts.drift_candidates,
        }),
        None => json!({}),
    };

    let document = json!({
        "scope": canonical,
        "facts_total": facts_total,
        "facts_unvalidated": facts_unvalidated,
        "stale_count": stale_count,
        "nodes": nodes,
        "edges": edges,
        "sources": sources,
        "symbols_total": symbols_total,
        "pending_review": pending_review,
        "pending_reviews_by_kind": Value::Object(pending_reviews_by_kind),
        "release_notes": release_notes,
    })
    .to_string();
    Ok((document, watermark))
}

/// Whether any fact of the scope was written after `watermark` (with no
/// watermark, any fact at all is new to the artifact).
fn delta_pending(
    conn: &Connection,
    scope_row: i64,
    watermark: Option<&str>,
) -> rusqlite::Result<bool> {
    let pending: i64 = conn.query_row(
        "SELECT COUNT(*) FROM mq_facts
         WHERE scope_id = ?1 AND (?2 IS NULL OR updated_at > ?2)",
        params![scope_row, watermark],
        |row| row.get(0),
    )?;
    Ok(pending > 0)
}

/// Whether the artifact is past the configured window (`0` = never).
fn expired(config: &CompassConfig, stored: &StoredArtifact, now: &str) -> bool {
    if config.max_age_seconds == 0 {
        return false;
    }
    let (Some(materialized), Some(now_ms)) =
        (rfc3339_millis(&stored.materialized_at), rfc3339_millis(now))
    else {
        // An unstamped artifact cannot be aged honestly; the next forced or
        // schema-driven refresh re-materializes it.
        return false;
    };
    let window = (config.max_age_seconds as i64).saturating_mul(1000);
    now_ms.saturating_sub(materialized) >= window
}

/// The stored baseline, distinguishing "never materialized" from "materialized
/// and unreadable" so HSI-019 can name both.
fn read_baseline(conn: &Connection, scope: &ScopeId) -> rusqlite::Result<Baseline> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT last_cursor, notes FROM mq_reader_state
             WHERE scope_id = ?1 AND \"key\" = ?2",
            params![scope.to_string(), COMPASS_STATE_KEY],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((watermark, notes)) = row else {
        return Ok(Baseline::Absent);
    };
    let Some(fields) = notes
        .as_deref()
        .and_then(|text| ureq::serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object)
    else {
        return Ok(Baseline::Unreadable);
    };
    let (Some(schema_version), Some(materialized_at), Some(document)) = (
        fields.get("schema_version").and_then(Value::as_i64),
        fields.get("materialized_at").and_then(Value::as_str),
        fields.get("document").and_then(Value::as_str),
    ) else {
        return Ok(Baseline::Unreadable);
    };
    if ureq::serde_json::from_str::<Value>(document).is_err() {
        return Ok(Baseline::Unreadable);
    }
    Ok(Baseline::Artifact(StoredArtifact {
        schema_version,
        materialized_at: materialized_at.to_owned(),
        watermark,
        document: document.to_owned(),
    }))
}

/// Upsert the artifact through the shared reader-state writer (one row per
/// `(scope, key)`; `last_run_at` stays NULL — see the module docs).
fn write_artifact(
    conn: &Connection,
    scope: &ScopeId,
    artifact: &CompassArtifact,
) -> rusqlite::Result<()> {
    let notes = json!({
        "schema_version": artifact.schema_version,
        "materialized_at": artifact.materialized_at,
        "document": artifact.document,
    })
    .to_string();
    update_reader_state(
        conn,
        scope,
        &ReaderCursor {
            key: COMPASS_STATE_KEY,
            last_cursor: artifact.watermark.as_deref(),
            last_run_at: None,
            notes: Some(&notes),
        },
    )?;
    Ok(())
}

/// `mq_schema_migrations` version through the migration runner's own reader,
/// mapped into the `rusqlite` result the write-transaction closures use.
fn schema_version(conn: &Connection) -> rusqlite::Result<i64> {
    migrations::schema_version(conn)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}
