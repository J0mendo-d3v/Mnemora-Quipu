//! `mnemora incident` and `POST /incident` acceptance tests
//! (`odd/tasks/incident-ledger.md` T2 [S4], T4 [S2]).
//!
//! The real binary is driven against the store the daemon migrated, so the round
//! is pinned end to end: the human files what failed, the CLI prints the
//! category and the id back, `--list` shows what waits, `--resolve`/`--dismiss`
//! close it, and `/summary` counts the open ones without moving a single
//! existing kind. Every refusal names the offending value and the remedy.
//!
//! No test touches the network: the daemon is spawned with refusing peers
//! (`common::Daemon`), and the incident surfaces make no request at all.
//!
//! Scratch state lives in the system temp dir, never in the worktree.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::{BIN, Daemon, expect_ok};
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

/// `mnemora incident …  --data-dir <dir>` (the shared `--data-dir` flag).
fn incident(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("incident")
        .args(args)
        .arg("--data-dir")
        .arg(data_dir)
        .output()
        .expect("run `mnemora incident`")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The store the daemon migrated (a fresh connection: the daemon is the writer).
fn store(daemon: &Daemon) -> Connection {
    Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store")
}

/// Stored rows of the ledger, oldest first, as `(id, category, text, status)`.
fn rows(daemon: &Daemon) -> Vec<(i64, String, String, String)> {
    let conn = store(daemon);
    let mut statement = conn
        .prepare("SELECT id, category, text, status FROM mq_incidents ORDER BY id")
        .expect("prepare the ledger read");
    let rows = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("read the ledger")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("collect the ledger");
    rows
}

/// A daemon whose database is migrated and then stopped, so a CLI test owns the
/// single writer for its whole body.
fn stopped_daemon(home: &TempDir) -> Daemon {
    let daemon = Daemon::spawn(home.path());
    assert!(daemon.stop_cli().status.success(), "the daemon stops");
    daemon
}

// ---------------------------------------------------------------------------
// Filing (S4)
// ---------------------------------------------------------------------------

/// S4/S3: the entry point is faster than the frustration that caused it — one
/// command, the category printed back, the id it stored, and a note when the
/// redaction gate rewrote a declared-private span. The daemon may be running:
/// the write rides the store's single writer like `hook commit` does.
#[test]
fn incident_records_a_redacted_incident_while_the_daemon_runs() {
    let home = tempfile::tempdir().expect("system temp dir");
    let daemon = Daemon::spawn(home.path());

    let output = incident(
        &daemon.data_dir,
        &[
            "link failed with token <private>sk-live-1234</private> while syncing",
            "--category",
            "gap",
        ],
    );

    assert!(output.status.success(), "filed: {output:?}");
    assert_eq!(
        stdout(&output),
        "incident 1 filed: category gap, status open\n\
         note: declared-private spans are stored as [REDACTED]\n",
        "the category, the id and the redaction note"
    );
    assert!(output.stderr.is_empty(), "{}", stderr(&output));

    let rows = rows(&daemon);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "gap");
    assert_eq!(rows[0].2, "link failed with token [REDACTED] while syncing");
    assert_eq!(rows[0].3, "open");
}

/// S4: the category is explicit, defaults to `bug`, and is printed back — the
/// human always reads what was stored.
#[test]
fn incident_defaults_the_category_to_bug_and_prints_it_back() {
    let home = tempfile::tempdir().expect("system temp dir");
    let daemon = stopped_daemon(&home);

    let defaulted = incident(&daemon.data_dir, &["search returned nothing"]);
    assert!(defaulted.status.success(), "{defaulted:?}");
    assert_eq!(
        stdout(&defaulted),
        "incident 1 filed: category bug, status open\n",
        "the default is named in the answer"
    );

    let explicit = incident(
        &daemon.data_dir,
        &["search is slow on a big scope", "--category", "perf"],
    );
    assert!(explicit.status.success(), "{explicit:?}");
    assert_eq!(
        stdout(&explicit),
        "incident 2 filed: category perf, status open\n"
    );

    let rows = rows(&daemon);
    assert_eq!(
        rows.iter().map(|row| row.1.clone()).collect::<Vec<_>>(),
        vec!["bug".to_owned(), "perf".to_owned()],
        "{rows:?}"
    );
}

// ---------------------------------------------------------------------------
// The queue (S2/S4)
// ---------------------------------------------------------------------------

/// S4: `--list` prints what waits — id, category, when it was filed and the text
/// truncated — so the developer reads the queue without opening the database.
#[test]
fn incident_list_prints_the_waiting_queue_with_truncated_text() {
    let home = tempfile::tempdir().expect("system temp dir");
    let daemon = stopped_daemon(&home);
    let long = "the search surface returned nothing even though the fact was captured ten \
                minutes earlier and the scope was named explicitly in the request";

    assert!(incident(&daemon.data_dir, &["short one", "--category", "gap"])
        .status
        .success());
    assert!(incident(&daemon.data_dir, &[long, "--category", "confusion"])
        .status
        .success());

    let output = incident(&daemon.data_dir, &["--list"]);
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");

    for (line, expected) in lines.iter().zip(["incident 1: gap", "incident 2: confusion"]) {
        let parts: Vec<&str> = line.split(" · ").collect();
        assert_eq!(parts.len(), 3, "id+category · created · text: {line:?}");
        assert_eq!(parts[0], expected, "{line:?}");
        assert!(
            parts[1].len() == 24 && parts[1].ends_with('Z') && parts[1].contains('T'),
            "an RFC3339 UTC instant: {line:?}"
        );
    }
    assert!(lines[0].ends_with("short one"), "{lines:?}");
    let preview = lines[1].split(" · ").nth(2).expect("preview");
    assert!(preview.ends_with('…'), "the long text is truncated: {preview:?}");
    assert!(
        preview.chars().count() <= 81,
        "the preview stays bounded: {preview:?}"
    );
    assert!(!lines[1].contains("named explicitly"), "{lines:?}");

    // Nothing waits after closing both, and the CLI says so instead of printing
    // an empty screen.
    assert!(incident(&daemon.data_dir, &["--resolve", "1"]).status.success());
    assert!(incident(&daemon.data_dir, &["--dismiss", "2"]).status.success());
    let empty = incident(&daemon.data_dir, &["--list"]);
    assert!(empty.status.success(), "{empty:?}");
    assert_eq!(stdout(&empty), "no incidents waiting\n");
}

/// S2/S4: resolve and dismiss are the two decisions, they close the row, and the
/// errors name the id and the remedy (R2).
#[test]
fn incident_resolve_and_dismiss_close_the_row_with_legible_errors() {
    let home = tempfile::tempdir().expect("system temp dir");
    let daemon = stopped_daemon(&home);
    assert!(incident(&daemon.data_dir, &["first"]).status.success());
    assert!(incident(&daemon.data_dir, &["second"]).status.success());

    let resolved = incident(&daemon.data_dir, &["--resolve", "1"]);
    assert!(resolved.status.success(), "{resolved:?}");
    assert_eq!(stdout(&resolved), "incident 1 resolved\n");

    let dismissed = incident(&daemon.data_dir, &["--dismiss", "2"]);
    assert!(dismissed.status.success(), "{dismissed:?}");
    assert_eq!(stdout(&dismissed), "incident 2 dismissed\n");

    let rows = rows(&daemon);
    assert_eq!(
        rows.iter().map(|row| row.3.clone()).collect::<Vec<_>>(),
        vec!["resolved".to_owned(), "dismissed".to_owned()],
        "{rows:?}"
    );

    // Closing twice is refused, and the refusal names the id, the status it
    // already has and where the waiting ones are listed.
    let twice = incident(&daemon.data_dir, &["--resolve", "1"]);
    assert_eq!(twice.status.code(), Some(1), "refused: {twice:?}");
    let message = stderr(&twice);
    assert!(message.contains("incident 1"), "{message}");
    assert!(message.contains("already resolved"), "{message}");
    assert!(message.contains("--list"), "{message}");
    assert!(stdout(&twice).is_empty(), "{}", stdout(&twice));

    // An id that is not in this scope is refused by id, with the same remedy.
    let missing = incident(&daemon.data_dir, &["--dismiss", "999"]);
    assert_eq!(missing.status.code(), Some(1), "refused: {missing:?}");
    let message = stderr(&missing);
    assert!(message.contains("incident 999"), "{message}");
    assert!(message.contains("does not exist"), "{message}");
    assert!(message.contains("--list"), "{message}");

    // An id that is not a number is refused as the value it was given.
    let malformed = incident(&daemon.data_dir, &["--resolve", "seven"]);
    assert_eq!(malformed.status.code(), Some(1), "{malformed:?}");
    assert!(stderr(&malformed).contains("\"seven\""), "{}", stderr(&malformed));
}

// ---------------------------------------------------------------------------
// Fail-closed refusals (S3/S4)
// ---------------------------------------------------------------------------

/// S4: a category outside the frozen vocabulary is refused with the vocabulary
/// named, and the refusal writes nothing.
#[test]
fn incident_refuses_an_unknown_category_and_writes_nothing() {
    let home = tempfile::tempdir().expect("system temp dir");
    let daemon = stopped_daemon(&home);

    let output = incident(&daemon.data_dir, &["it broke", "--category", "wish"]);
    assert_eq!(output.status.code(), Some(1), "refused: {output:?}");
    let message = stderr(&output);
    assert!(message.contains("bug|gap|confusion|perf"), "{message}");
    assert!(message.contains("\"wish\""), "{message}");
    assert!(stdout(&output).is_empty(), "{}", stdout(&output));
    assert!(rows(&daemon).is_empty(), "nothing written");
}

/// S4: an empty text is refused with the shape of the remedy, and a run that
/// names no mode at all says what the modes are.
#[test]
fn incident_refuses_an_empty_text_and_a_missing_mode() {
    let home = tempfile::tempdir().expect("system temp dir");
    let daemon = stopped_daemon(&home);

    let empty = incident(&daemon.data_dir, &["   "]);
    assert_eq!(empty.status.code(), Some(1), "refused: {empty:?}");
    let message = stderr(&empty);
    assert!(message.contains("non-empty text"), "{message}");
    assert!(
        message.contains("mnemora incident \""),
        "the remedy is the command itself: {message}"
    );

    let missing = incident(&daemon.data_dir, &[]);
    assert_eq!(missing.status.code(), Some(1), "refused: {missing:?}");
    let message = stderr(&missing);
    assert!(message.contains("--list"), "{message}");
    assert!(message.contains("--resolve"), "{message}");
    assert!(rows(&daemon).is_empty(), "nothing written");
}

/// S4/S10: a data directory with no installation is refused, never created.
#[test]
fn incident_refuses_a_data_dir_without_a_database() {
    let home = tempfile::tempdir().expect("system temp dir");
    let data_dir = home.path().join("data");

    let output = incident(&data_dir, &["anything"]);
    assert_eq!(output.status.code(), Some(1), "refused: {output:?}");
    assert!(
        stderr(&output).contains("no mnemora database there"),
        "{}",
        stderr(&output)
    );
    assert!(!data_dir.join("mnemora.db").exists(), "the CLI invents no install");
}

/// S4: the help text documents the command and every flag it accepts.
#[test]
fn help_documents_the_incident_subcommand() {
    let output = Command::new(BIN)
        .arg("--help")
        .output()
        .expect("run `mnemora --help`");
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("mnemora incident"), "{text}");
    for flag in ["--category", "--list", "--resolve", "--dismiss"] {
        assert!(text.contains(flag), "the help names {flag}: {text}");
    }
    assert!(text.contains("bug|gap|confusion|perf"), "{text}");
}

// ---------------------------------------------------------------------------
// The in-session surface: POST /incident (T3's daemon half, S4)
// ---------------------------------------------------------------------------

/// S4/S3: the endpoint files what the human reported, with the session context
/// the CLI cannot see (`tool`, `query`, and the scope the row belongs to), and
/// answers the stored row. Zero network: the daemon's peers refuse connections.
#[test]
fn posting_an_incident_stores_the_session_context() {
    let temp = tempfile::tempdir().expect("system temp dir");
    let daemon = Daemon::spawn(temp.path());

    let filed = expect_ok(daemon.post(
        "/incident",
        json!({
            "text": "quipu_search answered zero rows for a fact captured minutes before",
            "category": "bug",
            "context": {"tool": "quipu_search", "query": "pending reviews by kind"},
        }),
    ));
    let row = &filed["incident"];
    assert_eq!(row["id"], json!(1), "{filed}");
    assert_eq!(row["category"], json!("bug"));
    assert_eq!(row["status"], json!("open"));
    assert_eq!(
        row["text"],
        json!("quipu_search answered zero rows for a fact captured minutes before")
    );
    assert_eq!(row["context_json"]["tool"], json!("quipu_search"));
    assert_eq!(
        row["context_json"]["query"],
        json!("pending reviews by kind")
    );
    assert_eq!(
        row["context_json"]["scope"], filed["scope"],
        "the row's scope is the scope the request resolved: {filed}"
    );

    // The CLI reads what the endpoint filed: one scope, one ledger.
    let listed = incident(&daemon.data_dir, &["--list"]);
    assert!(listed.status.success(), "{listed:?}");
    assert!(stdout(&listed).contains("incident 1: bug"), "{}", stdout(&listed));

    // A context the caller did not supply is no context at all.
    let plain = expect_ok(daemon.post("/incident", json!({"text": "no context"})));
    assert_eq!(plain["incident"]["id"], json!(2));
    assert_eq!(plain["incident"]["category"], json!("bug"), "the default");
    assert_eq!(plain["incident"]["context_json"], Value::Null);
    assert_eq!(plain["incident"]["status"], json!("open"));
}

/// S3/S4: the endpoint refuses the same values the engine refuses, with the
/// message a caller can act on — never a silent default.
#[test]
fn posting_an_incident_refuses_an_unknown_category_and_an_empty_text() {
    let temp = tempfile::tempdir().expect("system temp dir");
    let daemon = Daemon::spawn(temp.path());

    let (status, body) = daemon.post(
        "/incident",
        json!({"text": "it broke", "category": "wish"}),
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("bug|gap|confusion|perf"),
        "{body}"
    );
    assert!(body["error"].as_str().unwrap_or_default().contains("\"wish\""), "{body}");

    let (status, body) = daemon.post("/incident", json!({"text": "   "}));
    assert_eq!(status, 400, "{body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("text"),
        "{body}"
    );

    let (status, body) = daemon.post("/incident", json!({"category": "bug"}));
    assert_eq!(status, 400, "a missing text is refused: {body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("text"),
        "{body}"
    );

    let (status, body) = daemon.post(
        "/incident",
        json!({"text": "it broke", "context": "quipu_search"}),
    );
    assert_eq!(status, 400, "context must be an object: {body}");
    assert!(
        body["error"].as_str().unwrap_or_default().contains("context"),
        "{body}"
    );

    let conn = store(&daemon);
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM mq_incidents", [], |row| row.get(0))
        .expect("count the ledger");
    assert_eq!(count, 0, "every refusal wrote nothing");
}

// ---------------------------------------------------------------------------
// Surfacing (T4 [S2])
// ---------------------------------------------------------------------------

/// S2: `/summary` counts the waiting incidents as the `incident` queue kind and
/// breaks the open ones down per category; every existing kind keeps its count
/// byte for byte, and a closed incident leaves both numbers.
#[test]
fn summary_counts_waiting_incidents_without_moving_the_existing_kinds() {
    let temp = tempfile::tempdir().expect("system temp dir");
    let daemon = Daemon::spawn(temp.path());

    // One typed review candidate from the documented capture path, so the
    // PRESERVE half of this test has a real neighbouring kind to compare.
    let scope = expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("scope")
        .to_owned();
    let claim = |object: &str| {
        json!({
            "scope": scope,
            "text": format!("Incident Marker listens on {object}"),
            "node": "Incident Marker",
            "predicate": "listens_on",
            "object": object,
        })
    };
    expect_ok(daemon.post("/capture", claim("8080")));
    let contradictory = expect_ok(daemon.post("/capture", claim("9090")));
    assert_eq!(contradictory["class"], json!("contradictory"), "{contradictory}");

    let before = expect_ok(daemon.get("/summary"));
    let before_kinds = &before["totals"]["pending_reviews_by_kind"];
    assert_eq!(
        before_kinds["fact_revalidation"], json!(1),
        "one contradictory capture queued one candidate: {before}"
    );
    assert!(
        before["totals"]["pending_reviews_by_kind"]["incident"].is_null(),
        "nothing filed yet: {before}"
    );
    assert_eq!(
        before["totals"]["incidents_open"],
        json!({"bug": 0, "gap": 0, "confusion": 0, "perf": 0}),
        "the per-category counts are always readable: {before}"
    );

    let first = expect_ok(daemon.post(
        "/incident",
        json!({"text": "the CLI printed two scopes", "category": "confusion"}),
    ));
    let first_id = first["incident"]["id"].as_i64().expect("incident id");
    expect_ok(daemon.post(
        "/incident",
        json!({"text": "search missed a fact", "category": "bug"}),
    ));

    let after = expect_ok(daemon.get("/summary"));
    assert_eq!(
        after["totals"]["pending_reviews_by_kind"]["incident"], json!(2),
        "{after}"
    );
    assert_eq!(
        after["totals"]["pending_reviews_by_kind"]["fact_revalidation"],
        before_kinds["fact_revalidation"],
        "an existing kind's count is byte-preserved: {after}"
    );
    assert_eq!(
        after["totals"]["incidents_open"],
        json!({"bug": 1, "gap": 0, "confusion": 1, "perf": 0}),
        "{after}"
    );
    // The scalar queue counters still describe the typed candidates only: the
    // incidents ride the by-kind map, which is the queue's composition.
    assert_eq!(
        after["totals"]["pending_review"], before["totals"]["pending_review"],
        "{after}"
    );
    assert_eq!(
        after["totals"]["pending_reviews"], before["totals"]["pending_reviews"],
        "{after}"
    );

    // Closing one incident (through the CLI, the explicit path) leaves both
    // numbers, and the compass artifact agrees with the brief it was built for.
    let resolved = incident(&daemon.data_dir, &["--resolve", &first_id.to_string()]);
    assert!(resolved.status.success(), "{resolved:?}");

    let closed = expect_ok(daemon.get("/summary"));
    assert_eq!(
        closed["totals"]["pending_reviews_by_kind"]["incident"], json!(1),
        "{closed}"
    );
    assert_eq!(
        closed["totals"]["incidents_open"],
        json!({"bug": 1, "gap": 0, "confusion": 0, "perf": 0}),
        "{closed}"
    );

    // The compass artifact is a refreshed projection, so it describes the queue
    // as it stood when it was materialized; once refreshed it counts exactly the
    // queue the brief counts (a stale artifact is documented staleness, a
    // disagreeing fresh one would be a lie).
    let refreshed = expect_ok(daemon.get("/summary?compass=full"));
    assert_eq!(
        refreshed["compass"]["document"]["pending_reviews_by_kind"],
        refreshed["totals"]["pending_reviews_by_kind"],
        "the refreshed artifact and the brief count the same queue: {refreshed}"
    );
    assert_eq!(
        refreshed["compass"]["document"]["pending_reviews_by_kind"]["incident"],
        json!(1),
        "{refreshed}"
    );
}
