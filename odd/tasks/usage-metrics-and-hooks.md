# usage-metrics-and-hooks — C (usage metric) + D (deterministic hooks) product round

Post-v1.1 product round on feat branch `feat/usage-metrics-hooks` (branched from main). Decision registry: D25–D28 stand; this round adds no new D number unless the user freezes one.

## Specs

User quotes are verbatim (typos preserved).

- **S1** — «es ver oportunidades de mejorar nuestro producto» + proposal C accepted: **usage metric, measured honestly**. Deterministic usage counters persisted per scope: for each reading tool served by the daemon, accumulate `calls` and `bytes_served` (bytes measured on the returned payload, same measurement as D28-P5 budget checks). Exposed in `/summary` + `/status` (extended payload) and visible through `quipu_status`. No speculative "tokens saved" estimate in this round: product copy reports bytes served per scope; a counterfactual estimate is a deferred decision (L2).
- **S2** — proposal D accepted: **deterministic hooks, capture↔code cycle**. `mnemora hook commit` subcommand: resolves the scope, reads the last commit's touched paths (git, locale-independent), maps them to symbols with outgoing bridge edges (`mq_bridge`), and enqueues typed review candidates naming the affected facts (candidate kind `fact_revalidation` or a new typed kind if D27-PA7 needs one; probe first). Deterministic only: no LLM ever writes the graph; the hook proposes, the human decides in `quipu_review`. Also execute the pending post-commit job queue if PA3 jobs exist (probe /jobs/run semantics first; report, don't redesign).
- **S3** — hook integration documented: a one-line sample git `post-commit` hook (and `post-rewrite` for rebase) in `docs/RUNBOOK.md` + `docs/install.md`, so the mechanism runs without any resident watcher (v1 non-goal preserved).
- **S4** — placement honesty: the hook runs explicit and local; nothing new watches the filesystem; `/status` usage section labels reveal that counts accrue from served reads (no invented numbers).

## Tasks

| ID | Linked | Content | Commit |
| --- | --- | --- | --- |
| C1 | S1 | Engine usage counters: new migration (009) `mq_usage` (scope_id, kind, calls, bytes_served, upsert), daemon read-path accounting, /summary + /status payload extension, quipu_status wording | (pending) |
| C2 | S2 | `mnemora hook commit`: CLI arg → engine fn (paths→symbols→bridge→candidates enqueue), acceptance tests | (pending) |
| C3 | S3+S4 | Docs pass: RUNBOOK sample hooks, install.md mention, /status usage label copy | (pending) |

## Log

- **L1** — Round origin: user asked «es ver oportunidades de mejorar nuestro producto»; product analysis proposed A (external-MCP), B (read-only consumers), C (usage metric), D (deterministic hooks). User: «vamos por a y b».
- **L2** — User deferred A: «este alcance considero es cuando alguien instala en un harness que no se Pi/gentle-shell, aun no toquemos esto.. nesecitamos mas planificacion, continuemos con lo otro propuesto». Clarified via choice: selected «C y D del lente producto». A (external MCP consumers of any flavor, incl. read-only mode keyed to external harnesses) is parked needs-planning; do not mix it into this round. This Log entry is the round's scope boundary.
- **L3** — Round registered before any source write: this doc + Engram mirror `mnemora-quipu/usage-metrics-hooks/tasks` + visible todo. Branch `feat/usage-metrics-hooks` cut from main before C1's commit (parent owns git: branch + commits).
