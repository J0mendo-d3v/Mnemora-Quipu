# v1.5.x — incident ledger: the user registers Quipu's own failures from daily use

Status: in flight · Registered 2026-12-05 on top of `108f9eb` (v1.5.0 deployed, schema 15) · Source: user directive 2026-12-05 — «registre Mnemora de incidentes de su propio workflow, si fallo algo, o algun dato o datos que nos permita al desarrollador de Mnemora mejorar el Producto, ya sea reportarto bug, gaps y otros»

## Specs

- **S1** (user directive, verbatim above): a user of Mnemora (the developer or any other) can record an INCIDENT from their own daily workflow — something failed, something was missing, something was confusing — so the product's developer can improve it. This is NOT telemetry and NOT auto-capture: the human registers it deliberately.
- **S2** (D15 letter): incidents are review-candidates — typed, queued, never auto-actioned. The developer (queue owner) decides what becomes a bug report, a backlog item, or a dismissal.
- **S3** (D27-PA3/D20): zero network in tx; redaction gate applies (no secrets, no private paths beyond what the user explicitly types); storage is local rows in the user's own Quipu instance.
- **S4** (D28-P3 minimal surface): one CLI command + one tool, nothing more — the entry point must be faster than the frustration that caused it: `mnemora incident "text" [--category bug|gap|confusion|perf]` and `quipu_incident` for in-session capture (the agent files what the human says, with the session context the CLI lacks).
- **S5** (round scope): incidents live in the general review queue with their own kind; export to a GitHub issue is explicitly OUT of this round (the ledger first — distribution is a later decision with its own round).

## Tasks

- **T1** [S1,S2,S3] — route: writer — commit: (pending) — engine + migration 016: `mq_incidents(id, scope_id, category, text, context_json, created_at, status open|triaged|resolved|dismissed)` — a first-class table (not a review_candidates reuse: incidents are product feedback about Quipu, orthogonal to graph facts; the review queue integration is a VIEW over open incidents counted in /summary as pending_reviews_by_kind['incident']). Redaction gate on insert (same strip rules as capture). Tests RED-first: insert, category validation, redaction strips, queue counting, status transitions only via explicit command.
- **T2** [S4] — route: writer — commit: (pending) — CLI `mnemora incident "text" [--category] [--list] [--resolve id|--dismiss id]` (list prints open incidents with ids and categories; resolve/dismiss close them; no network anywhere). Tests: CLI acceptance in the daemon test crate pattern.
- **T3** [S4] — route: writer — commit: (pending) — pi tool `quipu_incident` (thirteenth): the agent registers what the human reports mid-session, attaching context the CLI cannot see (the tool that failed, the query that returned 0 rows) as context_json — still HUMAN-triggered: the agent only files what the human asks, D15-safe. Tests RED-first with mocked host.
- **T4** [S2] — route: writer — commit: (pending) — /summary + quipu_brief surface `incidents_open` count by category; docs/install.md new section (the incident workflow: record → triage → resolve); plan.md §9 stamps the round; CHANGELOG 1.5.x block.

## Log

- **L1** (2026-12-05): user clarified the intent — first-party incident registration (own workflow, deliberate, human-filed), NOT third-party telemetry and NOT auto-capture; export-to-Github explicitly deferred (S5). Rationale from the parent: the three capture modes now distinct — curated facts (capture), code-driven revalidation (hook), product incidents (this round).
- **L2** (2026-12-05): user anchored the model — «algo parecido a lo que hace gentle-shell». The pattern is Gentle-AI's provider-defect-report skill: explicit consent envelope (report/continue/stop) → privacy-scrub (paths, argv, env, secrets, diffs excluded) → definitive duplicate lookup across open+closed issues → create only when no equivalent exists → occurrence comment when the fix is published but not installed → published-fix evidence discipline (never "source checkout"). CONSEQUENCE for T4: when the export round eventually ships, it adopts this EXACT discipline (consent-first, privacy-scrub, definitive-lookup-before-create, one occurrence comment) — the incident ledger rows this round lands are the local, consent-free prerequisite half (register+triage local, never mutate GitHub without the explicit user go in a future round).
