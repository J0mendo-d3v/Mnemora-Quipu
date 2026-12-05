-- Mnemora-Quipu — materialized entity co-occurrence (round cooccurrence-seq4,
-- T1 [S1,S2]; RE doc §3.4/§9.2-9, odd/tasks/cooccurrence-seq4.md).
--
-- WHAT THIS IS: an EXPLORATION structure, never a ranking signal. Hindsight
-- materializes `entity_cooccurrences` and reads it for the user-visible entity
-- graph ordered by `cooccurrence_count DESC`, while its recall graph arm scores
-- by shared entities — the frequency of two entities appearing together never
-- enters a score (§3.4 "nota de honestidad"). We adopt the same separation:
-- the table exists so a partnership read is one indexed lookup instead of a
-- `GROUP BY` over fact pairs, and nothing in `crates/engine/src/query.rs` reads
-- it (pinned by the HSI-022-shape test in `tests/cooccurrence.rs`).
--
-- THE PAIR IS UNORDERED: `(a, b)` and `(b, a)` are the same pair, so the writer
-- canonicalizes at insert time and the CHECK makes the ordering structural —
-- one direction can never be stored, so a reversed lookup can never miss a row.
-- The UNIQUE identity index is what makes the writer's `ON CONFLICT` upsert an
-- increment instead of a duplicate row.
--
-- `last_seen_fact_id` is the fact that caused the most recent increment: it is
-- the reference (D28-P2: ids, never copies) that explains why the pair holds
-- the count it holds.
--
-- DELIBERATELY NO FOREIGN KEY on `last_seen_fact_id`, unlike every other id
-- column here. A pair is an aggregate over TWO facts' worth of history, so it
-- cannot travel with one row: the cold archive (migration 013) moves a fact out
-- of `mq_facts` and preserves its id in `mq_facts_archive`, and a foreign key
-- would then either forbid that lossless move or (with a cascade) silently
-- delete a count nobody recomputed. The id therefore names a fact that lives in
-- one of the two tables, resolved by id in either; the count and the pair stay
-- hot, which is the point of materializing them.
--
-- NO count CHECK beyond positivity: `cooccurrence_count` is a number, not a
-- weight — it has a tope (it is a count), and the word "similarity" does not
-- appear anywhere in this schema (D8/S2: no similarity thresholds, no model; the
-- Hindsight trigram resolver machinery stays rejected).
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression, as everywhere.
CREATE TABLE IF NOT EXISTS mq_entity_cooccurrence (
    id                 INTEGER PRIMARY KEY,
    scope_id           INTEGER NOT NULL REFERENCES mq_scopes(id),
    -- Unordered pair, canonicalized: node_a < node_b.
    node_a             INTEGER NOT NULL REFERENCES mq_nodes(id),
    node_b             INTEGER NOT NULL REFERENCES mq_nodes(id),
    cooccurrence_count INTEGER NOT NULL CHECK (cooccurrence_count > 0),
    -- No FK: see the header note. The referenced fact may be cold (013 archive).
    last_seen_fact_id  INTEGER NOT NULL,
    updated_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CONSTRAINT uniq_mq_entity_cooccurrence_pair UNIQUE (scope_id, node_a, node_b),
    CONSTRAINT chk_mq_entity_cooccurrence_order CHECK (node_a < node_b)
);

-- Read path: `GET /entity/<id>/partners` resolves one side of the pair, ordered
-- by count. Two partial indexes would be the alternative; one plain index per
-- side keeps both directions indexed without a second shape.
CREATE INDEX IF NOT EXISTS idx_mq_entity_cooccurrence_a
    ON mq_entity_cooccurrence(scope_id, node_a, cooccurrence_count);

CREATE INDEX IF NOT EXISTS idx_mq_entity_cooccurrence_b
    ON mq_entity_cooccurrence(scope_id, node_b, cooccurrence_count);
