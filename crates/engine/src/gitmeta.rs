//! Git attribution delta (D17-S1) — F3d, task T7 [S15,S10].
//!
//! S1 is an *attribution* axis: for the paths the caller already cares about
//! (manifests today, code files later) resolve `last_commit` (`oid`, short oid,
//! author, subject, author timestamp) plus `commit_count` in ONE pass.
//! Blame is not used here at all — `git blame` is an on-demand, per-line
//! question (D17: blame-lite stays a separate future surface), and walking it
//! per path is exactly the cost S1 exists to avoid.
//!
//! ## One process, incremental walk, early stop
//!
//! [`attribute`] spawns a single
//! `git log --name-only -z --no-renames --format=%H␉%h␉%an␉%at␉%s` (␉ = TAB)
//! and reads it as a stream, newest commit first (git's default reverse
//! chronological order by *commit* date — author timestamps are reported, never
//! used for ordering). The walk terminates as soon as
//!
//! 1. every requested path has been seen at least once, and
//! 2. the walk reaches a commit that touches none of the requested paths;
//!
//! so a query for one recently-changed file never walks the whole history.
//! `commit_count` counts the commits that touched the path *within the walked
//! window*: exact for a path whose touches are contiguous from `HEAD`, and a
//! saturation count for the deepest path. [`GitAttribution::commits_walked`]
//! is the observable size of that window.
//!
//! ## Failure modes (deterministic, fail closed)
//!
//! - git binary missing → [`GitError::Unavailable`] (callers may degrade; the
//!   tests SKIP instead of failing);
//! - not a repository / repository unusable → [`GitError::Failed`] with the
//!   stderr text — never a silently empty attribution;
//! - a repository with no commits is an empty attribution, not an error;
//! - a non-UTF-8 path is not attributable (paths are compared as UTF-8 text);
//! - a commit whose `%at` is not a number keeps its entry with
//!   `timestamp = None` (no commit is dropped for a bad timestamp).
//!
//! The child runs under `LC_ALL=C`, so its diagnostic text does not depend on
//! the developer's locale: the empty-repository case is recognized by message,
//! and every other failure carries the (now deterministic) stderr.
//!
//! ## The last commit (C2/S2)
//!
//! [`last_commit`] is the hook's read: the commit `HEAD` names plus every path
//! it changed, in the same one-process, `LC_ALL=C` style as [`attribute`] and
//! with the same emptiness rule. It exists beside the attribution walk instead
//! of as a second git layer: both are thin readers of the git binary, and the
//! engine keeps nothing else about git.
//!
//! ## Dependency note (engine requirement)
//!
//! D1 names gitoxide as the long-term git backend, but S1 only needs a commit
//! walk and adding gitoxide is a heavy dependency for it. Per the T7 decision
//! the engine therefore reads git through the **git binary**: `git >= 2.20` on
//! PATH is an engine requirement of this module (the flags used are
//! `--no-renames`, `--name-only`, `-z` and `--format`, all available well
//! before 2.20). Reading git in one pass, without a network, stays inside the
//! S1 contract.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Newest commit that touched a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// Full commit id.
    pub oid: String,
    /// Abbreviated commit id (git's own abbreviation).
    pub short_oid: String,
    /// Author name as recorded in the commit.
    pub author: String,
    /// First line of the commit message.
    pub subject: String,
    /// Author timestamp (seconds since the epoch); `None` for a commit whose
    /// `%at` is not a number.
    pub timestamp: Option<i64>,
}

/// Attribution of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathAttribution {
    /// Commit that changed the path last.
    pub last_commit: CommitInfo,
    /// Commits that touched the path inside the walked window (see the module
    /// docs for the saturation rule).
    pub commit_count: u32,
}

/// Result of one attribution pass, keyed by the normalized query path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitAttribution {
    pub per_path: std::collections::BTreeMap<PathBuf, PathAttribution>,
    /// Number of commits the pass actually read (including the commit that
    /// ended the walk). Smaller than the repository history when the early stop
    /// applied.
    pub commits_walked: u64,
}

/// Fail-closed attribution errors.
#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error(
        "git binary is not available on PATH (the S1 attribution delta requires `git >= 2.20`): {0}"
    )]
    Unavailable(#[source] std::io::Error),
    #[error("`git log` failed in {root}: {stderr}")]
    Failed { root: PathBuf, stderr: String },
    #[error("not a git repository: {root} (git: {stderr})")]
    NotARepository { root: PathBuf, stderr: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// One commit read from the repository's `HEAD` (C2/S2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommit {
    /// Full commit id.
    pub oid: String,
    /// Abbreviated commit id (git's own abbreviation).
    pub short_oid: String,
    /// Absolute path of the repository top level the paths are relative to.
    pub root: PathBuf,
    /// Paths the commit changed, repo-relative, sorted and deduplicated.
    pub paths: Vec<String>,
}

/// Attribute every path in `paths` (relative to `root`, or absolute under it)
/// with one streamed `git log` pass. Paths that git does not know — untracked
/// or never committed — simply stay absent from
/// [`GitAttribution::per_path`].
pub fn attribute(root: &Path, paths: &[PathBuf]) -> Result<GitAttribution, GitError> {
    let queries: BTreeSet<PathBuf> = paths
        .iter()
        .map(|path| normalize_query_path(root, path))
        .collect();
    let mut attribution = GitAttribution::default();
    if queries.is_empty() {
        return Ok(attribution);
    }

    let mut child = Command::new("git")
        .current_dir(root)
        .args([
            "log",
            "--name-only",
            "-z",
            // Deterministic even when the user's config enables rename
            // detection: a renamed manifest is seen under its new path only.
            "--no-renames",
            "--format=%H%x09%h%x09%an%x09%at%x09%s",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Locale-independent diagnostics (see the module docs).
        .env("LC_ALL", "C")
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => GitError::Unavailable(error),
            _ => GitError::Io(error),
        })?;

    let stdout = child.stdout.take().expect("stdout is piped");
    let mut reader = BufReader::new(stdout);
    let mut record = Vec::new();
    let mut current: Option<CommitInfo> = None;
    let mut touched_any = false;
    let mut stopped_early = false;

    loop {
        record.clear();
        if reader.read_until(0, &mut record)? == 0 {
            break;
        }
        let token = trim_record(&record);
        if token.is_empty() {
            continue;
        }
        if let Some(commit) = parse_commit_header(token) {
            // A new commit starts: the previous one is complete. Stop when it
            // touched nothing of interest and every query already has a hit.
            if current.is_some()
                && !touched_any
                && attribution.per_path.len() == queries.len()
            {
                stopped_early = true;
                break;
            }
            attribution.commits_walked += 1;
            current = Some(commit);
            touched_any = false;
            continue;
        }
        let Some(query) = queries.get(Path::new(token)) else {
            continue;
        };
        touched_any = true;
        let commit = current.clone().expect("git prints paths after their commit");
        let entry = attribution
            .per_path
            .entry(query.clone())
            .or_insert_with(|| PathAttribution { last_commit: commit, commit_count: 0 });
        entry.commit_count += 1;
    }

    // Drain stderr before waiting so a verbose failure can never block.
    let mut stderr = String::new();
    if let Some(mut handle) = child.stderr.take() {
        let _ = handle.read_to_string(&mut stderr);
    }
    if stopped_early {
        // The walk stopped mid-stream: `git log` may still be writing, so it is
        // killed instead of drained. A killed child is the expected outcome of
        // the early stop, never an error.
        let _ = child.kill();
        let _ = child.wait();
        return Ok(attribution);
    }
    let status = child.wait()?;
    if !status.success() {
        // A repository without commits has nothing to attribute; that is an
        // empty result, not a failure.
        if stderr.contains("does not have any commits") {
            return Ok(GitAttribution::default());
        }
        return Err(GitError::Failed { root: root.to_path_buf(), stderr: stderr.trim().to_owned() });
    }
    Ok(attribution)
}

/// The last commit of the repository containing `root`, read in one
/// locale-independent `git` pass (C2/S2).
///
/// One child process, two questions: [`repository_root`] resolves the top level
/// with `git rev-parse --show-toplevel` (which is also the honest "is this a
/// repository?" check), then `git log -1 --name-only -z --no-renames
/// --format=%H␉%h` reports the commit and the paths it changed. The child
/// runs under `LC_ALL=C` (deterministic diagnostics, exactly like
/// [`attribute`]), paths are reported repo-relative and sorted, and a
/// repository without commits is `Ok(None)` — the emptiness rule this module
/// already applies to the attribution walk.
///
/// A merge commit's combined diff names no paths, so such a commit surfaces
/// nothing: the hook proposes no candidate rather than inventing one.
pub fn last_commit(root: &Path) -> Result<Option<LastCommit>, GitError> {
    let top = repository_root(root)?;
    let mut child = Command::new("git")
        .current_dir(&top)
        .args([
            "log",
            "-1",
            "--name-only",
            "-z",
            // A rename is a delete plus an add, so both paths surface: the old
            // path's symbols were touched too.
            "--no-renames",
            // No revision argument on purpose: `HEAD` as a pathspec-free
            // revision makes an unborn branch fail as an unknown revision,
            // while the bare default reports the empty-repository message this
            // module already recognizes (`does not have any commits`).
            "--format=%H%x09%h",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LC_ALL", "C")
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => GitError::Unavailable(error),
            _ => GitError::Io(error),
        })?;

    let stdout = child.stdout.take().expect("stdout is piped");
    let mut reader = BufReader::new(stdout);
    let mut record = Vec::new();
    let mut header: Option<(String, String)> = None;
    let mut paths: BTreeSet<String> = BTreeSet::new();
    loop {
        record.clear();
        if reader.read_until(0, &mut record)? == 0 {
            break;
        }
        let token = trim_record(&record);
        if token.is_empty() {
            continue;
        }
        if header.is_none() {
            header = parse_last_commit_header(token);
            if header.is_none() {
                // The first record is never a path: a stream without a commit
                // header is a failure, not an empty commit.
                break;
            }
            continue;
        }
        paths.insert(token.to_owned());
    }

    let mut stderr = String::new();
    if let Some(mut handle) = child.stderr.take() {
        let _ = handle.read_to_string(&mut stderr);
    }
    let status = child.wait()?;
    if !status.success() {
        // Same emptiness rule as the attribution walk: a repository without
        // commits has nothing to read, which is not a failure.
        if stderr.contains("does not have any commits") {
            return Ok(None);
        }
        return Err(GitError::Failed {
            root: root.to_path_buf(),
            stderr: stderr.trim().to_owned(),
        });
    }
    let Some((oid, short_oid)) = header else {
        return Err(GitError::Failed {
            root: root.to_path_buf(),
            stderr: "`git log -1` printed no commit header".to_owned(),
        });
    };
    Ok(Some(LastCommit {
        oid,
        short_oid,
        root: top,
        paths: paths.into_iter().collect(),
    }))
}

/// Repository top level of `root` — the base the reported paths are relative
/// to — or [`GitError::NotARepository`] when `root` is not inside one.
///
/// A root *below* the top level is accepted and resolves upward, which is what
/// a hook installed in a subdirectory would pass; the paths stay repo-relative,
/// the form `mq_files.path` stores.
fn repository_root(root: &Path) -> Result<PathBuf, GitError> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => GitError::Unavailable(error),
            _ => GitError::Io(error),
        })?;
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if !output.status.success() {
        return Err(GitError::NotARepository {
            root: root.to_path_buf(),
            stderr,
        });
    }
    let top = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if top.is_empty() {
        return Err(GitError::NotARepository {
            root: root.to_path_buf(),
            stderr,
        });
    }
    Ok(PathBuf::from(top))
}

/// Parse the `%H␉%h` header record of [`last_commit`]'s stream.
fn parse_last_commit_header(token: &str) -> Option<(String, String)> {
    let (oid, short_oid) = token.split_once('\t')?;
    let is_hex = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if oid.len() != 40 || !is_hex(oid) || !is_hex(short_oid) {
        return None;
    }
    Some((oid.to_owned(), short_oid.to_owned()))
}

/// One NUL-terminated record of the `-z` stream: drop the terminator and the
/// `\n` separator git prints before a commit's path list.
fn trim_record(record: &[u8]) -> &str {
    let record = record.strip_suffix(b"\0").unwrap_or(record);
    let text = std::str::from_utf8(record).unwrap_or_default();
    text.trim_start_matches(['\n', '\r'])
}

/// Parse a `%H␉%h␉%an␉%at␉%s` header record; `None` when the record is a path.
/// (A path can only be mistaken for a header in the pathological case of 40
/// hex digits followed by tabs, which real trees do not have.)
fn parse_commit_header(token: &str) -> Option<CommitInfo> {
    let mut fields = token.splitn(5, '\t');
    let oid = fields.next()?;
    let short_oid = fields.next()?;
    let author = fields.next()?;
    let timestamp = fields.next()?;
    let subject = fields.next().unwrap_or("");
    if oid.len() != 40 || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(CommitInfo {
        oid: oid.to_owned(),
        short_oid: short_oid.to_owned(),
        author: author.to_owned(),
        subject: subject.to_owned(),
        // "commits-without-timestamp tolerance": a bad/absent `%at` becomes
        // `None` and the commit is still attributed.
        timestamp: timestamp.trim().parse::<i64>().ok(),
    })
}

/// Normalize a query path to the root-relative form git prints: absolute paths
/// under `root` are stripped, `.` components and separators are dropped.
/// `..`/root prefixes are not resolved — the contract is "relative to root (or
/// absolute under it)".
fn normalize_query_path(root: &Path, path: &Path) -> PathBuf {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let mut normalized = PathBuf::new();
    for component in relative.components() {
        if let Component::Normal(part) = component {
            normalized.push(part);
        }
    }
    normalized
}
