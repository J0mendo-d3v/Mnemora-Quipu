# Engram independence roadmap — staged replacement of the Engram binding by native Quipu sources

Status: registered, not scheduled · Registered 2026-12-04 on top of v1 shipped (`39090a7`) · Decision registry unchanged (D1–D28; D8/D15/D28-P5 are the binding constraints here) · Design map: `docs/plan.md`

Engram is a source, not a foundation: the engine stores facts, evidence and provenance itself, and today only the
*reader* (`GET /search`, `/observations/{id}`) and the *binding writer* (`mnemora bind-scope`) speak Engram. This
doc stages the removal of that dependency as five separable units, each gated on evidence instead of a date.

## Specs

User quotes are verbatim (typos preserved). Frozen decisions are cited, not restated.

- **S1** — user, 2026-12-04: «podemos mejorar nuestro producto, porque considero que llegara un momento en que Engram no sea nesesario para nosotros y tengamos que reemplazarlo» → independence is a real target, sequenced by evidence.
- **S2** — binding decision (frozen 2026-12-03, dogfood session): the only writer of `mq_scope_bindings` stays the human-curated CLI (`mnemora bind-scope`); no auto-rules, no canonical self-binding (D15 letter, `docs/plan.md` §10).
- **S3** — passive-capture deferral, user 2026-12-04: O1 = defer without code — the hookup waits for a producer; native capture (`agent_end` → `## Key Learnings`) is the likely destination (v1.1-global S15).
- **S4** — D8 (frozen): zero ML / zero embeddings at runtime — any replacement source is deterministic (FTS5 + graph RRF + deterministic resolution).
- **S5** — D28-P5 (frozen): byte budgets are transversal — native sources obey the same config-driven budgets and the same per-tool budget tests.

## Deferral law

Registration here is a route, not a schedule. Two rules bind every task below:

1. **No T# may be delegated while its named trigger has not fired.** "It would be nice to start" is not a trigger; observed evidence is.
2. **Each task names its mechanical trigger.** T1 → the first scheme change that needs a non-Engram source version; T2 → the O1 deferral's trigger (a native capture producer is designed — today none exists in pi 1.7.0); T3 → an Engram-binding pain point observed in dogfood (a fail-closed incident, or a source Engram cannot represent), never a date; T4/T5 → before any T1–T3 work lands, so the escape criterion exists before migration starts.

**L3 (2026-12-05, user decision, supersedes and hardens the above):** replacement is NOT convenient yet. The bar rises: before any T# executes, the route requires (a) a COMPLETE requirements inventory (everything Engram provides today to the host agent, mapped capability-by-capability to its replacement, so that the host — pi — cannot tell the difference), (b) a full migration plan for that inventory, and (c) the replacement solution to be demonstrably MORE robust than Engram, not an equal swap. Until (a)–(c) exist as approved artifacts, all T# stay locked regardless of any single-task trigger firing; T2's “producer designed” was downgraded to “producer SPECIFIED only” (the Key Learnings extraction spec exists; no host-transparent capture design exists yet).

## Tasks

Format: `T# [linked S#] — route: writer — commit: (pending)`. Every unit is test-first (RED observed before implementation) and uncommitted until the parent decides git.

- **T1** [S3,S4] — route: writer — commit: (pending) — `source_type` driver registry. `mq_sources.source_type` is already a per-scope TEXT with frozen literals (`context7`, `changelog`, `note`) and `mq_source_versions`/`mq_facts` already carry provenance; what is missing is a deterministic registry that makes `engram` ONE driver among native ones instead of a special case in the reader. Engine + docs. Trigger: first schema change needing a non-Engram source version.
- **T2** [S3] — route: writer — commit: (pending) — native passive capture. `agent_end` extracts `## Key Learnings` in the pi extension → `POST /capture` fire-and-forget, offline-safe, dedup by content hash (the daemon already dedups). Unblocks today's O1 deferral without touching gentle-engram. Trigger: a native capture producer is designed (none in pi 1.7.0 today).
- **T3** [S1,S2] — route: writer — commit: (pending) — binding migration path. `bind-scope` gains a native source binding (scope ↔ "this repo's own native sources") keeping the human-curated letter of D15; the Engram binding becomes optional and deletable. Trigger: an Engram-binding pain point observed in dogfood.
- **T4** [S4,S5] — route: writer — commit: (pending) — escape criterion. Measurable done-per-stage: `doctor` gains an Engram-dependency check that reports which stages completed so far (today `dependency_check("engram", …)` reports reachability only, never progress) — and zero regression on the existing suites per stage. Trigger: must exist before T1–T3 work lands.
- **T5** [S1] — route: writer — commit: (pending) — docs: `docs/install.md` §10 second-brain sources describes the staged route as a reader-agnostic contract, and `docs/plan.md` §10 policy appendix gains the independence route reference. Trigger: must land with T4, before migration starts.

## Log

- **L1** — 2026-12-04: user directive verbatim (S1). User also: «eso debe hacerse en futuras versiones de Mnemora, justamente con una evolucion justificada» — parent decision today is **registration only**: roadmap doc now, per-stage delegation later, stages execute in future versions when their trigger fires. Precedent noted: the RE doc already treats Engram as a contrast design, not a boundary.
- **L2** — Deferral law added at human request after drafting: triggers are mechanical and evidence-based, so no stage can be launched on enthusiasm. Evidence gathered while drafting: `dependency_check("engram", …)` in `crates/daemon/src/api.rs` is reachability-only (T4 gap), no `agent_end` hook exists in `tools/typescript/src/main.js` (T2 producer absent), `source_type` literals are hard-coded per feature (T1 gap).
- **L4** — 2026-12-05: **L3(a) landed** as `docs/engram-inventory.md` — the complete host-transparent requirements inventory: 24 Engram capabilities mapped capability-by-capability (7 `COVERED`, 7 `PARTIAL`, 8 `GAP`, 1 `GAP-INTENTIONAL` for delete, 1 `OUT-OF-SURFACE` for sync), 16 gap contracts with effort tiers (S5/M8/L3) each naming the subsystem it rides, an honesty section naming where Engram is genuinely better today (`topic_key` evolution, host session embedding, shipped redaction/passive/prompt capture, chronology + cross-scope recall), and the **L3(b) migration-plan skeleton** — a gate plus 6 prerequisite-ordered replacement stages (write-boundary essentials → session substrate → topic identity → judgement+context → passive capture → breadth), evidence-triggered per the deferral law, with T4's escape criterion as the per-stage done signal (`doctor` reporting row states, one named parity test per row). Finding recorded there: the host-visible absences are capture, context/session and claim identity, so T1/T3 are not on the host-transparency critical path. **T# remain LOCKED until the user approves the inventory AND the plan**; also pending that approval: the capability-parity-vs-tool-name-parity reading (`docs/engram-inventory.md` §6.5) and the E14 intentional-delete waiver.
- **L5** — 2026-12-05, user decisions on the inventory: (1) **parity reading APPROVED as capability/intent parity** — pi must not notice a functional difference; literal mem_* tool-name parity with shim stages is explicitly rejected (D28-P3 governs surface minimality). (2) **E14 delete stays OPEN**, and the user's exact point governs the route: «tenemos el diseño de nuestro reemplazo a engram?? sin el diseño explícito, no podemos hacer el reemplazo» — the L3(b) skeleton is INSUFFICIENT. Unlocking any T# now requires an explicit full **replacement design document** (capability contracts per parity row, storage/session substrate, host-transparent capture pipeline, topic identity, escape criterion) as an approved artifact — the L3(c) completion. Until that design doc exists AND is approved, all T# remain locked regardless of any trigger. (3) The inventory stands as the capability map feeding that design. (4) Seq3 wiki proceeds independently (web/wiki neither captures nor reads Engram).
