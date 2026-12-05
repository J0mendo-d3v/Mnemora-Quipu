-- Mnemora-Quipu — usage-kind freedom: a counter table for the read kinds
-- migration 011's CHECK list cannot hold (round v1.5.0, T1 [S1,S3];
-- odd/tasks/v15-partners.md).
--
-- WHY THE KIND LIST HAD TO CHANGE: 011 closed `mq_usage.kind` with a CHECK list
-- of the seven v1 read kinds, so "every reading surface counts" (D28-P5) could
-- not cover a new read without a schema change. In SQLite a CHECK cannot be
-- ALTERed: widening it means the twelve-step table rebuild — create, copy,
-- drop, rename — which is exactly the destructive rewrite the confidence CHECK
-- of PR #1 paid for. This migration pays nothing of the sort: it ADDS a table
-- and touches no row of `mq_usage`.
--
-- THE ROUTING (one literal home per kind, in code):
--   * the seven frozen kinds of 011 keep accruing in `mq_usage`, so their rows
--     and every reader of them are untouched;
--   * a kind outside that list accrues here instead. `UsageKind` (engine
--     `store::usage`) is still the sole author of a kind literal — the enum
--     names it, no caller supplies it — so this table adds no vocabulary a
--     request could inflate.
--   Consequence, and the reason the totals are still ONE number: a
--   `(scope_id, kind)` pair lives in exactly one of the two tables (the writer
--   routes by kind), so `usage_totals` sums two DISJOINT sets and can never
--   count a read twice. `mq_usage` is the frozen v1 vocabulary; this table is
--   every kind after it.
--
-- NO VOCABULARY CHECK on `kind`: the freedom this table exists for is the point
-- (a few new reading surfaces must not cost a migration each). `D8` is
-- untouched — a kind is a stored word, not an inference — and the CHECK that
-- remains (`length(kind) > 0`) only refuses the empty string, which no reader
-- could attribute.
--
-- Same shape and the same rules as 011, deliberately: one upsert row per
-- `(scope_id, kind)` (the UNIQUE index is the upsert basis, so an append is an
-- UPDATE and a reader never sums an append log), `scope_id` foreign-keyed to
-- `mq_scopes` (accounting never creates a scope row, so an unwritten scope
-- simply accrues nothing), `calls` = served reads (a rejected request is not a
-- served read), `bytes_served` = the payload bytes the caller received, no
-- "tokens saved" estimate, no timestamp (both columns are monotonic totals; the
-- 009 event series owns "when"), and no retention rule (bounded by
-- scopes × kinds, not by traffic).
CREATE TABLE IF NOT EXISTS mq_usage_free (
    id           INTEGER PRIMARY KEY,
    -- Canonical scope row (mq_scopes.id) the reads were served for.
    scope_id     INTEGER NOT NULL REFERENCES mq_scopes(id),
    -- Reading endpoint identity of a kind that is not in 011's frozen list.
    kind         TEXT NOT NULL CHECK (length(kind) > 0),
    -- Served reads accrued for this (scope, kind); the upsert increments it.
    calls        INTEGER NOT NULL DEFAULT 0,
    -- Bytes of the returned payloads, summed (D28-P5 measurement).
    bytes_served INTEGER NOT NULL DEFAULT 0,
    -- Upsert basis and the index the per-kind listing scans.
    UNIQUE (scope_id, kind)
);
