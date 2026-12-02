-- Mnemora-Quipu — F4 Engram reader cursor bookkeeping (task T8 [S6→D15]).
-- Contracts: docs/plan.md §4 (D24-H2/D27-PA9 episode refs, D15 bindings,
-- D25 evidence_orphan, D28-P1/P2 preview-first ingestion); task registry
-- `odd/tasks/plan-v1.md` T8.
--
-- SCOPE NOTE (no structural change to mq_episode_refs): migration 003 already
-- shipped the dual Engram identifiers and the scope-scoped identity
-- UNIQUE(engram_sync_id, scope_id) the reader upserts through, so the F4
-- reader adds no column there. It is a read-only HTTP reader (never POSTs or
-- PATCHes Engram) and never writes facts by itself (D24-H3); this migration
-- only adds the incremental pull cursor.
--
-- Timestamps: RFC3339 UTC TEXT produced by the caller's run clock
-- (`last_run_at`); the reader itself never invents a timestamp.

CREATE TABLE IF NOT EXISTS mq_reader_state (
    id          INTEGER PRIMARY KEY,
    -- Canonical D10 scope id (TEXT key of mq_scopes.scope_id).
    scope_id    TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    -- Reader/logical stream name (e.g. one per search filter), quoted because
    -- KEY is a SQL keyword.
    "key"       TEXT NOT NULL,
    -- Opaque cursor value of the last successful pull (caller-interpreted).
    last_cursor TEXT,
    -- RFC3339 UTC instant of the last pull; the promote stage uses this
    -- moment as the candidate `captured_at` fallback.
    last_run_at TEXT,
    notes       TEXT
);

-- One cursor row per (scope, stream): repeated pulls update in place.
CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_reader_state_identity
    ON mq_reader_state(scope_id, "key");
