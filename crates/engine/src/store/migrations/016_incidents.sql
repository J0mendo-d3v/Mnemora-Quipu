-- Mnemora-Quipu — the incident ledger: what failed, was missing or was
-- confusing in the user's OWN daily workflow (round v1.5.x, T1 [S1,S2,S3];
-- odd/tasks/incident-ledger.md).
--
-- WHAT THIS IS: a user of Mnemora records an incident deliberately, from their
-- own workflow, so the product's developer can improve it. It is NOT telemetry
-- and NOT auto-capture (S1): a row exists only because a human filed it, through
-- `mnemora incident` (T2) or `quipu_incident` (T3). Storage is local, in the
-- user's own database (S3) — this table is exported nowhere.
--
-- WHY A FIRST-CLASS TABLE, not a reuse of `mq_review_candidates`: an incident is
-- product feedback about Quipu, orthogonal to the graph's facts. It has its own
-- text, its own category, and its own lifecycle (`open|triaged|resolved|
-- dismissed`) that no fact review shares. The review queue integration is a
-- VIEW over the waiting rows: `/summary` counts them as the `incident` kind
-- beside the typed candidate kinds, which is why this table needs no `kind`
-- column and no payload_json.
--
-- THE TWO CHECKS ARE THE SECOND GATE. `category` and `status` are closed
-- vocabularies in code (`engine::incidents::CATEGORIES` / `STATUSES`), and the
-- CHECKs repeat them in data, so a hand-written INSERT cannot store a word no
-- reader can attribute. SQLite cannot ALTER a CHECK later, so both lists are
-- frozen here exactly like `mq_usage.kind` in migration 011.
--
-- STATUS MOVES ONLY THROUGH THE EXPLICIT TRANSITION (`engine::incidents::
-- resolve_incident`, reached by `--resolve` / `--dismiss`): there is deliberately
-- NO TRIGGER on this table and no automatic promotion of any row (S2). A
-- `triaged` row still waits — it is an acknowledged incident, not a closed one.
--
-- REDACTION HAPPENS BEFORE THE INSERT, not here: `text` and the values inside
-- `context_json` are already rewritten by the engine's one write-boundary
-- redactor (`engine::knowledge::redact_declared_private`) when they reach this
-- table, so nothing declared private is ever stored (S3). The `length(text) > 0`
-- CHECK refuses the empty text a redaction could leave behind.
CREATE TABLE IF NOT EXISTS mq_incidents (
    id           INTEGER PRIMARY KEY,
    -- Canonical scope row (mq_scopes.id) the incident belongs to; a filing
    -- creates the scope row it is filed in, so no incident is orphaned.
    scope_id     INTEGER NOT NULL REFERENCES mq_scopes(id),
    -- Product-feedback category (frozen list, S1/S2).
    category     TEXT NOT NULL CHECK (category IN ('bug', 'gap', 'confusion', 'perf')),
    -- What failed, was missing or was confusing, in the user's words (already
    -- redacted). The empty string is not an incident.
    text         TEXT NOT NULL CHECK (length(text) > 0),
    -- The session context the CLI cannot see (the tool that failed, the query
    -- that answered nothing, the resolved scope) as a JSON object; NULL when the
    -- filing carried none. Never a second copy of `text`.
    context_json TEXT,
    -- When it was filed (RFC3339 UTC, the format every instant in this project
    -- uses; the column owns the clock, no caller supplies it).
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- Lifecycle (frozen list): `open` on arrival; only `resolved`/`dismissed`
    -- leave the waiting count, and only the explicit transition writes them.
    status       TEXT NOT NULL DEFAULT 'open'
                 CHECK (status IN ('open', 'triaged', 'resolved', 'dismissed'))
);

-- The listing and the counts always filter (scope, status), so one composite
-- index serves both: a scope's waiting queue in filing order.
CREATE INDEX IF NOT EXISTS idx_incidents_scope_status
    ON mq_incidents (scope_id, status, id);
