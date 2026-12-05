# Mnemora-Quipu — Design Plan v1

Graph-based second brain for the pi-agent harness (Gentle Shell). Hard constraint: **must not modify Engram or gentle-shell** — consumer/provider relationship only. Task registry: `odd/tasks/plan-v1.md` (spec quotes verbatim).

## 1. Objective (S1)

Two synergistic graphs — knowledge + code — joined by a bridge table, persistent via own SQLite engine, exposing curated capture and retrieval to the agent through a native pi extension, with full provenance and freshness traceability. Engram remains the episodic/memory owner; Mnemora covers exactly what Engram does not do (G1–G9 coverage map: entities, typed relations, bitemporal facts, deterministic entity resolution, code graph, structural queries, episode→knowledge linking, real scopes).

## 2. Decision registry D1–D28 (authoritative; rationale + quotes in `odd/tasks/plan-v1.md` §Specs and project memory)

| ID | Decision |
|---|---|
| D1/D18 | Rust core as **local daemon** (Engram pattern: run/ps/stop/logs) + HTTP API; TS bridge = **native pi extension** + MCP stdio both talking to the same daemon; rusqlite, WAL, `BEGIN IMMEDIATE`, single serialized write path; Rayon-parallel analysis + single commit queue; gitoxide for git attribution |
| D2 | v1 use cases: agent context recap · repo/code map · accumulated learning (= curated accumulation, never learned policies) |
| D3 | Own `mnemora.db`; never open/share Engram tables; Engram read only via public HTTP API; standalone-capable |
| D4/D16 | **Two graphs + bridge table**; bridge vocabulary frozen v1: `justifies / affects / implemented_as / observed_in` |
| D5 | Real scopes day 0 (`owner_user_id, visibility_policy, sync_policy`); scope ≠ authorization |
| D6 | First cycle = contracts + schema v0 (tests frozen before engine writes) |
| D7a | Framework refs v1 = **Graphiti + Engram**; KAG → backlog; point-patterns from other verified sources allowed iff D8-compatible + source-cited (below) |
| D8 | **No machine learning** anywhere; no embeddings; retrieval = FTS5 + graph traversal + RRF; entity resolution 100% deterministic (ambiguity → pending human); ranking params are compile-time constants (D24) |
| D9 | **Curated capture** by the agent + deterministic parsers; no internal LLM pipelines; integration mechanics copied from gentle-engram (native `pi.registerTool` + session hooks) and improved |
| D10 | Scope identity = canonical resolver (config → git → fail-closed; worktrees share identity) |
| D11 | Review queue v1 = candidates table + tools only |
| D12 | ACT-R decay/reinforcement ranking in v1 — recorded-axis only, never mutates `valid_*`; α fixed |
| D13 | Code graph = full symbols multi-language; deferred resolution (`unresolved_refs`); **rename-tolerant identity** (qualified_name + content-hash lineage); on-demand sync + fileDrift staleness; caps 10k nodes / 50k edges / traversal 1000; filesystem-first change detection (never `git status`) |
| D14 | Language pack v1 = TS/JS/TSX (anchor) + Rust + Go + Python + C/C++/Java/C#/Ruby/PHP; language-agnostic core + lazy grammar packs; 34-language catalog = long-term goal |
| D15 | Engram binding table (`engram.project ↔ scope_id`); fail-closed on mismatch/ambiguity |
| D17 | Git axis S1 in v1 (attribution delta: `last_commit`/`commit_count` one-pass; blame-lite on demand); S2/S3 backlog |
| D19/D21/D23 | TUI: tool chrome (per-call data only) + summary widget (totals only) injected by our package via `setWidget`/`setStatus`; interactive panel (`ui.custom`); **visual pass deferred** — interaction contract frozen |
| D20 | Durable layout: extension as independent pi-package in user `settings.json`; daemon+data in `~/.mnemora/` + `~/.local/bin/mnemora`; nothing inside harness-owned trees |
| D24 | Spec-audit resolutions: chrome/per-call vs widget/totals boundary (H1); `mq_episode_refs` table (H2); `quipu_link` sole bridge author (H3) |
| D25 | Freshness mechanism: code_drift / evidence_orphan / declared_expiry (+ version_drift from D26); in-transaction propagation; **freshness ≠ salience axiom**; no auto-delete; tests T1–T5; evidence chain shipped as U4 (refs → review candidates, `4c23f76`/`988d1d9`) |
| D26 | Context7 **native HTTP** reader; version pinning (requested+servida, mismatch banner); manifests 4+C-family; auto re-fetch on bump (post-commit job); full-topic cache; egress default-ON + toggle; payload = library+topic only |
| D28 | **Token economy axiom**: progressive disclosure everywhere; no raw-content injection (references over copies); minimal tool surface; cost-ordered retrieval with sufficiency early-stop; config budgets; TUI one-fact-one-surface |
| D27 | Process-audit fixes: post-commit evidence jobs (never network in tx); sync = full external evidence sync; access_log+occurrence split; typed review kinds; daemon port 7461/pidfile/health; shutdown cleanup; capture-time staleness check; one-pass S1 |

## 3. Runtime architecture

```text
~/.mnemora/data/mnemora.db          (own SQLite, WAL, 1-writer discipline)
~/.local/bin/mnemora daemon          (ps/stop/logs; port 7461 default; pidfile; /health)
        │ HTTP API  ← extension TS (pi tools + hooks)   and   ← MCP stdio (external agents)
        ├── graph core: knowledge graph + code graph + bridge (D4)
        ├── ingestion: curated capture + deterministic parsers (tree-sitter packs, manifests, git S1, Engram refs F4, Context7 F7)
        ├── freshness engine: in-tx propagation (code_drift/version_drift/evidence_orphan/declared_expiry)
        └── retrieval: FTS5 → graph CTE → RRF → ACT-R salience (α constant)
```

Distribution (D20): extension = independent pi-package declared in user `~/.pi/agent/settings.json` `packages`; version pinned at release. Redaction gate pre-write; API keys/secrets only in `~/.mnemora/config`, never in DB.

## 4. Schema v0 (tables; full DDL authored in T1–T3 with tests)

- `mq_schema_migrations`, `mq_scopes` (owner/visibility/sync policies), `mq_scope_bindings`
- Graph: `mq_nodes` (typed, scope-scoped, aliases separate), `mq_edges` (+provenance), `mq_facts` (bitemporal + `lifecycle_state/derived_freshness/expires_at/superseded_by` + `access_count`…split), `mq_fact_evidence` (multi-evidence, roles)
- Sources: `mq_sources`, `mq_source_versions`, `mq_episode_refs` (dual IDs), `mq_libraries`, `mq_library_adoptions`
- Code side: `mq_files` (content_hash, indexed_at, drift), `unresolved_refs` (typed lifecycle), rename-tolerant symbol identity, `mq_bridge` (4-edge vocab)
- Lifecycle: `mq_review_candidates` (typed enum, versioned), `mq_access_log` (≤32 timestamps, coalesced)
- FTS5 external-content tables with **column-scoped triggers** (cited: claude-mem database doc)

## 5. Tools (surface contract; D28-P3 minimal)

`quipu_brief · quipu_capture · quipu_link · quipu_search · quipu_graph_query · quipu_entity_partners · quipu_trace · quipu_review · quipu_code_map · quipu_sync · quipu_status · quipu_lifecycle` — all reading tools preview→IDs first, detail on second call; byte budgets from config; chrome per-call, widget totals (H1).

## 6. Phases (tracked in `odd/tasks/plan-v1.md`)

F1 core store+scopes+freshness tables (T1–T3) · F2 knowledge builder (T4) · F3a-d code graph (T5–T7) · F4 Engram reader (T8) · F5 extension+MCP (T9) · F6 retrieval+trace+budgets (T10) · F7 Context7 (T11) · hardening/release (T12). Acceptance tests frozen: T1–T6 (D25/D26) + budget tests (D28).

## 7. Pattern citations (per D7a)

- **Graphiti RE doc** (`docs/research/MNEMORA_QUIPU_GRAPHITI_REVERSE_ENGINEERING.md`): bitemporality, entity-resolution cascade, conflict classes, staged ingestion/ChangeSet discipline, search profiles, evidence binding.
- **Engram RE doc** (`docs/research/MNEMORA_QUIPU_ENGRAM_REVERSE_ENGINEERING.md`): single-writer SQLite discipline, topic_key/versioning, dedupe+idempotency, canonical project resolution (fail-closed), progressive disclosure context, review relations, consolidation preview+fingerprint.
- **claude-mem** (repo review, session memory): review-only dedup with discriminating-token veto, capture idempotency keys, column-scoped FTS5 triggers, accept-gap-no-replay doctrine, progressive-disclosure tool shape, occurrence_count.
- **codegraph** (repo review, session memory): code node/edge schema shape, `unresolved_refs` lifecycle, fileDrift staleness, result caps, one-pass filesystem reconcile (size/mtime→sha256), RWR ranking (v2 candidate).
- **KAG** (RE doc): deferred entirely to post-v1 backlog (Knowledge Units, multi-index, solver) per D7 — reference preserved in `docs/plan.md` history: adoption criteria parked until v1 running.
- **Mnemosyne RE doc** (`docs/research/MNEMORA_QUIPU_MNEMOSYNE_REVERSE_ENGINEERING.md`): adopted-pattern candidates registered in §9 (admission gate · durable network-job outbox · docs drift verifier, each with its MNE test); rejected mechanisms listed in RE doc §11 (LLM graph writes · collaborative attestation · banks/surfaces as isolation · age-only freshness replacing drift · shared-surface store · LWW sync · SHMR · similarity-based entity resolution · per-host hooks as our distribution model).
- Explicitly rejected: OpenSPG/knext clients, KGWriter, regex logical parser, unsandboxed LLM-code execution, observer-LLM pipeline, vector search, cosine-as-resolution-rule, auto entity merges, communities-as-truth.

## 8. Non-goals v1 (explicit)

No ML/embeddings · no learned parameters · no wiki compiler (curated-pages candidate in backlog) · no git commit-nodes graph (S2/S3 backlog) · no resident watcher daemon · no automatic capture of raw agent traffic · no multiuser sync (Engram owns episodic sync).

## 9. Backlog post-v1

S2/S3 git graph · RWR ranking α=0.25 · KAG knowledge units/multi-index/solver · curated LLM-free wiki compilation (trigger: the approved Engram-replacement design — graph document ingestion + embeddings substrate; NOT the changelog ingestion alone, stopped mid-flight 2026-12-05) · breaking-change watch (label/topic diff) · release-notes ingestion · monorepo duplicate canonicalization (`duplicate_of`) · gentle-pi INTEGRATIONS-card public API enhancement (if upstream publishes one).

**Mnemosyne-derived candidates (RE doc verified, user-approved registration 2026-12-04)**: (1) lexical admission gate before RRF fusion — floor on rank + multi-word coverage, config-driven, kill-switchable, graded not binary (RE doc §8 item 4; test MNE-008: single-word below-floor hit not returned, strong multi-word hit unchanged; must not regress the P2 keyword-bag fix bea575c) · (2) durable network-job outbox — evidence_fetch rows survive restart and drain automatically without manual POST /jobs/run; probe existing PA3 durability first (§8 item 10; test MNE-015: drop after enqueue, restart, job executes; refused fetch retries next drain, idempotency per job) · (3) docs drift verifier — tools-suite test parsing RUNBOOK §8 hook claims against real CLI --help/flags/summary-line, failing on divergence (§8 item 12; test MNE-018: verifier fails when doc lies, passes when updated; NO doc-generation pipeline in this candidate).

**Hindsight-derived candidates (RE doc §9.2, user-approved round 1 on 2026-12-04)**: (1) token budget spent in rank order with `truncated` + floor-of-one · (2) the same budget over the provenance map · (3) `cap_per_source` before RRF fusion (default `0`, disabled until our own distribution is measured) — **closed** in `7de4b5a` (engine, HSI-001…008 RED-first) plus the round close-out unit (the daemon surfaces it: `/search` `tokens`, `/trace` `provenance`, and the three keys documented in install.md §11).

**Hindsight-derived candidates, round 2 (RE doc §9.2 candidates 5+6, user-approved 2026-12-04)**: (5) per-item write-boundary validator — one verdict per batch item, index-tagged, a wrong count is a 400 with zero writes, intra-batch references remapped to the item they named or dropped (engine `knowledge::plan_batch`, `POST /capture` `verdicts[]` + `supersedes_anchor`; HSI-011/012/013 RED-first) · (6) cold invalidation archive with lossless revert — an invalidated fact **moves** (with its evidence rows and access history) into `mq_facts_archive` and comes back whole, bridge edges untouched because `quipu_link` owns them (migration 013, engine `store::archive`, `/review` `action=archive|restore`; HSI-014/015 RED-first) — **closed in this round**; the flow is documented in install.md §4. The two are one insertion point: the validator gates a batched write, the archive keeps "undo" possible for what the verdicts retire.

**Hindsight-derived candidate, round 3 (RE doc §6.6 + §9.2-8 + §11 HSI-018/019, user-approved round `v1.3-dogfood` 2026-12-05)**: (8) the standing question as a **refreshed artifact** — `quipu_brief`'s totals-only scope state materialized as a deterministic projection over a delta watermark on `mq_facts.updated_at` (no schema change: the artifact rides the existing `mq_reader_state` stream — that round added no migration), with an unchanged watermark serving byte-identical bytes, five named full-refresh reasons (`no_baseline_artifact`, `structured_doc_unreadable`, `forced_refresh`, `schema_version_changed`, `artifact_expired`), and the artifact exposed ADDITIVELY at `/summary` under `compass` with `[compass] enabled`/`max_age_seconds` (HSI-018/019 and the S5 "mints no bridge edge" pin RED-first) — **closed in this round**. Not adopted from the same mechanism: the model-written answer (`content`), the `source_query` prompt and the maintenance cron — the projection is deterministic (D8/D9), the refresh is driven by the read itself, and the artifact writes no graph row (D24-H3). The materialized-answer + delta-watermark + named-degradation pattern is what the deferred wiki-compilation candidate (§8) will reuse.

**Hindsight-derived candidate, round 4 (RE doc §3.4 + §9.2-9 + §11 HSI-022 shape, round `cooccurrence-seq4` 2026-12-05)**: (9) the materialized entity co-occurrence table — `mq_entity_cooccurrence(scope_id, node_a, node_b, cooccurrence_count, last_seen_fact_id, updated_at)` with the unordered pair canonicalized `a < b` at insert (UNIQUE identity + a CHECK, so one direction cannot be stored), incremented **once per fact** at the knowledge write boundary (the alias cascade already resolved both node ids, so the derivation is a deterministic function of two stored ids — D8/S2), never per mention and never on a replay (the increment rides the fact **insert**, so an operation-id replay or a content-fingerprint dedupe cannot double-count), and silent for a fact that names fewer than two distinct entities. Reads: `GET /entity/<id>/partners?scope=` ordered by `cooccurrence_count DESC` (ties by partner id), capped at 25 rows and byte-budgeted per D28-P5, with a legible 404 for an id that is not an entity of the scope. Backup/restore holds it (`CANONICAL_TABLES` 28→29, migration 014, round-trip test). **Closed in this round.** The separating rule is the whole point (RE doc §3.4 "nota de honestidad"): co-occurrence is an **exploration** structure — it has a tope (a count), a switch (the table is or is not written) and one place in the code (the store writer), and **no ranking participates**: the S5 pin runs the r1/r2 retrieval queries against a store with the table populated and asserts the page is byte-identical, and `/summary` is untouched. **NOT adopted** from the same mechanism: any ranking participation (the frequency of two entities appearing together must never enter a score, fusion or ordering — the reason the source itself keeps it out of retrieval), presenting the table as a relevance signal in a payload, and the deferred-dump batching of the source's retain orchestrator (our increment rides the fact write instead, so there is no stats accumulator to flush and no window in which the table lies). The trigram/`SequenceMatcher` **entity resolution** machinery of the same source stays **D8-rejected** (candidate 10): our resolution is already deterministic and ambiguity goes to a human, so no similarity threshold is admitted by this unit either.

**v1.5.0 round (user-approved 2026-12-05, «vamos por mejoras 1 y 2, todo esto entra a una nueva versión»; sources: the candidate 9 close-out reading and the usage-counters round of v1.1)**: two follow-ups of the co-occurrence surface, both **closed in this round**.

(a) **usage counters for the partners read** — the D28-P5 measurement discipline is transversal ("every reading surface counts"), but `mq_usage.kind` is a closed CHECK list (migration 011), so a new read kind had no home. Resolution: **migration 015 adds a counter table, it does not rewrite one** — `mq_usage_free` (free-form `kind`, same shape and rules as 011: one upsert row per `(scope, kind)`, `scope_id` FK that never creates a scope, `calls` = served reads, `bytes_served` = measured payload bytes, no "tokens saved", no timestamp, no retention). The seven v1 kinds keep accruing in `mq_usage`, a later kind accrues in `mq_usage_free`, so a `(scope, kind)` pair has exactly one home and the totals stay one number; `GET /entity/<id>/partners` now records `/entity` and both usage payloads list the per-kind breakdown under `usage.kinds`. Widening 011's CHECK was rejected on cost, not taste: SQLite cannot ALTER a CHECK, so it would have meant the twelve-step table rebuild — the destructive shape the PR #1 confidence CHECK paid for. The fail-open pin is unchanged and now covers this kind too (a refused append, and even a dropped counter table, leaves the read byte-identical), and a 404 is not a served read. RED-first: `crates/engine/tests/store_usage.rs` (free-table accrual, union totals, per-kind listing, "a kind the frozen table refuses is storable without a migration") and `crates/daemon/tests/usage.rs` (partners read accrues its own kind, `/status`|`/summary` list it, failed counter leaves the read unchanged).

(b) **`quipu_entity_partners`** (D28-P3 surface-minimal) — the agent in-session can ask "who co-occurs with X": one tool over the existing `/entity/<id>/partners` read, `entity_id` (number) or `entity` (name, resolved through the **same** `/graph/query?query=` node lookup `quipu_graph_query` uses — no second resolution rule is invented), `max_bytes` on the wire as the D28-P5 budget, `truncated` honoured from the daemon's page, and the server's own 404 message for an entity or name this scope never saw. Failure semantics follow the f47f69b discipline: only an unreachable daemon is `offline:`, an answered error keeps its own message (with the `(HTTP <status> <path>)` form appended). Registered through the one `TOOL_SPECS` registry, so the MCP stdio server exposes it with the other eleven without a second list. RED-first: `tools/typescript/tests/main.test.mjs` (page by id + budget on the wire, name resolution, legible 404, offline-vs-own-message) and `tools/typescript/tests/mcp.test.mjs` (visible and callable over MCP).

Not adopted in this round: any ranking participation of the co-occurrence table (candidate 9's separating rule stands), a token/name-resolution endpoint (the graph lookup already answers it), and a config key for the partners budgets (`max_rows`/`max_bytes` stay request parameters, like `/search`'s).

## 10. Project policies (frozen)

Frozen = in force now, not aspirational; each policy cites its decision or commit.

- **pnpm everywhere, never npm or yarn** — user security directive; `tools/typescript` preinstall guard rejects both; encoded in CI since `582fd2f`.
- **Zero ML / zero embeddings at runtime** — retrieval = FTS5 + graph RRF + ACT-R, all deterministic, entity resolution 100% deterministic (D8); embeddings are a roadmap candidate only, with an explicit trigger (>50k facts or cross-repo lexical failure; hash-embedding as a D8-variant candidate) — never a default.
- **Reasoning engine stays out** — no reasoning-engine role in the pipeline (D8, double-locked).
- **Human-curated only** — bridge edges minted solely by `quipu_link` (D4/D16/D24-H3); the review queue never auto-merges; binding management only via `mnemora bind-scope`, never auto-rules (D15 letter). The write boundary refuses a batch whose per-item verdicts do not map one-to-one onto its items (400, zero writes) and re-points no reference at a neighbour by position, and the cold archive is the only way an invalidated fact leaves the hot tables: an explicit, reversible move carrying the fact's evidence and access history, never an automatic deletion (D25).
- **Legible refusals everywhere** — daemon 4xx bodies are written for the caller and the body's error *is* the failure (R2); CLI refusals state path + reason + remedy.
- **Offline semantics live at the edge client** — the `offline:` prefix appears only on transport-down (`f47f69b`); timeouts are not offline; non-2xx bodies speak in their own words, never through the prefix.
- **Byte budgets transversal** — bytes served are a first-class metric on every reading surface (D28-P5).
- **Zero-warnings discipline enforced by CI** — `clippy -D warnings` + `RUSTFLAGS` warnings green (since `582fd2f`); test-suite counts stay inline in docs and move with the suite (docs_drift verifier pattern, §9 candidate 3).
- **Workspace/install confinement** — `mnemora install` writes only user-scope config, never system paths, never sudo; `--check` first; refusals carry the `mv` remedy (`4a63663`).
- **Root `CHANGELOG.md` is ours to dogfood** — deliberately absent until v1.3 cut it (user decision 2026-12-04, landed in round `v1.3-dogfood`), so the release-notes ingestion stage now parses **our own** document on every sync. Its version blocks must stay in the shape `crates/engine/src/changelog.rs` accepts (Keep-a-Changelog `## [x.y.z] - date`, `## [Unreleased]`, `###` sections inside a block): a heading the parser cannot read is a broken note, not a formatting preference, and the dogfood tests (`crates/engine/tests/changelog_drift.rs`, `crates/daemon/tests/pipeline.rs`) pin our own file's blocks.
- **Adoption is never copy-paste** — anything chosen from an outside project is copied, adapted, understood (we analyze how it works), verified against our own behavior, improved where it falls short, and only then made ours (user directive 2026-12-04).

11 policies frozen.
