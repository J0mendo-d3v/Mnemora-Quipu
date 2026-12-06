-- Mnemora-Quipu — the reverse index: source/path → facts (round v1.8.0, T2
-- [S5,S7]; odd/tasks/v18-resolution-kag.md S5, docs/review/
-- MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md §5.5).
--
-- WHAT KAG §5.5 DESCRIBES, AND WHAT THIS STORE ALREADY HELD: KAG keeps typed
-- cross-links (entity↔chunk, KnowledgeUnit↔chunk, summary↔chunk, ...) so the
-- original fragment can open the structured knowledge derived from it and the
-- structured knowledge can open the fragment that backs it. This graph already
-- stores exactly that relation in two places — `mq_fact_evidence.source_id`
-- (fact → the source it cites) and `mq_edges` (a knowledge node ↔ a projected
-- `code_symbol` node, authored by `quipu_link`, D24-H3). What was missing was
-- the DECLARATION and the reader: nothing answered "which facts cite this
-- source" or "which facts does this file reach".
--
-- SO THIS MIGRATION DECLARES, IT DOES NOT MATERIALIZE. No reverse table is
-- created: a second copy of a relation the graph already holds is a copy that
-- can drift, and §5.5's whole point is that the link is the evidence. One
-- declaration row joins `mq_indexes` (migration 017's contract: key shape, the
-- query it serves, its freshness, and that it never feeds ranking), and one
-- B-tree serves the read the new endpoint performs.
--
-- NO MATERIALIZED TABLE ALSO MEANS `ranking_never` HAS NOTHING TO ARGUE ABOUT:
-- the row takes the CHECK's default (`1`). An inverse relation is a lookup, never
-- a score — the same honesty note the co-occurrence table (014) and the registry
-- (017) already carry.
--
-- Timestamps: unchanged, RFC3339 UTC TEXT via the 001 DEFAULT expression.

-- The read is `WHERE source_id = ?` over a table whose only index today is
-- `fact_id` (001): without this, "which facts cite source S" is a full scan of
-- every evidence row once per read.
CREATE INDEX IF NOT EXISTS idx_mq_fact_evidence_source
    ON mq_fact_evidence(source_id);

-- The declaration (one row per index, `name` is the identity — migration 017).
-- `INSERT OR IGNORE` so a re-applied file never duplicates or rewrites it.
INSERT OR IGNORE INTO mq_indexes (name, key_shape, serves_query, freshness_contract) VALUES
    ('evidence_inverse',
     'mq_fact_evidence.source_id (the fact -> evidence edge read backwards), plus mq_code_symbols.file_id -> projected code_symbol node -> mq_edges ends',
     '/source/<id>/facts and /file/facts — which facts cite a source, and which facts a repo-relative path reaches',
     'fresh on capture: the evidence row (and the bridge edge quipu_link writes) IS the index; a reader never mints one');
