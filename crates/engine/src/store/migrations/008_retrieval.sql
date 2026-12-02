-- Mnemora-Quipu — retrieval indexes (Task T10 [S16,S3]; F6). Contracts:
-- docs/plan.md §2 (D8 no-ML retrieval = FTS5 + graph traversal + RRF; D28
-- token economy, P4 cost-ordered retrieval) and §4 ("FTS5 external-content
-- tables with column-scoped triggers", cited: claude-mem database doc);
-- odd/tasks/plan-v1.md T10.
--
-- SCOPE NOTE (indexes only): no retrieval code lives here, no bridge table
-- (D4 bridge writes are `quipu_link`'s, T9), no daemon/HTTP surface. The three
-- indexes below are written by triggers only — the SQLite-side truth of the
-- graph stays in the base tables (D18 one writer).
--
-- CONTENT MODEL. The three tables are FTS5 *contentless* indexes
-- (`content = ''`): they store trigrams and rowid, never a second copy of the
-- text (D28-P2 "references over copies"). Each index is keyed by the base
-- table's implicit `rowid`; the base tables are plain rowid tables, so no
-- mapping column is needed. Because the content lives only in the base table,
-- every mutation must tell the index what changed — which is exactly what the
-- column-scoped triggers below do, and why a missed trigger is a visible
-- correctness bug rather than a slow rebuild.
--
-- `contentless_delete = 1` (SQLite >= 3.43; bundled runtime is 3.49.2) is
-- what makes the ordinary `DELETE FROM <fts> WHERE rowid = ?` form legal on a
-- contentless table: a delete trigger can evict the old trigrams, so an
-- UPDATE is delete+insert and never leaves the previous name searchable.
--
-- TOKENIZER. `tokenize = 'trigram'` (Engram's partial-name pattern) indexes
-- every 3-character window, so a query for any substring of length >= 3 hits
-- even when it starts inside a word (`gres` finds `PostgresAdapter`, `LitePer`
-- finds `SQLitePersister`). Consequence to know: terms shorter than 3
-- characters produce no trigrams and match nothing — retrieval never silently
-- widens a short term into a `LIKE` scan (D28-P4 cost order).
--
-- DEVIATION FROM THE T10 HANDOFF (observed, not preferred): the handoff asked
-- for `detail='none'` on these tables. With the trigram tokenizer, SQLite
-- rejects every multi-token query under `detail='none'` (`fts5: phrase queries
-- are not supported (detail!=full)`), i.e. every term of 4+ characters — the
-- only terms a trigram index exists for. `detail` therefore keeps its default
-- (`full`), which is what enables the partial-name matches this index is for.
-- Reported to the parent; the column-scoped trigger requirement is untouched.
--
-- BACKFILL. Migrations 001-007 may already hold nodes/facts/symbols (T4/T5
-- data). A newly created FTS5 table starts empty, so the same migration fills
-- it from the base tables — a retrieval index that silently ignores everything
-- captured before F6 would be wrong, not merely slow. The triggers keep it
-- current afterwards; re-running is unnecessary because the migration runner
-- applies each version exactly once.

-- Knowledge nodes: the human-readable name is what an agent searches for.
CREATE VIRTUAL TABLE IF NOT EXISTS mq_nodes_fts USING fts5(
    name,
    content = '',
    content_rowid = 'rowid',
    tokenize = 'trigram',
    contentless_delete = 1
);

CREATE TRIGGER IF NOT EXISTS mq_nodes_fts_ai AFTER INSERT ON mq_nodes BEGIN
    INSERT INTO mq_nodes_fts (rowid, name) VALUES (new.rowid, new.canonical_name);
END;

-- COLUMN-SCOPED (the cited claude-mem lesson): re-index only when the indexed
-- column itself changed. A status flip or an attribute edit must not churn the
-- index — and, more importantly, must not be able to lose an entry through a
-- delete+insert pair that a later failure rolls back separately.
CREATE TRIGGER IF NOT EXISTS mq_nodes_fts_au AFTER UPDATE OF canonical_name ON mq_nodes BEGIN
    DELETE FROM mq_nodes_fts WHERE rowid = old.rowid;
    INSERT INTO mq_nodes_fts (rowid, name) VALUES (new.rowid, new.canonical_name);
END;

CREATE TRIGGER IF NOT EXISTS mq_nodes_fts_ad AFTER DELETE ON mq_nodes BEGIN
    DELETE FROM mq_nodes_fts WHERE rowid = old.rowid;
END;

-- Facts: `fact_text` is the only indexed column and it is nullable, so every
-- trigger guards on NULL — an evidence-only fact (subject/predicate/object
-- with no rendered sentence) must not occupy an index row that can never
-- match a term.
CREATE VIRTUAL TABLE IF NOT EXISTS mq_facts_fts USING fts5(
    fact_text,
    content = '',
    content_rowid = 'rowid',
    tokenize = 'trigram',
    contentless_delete = 1
);

CREATE TRIGGER IF NOT EXISTS mq_facts_fts_ai AFTER INSERT ON mq_facts
WHEN new.fact_text IS NOT NULL BEGIN
    INSERT INTO mq_facts_fts (rowid, fact_text) VALUES (new.rowid, new.fact_text);
END;

-- Column-scoped, and NULL-safe in both directions: NULL -> text indexes the
-- new value, text -> NULL evicts the old one.
CREATE TRIGGER IF NOT EXISTS mq_facts_fts_au AFTER UPDATE OF fact_text ON mq_facts BEGIN
    DELETE FROM mq_facts_fts WHERE rowid = old.rowid AND old.fact_text IS NOT NULL;
    INSERT INTO mq_facts_fts (rowid, fact_text)
        SELECT new.rowid, new.fact_text WHERE new.fact_text IS NOT NULL;
END;

CREATE TRIGGER IF NOT EXISTS mq_facts_fts_ad AFTER DELETE ON mq_facts BEGIN
    DELETE FROM mq_facts_fts WHERE rowid = old.rowid AND old.fact_text IS NOT NULL;
END;

-- Code symbols: both halves of the symbol identity are searchable (D13) — the
-- short `name` for "where is authGuard" and the `qualified_name` for
-- "src/auth.ts#authGuard". Both are NOT NULL, so no NULL guards are needed.
CREATE VIRTUAL TABLE IF NOT EXISTS mq_code_symbols_fts USING fts5(
    name,
    qualified_name,
    content = '',
    content_rowid = 'rowid',
    tokenize = 'trigram',
    contentless_delete = 1
);

CREATE TRIGGER IF NOT EXISTS mq_code_symbols_fts_ai AFTER INSERT ON mq_code_symbols BEGIN
    INSERT INTO mq_code_symbols_fts (rowid, name, qualified_name)
        VALUES (new.rowid, new.name, new.qualified_name);
END;

CREATE TRIGGER IF NOT EXISTS mq_code_symbols_fts_au
AFTER UPDATE OF name, qualified_name ON mq_code_symbols BEGIN
    DELETE FROM mq_code_symbols_fts WHERE rowid = old.rowid;
    INSERT INTO mq_code_symbols_fts (rowid, name, qualified_name)
        VALUES (new.rowid, new.name, new.qualified_name);
END;

CREATE TRIGGER IF NOT EXISTS mq_code_symbols_fts_ad AFTER DELETE ON mq_code_symbols BEGIN
    DELETE FROM mq_code_symbols_fts WHERE rowid = old.rowid;
END;

-- Backfill the three indexes from data captured before F6.
INSERT INTO mq_nodes_fts (rowid, name) SELECT rowid, canonical_name FROM mq_nodes;

INSERT INTO mq_facts_fts (rowid, fact_text)
    SELECT rowid, fact_text FROM mq_facts WHERE fact_text IS NOT NULL;

INSERT INTO mq_code_symbols_fts (rowid, name, qualified_name)
    SELECT rowid, name, qualified_name FROM mq_code_symbols;
