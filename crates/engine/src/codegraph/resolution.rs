//! Deterministic reference/module resolution — round v1.8.0, T1 [S3,S4,S7]
//! (`odd/tasks/v18-resolution-kag.md`; Mejora 1 of
//! `docs/review/MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md` and Mejora 18
//! of `docs/review/MNEMORA_QUIPU_ADENDA_MEJORAS_CORROBORADAS.md`).
//!
//! ## What this pass is, and what it is not
//!
//! The anchor pack stores one `pending` `mq_unresolved_refs` row per import and
//! deliberately resolves nothing (D13). This module is the pass that flips those
//! rows to a verdict, using **the project's own declared rules** rather than a
//! string concatenation: TypeScript's relative/alias/exports resolution, Rust's
//! workspace members and module paths, Go's module path. The four outcomes are
//! the honest partition of "where does this import point":
//!
//! | state | meaning | evidence written |
//! |---|---|---|
//! | `resolved` | one destination, proven by the project's rules | `target_path` (+ `target_symbol_id` when a binding is proven) |
//! | `external` | the dependency lives outside this repository | `resolution_reason` (`declared_dependency`, `outside_the_module`) |
//! | `ambiguous` | several plausible destinations | one `mq_ref_candidates` row per destination |
//! | `failed` | no destination | `resolution_reason` (`module_not_found`, `no_module_provider:<lang>`, ...) |
//!
//! **Nothing is chosen by name** (D8/D13, Mejora 18 acceptance 2): a coincidence
//! between an imported binding and a declaration somewhere is never a relation.
//! A name that matches several declarations inside ONE proven file is not an
//! ambiguity — overloads share a name by design and `mq_code_symbols` identity is
//! `(qualified_name, body_hash)` — so the lowest symbol id is taken, exactly the
//! rule `POST /link` already applies. Ambiguity is about the *destination*.
//!
//! A `resolved` verdict always names the file it proved. The symbol id is filled
//! only when the ref names a binding AND that binding is declared in the resolved
//! file; a side-effect import, a Go package and a re-export prove the module and
//! claim nothing more.
//!
//! ## Providers, per ecosystem (S4)
//!
//! | pack | rules |
//! |---|---|
//! | TypeScript / TSX / JS | relative paths; `tsconfig.json`/`jsconfig.json` `paths` (best match wins, every target probed) and `baseUrl`; `package.json` `exports`/`imports` (all declared conditions are candidates) and the dependency lists |
//! | Rust | `crate`/`self`/`super` module paths, crate-root items, workspace members from the root `Cargo.toml`, `[dependencies]` of every member, `std`/`core`/`alloc` |
//! | Go | the `go.mod` module path (longest matching module wins, so two manifests claiming one path are the only ambiguity) |
//! | every other pack | RELATIVE specifiers only; anything else is `failed` with `no_module_provider:<lang>` |
//!
//! That last row is the honest choice, not a gap papered over: Mejora 18 says a
//! provider lands "sólo cuando exista evidencia suficiente", so a pack without
//! one reports the absence instead of filing a Python/Java/C# module as
//! `external`, which would be a claim nothing in the tree proves.
//!
//! ## When a ref is due, and how it goes stale (Mejora 18 acceptance 4)
//!
//! A ref is resolved when it is `pending`, when its stored `resolver_version` is
//! not [`RESOLVER_VERSION`], when its `config_fingerprint` no longer matches
//! the manifests on disk, or when a `resolved` verdict's destination stopped
//! being true (the target file is no longer indexed, or the symbol row it named
//! is gone) — Mejora 1's retry rule: "cuando cambie el archivo de origen, el
//! destino candidato, la configuración de aliases o el inventario relevante".
//! The fingerprint is sha256 over the manifests that govern **that ref's
//! ecosystem** (`tsconfig.json`/`jsconfig.json`/
//! `package.json` for TS; the root and member `Cargo.toml`s for Rust; every
//! `go.mod` for Go; nothing for the relative-only packs), so editing a tsconfig
//! re-resolves the TypeScript refs and leaves the Go ones alone. The comparison
//! is what makes a second sync without changes a no-op (the warm-sync skip stays
//! intact) while a manifest edit invalidates exactly the refs it governs.
//!
//! ## The resolver identity (and why it is not the parse identity)
//!
//! Migration 018 gave a parse three identity dimensions; resolution is a second
//! question ("what decided where the import points") asked of the same bytes, so
//! it carries its own version in its own column. Bumping [`RESOLVER_VERSION`]
//! re-resolves every stored ref **without re-parsing a single file**: no content
//! hash, parser id, grammar revision or extractor version is touched, so the
//! file phase still skips unchanged files (pinned by
//! `tests/resolution.rs::a_resolver_version_bump_re_resolves_without_reparsing`).
//! A pre-019 row holds [`LEGACY_RESOLVER`], which matches no running resolver,
//! so the first pass after the upgrade converges instead of trusting a verdict
//! nobody wrote.
//!
//! ## Read-only planning, short write
//!
//! [`plan_resolution`] reads the queue, the file inventory and the manifests
//! (file I/O — never inside a write transaction) and produces verdicts as plain
//! data; [`apply_resolution`] writes them in the caller's `BEGIN IMMEDIATE`
//! transaction. That is the same split [`super::plan_sync`] /
//! [`super::apply_sync`] use, and it keeps the one-writer discipline (D18).
//!
//! ## D24-H3: resolution writes ref state, never a bridge
//!
//! The pass touches `mq_unresolved_refs` and `mq_ref_candidates` only. No
//! `mq_edges` row is written, no node is created, no fact changes —
//! `quipu_link` remains the sole author of bridge edges, pinned by
//! `tests/resolution.rs::resolution_writes_no_bridge_edge_and_touches_no_fact`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use rusqlite::{Connection, params};
use ureq::serde_json::Value as Json;

use crate::codegraph::{CodeGraphError, DEFAULT_EXCLUDE_DIRS};
use crate::scope::ScopeId;
use crate::scope::sha256;

/// Revision of THIS crate's resolution rules (migration 019): the identity of
/// the pass that decided where a stored ref points. Bump it — by hand, in the
/// same commit — whenever a provider's OUTPUT changes: a new rule, a different
/// rule name, a different candidate order. The bump re-resolves every stored ref
/// and re-parses nothing (see the module docs).
pub const RESOLVER_VERSION: &str = "1";

/// The resolver identity of a ref no resolution pass of this build wrote
/// (migration 019's default): it matches nothing, so the first pass after an
/// upgrade resolves the row once instead of trusting a foreign verdict.
pub const LEGACY_RESOLVER: &str = "legacy/unknown";

/// The four outcomes a resolution pass can reach (migration 019 CHECK list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefStatus {
    /// One destination, proven by the project's own rules.
    Resolved,
    /// The dependency is outside this repository — never a failure.
    External,
    /// Several plausible destinations; the candidates are listed.
    Ambiguous,
    /// No destination, with the reason recorded.
    Failed,
}

impl RefStatus {
    /// Database literal of the status (migration 019 CHECK vocabulary).
    pub fn as_str(self) -> &'static str {
        match self {
            RefStatus::Resolved => "resolved",
            RefStatus::External => "external",
            RefStatus::Ambiguous => "ambiguous",
            RefStatus::Failed => "failed",
        }
    }
}

/// One plausible destination of an `ambiguous` ref (`mq_ref_candidates`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefCandidate {
    /// Repo-relative destination file (a package directory's first file for Go).
    pub path: String,
    /// The binding, when exactly this file proves one.
    pub symbol_id: Option<i64>,
    /// The rule that produced this candidate.
    pub rule: String,
}

/// One deterministic verdict for one queued ref, as the writer receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRef {
    /// `mq_unresolved_refs.id` the verdict is about.
    pub ref_id: i64,
    pub status: RefStatus,
    /// The rule that decided it (`ts.relative`, `tsconfig.paths`, ...).
    pub rule: Option<String>,
    /// Why it is `external`/`ambiguous`/`failed`.
    pub reason: Option<String>,
    /// The resolved declaration, when one is proven.
    pub target_symbol_id: Option<i64>,
    /// The resolved destination file, on every `resolved` verdict.
    pub target_path: Option<String>,
    /// The listed candidates of an `ambiguous` verdict, in path order.
    pub candidates: Vec<RefCandidate>,
    /// sha256 over the manifests that govern this ref at plan time.
    pub config_fingerprint: String,
}

/// The refs one pass will write, plus how many it examined and left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolutionPlan {
    /// Verdicts to write, in ref-id order.
    pub refs: Vec<ResolvedRef>,
    /// Refs that are neither pending, stale by version, nor stale by config.
    pub unchanged: usize,
}

/// What one applied pass wrote, by outcome (reported by `/sync`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResolutionSummary {
    pub attempted: usize,
    pub unchanged: usize,
    pub resolved: usize,
    pub external: usize,
    pub ambiguous: usize,
    pub failed: usize,
    pub candidates: usize,
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/// Resolve every due ref of `scope` against the repository at `root`.
///
/// Read-only: the queue, the file inventory and the manifests are read and the
/// verdicts are returned as data. `paths` bounds the refs considered to the same
/// repo-relative prefixes a subset `/sync` applies to its file phase, so a
/// subset run never resolves the whole repository.
pub fn plan_resolution(
    conn: &Connection,
    scope: &ScopeId,
    root: &Path,
    paths: Option<&[String]>,
) -> Result<ResolutionPlan, CodeGraphError> {
    let canonical = scope.to_string();
    let inventory = Inventory::load(conn, &canonical)?;
    let ts = TsConfig::load(root);
    let rust = RustConfig::load(root);
    let go = GoConfig::load(root);
    let queue = load_queue(conn, &canonical)?;

    let mut plan = ResolutionPlan::default();
    for row in queue {
        if let Some(prefixes) = paths.filter(|prefixes| !prefixes.is_empty())
            && !path_in_scope(&row.from_path, prefixes)
        {
            continue;
        }
        let lang = crate::codegraph::Lang::from_path(Path::new(&row.from_path));
        let fingerprint = match lang {
            Some(crate::codegraph::Lang::Ts)
            | Some(crate::codegraph::Lang::Tsx)
            | Some(crate::codegraph::Lang::Js) => ts.fingerprint.clone(),
            Some(crate::codegraph::Lang::Rust) => rust.fingerprint.clone(),
            Some(crate::codegraph::Lang::Go) => go.fingerprint.clone(),
            // A pack with no module provider: no manifest governs its relative
            // resolution, so the fingerprint is empty and never goes stale.
            _ => String::new(),
        };
        let due = row.status == "pending"
            || row.resolver_version != RESOLVER_VERSION
            || row.config_fingerprint.as_deref() != Some(fingerprint.as_str())
            || (row.status == "resolved" && (row.target_gone || row.symbol_gone));
        if !due {
            plan.unchanged += 1;
            continue;
        }
        let outcome = resolve_ref(
            conn,
            &canonical,
            &inventory,
            &ts,
            lang,
            &rust,
            &go,
            &row,
        )?;
        plan.refs.push(verdict(conn, &canonical, &inventory, &row, outcome, fingerprint)?);
    }
    Ok(plan)
}

/// One queued ref, joined with its source file and with the two liveness probes
/// the retry rule needs (Mejora 1: retry when the destination candidate moved).
struct QueueRow {
    id: i64,
    ref_name: String,
    ref_qualifier: Option<String>,
    from_path: String,
    status: String,
    resolver_version: String,
    config_fingerprint: Option<String>,
    /// A `resolved` verdict whose destination is no longer an indexed file.
    target_gone: bool,
    /// A `resolved` verdict whose named symbol row the graph no longer holds.
    symbol_gone: bool,
}

fn load_queue(conn: &Connection, canonical: &str) -> Result<Vec<QueueRow>, CodeGraphError> {
    let mut statement = conn.prepare(
        "SELECT r.id, r.ref_name, r.ref_qualifier, f.path, r.status, r.resolver_version,
                r.config_fingerprint,
                (r.target_path IS NOT NULL AND NOT EXISTS (
                     SELECT 1 FROM mq_files dest
                      WHERE dest.scope_id = r.scope_id AND dest.path = r.target_path)) AS target_gone,
                (r.target_symbol_id IS NOT NULL AND NOT EXISTS (
                     SELECT 1 FROM mq_code_symbols sy WHERE sy.id = r.target_symbol_id)) AS symbol_gone
           FROM mq_unresolved_refs r
           JOIN mq_files f ON f.id = r.from_file_id
          WHERE r.scope_id = ?1
          ORDER BY r.id",
    )?;
    let rows = statement.query_map(params![canonical], |row| {
        Ok(QueueRow {
            id: row.get(0)?,
            ref_name: row.get(1)?,
            ref_qualifier: row.get(2)?,
            from_path: row.get(3)?,
            status: row.get(4)?,
            resolver_version: row.get(5)?,
            config_fingerprint: row.get(6)?,
            target_gone: row.get(7)?,
            symbol_gone: row.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The scope's indexed files, by repo-relative path (the only destinations a
/// resolution can point at: a path the scan never indexed is not part of the
/// code graph, whatever the filesystem holds).
struct Inventory {
    files: BTreeMap<String, i64>,
}

impl Inventory {
    fn load(conn: &Connection, canonical: &str) -> Result<Inventory, CodeGraphError> {
        let mut statement =
            conn.prepare("SELECT id, path FROM mq_files WHERE scope_id = ?1 ORDER BY path")?;
        let rows = statement.query_map(params![canonical], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut files = BTreeMap::new();
        for row in rows {
            let (id, path) = row?;
            files.insert(path, id);
        }
        Ok(Inventory { files })
    }

    fn id(&self, path: &str) -> Option<i64> {
        self.files.get(path).copied()
    }

    fn paths_with_extension(&self, dir: &str, extension: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        self.files
            .keys()
            .filter(|path| {
                path.starts_with(&prefix)
                    && path.ends_with(extension)
                    && !path[prefix.len()..].contains('/')
            })
            .cloned()
            .collect()
    }
}

/// One proven destination: the file, the rule that produced it, and the binding
/// the ref named (when it named one).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Destination {
    path: String,
    rule: &'static str,
    symbol: Option<String>,
}

/// The resolution of one ref before the database is consulted for symbols.
enum Outcome {
    /// Exactly one proven destination.
    One(Destination),
    /// Several proven destinations (deduped by path before this is built).
    Many(Vec<Destination>),
    /// Outside the repository, with the evidence that says so.
    External {
        rule: &'static str,
        reason: &'static str,
    },
    /// No destination, with the reason.
    Failed {
        rule: Option<&'static str>,
        reason: String,
    },
}

#[allow(clippy::too_many_arguments)]
fn resolve_ref(
    _conn: &Connection,
    _canonical: &str,
    inventory: &Inventory,
    ts: &TsConfig,
    lang: Option<crate::codegraph::Lang>,
    rust: &RustConfig,
    go: &GoConfig,
    row: &QueueRow,
) -> Result<Outcome, CodeGraphError> {
    Ok(match lang {
        Some(crate::codegraph::Lang::Ts)
        | Some(crate::codegraph::Lang::Tsx)
        | Some(crate::codegraph::Lang::Js) => {
            ts.resolve(inventory, &row.from_path, &row.ref_name)
        }
        Some(crate::codegraph::Lang::Rust) => {
            rust.resolve(inventory, &row.from_path, &row.ref_name)
        }
        Some(crate::codegraph::Lang::Go) => go.resolve(inventory, &row.from_path, &row.ref_name),
        _ => relative_only(inventory, &row.from_path, &row.ref_name, &row.from_path),
    })
}

/// Resolve one binding inside one proven file, when the ref named one.
///
/// Module-level destinations (no proof, or no qualifier) stay as they are: the
/// module is proven, the binding is not claimed. Overloads legitimately share a
/// name, so the lowest symbol id wins — the `/link` precedent, never a guess
/// between outcomes.
fn symbol_in_file(
    conn: &Connection,
    canonical: &str,
    inventory: &Inventory,
    path: &str,
    qualifier: Option<&String>,
) -> Result<Option<i64>, CodeGraphError> {
    let Some(qualifier) = qualifier.map(String::as_str).filter(|name| !name.is_empty()) else {
        return Ok(None);
    };
    let Some(file_id) = inventory.id(path) else {
        return Ok(None);
    };
    let found: Option<i64> = conn
        .query_row(
            "SELECT id FROM mq_code_symbols
              WHERE scope_id = ?1 AND file_id = ?2
                AND (name = ?3 OR qualified_name = ?3)
              ORDER BY id LIMIT 1",
            params![canonical, file_id, qualifier],
            |row| row.get(0),
        )
        .ok();
    Ok(found)
}

/// The outcome's stored rows, as `apply_resolution` writes them.
fn verdict(
    conn: &Connection,
    canonical: &str,
    inventory: &Inventory,
    row: &QueueRow,
    outcome: Outcome,
    config_fingerprint: String,
) -> Result<ResolvedRef, CodeGraphError> {
    let base = |status: RefStatus| ResolvedRef {
        ref_id: row.id,
        status,
        rule: None,
        reason: None,
        target_symbol_id: None,
        target_path: None,
        candidates: Vec::new(),
        config_fingerprint: config_fingerprint.clone(),
    };
    Ok(match outcome {
        Outcome::One(destination) => {
            let symbol_id = symbol_in_file(
                conn,
                canonical,
                inventory,
                &destination.path,
                row.ref_qualifier.as_ref(),
            )?;
            ResolvedRef {
                status: RefStatus::Resolved,
                rule: Some(destination.rule.to_owned()),
                target_path: Some(destination.path),
                target_symbol_id: symbol_id,
                ..base(RefStatus::Resolved)
            }
        }
        Outcome::Many(mut destinations) => {
            destinations.sort_by(|left, right| left.path.cmp(&right.path));
            destinations.dedup_by(|left, right| left.path == right.path);
            if let [single] = destinations.as_slice() {
                return verdict(
                    conn,
                    canonical,
                    inventory,
                    row,
                    Outcome::One(single.clone()),
                    config_fingerprint,
                );
            }
            let mut candidates = Vec::with_capacity(destinations.len());
            let mut rules: BTreeSet<&'static str> = BTreeSet::new();
            for destination in destinations {
                let symbol_id = symbol_in_file(
                    conn,
                    canonical,
                    inventory,
                    &destination.path,
                    row.ref_qualifier.as_ref(),
                )?;
                rules.insert(destination.rule);
                candidates.push(RefCandidate {
                    path: destination.path,
                    symbol_id,
                    rule: destination.rule.to_owned(),
                });
            }
            // The rule is reported only when the candidates agree on it: two
            // rules competing for one ref is exactly the ambiguity, and naming
            // one of them would hide it.
            ResolvedRef {
                status: RefStatus::Ambiguous,
                rule: (rules.len() == 1)
                    .then(|| rules.iter().next().copied().unwrap_or_default().to_owned()),
                reason: Some("multiple_candidates".to_owned()),
                candidates,
                ..base(RefStatus::Ambiguous)
            }
        }
        Outcome::External { rule, reason } => ResolvedRef {
            rule: Some(rule.to_owned()),
            reason: Some(reason.to_owned()),
            ..base(RefStatus::External)
        },
        Outcome::Failed { rule, reason } => ResolvedRef {
            rule: rule.map(str::to_owned),
            reason: Some(reason),
            ..base(RefStatus::Failed)
        },
    })
}

// ---------------------------------------------------------------------------
// Applying
// ---------------------------------------------------------------------------

/// Write one plan's verdicts in the caller's `BEGIN IMMEDIATE` transaction.
///
/// Each ref's candidate list is replaced, never appended: a verdict explains
/// itself, and a stale candidate would describe a decision that no longer holds.
pub fn apply_resolution(
    conn: &Connection,
    scope: &ScopeId,
    plan: &ResolutionPlan,
) -> Result<ResolutionSummary, CodeGraphError> {
    let mut summary = ResolutionSummary {
        attempted: plan.refs.len(),
        unchanged: plan.unchanged,
        ..ResolutionSummary::default()
    };
    let canonical = scope.to_string();
    for verdict in &plan.refs {
        conn.execute(
            "UPDATE mq_unresolved_refs
                SET status = ?2, target_symbol_id = ?3, target_path = ?4,
                    resolution_rule = ?5, resolution_reason = ?6,
                    config_fingerprint = ?7, resolver_version = ?8,
                    attempts = attempts + 1,
                    last_attempted_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
              WHERE id = ?1 AND scope_id = ?9",
            params![
                verdict.ref_id,
                verdict.status.as_str(),
                verdict.target_symbol_id,
                verdict.target_path,
                verdict.rule,
                verdict.reason,
                verdict.config_fingerprint,
                RESOLVER_VERSION,
                canonical,
            ],
        )?;
        conn.execute(
            "DELETE FROM mq_ref_candidates WHERE ref_id = ?1",
            params![verdict.ref_id],
        )?;
        for candidate in &verdict.candidates {
            conn.execute(
                "INSERT INTO mq_ref_candidates (ref_id, path, symbol_id, rule)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    verdict.ref_id,
                    candidate.path,
                    candidate.symbol_id,
                    candidate.rule
                ],
            )?;
            summary.candidates += 1;
        }
        match verdict.status {
            RefStatus::Resolved => summary.resolved += 1,
            RefStatus::External => summary.external += 1,
            RefStatus::Ambiguous => summary.ambiguous += 1,
            RefStatus::Failed => summary.failed += 1,
        }
    }
    Ok(summary)
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Join a directory and a specifier into a repo-relative path, resolving `.`
/// and `..`; `None` when the result would leave the repository.
fn join_path(base: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(spec.split('/')) {
        match part {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Directory part of a repo-relative path ("" at the root).
fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("")
}

/// Is `path` inside the file phase the `paths` prefixes select? The same rule
/// `plan_sync_paths` applies: a prefix is a file-or-directory prefix.
fn path_in_scope(path: &str, paths: &[String]) -> bool {
    paths.iter().any(|prefix| {
        path == prefix
            || path
                .strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

// ---------------------------------------------------------------------------
// TypeScript / TSX / JS provider
// ---------------------------------------------------------------------------

/// Extensions TypeScript/Node resolution tries, in order (the anchor's own
/// allow-list; a file outside it is not part of the code graph).
const TS_EXTENSIONS: [&str; 7] = [".ts", ".tsx", ".d.ts", ".js", ".jsx", ".mjs", ".cjs"];

/// The declared TypeScript project configuration: `tsconfig.json` /
/// `jsconfig.json` (both read, `tsconfig` first) and `package.json`.
struct TsConfig {
    fingerprint: String,
    base_url: Option<String>,
    paths: Vec<(String, Vec<String>)>,
    package: Option<PackageManifest>,
}

/// The parts of `package.json` a resolution needs.
struct PackageManifest {
    name: Option<String>,
    dependencies: BTreeSet<String>,
    exports: BTreeMap<String, Json>,
    imports: BTreeMap<String, Json>,
}

impl TsConfig {
    fn load(root: &Path) -> TsConfig {
        let project = read_json(root, "tsconfig.json").or_else(|| read_json(root, "jsconfig.json"));
        let options = project
            .as_ref()
            .and_then(|config| config.get("compilerOptions"));
        let base_url = options
            .and_then(|options| options.get("baseUrl"))
            .and_then(Json::as_str)
            .map(|base| base.trim_matches(['.', '/']).to_owned())
            .filter(|base| !base.is_empty());
        let mut paths = Vec::new();
        if let Some(map) = options
            .and_then(|options| options.get("paths"))
            .and_then(Json::as_object)
        {
            for (pattern, targets) in map {
                let targets: Vec<String> = match targets {
                    Json::Array(items) => items
                        .iter()
                        .filter_map(Json::as_str)
                        .map(str::to_owned)
                        .collect(),
                    Json::String(single) => vec![single.clone()],
                    _ => continue,
                };
                paths.push((pattern.clone(), targets));
            }
        }
        let package = read_json(root, "package.json").map(|manifest| PackageManifest {
            name: manifest
                .get("name")
                .and_then(Json::as_str)
                .map(str::to_owned),
            dependencies: collect_keys(&manifest),
            exports: collect_map(&manifest, "exports"),
            imports: collect_map(&manifest, "imports"),
        });
        TsConfig {
            fingerprint: fingerprints(root, &["tsconfig.json", "jsconfig.json", "package.json"]),
            base_url,
            paths,
            package,
        }
    }

    fn resolve(&self, inventory: &Inventory, from: &str, specifier: &str) -> Outcome {
        if specifier.starts_with('.') {
            return match join_path(parent_dir(from), specifier)
                .and_then(|base| self.probe(inventory, &base))
            {
                Some(path) => Outcome::One(Destination {
                    path,
                    rule: "ts.relative",
                    symbol: None,
                }),
                None => Outcome::Failed {
                    rule: Some("ts.relative"),
                    reason: "module_not_found".to_owned(),
                },
            };
        }

        // `#internal` subpath imports (package.json `imports`).
        if let Some(specifier) = specifier.strip_prefix('#')
            && let Some(package) = &self.package
        {
            let key = format!("#{specifier}");
            let targets = matching_targets(&package.imports, &key, "");
            if !targets.is_empty() {
                return self.targets_outcome(inventory, "", &targets, "package.imports");
            }
            return Outcome::Failed {
                rule: Some("package.imports"),
                reason: "import_not_mapped".to_owned(),
            };
        }

        // tsconfig `paths`: the longest matching prefix wins; every declared
        // target of the winning pattern is probed, and more than one existing
        // target is an ambiguity rather than a pick (Mejora 18's precaution:
        // `paths` informs the compiler, it does not rewrite the import).
        if !self.paths.is_empty() {
            let mut best: Option<(usize, Vec<String>)> = None;
            for (pattern, targets) in &self.paths {
                let Some((substituted, weight)) = substitute_pattern(pattern, specifier) else {
                    continue;
                };
                let roots: Vec<String> = targets
                    .iter()
                    .map(|target| self.absolute(&target.replace('*', &substituted)))
                    .collect();
                match &best {
                    Some((best_weight, _)) if *best_weight >= weight => {}
                    _ => best = Some((weight, roots)),
                }
            }
            if let Some((_, roots)) = best {
                let outcome = self.roots_outcome(inventory, &roots, "tsconfig.paths");
                if !matches!(outcome, Outcome::Failed { .. }) {
                    return outcome;
                }
                return Outcome::Failed {
                    rule: Some("tsconfig.paths"),
                    reason: "alias_target_missing".to_owned(),
                };
            }
        }

        // tsconfig `baseUrl`: a non-relative specifier resolved against the base.
        if let Some(base_url) = &self.base_url {
            let base = join_path(base_url, specifier).unwrap_or_default();
            if let Some(path) = self.probe(inventory, &base) {
                return Outcome::One(Destination {
                    path,
                    rule: "tsconfig.baseUrl",
                    symbol: None,
                });
            }
        }

        // `package.json` `exports`: the package's own name is a self-reference.
        if let Some(package) = &self.package
            && let Some(name) = &package.name
            && (specifier == name
                || specifier
                    .strip_prefix(name.as_str())
                    .is_some_and(|rest| rest.starts_with('/')))
        {
            let subpath = if specifier == name {
                ".".to_owned()
            } else {
                format!(".{}", &specifier[name.len()..])
            };
            let targets = matching_targets(&package.exports, &subpath, "");
            if !targets.is_empty() {
                let outcome = self.targets_outcome(inventory, "", &targets, "package.exports");
                if !matches!(outcome, Outcome::Failed { .. }) {
                    return outcome;
                }
            }
            return Outcome::Failed {
                rule: Some("package.exports"),
                reason: "export_not_mapped".to_owned(),
            };
        }

        // A declared dependency is outside the repository — the honest
        // `external` (Mejora 1: a third-party package is not an internal
        // failure). Anything else proves nothing.
        let root_package = package_root(specifier);
        if self
            .package
            .as_ref()
            .is_some_and(|package| package.dependencies.contains(root_package))
        {
            return Outcome::External {
                rule: "package.dependency",
                reason: "declared_dependency",
            };
        }
        Outcome::Failed {
            rule: None,
            reason: "not_a_declared_dependency".to_owned(),
        }
    }

    /// A repo-relative path for a targets-map entry (relative to the project
    /// root, as every `paths`/`exports` value is).
    fn absolute(&self, target: &str) -> String {
        join_path("", target).unwrap_or_default()
    }

    fn targets_outcome(
        &self,
        inventory: &Inventory,
        prefix: &str,
        targets: &[String],
        rule: &'static str,
    ) -> Outcome {
        let roots: Vec<String> = targets
            .iter()
            .filter_map(|target| join_path(prefix, target))
            .collect();
        self.roots_outcome(inventory, &roots, rule)
    }

    fn roots_outcome(&self, inventory: &Inventory, roots: &[String], rule: &'static str) -> Outcome {
        let mut destinations: Vec<Destination> = Vec::new();
        for root in roots {
            if let Some(path) = self.probe(inventory, root) {
                destinations.push(Destination {
                    path,
                    rule,
                    symbol: None,
                });
            }
        }
        destinations.sort_by(|left, right| left.path.cmp(&right.path));
        destinations.dedup_by(|left, right| left.path == right.path);
        match destinations.len() {
            0 => Outcome::Failed {
                rule: Some(rule),
                reason: "module_not_found".to_owned(),
            },
            1 => Outcome::One(destinations.remove(0)),
            _ => Outcome::Many(destinations),
        }
    }

    /// The file TypeScript/Node resolution would read for `base`, as the code
    /// graph indexed it: the exact path, then the extension list, then the
    /// directory's index file.
    fn probe(&self, inventory: &Inventory, base: &str) -> Option<String> {
        if base.is_empty() {
            return None;
        }
        if TS_EXTENSIONS.iter().any(|extension| base.ends_with(extension))
            && inventory.id(base).is_some()
        {
            return Some(base.to_owned());
        }
        for extension in TS_EXTENSIONS {
            let candidate = format!("{base}{extension}");
            if inventory.id(&candidate).is_some() {
                return Some(candidate);
            }
        }
        for extension in TS_EXTENSIONS {
            let candidate = format!("{base}/index{extension}");
            if inventory.id(&candidate).is_some() {
                return Some(candidate);
            }
        }
        None
    }
}

/// Substitutions of one pattern: `Some((value, weight))` when `specifier`
/// matches `pattern`, where a larger weight is a more specific match (the text
/// before the `*`, plus the text after it).
///
/// A pattern without `*` matches itself only. A target with no `*` takes the
/// prefix of the specifier the pattern's `*` captured (the TS rule for a single
/// star).
fn substitute_pattern(pattern: &str, specifier: &str) -> Option<(String, usize)> {
    match pattern.split_once('*') {
        None => (pattern == specifier).then(|| (String::new(), pattern.len())),
        Some((prefix, suffix)) => {
            let middle = specifier
                .strip_prefix(prefix)?
                .strip_suffix(suffix)
                .filter(|middle| !middle.is_empty() || pattern == "*")?;
            Some((middle.to_owned(), prefix.len() + suffix.len()))
        }
    }
}

/// The targets of the most specific matching key of an `exports`/`imports` map.
fn matching_targets(map: &BTreeMap<String, Json>, specifier: &str, _prefix: &str) -> Vec<String> {
    let mut best: Option<(usize, Vec<String>)> = None;
    for (pattern, value) in map {
        let Some((captured, weight)) = substitute_pattern(pattern, specifier) else {
            continue;
        };
        let mut targets = Vec::new();
        collect_targets(value, &captured, &mut targets);
        match &best {
            Some((best_weight, _)) if *best_weight >= weight => {}
            _ => best = Some((weight, targets)),
        }
    }
    best.map(|(_, targets)| targets).unwrap_or_default()
}

/// Every string a target value can hold, with the `*` capture substituted. A
/// conditions object yields ALL its branches: without modelling the caller's
/// runtime conditions, more than one existing branch is the ambiguity
/// (Mejora 18's precaution, applied rather than described).
fn collect_targets(value: &Json, captured: &str, out: &mut Vec<String>) {
    match value {
        Json::String(target) => out.push(target.replace('*', captured)),
        Json::Array(items) => {
            for item in items {
                collect_targets(item, captured, out);
            }
        }
        Json::Object(map) => {
            for value in map.values() {
                collect_targets(value, captured, out);
            }
        }
        _ => {}
    }
}

/// The dependency-root key of a bare specifier (`@scope/pkg/x` → `@scope/pkg`).
fn package_root(specifier: &str) -> &str {
    if let Some(rest) = specifier.strip_prefix('@') {
        let mut parts = rest.splitn(3, '/');
        let scope = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        let end = 1 + scope.len() + 1 + name.len();
        return &specifier[..end];
    }
    specifier.split('/').next().unwrap_or(specifier)
}

fn collect_keys(manifest: &Json) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for section in [
        "dependencies",
        "devDependencies",
        "peerDependencies",
        "optionalDependencies",
    ] {
        if let Some(map) = manifest.get(section).and_then(Json::as_object) {
            keys.extend(map.keys().cloned());
        }
    }
    keys
}

fn collect_map(manifest: &Json, key: &str) -> BTreeMap<String, Json> {
    manifest
        .get(key)
        .and_then(Json::as_object)
        .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Rust provider
// ---------------------------------------------------------------------------

/// One Cargo package a ref may live in or point at.
struct Member {
    /// `[package] name` — the crate name an import spells.
    name: String,
    /// Repo-relative directory holding the manifest ("" for the root package).
    dir: String,
}

/// The declared Rust workspace configuration: the root `Cargo.toml` (workspace
/// members and its own dependencies) and every member manifest.
struct RustConfig {
    fingerprint: String,
    members: Vec<Member>,
    /// The root manifest declares `[package]`, so the repo root is a crate.
    root_is_package: bool,
    /// `[dependencies]`-family keys of every package in the tree, by crate name.
    dependencies: BTreeSet<String>,
}

impl RustConfig {
    fn load(root: &Path) -> RustConfig {
        let root_manifest = read_text(root, "Cargo.toml");
        let mut members = Vec::new();
        let mut dependencies = BTreeSet::new();
        let mut manifests = Vec::new();
        let mut root_is_package = false;
        if let Some(manifest) = &root_manifest {
            let parsed = Manifest::parse(manifest);
            root_is_package = parsed.has_section("package");
            dependencies.extend(parsed.dependency_names());
            for member in parsed.workspace_members() {
                for dir in expand_member(root, &member) {
                    let path = format!("{dir}/Cargo.toml");
                    let Some(text) = read_text(root, &path) else {
                        continue;
                    };
                    manifests.push(path);
                    let parsed = Manifest::parse(&text);
                    if let Some(name) = parsed.package_name() {
                        members.push(Member {
                            name,
                            dir: dir.clone(),
                        });
                    }
                    dependencies.extend(parsed.dependency_names());
                }
            }
        }
        members.sort_by(|left, right| left.dir.cmp(&right.dir));
        manifests.sort();
        manifests.dedup();
        let mut paths: Vec<String> = vec!["Cargo.toml".to_owned()];
        paths.extend(manifests);
        RustConfig {
            fingerprint: fingerprints(root, &paths.iter().map(String::as_str).collect::<Vec<_>>()),
            members,
            root_is_package,
            dependencies,
        }
    }

    /// The source directory of the crate `from` belongs to (the longest member
    /// directory that is a prefix of the path, else the root package).
    fn crate_src(&self, from: &str) -> Option<String> {
        let mut best: Option<&Member> = None;
        for member in &self.members {
            let inside = member.dir.is_empty()
                || from == member.dir
                || from
                    .strip_prefix(member.dir.as_str())
                    .is_some_and(|rest| rest.starts_with('/'));
            if inside && best.is_none_or(|current| current.dir.len() < member.dir.len()) {
                best = Some(member);
            }
        }
        if let Some(member) = best {
            return Some(join_path(&member.dir, "src")?);
        }
        self.root_is_package.then(|| "src".to_owned())
    }

    fn resolve(&self, inventory: &Inventory, from: &str, specifier: &str) -> Outcome {
        let cleaned: String = specifier
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("")
            .chars()
            .take_while(|ch| *ch != '<')
            .collect();
        let segments: Vec<&str> = cleaned.split("::").filter(|part| !part.is_empty()).collect();
        let Some(first) = segments.first().copied() else {
            return Outcome::Failed {
                rule: None,
                reason: "empty_reference".to_owned(),
            };
        };

        match first {
            "crate" => {
                let Some(crate_src) = self.crate_src(from) else {
                    return Outcome::Failed {
                        rule: Some("cargo.module"),
                        reason: "unknown_crate_root".to_owned(),
                    };
                };
                match item_destination(inventory, &crate_src, &segments[1..], "cargo.module") {
                    Some(destination) => Outcome::One(destination),
                    None => Outcome::Failed {
                        rule: Some("cargo.module"),
                        reason: "module_not_found".to_owned(),
                    },
                }
            }
            "self" | "super" => {
                let mut base = parent_dir(from).to_owned();
                let mut rest = &segments[1..];
                let hops = if first == "super" {
                    segments.iter().take_while(|part| **part == "super").count()
                } else {
                    1
                };
                if first == "super" {
                    rest = &segments[hops..];
                    for _ in 0..hops {
                        base = parent_dir(&base).to_owned();
                    }
                }
                if rest.is_empty() {
                    if let Some(path) = crate_root_file(inventory, &base) {
                        return Outcome::One(Destination {
                            path,
                            rule: "cargo.module",
                            symbol: None,
                        });
                    }
                } else if first == "self" && rest.len() == 1 {
                    // `self::item` is a declaration in THIS file.
                    return Outcome::One(Destination {
                        path: from.to_owned(),
                        rule: "cargo.module",
                        symbol: Some(rest[0].to_owned()),
                    });
                }
                match dir_walk(inventory, &base, rest, "cargo.module") {
                    Some(destination) => Outcome::One(destination),
                    None => Outcome::Failed {
                        rule: Some("cargo.module"),
                        reason: "module_not_found".to_owned(),
                    },
                }
            }
            _ => {
                // Two proven readings, kept apart instead of chosen: `first` is
                // a crate-root module of THIS crate, or another workspace
                // member's crate name. Both existing is a genuine ambiguity.
                let mut destinations = Vec::new();
                if let Some(crate_src) = self.crate_src(from)
                    && let Some(destination) =
                        item_destination(inventory, &crate_src, &segments, "cargo.module")
                {
                    destinations.push(destination);
                }
                if let Some(member) = self.members.iter().find(|member| member.name == first)
                    && let Some(src) = join_path(&member.dir, "src")
                    && let Some(destination) =
                        item_destination(inventory, &src, &segments[1..], "cargo.member")
                {
                    destinations.push(destination);
                }
                destinations.sort_by(|left, right| left.path.cmp(&right.path));
                destinations.dedup_by(|left, right| left.path == right.path);
                match destinations.len() {
                    0 => {}
                    1 => return Outcome::One(destinations.remove(0)),
                    _ => return Outcome::Many(destinations),
                }

                if is_standard_library(first) {
                    return Outcome::External {
                        rule: "cargo.std",
                        reason: "standard_library",
                    };
                }
                if self.dependencies.contains(first) {
                    return Outcome::External {
                        rule: "cargo.dependency",
                        reason: "declared_dependency",
                    };
                }
                Outcome::Failed {
                    rule: None,
                    reason: "unknown_crate_or_module".to_owned(),
                }
            }
        }
    }
}

/// `std`, `core`, `alloc` and `proc_macro` are outside the repository but
/// shipped with the compiler: the honest bucket is `external`.
fn is_standard_library(name: &str) -> bool {
    matches!(name, "std" | "core" | "alloc" | "proc_macro")
}

/// The crate-root source file of a source directory, if the graph indexed one.
fn crate_root_file(inventory: &Inventory, dir: &str) -> Option<String> {
    for name in ["lib.rs", "main.rs"] {
        let candidate = join_path(dir, name)?;
        if inventory.id(&candidate).is_some() {
            return Some(candidate);
        }
    }
    None
}

/// Resolve `segments` inside the crate whose source root is `crate_src`.
///
/// A single segment is a crate-root item; more than one is a module path plus an
/// item, and the LONGEST prefix that names a module file wins (the Rust rule).
fn item_destination(
    inventory: &Inventory,
    crate_src: &str,
    segments: &[&str],
    rule: &'static str,
) -> Option<Destination> {
    match segments.len() {
        0 => crate_root_file(inventory, crate_src).map(|path| Destination {
            path,
            rule,
            symbol: None,
        }),
        1 => crate_root_file(inventory, crate_src).map(|path| Destination {
            path,
            rule,
            symbol: Some(segments[0].to_owned()),
        }),
        _ => dir_walk(inventory, crate_src, segments, rule),
    }
}

/// Walk a module path from `base`: the longest prefix that names
/// `<base>/<prefix>.rs` or `<base>/<prefix>/mod.rs` wins, and the rest is the
/// item path inside it.
fn dir_walk(
    inventory: &Inventory,
    base: &str,
    segments: &[&str],
    rule: &'static str,
) -> Option<Destination> {
    for take in (1..=segments.len()).rev() {
        let module = segments[..take].join("/");
        for candidate in [format!("{module}.rs"), format!("{module}/mod.rs")] {
            let Some(path) = join_path(base, &candidate) else {
                continue;
            };
            if inventory.id(&path).is_none() {
                continue;
            }
            let rest = &segments[take..];
            return Some(Destination {
                path,
                rule,
                symbol: (!rest.is_empty()).then(|| rest.join("::")),
            });
        }
    }
    None
}

/// A parsed `Cargo.toml`, limited to what resolution needs: section names, the
/// `[package] name`, the `[workspace] members` and the dependency keys.
///
/// A shape this parser does not recognize contributes nothing — a manifest the
/// tree shapes differently is not guessed at (Mejora 18: a provider lands only
/// where the evidence exists).
struct Manifest {
    sections: Vec<String>,
    package_name: Option<String>,
    workspace_members: Vec<String>,
    dependencies: Vec<String>,
}

impl Manifest {
    fn parse(text: &str) -> Manifest {
        let mut sections = Vec::new();
        let mut package_name = None;
        let mut workspace_members = Vec::new();
        let mut dependencies = Vec::new();
        let mut section = String::new();
        let mut lines = text.lines().peekable();
        while let Some(line) = lines.next() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                section = name.trim().to_owned();
                sections.push(section.clone());
                // `[dependencies.serde]` is a dependency table, not a section
                // this parser reads for keys.
                if let Some((head, name)) = section.split_once('.')
                    && is_dependency_section(head)
                {
                    dependencies.push(name.trim().to_owned());
                }
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key.trim().trim_matches('"');
            let value = value.trim();
            if section == "package" && key == "name" {
                package_name = Some(value.trim_matches('"').to_owned());
            }
            if is_dependency_section(&section) {
                dependencies.push(key.to_owned());
            }
            if section == "workspace" && key == "members" {
                let mut array = value.to_owned();
                while !array.contains(']')
                    && let Some(next) = lines.next()
                {
                    array.push_str(next);
                }
                workspace_members.extend(
                    array
                        .trim()
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .split(',')
                        .map(|entry| entry.trim().trim_matches('"').to_owned())
                        .filter(|entry| !entry.is_empty()),
                );
            }
        }
        Manifest {
            sections,
            package_name,
            workspace_members,
            dependencies,
        }
    }

    fn has_section(&self, name: &str) -> bool {
        self.sections.iter().any(|section| section == name)
    }

    fn package_name(&self) -> Option<String> {
        self.package_name.clone()
    }

    fn workspace_members(&self) -> Vec<String> {
        self.workspace_members.clone()
    }

    fn dependency_names(&self) -> Vec<String> {
        self.dependencies.clone()
    }
}

fn is_dependency_section(name: &str) -> bool {
    matches!(
        name,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    )
}

/// The directories one `members` entry names: a literal directory, or one
/// trailing `/*` glob expanded over the directories that hold a `Cargo.toml`
/// (the shape a workspace of crates actually uses). Sorted, so two runs agree.
fn expand_member(root: &Path, member: &str) -> Vec<String> {
    let Some(prefix) = member.strip_suffix("/*") else {
        return vec![member.trim_end_matches('/').to_owned()];
    };
    let Ok(entries) = fs::read_dir(root.join(prefix)) else {
        return Vec::new();
    };
    let mut dirs: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| format!("{prefix}/{}", entry.file_name().to_string_lossy()))
        .filter(|dir| root.join(dir).join("Cargo.toml").is_file())
        .collect();
    dirs.sort();
    dirs
}

// ---------------------------------------------------------------------------
// Go provider
// ---------------------------------------------------------------------------

/// One `go.mod` in the tree: the declared module path and the directory it
/// governs.
struct GoModule {
    path: String,
    dir: String,
}

/// The declared Go module set: every `go.mod` from the repository root down
/// (nested modules included — Mejora 18's "submódulos").
struct GoConfig {
    fingerprint: String,
    modules: Vec<GoModule>,
}

impl GoConfig {
    fn load(root: &Path) -> GoConfig {
        let mut manifests = Vec::new();
        collect_named_files(root, "", "go.mod", &mut manifests);
        manifests.sort();
        let mut modules = Vec::new();
        for manifest in &manifests {
            let Some(text) = read_text(root, manifest) else {
                continue;
            };
            let path = text.lines().find_map(|line| {
                line.trim()
                    .strip_prefix("module")
                    .map(str::trim)
                    .filter(|path| !path.is_empty())
                    .map(|path| path.trim_matches('"').to_owned())
            });
            if let Some(path) = path {
                modules.push(GoModule {
                    path,
                    dir: parent_dir(manifest).to_owned(),
                });
            }
        }
        GoConfig {
            fingerprint: fingerprints(root, &manifests.iter().map(String::as_str).collect::<Vec<_>>()),
            modules,
        }
    }

    fn resolve(&self, inventory: &Inventory, from: &str, specifier: &str) -> Outcome {
        let dir = if specifier.starts_with('.') {
            match join_path(parent_dir(from), specifier) {
                Some(dir) => dir,
                None => {
                    return Outcome::Failed {
                        rule: Some("go.relative"),
                        reason: "module_dir_not_found".to_owned(),
                    };
                }
            }
        } else {
            // The longest matching module path wins; two manifests claiming the
            // SAME path are the only way this becomes ambiguous.
            let matching: Vec<&GoModule> = self
                .modules
                .iter()
                .filter(|module| {
                    specifier == module.path
                        || specifier
                            .strip_prefix(module.path.as_str())
                            .is_some_and(|rest| rest.starts_with('/'))
                })
                .collect();
            let Some(longest) = matching.iter().map(|module| module.path.len()).max() else {
                return Outcome::External {
                    rule: "go.module_path",
                    reason: "outside_the_module",
                };
            };
            let mut destinations: Vec<Destination> = Vec::new();
            for module in matching.iter().filter(|module| module.path.len() == longest) {
                let rest = specifier
                    .strip_prefix(module.path.as_str())
                    .unwrap_or("")
                    .trim_start_matches('/');
                let Some(dir) = join_path(&module.dir, rest) else {
                    continue;
                };
                let mut files = inventory.paths_with_extension(&dir, ".go");
                files.sort();
                if let Some(path) = files.into_iter().next() {
                    destinations.push(Destination {
                        path,
                        rule: "go.module_path",
                        symbol: None,
                    });
                }
            }
            destinations.sort_by(|left, right| left.path.cmp(&right.path));
            destinations.dedup_by(|left, right| left.path == right.path);
            return match destinations.len() {
                0 => Outcome::Failed {
                    rule: Some("go.module_path"),
                    reason: "module_dir_not_found".to_owned(),
                },
                1 => Outcome::One(destinations.remove(0)),
                _ => Outcome::Many(destinations),
            };
        };

        // A relative Go import names a directory; the package is its .go files.
        let mut files = inventory.paths_with_extension(&dir, ".go");
        files.sort();
        match files.into_iter().next() {
            Some(path) => Outcome::One(Destination {
                path,
                rule: "go.relative",
                symbol: None,
            }),
            None => Outcome::Failed {
                rule: Some("go.relative"),
                reason: "module_dir_not_found".to_owned(),
            },
        }
    }
}

/// Every file named `name` under `dir`, bounded to the repository and to the
/// scan's own exclude set (vendored and build-output trees are not project
/// source).
fn collect_named_files(root: &Path, dir: &str, name: &str, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(root.join(dir)) else {
        return;
    };
    let mut children: Vec<(String, bool)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            let child = entry.file_name().to_string_lossy().into_owned();
            if DEFAULT_EXCLUDE_DIRS.contains(&child.as_str()) {
                return None;
            }
            Some((child, file_type.is_dir()))
        })
        .collect();
    children.sort();
    for (child, is_dir) in children {
        let relative = join_path(dir, &child).unwrap_or_default();
        if is_dir {
            collect_named_files(root, &relative, name, out);
        } else if child == name {
            out.push(relative);
        }
    }
}

// ---------------------------------------------------------------------------
// Packs without a module provider
// ---------------------------------------------------------------------------

/// Relative-only resolution: a specifier that begins with `.` is a path
/// relative to the importing file (Python's leading-dot rule, which is also how
/// a `./`-prefixed path reads everywhere else); anything else is `failed` with
/// `no_module_provider:<lang>`.
fn relative_only(
    inventory: &Inventory,
    from: &str,
    specifier: &str,
    from_path: &str,
) -> Outcome {
    if !specifier.starts_with('.') {
        let language = crate::codegraph::Lang::from_path(Path::new(from_path))
            .map(crate::codegraph::Lang::as_str)
            .unwrap_or("unknown");
        return Outcome::Failed {
            rule: None,
            reason: format!("no_module_provider:{language}"),
        };
    }
    let dots = specifier.chars().take_while(|ch| *ch == '.').count();
    let rest = specifier[dots..].trim_start_matches('/');
    let mut base = parent_dir(from).to_owned();
    for _ in 1..dots {
        base = parent_dir(&base).to_owned();
    }
    let Some(joined) = join_path(&base, rest) else {
        return Outcome::Failed {
            rule: Some("relative"),
            reason: "module_not_found".to_owned(),
        };
    };
    let probe = |candidate: &str| {
        inventory
            .id(candidate)
            .map(|_| candidate.to_owned())
    };
    if let Some(path) = probe(&joined) {
        return Outcome::One(Destination {
            path,
            rule: "relative",
            symbol: None,
        });
    }
    // The language's own extension when the specifier does not carry one, so
    // `from .helper import x` resolves `helper.py`.
    let extension = Path::new(from_path)
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    if !extension.is_empty() {
        if let Some(path) = probe(&format!("{joined}{extension}")) {
            return Outcome::One(Destination {
                path,
                rule: "relative",
                symbol: None,
            });
        }
        if let Some(path) = probe(&format!("{joined}/index{extension}")) {
            return Outcome::One(Destination {
                path,
                rule: "relative",
                symbol: None,
            });
        }
    }
    Outcome::Failed {
        rule: Some("relative"),
        reason: "module_not_found".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Manifests on disk
// ---------------------------------------------------------------------------

/// Read one repo-relative JSON manifest; anything unreadable or unparseable is
/// absent (never guessed at).
fn read_json(root: &Path, path: &str) -> Option<Json> {
    let text = read_text(root, path)?;
    ureq::serde_json::from_str(&text).ok()
}

fn read_text(root: &Path, path: &str) -> Option<String> {
    fs::read_to_string(root.join(path)).ok()
}

/// sha256 over `path`, a unit separator and the bytes of each manifest, in the
/// given order: the fingerprint of the configuration a ref was resolved under.
/// A manifest that is absent contributes nothing, so "the file appeared" and
/// "the file changed" both move the fingerprint — which is exactly the
/// invalidation rule.
fn fingerprints(root: &Path, paths: &[&str]) -> String {
    let mut canonical = String::new();
    for path in paths {
        let Some(text) = read_text(root, path) else {
            continue;
        };
        canonical.push_str(path);
        canonical.push('\u{1f}');
        canonical.push_str(&sha256::hex(text.as_bytes()));
        canonical.push('\n');
    }
    sha256::hex(canonical.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_path_resolves_dot_segments_and_refuses_escapes() {
        assert_eq!(join_path("src/lib", "./util").as_deref(), Some("src/lib/util"));
        assert_eq!(join_path("src/lib", "../index").as_deref(), Some("src/index"));
        assert_eq!(join_path("", "src/index").as_deref(), Some("src/index"));
        assert_eq!(join_path("src", "../../escape"), None);
    }

    #[test]
    fn substitute_pattern_prefers_the_most_specific_match() {
        assert_eq!(substitute_pattern("@lib/*", "@lib/util"), Some(("util".to_owned(), 5)));
        assert_eq!(substitute_pattern("@lib/*", "@lib"), None);
        assert_eq!(substitute_pattern("*.css", "a.css"), Some(("a".to_owned(), 4)));
        assert_eq!(substitute_pattern("./x", "./x"), Some((String::new(), 3)));
        assert_eq!(substitute_pattern("./x", "./y"), None);
    }

    #[test]
    fn package_root_keeps_scoped_names_whole() {
        assert_eq!(package_root("@acme/app/utils"), "@acme/app");
        assert_eq!(package_root("left-pad/entry"), "left-pad");
        assert_eq!(package_root("@acme/app"), "@acme/app");
    }
}
