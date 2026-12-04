# hygiene-round — short round: coalescing, docs verifier, status copy, §7 symmetry

Approved by user: «empezamos por la corta, despues siguiente, sigues utilizando grep cuando tienes a Mnemora» — short round first (this doc), admission-gate/outbox round second. User feedback is also process law: for exploring what the project's own graph already holds, use quipu_* tools first; raw grep only for string-level detail the graph cannot hold.

## Specs

User quotes verbatim (typos preserved).

- **S1** — «empezamos por la corta»: cross-commit candidate coalescing (flagged at usage-metrics L5). Design frozen here: when `enqueue_commit_candidates` finds an already-pending (unreviewed) candidate with the same (fact_id, symbol qualified_name, bridge relation, candidate kind), it does NOT enqueue a duplicate — it updates that pending candidate's payload: latest commit hash replaces/stamps, `affected_commits` counter increments. A candidate already decided (approved/rejected/dismissed) never coalesces — a new commit after a review enqueues a fresh candidate. Idempotency pin stays: replaying one commit enqueues/updates nothing new. Probe first: live review queue shows 21 pending fact_revalidation candidates (quipu_brief 2026-12-04) — verify which share (fact,symbol,relation) triples to design the payload migration honestly.
- **S2** — docs drift verifier (MNE-018 form): a daemon-suite test reads docs/RUNBOOK.md §8 and the REAL `hook` help text shipped by the binary, asserting the doc's claims match CLI reality (flags `--root`/`--data-dir`, ignored git args, summary-line wording, honesty notes: explicit invocation only / nothing watches the filesystem / merge commits enqueue nothing). Fails on divergence, passes when updated. Docs currently match, so honest verification = mutation check once: invert one assertion temporarily, observe RED, restore. No doc-generation pipeline.
- **S3** — `quipu_status` tool description in tools/typescript/src/tools.js names the new usage section (calls + bytes served per scope), consistent with the shipped /status payload; tools suite must stay 76/76.
- **S4** — `docs/plan.md` §7 pattern-citations gains one line for Mnemosyne symmetry with Graphiti/Engram entries: adopted-pattern candidates registered in §9 (MNE x3), rejected mechanisms listed in RE doc §11 (LLM graph writes, agent attestation, age-only freshness, banks/surfaces as isolation, shared-surface store, LWW sync, SHMR, similarity entity resolution, per-host hooks as our model), citations pointing at the RE doc.
- **S5** — parent git tail: Cargo.lock dependency sync committed with the release (done at round start; recorded here for the log).

## Tasks

| ID | Linked | Content | Commit |
| --- | --- | --- | --- |
| H1 | S1 | Cross-commit coalescing in engine hook (probe payload shapes + live queue triples first) + daemon acceptance tests | (pending) |
| H2 | S2 | docs drift verifier test (crates/daemon/tests/docs_drift.rs) with documented mutation check | (pending) |
| H3 | S3 | tools.js quipu_status description names usage section | (pending) |
| H4 | S4 | plan.md §7 Mnemosyne pattern-citation line | (pending) |

## Log

- **L1** — Round origin: user asked «tenemos oportunidades descubiertas de mejora?»; parent mapped ready/undiscovered/parked; user: «empezamos por la corta, despues siguiente…» — short round now (H1-H4), admission-gate + outbox round next. User process correction: explore via Mnemora (quipu_*) before raw grep; dogfood evidence taken live this round: quipu_search 0 rows for C1-C3 keywords (capture gap — facts never captured for the usage/hooks round), review queue 21 pending fact_revalidation, sync 26h stale.
- **L2** — Capture debt acknowledged: the C+D round shipped without curated facts in the graph. This round the parent captures its own round facts going forward; backfill of the C/D facts is a follow-up candidate, not a task here.
