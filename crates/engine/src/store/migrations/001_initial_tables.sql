-- Mnemora-Quipu — schema v0 core tables (Task T1 [S14,S1]; F1a core store).
-- Contracts: docs/plan.md §4; odd/tasks/plan-v1.md T1; column DSN/D18 rules.
-- OUT OF SCOPE here (later tasks, unchanged v0 contract): mq_scope_bindings (T2),
-- mq_episode_refs (T3 + evidence FK), mq_review_candidates / mq_access_log and
-- the occurrence_count column split (T3, D27-PA5), mq_libraries (T7), FTS5
-- tables and code-graph tables (T5).

-- Timestamps: every time column is RFC3339 UTC TEXT, produced by the DEFAULT
-- expression
--   strftime('%Y-%m-%dT%H:%M:%fZ','now')   e.g. '2026-12-01T12:34:56.789Z'
-- SQLite has no timezone-aware storage type; RFC3339 TEXT is sortable,
-- human-readable and portable across tooling. NOTE: '%f' yields SS.mmm so it
-- replaces the seconds, never combine with '%S'.
-- Trust provenance columns (provenance, role, extracted/source ids) carry no
-- defaults on purpose: capture code must choose them deliberately.

CREATE TABLE IF NOT EXISTS mq_schema_migrations (
    version    INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE IF NOT EXISTS mq_scopes (
    id                INTEGER PRIMARY KEY,
    owner_user_id     TEXT NOT NULL,
    visibility_policy TEXT NOT NULL,
    sync_policy       TEXT NOT NULL,
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE IF NOT EXISTS mq_nodes (
    id              INTEGER PRIMARY KEY,
    scope_id        INTEGER NOT NULL REFERENCES mq_scopes(id),
    node_type       TEXT NOT NULL,
    canonical_name  TEXT NOT NULL,
    normalized_name TEXT NOT NULL,
    attributes_json TEXT NOT NULL DEFAULT '{}',
    summary         TEXT,
    status          TEXT NOT NULL DEFAULT 'active',
    created_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE IF NOT EXISTS mq_edges (
    id              INTEGER PRIMARY KEY,
    scope_id        INTEGER NOT NULL REFERENCES mq_scopes(id),
    source_node_id  INTEGER NOT NULL REFERENCES mq_nodes(id),
    target_node_id  INTEGER NOT NULL REFERENCES mq_nodes(id),
    relation_type   TEXT NOT NULL,
    fact_text       TEXT,
    attributes_json TEXT NOT NULL DEFAULT '{}',
    -- provenance domain frozen by T1: extracted | curated | derived
    provenance      TEXT NOT NULL CHECK (provenance IN ('extracted','curated','derived')),
    valid_from      TEXT,
    valid_to        TEXT,
    recorded_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    invalidated_at  TEXT,
    confidence      REAL NOT NULL,
    status          TEXT NOT NULL DEFAULT 'active',
    created_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- v0 edge identity: one row per (source, target, relation_type); the capture
-- layer dedups through it. TODO(D13, T5): when the code graph lands, edge
-- dedup extends with source/target position —
--   UNIQUE(source_node_id, target_node_id, relation_type, line, col)
-- (pattern cited from codegraph; single knowledge-graph relation stays v0).
CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_edges_identity
    ON mq_edges(source_node_id, target_node_id, relation_type);

CREATE INDEX IF NOT EXISTS idx_mq_edges_scope ON mq_edges(scope_id);
CREATE INDEX IF NOT EXISTS idx_mq_edges_source ON mq_edges(source_node_id);
CREATE INDEX IF NOT EXISTS idx_mq_edges_target ON mq_edges(target_node_id);

CREATE TABLE IF NOT EXISTS mq_facts (
    id                INTEGER PRIMARY KEY,
    scope_id          INTEGER NOT NULL REFERENCES mq_scopes(id),
    subject_node_id   INTEGER NOT NULL REFERENCES mq_nodes(id),
    predicate         TEXT NOT NULL,
    object_node_id    INTEGER REFERENCES mq_nodes(id),
    object_value      TEXT,
    fact_text         TEXT,
    valid_from        TEXT,
    valid_to          TEXT,
    recorded_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    invalidated_at    TEXT,
    confidence        REAL NOT NULL,
    -- D25 freshness/lifecycle defaults (capture-time): a newly captured fact
    -- enters review-neutral 'candidate' lifecycle with 'active' derived
    -- freshness; the freshness engine (T3+, D25) owns every later transition.
    lifecycle_state   TEXT NOT NULL DEFAULT 'candidate'
        CHECK (lifecycle_state IN
            ('candidate','supported','validated','disputed','superseded','at_review')),
    derived_freshness TEXT NOT NULL DEFAULT 'active'
        CHECK (derived_freshness IN ('active','needs_review','expired','orphaned')),
    expires_at        TEXT,
    superseded_by     INTEGER REFERENCES mq_facts(id),
    attributes_json   TEXT NOT NULL DEFAULT '{}',
    created_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at        TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_mq_facts_scope_freshness ON mq_facts(scope_id, derived_freshness);
CREATE INDEX IF NOT EXISTS idx_mq_facts_scope_lifecycle ON mq_facts(scope_id, lifecycle_state);
CREATE INDEX IF NOT EXISTS idx_mq_facts_expires_at ON mq_facts(expires_at);
CREATE INDEX IF NOT EXISTS idx_mq_facts_subject ON mq_facts(subject_node_id);
CREATE INDEX IF NOT EXISTS idx_mq_facts_object ON mq_facts(object_node_id);

CREATE TABLE IF NOT EXISTS mq_fact_evidence (
    id                INTEGER PRIMARY KEY,
    fact_id           INTEGER NOT NULL REFERENCES mq_facts(id),
    source_id         INTEGER REFERENCES mq_sources(id),
    -- episode_ref_id: FK lands with T3 (mq_episode_refs); held as the opaque
    -- Engram observation id partner until that migration exists.
    episode_ref_id    TEXT,
    evidence_kind     TEXT NOT NULL,
    source_locator    TEXT,
    excerpt_hash      TEXT,
    observed_at       TEXT,
    extraction_run_id TEXT,
    role              TEXT NOT NULL
        CHECK (role IN ('created_by','direct','corroborative','contradictory','derived'))
);

CREATE INDEX IF NOT EXISTS idx_mq_fact_evidence_fact ON mq_fact_evidence(fact_id);

CREATE TABLE IF NOT EXISTS mq_sources (
    id            INTEGER PRIMARY KEY,
    scope_id      INTEGER NOT NULL REFERENCES mq_scopes(id),
    source_type   TEXT NOT NULL,
    uri           TEXT NOT NULL,
    content_hash  TEXT,
    version       TEXT,
    first_seen_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    last_seen_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_mq_sources_scope ON mq_sources(scope_id);

CREATE TABLE IF NOT EXISTS mq_source_versions (
    id            INTEGER PRIMARY KEY,
    source_id     INTEGER NOT NULL REFERENCES mq_sources(id),
    content_hash  TEXT,
    version_label TEXT,
    observed_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE INDEX IF NOT EXISTS idx_mq_source_versions_source ON mq_source_versions(source_id);

CREATE TABLE IF NOT EXISTS mq_aliases (
    id               INTEGER PRIMARY KEY,
    scope_id         INTEGER NOT NULL REFERENCES mq_scopes(id),
    node_id          INTEGER NOT NULL REFERENCES mq_nodes(id),
    normalized_alias TEXT NOT NULL,
    kind             TEXT NOT NULL,
    -- T1 alias identity: one row per (scope, node, normalized alias, kind).
    CONSTRAINT uniq_mq_aliases_identity
        UNIQUE (scope_id, node_id, normalized_alias, kind)
);

CREATE INDEX IF NOT EXISTS idx_mq_aliases_scope_alias
    ON mq_aliases(scope_id, normalized_alias);
