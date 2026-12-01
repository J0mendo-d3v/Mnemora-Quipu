-- Mnemora-Quipu — code-graph anchor (Task T5 [S11,S15]; F3a). Contracts:
-- docs/plan.md §2 (D13 full-symbol code graph, deferred resolution,
-- rename-tolerant identity, filesystem-first fileDrift; D14 anchor pack
-- TS/JS/TSX) and §4 (`mq_files` content_hash/indexed_at/drift,
-- `unresolved_refs` typed lifecycle); odd/tasks/plan-v1.md T5.
--
-- SCOPE NOTE (T5 = anchor only): no bridge edges (D4 vocabulary lands with the
-- code→knowledge linker), no git attribution columns (T7 S1), no language
-- packs beyond the TS/JS/TSX anchor (T6), no FTS5 retrieval tables (T10).
--
-- NULLABILITY NOTE: the task line writes the tracked columns as bare `TEXT` /
-- `INTEGER`. They are declared NOT NULL here because every writer in
-- `codegraph.rs` supplies them and the identity/drift invariants are
-- meaningless without them: UNIQUE(scope_id, path) cannot dedupe NULL paths,
-- and a NULL content_hash can never be compared during a drift reconcile.
-- Provenance columns with a real "absent" meaning (docstring, signature,
-- visibility, last_verified, last_attempted_at, ref_qualifier) stay nullable.
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression.

-- One indexed source file (D13 filesystem-first reconcile unit).
-- `drift` is the persisted verdict of the last reconcile pass: `current`
-- (hash matches), `changed` (file edited since indexing), `missing` (file gone)
-- or `unknown` (path unreadable as a file — permissions, or a directory where
-- the file used to be). `unknown` is deliberately distinct from `missing` so a
-- stale row never looks deleted (no auto-delete, S9/D25 delicacy).
-- codegraph-review citations: fileDrift states, content-hash churn detection.
CREATE TABLE IF NOT EXISTS mq_files (
    id           INTEGER PRIMARY KEY,
    scope_id     TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    path         TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    language     TEXT NOT NULL,
    size         INTEGER NOT NULL,
    indexed_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    drift        TEXT NOT NULL DEFAULT 'unknown'
        CHECK (drift IN ('current','changed','missing','unknown')),
    generated    INTEGER NOT NULL DEFAULT 0,
    errors       INTEGER NOT NULL DEFAULT 0,
    CONSTRAINT uniq_mq_files_identity UNIQUE (scope_id, path)
);

-- One declaration per row. Identity is (qualified_name, body_hash) per D13:
-- start_line/end_line/start_col/end_col are metadata that a rewrite refreshes,
-- never part of the lookup key. The UNIQUE constraint is the row-level
-- backstop (two declarations may legitimately share a name at different lines,
-- e.g. overloads, which is why start_line is in the key and body_hash is not).
-- kind CHECK = frozen v1 vocabulary (codegraph-review schema shape); the T6
-- packs reuse it, so extending the list is a migration, never an in-place
-- widening. `is_exported` / `visibility` are pack-specific metadata: absent
-- means "the language has no such notion", not "unknown".
CREATE TABLE IF NOT EXISTS mq_code_symbols (
    id             INTEGER PRIMARY KEY,
    scope_id       TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    file_id        INTEGER NOT NULL REFERENCES mq_files(id),
    kind           TEXT NOT NULL CHECK (kind IN
        ('function','method','class','struct','interface','trait','protocol',
         'enum','enum_const','type_alias','variable','constant','parameter',
         'import','export','namespace','module','property','field','route',
         'component','union','file')),
    name           TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    -- sha256 of the canonical body text (comments excluded, inner whitespace
    -- significant; see the codegraph module docs).
    body_hash      TEXT NOT NULL,
    start_line     INTEGER NOT NULL,
    end_line       INTEGER NOT NULL,
    start_col      INTEGER NOT NULL,
    end_col        INTEGER NOT NULL,
    docstring      TEXT,
    signature      TEXT,
    visibility     TEXT,
    is_exported    INTEGER NOT NULL DEFAULT 0,
    last_verified  TEXT,
    CONSTRAINT uniq_mq_code_symbols_identity
        UNIQUE (scope_id, file_id, qualified_name, kind, start_line)
);

-- Symbol lookup by qualified name (cross-file reference work, T6 onward).
CREATE INDEX IF NOT EXISTS idx_mq_code_symbols_qualified
    ON mq_code_symbols(scope_id, qualified_name);

-- Symbol listing per kind (e.g. "all components", "all interfaces").
CREATE INDEX IF NOT EXISTS idx_mq_code_symbols_kind
    ON mq_code_symbols(scope_id, kind);

-- Cascade path: every symbol of a file, every rewrite of that file.
CREATE INDEX IF NOT EXISTS idx_mq_code_symbols_file
    ON mq_code_symbols(file_id);

-- Deferred resolution queue (D13). An import is stored `pending` with
-- `attempts = 0` and no `last_attempted_at`; a resolution pass (T6+) flips it to
-- `resolved` or `failed` and bumps `attempts` — resolution is never attempted
-- inside the anchor pack's parse/persist write. ref_kind CHECK = frozen v1
-- domain (import | symbol | type): the anchor pack only produces 'import'.
CREATE TABLE IF NOT EXISTS mq_unresolved_refs (
    id                INTEGER PRIMARY KEY,
    scope_id          TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    ref_kind          TEXT NOT NULL CHECK (ref_kind IN ('import','symbol','type')),
    ref_name          TEXT NOT NULL,
    ref_qualifier     TEXT,
    from_file_id      INTEGER NOT NULL REFERENCES mq_files(id),
    from_line         INTEGER NOT NULL,
    from_col          INTEGER,
    status            TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending','failed','resolved')),
    attempts          INTEGER NOT NULL DEFAULT 0,
    last_attempted_at TEXT,
    CONSTRAINT uniq_mq_unresolved_refs_identity
        UNIQUE (scope_id, ref_kind, ref_name, from_file_id, from_line)
);

-- Retry queue scan: pending/failed refs per scope (D13 pending→failed→retry).
CREATE INDEX IF NOT EXISTS idx_mq_unresolved_refs_queue
    ON mq_unresolved_refs(scope_id, status);
