-- Mnemora-Quipu — manifest registry + post-commit job queue (Task T7 [S15,S10];
-- F3d). Contracts: docs/plan.md §2 (D17 git axis S1, D25 freshness,
-- D26 manifests/version pinning, D27-PA3 post-commit evidence jobs) and §4
-- (`mq_libraries`, `mq_library_adoptions`); odd/tasks/plan-v1.md T7.
--
-- SCOPE NOTE: no bridge edges, no retrieval tables, no context7 wiring — the
-- job executor that consumes `mq_sync_jobs` runs AFTER the commit in the
-- caller (D27-PA3: the engine never performs network work inside a
-- transaction).
--
-- DEVIATION (adoption identity): the T7 sketch writes
-- `UNIQUE(scope_id, manifest_path, library_id)` while the same task also
-- requires "adopt same library, new version → new row, old row effective by
-- declared_at, latest query returns new". Those two cannot both hold: a
-- 3-column identity forbids the history row the bump must append. The
-- uniqueness key therefore includes the version, which is the only shape that
-- keeps every required behaviour — a bump appends a row (history preserved,
-- never UPDATE), and re-scanning the same version is idempotent. "Latest" is
-- `ORDER BY declared_at DESC, id DESC`, so declared_at is the ordering axis
-- while the row id breaks same-millisecond ties deterministically.
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression.

-- One library identity per (scope, ecosystem, name): the registry row that
-- adoptions point at. The ecosystem CHECK list is the frozen v1 manifest set of
-- D26 (4 + C-family); extending it is a new migration, never an in-place
-- widening.
CREATE TABLE IF NOT EXISTS mq_libraries (
    id         INTEGER PRIMARY KEY,
    scope_id   TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    name       TEXT NOT NULL,
    ecosystem  TEXT NOT NULL CHECK (ecosystem IN
        ('npm','cargo','go','pip','cmake','maven','gradle','composer','rubygems')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CONSTRAINT uniq_mq_libraries_identity UNIQUE (scope_id, ecosystem, name)
);

-- Append-only adoption log (D25 spirit: no UPDATE, history preserved). One row
-- per (scope, manifest, library, version); a version bump inserts a new row and
-- the older rows stay as adoption history. `declared_at` defaults to the scan
-- time, so the newest row is the currently effective adoption.
-- `adopted_from_commit` is filled by the D17-S1 attribution
-- (`registry::backfill_adopted_from_commit`); NULL means "not attributed yet",
-- never "no commit".
CREATE TABLE IF NOT EXISTS mq_library_adoptions (
    id                  INTEGER PRIMARY KEY,
    scope_id            TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    library_id          INTEGER NOT NULL REFERENCES mq_libraries(id),
    manifest_path       TEXT NOT NULL,
    version             TEXT NOT NULL,
    version_policy      TEXT NOT NULL CHECK (version_policy IN ('pinned','range')),
    declared_at         TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    adopted_from_commit TEXT,
    CONSTRAINT uniq_mq_library_adoptions_identity
        UNIQUE (scope_id, manifest_path, library_id, version)
);

-- Latest-adoption lookup: per (manifest, library) ordered by declared_at.
CREATE INDEX IF NOT EXISTS idx_mq_library_adoptions_latest
    ON mq_library_adoptions(scope_id, manifest_path, library_id, declared_at);

-- History lookup per library (all manifests that adopted it).
CREATE INDEX IF NOT EXISTS idx_mq_library_adoptions_library
    ON mq_library_adoptions(library_id);

-- Post-commit work queue (D27-PA3). The engine only ENQUEUES here; a job is
-- executed after the transaction commits, by the caller/daemon, and never as
-- part of a write. `attempts` counts dequeues (one per attempt), `last_error`
-- keeps the failure of the last attempt, and re-enqueueing a failed job is an
-- explicit caller action — the engine never auto-retries.
CREATE TABLE IF NOT EXISTS mq_sync_jobs (
    id           INTEGER PRIMARY KEY,
    scope_id     TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    job_kind     TEXT NOT NULL CHECK (job_kind IN ('evidence_fetch','revalidation_sweep')),
    payload_json TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued','running','done','failed')),
    attempts     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    started_at   TEXT,
    completed_at TEXT,
    last_error   TEXT
);

-- FIFO drain of queued jobs per scope.
CREATE INDEX IF NOT EXISTS idx_mq_sync_jobs_queue
    ON mq_sync_jobs(scope_id, status, id);
