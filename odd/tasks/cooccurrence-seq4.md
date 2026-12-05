# Seq4 — entity co-occurrence table (deterministic exploration structure)

Status: in flight — implementation complete on top of `f0cbfd8`, awaiting the parent's commit (this unit does not commit) · Registered 2026-12-05 on top of `f0cbfd8` · Source: hindsight RE doc §9.2-9 (ADAPTAR: materialized co-occurrence pairs; NOT a ranking signal — D28 fresh-engine lens) · Tests: HSI-022 shape (co-occurrence must not alter recall order) + §11 transversal rules

## Specs

- **S1** (RE doc §9.2-9): `mq_entity_cooccurrence` — pairs (node_a, node_b) materialized with `cooccurrence_count`, written when a capture/touch names both entities in one fact; ordered reads by count DESC. Exploration structure for the graph viewer/partnership queries — NOT a ranking input (the source keeps it OUT of scoring; we adopt the same separation).
- **S2** (D8, frozen): co-occurrence derivation is 100% deterministic (entity resolution already is — mq_aliases cascade); no new model, no similarity thresholds (the Hindsight trigram machinery stays REJECTED for us — D8's ambiguity-to-human rule stands; E10 electorate doc applies).
- **S3** (D28-P5, frozen): reads respect the byte budgets like every surface.
- **S4** (backup coverage, r2 precedent): the new tables join CANONICAL_TABLES (backup/restore holds them — a backup missing co-occurrence would weaken every restore, like the r2 archive lesson).
- **S5** (transversal anti-pattern rule, §9.3): no new ranking signal was added — co-occurrence has a tope (it is a count), a switch (the table just is or is not written), and ONE place in the code (store layer, single writer) with a test pinning that recall order is byte-identical with and without the table populated (HSI-022 shape).

## Tasks

- **T1** [S1,S2] — route: writer — commit: (pending) — migration 014: `mq_entity_cooccurrence(scope_id, node_a, node_b, cooccurrence_count, last_seen_fact_id)` with identity unique index (unordered pair canonicalized a<b), incrementable upsert; engine store writer hook at the knowledge write boundary (derive entity pairs per fact from resolved nodes — the alias cascade output already gives the two node ids); idempotent replay (same fact re-captured does not double-count). Unit tests RED-first: pair canonicalization (a<b regardless of capture order), count increments once per fact, replay idempotent, singleton facts (one entity) do not write a row.
- **T2** [S1,S3,S5] — route: writer — commit: (pending) — readers: `GET /entity/<id>/partners` (ordered by count DESC, byte-budgeted, cap 25 default) + the /summary counters unchanged (PRESERVE its pins); HSI-022-shape test at engine level: populate co-occurrences, run the r1/r2 retrieval pins' queries, assert byte-identical order (nothing in the page changed).
- **T3** [S4] — route: writer — commit: (pending) — backup/restore: CANONICAL_TABLES +1 (28→29), restore round-trip test; docs: install.md entity surface + plan.md §9 stamps the co-occurrence candidate closed with the NOT-adopted list (trigram resolution machinery D8-rejected; ranking participation rejected).

## Log

- **L1** (2026-12-05): seismic list: this is the single mechanical, ungated hindsight candidate left (boost needs D13/D25 decision; beliefs need the user's model; trigram thresholds are D8-rejected). Chose it as the next code unit while the user decides the bigger gates.
- **L2** (2026-12-05): T1–T3 landed, workspace suites green, schema 13→14. RED-first at the engine layer (`tests/cooccurrence.rs` observed 6/8 failing against stubs). Two design findings the spec did not name, both recorded rather than silently resolved: (a) **no FK on `last_seen_fact_id`** — a pair aggregates two facts' history, so the cold archive (migration 013) would otherwise refuse or cascade a lossless move; the id resolves in `mq_facts` or `mq_facts_archive`, and `archiving_a_pair_fact_keeps_the_count_hot` pins it; (b) the partnership read records **no usage counter** — `mq_usage.kind` is a closed CHECK list (migration 011), so a counter would need a table rebuild; the D28-P5 byte budget and `truncated` verdict are served instead, and `/summary` stays untouched (S5).
