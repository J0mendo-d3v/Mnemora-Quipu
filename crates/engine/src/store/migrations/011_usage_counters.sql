-- Mnemora-Quipu — usage counters: served reads, measured honestly (task C1
-- [S1]; odd/tasks/usage-metrics-and-hooks.md).
--
-- WHY A TABLE OF ITS OWN (and not the metric events of 009): "is this brain
-- paying off?" is answered by volume — how often a project was read and how
-- many bytes those answers cost — not by a distribution over a window. A
-- counter therefore accumulates for the life of the brain: one row per
-- `(scope, kind)`, upserted in place, readable by one indexed lookup, and never
-- trimmed (`METRIC_RETENTION_PER_SERIES` is the 009 event log's rule, not this
-- one's: "how many reads in total" must not forget the first 5000).
--
-- WHAT IS COUNTED (S1/S4, no invented numbers):
--   * `calls` — served reads of one reading endpoint, one per successful
--     answer. A rejected request (4xx/5xx) is not a served read and accrues
--     nothing.
--   * `bytes_served` — the exact byte length of the payload the caller
--     received, measured by the same serialized-JSON rule as the D28-P5 budget
--     checks (`serde_json::to_vec` of the returned value, which is byte for
--     byte the HTTP body `Response::json` writes).
--   There is deliberately NO "tokens saved" column: a counterfactual estimate
--   is a deferred decision (L2), and a number nothing measures would turn the
--   product copy into a lie.
--
-- KIND VOCABULARY (closed CHECK list): the daemon's endpoint identity
-- (`endpoint_key` in crates/daemon/src/api.rs) of every reading tool's read
-- side plus `/decisions` — the same keys the 009 request series embed, so a
-- counter can never be filed under a name the metric log would call something
-- else. Extending the list is a migration; there is no free-form kind, so the
-- daemon cannot inflate the table with caller-supplied names.
--
-- SCOPE (FK, unlike 009): `scope_id` is the integer `mq_scopes` row. Usage is
-- attributed to one project, and a counter naming no project is a number
-- nobody can act on; the foreign key makes that structural. The writer still
-- never CREATES a scope row — accounting is not a write to the graph — so a
-- read of an unwritten scope keeps answering and simply accrues nothing.
--
-- Retention: none by design. The table is bounded by (scopes × vocabulary),
-- not by traffic.
--
-- No timestamp column: both columns are monotonic totals. "When did it accrue?"
-- is the 009 event series' question, and asking it twice would mean two
-- sources of truth for one number.

CREATE TABLE IF NOT EXISTS mq_usage (
    id           INTEGER PRIMARY KEY,
    -- Canonical scope row (mq_scopes.id) the reads were served for.
    scope_id     INTEGER NOT NULL REFERENCES mq_scopes(id),
    -- Reading endpoint identity; frozen v1 vocabulary (see the note above).
    kind         TEXT NOT NULL CHECK (kind IN
        ('/summary','/search','/graph/query','/trace','/review','/status','/decisions')),
    -- Served reads accrued for this (scope, kind); the upsert increments it.
    calls        INTEGER NOT NULL DEFAULT 0,
    -- Bytes of the returned payloads, summed (D28-P5 measurement).
    bytes_served INTEGER NOT NULL DEFAULT 0,
    -- Upsert basis: one row per scope and kind, so the append is an UPDATE and
    -- a reader never sums an append log. Also the index the totals scan uses.
    UNIQUE (scope_id, kind)
);
