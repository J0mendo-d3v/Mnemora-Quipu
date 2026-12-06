# Changelog

All notable changes to Mnemora-Quipu are documented in this file.

The format is [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the
version blocks below are also the input of this project's own release-notes
ingestion stage: `/sync` parses root-level `CHANGELOG.md` / `RELEASES` files
deterministically (version headings, line ranges, body bullet counts), so this
document is dogfood — the first thing the stage reads is the changelog that
describes the stage (round `v1.3-dogfood`, S1).

## [Unreleased]

Nothing yet — the next release writes here.

## [1.8.0] - 2026-12-06

### Added

 * Reference and module resolution (migration 019): pending code references resolve to resolved / external / ambiguous (candidates listed) / failed (reason recorded), with per-ecosystem providers for TypeScript (relative, tsconfig paths/baseUrl, package.json exports), Rust (workspace members, mod/use) and Go (go.mod); other languages report that no provider exists instead of guessing. Resolution has its own resolver identity: a resolver bump re-resolves without re-parsing. It never writes bridge edges (D24-H3).
 * Reverse index (KAG piece 1, migration 021): `GET /source/<id>/facts` and `GET /file/facts` answer which facts cite a source or a file; declared as the sixth index with `ranking_never`.
 * Declared ontology (KAG piece 2, migration 020): a vocabulary of predicates and node types; a capture outside it is still written and queues an `ontology_term` review — accept declares the term or records it as a synonym.

### Notes

 * Migrations 019 and 020 rebuild two existing tables; verified lossless on a copy of real data (row counts, ids and full rows identical).
 * A backup taken before 1.8.0 is refused by `restore --verify-only` on a 1.8 binary (two new canonical tables); restore it with the 1.7.0 binary if ever needed.

## [1.7.0] - 2026-12-06

### Added

 * Extractor identity per indexed file (migration 018: `parser_id`, `grammar_revision`, `extractor_version`): a changed extractor re-parses a file even when its bytes are unchanged; the warm-sync skip is preserved when nothing changed; pre-018 rows re-parse exactly once.
 * Frozen retrieval gold set with a deterministic Recall@K / MRR runner and three ablation modes (FTS-only, graph-only, fused) — it measures, it never tunes ranking (D8). Baseline v17.0-1: fused 24/24, MRR 1.0.
 * `/status` telemetry: per-endpoint p50/p95 latency plus truncated and partial counts over the existing metrics series (additive key).

## [1.6.0] - 2026-12-05

### Added

 * The deterministic multi-index (KAG-lite, first structural entry): migration 017 `mq_indexes` declares every index with `ranking_never` as a physical CHECK — no index may ever feed retrieval ranking (the anti-pattern rule as schema law).
 * `GET /indexes`: the budgeted registry (5 declared: cooccurrence, source_versions, bridge, subject, object).
 * `GET /ku/<fact_id>`: the Knowledge Unit reader — fact + evidence + version history + linked code symbols (both bridge ends) + freshness verdict in ONE budgeted payload; the multi-index entry point.
 * Deliberately NOT adopted (D8/D9): the KAG Solver (reasoning engine) and semantic embeddings (v2 L3(c) with its >50k-facts trigger).

## [1.5.1] - 2026-12-05

### Added

 * Incident ledger (migration 016 `mq_incidents`): first-party registration of what failed, gapped, or confused in daily workflow — `mnemora incident "text" [--category bug|gap|confusion|perf] | --list | --resolve | --dismiss` and the thirteenth pi tool `quipu_incident` (human-triggered, attaches tool/query/scope context).
 * Declared-private redaction at the incident write boundary (`<private>...</private>` spans → `[REDACTED]`, unterminated span redacted to end, empty refused): one engine-side rule, no secret heuristics (D8). The note is echoed back so the writer knows the text was rewritten.
 * `/summary` + `quipu_brief` + the compass artifact count waiting incidents (open+triaged) as the `incident` review kind, per-category `incidents_open` zeros included; resolved/dismissed leave the counts. GitHub export deliberately deferred (the gentle-shell consent/scrub/lookup discipline is the registered model).

## [1.5.0] - 2026-12-05

### Added

 * Usage counters for `/entity/<id>/partners`: free-form kind table `mq_usage_free` (migration 015, sidecar — the v1 kinds and their 011 rows untouched), single routing point `UsageKind::table()`, fail-open counting, `usage.kinds` per-kind listing on `/status` and `/summary`.
 * `quipu_entity_partners` pi tool (twelfth): budgeted co-occurrence partner reads, name resolution via the existing node lookup, legible 404s, MCP-visible with no second registry.
 * Backup note: a pre-1.5.0 backup restore reports the new canonical table as missing — same tradeoff migrations 013/014 made.

## [1.4.0] - 2026-12-05

### Added

 * Entity co-occurrence table (`mq_entity_cooccurrence`, migration 014): deterministic unordered-pair counts written at the fact-insert boundary, replay-idempotent, never a ranking input (HSI-022 recall-purity pin).
 * `GET /entity/<id>/partners`: ordered co-occurrence partner list, row+byte budgeted, legible 404.
 * Cold-cache resilience: co-occurrence joins the canonical backup tables (28→29) with a backup→wipe→restore round-trip test.
 * Version tags now follow semver discipline (features are minors).

## [1.3.0] - 2026-12-05

### Added

- Compass artifact (`crates/engine/src/compass.rs`): the standing question
  "what does the brain hold now" materialized as a **deterministic**
  totals-only projection — scope id, fact/node/edge/source/symbol counts, the
  unvalidated and stale counts, the pending-review queue by kind, and the
  release-notes status — refreshed by a **delta watermark** on
  `mq_facts.updated_at`. An unchanged watermark serves the artifact
  byte-identically and writes nothing; a memory written after the watermark
  enters the next delta.
- Compass degradation is named, never silent: `no_baseline_artifact`,
  `structured_doc_unreadable`, `forced_refresh` (`/summary?compass=full`),
  `schema_version_changed` and `artifact_expired` (`[compass]
  max_age_seconds`, `0` = delta only). No migration was needed: the artifact
  rides the existing `mq_reader_state` stream.
- `/summary` serves the artifact under an **additive** `compass` key
  (`enabled`, `mode`, `reason`, `refreshed`, `watermark`, `materialized_at`,
  `bytes`, `hash`, `document`); the frozen five-key totals block keeps its
  shape and its byte count.
- Hindsight round 1 adoption (RE doc §9.2 candidates 1–3, HSI-001…008
  RED-first): a token budget spent in rank order with `truncated` and a
  floor-of-one answer, the same budget over the provenance map, and
  `cap_per_source` before RRF fusion (default `0`, disabled until our own arm
  distribution is measured). The three keys are documented in `docs/install.md`
  §11.
- Hindsight round 2 adoption (§9.2 candidates 5–6, HSI-011…015 RED-first): a
  per-item write validator at the batch boundary — one index-tagged verdict per
  item, a verdict list that does not map one-to-one onto the items is a `400`
  with **zero** writes, and an intra-batch reference is re-pointed at the item
  it named or dropped, never at a neighbour by position — plus a cold
  invalidation archive (migration 013) with lossless revert.
- Five-document reverse-engineering register under `docs/research/`
  (Graphiti, Engram, Mnemosyne, Hindsight, claude-mem) with the adoption lens
  per candidate and a frozen won't-adopt list.
- Engram-independence roadmap: the daemon runs from its own store and only
  reads Engram through its public HTTP API; promotion into facts stays a human
  verdict (`quipu_review`), so losing Engram degrades evidence, never the graph.

### Changed

- First green CI: the workspace suite, the TypeScript suite and
  `clippy -D warnings` run on Node 24 action versions.
- Eleven project policies frozen in `docs/plan.md` §10 — among them
  human-curated-only bridge authorship, byte budgets on every reading surface,
  and zero-warnings discipline enforced by CI.
- `/summary` remains a read that accrues usage: the compass refresh writes only
  its own bookkeeping row, and the artifact's bytes are counted by the same
  D28-P5 rule as the rest of the payload.

### Fixed

- The cold archive's revert path is lossless for evidence rows and access
  history; bridge edges are untouched by both directions because `quipu_link`
  is their only author.

## [1.2.0] - 2026-12-03

### Added

- Usage counters (migration 011 `mq_usage`): every reading endpoint accrues
  `calls` and `bytes_served` per scope, reported by `/summary` and `/status`
  with a label that says "served", never "saved".
- Post-commit hook (`crates/engine/src/hook.rs` + `mnemora hook commit`): the
  paths one commit changed, the symbols indexed under them, the bridge edges
  that touch those symbols, and one typed `fact_revalidation` candidate per
  affected fact. Explicit invocation only — nothing watches the filesystem.
- Observability (migration 009 `mq_metric_events`): persisted metric events,
  `/metrics?since=` aggregates, and `mnemora doctor` with its `changelog_parse`
  row among nine checks.
- Log rotation for `~/.mnemora/mnemora.log`, `pnpm`-only policy for the
  extension (a `preinstall` guard rejects npm and yarn), `docs/RUNBOOK.md`,
  `mnemora backup` / `mnemora restore`, `--bind` scope selection,
  `scope_origin` on `/status`, and Engram promote with its fail-closed binding
  check.
- First formal GitHub release with the published binary and its SHA-256.

### Changed

- Release-notes ingestion (round `release-notes-ingestion`): root-level
  `CHANGELOG*.md` / `RELEASES` parsing into `mq_source_versions` provenance
  rows (migration 012) and the `version_drift` coupling against adopted
  library versions.

## [1.0.0] - 2026-12-01

### Added

- Initial release: the SQLite store with versioned migrations and the
  single-writer `BEGIN IMMEDIATE` discipline (D18), the canonical scope
  resolver (D10), the freshness/lifecycle substrate (D25), the curated
  knowledge builder with deterministic entity resolution (D8/D9), the code
  graph with tree-sitter language packs (D13/D14), manifest and git
  attribution (D26/D17), the read-only Engram reader (D15), retrieval with
  FTS5 + graph expansion + RRF + ACT-R salience (D8/D12/D28), the Context7
  docs reader (D26), and the local daemon serving the frozen endpoint map.
- The eleven `quipu_*` tools over one HTTP API: `quipu_brief`,
  `quipu_capture`, `quipu_link`, `quipu_search`, `quipu_graph_query`,
  `quipu_trace`, `quipu_review`, `quipu_code_map`, `quipu_sync`,
  `quipu_status`, `quipu_lifecycle` — as a native pi extension and as an MCP
  stdio server (`mnemora-quipu-mcp`), both talking to the same daemon.
