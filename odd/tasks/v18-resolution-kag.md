# v1.8.0 — reference/module resolution (the big bet) + KAG reverse index + declared ontology

Status: registered — launches after v1.7.0 lands (same engine surfaces and migration numbering) · Sources: docs/review PLAN Mejora 1 + ADENDA Mejora 18 (audited, mxbzu0id-7-uznh), docs/review/MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md §5.2 + §5.5

## Specs

- **S1** (user 2026-12-06: «vamos con la recomendación primero y después con la apuesta grande»): the big bet is Mejoras 1+18 — resolve code references and module paths per ecosystem.
- **S2** (user 2026-12-06: «ok 1 y 2»): KAG pieces 1 and 2 ride the same version: (1) the reverse index source → knowledge, (2) the declared ontology with schema-checked capture.
- **S3** (Mejora 1, verified latent T6+ in `005_code_graph.sql` mq_unresolved_refs): a deterministic resolution pass flips pending refs to resolved (target symbol id) / external (package outside the repo) / ambiguous (several candidates, listed) / failed (reason recorded); states beyond pending/resolved/failed need a migration.
- **S4** (Mejora 18): module resolution providers per ecosystem — TypeScript (relative paths, tsconfig `paths`/`baseUrl`, package.json `exports`), Rust (crate/workspace members from Cargo.toml, `mod`/`use` paths), Go (go.mod module path); other packs keep relative-only resolution and say so.
- **S5** (KAG §5.5, piece 1): every source/evidence can answer which facts cite it — the inverse of fact → evidence; also file path → facts (through evidence locators and bridge-linked symbols). Read-only, budgeted.
- **S6** (KAG §5.2, piece 2): a declared vocabulary of predicates and node types; a capture whose predicate or type is outside it is NOT rejected — it is written as candidate and queued for review as an ontology candidate (D15: the human decides whether it is a new term or a synonym of an existing one).
- **S7** (frozen): D8/D9 (deterministic, no inference, no reasoning), D15, D24-H3 (resolution writes code-ref state, never bridge edges), D28-P5, additive surfaces, PRESERVE.
- **S8** (diagnosis contract, skill-diagnosis-lens T2): bug-fix handoffs inside this round carry the six data (red command + output, minimal repro, ranked falsifiable hypotheses, tagged instrumentation, correct seam or its honest absence, commit naming the winning hypothesis).

## Tasks

- **T1** [S3,S4,S7] — writer — resolution pass + per-ecosystem providers + migration for the new states; tests per ecosystem with fixture repos (resolved, external, ambiguous, failed each pinned); sync integration (resolution runs after parse, incremental on changed files).
- **T2** [S5,S7] — writer — reverse index reader: `GET /source/<id>/facts` and path → facts; budgeted; declared in mq_indexes (ranking_never).
- **T3** [S6,S7] — writer — ontology: declared vocabulary table + seed from the predicates already in use + capture-time check → ontology review candidate; review accept adds the term or maps it as synonym.
- **T4** — parent — CHANGELOG 1.8.0, version bump, tag, release, redeploy.

## Log

- **L1** (2026-12-06): user chose the order (v1.7 recommendation first, then the big bet) and added KAG pieces 1 and 2 to the big-bet version. Pieces 3 (typed query plan) and 4 (priority groups with early stop, needs the v1.7 gold set) stay registered for later.
