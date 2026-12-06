//! Mnemora-Quipu engine — graph second brain (knowledge + code + bridge) for the
//! pi-agent harness. Heavy constraint: never touches Engram or gentle-shell;
//!owns its own SQLite database file (D3).
//!
//! This crate is the F1a core store (task T1 [S14,S1]): SQLite data layer with
//! WAL + one-writer discipline, versioned migrations under a startup lock
//! file, and the curated schema v0 (9 tables). Contracts: `docs/plan.md` §2
//! (D18) / §4; task registry `odd/tasks/plan-v1.md` T1; DSN discipline mirrors
//! `docs/research/MNEMORA_QUIPU_ENGRAM_REVERSE_ENGINEERING.md` §2.2.
//!
//! F1b (task T2 [S1,S4]) adds the canonical scope resolver — [`scope`], D10:
//! config → git → fail-closed, worktrees sharing one identity — plus migration
//! 002 and the Engram binding helpers in
//! [`store::scope_bindings`] (D15).
//!
//! F1c (task T3 [S9,S13]) adds the freshness/lifecycle substrate — migration
//! 003 (`mq_episode_refs`, typed `mq_review_candidates`, bounded
//! `mq_access_log`, `mq_facts.occurrence_count`) with its helpers in
//! [`store::freshness`] (D24-H2/H3, D25, D27-PA5/PA7/PA9).
//!
//! F2 (task T4 [S1,S3,S4]) adds the curated knowledge builder — [`knowledge`],
//! the typed capture API (identity cascade, operation-id idempotency, conflict
//! classes, capture-time freshness check) over the F1 store (D9, D11, D25,
//! D27-PA2).
//!
//! F3a (task T5 [S11,S15]) adds the code-graph anchor — [`codegraph`], the
//! filesystem-first scanner, the TS/TSX/JS tree-sitter pack, symbol persistence
//! with rename-tolerant identity and the `fileDrift` reconcile (D13 anchor,
//! D14 lazy grammar packs).
//!
//! F3d (task T7 [S15,S10]) adds the manifest/git layer: [`gitmeta`], the
//! one-pass git attribution delta (D17-S1 `last_commit`/`commit_count`, no
//! blame), and [`registry`], the deterministic manifest parsers plus
//! `mq_libraries` / `mq_library_adoptions` / `mq_sync_jobs` (D26 manifests,
//! D25/D27-PA3 version_drift propagation and the post-commit job queue).
//!
//! F4 (task T8 [S6→D15]) adds the read-only Engram reader — [`engram_reader`],
//! compact search previews, D15 fail-closed promotion into `mq_episode_refs`,
//! the evidence-orphan sweep (D25) and the migration-007 reader cursor (D28).
//!
//! F6 (task T10 [S16,S3]) adds the retrieval pipeline — [`query`], FTS5 lexical
//! search, bounded graph expansion, reciprocal-rank fusion and the ACT-R
//! salience term behind one `Budget` (D8, D12, D28-P4/P5) — and the
//! `quipu_trace` core in [`trace`] that explains a fact's freshness verdict
//! from its stored evidence and edges (D25). S1 adds
//! [`query::LexicalGate`], the lexical admission gate that runs on the lexical
//! page before fusion, and which stays OFF unless `~/.mnemora/config.toml`
//! `[retrieval]` configures a floor.
//!
//! C2 (round `usage-metrics-and-hooks` [S2]) adds [`hook`], the deterministic
//! post-commit hook: the paths one commit changed → the code symbols indexed
//! under them → the bridge edges that touch those symbols → one typed
//! `fact_revalidation` review candidate per affected fact. [`gitmeta`] grows the
//! single `git` read it needs ([`gitmeta::last_commit`]). No LLM, no job queue,
//! no watcher: the hook runs only when a human or a git hook invokes it.
//!
//! R1 (round `release-notes-ingestion` [S1,S2]) adds [`changelog`]: the
//! deterministic markdown version-block parser (keep-a-changelog and plain
//! heading conventions, no LLM, no regex/markdown/semver crate) and the
//! provenance rows it stores — one `mq_sources` observation of the file plus
//! one `mq_source_versions` row per block (line range, verbatim version string,
//! body bullet count, migration 012).
//!
//! R2 (same round, S3) adds [`changelog::couple_changelog_drift`]: after the
//! ingest, the file's latest numeric version is compared with the scope's
//! `mq_library_adoptions` — a match confirms the adoption (freshness OK, no
//! write) and a newer version raises ONE derived `fact_revalidation` candidate
//! carrying the adopted/seen pair plus the block's path, line range and verbatim
//! heading (D11: a human decides). No new candidate kind, no new state, no
//! network.
//!
//! V1.3 (round `v1.3-dogfood` [S2,S3,S4,S5]) adds [`compass`]: the standing
//! question ("what does the brain hold now") materialized as a refreshed
//! artifact — a deterministic, totals-only projection of the graph over a
//! delta watermark on `mq_facts.updated_at`, with the degradation to a full
//! refresh enumerated and named. It reads the graph and never writes an edge
//! (`quipu_link` stays the only bridge author, D24-H3).
//!
//! Seq4 (round `cooccurrence-seq4` [S1,S2,S3,S5]) adds
//! [`store::cooccurrence`]: the materialized entity co-occurrence table
//! (migration 014) written once per fact at the knowledge write boundary and
//! read by `GET /entity/<id>/partners`. It is an exploration structure, never a
//! ranking input — [`query`] does not read it, and the HSI-022-shape test pins a
//! byte-identical recall page with the table populated.
//!
//! v1.5.x (round `incident-ledger` [S1,S2,S3]) adds [`incidents`]: the
//! first-party incident ledger (migration 016). A user files what failed, was
//! missing or was confusing in their OWN workflow; the row is local, the
//! category and lifecycle are closed vocabularies, the redaction gate
//! ([`knowledge::redact_declared_private`]) runs before the insert, and status
//! moves only through the explicit transition. Waiting incidents are counted as
//! the `incident` review-queue kind, so the developer reads one queue.
//!
//! v1.6.0 (round `kag-lite-v16` [S2,S3,S5]) formalizes the STRUCTURE KAG names,
//! deterministically: [`store::indexes`] reads migration 017's declared index
//! registry — one row per index naming its key shape, the query it serves, its
//! freshness contract and, as a schema CHECK, that it never feeds ranking — and
//! [`ku`] is the Knowledge Unit reader: one budgeted payload carrying a fact
//! plus its evidence, its version history, the code symbols bridged to it and
//! the [`trace`] verdict. No reasoning engine, no embedding (D8/D9): the Solver
//! stays out of the daemon and semantic retrieval keeps its own v2 trigger.

pub mod changelog;
pub mod codegraph;
pub mod compass;
pub mod engram_reader;
pub mod gitmeta;
pub mod hook;
pub mod incidents;
pub mod knowledge;
pub mod ontology;
pub mod ku;
pub mod query;
pub mod registry;
pub mod reverse;
pub mod scope;
pub mod store;
pub mod trace;

pub use store::{Store, StoreError};
