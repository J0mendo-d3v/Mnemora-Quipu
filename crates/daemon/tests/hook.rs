//! `mnemora hook commit` acceptance tests (task C2 [S2]).
//!
//! The real binary is driven against a real git repository and the store the
//! daemon indexed, so the whole cycle is pinned end to end: code indexed from a
//! commit → `quipu_link` bridge → new commit → one typed `fact_revalidation`
//! candidate naming the affected fact, with a deterministic summary line, and
//! fail-closed refusals for the cases the spec names.
//!
//! S4 placement honesty is asserted too: the hook only runs when it is invoked,
//! and the CLI says so — nothing watches the filesystem.
//!
//! S1 coalescing is pinned at the CLI too: a second commit on the same bridged
//! symbol updates the open proposal (one row, `affected_commits` = 2, the newer
//! commit stamped) instead of queueing a duplicate.
//!
//! Scratch state lives in the system temp dir, never in the worktree.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use common::{BIN, Daemon, MiniRepo, expect_ok};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// One git command in `repo`, with the determinism knobs that keep the test
/// independent of the developer's git config.
fn run_git(repo: &Path, date: Option<&str>, args: &[&str]) -> Option<Output> {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Mnemora Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args);
    if let Some(date) = date {
        command.env("GIT_AUTHOR_DATE", date).env("GIT_COMMITTER_DATE", date);
    }
    command.output().ok()
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = run_git(repo, None, args).expect("git binary required");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// `git init`; `None` when the git binary is unavailable (the caller skips).
fn init_repo(repo: &Path) -> Option<()> {
    run_git(repo, None, &["--version"])?;
    git(repo, &["init", "-q"]);
    Some(())
}

fn commit_all(repo: &Path, message: &str, date: &str) -> String {
    git(repo, &["add", "-A"]);
    let output = run_git(repo, Some(date), &["commit", "-q", "-m", message]).expect("git binary");
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(repo, &["rev-parse", "HEAD"])
}

/// A fixture repository already indexed by its own daemon, holding one captured
/// fact bridged to the `alpha` symbol of `src/a.ts`.
///
/// Field order matters: the daemon drops (and is killed) before the temp dir
/// that holds its data directory.
struct Harness {
    daemon: Daemon,
    home: TempDir,
    repo: MiniRepo,
    fact_id: i64,
}

fn harness() -> Option<Harness> {
    let home = tempfile::tempdir().expect("system temp dir");
    let repo = MiniRepo::new(home.path());
    init_repo(&repo.root)?;
    commit_all(&repo.root, "first", "2026-01-01T00:00:01+0000");
    // The daemon runs from the repository, exactly like a real install started
    // there: its canonical scope is the repository's scope, so `/sync`, `/link`
    // and the hook CLI all describe one graph.
    let daemon = Daemon::spawn_in(home.path(), &repo.root);

    let synced = expect_ok(daemon.post(
        "/sync",
        json!({"root": repo.root.to_string_lossy()}),
    ));
    assert!(
        synced["symbols"].as_u64().is_some_and(|symbols| symbols > 0),
        "the fixture indexes symbols: {synced}"
    );

    // One captured fact, bridged from its subject to the indexed `alpha` symbol
    // (the frozen `quipu_link` forms).
    let captured = expect_ok(daemon.post(
        "/capture",
        json!({
            "what": "alpha carries the fixture rule",
            "why": "hook commit acceptance",
            "where": "tests/hook.rs",
            "anchors": [{
                "node": "Alpha Hook Subject",
                "predicate": "implemented_as",
                "object": "the fixture rule",
            }],
        }),
    ));
    let fact_id = captured["fact_id"].as_i64().expect("fact id");
    let linked = expect_ok(daemon.post(
        "/link",
        json!({
            "from_node": "Alpha Hook Subject",
            "target_symbol": "alpha",
            "kind": "implemented_as",
            "note": "hook commit acceptance",
        }),
    ));
    assert_eq!(linked["bridge_edges"], 1, "{linked}");

    Some(Harness { daemon, home, repo, fact_id })
}

impl Harness {
    /// Change `src/a.ts` and commit it: the commit the hook reads as HEAD.
    fn commit_symbol_change(&self) -> String {
        fs::write(
            self.repo.root.join("src/a.ts"),
            "export function alpha(x: number): number { return x + 2; }\n",
        )
        .expect("edit the bridged file");
        commit_all(&self.repo.root, "touch alpha", "2026-01-01T00:00:02+0000")
    }

    fn data_dir(&self) -> PathBuf {
        self.home.path().join("data")
    }

    fn hook_commit(&self) -> Output {
        Command::new(BIN)
            .arg("hook")
            .arg("commit")
            .arg("--root")
            .arg(&self.repo.root)
            .arg("--data-dir")
            .arg(self.data_dir())
            .output()
            .expect("run `mnemora hook commit`")
    }

    /// The store the daemon itself keeps open (read-only reading here).
    fn store(&self) -> Connection {
        Connection::open(self.daemon.data_dir.join("mnemora.db")).expect("open the daemon store")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Stored `fact_revalidation` candidates of the daemon's scope, newest last, as
/// `(kind, status, provenance, payload_json)`.
fn candidates(harness: &Harness) -> Vec<(String, String, String, String)> {
    let conn = harness.store();
    let mut statement = conn
        .prepare(
            "SELECT kind, status, provenance, payload_json
               FROM mq_review_candidates ORDER BY id",
        )
        .expect("prepare the candidate read");
    let rows = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .expect("query the candidates");
    rows.collect::<rusqlite::Result<Vec<_>>>().expect("read the candidates")
}

/// `(lifecycle_state, derived_freshness)` of one fact.
fn fact_state(harness: &Harness, fact_id: i64) -> (String, String) {
    harness
        .store()
        .query_row(
            "SELECT lifecycle_state, derived_freshness FROM mq_facts WHERE id = ?1",
            params![fact_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read the fact state")
}

// ---------------------------------------------------------------------------
// Acceptance
// ---------------------------------------------------------------------------

/// S2 + S4: the hook queues exactly one typed candidate for the fact whose
/// bridge points at the changed symbol, prints one deterministic summary line
/// plus the explicit-invocation note, and a replay of the same commit changes
/// nothing.
#[test]
fn hook_commit_enqueues_a_candidate_and_prints_the_summary() {
    let Some(harness) = harness() else {
        eprintln!("SKIP hook_commit_enqueues_a_candidate_and_prints_the_summary: git unavailable");
        return;
    };
    let oid = harness.commit_symbol_change();
    let short = git(&harness.repo.root, &["rev-parse", "--short", "HEAD"]);
    assert_eq!(oid.len(), 40, "the fixture commit is a full oid");

    let output = harness.hook_commit();
    assert!(output.status.success(), "hook commit failed: {output:?}");
    let text = stdout(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "one summary line plus the S4 note: {text:?}");
    assert_eq!(
        lines[0],
        format!(
            "hook commit: candidates enqueued: 1, facts: [{}], commit: {short}",
            harness.fact_id
        ),
        "the deterministic summary line"
    );
    assert!(
        lines[1].contains("nothing watches the filesystem"),
        "the S4 honesty note: {text:?}"
    );
    assert!(
        lines[1].contains("mnemora hook commit"),
        "the note names how it runs: {text:?}"
    );

    let rows = candidates(&harness);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (kind, status, provenance, payload_json) = &rows[0];
    assert_eq!(kind, "fact_revalidation", "D27-PA7 kind");
    assert_eq!(status, "pending");
    assert_eq!(provenance, "deterministic", "no LLM writes the graph");
    let payload: Value = serde_json::from_str(payload_json).expect("payload is JSON");
    assert_eq!(
        payload,
        json!({
            "payload_version": 1,
            "fact_id": harness.fact_id,
            "symbol": "alpha",
            "relation": "implemented_as",
            "path": "src/a.ts",
            "commit": oid,
        }),
        "the versioned payload names fact, symbol, relation and commit"
    );
    assert_eq!(
        fact_state(&harness, harness.fact_id),
        ("candidate".to_owned(), "active".to_owned()),
        "the hook proposes; it never re-verdicts the fact (D24-H3)"
    );

    // Idempotency at the CLI: the same commit twice is still one proposal, and
    // the replay says so honestly (0 new, the same affected fact).
    let replay = harness.hook_commit();
    assert!(replay.status.success(), "replay failed: {replay:?}");
    let replay_text = stdout(&replay);
    assert!(
        replay_text.contains(&format!(
            "hook commit: candidates enqueued: 0, facts: [{}], commit: {short}",
            harness.fact_id
        )),
        "a replay queues nothing and names the same fact: {replay_text:?}"
    );
    assert_eq!(candidates(&harness).len(), 1, "no duplicate candidate");
}

/// S1: a second commit touching the same bridged symbol coalesces into the open
/// proposal instead of queueing a duplicate — the CLI keeps its documented
/// summary, the queue stays at one pending row, the newer commit is stamped and
/// the `affected_commits` counter reads two.
#[test]
fn hook_commit_coalesces_a_second_commit_on_the_same_symbol() {
    let Some(harness) = harness() else {
        eprintln!(
            "SKIP hook_commit_coalesces_a_second_commit_on_the_same_symbol: git unavailable"
        );
        return;
    };
    let first_oid = harness.commit_symbol_change();
    let first_short = git(&harness.repo.root, &["rev-parse", "--short", "HEAD"]);
    let first = harness.hook_commit();
    assert!(first.status.success(), "first hook commit failed: {first:?}");
    assert!(
        stdout(&first).contains(&format!(
            "hook commit: candidates enqueued: 1, facts: [{}], commit: {first_short}",
            harness.fact_id
        )),
        "the first touch queues one proposal: {:?}",
        stdout(&first)
    );
    let rows = candidates(&harness);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let first_payload: Value = serde_json::from_str(&rows[0].3).expect("payload is JSON");
    assert_eq!(first_payload["commit"], first_oid, "{first_payload}");
    assert!(
        first_payload.get("affected_commits").is_none(),
        "a first touch carries no counter: {first_payload}"
    );

    // The next commit touches the same file, so the same (fact, symbol,
    // relation) triple: the open proposal absorbs it.
    fs::write(
        harness.repo.root.join("src/a.ts"),
        "export function alpha(x: number): number { return x + 3; }\n",
    )
    .expect("edit the bridged file again");
    let second_oid = commit_all(&harness.repo.root, "touch alpha again", "2026-01-01T00:00:03+0000");
    let second_short = git(&harness.repo.root, &["rev-parse", "--short", "HEAD"]);
    let second = harness.hook_commit();
    assert!(second.status.success(), "second hook commit failed: {second:?}");
    assert!(
        stdout(&second).contains(&format!(
            "hook commit: candidates enqueued: 0, facts: [{}], commit: {second_short}",
            harness.fact_id
        )),
        "nothing new is queued, the fact is still named: {:?}",
        stdout(&second)
    );

    let rows = candidates(&harness);
    assert_eq!(rows.len(), 1, "one open proposal, never a duplicate: {rows:?}");
    let (kind, status, provenance, payload_json) = &rows[0];
    assert_eq!(kind, "fact_revalidation");
    assert_eq!(status, "pending", "the coalesced proposal stays unreviewed");
    assert_eq!(provenance, "deterministic");
    let payload: Value = serde_json::from_str(payload_json).expect("payload is JSON");
    assert_eq!(payload["commit"], second_oid, "the newer commit is stamped");
    assert_eq!(payload["affected_commits"], 2, "two commits, one proposal");
    assert_eq!(payload["fact_id"], harness.fact_id);
    assert_eq!(payload["symbol"], "alpha");
    assert_eq!(payload["relation"], "implemented_as");
}

/// S2 edge case: a commit that touches only unbridged symbols queues nothing and
/// still exits 0, saying so.
#[test]
fn hook_commit_queues_nothing_for_an_unbridged_symbol() {
    let Some(harness) = harness() else {
        eprintln!("SKIP hook_commit_queues_nothing_for_an_unbridged_symbol: git unavailable");
        return;
    };
    // `src/b.ts` holds `Beta`, which no bridge points at.
    fs::write(
        harness.repo.root.join("src/b.ts"),
        "export class Beta { run(): number { return 2; } }\n",
    )
    .expect("edit the unbridged file");
    commit_all(&harness.repo.root, "touch beta", "2026-01-01T00:00:03+0000");
    let short = git(&harness.repo.root, &["rev-parse", "--short", "HEAD"]);

    let output = harness.hook_commit();
    assert!(output.status.success(), "0 candidates is not an error: {output:?}");
    let text = stdout(&output);
    assert!(
        text.contains(&format!(
            "hook commit: candidates enqueued: 0, facts: [], commit: {short}"
        )),
        "the summary says zero (S2): {text:?}"
    );
    assert!(candidates(&harness).is_empty(), "nothing queued");
}

/// S2 fail-closed: outside a git repository the hook refuses with a legible
/// error instead of inventing a scope or an empty success.
#[test]
fn hook_commit_fails_closed_outside_a_repository() {
    let home = tempfile::tempdir().expect("system temp dir");
    let plain = home.path().join("not-a-repo");
    fs::create_dir_all(&plain).expect("create the plain dir");

    let output = Command::new(BIN)
        .arg("hook")
        .arg("commit")
        .arg("--root")
        .arg(&plain)
        .arg("--data-dir")
        .arg(home.path().join("data"))
        .output()
        .expect("run `mnemora hook commit`");

    assert!(!output.status.success(), "refused: {output:?}");
    assert_eq!(output.status.code(), Some(1), "fail-closed exit code");
    let message = stderr(&output);
    assert!(message.contains("not a git repository"), "{message}");
}

/// S2 fail-closed: an ambiguous root (several candidate repositories under it)
/// is refused by the canonical resolver, and the refusal names every candidate.
#[test]
fn hook_commit_fails_closed_on_an_ambiguous_scope() {
    let home = tempfile::tempdir().expect("system temp dir");
    let parent = home.path().join("parent");
    // The resolver's git anchor needs no git binary: a `.git` marker is enough.
    for name in ["first-repo", "second-repo"] {
        fs::create_dir_all(parent.join(name).join(".git")).expect("create the marker");
    }

    // The inline `--root=<dir>` form is the binary's documented `--flag=value`
    // convention, so it is exercised here instead of the split form.
    let output = Command::new(BIN)
        .arg("hook")
        .arg("commit")
        .arg(format!("--root={}", parent.display()))
        .arg("--data-dir")
        .arg(home.path().join("data"))
        .output()
        .expect("run `mnemora hook commit`");

    assert!(!output.status.success(), "refused: {output:?}");
    assert_eq!(output.status.code(), Some(1), "fail-closed exit code");
    let message = stderr(&output);
    assert!(message.contains("ambiguous scope"), "{message}");
    assert!(message.contains("first-repo"), "{message}");
    assert!(message.contains("second-repo"), "{message}");
}

/// S2 edge case: a repository without commits is an honest empty run, not an
/// error (the git layer's established rule).
#[test]
fn hook_commit_reports_a_repository_without_commits() {
    let home = tempfile::tempdir().expect("system temp dir");
    let repo = home.path().join("empty-repo");
    fs::create_dir_all(&repo).expect("create the repo dir");
    if init_repo(&repo).is_none() {
        eprintln!("SKIP hook_commit_reports_a_repository_without_commits: git unavailable");
        return;
    }

    let output = Command::new(BIN)
        .arg("hook")
        .arg("commit")
        .arg("--root")
        .arg(&repo)
        .arg("--data-dir")
        .arg(home.path().join("data"))
        .output()
        .expect("run `mnemora hook commit`");

    assert!(output.status.success(), "empty repository is not an error: {output:?}");
    let text = stdout(&output);
    assert!(
        text.contains("hook commit: candidates enqueued: 0, facts: [], commit: none"),
        "no commit to read: {text:?}"
    );
    assert!(text.contains("no commit yet"), "{text:?}");
    assert!(text.contains("nothing watches the filesystem"), "{text:?}");
}

/// S2/S10: a data directory with no installation is refused, never created by a
/// git hook (`mnemora run` installs the database).
#[test]
fn hook_commit_refuses_a_data_dir_without_a_database() {
    let home = tempfile::tempdir().expect("system temp dir");
    let repo = home.path().join("repo");
    fs::create_dir_all(&repo).expect("create the repo dir");
    if init_repo(&repo).is_none() {
        eprintln!("SKIP hook_commit_refuses_a_data_dir_without_a_database: git unavailable");
        return;
    }
    fs::write(repo.join("a.txt"), "hello\n").expect("write a file");
    commit_all(&repo, "first", "2026-01-01T00:00:04+0000");

    let output = Command::new(BIN)
        .arg("hook")
        .arg("commit")
        .arg("--root")
        .arg(&repo)
        .arg("--data-dir")
        .arg(home.path().join("data"))
        .output()
        .expect("run `mnemora hook commit`");

    assert!(!output.status.success(), "refused: {output:?}");
    let message = stderr(&output);
    assert!(message.contains("no mnemora database there"), "{message}");
    assert!(
        !home.path().join("data").join("mnemora.db").exists(),
        "the hook never invents an installation"
    );
}

/// S3/S4: the CLI help documents the hook subcommand and that it runs only when
/// invoked — no resident watcher is installed by this feature.
#[test]
fn help_documents_the_hook_and_its_explicit_invocation() {
    let output = Command::new(BIN)
        .arg("--help")
        .output()
        .expect("run `mnemora --help`");
    assert!(output.status.success(), "{output:?}");
    let text = stdout(&output);
    assert!(text.contains("mnemora hook commit"), "{text}");
    assert!(
        text.contains("nothing watches the filesystem"),
        "the S4 placement note lives in the help text: {text}"
    );
    assert!(
        text.contains("fact_revalidation"),
        "the help names the typed candidate kind: {text}"
    );

    // `hook` is a real subcommand, not only help text.
    let missing = Command::new(BIN)
        .arg("hook")
        .output()
        .expect("run `mnemora hook`");
    assert!(!missing.status.success(), "`hook` alone refuses: {missing:?}");
    let message = stderr(&missing);
    assert!(message.contains("hook"), "{message}");
}
