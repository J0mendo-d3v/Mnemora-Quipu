# Engram capability inventory — the L3(a) host-transparent requirements map

Status: **draft for approval — L3(a) artifact** · Authored 2026-12-05 under the hardened law in
`odd/tasks/engram-independence.md` L3 · No task (T#) is unblocked by this document; approval of this inventory **and**
the L3(b) plan in §4 is the gate · Decision registry unchanged (D1–D28; D8/D15/D24-H3/D25/D28-P5 bind every row)

Two questions decide this file:

1. What does Engram give the host agent (pi, via gentle-engram and its MCP/plugin surface) **today**, capability by
   capability, so that replacing it is invisible to the host?
2. For each capability, why would the Quipu replacement be **more robust** than Engram — not an equal swap (L3-c)?

Sources, all cited by anchor rather than restated:

- `docs/research/MNEMORA_QUIPU_ENGRAM_REVERSE_ENGINEERING.md` (hereafter **RE**) — the material source: §2 storage,
  §3 capture surface, §4 topic evolution, §5 retrieval+context, §6 relations, §7 lifecycle, §8 identity/sessions,
  §9 scopes, §11 sync, §12 MCP/plugins, §17 acceptance tests.
- `odd/tasks/plan-v1.md` §Specs — what Quipu committed to (S3/D8 no ML, S12/D9 curated copy, S13/D24-H3 sole bridge
  author, S16/D28 token economy).
- Quipu code anchors by path:line, verified in this working tree at `b009a11`.

## 1. How to read this

**Host-transparent** means: an agent driving pi can perform the same memory action and observe the same outcome. It
does **not** mean identical tool names — `quipu_*` names are a D28-P3 minimal-surface decision, and `mem_*` names are
Engram's own 27-tool inventory (RE §12.1). See §6 for this interpretation as an item to approve explicitly.

**Status values**

| value | meaning |
| --- | --- |
| `COVERED` | today's Quipu answers the same host intent with the same observable result (names may differ) |
| `PARTIAL` | the intent is answerable but a host-visible part of the contract is missing |
| `GAP` | the host intent has no Quipu path |
| `GAP-INTENTIONAL` | no Quipu path **by design**; the refusal is the robustness delta, and it must still be a named answer |
| `OUT-OF-SURFACE` | Engram capability the host agent cannot reach through its memory surface today; recorded, does not gate L3(a) |

**The L3-c bar (delta column).** "More robust" is falsifiable only if it names a property the host can test: a refusal
instead of a silent write, a deterministic identity instead of a window, a byte budget instead of a dump, a human
verdict instead of an inference. A row whose delta would read "same but in Rust" is not a delta and is called a GAP
instead.

**Effort tiers** (used in §3): **S** = one focused unit on an existing path, no migration; **M** = one migration plus
one engine path plus tests; **L** = a new subsystem or several units, crossing a frozen decision's letter.

**One honesty rule.** A row is `COVERED` only if the host's observable behaviour is equal. Where Engram is genuinely
better, the row says so (§5) instead of rounding it up.

## 2. The inventory

Columns: capability · Engram mechanism (RE anchor) · Quipu today (anchor) · status · the contract a host-transparent
replacement must provide · robustness delta vs Engram (L3-c bar).

| ID | Capability | Engram mechanism (RE) | Quipu today (anchor) | Status | Host-transparent contract | Robustness delta (L3-c) |
| --- | --- | --- | --- | --- | --- | --- |
| E1 | Explicit curated save | `mem_save`: resolves project+session, normalizes type/scope, proposes `topic_key`, best-effort prompt attach, returns related/conflicting candidates (§3.2) | `quipu_capture` → `POST /capture` → `knowledge::capture_fact` (`tools/typescript/src/tools.js:106`, `crates/daemon/src/api.rs:1650`); Why/Where + evidence refs; typed `ConflictClass` answer (`crates/engine/src/knowledge.rs:460`) | `COVERED` | one call stores one curated claim with its Why/Where and evidence, and answers a typed conflict class + fact id | batch boundary refuses a non-one-to-one verdict map (400, zero writes) and conflict classes are computed deterministically in the same transaction — no model, no best-effort step |
| E2 | Passive capture | `mem_capture_passive`: agent marks `## Key Learnings:` / `## Aprendizajes:`, bullets above length/word thresholds become `passive` observations (§3.4) | none — the extension registers `session_start`, `before_agent_start`, `session_shutdown` only (`tools/typescript/src/main.js:126-158`) | `GAP` | a marked-section extractor runs at session end, offline-safe, idempotent per section | extraction is bounded by an allowlist of headers and a declared minimum, and each item carries the section it came from as evidence — Engram's thresholds are the only guard |
| E3 | Session handoff | `mem_session_summary` / `mem_session_finalize`; session summaries are a context source for `mem_context` (§12.1, §5.3) | none — no session identity exists (migrations 001–013 carry no session column); nearest artifact is the deterministic `/decisions` projection (`crates/daemon/src/api.rs:831`) | `GAP` | one call at session end stores a handoff attributable to that session, readable at the next session's start | the handoff is content-hashed and operation-id bound, so a retried end never duplicates it; a briefing is a projection over stored facts, never a model-written summary (D8/D9) |
| E4 | Progressive search | `mem_search`: FTS5/BM25 over text/type/project/scope/org/limit, `all`/`any` modes, previews then `mem_get_observation` (§5.1) | `quipu_search` → `/search`: FTS5 arm + graph arm fused by RRF, 160-char previews, 25 rows, 8 KiB (`tools.js:147`, `api.rs:2158`, `crates/engine/src/query.rs:114-122`) | `COVERED` | one term in; previews with ids inside a byte budget out; detail is a second call | a graph arm adds evidence-adjacent hits Engram cannot reach lexically, and search terms are bound as data (quote-injection guard) |
| E5 | Detail fetch | `mem_get_observation`: full record plus historical versions (§5.4) | `quipu_trace`: `fact_text`, evidence lines with roles, bridge edges, provenance map, freshness verdict, for one fact id (`tools.js:181`, `crates/engine/src/trace.rs:196`) | `PARTIAL` | a fact id resolves to its full claim, every evidence line, and its version history | detail is a provenance chain with a verdict, not a copy: the host learns *why* the claim stands (D25) |
| E6 | Context assembly | `mem_context`: recent session summaries + prompts + pinned + recent observations, 16 KiB budget, compact mode, `older_history` (§5.3) | `quipu_brief` totals-only `/summary` + compass projection (`tools.js:96`, `api.rs:515`, `crates/engine/src/compass.rs`), plus one `/decisions` injection at the first user-started turn (1200 bytes, `main.js:32-137`) | `PARTIAL` | a session-start package carrying totals, fresh validated facts, and the last handoff, inside a configurable byte budget | no raw-content dump: the package is references and claims under D28-P1/P2, and every trim reports `truncated` instead of quietly slicing |
| E7 | Topic evolution | `topic_key`: same key within project+scope+org updates the **same row**, snapshots the previous version, `revision_count++`, records the updating session (§4.1) | none — no topic column; a change is an explicit supersede or lifecycle move producing a **new** fact id (`knowledge.rs:767`, migration 003) | `GAP` | a stable topic identity lets a host revise a claim in place without minting a second fact | ambiguity becomes a typed review candidate (D27-PA7) instead of a protocol instruction the code cannot enforce: Engram's exact-match lookup can only collide or miss |
| E8 | Exact dedupe | normalized-content SHA-256 within a configurable 15-minute window, scoped by project/scope/org/type/title; `duplicate_count++` (§4.2) | `content_fp` over subject+predicate+object+text; `ConflictClass::Duplicate` returns the existing fact (`knowledge.rs:720-745`, `:460`) | `COVERED` | repeating a write never duplicates a claim | identity is the claim itself, not a time window: a replay a week later still dedupes, and the same text under another subject does not collide |
| E9 | Operation idempotency | `OperationID` fingerprint: identical replay returns the prior result, reuse with a different payload is rejected (§4.3) | `operation_fp = sha256(operation_id)` under a UNIQUE partial index per scope, compared against the stored content fingerprint; misuse is `OperationConflict` (`knowledge.rs:108`, `:727-755`, migration 004) | `COVERED` | a retried write returns the original result and never mutates twice | rejection is decided from the stored fingerprint, before any mutation — not by re-running and hoping the write was safe |
| E10 | Version history | `observation_versions` content snapshots + `revision_count` / `duplicate_count` (§4.1) | supersession chain (`superseded_by`), lifecycle events, `mq_access_log` (≤32 coalesced timestamps), cold archive (migrations 003, 013) | `PARTIAL` | any revision can be read as the text it replaced, not only as a pointer to a successor | the chain is append-only and never silently overwrites a valid claim; but reading a superseded *body* is impossible today, which is the gap |
| E11 | Relations + judgement | `memory_relations` verdict vocab (`related`/`compatible`/`scoped`/`conflicts_with`/`supersedes`/`not_conflict`), `pending`→`judged` by `mem_judge`; low confidence escalates to a human (§6.1-6.3) | bridge vocabulary `{justifies, affects, implemented_as, observed_in}` authored only by `quipu_link` (D4/D24-H3) + typed review candidates `fact_revalidation`/`identity_merge`/`dedup`/`observed_in`/`rename_merge` (`tools.js:124`, `api.rs:253`, migration 003) | `PARTIAL` | the host can relate two memory records and queue a verdict that a human or the agent later settles | the bridge relation is authored by exactly one path (a second author is impossible), and a verdict is a queued candidate with a version, never an in-place edge rewrite |
| E12 | Pin / review / lifecycle | `mem_pin`/`mem_unpin`, `mem_review`, `review_after`, soft delete with guards (§7.2) | `lifecycle_state` + `derived_freshness`, `quipu_review`, `quipu_lifecycle` (expire/revalidate/supersede, never deletes), `occurrence_count` salience (`tools.js:197`, `:260`, `crates/engine/src/query.rs` `SALIENCE_WEIGHT`) | `PARTIAL` | a host can raise one claim's priority for recall and mark it for review | priority is evidence-backed (`occurrence_count`), not a manual flag that outlives its evidence; every move is audited and reversible (D25) |
| E13 | Consolidation | `mem_consolidate`: plan → preview → fingerprint → confirm; refuses <2 records, repeated/foreign/absent ids, provenance cycles (§7.1) | none — review accept/dismiss, no cross-record merge | `GAP` | a host can merge near-duplicate claims behind a preview + fingerprint confirmation | the plan is recomputed inside the transaction and a drifted fingerprint is refused (the pattern is worth inheriting), and the merge stays a human verdict (never auto) |
| E14 | Delete | `mem_delete`: soft delete, hard delete with guards (§7.2) | none by design: supersede / expire / cold archive only (`docs/plan.md` §2 D25; migration 013) | `GAP-INTENTIONAL` | a delete intent answers with the archive + tombstone result and never destroys a claim | data loss is structurally impossible for the agent: nothing it can call removes a fact, and the archive carries the evidence and access history with the row |
| E15 | Timeline / stats | `mem_timeline` (chronological memory), `mem_stats` (§12.1) | `/metrics` counters, `quipu_status`, `/summary` + compass, `/doctor`, `quipu_code_map` (`api.rs:246-260`, `tools.js:225`, `:250`) | `PARTIAL` | a host can ask "what changed, in order" and "what does this scope hold" | counts are projections of stored rows with named degradation, not cached totals that drift; the chronological view is the missing half |
| E16 | Canonical project resolution | config → git origin → git root → single-child promotion; several children = fail closed; Unicode NFC; worktrees share identity (§8.1-8.2) | `crates/engine/src/scope.rs` same cascade + `GET /scope?root=`, D10/D15 fail-closed bindings (`docs/install.md` §10a) | `COVERED` | an unnamed or ambiguous project is refused by name, never guessed | the fail-closed list is part of the API answer and is tested; the host sees the candidates instead of a memory filed under the wrong project |
| E17 | Scope / org axes | scope normalizes to `project`/`personal`/`global` (unknown → `project`); `org` is a textual grouping field inherited from config; `scope` is not a privacy boundary; `global` alone does not span projects (§9.1-9.3) | `mq_scopes(owner_user_id, visibility_policy, sync_policy)` + canonical `scope_id` TEXT (migration 001:23); one scope per daemon answer (multi-scope read = 400, plan-v1 L30); no `org` axis, no cross-scope read | `PARTIAL` | a host can name a scope, read inside it, and be told which scopes it may reach | scope is an ownership + visibility + sync triple at the schema level, not a label the handler may forget; a wrong scope is a refusal, not a silent cross-read |
| E18 | Session embedding in the host | `sessions` row with project, ownership mode (`shared`/`project_owned`), runtime lease; writes validated against the session's project; observations carry `session_id` (§2.3, §8.3, §12.3) | none — the extension resolves the scope at `session_start` and sends no session identity; no session column in migrations 001–013 (`main.js:139`) | `GAP` | the host's session is identified once, attached to every write, and visible as an attribute of what it produced | the session becomes an evidence axis (D24-H2 episode refs) rather than a correlation string: two sessions cannot overwrite each other's provenance, and an unbound session is refused |
| E19 | Prompt capture | `user_prompts` + `prompts_fts`, `mem_save_prompt`; best-effort attach of the active prompt to a save (§2.3, §3.2) | none | `GAP` | a prompt is stored as a source with the session that asked it, retrievable and excludable from sharing | prompts are typed sources with an egress policy, and the doc warns what Engram's own doc warns: prompt text may be agent-drafted, so it is stored as *claimed*, never as human authority (§2.3) |
| E20 | Awareness of tool events | observations carry `tool_name`; host plugins hook the agent lifecycle and pass context to the core (§2.3, §12.3) | none — the extension observes only its own tools' writes (`main.js:95` `onWrite`) | `GAP` | a policy decides which harness events become memory, and each carries the tool that produced it | ingestion is policy-gated and allowlisted, never "every tool call" — the exact anti-pattern RE §15 lists under "do not copy" |
| E21 | Redaction + content bounds | `<private>…</private>` → `[REDACTED]` inside the store, UTF-8-safe truncation (default 50 000), empty content refused, normalized hash; plugins filter as a second layer (§3.3) | none — no redaction, no declared-private handling and no content length bound in engine or extension; read-side budgets exist (D28-P5) but the write boundary stores what arrives | `GAP` | a write boundary redacts declared-private spans and bounds content before persisting | the second layer is not optional: redaction runs in the engine (below any adapter), so no host, extension or MCP client can bypass it |
| E22 | Write serialization | single connection, `BEGIN IMMEDIATE`, `busy_timeout 5000`, bounded write queue (32) with one worker, full queue returns an error (§2.2, §12.2) | one-writer channel under `BEGIN IMMEDIATE`, WAL, `busy_timeout`, `synchronous=NORMAL`, `foreign_keys=ON` (`crates/engine/src/store.rs:463`, `:545-562`) | `COVERED` | concurrent host writes never lose or partially apply a claim | writes block on the lock rather than being refused, so a write is never dropped for backpressure — the delta is also the limit: there is no queue-full signal to observe |
| E23 | Multi-harness surface | MCP stdio + thin per-host plugins; core rules never live in a plugin (§12.3) | MCP stdio (`dist/mcp.js`) and the pi extension over the same daemon HTTP (`tools/typescript/src/main.js`, T9/T12) | `COVERED` | any MCP client reaches the same memory the extension does | one engine serves both surfaces, so a rule cannot exist in one host adapter and not the other |
| E24 | Sync / journal | local SQLite authority, mutation journal, immutable content-addressed chunks + small manifest, deferred apply, opt-in per project (§11) | `/sync` synchronizes the code graph + evidence jobs; no memory replication journal (`api.rs:252`, D27-PA3 job queue) | `OUT-OF-SURFACE` | — (not reachable by the host memory surface today) | if replication is ever wanted, D27-PA3's post-commit queue and immutable-source discipline are the starting point, not Engram's cloud |

Tally: 7 `COVERED` · 7 `PARTIAL` · 8 `GAP` · 1 `GAP-INTENTIONAL` · 1 `OUT-OF-SURFACE` = **24 capabilities**.

## 3. Gap contracts

One paragraph per `PARTIAL`/`GAP`/`GAP-INTENTIONAL` row (16). Each names the contract that must exist before the host
sees no difference, the effort tier, and the subsystem it rides — most ride machinery that already ships (D8/D28/D15),
so no stage invents a second copy of something the engine owns.

- **E2 passive capture — M.** Rides the pi extension lifecycle + `POST /capture` + the existing `content_fp` dedupe.
  Contract: at session end the extension scans the final message for the declared headers, extracts bullets above a
  declared minimum, and posts each as a curated claim whose `where` names the section; the call is fire-and-forget,
  offline-safe, and replaying the same section yields `Duplicate`. Not model-extracted, not harness-wide ingestion.
- **E3 session handoff — L.** Rides the compass artifact pattern (deterministic projection + delta watermark, no
  schema invention) and `mq_facts`. Prerequisite: E18. Contract: at session end, the handoff call stores an
  agent-authored summary bound to that session id and content-hashed; at the next `session_start` the package in E6
  contains it once. A summary is stored text with provenance, never a generated answer.
- **E5 detail fetch — S.** Rides `trace.rs` and the migration-003 lifecycle tables. Contract: a fact id resolves to
  the full claim plus its evidence; a superseded predecessor's body is readable when E10 lands. Today `quipu_trace`
  answers provenance for the live row only.
- **E6 context assembly — M.** Rides `/decisions` + `/summary`/compass + the access log. Contract: one session-start
  package carrying totals, fresh validated facts, and the last handoff, inside a configurable byte budget with
  `truncated` reported; progressive disclosure stays (previews + ids, detail on a second call — D28-P1/P2).
- **E7 topic evolution — M.** Rides `mq_facts` + `mq_review_candidates` + migration discipline. Contract: a topic
  identity (scope + subject + predicate + declared topic) lets a write revise the previous claim **in place**, the
  predecessor's body is snapshotted (E10), and two plausible topics produce a typed candidate instead of an
  overwrite. Effort is M for the identity+update path; E10 is the separate history half.
- **E10 version history — M.** Rides migrations + `knowledge.rs`. Contract: every in-place revision stores the
  replaced body with who/when/why, readable through the detail path (E5). Effort M because it is one table plus one
  read path; it is the prerequisite for claiming E7 parity.
- **E11 relations + judgement — M.** Rides the typed candidate enum and `mq_edges`. Contract: a host can relate two
  memory records with a verdict and queue it; the queue decides, the edge is not rewritten in place. The knowledge↔code
  bridge keeps its single author (D24-H3); a memory↔memory relation is a separate, judged edge.
- **E12 pin — S.** Rides `mq_facts` + `occurrence_count`. Contract: a host can name one claim as recall-priority for a
  bounded period, and the pin expires with its evidence instead of outliving it (D25: freshness ≠ salience).
- **E13 consolidation — L.** Rides the review queue + a plan/fingerprint contract. Contract: preview → fingerprint →
  confirm, recomputed in the transaction, drifting fingerprint refused, never <2 records, never across scopes, never
  automatic. L because it is a new write shape and must not become a second merge authority next to `quipu_link`.
- **E14 delete intent — S.** Contract: a delete request answers `archived` with a tombstone id and the archive row that
  keeps the evidence and access history; nothing the host can call removes a fact (D25 letter). S because the refusal
  is the implementation and it must be a named answer, not an unknown tool.
- **E15 timeline — S.** Rides `mq_access_log` + `mq_review_candidates` + lifecycle events. Contract: a chronological
  read of one scope (what changed, in what order, by which path) inside a byte budget. Today only counters exist.
- **E17 scope/org axes — M.** Rides `mq_scopes` (`owner_user_id`, `visibility_policy`, `sync_policy` already exist).
  Contract: the host can name a scope, read inside it, and be told which scopes it may reach; `org` becomes a grouping
  axis with a stable id, never an authorization claim (RE §9.1-9.2 is the trap to avoid).
- **E18 session embedding — M.** Rides the extension lifecycle + one migration. Contract: the host's session id is
  captured once at `session_start`, attached to every write, and stored as a session row with the project binding; an
  unbound session is refused by name. This is the substrate for E3 and E19 and it is the single largest host-visible
  absence today.
- **E19 prompt capture — M.** Rides `mq_sources` (`source_type` literal + `content_hash` + `mq_source_versions`) and
  E18. Contract: a prompt is a typed source tied to its session, retrievable, and excluded from any future egress by
  policy — stored as claimed provenance, never as human authority (RE §2.3's own warning).
- **E20 tool-event awareness — L.** Rides the extension hooks + a policy table. Contract: an explicit policy decides
  which harness events become memory, each carrying the tool that produced it; the default set is empty. L because a
  policy surface is a new contract, and RE §15 lists indiscriminate ingestion among the things never to copy.
- **E21 redaction + content bounds — S.** Rides the write boundary in `crates/engine/src/knowledge.rs` (one shared
  redactor, called before normalisation) and, optionally, a second filter in the extension. Contract: declared-private
  spans are replaced before anything is hashed or stored, content is bounded UTF-8-safely, and empty content is
  refused — enforced in the engine so no host, MCP client or extension can bypass it.

Tier tally: **S = 5** (E5, E12, E14, E15, E21) · **M = 8** (E2, E6, E7, E10, E11, E17, E18, E19) · **L = 3** (E3, E13,
E20) = 16 contracts.

## 4. Migration plan skeleton (L3-b)

Order is by prerequisite, not by convenience. Every stage inherits the deferral law from
`odd/tasks/engram-independence.md`: **it starts on observed evidence, never on a date**, and no T# executes before
stage 0 closes.

**Stage 0 — gate (no code).** User approves this inventory and this plan; T4's escape criterion exists. Until then all
T# stay locked (L3).

| stage | rows | prerequisite | reason for this position | T# relation |
| --- | --- | --- | --- | --- |
| 1 · write-boundary essentials | E21, E12, E14, E5, E15 | stage 0 | each is a parity hole a host can hit today, all S, none needs a new identity | none (new units) |
| 2 · session substrate | E18 → E19, E3 | stage 1 | E19/E3 are meaningless without a session id; both ride `mq_sources`/compass | none (new units) |
| 3 · topic identity | E7 → E10 | stage 1 | revises claims in place; E10 is the history half of the same contract | none (new units) |
| 4 · judgement + context | E11 → E6 | stages 1, 2 | E6's package needs a pinned/priority claim (stage 1) and the last handoff (stage 2) | none (new units) |
| 5 · passive capture | E2 | stages 2, 3 | without a session id, extracted learnings lose their episode; without claim identity they duplicate | **T2** (trigger: a native capture producer is *specified*; this stage is that specification) |
| 6 · breadth | E17, E13, E20 | stages 1–5 | org/cross-scope reads, consolidation and event policy are the widest and least evidenced; each waits for a dogfood pain | **T3** (binding migration) rides the E17 read policy; T1 (source drivers) is not on this path |

**Not on the critical path, and why.** T1 (`source_type` driver registry) and T3 (binding migration) are about *where
facts come from* and *how scopes are bound* — neither changes what the host can do. The inventory shows the
host-visible absences are **capture** (E2, E19, E20), **context/session** (E3, E6, E18) and **claim identity** (E7,
E10). That reordering of effort is the main finding of this artifact.

**Escape criterion (concept, owned by T4).** A stage is complete when (a) each of its rows is `COVERED` or explicitly
waived by the user, (b) each row has one named regression test through the public surface (for example
`parity::e18_unbound_session_refused`), and (c) `doctor` reports the stage's rows with their state, so progress is observable
instead of asserted. Today `dependency_check("engram", …)` reports reachability only (evidence recorded in
`odd/tasks/engram-independence.md` L2) — the escape criterion is what turns that check into a progress report. A stage
that regresses any shipped suite does not pass, and no stage may be claimed complete on the strength of a test that
was weakened.

## 5. Honesty: where Engram is genuinely better today

Strict, as required by L3-c. These are real strengths, not papered over:

1. **`topic_key` evolution (RE §4.1).** Engram revises a topic in place, keeps the row's identity, counts revisions
   and duplicates, and snapshots the previous body. Quipu mints a new fact id per change and expects a human
   supersede; a host asking "what is the current state of topic X" must walk a chain, and Engram's `duplicate_count` /
   `last_seen_at` signal ("this keeps coming up") has no Quipu counterpart beyond `occurrence_count`. *More robust
   would mean:* topic identity derived deterministically from (scope, subject, predicate, declared topic), the
   predecessor snapshotted before mutation, and an ambiguous topic producing a typed candidate rather than a silent
   overwrite — Engram's ambiguity rule is protocol-only, so its own code can only collide or miss.
2. **Session embedding in the host (RE §8.3, §12.3).** Engram has session rows with ownership mode, a runtime lease,
   write validation against the session's project, `session_id` on every observation, and a finalize path that makes
   "what happened last session" a query. Quipu's extension knows the session at `session_start` and discards it; no
   table, no column, no handoff. *More robust would mean:* the session as an evidence axis (D24-H2) where a write
   outside the session's binding is refused, and a handoff that cannot duplicate on retry.
3. **Shipped capture breadth (RE §3.3-3.4).** Engram ships two-layer redaction (`<private>` → `[REDACTED]`), a
   length bound, passive section extraction and prompt capture. Quipu ships none of the four at the write boundary.
   *More robust would mean:* the redactor lives in the engine below every adapter (so no host can bypass it) and
   passive capture is allowlisted to declared headers rather than thresholded prose.
4. **Tool inventory breadth (RE §12.1).** 27 tools (23 in the agent profile) vs Quipu's 11. Most of the difference is
   deliberate (D28-P3 minimal surface; delete and consolidate are not parity goals), but two of them — chronology and
   cross-scope recall — are host intents Quipu answers weakly (E15, E17).

What is **not** better in Engram and must not be inherited: `scope` as a security boundary, `org` as multi-tenancy,
embeddings that are prepared but not wired (RE §5.2), lexical-only relation detection (§6.2), and the `global` scope
discrepancy (§9.3).

## 6. Divergences from the RE doc's framing

Recorded because the RE doc is input, not law (plan-v1 S2), and because a reviewer must be able to see where this
inventory deliberately reads it differently:

1. **Direction inverted.** The RE doc treats Engram as a design reference to adapt ("no es reemplazar Engram… es
   extraer su disciplina"). This inventory treats Engram as the *incumbent host contract* to match, so Engram's own
   documented limits (scope≠security, embeddings not operational) never become Quipu gaps — only capabilities the
   host actually observes count.
2. **Scope is narrower on purpose.** The RE doc's target architecture (§14) and five implementation phases (§16)
   include ML, user intelligence, cloud and learning loops. Those are outside the host memory surface and excluded
   here (E24 recorded as out-of-surface); D8 forbids most of them anyway.
3. **Scope axis semantics differ.** RE §9 recommends `user/workspace/org/project/session` with an authorization
   matrix. Quipu's frozen model is one canonical `scope_id` bound per project (D10/D15) with owner/visibility/sync
   columns. E17 therefore measures "the host can name a scope and be told what it may reach", not enum parity.
4. **Context assembly is redefined.** RE §5.4 recommends `mem_context` profiles including content. D28-P1/P2 forbid
   raw-content injection, so E6's contract is totals + claims + ids under a byte budget. That is a delta, not a gap.
5. **Capability parity, not tool-name parity.** RE §12.1 counts tools. This inventory counts host intents
   (§1), which is why 11 tools can cover 7 rows outright. **This interpretation needs explicit approval** as part of
   L3(a): if the law means a `mem_*`-shaped drop-in surface, every `COVERED` row becomes `PARTIAL` and the plan grows
   a compatibility-shim stage that D28-P3 otherwise forbids.

Open items for the approving decision (both are the user's, not this document's): the capability-vs-name reading in
§6.5, and whether the E14 `GAP-INTENTIONAL` refusal is accepted as parity (it is a refusal by design, D25).

## 7. Log

- **L1** — 2026-12-05: L3(a) authored. 24 capabilities inventoried (7 `COVERED`, 7 `PARTIAL`, 8 `GAP`, 1
  `GAP-INTENTIONAL`, 1 `OUT-OF-SURFACE`), 16 gap contracts with effort tiers (S5/M8/L3), L3(b) skeleton as a gate
  plus 6 replacement stages with the T# mapping. Finding: the host-visible absences are capture, context/session and claim identity — T1/T3 are
  not on the critical path. Not approved, no T# unblocked, no code touched.
