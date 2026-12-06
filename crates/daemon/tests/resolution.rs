//! `/sync` reference resolution — round v1.8.0, T1 [S3,S4,S7]
//! (`odd/tasks/v18-resolution-kag.md`).
//!
//! The engine pins the per-ecosystem rules; this target pins the PIPELINE: the
//! daemon resolves after parse, reports the outcome additively, resolves nothing
//! on a warm sync, and never mints a bridge edge while doing it (D24-H3).
//!
//! Every fixture lives in the temp dir; the daemon is spawned on 127.0.0.1 with
//! zero network peers.

mod common;

use std::path::Path;

use common::{Daemon, expect_ok};
use engine::scope::ScopeId;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::time::Duration;

/// A TypeScript fixture with one resolvable import, one declared dependency
/// (external), one unknown bare specifier (failed) and one missing file.
fn write_repo(root: &Path) {
    std::fs::create_dir_all(root.join("src")).expect("fixture src dir");
    std::fs::write(
        root.join("package.json"),
        r#"{"name":"@acme/app","dependencies":{"left-pad":"1.3.0"}}"#,
    )
    .expect("write package.json");
    std::fs::write(
        root.join("tsconfig.json"),
        r#"{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/lib/*"]}}}"#,
    )
    .expect("write tsconfig.json");
    std::fs::create_dir_all(root.join("src/lib")).expect("fixture lib dir");
    std::fs::write(
        root.join("src/lib/util.ts"),
        "export function helper(): number { return 1; }\n",
    )
    .expect("write util.ts");
    std::fs::write(
        root.join("src/main.ts"),
        concat!(
            "import { helper } from \"@lib/util\";\n",
            "import { pad } from \"left-pad\";\n",
            "import { y } from \"totally-unknown\";\n",
            "import { z } from \"./nope\";\n",
        ),
    )
    .expect("write main.ts");
}

/// `/sync` for one root, naming the daemon's own canonical scope.
fn sync(daemon: &Daemon, root: &Path) -> Value {
    let scope = expect_ok(daemon.get("/summary"))["scope"]
        .as_str()
        .expect("summary carries the canonical scope")
        .to_owned();
    expect_ok(daemon.post(
        "/sync",
        json!({"root": root.to_string_lossy(), "scope": scope}),
    ))
}

/// The daemon's store, reached from the test side for one stored verdict.
fn store(daemon: &Daemon) -> Connection {
    let conn = Connection::open(daemon.data_dir.join("mnemora.db")).expect("open the daemon store");
    conn.busy_timeout(Duration::from_secs(10)).expect("busy timeout");
    conn
}

fn stored_status(daemon: &Daemon, path: &str, name: &str) -> (String, Option<String>, i64) {
    store(daemon)
        .query_row(
            "SELECT r.status, r.target_path, r.attempts
               FROM mq_unresolved_refs r JOIN mq_files f ON f.id = r.from_file_id
              WHERE f.path = ?1 AND r.ref_name = ?2",
            rusqlite::params![path, name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap_or_else(|error| panic!("no stored ref {name:?} of {path}: {error}"))
}

fn edge_count(daemon: &Daemon) -> i64 {
    store(daemon)
        .query_row("SELECT COUNT(*) FROM mq_edges", [], |row| row.get(0))
        .expect("count bridge edges")
}

/// T1 [S3,S4]: `/sync` resolves after parse and reports the outcome by state —
/// resolved, external and failed — with the destination the rules proved.
#[test]
fn sync_resolves_refs_after_parse_and_reports_every_state() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = temp.path().join("repo");
    write_repo(&repo);
    let daemon = Daemon::spawn(temp.path());

    let cold = sync(&daemon, &repo);
    assert_eq!(cold["unresolved"], 4, "the parse queued four refs: {cold}");
    let resolution = &cold["resolution"];
    assert_eq!(resolution["attempted"], 4, "{cold}");
    assert_eq!(resolution["resolved"], 1, "{cold}");
    assert_eq!(resolution["external"], 1, "{cold}");
    assert_eq!(resolution["failed"], 2, "{cold}");
    assert_eq!(resolution["ambiguous"], 0, "{cold}");
    assert_eq!(resolution["unchanged"], 0, "{cold}");
    assert_eq!(resolution["candidates"], 0, "{cold}");
    assert!(
        cold["timings"]["resolve_ms"].as_f64().is_some(),
        "the phase has its own measurement: {cold}"
    );

    assert_eq!(
        stored_status(&daemon, "src/main.ts", "@lib/util"),
        ("resolved".to_owned(), Some("src/lib/util.ts".to_owned()), 1)
    );
    assert_eq!(
        stored_status(&daemon, "src/main.ts", "left-pad"),
        ("external".to_owned(), None, 1)
    );
    assert_eq!(
        stored_status(&daemon, "src/main.ts", "totally-unknown"),
        ("failed".to_owned(), None, 1)
    );
    assert_eq!(
        stored_status(&daemon, "src/main.ts", "./nope"),
        ("failed".to_owned(), None, 1)
    );

    // D24-H3: resolution is code-ref state, never a bridge.
    assert_eq!(edge_count(&daemon), 0, "the sync minted no bridge edge");
}

/// T1 [S3]: a warm sync has nothing due, so it resolves nothing — the refs keep
/// their verdict and their attempt count (the warm-sync skip stays intact).
#[test]
fn a_warm_sync_resolves_nothing_and_keeps_every_verdict() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = temp.path().join("repo");
    write_repo(&repo);
    let daemon = Daemon::spawn(temp.path());

    let cold = sync(&daemon, &repo);
    assert_eq!(cold["resolution"]["attempted"], 4, "{cold}");
    let before = stored_status(&daemon, "src/main.ts", "@lib/util");

    let warm = sync(&daemon, &repo);
    assert_eq!(warm["files_parsed"], 0, "a warm sync parses nothing: {warm}");
    assert_eq!(warm["unresolved"], 0, "{warm}");
    assert_eq!(warm["resolution"]["attempted"], 0, "{warm}");
    assert_eq!(warm["resolution"]["unchanged"], 4, "{warm}");
    assert_eq!(
        stored_status(&daemon, "src/main.ts", "@lib/util"),
        before,
        "the stored verdict and its attempt count did not move"
    );
    // The additive stage costs the warm path nothing measurable in refs, and no
    // candidate row appears out of nowhere.
    let candidates: i64 = store(&daemon)
        .query_row("SELECT COUNT(*) FROM mq_ref_candidates", [], |row| row.get(0))
        .expect("count candidates");
    assert_eq!(candidates, 0, "an unambiguous corpus lists no candidates");
}

/// T1 [S3,S4]: a changed source file is re-parsed and re-resolved, and only its
/// refs are — the incremental path, not a whole-repo re-run.
#[test]
fn a_changed_file_is_re_resolved_and_the_rest_is_left_alone() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = temp.path().join("repo");
    write_repo(&repo);
    let daemon = Daemon::spawn(temp.path());
    sync(&daemon, &repo);

    std::fs::write(
        repo.join("src/main.ts"),
        "import { helper } from \"@lib/util\";\nexport const value = helper();\n",
    )
    .expect("rewrite main.ts");

    let report = sync(&daemon, &repo);
    assert_eq!(report["files_parsed"], 1, "{report}");
    assert_eq!(report["resolution"]["attempted"], 1, "{report}");
    assert_eq!(report["resolution"]["resolved"], 1, "{report}");
    assert_eq!(
        stored_status(&daemon, "src/main.ts", "@lib/util"),
        ("resolved".to_owned(), Some("src/lib/util.ts".to_owned()), 1),
        "the rebuilt ref is a new question, so it starts at one attempt again"
    );
}

/// T1 [S3]: the scope the sync resolves into is the one the request named, so a
/// read of that scope sees the verdicts (and another scope does not).
#[test]
fn resolution_state_lives_in_the_scope_the_sync_named() {
    let temp = tempfile::tempdir().expect("temp dir");
    let repo = temp.path().join("repo");
    write_repo(&repo);
    let daemon = Daemon::spawn(temp.path());

    let scope = ScopeId::from_identity("acme", "/work/acme");
    expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.to_string_lossy(), "scope": scope.to_string()}),
    ));
    let stored: i64 = store(&daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_unresolved_refs WHERE scope_id = ?1 AND status = 'resolved'",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count the scope's resolved refs");
    assert_eq!(stored, 1, "the resolved verdict lives in the named scope");
    let other: i64 = store(&daemon)
        .query_row(
            "SELECT COUNT(*) FROM mq_unresolved_refs WHERE scope_id <> ?1",
            [scope.to_string()],
            |row| row.get(0),
        )
        .expect("count the other scopes' refs");
    assert_eq!(other, 0, "no verdict leaked into another scope");
}
