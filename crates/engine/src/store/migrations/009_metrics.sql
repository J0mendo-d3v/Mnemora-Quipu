-- Mnemora-Quipu — observability: persisted metric events (T12 hardening;
-- contracts docs/plan.md §2 D18/D28 and odd/tasks/plan-v1.md T12).
--
-- WHY A TABLE (and not just log lines): the brain is observable in STATE but
-- not in BEHAVIOUR — `/health` and `/status` answer "is it up?" but nothing
-- answers "how long did syncs take today?". Metric events therefore outlive
-- the process they describe, so a restart does not erase the operational
-- history the operator is looking at.
--
-- SCOPE NOTE (no trigger, no FK):
--   * RETENTION is enforced by the writer, never by a trigger: the store
--     keeps at most `METRIC_RETENTION_PER_SERIES` (5000) newest rows per
--     `(scope_id, name)` inside the same `BEGIN IMMEDIATE` transaction that
--     appends the new row (`Store::record_metric`). A trigger would trim on
--     every writer, including fixtures and future bulk importers, and could
--     not be documented as one rule in one place.
--   * NO FOREIGN KEY on `scope_id`: these rows are diagnostic, so a metric
--     append must never be able to fail on scope bookkeeping (the daemon
--     records best-effort and swallows the error, D18 single writer). The
--     column stays nullable for the same reason — a future caller with no
--     resolved scope still has somewhere honest to write.
--
-- Timestamps: RFC3339 UTC TEXT written by the appending statement
-- (`strftime('%Y-%m-%dT%H:%M:%fZ','now')`, the 001 convention), which makes
-- `recorded_at >= <since>` a plain string range comparison.

CREATE TABLE IF NOT EXISTS mq_metric_events (
    id          INTEGER PRIMARY KEY,
    -- Canonical D10 scope id (`<project>@<sha256-8hex>`, mq_scopes.scope_id).
    scope_id    TEXT,
    -- Metric series name, e.g. `sync.duration_ms` or `request./search.duration_ms`.
    name        TEXT NOT NULL,
    -- Observed value in the series' own unit (ms, count, 1 for an error flag).
    value       REAL NOT NULL,
    -- RFC3339 UTC instant the value was observed.
    recorded_at TEXT NOT NULL
);

-- Series lookup: one `(scope, name)` range scan ordered by time, which is
-- exactly what the retention trim and the `since` window both read.
CREATE INDEX IF NOT EXISTS idx_mq_metric_events_series
    ON mq_metric_events(scope_id, name, recorded_at);
