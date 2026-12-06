-- Mnemora-Quipu — the declared index registry: the deterministic multi-index
-- (round v1.6.0, T1 [S2,S5]; odd/tasks/kag-lite-v16.md, S2/S5).
--
-- WHAT THIS IS: the graph already holds these indexes by accident of design
-- (the co-occurrence pairs of 014, the version rows of 012, the bridge edges of
-- 001, and the two B-tree columns `mq_facts` has carried since 001). What was
-- missing is the DECLARATION: one row per index saying (a) what key it orders
-- by, (b) what query it serves, (c) its freshness contract, and (d) that it
-- never feeds ranking.
--
-- `ranking_never` IS THE LAW, NOT A CONVENTION (§9.3/S5, the co-occurrence
-- precedent of 014 "nota de honestidad"): the CHECK makes "no index may ever
-- declare itself a ranking input" a rule the STORE enforces, so not even a
-- hand-written INSERT or UPDATE can store `0`. There is no configuration key
-- and no code path that lifts it — an index that fed a score would be a
-- different mechanism, admitted by a different round with its own evidence
-- (D8: retrieval stays FTS5 + graph traversal + RRF + the ACT-R salience term).
--
-- WHY A TABLE and not a doc: the registry is DATA a migration owns, so it is
-- queryable (`GET /indexes`), backed up with the schema, and diffable when a
-- later index is declared. `/summary` only counts the declarations
-- (`indexes`); per-index state belongs to the reader, never to the totals.
--
-- THE FIVE SEEDS ARE THE EXISTING INDEXES, none invented for the occasion:
--   * entity_cooccurrence — 014's materialized unordered pair;
--   * source_versions     — 012/001's version blocks of a source observation;
--   * bridge              — `mq_edges`, authored by `quipu_link` (D24-H3);
--   * subject / object    — `mq_facts.subject_node_id` / `object_node_id`, the
--                           B-tree columns 001 already indexed.
-- A registry that could be edited into fiction is worthless, so each seed's
-- `key_shape` names the column or pair the schema actually holds.
--
-- `name` is the identity: one index cannot be declared twice with two
-- different contracts. The reader orders by it, so two reads answer the same
-- list (D28: no rowid luck).
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression, as everywhere.
CREATE TABLE IF NOT EXISTS mq_indexes (
    id                 INTEGER PRIMARY KEY,
    -- The index's canonical name (the one the seeds below use and the reader
    -- reports). Written by this migration only.
    name               TEXT NOT NULL,
    -- What the index orders/looks up by: the stored column or the canonicalized
    -- pair, named as the schema names it.
    key_shape          TEXT NOT NULL,
    -- The query this index exists for (the endpoint identity plus the read).
    serves_query       TEXT NOT NULL,
    -- When it is rebuilt/refreshed: the write that keeps it honest.
    freshness_contract TEXT NOT NULL,
    -- THE RULE (§9.3/S5): always 1. A store-level CHECK, deliberately not
    -- defaultable to anything else and never liftable by an UPDATE.
    ranking_never      BOOLEAN NOT NULL DEFAULT 1 CHECK (ranking_never = 1),
    declared_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CONSTRAINT uniq_mq_indexes_name UNIQUE (name)
);

-- The seeds. `INSERT OR IGNORE` so a re-applied file (or an operator running it
-- by hand) never duplicates a declaration and never rewrites one.
INSERT OR IGNORE INTO mq_indexes (name, key_shape, serves_query, freshness_contract) VALUES
    ('entity_cooccurrence',
     'mq_entity_cooccurrence unordered node pair, canonicalized node_a < node_b',
     '/entity/<id>/partners — one entity''s partners, count descending',
     'fresh on fact-write: one deterministic increment per inserted fact row'),
    ('source_versions',
     'mq_source_versions rows keyed by (source_id, content_hash, version_label)',
     'version_drift coupling and the /ku unit version history',
     'fresh on changelog sync: re-parsing the same file content writes no row'),
    ('bridge',
     'mq_edges ends, either side: knowledge node <-> projected code_symbol node',
     '/trace edges and /ku linked symbols (the either-end resolution)',
     'fresh on capture: quipu_link writes the edge, readers never mint one'),
    ('subject',
     'mq_facts.subject_node_id (B-tree idx_mq_facts_subject, migration 001)',
     '/graph/query node walk and /trace of a fact',
     'fresh on fact-write: the fact row IS the index'),
    ('object',
     'mq_facts.object_node_id (B-tree idx_mq_facts_object, migration 001)',
     '/graph/query node walk and /ku linked edges',
     'fresh on fact-write: the fact row IS the index');
