//! Canonical scope resolver — F1b, task T2 [S1,S4] (decision D10: scope
//! identity = canonical resolver, config → git → fail-closed; worktrees share
//! identity; Engram discipline §8 "canonical project resolution").
//!
//! A scope is identified by [`ScopeId`], the pair
//! `<normalized project>@<sha256-8hex of the canonical identity>`:
//!
//! - the project half is [`normalize_project_name`] of the repo/dir name
//!   (lowercase, every run of non-alphanumerics collapsed to one `-`);
//! - the digest half is the first 8 hex digits of SHA-256 over the canonical
//!   (absolute, symlink-resolved) identity path as UTF-8 text. 32 bits of
//!   digest is the Engram-style short id: enough to separate the handful of
//!   scopes one user has, and never the sole identity (the project name and
//!   the bound directory travel with it).
//!
//! Resolution chain ([`resolve`], in order, first hit wins):
//!
//! 1. **explicit override** — a caller-chosen `ScopeId` (e.g. a CLI `--scope`);
//! 2. **config binding** — `~/.mnemora/config.toml` `[projects.<name>]`
//!    (D20 durable layout). Identity = the bound `path` directory, so every
//!    directory below it resolves to the same scope;
//! 3. **git binding** — walk the ancestors of `cwd` for a `.git` directory or
//!    `.git` file. Identity = the canonical *git common dir*: `<root>/.git`
//!    for a normal repo, and for a linked worktree the `.git` file's
//!    `gitdir: <main>/.git/worktrees/<name>` with the `/worktrees/<name>`
//!    suffix stripped — so a repo and all its worktrees share one scope;
//! 4. **single-child promotion** — `cwd` is not inside a repo but holds
//!    exactly one child directory that is a repo root → promote to it;
//! 5. **ambiguity** — two or more candidate repos under `cwd` ⇒
//!    [`ScopeError::Ambiguous`] listing every candidate (fail-closed, D10/D15:
//!    Mnemora never guesses a scope and silently splits a graph);
//! 6. **auto scope** — no repo and no config binding: scope from the
//!    normalized directory name, identity = the canonical directory.
//!
//! Config file subset (hand-rolled line parse: no TOML dependency, D-note
//! "keep deps zero"). Only this shape is understood; everything else is
//! ignored, and a malformed or unreadable file yields no bindings rather than
//! an error:
//!
//! ```toml
//! # a project scope bound to a directory tree
//! [projects.acme-platform]
//! path = "/home/user/work/acme-platform"
//! ```
//!
//! Matching is prefix-based on path components; the deepest matching `path`
//! wins. A config binding is an explicit user decision, which is why it
//! outranks the git anchor.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// Canonical, stable scope identity (D10): `<project>@<sha256-8hex>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScopeId {
    project: String,
    digest: String,
}

impl ScopeId {
    /// Build the id for a project name and an identity string (the canonical
    /// identity text, e.g. a canonicalized path).
    pub fn from_identity(project: &str, identity: &str) -> ScopeId {
        ScopeId {
            project: normalize_project_name(project),
            digest: sha256::hex8(identity.as_bytes()),
        }
    }

    /// Build the id for a project name and a filesystem identity path, hashed
    /// as its UTF-8 text (callers canonicalize first; see
    /// [`canonical_or_absolute`]).
    pub fn from_identity_path(project: &str, identity: &Path) -> ScopeId {
        ScopeId::from_identity(project, &identity.to_string_lossy())
    }

    /// Normalized project half of the id.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// Eight lowercase hex digits of the identity's SHA-256.
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// Strict inverse of [`fmt::Display`]: `<normalized project>@<8 lowercase hex>`
/// (F2).
///
/// Nothing is normalized and nothing is guessed (D10): a value that is not
/// already a canonical id is a typed error, so a caller fails closed instead of
/// inventing a scope no resolver would produce. The project half must be exactly
/// what [`normalize_project_name`] yields (lowercase alphanumerics with single
/// interior `-`), and the digest exactly eight lowercase hex digits — the shape
/// [`ScopeId::from_identity`] emits.
impl FromStr for ScopeId {
    type Err = ScopeParseError;

    fn from_str(raw: &str) -> Result<ScopeId, ScopeParseError> {
        let (project, digest) = raw
            .split_once('@')
            .ok_or_else(|| ScopeParseError::new(raw))?;
        let canonical_project = !project.is_empty() && normalize_project_name(project) == project;
        let canonical_digest = digest.len() == 8
            && digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if !canonical_project || !canonical_digest {
            return Err(ScopeParseError::new(raw));
        }
        Ok(ScopeId {
            project: project.to_owned(),
            digest: digest.to_owned(),
        })
    }
}

/// Fail-closed parse failure of a canonical scope id (F2): the input travels with
/// the error, so a refusal can name the value it rejected.
#[derive(Debug, thiserror::Error)]
#[error("malformed scope id {input:?}: expected <project>@<8 lowercase hex>")]
pub struct ScopeParseError {
    input: String,
}

impl ScopeParseError {
    fn new(input: &str) -> ScopeParseError {
        ScopeParseError {
            input: input.to_owned(),
        }
    }
}

impl fmt::Display for ScopeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.project, self.digest)
    }
}

/// Canonical project-name half of a [`ScopeId`]: lowercase, every run of
/// non-alphanumeric characters collapsed into a single `-`, no leading or
/// trailing `-`. Only ASCII alphanumerics survive (ids stay portable in SQLite
/// and URL/query positions); a name that normalizes to nothing becomes
/// `scope`.
pub fn normalize_project_name(raw: &str) -> String {
    let mut normalized = String::with_capacity(raw.len());
    for ch in raw.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            normalized.push(ch);
        } else if !normalized.is_empty() && !normalized.ends_with('-') {
            normalized.push('-');
        }
    }
    while normalized.ends_with('-') {
        normalized.pop();
    }
    if normalized.is_empty() {
        "scope".to_owned()
    } else {
        normalized
    }
}

/// Fail-closed resolver failure (D10/D15).
#[derive(Debug, thiserror::Error)]
pub enum ScopeError {
    /// Rule 5: several candidate repositories under one directory — the
    /// resolver refuses to pick one. `candidates` is sorted and canonical.
    #[error(
        "ambiguous scope (fail-closed D10/D15): candidate repositories under {parent:?}: {candidates:?}"
    )]
    Ambiguous {
        parent: PathBuf,
        candidates: Vec<PathBuf>,
    },
}

/// Injectable config bindings: `<directory> → project name`, loaded from the
/// documented `[projects.<name>] path = "..."` subset of
/// `~/.mnemora/config.toml` or injected directly in tests.
#[derive(Debug, Default, Clone)]
pub struct ConfigBindings {
    entries: Vec<(PathBuf, String)>,
}

impl ConfigBindings {
    /// No bindings: the resolver falls through to git and auto scopes.
    pub fn empty() -> Self {
        ConfigBindings::default()
    }

    /// Bind one directory tree to a project name (parser internal; callers
    /// inject bindings by passing the [`ConfigBindings`] value itself).
    fn insert(&mut self, dir: impl Into<PathBuf>, project: impl Into<String>) {
        self.entries.push((dir.into(), project.into()));
    }

    /// Parse the documented minimal subset (see the module docs). Lenient by
    /// design: unknown sections/keys, comments and malformed lines are
    /// ignored, never fatal.
    pub fn from_toml(text: &str) -> ConfigBindings {
        let mut bindings = ConfigBindings::empty();
        let mut current: Option<(String, Option<PathBuf>)> = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(header) = line.strip_prefix('[') {
                finish_entry(&mut bindings, &mut current);
                if let Some(name) = header
                    .strip_suffix(']')
                    .and_then(|section| section.trim().strip_prefix("projects."))
                {
                    current = Some((name.trim().to_owned(), None));
                }
                continue;
            }
            if let Some((key, value)) = line.split_once('=')
                && key.trim() == "path"
                && let Some((_, path)) = current.as_mut()
            {
                *path = Some(toml_value(value));
            }
        }
        finish_entry(&mut bindings, &mut current);
        bindings
    }

    /// Load `$HOME/.mnemora/config.toml` (D20 durable layout); the daemon
    /// calls this once and hands the bindings to [`resolve`]. A missing,
    /// unreadable or malformed file means "no bindings".
    pub fn load() -> ConfigBindings {
        let Some(home) = std::env::var_os("HOME") else {
            return ConfigBindings::empty();
        };
        let path = PathBuf::from(home).join(".mnemora").join("config.toml");
        match fs::read_to_string(path) {
            Ok(text) => ConfigBindings::from_toml(&text),
            Err(_) => ConfigBindings::empty(),
        }
    }

    /// Deepest binding whose directory is an ancestor of (or equal to) `cwd`.
    fn lookup(&self, cwd: &Path) -> Option<ScopeId> {
        let cwd = canonical_or_absolute(cwd);
        let mut best: Option<(usize, PathBuf, String)> = None;
        for (dir, project) in &self.entries {
            let dir = canonical_or_absolute(dir);
            if !cwd.starts_with(&dir) {
                continue;
            }
            let depth = dir.components().count();
            if best.as_ref().is_none_or(|(best_depth, _, _)| depth > *best_depth) {
                best = Some((depth, dir, project.clone()));
            }
        }
        best.map(|(_, dir, project)| ScopeId::from_identity_path(&project, &dir))
    }
}

/// Resolve the canonical scope of `cwd` (see the module docs for the chain).
pub fn resolve(
    cwd: &Path,
    config: &ConfigBindings,
    explicit: Option<&ScopeId>,
) -> Result<ScopeId, ScopeError> {
    // Rule 1: an explicit caller choice is final.
    if let Some(explicit) = explicit {
        return Ok(explicit.clone());
    }
    let cwd = canonical_or_absolute(cwd);

    // Rule 2: config binding outranks the git anchor (an explicit user
    // decision, e.g. a repo that belongs to a broader project scope).
    if let Some(scope) = config.lookup(&cwd) {
        return Ok(scope);
    }

    // Rule 3: git anchor in the ancestors (worktrees share the common dir).
    if let Some(common_dir) = find_git_common_dir(&cwd) {
        return Ok(ScopeId::from_identity_path(&repo_name(&common_dir), &common_dir));
    }

    // Rules 4/5: promote a single child repo, fail closed on several.
    let candidates = child_repo_roots(&cwd);
    match candidates.as_slice() {
        [only] => match find_git_common_dir(only) {
            Some(common_dir) => Ok(ScopeId::from_identity_path(&repo_name(&common_dir), &common_dir)),
            // `.git` vanished between listing and inspection: fall back to the
            // repo root itself instead of guessing a different scope.
            None => Ok(ScopeId::from_identity_path(&repo_name(only), only)),
        },
        [] => {
            // Rule 6: deterministic auto scope from the directory name.
            let name = cwd
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| cwd.display().to_string());
            Ok(ScopeId::from_identity_path(&normalize_project_name(&name), &cwd))
        }
        _ => Err(ScopeError::Ambiguous {
            parent: cwd,
            candidates,
        }),
    }
}

/// Canonical git *common dir* for `start`, walking ancestors for a `.git`
/// directory or a linked-worktree `.git` file.
fn find_git_common_dir(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        match fs::metadata(&dot_git) {
            Ok(metadata) if metadata.is_dir() => {
                return Some(canonical_or_absolute(&dot_git));
            }
            Ok(metadata) if metadata.is_file() => {
                let Ok(content) = fs::read_to_string(&dot_git) else {
                    continue;
                };
                let Some(git_dir) = parse_gitdir_file(&content) else {
                    continue;
                };
                let git_dir = if git_dir.is_absolute() {
                    git_dir
                } else {
                    dir.join(git_dir)
                };
                return Some(common_dir_of(&canonical_or_absolute(&git_dir)));
            }
            _ => continue,
        }
    }
    None
}

/// `gitdir: <path>` line of a linked-worktree/submodule `.git` file.
fn parse_gitdir_file(content: &str) -> Option<PathBuf> {
    let raw = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))?
        .trim();
    if raw.is_empty() {
        None
    } else {
        Some(PathBuf::from(raw))
    }
}

/// Strip the linked-worktree suffix: `<main>/.git/worktrees/<name>` is the
/// same repository as `<main>/.git`, so both worktrees and the main checkout
/// hash the same identity (D10, Engram RE §8).
fn common_dir_of(git_dir: &Path) -> PathBuf {
    if let Some(parent) = git_dir.parent()
        && parent.file_name() == Some(OsStr::new("worktrees"))
        && let Some(common) = parent.parent()
    {
        return common.to_path_buf();
    }
    git_dir.to_path_buf()
}

/// Project name of a git identity: the repo dir name (`.git` skipped), so a
/// worktree is named after the main repository, not its own directory.
fn repo_name(common_dir: &Path) -> String {
    let repo_root = if common_dir.file_name() == Some(OsStr::new(".git")) {
        common_dir.parent().unwrap_or(common_dir)
    } else {
        common_dir
    };
    let name = repo_root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    normalize_project_name(&name)
}

/// Child directories of `parent` that are repo roots (contain `.git`), sorted
/// and canonical.
fn child_repo_roots(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut roots: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join(".git").exists())
        .map(|path| canonical_or_absolute(&path))
        .collect();
    roots.sort();
    roots.dedup();
    roots
}

/// Absolute, symlink-resolved form of `path`; falls back to the absolute path
/// when the target does not exist and cannot be resolved.
fn canonical_or_absolute(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    if path.is_absolute() {
        return path.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(path),
        Err(_) => path.to_path_buf(),
    }
}

/// `path = "..."` value: quoted string up to the closing quote, otherwise the
/// bare token up to a trailing `#` comment.
fn toml_value(raw: &str) -> PathBuf {
    let raw = raw.trim();
    for quote in ['"', '\''] {
        if let Some(rest) = raw.strip_prefix(quote)
            && let Some(end) = rest.find(quote)
        {
            return PathBuf::from(&rest[..end]);
        }
    }
    PathBuf::from(raw.split('#').next().unwrap_or("").trim())
}

/// Record a parsed `[projects.<name>]` entry that carried a `path`.
fn finish_entry(bindings: &mut ConfigBindings, current: &mut Option<(String, Option<PathBuf>)>) {
    if let Some((project, Some(path))) = current.take() {
        bindings.insert(path, project);
    }
}

/// SHA-256 (FIPS 180-4). Hand-rolled to keep the dependency set at zero: the
/// digest suffixes scope ids and the builder's idempotency fingerprints, and
/// the known-answer vector (`sha256("abc")`) is pinned by the tests.
///
/// Public because it is the repository's ONE hash implementation: the frozen
/// retrieval corpus (`crates/engine/tests/eval`, round v1.7.0 T2) pins its
/// content with it instead of growing a second hasher for test glue.
pub mod sha256 {
    /// First 64 bits of the fractional parts of the cube roots of the first 64
    /// primes (FIPS 180-4 §4.2.2).
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    /// First 8 hex digits of the SHA-256 of `data` (scope-id suffix).
    pub(super) fn hex8(data: &[u8]) -> String {
        hex(data)[..8].to_owned()
    }

    /// Full 64 lowercase hex digits of the SHA-256 of `data` (capture
    /// fingerprints and excerpt hashes).
    pub fn hex(data: &[u8]) -> String {
        digest(data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn digest(data: &[u8]) -> [u8; 32] {
        let mut state: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];

        // Message padding: 0x80, zeros, then the 64-bit big-endian bit length.
        let mut message = data.to_vec();
        message.push(0x80);
        while message.len() % 64 != 56 {
            message.push(0);
        }
        message.extend_from_slice(&(data.len() as u64).wrapping_mul(8).to_be_bytes());

        for chunk in message.as_chunks::<64>().0 {
            let mut schedule = [0u32; 64];
            for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
                schedule[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for i in 16..64 {
                let s0 = schedule[i - 15].rotate_right(7)
                    ^ schedule[i - 15].rotate_right(18)
                    ^ (schedule[i - 15] >> 3);
                let s1 = schedule[i - 2].rotate_right(17)
                    ^ schedule[i - 2].rotate_right(19)
                    ^ (schedule[i - 2] >> 10);
                schedule[i] = schedule[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(schedule[i - 7])
                    .wrapping_add(s1);
            }

            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let choice = (e & f) ^ ((!e) & g);
                let temp1 = h
                    .wrapping_add(s1)
                    .wrapping_add(choice)
                    .wrapping_add(K[i])
                    .wrapping_add(schedule[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let majority = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(majority);
                h = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
                *slot = slot.wrapping_add(value);
            }
        }

        let mut out = [0u8; 32];
        for (i, word) in state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}
