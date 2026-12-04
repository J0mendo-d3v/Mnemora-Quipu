//! Docs drift verifier (spec S2, task H2): `docs/RUNBOOK.md` §8's post-commit
//! hook claims against the REAL CLI of this crate.
//!
//! The daemon crate has no library target, so `usage()` (`src/main.rs`) is only
//! reachable at runtime: this verifier spawns the built binary
//! (`env!("CARGO_BIN_EXE_mnemora")`) instead of importing it, and drives real
//! `hook commit` runs for the claims that only the run can prove. The runbook
//! itself is compiled in, so editing it re-runs this verifier — the doc stays
//! hand-written (no generation pipeline), this test fails when it drifts.
//!
//! Pinned, doc ⇄ CLI:
//!
//! - the `--root` and `--data-dir` flags: named in §8, in the binary's own
//!   usage, and accepted by a real run;
//! - the ignored git arguments: §8 and the help say positional arguments after
//!   `commit` are ignored, and a run with extra positionals still succeeds;
//! - the summary-line wording (`candidates enqueued`, with `commit: none` in a
//!   repository that has no commit yet);
//! - the three honesty notes: explicit invocation only, nothing watches the
//!   filesystem, and a merge commit enqueues nothing. The first two are pinned
//!   in both texts; the merge note is pinned against behavior, because the help
//!   text does not carry that sentence — the run is the honest witness there.
//!
//! Scratch state (fixture repositories, data dir) lives in the system temp dir,
//! never in the worktree.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::tempdir;

/// The binary under test (Cargo builds it for integration tests).
const BIN: &str = env!("CARGO_BIN_EXE_mnemora");

/// The runbook, compiled in so a docs edit re-runs this verifier.
const RUNBOOK: &str = include_str!("../../../docs/RUNBOOK.md");

// ---------------------------------------------------------------------------
// The doc side
// ---------------------------------------------------------------------------

/// The §8 hook section of the runbook: from its heading to the next `## ` one.
fn runbook_hook_section(runbook: &str) -> String {
    let start = runbook
        .find("## 8. Post-commit hook")
        .unwrap_or_else(|| panic!("docs/RUNBOOK.md no longer has a §8 hook section"));
    let rest = &runbook[start..];
    let end = rest[3..]
        .find("\n## ")
        .map(|index| index + 3)
        .unwrap_or(rest.len());
    rest[..end].to_owned()
}

/// Both texts are hard line wraps of prose, so a claim is matched by its words
/// rather than by where a line was wrapped.
fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---------------------------------------------------------------------------
// The CLI side
// ---------------------------------------------------------------------------

/// The binary's own help text (`mnemora --help`, stdout).
fn help_text() -> String {
    let output = Command::new(BIN)
        .arg("--help")
        .output()
        .expect("run `mnemora --help`");
    assert!(output.status.success(), "`--help` failed: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `hook commit` in `root` with `--data-dir`, plus any extra arguments.
fn hook_commit(root: &Path, data_dir: &Path, extra: &[&str]) -> Output {
    Command::new(BIN)
        .arg("hook")
        .arg("commit")
        .arg("--root")
        .arg(root)
        .arg("--data-dir")
        .arg(data_dir)
        .args(extra)
        .output()
        .expect("run `mnemora hook commit`")
}

/// One git command in `repo`, with the determinism knobs the other daemon tests
/// use, so the verifier is independent of the developer's git config. `None`
/// when the git binary is unavailable (the caller skips).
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

/// `git init` in `repo`; `false` when the git binary is unavailable.
fn init_repo(repo: &Path) -> bool {
    if run_git(repo, None, &["--version"]).is_none() {
        return false;
    }
    git(repo, &["init", "-q"]);
    true
}

/// Stage everything and commit it on the current branch; returns the oid.
fn commit_all(repo: &Path, file: &str, content: &str, message: &str, date: &str) -> String {
    fs::write(repo.join(file), content).expect("write the fixture file");
    git(repo, &["add", "-A"]);
    let output = run_git(repo, Some(date), &["commit", "-q", "-m", message])
        .expect("git binary required");
    assert!(
        output.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    git(repo, &["rev-parse", "HEAD"])
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

// ---------------------------------------------------------------------------
// Verifier
// ---------------------------------------------------------------------------

/// S2: every hook claim §8 makes in prose is the binary's own claim too — the
/// two flags, the ignored git arguments, the summary-line wording and the S4
/// placement notes. Drift on either side fails here, naming the file.
#[test]
fn runbook_hook_section_matches_the_cli_help() {
    let section = collapsed(&runbook_hook_section(RUNBOOK));
    let help = collapsed(&help_text());

    // Flags: documented in §8, documented by the binary, usable by a run (the
    // run itself is pinned in `hook_flags_and_ignored_git_args_are_real`).
    for flag in ["--root", "--data-dir"] {
        assert!(
            section.contains(flag),
            "docs/RUNBOOK.md §8 no longer documents {flag}: {section}"
        );
        assert!(
            help.contains(flag),
            "the `hook` help no longer documents {flag}: {help}"
        );
    }
    assert!(
        help.contains("mnemora hook commit [--root DIR] [--data-dir DIR]"),
        "the usage line names the hook's two flags: {help}"
    );

    // Ignored git arguments (git passes hooks its own): both sides say so.
    assert!(
        section.contains("positional arguments after `commit` are ignored"),
        "docs/RUNBOOK.md §8 no longer says positional git arguments are ignored: {section}"
    );
    assert!(
        help.contains("positional arguments after commit are ignored"),
        "the `hook` help no longer says positional git arguments are ignored: {help}"
    );

    // The summary line the doc quotes is the line the binary prints.
    assert!(
        section.contains("hook commit: candidates enqueued: "),
        "docs/RUNBOOK.md §8 no longer quotes the summary line: {section}"
    );

    // S4 honesty notes, in both texts: explicit invocation only, and nothing
    // watches the filesystem.
    assert!(
        section.contains("explicit invocation only"),
        "docs/RUNBOOK.md §8 lost the explicit-invocation note: {section}"
    );
    assert!(
        help.contains("runs only when it is invoked"),
        "the `hook` help lost the explicit-invocation note: {help}"
    );
    assert!(
        section.contains("nothing watches the filesystem"),
        "docs/RUNBOOK.md §8 lost the no-watcher note: {section}"
    );
    assert!(
        help.contains("nothing watches the filesystem"),
        "the `hook` help lost the no-watcher note: {help}"
    );

    // The merge-commit note: §8 claims it, the run proves it
    // (`a_merge_commit_enqueues_nothing`).
    assert!(
        section.contains("merge commit") && section.contains("enqueues nothing"),
        "docs/RUNBOOK.md §8 lost the merge-commit note: {section}"
    );

    // No job rides along with the hook (PA3) — the doc and the help agree.
    assert!(
        section.contains("enqueues no job"),
        "docs/RUNBOOK.md §8 no longer states the hook enqueues no job: {section}"
    );
    assert!(
        help.contains("no job is enqueued or executed"),
        "the `hook` help no longer states the hook enqueues no job: {help}"
    );
}

/// S2: the flags §8 documents are real (a run accepts both), the git arguments
/// §8 says are ignored are ignored (extra positionals change nothing), and a
/// repository without commits prints the summary line §8 quotes, `commit: none`
/// included.
#[test]
fn hook_flags_and_ignored_git_args_are_real() {
    let home = tempdir().expect("system temp dir");
    let repo = home.path().join("empty-repo");
    fs::create_dir_all(&repo).expect("create the repo dir");
    if !init_repo(&repo) {
        eprintln!("SKIP hook_flags_and_ignored_git_args_are_real: git unavailable");
        return;
    }
    let data_dir = home.path().join("data");

    // Both documented flags, plus the positional arguments a git hook forwards
    // whenever it is installed as `post-commit`/`post-rewrite`.
    let output = hook_commit(&repo, &data_dir, &["0123456", "89abcde"]);
    assert!(
        output.status.success(),
        "the documented invocation must succeed: {output:?}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = stdout(&output);
    assert!(
        text.contains("hook commit: candidates enqueued: 0, facts: [], commit: none"),
        "the summary line §8 quotes, with `commit: none` for a repository \
         without commits: {text:?}"
    );
    assert!(
        text.contains("nothing watches the filesystem"),
        "the run repeats the placement note: {text:?}"
    );
    assert!(
        !data_dir.join("mnemora.db").exists(),
        "an empty run never invents an installation"
    );
}

/// S2: §8's claim that a merge commit enqueues nothing is real — a real merge
/// commit reaches the hook as HEAD, the run exits 0 and queues zero candidates.
#[test]
fn a_merge_commit_enqueues_nothing() {
    let home = tempdir().expect("system temp dir");
    let repo = home.path().join("merge-repo");
    fs::create_dir_all(&repo).expect("create the repo dir");
    if !init_repo(&repo) {
        eprintln!("SKIP a_merge_commit_enqueues_nothing: git unavailable");
        return;
    }
    commit_all(&repo, "a.txt", "a\n", "base", "2026-01-01T00:00:01+0000");
    git(&repo, &["checkout", "-q", "-b", "feature"]);
    commit_all(&repo, "b.txt", "b\n", "feature work", "2026-01-01T00:00:02+0000");
    git(&repo, &["checkout", "-q", "main"]);
    commit_all(&repo, "c.txt", "c\n", "main work", "2026-01-01T00:00:03+0000");
    git(&repo, &["merge", "--no-ff", "-m", "merge feature", "feature"]);
    assert_eq!(
        git(&repo, &["rev-list", "--min-parents=2", "--count", "HEAD"]),
        "1",
        "the fixture HEAD is a merge commit"
    );
    let short = git(&repo, &["rev-parse", "--short", "HEAD"]);

    // The hook refuses a data directory without a database (`mnemora run`
    // installs one), so this verifier installs a real, empty store first.
    let data_dir = home.path().join("data");
    drop(engine::Store::open(data_dir.join("mnemora.db")).expect("install the store"));

    let output = hook_commit(&repo, &data_dir, &[]);
    assert!(
        output.status.success(),
        "a merge commit is an honest empty run: {output:?}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = stdout(&output);
    assert!(
        text.contains(&format!(
            "hook commit: candidates enqueued: 0, facts: [], commit: {short}"
        )),
        "§8's merge claim, observed: {text:?}"
    );
}
