//! The declared ontology over the wire — round v1.8.0, T3 [S6,S7]
//! (`odd/tasks/v18-resolution-kag.md` S6).
//!
//! The engine pins the rule; this target pins the daemon contract: an
//! out-of-vocabulary capture reports the proposals it queued, the queue lists them
//! under the new kind, accepting one declares the term (or a synonym of the term
//! it names), an unknown synonym is a legible `400`, and an in-vocabulary capture
//! keeps the frozen response shape.
//!
//! Every fixture lives in the temp dir; the daemon talks to no peer.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{Daemon, expect_ok};
use rusqlite::Connection;
use serde_json::{Value, json};

fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

/// Declare one term the way a reviewer's approval would, directly in the store:
/// the v1.8 upgrade path (a store whose graph already used terms) is what the
/// open-time seed covers, and a test seeds explicitly to pin the closed mode.
fn declare(daemon: &Daemon, kind: &str, term: &str) {
    let written = store(daemon)
        .execute(
            "INSERT OR IGNORE INTO mq_ontology_terms (kind, term, declared_by)
             VALUES (?1, ?2, 'review')",
            rusqlite::params![kind, term],
        )
        .expect("declare the fixture term");
    assert_eq!(written, 1, "{term} was not already declared");
}

/// Capture one fact with an evidence reference, through the real endpoint.
fn capture(daemon: &Daemon, subject: &str, predicate: &str) -> Value {
    expect_ok(daemon.post(
        "/capture",
        json!({
            "anchors": [{
                "node": subject,
                "predicate": predicate,
                "object": "the ledger",
                "text": format!("{subject} {predicate} the ledger"),
            }],
            "evidence": [{
                "source_type": "doc",
                "uri": "docs/ontology.md",
                "locator": "§1",
            }],
        }),
    ))
}

/// S6: an out-of-vocabulary predicate is written (never rejected) and the
/// response reports the proposal it queued; the queue lists it under the new kind.
#[test]
fn an_outside_predicate_is_written_and_reported_with_its_proposal() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    declare(&daemon, "predicate", "uses");
    declare(&daemon, "node_type", "topic");

    let response = capture(&daemon, "Invoice", "requires");
    assert_eq!(response["created"], json!(true), "the fact is written: {response}");
    assert_eq!(response["class"], json!("complementary"), "{response}");
    assert_eq!(response["lifecycle_state"], json!("candidate"), "{response}");
    assert_eq!(response["review_candidate_id"], Value::Null, "{response}");
    let ids = response["ontology_review_ids"]
        .as_array()
        .expect("the additive key is always present");
    assert_eq!(ids.len(), 1, "{response}");
    let first_item = &response["facts"][0];
    assert_eq!(first_item["ontology_review_ids"], json!(ids), "{response}");

    let queue = expect_ok(daemon.post("/review", json!({"kind": "ontology_term"})));
    let candidates = queue["candidates"].as_array().expect("candidates array");
    assert_eq!(candidates.len(), 1, "{queue}");
    assert_eq!(candidates[0]["id"], json!(ids[0]));
    assert_eq!(candidates[0]["kind"], json!("ontology_term"));
    assert_eq!(candidates[0]["reason"], json!("outside_declared_vocabulary"));
    assert_eq!(candidates[0]["proposed_a"], json!("requires"));
    assert!(
        candidates[0]["label"].as_str().is_some_and(|label| !label.is_empty()),
        "the queue renders a label: {queue}"
    );

    // The pending queue counts it under its kind (the /summary shape is additive).
    let summary = expect_ok(daemon.get("/summary"));
    assert_eq!(
        summary["totals"]["pending_reviews_by_kind"]["ontology_term"],
        json!(1),
        "{summary}"
    );
}

/// S6/D15: accepting the proposal declares the term, and the same predicate is
/// then in-vocabulary — a later capture queues nothing.
#[test]
fn accepting_the_proposal_declares_the_term() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    declare(&daemon, "predicate", "uses");
    declare(&daemon, "node_type", "topic");
    let response = capture(&daemon, "Invoice", "requires");
    let candidate_id = response["ontology_review_ids"][0].as_i64().expect("candidate id");

    let decided = expect_ok(daemon.post(
        "/review",
        json!({"id": candidate_id, "decision": "approve", "decided_by": "reviewer"}),
    ));
    assert_eq!(decided["reviewed"], json!(1), "{decided}");
    assert_eq!(decided["candidate"]["status"], json!("approved"), "{decided}");

    let declared: i64 = store(&daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_ontology_terms
              WHERE kind = 'predicate' AND term = 'requires' AND declared_by = 'review'",
            [],
            |row| row.get(0),
        )
        .expect("read the vocabulary");
    assert_eq!(declared, 1, "the reviewer's acceptance is the declaration");

    let again = capture(&daemon, "Invoice", "requires");
    assert_eq!(again["ontology_review_ids"], json!([]), "{again}");
}

/// S6/D15: accepting with `synonym_of` records a declared equivalence, and a
/// synonym naming an undeclared term is a `400` that says which term.
#[test]
fn a_synonym_is_declared_and_an_unknown_one_is_refused() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    declare(&daemon, "predicate", "uses");
    declare(&daemon, "node_type", "topic");
    let response = capture(&daemon, "Invoice", "consumes");
    let candidate_id = response["ontology_review_ids"][0].as_i64().expect("candidate id");

    let decided = expect_ok(daemon.post(
        "/review",
        json!({
            "id": candidate_id,
            "decision": "approve",
            "synonym_of": "Uses",
            "decided_by": "reviewer",
        }),
    ));
    assert_eq!(decided["candidate"]["status"], json!("approved"), "{decided}");
    let (synonym_of, declared_by): (Option<i64>, String) = store(&daemon)
        .query_row(
            "SELECT synonym_of, declared_by FROM mq_ontology_terms
              WHERE kind = 'predicate' AND term = 'consumes'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the synonym row");
    assert!(synonym_of.is_some(), "it points at the declared term");
    assert_eq!(declared_by, "review");

    // A synonym naming no declared term is refused, and names it.
    let second = capture(&daemon, "Invoice", "summarizes");
    let second_id = second["ontology_review_ids"][0].as_i64().expect("candidate id");
    let (status, error) = daemon.post(
        "/review",
        json!({
            "id": second_id,
            "decision": "approve",
            "synonym_of": "nowhere",
            "decided_by": "reviewer",
        }),
    );
    assert_eq!(status, 400, "{error}");
    let message = error["error"].as_str().expect("error message");
    assert!(message.contains("nowhere"), "{error}");
    let still_pending: String = store(&daemon)
        .query_row(
            "SELECT status FROM mq_review_candidates WHERE id = ?1",
            [second_id],
            |row| row.get(0),
        )
        .expect("read the candidate");
    assert_eq!(still_pending, "pending", "the refused decision stamped nothing");
}

/// S6/PRESERVE: an in-vocabulary capture keeps the frozen response shape, and its
/// additive key reports that nothing was queued.
#[test]
fn an_in_vocabulary_capture_keeps_the_frozen_shape() {
    let temp = tempfile::tempdir().expect("temp dir");
    let daemon = Daemon::spawn(temp.path());
    // An empty vocabulary is open (discovery mode): both terms are in-vocabulary.
    let response = capture(&daemon, "Invoice", "uses");
    let keys: BTreeSet<&str> = response
        .as_object()
        .expect("capture response")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "class",
            "counts_written",
            "created",
            "dedup_outcome",
            "derived_freshness",
            "fact_id",
            "facts",
            "items_kept",
            "items_rejected",
            "items_total",
            "lifecycle_state",
            "occurrence_count",
            "ontology_review_ids",
            "review_candidate_id",
            "subject_node_id",
        ]
        .into_iter()
        .collect(),
        "the frozen capture shape plus one additive key: {response}"
    );
    assert_eq!(response["ontology_review_ids"], json!([]), "{response}");
    assert_eq!(response["review_candidate_id"], Value::Null, "{response}");
    let summary = expect_ok(daemon.get("/summary"));
    assert!(
        summary["totals"]["pending_reviews_by_kind"]["ontology_term"].is_null(),
        "nothing was queued: {summary}"
    );
}
