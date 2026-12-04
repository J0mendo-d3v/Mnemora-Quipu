# mne-pattern-candidates — Mnemosyne-derived backlog candidates (S2 input → user-approved)

Source: `docs/research/MNEMORA_QUIPU_MNEMOSYNE_REVERSE_ENGINEERING.md` (§8 patterns, §10 tests MNE-001…018). Meta-rule S2 honored: patterns are RECOMMENDATIONS; this round REGISTERS the three the user approved landing in the backlog, with their required tests — it does NOT implement them (implementation = separate user authorization per candidate).

## Specs

User quotes are verbatim (typos preserved).

- **S1** — «si vamos¡¡¡» approving: «aterrice alguno de los tres en el backlog con su prueba exigible» for the three proposed: (1) admission gate contra ruido FTS5, (2) outbox durable para trabajo de red (Context7), (3) docs CI-verified (RUNBOOK §8 vs código).
- **S2** — Candidate 1 (admission gate, MNE §4.2/§8.4): before ranking accepts an FTS-only candidate, it must clear an explicit relevance floor — adapted to our no-embedding design honestly: since Mnemora has no vector axis, the gate is lexical-only (floor on trigram rank AND a multi-word coverage condition, both config-driven, kill-switchable via env/config, graded NOT binary — report form to freeze at implementation design). Required test (MNE-008 analog): a candidate matching one word only, below floor → NOT returned; a strong multi-word hit → returned unchanged. Must not regress the P2 keyword-bag fix (bea575c).
- **S3** — Candidate 2 (durable network-job outbox, MNE §5.6/§8.10): Context7 `evidence_fetch` jobs (PA3: enqueued in-tx, run post-commit) must survive daemon restart and drain automatically — probe first what already holds (SQLite rows are durable; the gap to verify: does anything drain the queue without a manual `POST /jobs/run`?). Required test (MNE-015 analog): simulate drop after enqueue, before execution → after restart the job still exists and executes; a refused fetch retries on the next drain, no duplicate execution (idempotency key per job).
- **S4** — Candidate 3 (docs drift verifier, MNE §7.3/§8.12/§10 MNE-018): an automated check that parses docs/RUNBOOK.md §8's hook claims against the shipped CLI (`--help` output, flags, summary line format, honesty notes) and FAILS when they diverge, passes when updated. Minimum form: a tools-suite test reading the real `hook` help text + docs §8 (no doc generation pipeline — that is a larger candidate, not this one).

## Tasks

| ID | Linked | Content | Commit |
| --- | --- | --- | --- |
| B1 | S1 | Register the three candidates in docs/plan.md §9 (backlog) with scope pins + required tests, citing the RE doc sections; terse plan.md style | (pending) |

Backlog implementations (NOT authorized yet, each = its own future round when the user calls it): P-gate (S2), P-outbox (S3), P-docverifier (S4).

## Log

- **L1** — Round origin: user asked «que nos enseña nuestra ultima ing. inversa»; parent synthesized the Mnemosyne RE doc (12 patrones citables, 18 tests exigibles) and proposed landing three in the backlog with their tests (admission gate, durable outbox, docs CI-verified). User: «si vamos¡¡¡».
- **L2** — Scope boundary: registration only (B1). No code changes; P-gate/P-outbox/P-docverifier stay backlog implementation candidates, each needing the user's go + a test-first writer round of its own.
