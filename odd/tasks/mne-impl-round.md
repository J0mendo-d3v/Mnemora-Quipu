# mne-impl-round — P-gate (admission gate) + P-outbox (durable network jobs)

Approved by user: «continua¡¡¡» after the short hygiene round. Source: Mnemosyne RE doc §8 items 4/10 + tests MNE-008/MNE-015 (registered in docs/plan.md §9 at efb7746).

## Specs

- **S1 (P-gate)** — Lexical admission gate BEFORE RRF fusion, adapted honestly to the no-embeddings design: a candidate whose FTS5 match is BELOW a lexical floor AND fails multi-word coverage is dropped before fusion. Config-driven thresholds in ~/.mnemora/config (floor + min_coverage), kill-switchable (config/env), graded not binary where possible. MUST NOT regress the P2 keyword-bag fix (bea575c): existing retrieval tests + the P2 dogfood queries must pass unchanged; single-word queries that fully match one fact keyword must still surface (coverage condition respects single-term queries — probe the exact trigram+bag semantics first, freeze the gate shape in tests before implementing).
- **S2 (P-outbox)** — evidence_fetch jobs (PA3: enqueued in-tx, executed post-commit via /jobs/run) survive daemon restart and drain automatically without a manual POST /jobs/run. Probe first what already holds (rows are SQLite-durable; the gap to verify: does anything call run_next_job on service startup or after sync?). Minimal design freeze: on daemon start (after /health is live), the daemon drains the pending job queue once (bounded, offline-safe, never inside a write tx); a refused fetch stays queued for the next drain or manual run; no duplicate execution (PA3 job claim state must exist or be added with evidence). Reuse Mnemosyne's outbox shape from RE §8 item 10: the row is durable at COMMIT, the network call is outside.
- **S3** — Tests required by the registered backlog entry: MNE-008 analog (single-word below-floor hit NOT returned; strong multi-word hit unchanged; P2 query set unchanged), MNE-015 analog (drop after enqueue before execution → restart → job executes once; refused fetch retries next drain; idempotency per job). Both suites RED→GREEN→PRESERVE.

## Tasks

| ID | Linked | Content | Commit |
| --- | --- | --- | --- |
| P1 | S1 | admission gate: engine retrieval + config + tests (probe bag semantics, freeze shape, RED→GREEN, guard P2 set) | (pending) |
| P2 | S2 | durable drain: daemon startup drain + claim/idempotency + acceptance tests (restart mid-queue) | (pending) |
| P3 | S1+S2 | docs: install.md config keys + RUNBOOK ops line (drain behavior) | (pending) |

## Log

- **L1** — Round origin: user «continua¡¡¡» approving the two MNE implementation candidates after the short round closed (0291f20). Registration doc: odd/tasks/mne-pattern-candidates.md (S2/S3 there = the registered specs; this doc's S1/S2 are the implementation freezes).
- **L2** — Concurrency plan: P1 (engine retrieval) and P2 (daemon startup/jobs) touch DISJOINT surfaces (engine/query.rs+config vs daemon main/pipeline) → parallel writers allowed; P3 after both.
