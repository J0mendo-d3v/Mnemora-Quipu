//! Manifest registry — F3d, task T7 [S15,S10] (decisions D26 manifests/version
//! pinning, D25 freshness incl. `version_drift`, D27-PA3 post-commit jobs).
//!
//! Three responsibilities, all deterministic and dependency-free (no regex
//! crate, no TOML/JSON/YAML crate: the accepted subsets are scanned by hand):
//!
//! 1. **Manifest parsers** ([`parse_manifest`]) — file content → declared
//!    libraries with a version and a [`VersionPolicy`]. The v1 set is the D26
//!    manifest list: npm (`package.json`), cargo (`Cargo.toml`), go (`go.mod`),
//!    pip (`pyproject.toml`, `requirements.txt`), cmake (`CMakeLists.txt`),
//!    maven (`pom.xml`), gradle (`build.gradle`), composer
//!    (`composer.json`) and rubygems (`Gemfile`).
//! 2. **Adoption history** ([`record_adoption`], [`latest_adoption`]) over
//!    `mq_libraries` + `mq_library_adoptions`: append-only per version, latest
//!    row wins by `declared_at` (D25 spirit: history is never overwritten).
//! 3. **version_drift propagation + job queue** ([`sync_manifest`]) — a version
//!    bump flags the affected facts `at_review`/`needs_review`, queues a derived
//!    `fact_revalidation` review candidate (D11/D24-H3: review only) and
//!    ENQUEUES an `evidence_fetch` job. Network work happens after the commit,
//!    never inside the transaction (D27-PA3), and the engine never auto-retries
//!    a failed job.
//!
//! ## Accepted manifest subsets (deliberate, pinned by tests)
//!
//! Each parser reads the shapes the task registry names and skips the rest —
//! an unparseable line inside a dependency section is skipped and counted in
//! [`ManifestParse::skipped_lines`], never guessed:
//!
//! - **package.json**: the `dependencies` and `devDependencies` objects, flat
//!   `"name": "constraint"` pairs. Scripts/config/metadata are ignored, a
//!   non-string constraint is counted as skipped.
//! - **Cargo.toml**: `[dependencies]` and `[dev-dependencies]` in *table* form
//!   (`name = "1.0"` or `name = { version = "1.0", ... }`). `[package]`,
//!   `[workspace]`, target-specific and `[dependencies.name]` sections are out
//!   of scope for v1. Cargo's default caret (`"1.0"`) is a range; only an
//!   explicit `=1.2.3` operator is a pin (the operator is not stored).
//! - **go.mod**: `require` blocks and single-line requires. `replace`,
//!   `exclude`, `module`, `go` and `toolchain` lines are not dependencies.
//! - **pyproject.toml**: `[project] dependencies = [ ... ]` string arrays and
//!   the `[tool.poetry.dependencies]` table. Platform requirements are not
//!   libraries: poetry's `python` and composer's `php`/`ext-*`/`lib-*` are
//!   skipped without counting as errors.
//! - **requirements.txt**: one requirement per line, `\` continuations joined,
//!   `;` environment markers and `[extras]` dropped, `-r`/`-e`/`--hash`
//!   directive lines counted as skipped.
//! - **CMakeLists.txt**: single-line `find_package(NAME [version] ...)`; a
//!   version argument is the first numeric argument, its absence means "no
//!   pin".
//! - **pom.xml**: `<dependency>` blocks with `<groupId>`, `<artifactId>`,
//!   `<version>`; the library is the `group:artifact` coordinate and a
//!   `${property}` version is a range, not a pin.
//! - **build.gradle**: coordinate strings inside `dependencies { ... }`
//!   (`"group:artifact:version"`, quoted or `configuration("...")`).
//! - **Gemfile**: `gem 'name', 'constraint'` lines; option keywords
//!   (`require:`, `group:`) end the version list.
//!
//! ## version_drift fact bridge (v1 simplification)
//!
//! D26 re-validates "the facts that cite this library". The bridge table that
//! will own that citation is not wired yet (it lands with the context7 /
//! retrieval suffix), so v1 uses the deterministic fact attribute
//! `"library":"<name>"` in `mq_facts.attributes_json` as the citation, matched
//! with `instr()` (exact substring, no wildcards — a library name can never
//! match an unrelated attribute the way a `LIKE` would). The attribute shape is
//! pinned by the tests and documented here so the later bridge replaces one
//! query, not the propagation logic.
//!
//! RED STEP (done): the API shipped as `InvalidQuery` stubs plus empty parser
//! results first, so `tests/registry.rs` observed 0/13 passing before these
//! implementations landed.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};

use crate::knowledge::json_string;
use crate::scope::ScopeId;
use crate::store::freshness::{
    CandidateKind, CandidateProvenance, NewCandidate, propose_review_candidate,
};
use crate::store::scope_bindings::ensure_scope;

/// Package ecosystem of one manifest (`mq_libraries.ecosystem` vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ecosystem {
    Npm,
    Cargo,
    Go,
    Pip,
    Cmake,
    Maven,
    Gradle,
    Composer,
    Rubygems,
}

impl Ecosystem {
    /// Database literal of the ecosystem (migration 006 CHECK vocabulary).
    pub fn as_str(self) -> &'static str {
        match self {
            Ecosystem::Npm => "npm",
            Ecosystem::Cargo => "cargo",
            Ecosystem::Go => "go",
            Ecosystem::Pip => "pip",
            Ecosystem::Cmake => "cmake",
            Ecosystem::Maven => "maven",
            Ecosystem::Gradle => "gradle",
            Ecosystem::Composer => "composer",
            Ecosystem::Rubygems => "rubygems",
        }
    }
}

/// How the manifest declares the version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionPolicy {
    /// One exact version (`18.2.0`, `=0.25.10`, `==1.26.4`).
    Pinned,
    /// Any constraint that can float (`^3.22`, `~> 1.5`, `>=1.0`, a
    /// `${property}`, no constraint at all).
    Range,
}

impl VersionPolicy {
    /// Database literal of the policy (migration 006 CHECK vocabulary).
    pub fn as_str(self) -> &'static str {
        match self {
            VersionPolicy::Pinned => "pinned",
            VersionPolicy::Range => "range",
        }
    }
}

/// One declared dependency of a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Library identity inside its ecosystem (`react`, `com.fasterxml:jackson`).
    pub library: String,
    /// Declared version or constraint, without the pin operator; empty when the
    /// manifest declares no version at all.
    pub version: String,
    pub policy: VersionPolicy,
}

/// Parse result of one manifest file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestParse {
    pub ecosystem: Ecosystem,
    /// Declared dependencies in file order (an npm `devDependencies` block
    /// follows `dependencies`; a pyproject poetry table follows the project
    /// array).
    pub entries: Vec<ManifestEntry>,
    /// Lines of a dependency section that could not be parsed.
    pub skipped_lines: usize,
}

/// One adoption row to record.
#[derive(Debug, Clone)]
pub struct NewAdoption<'a> {
    /// Manifest path relative to the scope root (`package.json`,
    /// `crates/engine/Cargo.toml`).
    pub manifest_path: &'a str,
    pub library: &'a str,
    pub ecosystem: Ecosystem,
    pub version: &'a str,
    pub policy: VersionPolicy,
    /// D17-S1 attribution of the manifest, when already known.
    pub adopted_from_commit: Option<&'a str>,
}

/// One stored adoption row as the database renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adoption {
    pub id: i64,
    pub library_id: i64,
    pub library: String,
    pub manifest_path: String,
    pub version: String,
    pub version_policy: String,
    pub declared_at: String,
    pub adopted_from_commit: Option<String>,
}

/// Outcome of [`record_adoption`]: the stored row plus whether this call
/// inserted it (a same-version re-scan is idempotent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAdoption {
    pub adoption: Adoption,
    pub created: bool,
}

/// A version bump detected against the latest stored adoption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionChange {
    pub library: String,
    pub ecosystem: Ecosystem,
    pub from_version: String,
    pub to_version: String,
}

/// Outcome of [`sync_manifest`]: what was recorded and what the drift
/// propagation produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestScanOutcome {
    pub recorded: Vec<RecordedAdoption>,
    /// Bumps in manifest order (an unchanged library produces no change).
    pub changes: Vec<VersionChange>,
    /// Facts flipped to `needs_review` by those bumps.
    pub affected_fact_ids: Vec<i64>,
    /// `fact_revalidation` candidates queued for review.
    pub review_candidate_ids: Vec<i64>,
    /// `evidence_fetch` jobs ENQUEUED (never executed) for those bumps.
    pub job_ids: Vec<i64>,
}

/// Background job kinds (`mq_sync_jobs.job_kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    /// Re-fetch the external evidence of a library (post-commit, PA3).
    EvidenceFetch,
    /// Sweep stored claims for re-validation.
    RevalidationSweep,
}

impl JobKind {
    /// Database literal of the job kind (migration 006 CHECK vocabulary).
    pub fn as_str(self) -> &'static str {
        match self {
            JobKind::EvidenceFetch => "evidence_fetch",
            JobKind::RevalidationSweep => "revalidation_sweep",
        }
    }
}

/// One job to enqueue.
#[derive(Debug, Clone)]
pub struct NewJob<'a> {
    pub kind: JobKind,
    /// Opaque JSON payload for the executor.
    pub payload_json: &'a str,
}

/// One stored job row as the database renders it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncJob {
    pub id: i64,
    pub scope_id: String,
    pub job_kind: String,
    pub payload_json: String,
    pub status: String,
    pub attempts: i64,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub last_error: Option<String>,
}

/// Terminal outcome of one job attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobCompletion<'a> {
    Succeeded,
    Failed(&'a str),
}

// ---------------------------------------------------------------------------
// Manifest parsing
// ---------------------------------------------------------------------------

/// Parse `content` with the parser that owns `manifest_path`'s file name.
/// `None` means "not a manifest the registry knows" — never a guess by
/// extension.
pub fn parse_manifest(manifest_path: &str, content: &str) -> Option<ManifestParse> {
    let file_name = manifest_path.rsplit(['/', '\\']).next().unwrap_or(manifest_path);
    let parse = match file_name {
        "package.json" => parse_package_json(content),
        "Cargo.toml" => parse_cargo_toml(content),
        "go.mod" => parse_go_mod(content),
        "requirements.txt" => parse_requirements_txt(content),
        "pyproject.toml" => parse_pyproject_toml(content),
        "CMakeLists.txt" => parse_cmake_lists(content),
        "pom.xml" => parse_pom_xml(content),
        "build.gradle" => parse_build_gradle(content),
        "composer.json" => parse_composer_json(content),
        "Gemfile" => parse_gemfile(content),
        _ => return None,
    };
    Some(parse)
}

/// npm manifest: `dependencies` + `devDependencies`.
pub fn parse_package_json(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Npm);
    for key in ["dependencies", "devDependencies"] {
        let Some(body) = json_object_body(content, key) else {
            continue;
        };
        for (library, version) in json_pairs(body) {
            match version {
                Some(version) => {
                    let policy = declared_policy(&version);
                    parse.entries.push(ManifestEntry { library, version, policy });
                }
                None => parse.skipped_lines += 1,
            }
        }
    }
    parse
}

/// cargo manifest: `[dependencies]` + `[dev-dependencies]`.
pub fn parse_cargo_toml(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Cargo);
    let mut in_dependencies = false;
    for raw in content.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            in_dependencies = matches!(header.trim(), "dependencies" | "dev-dependencies");
            continue;
        }
        if !in_dependencies {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            parse.skipped_lines += 1;
            continue;
        };
        let library = key.trim();
        if library.is_empty() || !is_crate_name(library) {
            parse.skipped_lines += 1;
            continue;
        }
        let value = value.trim();
        let version = if value.starts_with('{') {
            inline_table_version(value)
        } else {
            unquote(value)
        };
        match version {
            Some(version) => {
                let (version, policy) = cargo_version(&version);
                parse.entries.push(ManifestEntry { library: library.to_owned(), version, policy });
            }
            None => parse.skipped_lines += 1,
        }
    }
    parse
}

/// go manifest: `require` blocks and single-line requires.
pub fn parse_go_mod(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Go);
    let mut in_require = false;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if in_require {
            if line.starts_with(')') {
                in_require = false;
            } else {
                add_go_require(&mut parse, line);
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("require") else {
            continue;
        };
        let rest = rest.trim();
        if rest.starts_with('(') {
            in_require = true;
        } else if !rest.is_empty() {
            add_go_require(&mut parse, rest);
        }
    }
    parse
}

/// pip manifest in requirements.txt form.
pub fn parse_requirements_txt(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Pip);
    for line in join_line_continuations(content) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Directives (`-r other.txt`, `-e .`, `--index-url ...`) are not
        // requirements; a pip features file is outside the v1 subset.
        if line.starts_with('-') {
            parse.skipped_lines += 1;
            continue;
        }
        let spec = line.split(';').next().unwrap_or("").trim();
        let spec = spec
            .split_whitespace()
            .find(|token| !token.starts_with("--"))
            .unwrap_or("");
        match pip_requirement(spec) {
            Some(entry) => parse.entries.push(entry),
            None => parse.skipped_lines += 1,
        }
    }
    parse
}

/// pip manifest in pyproject.toml form (`[project]` array + poetry table).
pub fn parse_pyproject_toml(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Pip);
    let mut section = String::new();
    let mut pending_array: Option<String> = None;
    for raw in content.lines() {
        let line = strip_toml_comment(raw);
        let line = line.trim();
        if let Some(buffer) = pending_array.as_mut() {
            buffer.push_str(line);
            if line.ends_with(']') {
                add_pip_array(&mut parse, buffer);
                pending_array = None;
            }
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            section = header.trim().to_owned();
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if section == "project" {
            let Some(rest) = line.strip_prefix("dependencies") else {
                continue;
            };
            let Some(array) = rest.trim_start().strip_prefix('=') else {
                continue;
            };
            let array = array.trim();
            if array.ends_with(']') {
                add_pip_array(&mut parse, array);
            } else {
                pending_array = Some(array.to_owned());
            }
            continue;
        }
        if section == "tool.poetry.dependencies" {
            let Some((key, value)) = line.split_once('=') else {
                parse.skipped_lines += 1;
                continue;
            };
            let library = key.trim().trim_matches(['"', '\'']);
            // Poetry's interpreter requirement describes the runtime, not a
            // dependency of the project.
            if library.eq_ignore_ascii_case("python") {
                continue;
            }
            let value = value.trim();
            let version = if value.starts_with('{') {
                inline_table_version(value)
            } else {
                unquote(value)
            };
            match version {
                Some(version) if !library.is_empty() => {
                    let policy = declared_policy(&version);
                    parse.entries.push(ManifestEntry { library: library.to_owned(), version, policy });
                }
                _ => parse.skipped_lines += 1,
            }
        }
    }
    parse
}

/// cmake manifest: `find_package(NAME [version] ...)`.
pub fn parse_cmake_lists(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Cmake);
    for raw in content.lines() {
        let line = raw.trim();
        let Some(start) = line.find("find_package(") else {
            continue;
        };
        let rest = &line[start + "find_package(".len()..];
        let rest = rest.split(')').next().unwrap_or(rest);
        let arguments: Vec<&str> = rest.split_whitespace().collect();
        let Some(library) = arguments.first() else {
            parse.skipped_lines += 1;
            continue;
        };
        // The version is the first numeric argument; keywords (REQUIRED,
        // COMPONENTS, QUIET, ...) are not versions.
        let version = arguments
            .iter()
            .skip(1)
            .find(|argument| argument.starts_with(|ch: char| ch.is_ascii_digit()));
        let (version, policy) = match version {
            Some(version) => ((*version).to_owned(), VersionPolicy::Pinned),
            None => (String::new(), VersionPolicy::Range),
        };
        parse.entries.push(ManifestEntry { library: (*library).to_owned(), version, policy });
    }
    parse
}

/// maven manifest: `<dependency>` blocks of a pom.xml.
pub fn parse_pom_xml(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Maven);
    for block in dependency_blocks(content) {
        let (Some(group), Some(artifact)) =
            (tag_value(block, "groupId"), tag_value(block, "artifactId"))
        else {
            parse.skipped_lines += 1;
            continue;
        };
        let version = tag_value(block, "version").unwrap_or_default();
        let policy = if version.is_empty() || version.contains("${") {
            VersionPolicy::Range
        } else {
            VersionPolicy::Pinned
        };
        parse.entries.push(ManifestEntry {
            library: format!("{group}:{artifact}"),
            version: version.to_owned(),
            policy,
        });
    }
    parse
}

/// gradle manifest: coordinate strings inside `dependencies { ... }`.
pub fn parse_build_gradle(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Gradle);
    let mut depth = 0i32;
    let mut in_dependencies = false;
    for raw in content.lines() {
        let line = strip_line_comment(raw, "//").trim();
        if line.is_empty() {
            continue;
        }
        if !in_dependencies {
            if line.starts_with("dependencies") && line.contains('{') {
                in_dependencies = true;
                depth = 1;
            }
            continue;
        }
        depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
        if depth <= 0 {
            in_dependencies = false;
            depth = 0;
            continue;
        }
        let Some(quote) = line.find(['"', '\'']) else {
            // Nested blocks (`constraints {`, `exclude ...`) are not
            // coordinates; they are not parse errors either.
            continue;
        };
        let Some(coordinate) = unquote(&line[quote..]) else {
            parse.skipped_lines += 1;
            continue;
        };
        let parts: Vec<&str> = coordinate.split(':').collect();
        let (library, version) = match parts.as_slice() {
            [group, artifact, version, ..] => {
                (format!("{group}:{artifact}"), (*version).to_owned())
            }
            [group, artifact] => (format!("{group}:{artifact}"), String::new()),
            _ => {
                parse.skipped_lines += 1;
                continue;
            }
        };
        let policy = if version.is_empty() { VersionPolicy::Range } else { VersionPolicy::Pinned };
        parse.entries.push(ManifestEntry { library, version, policy });
    }
    parse
}

/// composer manifest: `require` + `require-dev` tables.
pub fn parse_composer_json(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Composer);
    for key in ["require", "require-dev"] {
        let Some(body) = json_object_body(content, key) else {
            continue;
        };
        for (library, version) in json_pairs(body) {
            if is_composer_platform(&library) {
                continue;
            }
            match version {
                Some(version) => {
                    let policy = declared_policy(&version);
                    parse.entries.push(ManifestEntry { library, version, policy });
                }
                None => parse.skipped_lines += 1,
            }
        }
    }
    parse
}

/// rubygems manifest: `gem 'name', 'constraint'` lines.
pub fn parse_gemfile(content: &str) -> ManifestParse {
    let mut parse = empty(Ecosystem::Rubygems);
    for raw in content.lines() {
        let line = strip_line_comment(raw, "#").trim();
        let Some(rest) = line.strip_prefix("gem") else {
            continue;
        };
        if !rest.starts_with(|ch: char| ch.is_whitespace() || ch == '(') {
            // `gemspec`, `gemfile`-helpers and similar lines.
            continue;
        }
        let rest = rest.trim().trim_start_matches('(').trim_end_matches(')');
        match gemfile_declaration(rest) {
            Some((library, version)) => {
                let policy = if version.is_empty() {
                    VersionPolicy::Range
                } else {
                    declared_policy(&version)
                };
                parse.entries.push(ManifestEntry { library, version, policy });
            }
            None => parse.skipped_lines += 1,
        }
    }
    parse
}

fn empty(ecosystem: Ecosystem) -> ManifestParse {
    ManifestParse { ecosystem, entries: Vec::new(), skipped_lines: 0 }
}

fn add_go_require(parse: &mut ManifestParse, line: &str) {
    let spec = line.split("//").next().unwrap_or("").trim();
    let mut fields = spec.split_whitespace();
    match (fields.next(), fields.next()) {
        (Some(module), Some(version)) => parse.entries.push(ManifestEntry {
            library: module.to_owned(),
            version: version.to_owned(),
            // Go modules are always pinned to a concrete module version.
            policy: VersionPolicy::Pinned,
        }),
        _ => parse.skipped_lines += 1,
    }
}

fn add_pip_array(parse: &mut ManifestParse, array: &str) {
    for requirement in quoted_strings(array) {
        match pip_requirement(&requirement) {
            Some(entry) => parse.entries.push(entry),
            None => parse.skipped_lines += 1,
        }
    }
}

/// One PEP 508-ish requirement (`name[extras]<constraint> ; marker`).
fn pip_requirement(spec: &str) -> Option<ManifestEntry> {
    let spec = spec.split(';').next().unwrap_or("").trim();
    if spec.is_empty() {
        return None;
    }
    let name_end = spec
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')))
        .unwrap_or(spec.len());
    let library = &spec[..name_end];
    if library.is_empty() {
        return None;
    }
    let mut rest = spec[name_end..].trim();
    if let Some(after) = rest.strip_prefix('[') {
        // Extras select features of the distribution, not another library.
        rest = after.split_once(']').map(|(_, tail)| tail.trim()).unwrap_or("");
    }
    let constraint = rest.trim();
    let (version, policy) = match constraint.strip_prefix("==") {
        Some(exact) if is_exact_version(exact.trim()) => {
            (exact.trim().to_owned(), VersionPolicy::Pinned)
        }
        _ => (constraint.to_owned(), VersionPolicy::Range),
    };
    Some(ManifestEntry { library: library.to_owned(), version, policy })
}

// ---------------------------------------------------------------------------
// Parsing helpers
// ---------------------------------------------------------------------------

/// Strip a TOML `#` comment that is not inside a string.
fn strip_toml_comment(line: &str) -> &str {
    strip_line_comment(line, "#")
}

/// Strip a line comment marker that is not inside a quoted string.
fn strip_line_comment<'a>(line: &'a str, marker: &str) -> &'a str {
    let mut in_string: Option<char> = None;
    let mut index = 0;
    while index < line.len() {
        let rest = &line[index..];
        if let Some(quote) = in_string {
            if rest.starts_with('\\') && quote == '"' {
                index += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
                continue;
            }
            if rest.starts_with(quote) {
                in_string = None;
            }
            index += rest.chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if rest.starts_with('"') || rest.starts_with('\'') {
            in_string = rest.chars().next();
            index += 1;
            continue;
        }
        if rest.starts_with(marker) {
            return &line[..index];
        }
        index += rest.chars().next().map_or(1, char::len_utf8);
    }
    line
}

/// Join requirements-file continuation lines (`\` at end of line).
fn join_line_continuations(content: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut buffer = String::new();
    for raw in content.lines() {
        let trimmed = raw.trim_end();
        match trimmed.strip_suffix('\\') {
            Some(head) => {
                buffer.push_str(head);
                buffer.push(' ');
            }
            None => {
                buffer.push_str(trimmed);
                lines.push(std::mem::take(&mut buffer));
            }
        }
    }
    if !buffer.trim().is_empty() {
        lines.push(buffer);
    }
    lines
}

/// Unquote one single- or double-quoted token; `None` when it is not quoted.
fn unquote(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let quote = raw.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &raw[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_owned())
}

/// Every quoted string in `input`, escapes honored (TOML arrays, gem lists).
fn quoted_strings(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch != '"' && ch != '\'' {
            continue;
        }
        let quote = ch;
        let mut current = String::new();
        let mut escaped = false;
        for inner in chars.by_ref() {
            if escaped {
                current.push(inner);
                escaped = false;
                continue;
            }
            if inner == '\\' && quote == '"' {
                escaped = true;
                continue;
            }
            if inner == quote {
                break;
            }
            current.push(inner);
        }
        out.push(current);
    }
    out
}

/// A literal `MAJOR.MINOR.PATCH` version (prerelease/build suffix allowed).
fn is_exact_version(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// npm/composer/gem/poetry policy: a literal exact version is `pinned`, any
/// operator, wildcard or range syntax keeps the declared constraint as `range`.
fn declared_policy(version: &str) -> VersionPolicy {
    let version = version.trim();
    if version.is_empty() || version.contains(['^', '~', '>', '<', '=', '*', '|', ' ', ',']) {
        VersionPolicy::Range
    } else if is_exact_version(version) {
        VersionPolicy::Pinned
    } else {
        VersionPolicy::Range
    }
}

/// cargo policy: only an explicit `=` operator pins; the operator itself is not
/// part of the stored version, everything else (including cargo's default
/// caret `"1.0"`) is a range.
fn cargo_version(raw: &str) -> (String, VersionPolicy) {
    let raw = raw.trim();
    match raw.strip_prefix('=') {
        Some(pinned) => (pinned.trim().to_owned(), VersionPolicy::Pinned),
        None => (raw.to_owned(), VersionPolicy::Range),
    }
}

fn is_crate_name(name: &str) -> bool {
    name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// `version = "..."` inside one Cargo/poetry inline table (`{ ... }`).
fn inline_table_version(value: &str) -> Option<String> {
    let body = value.trim().strip_prefix('{')?;
    let body = body.strip_suffix('}').unwrap_or(body);
    for part in body.split(',') {
        let Some((key, raw)) = part.split_once('=') else {
            continue;
        };
        if key.trim() == "version" {
            return unquote(raw);
        }
    }
    None
}

/// composer platform requirements describe the runtime, not a library.
fn is_composer_platform(name: &str) -> bool {
    name == "php"
        || name == "hhvm"
        || name.starts_with("ext-")
        || name.starts_with("lib-")
        || name.starts_with("composer-")
}

/// `(name, first version constraint)` of one Gemfile `gem` declaration.
fn gemfile_declaration(rest: &str) -> Option<(String, String)> {
    let mut values = Vec::new();
    for argument in split_top_level(rest, ',') {
        let argument = argument.trim();
        if argument.is_empty() {
            continue;
        }
        // `require: false`, `group: :test` and friends end the version list.
        if !argument.starts_with(['"', '\'']) && argument.contains(':') {
            break;
        }
        match unquote(argument) {
            Some(value) => values.push(value),
            None => break,
        }
    }
    let library = values.first()?.clone();
    Some((library, values.get(1).cloned().unwrap_or_default()))
}

/// Split `input` at `separator` occurrences that are not inside a string.
fn split_top_level(input: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_string: Option<char> = None;
    for (index, ch) in input.char_indices() {
        match in_string {
            Some(quote) if ch == quote => in_string = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => in_string = Some(ch),
            None if ch == separator => {
                parts.push(&input[start..index]);
                start = index + ch.len_utf8();
            }
            None => {}
        }
    }
    parts.push(&input[start..]);
    parts
}

/// Body of the object value of key `key` in a JSON document.
fn json_object_body<'a>(content: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut from = 0;
    while let Some(offset) = content[from..].find(&needle) {
        let position = from + offset;
        from = position + needle.len();
        let rest = content[from..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let Some(body) = rest.trim_start().strip_prefix('{') else {
            continue;
        };
        return json_object_end(body);
    }
    None
}

/// Slice of `body` (already past the opening `{`) up to its matching `}`.
fn json_object_end(body: &str) -> Option<&str> {
    let mut in_string = false;
    let mut escaped = false;
    let mut depth = 0usize;
    for (index, ch) in body.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' if depth == 0 => return Some(&body[..index]),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Flat `"key": value` pairs of one JSON object body; a non-string value is
/// reported as `None` so the caller can count it.
fn json_pairs(body: &str) -> Vec<(String, Option<String>)> {
    let mut pairs = Vec::new();
    let mut rest = body;
    loop {
        let trimmed = rest.trim_start_matches(|ch: char| ch.is_whitespace() || ch == ',');
        if trimmed.is_empty() {
            break;
        }
        let Some(after_quote) = trimmed.strip_prefix('"') else {
            break;
        };
        let Some((key, tail)) = split_json_string(after_quote) else {
            break;
        };
        let Some(tail) = tail.trim_start().strip_prefix(':') else {
            break;
        };
        let value = tail.trim_start();
        if let Some(after_quote) = value.strip_prefix('"') {
            let Some((text, tail)) = split_json_string(after_quote) else {
                break;
            };
            pairs.push((key.to_owned(), Some(text.to_owned())));
            rest = tail;
        } else {
            let (_, tail) = split_json_value(value);
            pairs.push((key.to_owned(), None));
            rest = tail;
        }
    }
    pairs
}

/// Split a JSON string body (past its opening quote) at the unescaped closing
/// quote; returns the content and the remainder.
fn split_json_string(input: &str) -> Option<(&str, &str)> {
    let mut escaped = false;
    for (index, ch) in input.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => return Some((&input[..index], &input[index + 1..])),
            _ => {}
        }
    }
    None
}

/// Consume a non-string JSON value (nesting and strings honored).
fn split_json_value(input: &str) -> (&str, &str) {
    let mut in_string = false;
    let mut escaped = false;
    let mut depth = 0usize;
    for (index, ch) in input.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' if depth == 0 => return (&input[..index], &input[index..]),
            '}' | ']' => depth -= 1,
            ',' if depth == 0 => return (&input[..index], &input[index..]),
            _ => {}
        }
    }
    (input, "")
}

/// Every `<dependency>...</dependency>` body of a pom.xml.
fn dependency_blocks(content: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find("<dependency>") {
        let after = &rest[start + "<dependency>".len()..];
        let Some(end) = after.find("</dependency>") else {
            break;
        };
        blocks.push(&after[..end]);
        rest = &after[end + "</dependency>".len()..];
    }
    blocks
}

/// Text of the first `<tag>...</tag>` of a block.
fn tag_value<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim())
}

// ---------------------------------------------------------------------------
// Adoption history (mq_libraries / mq_library_adoptions)
// ---------------------------------------------------------------------------

/// Row id of the library identity `(scope, ecosystem, name)`, creating it on
/// first use (idempotent through the 006 UNIQUE constraint).
pub fn ensure_library(
    conn: &Connection,
    scope: &ScopeId,
    name: &str,
    ecosystem: Ecosystem,
) -> rusqlite::Result<i64> {
    // Shared scope writer: keeps the canonical-scope FK parent invariant (T2).
    ensure_scope(conn, scope)?;
    let canonical = scope.to_string();
    conn.execute(
        "INSERT OR IGNORE INTO mq_libraries (scope_id, name, ecosystem)
         VALUES (?1, ?2, ?3)",
        params![canonical, name, ecosystem.as_str()],
    )?;
    conn.query_row(
        "SELECT id FROM mq_libraries WHERE scope_id = ?1 AND ecosystem = ?2 AND name = ?3",
        params![canonical, ecosystem.as_str(), name],
        |row| row.get(0),
    )
}

/// Append one adoption. The identity is `(scope, manifest, library, version)`,
/// so a newest-version scan inserts a new row (history preserved, never an
/// UPDATE) while re-scanning the same version returns the stored row with
/// `created = false`.
pub fn record_adoption(
    conn: &Connection,
    scope: &ScopeId,
    adoption: &NewAdoption<'_>,
) -> rusqlite::Result<RecordedAdoption> {
    let library_id = ensure_library(conn, scope, adoption.library, adoption.ecosystem)?;
    let canonical = scope.to_string();
    let inserted = conn.execute(
        "INSERT OR IGNORE INTO mq_library_adoptions
             (scope_id, library_id, manifest_path, version, version_policy,
              adopted_from_commit)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            canonical,
            library_id,
            adoption.manifest_path,
            adoption.version,
            adoption.policy.as_str(),
            adoption.adopted_from_commit,
        ],
    )?;
    let stored = read_adoption(
        conn,
        "WHERE a.scope_id = ?1 AND a.manifest_path = ?2 AND a.library_id = ?3 AND a.version = ?4
         ORDER BY a.declared_at DESC, a.id DESC LIMIT 1",
        params![canonical, adoption.manifest_path, library_id, adoption.version],
    )?
    .expect("the adoption row was just inserted or already existed");
    Ok(RecordedAdoption { adoption: stored, created: inserted == 1 })
}

/// Latest (effective) adoption of one library in one manifest.
pub fn latest_adoption(
    conn: &Connection,
    scope: &ScopeId,
    manifest_path: &str,
    library: &str,
) -> rusqlite::Result<Option<Adoption>> {
    let canonical = scope.to_string();
    conn.query_row(
        &format!(
            "SELECT {ADOPTION_COLUMNS}
             FROM mq_library_adoptions a
             JOIN mq_libraries l ON l.id = a.library_id
             WHERE a.scope_id = ?1 AND a.manifest_path = ?2 AND l.name = ?3
             ORDER BY a.declared_at DESC, a.id DESC
             LIMIT 1"
        ),
        params![canonical, manifest_path, library],
        read_adoption_row,
    )
    .optional()
}

/// Latest adoption of every library declared in one manifest, ordered by
/// library name (the "current manifest state" view).
pub fn latest_adoptions(
    conn: &Connection,
    scope: &ScopeId,
    manifest_path: &str,
) -> rusqlite::Result<Vec<Adoption>> {
    let canonical = scope.to_string();
    let mut statement = conn.prepare(&format!(
        "SELECT {ADOPTION_COLUMNS}
         FROM mq_library_adoptions a
         JOIN mq_libraries l ON l.id = a.library_id
         WHERE a.scope_id = ?1 AND a.manifest_path = ?2
           AND a.id = (
               SELECT b.id FROM mq_library_adoptions b
               WHERE b.scope_id = a.scope_id
                 AND b.manifest_path = a.manifest_path
                 AND b.library_id = a.library_id
               ORDER BY b.declared_at DESC, b.id DESC
               LIMIT 1
           )
         ORDER BY l.name"
    ))?;
    let rows = statement
        .query_map(params![canonical, manifest_path], read_adoption_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Fill `adopted_from_commit` of every not-yet-attributed adoption row of one
/// manifest (D17-S1 enrichment) and return how many rows were filled.
pub fn backfill_adopted_from_commit(
    conn: &Connection,
    scope: &ScopeId,
    manifest_path: &str,
    commit: &str,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE mq_library_adoptions
         SET adopted_from_commit = ?3
         WHERE scope_id = ?1 AND manifest_path = ?2 AND adopted_from_commit IS NULL",
        params![scope.to_string(), manifest_path, commit],
    )
}

const ADOPTION_COLUMNS: &str = "a.id, a.library_id, l.name, a.manifest_path, a.version,
     a.version_policy, a.declared_at, a.adopted_from_commit";

fn read_adoption(
    conn: &Connection,
    suffix: &str,
    arguments: impl rusqlite::Params,
) -> rusqlite::Result<Option<Adoption>> {
    conn.query_row(
        &format!(
            "SELECT {ADOPTION_COLUMNS}
             FROM mq_library_adoptions a
             JOIN mq_libraries l ON l.id = a.library_id
             {suffix}"
        ),
        arguments,
        read_adoption_row,
    )
    .optional()
}

fn read_adoption_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Adoption> {
    Ok(Adoption {
        id: row.get(0)?,
        library_id: row.get(1)?,
        library: row.get(2)?,
        manifest_path: row.get(3)?,
        version: row.get(4)?,
        version_policy: row.get(5)?,
        declared_at: row.get(6)?,
        adopted_from_commit: row.get(7)?,
    })
}

// ---------------------------------------------------------------------------
// version_drift propagation inside a sync (D25/D26 + D27-PA3)
// ---------------------------------------------------------------------------

/// Record every parsed dependency of one manifest and propagate the drift of
/// each version bump, all inside the caller's transaction:
///
/// 1. append the adoption (or reuse the stored row for an unchanged version);
/// 2. for a bump, flag every fact citing the library
///    (`attributes_json` carries `"library":"<name>"`, see the module docs)
///    as `lifecycle_state = 'at_review'` / `derived_freshness = 'needs_review'`
///    — flagged, never deleted (S9/D25);
/// 3. queue a derived `fact_revalidation` candidate carrying the reason
///    `version_drift <library> <old>→<new>` (D11: a human decides);
/// 4. ENQUEUE an `evidence_fetch` job with `{library, from_version,
///    to_version}` for post-commit execution (D27-PA3).
///
/// No auto-retry, no network, no execution: the job queue is drained by the
/// caller after the commit.
pub fn sync_manifest(
    conn: &Connection,
    scope: &ScopeId,
    manifest_path: &str,
    parse: &ManifestParse,
) -> rusqlite::Result<ManifestScanOutcome> {
    let mut outcome = ManifestScanOutcome {
        recorded: Vec::new(),
        changes: Vec::new(),
        affected_fact_ids: Vec::new(),
        review_candidate_ids: Vec::new(),
        job_ids: Vec::new(),
    };
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for entry in &parse.entries {
        // A manifest that declares the same library twice (e.g. multi-line
        // gradle coordinates) is recorded once: the first declaration wins.
        if !seen.insert(entry.library.as_str()) {
            continue;
        }
        let previous = latest_adoption(conn, scope, manifest_path, &entry.library)?;
        let recorded = record_adoption(
            conn,
            scope,
            &NewAdoption {
                manifest_path,
                library: &entry.library,
                ecosystem: parse.ecosystem,
                version: &entry.version,
                policy: entry.policy,
                adopted_from_commit: None,
            },
        )?;
        let change = previous.as_ref().filter(|previous| previous.version != entry.version);
        outcome.recorded.push(recorded);
        let Some(previous) = change else {
            continue;
        };

        let affected_fact_ids = flag_drifted_facts(conn, scope, &entry.library)?;
        let reason = format!(
            "version_drift {} {}→{}",
            entry.library, previous.version, entry.version
        );
        let candidate_payload = format!(
            "{{\"library\":{},\"from_version\":{},\"to_version\":{},\"manifest_path\":{},\
             \"affected_fact_ids\":[{}]}}",
            json_string(&entry.library),
            json_string(&previous.version),
            json_string(&entry.version),
            json_string(manifest_path),
            affected_fact_ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
        );
        let candidate = propose_review_candidate(
            conn,
            scope,
            &NewCandidate {
                kind: CandidateKind::FactRevalidation,
                provenance: CandidateProvenance::Derived,
                payload_json: &candidate_payload,
                proposed_a: Some(&entry.library),
                proposed_b: None,
                reason: Some(&reason),
            },
        )?;
        let job_payload = format!(
            "{{\"library\":{},\"from_version\":{},\"to_version\":{}}}",
            json_string(&entry.library),
            json_string(&previous.version),
            json_string(&entry.version),
        );
        let job_id = enqueue_job(
            conn,
            scope,
            &NewJob { kind: JobKind::EvidenceFetch, payload_json: &job_payload },
        )?;

        outcome.changes.push(VersionChange {
            library: entry.library.clone(),
            ecosystem: parse.ecosystem,
            from_version: previous.version.clone(),
            to_version: entry.version.clone(),
        });
        outcome.affected_fact_ids.extend(affected_fact_ids);
        outcome.review_candidate_ids.push(candidate.id);
        outcome.job_ids.push(job_id);
    }
    Ok(outcome)
}

/// Mark every live fact citing `library` as awaiting review; returns the ids.
fn flag_drifted_facts(
    conn: &Connection,
    scope: &ScopeId,
    library: &str,
) -> rusqlite::Result<Vec<i64>> {
    // mq_facts.scope_id is the INTEGER scope row of migration 001 (the newer
    // tables carry the canonical TEXT id), so the scope is resolved through the
    // shared writer before filtering.
    let scope_row = ensure_scope(conn, scope)?;
    // Exact substring (no LIKE wildcards): the attribute is written compact by
    // the capture layer, so a library name can never match unrelated text.
    let marker = format!("\"library\":\"{library}\"");
    let ids: Vec<i64> = conn
        .prepare(
            "SELECT id FROM mq_facts
             WHERE scope_id = ?1
               AND instr(attributes_json, ?2) > 0
               AND invalidated_at IS NULL
               AND lifecycle_state <> 'superseded'
             ORDER BY id",
        )?
        .query_map(params![scope_row, marker], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for fact_id in &ids {
        conn.execute(
            "UPDATE mq_facts
             SET lifecycle_state = 'at_review',
                 derived_freshness = 'needs_review',
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id = ?1",
            params![fact_id],
        )?;
    }
    Ok(ids)
}

// ---------------------------------------------------------------------------
// Post-commit job queue (mq_sync_jobs)
// ---------------------------------------------------------------------------

/// Append one `queued` job (0 attempts, no timestamps) for post-commit
/// execution.
pub fn enqueue_job(
    conn: &Connection,
    scope: &ScopeId,
    job: &NewJob<'_>,
) -> rusqlite::Result<i64> {
    ensure_scope(conn, scope)?;
    conn.execute(
        "INSERT INTO mq_sync_jobs (scope_id, job_kind, payload_json)
         VALUES (?1, ?2, ?3)",
        params![scope.to_string(), job.kind.as_str(), job.payload_json],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Take the oldest `queued` job of a scope: flip it to `running`, count the
/// attempt (`attempts + 1`) and stamp `started_at`. `None` when the queue is
/// empty.
pub fn dequeue_next_job(conn: &Connection, scope: &ScopeId) -> rusqlite::Result<Option<SyncJob>> {
    let canonical = scope.to_string();
    let next: Option<i64> = conn
        .query_row(
            "SELECT id FROM mq_sync_jobs
             WHERE scope_id = ?1 AND status = 'queued'
             ORDER BY id LIMIT 1",
            params![canonical],
            |row| row.get(0),
        )
        .optional()?;
    let Some(job_id) = next else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE mq_sync_jobs
         SET status = 'running',
             attempts = attempts + 1,
             started_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
             completed_at = NULL,
             last_error = NULL
         WHERE id = ?1",
        params![job_id],
    )?;
    read_job(conn, job_id).map(Some)
}

/// Close one attempt: `done` on success, `failed` with the error text
/// otherwise, in both cases with `completed_at`.
pub fn complete_job(
    conn: &Connection,
    job_id: i64,
    completion: JobCompletion<'_>,
) -> rusqlite::Result<SyncJob> {
    let (status, last_error) = match completion {
        JobCompletion::Succeeded => ("done", None),
        JobCompletion::Failed(error) => ("failed", Some(error)),
    };
    let changed = conn.execute(
        "UPDATE mq_sync_jobs
         SET status = ?2,
             last_error = ?3,
             completed_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id = ?1",
        params![job_id, status, last_error],
    )?;
    if changed == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    read_job(conn, job_id)
}

/// Explicit caller retry: only a `failed` job returns to `queued` (payload and
/// attempt history kept, attempt timestamps cleared). The engine never retries
/// on its own (D27-PA3).
pub fn requeue_failed_job(conn: &Connection, job_id: i64) -> rusqlite::Result<SyncJob> {
    let changed = conn.execute(
        "UPDATE mq_sync_jobs
         SET status = 'queued',
             started_at = NULL,
             completed_at = NULL,
             last_error = NULL
         WHERE id = ?1 AND status = 'failed'",
        params![job_id],
    )?;
    if changed == 0 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    read_job(conn, job_id)
}

fn read_job(conn: &Connection, job_id: i64) -> rusqlite::Result<SyncJob> {
    conn.query_row(
        "SELECT id, scope_id, job_kind, payload_json, status, attempts,
                started_at, completed_at, last_error
         FROM mq_sync_jobs WHERE id = ?1",
        params![job_id],
        |row| {
            Ok(SyncJob {
                id: row.get(0)?,
                scope_id: row.get(1)?,
                job_kind: row.get(2)?,
                payload_json: row.get(3)?,
                status: row.get(4)?,
                attempts: row.get(5)?,
                started_at: row.get(6)?,
                completed_at: row.get(7)?,
                last_error: row.get(8)?,
            })
        },
    )
}
