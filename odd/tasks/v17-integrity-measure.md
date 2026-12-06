# v1.7.0 — extractor versioning + retrieval gold set + per-tool telemetry remainder

Status: in flight · Registered 2026-12-06 on top of `625a6fb` (v1.6.0, schema 17) · Source: docs/review/MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md (Mejoras 15, 16) + docs/review/MNEMORA_QUIPU_ADENDA_MEJORAS_CORROBORADAS.md (Mejora 24), audited by explorer mxbzu0id-7-uznh (the docs date from snapshot 1.5.1; diagnosis verified against the tree)

## Specs

- **S1** (user 2026-12-06: «vamos con la recomendación primero y después con la apuesta grande»): this round is the recommendation — Mejoras 24 + 16 + the remainder of 15; the big bet (Mejoras 1+18, reference resolution) is the NEXT round.
- **S2** (Mejora 24, verified gap: `005_code_graph.sql` mq_files has no parser/grammar version): every indexed file records the extractor identity that produced its symbols (`parser_id`, `grammar_revision`, `extractor_version`); a change in the running extractor identity marks the file stale and the next sync re-parses it even when its content hash is unchanged.
- **S3** (Mejora 16, verified gap: no gold-set corpus): a frozen, versioned retrieval corpus (queries → expected fact/symbol ids) in the test tree, a runner that computes Recall@K and MRR deterministically, and ablation switches (FTS-only / graph-only / fused) — pure tests, never a runtime ranking change (D8; the corpus measures, it does not tune).
- **S4** (Mejora 15 remainder, verified partial: `usage.rs` has per-endpoint calls+bytes): add per-tool latency (p50/p95 over the existing metrics series) and the `partial`/`truncated` reason count per endpoint; agent ROLE is out of scope (the daemon cannot observe it honestly — no claim without evidence).
- **S5** (frozen): D8/D9 (no learning, no reasoning), D28-P5 budgets, additive keys only on /summary and /status (existing pins byte-green), PRESERVE whole suites.

## Tasks

- **T1** [S2,S5] — writer — migration 018: extractor identity columns on mq_files + the engine-side current identity constant per language pack; invalidation rule in sync (identity mismatch ⇒ re-parse); tests RED-first: unchanged content + changed identity ⇒ re-parsed; unchanged both ⇒ skipped (warm-sync stat gate preserved); identity visible per file.
- **T2** [S3,S5] — writer — gold-set corpus + runner + ablations (tests/eval area); a doc section explaining how to extend the corpus; the runner prints Recall@K/MRR per mode; tests: runner determinism (same corpus → same numbers), ablation modes produce distinct pinned outputs.
- **T3** [S4,S5] — writer — latency percentiles + truncation-reason counts surfaced additively on /status; tests RED-first; existing usage pins green.
- **T4** — parent — CHANGELOG 1.7.0, version bump, tag, release, service redeploy.

## Log

- **L1** (2026-12-06): user approved the audit's recommendation order; docs registered under docs/review/ with the explorer's caveats (snapshot 1.5.1, future date, the 014≠co-change and 017≠JIT distinctions).
