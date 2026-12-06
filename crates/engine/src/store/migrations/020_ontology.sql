-- Mnemora-Quipu — the declared ontology + the `ontology_term` review kind
-- (round v1.8.0, T3 [S6,S7]; odd/tasks/v18-resolution-kag.md S6; docs/review/
-- MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md §5.2).
--
-- WHAT KAG §5.2 IS, AND WHAT IT IS NOT (the adoption rule of this round): KAG's
-- schema-constrained extractor loads a project schema from a `SchemaClient` and
-- feeds it to an NER + relation-extraction pipeline, so the schema narrows what a
-- MODEL may emit. There is no model here (D8/D9) and no extractor: the agent
-- authors facts through capture. So the piece adopted is the DECLARATION, not the
-- constraint machinery — a vocabulary of predicates and node types, checked
-- deterministically at the write boundary, whose only consequence is that a term
-- nobody declared goes to a human.
--
-- THE RULE (S6): a capture whose predicate or node type is outside the
-- vocabulary is NOT rejected. The fact is still written (a novel predicate is
-- exactly the Complementary case: `lifecycle_state = candidate`), and an
-- `ontology_term` review candidate is queued. Accepting that candidate either
-- DECLARES the term or records it as a SYNONYM of an existing one (D15: the
-- human decides which; nothing auto-merges a vocabulary).
--
-- WHAT IS SEEDED, AND WHY THE SEED IS NOT IN THIS FILE: the vocabulary starts as
-- what the store already says — every distinct `mq_facts.predicate` (already
-- stored normalized by the capture writer) and every distinct
-- `mq_nodes.node_type`. That seed runs in Rust (`ontology::seed_vocabulary`) the
-- moment a store OPENS, right after migrations, and it is idempotent. Keeping it
-- out of the DDL is deliberate: a migration runs exactly once, so a seed inside
-- it would declare only the terms that existed at upgrade time and never the ones
-- the graph has used since. Re-running the seed at every open makes the
-- declaration track the graph's own history instead of a single instant, which is
-- what "seeded from the predicates already present" has to mean in a store that
-- keeps being written.
--
-- THE VOCABULARY IS SCHEMA DATA, LIKE THE INDEX REGISTRY (017): one set of rows
-- shared by every scope, written by this migration and by a reviewer's decision,
-- read by the capture check. It holds WORDS, never content — no fact text, no
-- subject, no evidence — so sharing it across scopes discloses nothing the
-- schema does not already state.
--
-- `synonym_of` is the D15 "or it is the same term" answer, stored as a reference
-- to the term it means: a synonym row is a DECLARED equivalence the reviewer
-- made, never a similarity score. Nothing computes it (D8).
--
-- WHY THE REVIEW KIND IS ADDED BY A TABLE REBUILD: migration 003 froze
-- `mq_review_candidates.kind` as a CHECK list, so a new kind is the twelve-step
-- rebuild — the cost 015 avoided by adding a table for a free-form word. Here the
-- CHECK is the whole point (PA7: the queue's kinds are a typed vocabulary, and a
-- free-form kind would let any caller file an unhandled proposal), so the
-- rebuild is paid once, with every row, column and id preserved.
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression.

CREATE TABLE IF NOT EXISTS mq_ontology_terms (
    id           INTEGER PRIMARY KEY,
    -- Which vocabulary this term belongs to (`mq_facts.predicate` or
    -- `mq_nodes.node_type`): the two live in separate domains and a term is
    -- declared for one of them, never both by accident.
    kind         TEXT NOT NULL CHECK (kind IN ('predicate','node_type')),
    -- The declared term, normalized (lower case, trimmed, internal whitespace
    -- collapsed) so a lookup is an exact comparison.
    term         TEXT NOT NULL CHECK (length(term) > 0),
    -- Who declared it: `seed` (the open-time seed, from what the store holds),
    -- `capture` (reserved: no v1.8 path declares at capture time) or `review` (a
    -- reviewer accepted an `ontology_term` candidate, primary term or synonym).
    declared_by  TEXT NOT NULL CHECK (declared_by IN ('seed','capture','review')),
    -- A synonym is the same term by declaration: the row it points at is the
    -- declared meaning. NULL for a primary term.
    synonym_of   INTEGER REFERENCES mq_ontology_terms(id),
    declared_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- One declaration per (kind, term): a term cannot mean two things, and a
    -- re-declaration is an update, never a second row.
    CONSTRAINT uniq_mq_ontology_terms_identity UNIQUE (kind, term)
);

-- The lookup the capture check performs, per kind.
CREATE INDEX IF NOT EXISTS idx_mq_ontology_terms_lookup
    ON mq_ontology_terms(kind, term);

-- The seed ITSELF is not here (see the header): `ontology::seed_vocabulary` runs
-- it at every store open, so the declaration follows the graph instead of one
-- migration instant.

-- The review-kind rebuild (003's CHECK list, widened by exactly one literal).
CREATE TABLE mq_review_candidates_rebuilt (
    id           INTEGER PRIMARY KEY,
    scope_id     TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    kind         TEXT NOT NULL CHECK (kind IN
        ('identity_merge','dedup','observed_in','fact_revalidation','rename_merge',
         'ontology_term')),
    status       TEXT NOT NULL DEFAULT 'pending' CHECK (status IN
        ('pending','approved','rejected','dismissed')),
    payload_json TEXT NOT NULL,
    proposed_a   TEXT,
    proposed_b   TEXT,
    reason       TEXT,
    provenance   TEXT NOT NULL CHECK (provenance IN ('deterministic','derived')),
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    decided_at   TEXT,
    decided_by   TEXT
);

INSERT INTO mq_review_candidates_rebuilt
    (id, scope_id, kind, status, payload_json, proposed_a, proposed_b, reason,
     provenance, created_at, decided_at, decided_by)
SELECT id, scope_id, kind, status, payload_json, proposed_a, proposed_b, reason,
       provenance, created_at, decided_at, decided_by
  FROM mq_review_candidates;

DROP TABLE mq_review_candidates;
ALTER TABLE mq_review_candidates_rebuilt RENAME TO mq_review_candidates;

-- 003's queue index, recreated on the rebuilt table (DROP TABLE takes it along).
CREATE INDEX IF NOT EXISTS idx_mq_review_candidates_queue
    ON mq_review_candidates(scope_id, status, kind);
