-- Mnemora-Quipu — curated capture identity backstops (Task T4 [S1,S3,S4]; F2).
-- Contracts: docs/plan.md D9/D11/D25/D27; odd/tasks/plan-v1.md T4.
--
-- SCOPE NOTE: the builder's resolver is deterministic (normalized name →
-- alias); these indexes are the schema-level backstops that keep the
-- invariants true even for a direct SQL writer. No table rebuild: only new
-- nullable columns and new indexes.
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression (untouched).

-- Entity identity (D9/S13): one node per (scope, type, normalized name). The
-- knowledge builder resolves across types first (a name that matches several
-- labels fails closed as ambiguous), so this index forbids the same-type fork
-- the resolver would otherwise have to dedupe forever.
CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_nodes_identity
    ON mq_nodes(scope_id, node_type, normalized_name);

-- Operation-id idempotency (Engram pattern, claude-mem capture keys):
-- sha256(operation_id), NULL for captures without an explicit key. The UNIQUE
-- index is partial so any number of NULL (unkeyed) facts coexist.
ALTER TABLE mq_facts ADD COLUMN operation_fp TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_facts_operation_fp
    ON mq_facts(scope_id, operation_fp)
    WHERE operation_fp IS NOT NULL;

-- Content fingerprint (claude-mem pattern): sha256(subject + predicate +
-- object + fact_text), used for content-hash dedupe when no operation id is
-- supplied. Not UNIQUE: historical/disputed rows may share a fingerprint, and
-- the builder picks the active one deterministically.
ALTER TABLE mq_facts ADD COLUMN content_fp TEXT;

CREATE INDEX IF NOT EXISTS idx_mq_facts_content_fp
    ON mq_facts(scope_id, content_fp);

-- Source identity (S9 provenance): one mq_sources row per
-- (scope, source_type, uri, content_hash). sqlite treats NULLs as distinct in
-- a UNIQUE index, so the expression folds "no hash" to '' to keep the
-- dedupe rule total.
CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_sources_identity
    ON mq_sources(scope_id, source_type, uri, COALESCE(content_hash, ''));
