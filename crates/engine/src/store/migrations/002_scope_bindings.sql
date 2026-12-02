-- Mnemora-Quipu — scope bindings + canonical scope id (Task T2 [S1,S4]; F1b).
-- Contracts: docs/plan.md §2 (D10 canonical resolver, D15 Engram↔Quipu binding
-- fail-closed) and §4 (`mq_scope_bindings`); odd/tasks/plan-v1.md T2.
--
-- DEVIATION from the task's literal `scope_id TEXT NOT NULL REFERENCES
-- mq_scopes(id)`: migration 001 gave mq_scopes an INTEGER surrogate `id`, and
-- an INTEGER-affinity parent key can never match a TEXT canonical id (the FK
-- would reject every binding under `foreign_keys = ON`). The canonical D10 id
-- therefore lands on mq_scopes as a UNIQUE text column, and the binding FKs
-- that column — same foreign-key intent, satisfied by the actual key type.

ALTER TABLE mq_scopes ADD COLUMN scope_id TEXT;

-- Canonical id uniqueness: also the FK parent key and the dedupe key that
-- makes `ensure_scope` (INSERT OR IGNORE + SELECT) idempotent per ScopeId.
CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_scopes_scope_id ON mq_scopes(scope_id);

-- Engram project ↔ Mnemora scope binding (D15). v1 scope_kind vocabulary is
-- frozen to 'engram' (D15/PA9: one external project source per version).
-- binding_state separates the live binding from its history; lookups read
-- 'active' only, so a superseded binding can never be resolved by accident.
CREATE TABLE IF NOT EXISTS mq_scope_bindings (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    scope_id         TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    scope_kind       TEXT NOT NULL CHECK (scope_kind IN ('engram')),
    external_project TEXT NOT NULL,
    binding_state    TEXT NOT NULL CHECK (binding_state IN ('active','superseded')),
    created_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    -- One row per (kind, external project, scope) triple: history keeps the
    -- superseded rows for the same project rather than overwriting them.
    CONSTRAINT uniq_mq_scope_bindings_identity
        UNIQUE (scope_kind, external_project, scope_id)
);

CREATE INDEX IF NOT EXISTS idx_mq_scope_bindings_lookup
    ON mq_scope_bindings(scope_kind, external_project, binding_state);
