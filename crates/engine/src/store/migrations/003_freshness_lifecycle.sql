-- Mnemora-Quipu — freshness + lifecycle substrate (Task T3 [S9,S13]; F1c).
-- Contracts: docs/plan.md §4 (D25 freshness, D27-PA5/PA7/PA9, D24-H2/H3) and
-- odd/tasks/plan-v1.md T3.
--
-- SCOPE NOTE (do not duplicate migration 001): the freshness/lifecycle columns
-- on mq_facts that T3's registry line lists — lifecycle_state,
-- derived_freshness, expires_at, superseded_by — already shipped with 001
-- (D25 capture-time defaults). This migration adds only what was still
-- missing: mq_episode_refs, mq_review_candidates, mq_access_log and the
-- evidence-merge counter mq_facts.occurrence_count (D27-PA5 split).
--
-- SCOPE NOTE (no table rebuild): mq_fact_evidence.episode_ref_id stays the
-- TEXT Engram observation-id partner it was in 001. A FOREIGN KEY from it to
-- mq_episode_refs.id would be type-incompatible (TEXT vs INTEGER PRIMARY KEY)
-- and repointing it would require a destructive table rebuild on live data;
-- the T8 Engram reader is the wiring step.
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression; new columns on
-- existing rows backfill from the constant DEFAULT (ALTER TABLE ADD COLUMN).

-- Engram episode references (D24-H2 dual IDs, D27-PA9 installed truth):
-- engram_observation_id is the API lookup key (`GET /observations/{id}` is
-- HTTP-only in Engram 3.7.2), engram_sync_id is the stable transport id. Both
-- are kept so a re-sync can be matched without an API call. Identity is
-- scope-scoped: UNIQUE(engram_sync_id, scope_id).
-- "where" is a reserved keyword and is quoted everywhere (curated What/Why/
-- Where capture metadata, S12/D9).
CREATE TABLE IF NOT EXISTS mq_episode_refs (
    id                    INTEGER PRIMARY KEY,
    scope_id              TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    engram_observation_id INTEGER NOT NULL,
    engram_sync_id        TEXT NOT NULL,
    engram_project        TEXT NOT NULL,
    captured_at           TEXT,
    what                  TEXT,
    why                   TEXT,
    "where"               TEXT,
    created_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at            TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CONSTRAINT uniq_mq_episode_refs_identity
        UNIQUE (engram_sync_id, scope_id)
);

-- Observation-id lookup path (fetch the ref for an Engram observation).
CREATE INDEX IF NOT EXISTS idx_mq_episode_refs_observation
    ON mq_episode_refs(engram_observation_id);

-- Review queue (D27-PA7 typed enum, D24-H3 quipu_link sole bridge author).
-- kinds/status/provenance CHECK lists are the frozen v1 vocabulary: extending
-- any of them is a new migration (the enum is versioned, never widened
-- in-place).
CREATE TABLE IF NOT EXISTS mq_review_candidates (
    id           INTEGER PRIMARY KEY,
    scope_id     TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    kind         TEXT NOT NULL CHECK (kind IN
        ('identity_merge','dedup','observed_in','fact_revalidation','rename_merge')),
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

-- Review-queue scan: pending candidates per scope, filtered by kind.
CREATE INDEX IF NOT EXISTS idx_mq_review_candidates_queue
    ON mq_review_candidates(scope_id, status, kind);

-- Access bookkeeping for ACT-R salience (D27-PA5). Rows are coalesced on
-- append by the store helper (`record_access` keeps at most 32 timestamps per
-- fact), so this is bounded hot-path history, not an audit log.
CREATE TABLE IF NOT EXISTS mq_access_log (
    id          INTEGER PRIMARY KEY,
    fact_id     INTEGER NOT NULL REFERENCES mq_facts(id),
    accessed_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Append + eviction both filter by fact_id.
CREATE INDEX IF NOT EXISTS idx_mq_access_log_fact
    ON mq_access_log(fact_id, id);

-- D27-PA5 counter split: occurrence_count counts evidence merges (how many
-- observed occurrences one fact absorbed). It is deliberately NOT the access
-- counter above — a read must never look like corroboration.
ALTER TABLE mq_facts ADD COLUMN occurrence_count INTEGER NOT NULL DEFAULT 0;
