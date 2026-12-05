//! Compass artifact over HTTP (round `v1.3-dogfood`, task T2 [S2,S3,S4,S5];
//! `odd/tasks/v13-dogfood.md`). The engine's own `tests/compass.rs` owns the
//! projection rules; these tests pin the SURFACE the parent asked for:
//!
//! - `/summary` carries the artifact under an ADDITIVE `compass` key while the
//!   frozen totals shape stays byte-identical (PRESERVE);
//! - HSI-018 over the wire: an unchanged watermark serves the same artifact
//!   (`refreshed:false`, same `hash`), a capture after it moves the next delta;
//! - HSI-019 over the wire: every named full-refresh reason is observable
//!   (`?compass=full`, `artifact_expired`, `schema_version_changed`);
//! - S4: the artifact pays `/summary`'s byte budget — the served payload's
//!   bytes are counted by the usage counter and the artifact measures its own;
//! - S5: refreshing mints no bridge edge (`quipu_link` is the only author);
//! - `[compass] enabled = false` serves the switch alone and materializes
//!   nothing.
//!
//! Scratch state (home, data dir, fixture repo) lives in the system temp dir,
//! never in the worktree.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Daemon, expect_ok};
use rusqlite::Connection;
use serde_json::{Value, json};

/// A stable claim text, so the "the projection carries counts, not words" pin
/// has something to look for.
const CLAIM: &str = "the daemon serves the compass artifact";

/// Capture one fact. Distinct claims are distinct facts: a replay of the same
/// claim is a `duplicate` capture that writes no new row.
fn capture(daemon: &Daemon, claim: &str) {
    expect_ok(daemon.post(
        "/capture",
        json!({
            "what": claim,
            "why": "compass fixture",
            "where": "tests/compass.rs",
            "anchors": [{"node": claim, "predicate": "serves", "object": "artifact"}],
            "evidence": [{"source_type": "file", "uri": "src/compass.rs", "locator": "L1", "excerpt": "artifact"}],
        }),
    ));
}

/// Read one aggregate straight from the daemon's store (a reader connection:
/// the daemon owns the writer).
fn stored(daemon: &Daemon, sql: &str) -> i64 {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.query_row(sql, [], |row| row.get(0)).expect("read the store")
}

/// Rewrite the stored artifact's bookkeeping notes — the state an older binary
/// or a long-idle scope leaves behind, which the daemon tests cannot produce
/// through the API (the daemon writes them itself).
fn rewrite_notes(daemon: &Daemon, edit: impl FnOnce(&mut Value)) {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(5)).expect("busy timeout");
    let notes: String = conn
        .query_row(
            "SELECT notes FROM mq_reader_state WHERE \"key\" = 'compass'",
            [],
            |row| row.get(0),
        )
        .expect("the artifact row exists");
    let mut value: Value = serde_json::from_str(&notes).expect("notes are JSON");
    edit(&mut value);
    conn.execute(
        "UPDATE mq_reader_state SET notes = ?1 WHERE \"key\" = 'compass'",
        [value.to_string()],
    )
    .expect("rewrite the artifact notes");
}

fn compass(summary: &Value) -> &Value {
    summary.get("compass").expect("the summary carries the compass key")
}

// ---------------------------------------------------------------------------
// PRESERVE + S2: additive sibling key, frozen totals shape
// ---------------------------------------------------------------------------

#[test]
fn summary_adds_the_compass_key_and_keeps_the_totals_shape() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    capture(&daemon, CLAIM);

    let summary = expect_ok(daemon.get("/summary"));

    // PRESERVE: the frozen totals shape is untouched by the new sibling key.
    let totals = summary["totals"].as_object().expect("totals object");
    let expected: BTreeSet<&str> = [
        "facts_total",
        "facts_unvalidated",
        "symbols_total",
        "by_lang",
        "stale_count",
        "pending_review",
        "pending_reviews_by_kind",
        "incidents_open",
        "facts",
        "nodes",
        "edges",
        "sources",
        "pending_reviews",
    ]
    .into_iter()
    .collect();
    assert_eq!(totals.keys().map(String::as_str).collect::<BTreeSet<_>>(), expected);

    let artifact = compass(&summary);
    let keys: Vec<&str> = artifact
        .as_object()
        .expect("compass object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "bytes",
            "document",
            "enabled",
            "hash",
            "materialized_at",
            "mode",
            "reason",
            "refreshed",
            "watermark",
        ],
        "{artifact}"
    );
    assert_eq!(artifact["enabled"], json!(true));
    assert_eq!(artifact["mode"], json!("full"), "the first materialization: {artifact}");
    assert_eq!(artifact["reason"], json!("no_baseline_artifact"), "{artifact}");
    assert_eq!(artifact["refreshed"], json!(true), "{artifact}");

    let document = &artifact["document"];
    assert_eq!(document["scope"], summary["scope"], "the artifact names the scope it counted");
    assert_eq!(document["facts_total"], json!(1), "{document}");
    // The artifact and the live payload count the same graph: every shared
    // aggregate agrees, so the materialized answer can never quietly disagree
    // with the brief that served it.
    for key in [
        "facts_total",
        "facts_unvalidated",
        "stale_count",
        "nodes",
        "edges",
        "sources",
        "symbols_total",
    ] {
        assert_eq!(
            document[key], summary["totals"][key],
            "document.{key} vs totals.{key}: {summary}"
        );
    }
    assert_eq!(
        document["pending_review"], summary["totals"]["pending_review"],
        "{summary}"
    );
    assert_eq!(
        document["pending_reviews_by_kind"],
        summary["totals"]["pending_reviews_by_kind"],
        "{summary}"
    );
    assert_eq!(
        document["release_notes"],
        json!({}),
        "no sync ran, so the stage has no record: {document}"
    );
    assert_eq!(
        artifact["bytes"].as_u64().expect("byte count") as usize,
        serde_json::to_vec(document).expect("document serialises").len(),
        "the artifact measures exactly the document it carries: {artifact}"
    );
    assert_eq!(
        artifact["hash"].as_str().expect("hash").len(),
        64,
        "the hash is the document's sha256: {artifact}"
    );
    assert!(
        !artifact.to_string().contains(CLAIM),
        "counts, never the claim's words: {artifact}"
    );

    // S2: a memory written after the materialization enters the next delta.
    std::thread::sleep(Duration::from_millis(2));
    capture(&daemon, "the daemon serves the compass artifact, again");
    let moved = expect_ok(daemon.get("/summary"));
    assert_eq!(compass(&moved)["mode"], json!("delta"), "{moved}");
    assert_eq!(compass(&moved)["refreshed"], json!(true), "{moved}");
    assert_eq!(compass(&moved)["document"]["facts_total"], json!(2), "{moved}");
    assert_ne!(compass(&moved)["hash"], compass(&summary)["hash"]);
    assert_eq!(
        compass(&moved)["watermark"],
        json!(stored_string(&daemon, "SELECT MAX(updated_at) FROM mq_facts")),
        "the watermark is the newest fact the projection saw"
    );
}

/// One stored TEXT value (the watermark axis), read from the daemon's store.
fn stored_string(daemon: &Daemon, sql: &str) -> String {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.query_row(sql, [], |row| row.get(0)).expect("read the store")
}

// ---------------------------------------------------------------------------
// HSI-018 over the wire: an unchanged watermark rewrites nothing
// ---------------------------------------------------------------------------

#[test]
fn an_unchanged_watermark_serves_the_same_artifact() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    capture(&daemon, CLAIM);

    let first = expect_ok(daemon.get("/summary"));
    let second = expect_ok(daemon.get("/summary"));

    assert_eq!(compass(&second)["mode"], json!("delta"), "{second}");
    assert_eq!(compass(&second)["reason"], Value::Null, "a delta names no reason");
    assert_eq!(
        compass(&second)["refreshed"],
        json!(false),
        "nothing changed, nothing was rewritten: {second}"
    );
    assert_eq!(compass(&second)["hash"], compass(&first)["hash"]);
    assert_eq!(compass(&second)["document"], compass(&first)["document"]);
    assert_eq!(compass(&second)["materialized_at"], compass(&first)["materialized_at"]);
    assert_eq!(compass(&second)["watermark"], compass(&first)["watermark"]);
}

// ---------------------------------------------------------------------------
// HSI-019 over the wire: every named degradation is observable
// ---------------------------------------------------------------------------

#[test]
fn a_forced_refresh_is_full_and_named() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    expect_ok(daemon.get("/summary"));

    let forced = expect_ok(daemon.get("/summary?compass=full"));

    assert_eq!(compass(&forced)["mode"], json!("full"), "{forced}");
    assert_eq!(compass(&forced)["reason"], json!("forced_refresh"), "{forced}");
    assert_eq!(compass(&forced)["refreshed"], json!(true), "{forced}");
}

#[test]
fn an_expired_artifact_and_an_older_schema_are_full_and_named() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = temp.path().join("home");
    std::fs::create_dir_all(home.join(".mnemora")).expect("create the config dir");
    std::fs::write(
        home.join(".mnemora").join("config.toml"),
        "[compass]\nmax_age_seconds = 60\n",
    )
    .expect("write the compass config");
    let daemon = Daemon::spawn_with_home(&home);
    capture(&daemon, CLAIM);
    let first = expect_ok(daemon.get("/summary"));
    assert_eq!(compass(&first)["mode"], json!("full"));
    assert_eq!(compass(&first)["reason"], json!("no_baseline_artifact"));

    // The artifact a long-idle scope holds: past the 60 s window with no delta
    // activity since (nothing was written between the two reads).
    rewrite_notes(&daemon, |notes| {
        notes["materialized_at"] = json!("2000-01-01T00:00:00.000Z");
    });
    let expired = expect_ok(daemon.get("/summary"));
    assert_eq!(compass(&expired)["mode"], json!("full"), "{expired}");
    assert_eq!(compass(&expired)["reason"], json!("artifact_expired"), "{expired}");
    assert_eq!(compass(&expired)["refreshed"], json!(true), "{expired}");

    // The artifact an older binary left behind: same stream, older schema.
    rewrite_notes(&daemon, |notes| {
        notes["schema_version"] = json!(12);
    });
    let upgraded = expect_ok(daemon.get("/summary"));
    assert_eq!(compass(&upgraded)["mode"], json!("full"), "{upgraded}");
    assert_eq!(
        compass(&upgraded)["reason"],
        json!("schema_version_changed"),
        "{upgraded}"
    );
}

// ---------------------------------------------------------------------------
// S4: the artifact pays the reading surface's byte budget
// ---------------------------------------------------------------------------

#[test]
fn the_compass_pays_the_summary_byte_budget() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    capture(&daemon, CLAIM);

    let first = expect_ok(daemon.get("/summary"));
    assert_eq!(first["usage"]["calls"], json!(0), "this read is counted afterwards");
    let second = expect_ok(daemon.get("/summary"));

    let served_bytes = serde_json::to_vec(&first).expect("payload serialises").len();
    assert_eq!(second["usage"]["calls"], json!(1), "{second}");
    assert_eq!(
        second["usage"]["bytes_served"],
        json!(served_bytes),
        "the payload that carried the artifact is what the counter counted: {second}"
    );
    assert!(
        served_bytes > compass(&first)["bytes"].as_u64().expect("byte count") as usize,
        "the artifact's own bytes are part of that payload, not a discount on it"
    );
}

// ---------------------------------------------------------------------------
// S5: refreshing mints no bridge edge
// ---------------------------------------------------------------------------

#[test]
fn a_refresh_mints_no_bridge_edge() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    capture(&daemon, CLAIM);
    // The one bridge author writes this edge (`quipu_link`, D24-H3).
    expect_ok(daemon.post(
        "/link",
        json!({"from_node": "Compass Fixture", "to_node": "Compass Artifact", "kind": "justifies"}),
    ));
    let before = stored(&daemon, "SELECT COUNT(*) FROM mq_edges");
    assert_eq!(before, 1, "the linked edge exists");

    expect_ok(daemon.get("/summary"));
    std::thread::sleep(Duration::from_millis(2));
    capture(&daemon, "the daemon serves the compass artifact, again");
    expect_ok(daemon.get("/summary"));
    expect_ok(daemon.get("/summary?compass=full"));

    assert_eq!(
        stored(&daemon, "SELECT COUNT(*) FROM mq_edges"),
        before,
        "a full and a delta refresh neither mint nor delete a bridge edge"
    );
}

// ---------------------------------------------------------------------------
// `[compass] enabled = false`
// ---------------------------------------------------------------------------

#[test]
fn a_disabled_compass_serves_only_the_switch() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = temp.path().join("home");
    std::fs::create_dir_all(home.join(".mnemora")).expect("create the config dir");
    std::fs::write(
        home.join(".mnemora").join("config.toml"),
        "[compass]\nenabled = false\n",
    )
    .expect("write the compass config");
    let daemon = Daemon::spawn_with_home(&home);

    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(
        compass(&summary),
        &json!({"enabled": false}),
        "an artifact nobody refreshes must not read as a current answer: {summary}"
    );
    assert_eq!(
        stored(&daemon, "SELECT COUNT(*) FROM mq_reader_state WHERE \"key\" = 'compass'"),
        0,
        "a disabled compass stores nothing"
    );
}
