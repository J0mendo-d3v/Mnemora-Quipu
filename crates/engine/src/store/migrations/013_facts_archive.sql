-- Mnemora-Quipu — cold invalidation archive (round hindsight-adoption-r2, T2
-- [S2,S4]; RE doc §6.5/§9.2-6 and HSI-014/015). Contracts: docs/plan.md §4
-- (D25 a transition flags history and never deletes it; D24-H3 `quipu_link` is
-- the sole bridge author), odd/tasks/hindsight-adoption-r2.md.
--
-- SCOPE NOTE (a MOVE, not a mark): archiving takes an already-invalidated fact
-- row, its evidence rows and its bounded access history out of the hot tables
-- and keeps them here. Recall therefore reads tables that hold no archived row
-- at all — the migration-008 predicates stay as a backstop, they are no longer
-- what keeps invalidated knowledge out of an answer (HSI-015).
--
-- WHAT TRAVELS WITH THE ROW (the references nothing else can rebuild):
--   * evidence rows (`mq_fact_evidence` → `mq_fact_evidence_archive`), which
--     carry the source link, the locator, the excerpt hash, the episode ref and
--     the role — the provenance D24 keeps as a reference, never a copy;
--   * the bounded access history (`mq_access_log` → `mq_access_log_archive`,
--     D27-PA5 ≤32 timestamps), which is salience history only this fact's row
--     can anchor.
-- Everything else the fact needs is a copy of its own columns.
--
-- WHAT IS DELIBERATELY NOT COPIED:
--   * the FTS5 entry. `mq_facts_fts` (migration 008) is a contentless index
--     rebuilt from the base table by its own triggers, so archiving evicts the
--     row's trigrams and a revert re-indexes it: there is no archive-side index
--     to fall out of sync. That is our embedding-free analogue of "the archive
--     stores no embedding": nothing derived is duplicated.
--   * nodes and edges. The fact refers to its subject/object by node id and
--     `mq_nodes`/`mq_edges` stay live, so a bridge edge minted by `quipu_link`
--     survives archiving and a revert never re-authors one (D24-H3); the
--     archive has no edge table for exactly that reason.
--
-- `fact_id` keeps the original `mq_facts.id` (not a fresh key) so a revert
-- restores the same identity, which is what makes the round trip comparable:
-- every restored column is copied verbatim, so a revert differs in
-- `mq_facts.updated_at` alone (the restore is itself a change).
--
-- No FOREIGN KEY on `superseded_by` here on purpose: the replacement may be
-- archived later, and an archive row must never block another archive. The
-- reference is re-checked when the row returns to the hot table, where the
-- FK does apply.
--
-- Timestamps: RFC3339 UTC TEXT via the 001 DEFAULT expression; `archived_at`
-- is the only value this migration's writer derives.
CREATE TABLE IF NOT EXISTS mq_facts_archive (
    fact_id           INTEGER PRIMARY KEY,
    scope_id          INTEGER NOT NULL REFERENCES mq_scopes(id),
    subject_node_id   INTEGER NOT NULL REFERENCES mq_nodes(id),
    predicate         TEXT NOT NULL,
    object_node_id    INTEGER REFERENCES mq_nodes(id),
    object_value      TEXT,
    fact_text         TEXT,
    valid_from        TEXT,
    valid_to          TEXT,
    recorded_at       TEXT NOT NULL,
    invalidated_at    TEXT,
    confidence        REAL NOT NULL,
    lifecycle_state   TEXT NOT NULL,
    derived_freshness TEXT NOT NULL,
    expires_at        TEXT,
    superseded_by     INTEGER,
    attributes_json   TEXT NOT NULL,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    occurrence_count  INTEGER NOT NULL,
    operation_fp      TEXT,
    content_fp        TEXT,
    archived_at       TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    archive_reason    TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mq_facts_archive_scope
    ON mq_facts_archive(scope_id, archived_at);

CREATE TABLE IF NOT EXISTS mq_fact_evidence_archive (
    id                INTEGER PRIMARY KEY,
    fact_id           INTEGER NOT NULL REFERENCES mq_facts_archive(fact_id),
    source_id         INTEGER REFERENCES mq_sources(id),
    episode_ref_id    TEXT,
    evidence_kind     TEXT NOT NULL,
    source_locator    TEXT,
    excerpt_hash      TEXT,
    observed_at       TEXT,
    extraction_run_id TEXT,
    role              TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mq_fact_evidence_archive_fact
    ON mq_fact_evidence_archive(fact_id);

CREATE TABLE IF NOT EXISTS mq_access_log_archive (
    id          INTEGER PRIMARY KEY,
    fact_id     INTEGER NOT NULL REFERENCES mq_facts_archive(fact_id),
    accessed_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mq_access_log_archive_fact
    ON mq_access_log_archive(fact_id);
