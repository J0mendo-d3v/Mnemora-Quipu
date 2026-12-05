# v1.5.0 — usage counters for entity-partners + quipu_entity_partners tool

Status: in flight · Registered 2026-12-05 on top of `1a2eb5f` (v1.4.0 service-deployed, schema 14) · Sources: cooccurrence L2 finding (a/b), v1.1 usage-counters round (mq_usage migration 011)

## Specs

- **S1** (cooccurrence L2(b), 2026-12-05): `/entity/<id>/partners` reads must record usage — the D28-P5 measurement discipline is transversal (every reading surface counts). The finding: `mq_usage.kind` is a closed CHECK list (migration 011), so a new read kind needs either a CHECK-table rebuild (kind-free or widened) — decide by real cost, not preference.
- **S2** (cooccurrence T2 tail): the pi extension exposes `quipu_entity_partners` — the agent in-session can ask "who co-occurs with X" (symbol or node id input; budgeted response; 404-shaped legible failures; the D28-P3 surface-minimal shape of the other 11 tools).
- **S3** (usage-counters round discipline, v1.1): fail-open counting (a failed counter write NEVER breaks the read), calls + bytes_served per scope, and /status|quipu_status show them.
- **S4** (frozen): D8 (no new inference — the count is a deterministic row), D28-P5 (budgets respected), PRESERVE whole suites.
- **S5** (version discipline, this session): the round cuts as v1.5.0 — CHANGELOG block, Cargo workspace version bump, service redeploy after merge.

## Tasks

- **T1** [S1,S3,S4] — route: writer — commit: (pending) — migration 015: usage-kind freedom. Decide and implement the honest form: EITHER a new `mq_usage_v2`-style free-form kind table with cutover (keeping 011 rows intact, no destructive rewrite — the PR #1 confidence-CHECK lesson), OR widen the CHECK list with the new kinds. Whichever, the counters for entity-partners reads must count calls+bytes per scope, fail-open, and /status shows them. Tests RED-first: partners read increments counters; a counter-write failure does not break the read (fail-open pin); /status|summary surface the new kind.
- **T2** [S2,S4] — route: writer — commit: (pending) — tools surface: `quipu_entity_partners` in tools.js — input entity (id or name), returns budgeted partner list (the /entity payload shape); offline/status-error semantics per f47f69b (own message, never offline prefix on non-transport); tests RED-first in main.test.mjs with the mocked host: happy path payload, 404 legible, budget respect.
- **T3** [S5] — route: parent — commit: (pending) — CHANGELOG 1.5.0 block + Cargo version bump + tag + release + systemd redeploy (the pattern proven this session).

## Log

- **L1** (2026-12-05): user «vamos por mejoras 1 y 2, todo esto entra a una nueva versión» — both improvements registered as v1.5.0. Service already runs v1.4.0/schema 14 after this session's restart+migration.
