-- Mnemora-Quipu — reference/module resolution states + evidence (round v1.8.0,
-- T1 [S3,S4,S7]; odd/tasks/v18-resolution-kag.md, docs/review/
-- MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md Mejora 1 and
-- docs/review/MNEMORA_QUIPU_ADENDA_MEJORAS_CORROBORADAS.md Mejora 18).
--
-- WHY THE STATUS CHECK HAD TO CHANGE, AND WHY THAT IS A REBUILD: migration 005
-- froze `status IN ('pending','failed','resolved')` as "the anchor pack stores
-- pending, a later pass (T6+) flips it". Resolution now distinguishes four
-- outcomes, not two, because "I could not find it" is four different facts:
--
--   * `resolved`  — one destination, proven by the project's own rules;
--   * `external`  — the dependency lives outside this repository (a declared
--                    package, a Rust extern crate, a Go import outside the
--                    module). NOT a failure: Mejora 1 asks explicitly that a
--                    third-party package not be filed as an internal failure;
--   * `ambiguous` — several plausible destinations. The candidates are listed
--                    in `mq_ref_candidates`; nothing is chosen (D8/D13: a
--                    coincidence by name is never promoted to a relation);
--   * `failed`    — no destination, with the reason recorded (a missing
--                    module, a symbol the target file does not declare, or the
--                    honest absence of a module provider for the language).
--
-- SQLite cannot ALTER a CHECK, so widening the list is the twelve-step table
-- rebuild (create, copy, drop, rename). It is paid here because the vocabulary
-- IS the feature: resolution without `external` cannot tell a package from a
-- broken import, which is Mejora 18's acceptance criterion 5. The copy is
-- total (`SELECT *` is spelled out column by column below) and the row ids are
-- preserved, so every `mq_unresolved_refs.id` a caller saw still names the same
-- ref. The new columns are nullable or defaulted, so the copy needs no value.
--
-- THE NEW COLUMNS ARE THE EVIDENCE (Mejora 18 acceptance 3: "cada relación
-- guarda configuración aplicada, archivo de origen, destino, estado y
-- evidencia"):
--   * `target_symbol_id`  — the resolved `mq_code_symbols` row, when the ref
--                           names a binding AND that binding is declared in the
--                           resolved file. NULL on a module-level resolution
--                           (a side-effect import, a Go package, a re-export):
--                           the module is proven, the binding is not claimed.
--                           Nullable on purpose — an invented symbol id would
--                           be the guess this column exists to prevent.
--   * `target_path`       — the resolved destination file. Every `resolved`
--                           verdict names one, so the proof survives even when
--                           the ref binds a module and not a declaration.
--   * `resolution_rule`   — WHICH rule decided it (`ts.relative`,
--                           `tsconfig.paths`, `package.exports`, `cargo.module`,
--                           `cargo.member`, `go.module_path`, ...). The rule is
--                           the applied configuration, in one word.
--   * `resolution_reason` — why it is `external` or `failed`
--                           (`declared_dependency`, `module_not_found`,
--                           `no_module_provider:python`, ...). NULL when there
--                           is nothing to explain.
--   * `config_fingerprint` — sha256 over the manifests that govern this ref
--                           (tsconfig/jsconfig/package.json, Cargo.tomls, go.mod
--                           files). A ref whose fingerprint no longer matches
--                           the manifests on disk is re-resolved and only those
--                           refs are — a tsconfig edit never invalidates the Go
--                           imports (Mejora 18 acceptance 4).
--   * `resolver_version`  — the RESOLVER's identity, exactly mirroring 018's
--                           extractor identity one layer up: parsing and
--                           resolving are different questions ("what read the
--                           bytes" vs "what decided where the import points"),
--                           so they carry separate versions. A pre-019 row takes
--                           `legacy/unknown`, which matches no running resolver,
--                           so the first pass after the upgrade resolves it once
--                           and then converges. Bumping `RESOLVER_VERSION` in
--                           `codegraph::resolution` re-resolves every stored ref
--                           WITHOUT re-parsing a single file (no content hash or
--                           parser identity is touched).
--
-- `attempts` / `last_attempted_at` keep 005's meaning: a resolution attempt
-- bumps them, a warm sync that finds nothing due touches neither.
--
-- NOTHING HERE AUTHORIZES AN EDGE (D24-H3): these columns describe a CODE-GRAPH
-- ref. `quipu_link` remains the sole author of `mq_edges` bridge rows, pinned by
-- `crates/engine/tests/resolution.rs` (zero edges before and after a pass).
--
-- Timestamps: unchanged, RFC3339 UTC TEXT via the 001 DEFAULT expression.

CREATE TABLE mq_unresolved_refs_rebuilt (
    id                  INTEGER PRIMARY KEY,
    scope_id            TEXT NOT NULL REFERENCES mq_scopes(scope_id),
    ref_kind            TEXT NOT NULL CHECK (ref_kind IN ('import','symbol','type')),
    ref_name            TEXT NOT NULL,
    ref_qualifier       TEXT,
    from_file_id        INTEGER NOT NULL REFERENCES mq_files(id),
    from_line           INTEGER NOT NULL,
    from_col            INTEGER,
    -- Widened by this migration: 005's three states plus `external` and
    -- `ambiguous` (the four outcomes documented in the header).
    status              TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending','failed','resolved','external','ambiguous')),
    -- The resolved declaration, when the rules proved one (see the header).
    -- DELIBERATELY NO FOREIGN KEY, the 014 `last_seen_fact_id` precedent: the
    -- code graph churns underneath a queue row — a re-parse deletes and re-inserts
    -- a file's symbols — and an FK here would either forbid that write or cascade
    -- a verdict away. The id is a reference resolved by a LEFT JOIN; a symbol the
    -- graph no longer holds makes the ref due again on the next pass, which is
    -- exactly the retry rule Mejora 1 asks for.
    target_symbol_id    INTEGER,
    -- The resolved FILE (repo-relative). Every `resolved` verdict names one: a
    -- side-effect import, a Go package or a re-export proves a destination
    -- without proving a binding, and hiding that destination would throw away
    -- the part the pass did prove.
    target_path         TEXT,
    -- The rule that decided this ref; the applied configuration in one word.
    resolution_rule     TEXT,
    -- Why an `external`/`failed` ref is what it is.
    resolution_reason   TEXT,
    -- sha256 over the manifests that govern this ref (see the header).
    config_fingerprint  TEXT,
    -- The resolver identity that wrote the verdict (see the header).
    resolver_version    TEXT NOT NULL DEFAULT 'legacy/unknown',
    attempts            INTEGER NOT NULL DEFAULT 0,
    last_attempted_at   TEXT,
    CONSTRAINT uniq_mq_unresolved_refs_identity
        UNIQUE (scope_id, ref_kind, ref_name, from_file_id, from_line)
);

-- The whole queue, ids preserved: nothing is dropped, nothing is inferred.
INSERT INTO mq_unresolved_refs_rebuilt
    (id, scope_id, ref_kind, ref_name, ref_qualifier, from_file_id, from_line,
     from_col, status, attempts, last_attempted_at)
SELECT id, scope_id, ref_kind, ref_name, ref_qualifier, from_file_id, from_line,
       from_col, status, attempts, last_attempted_at
  FROM mq_unresolved_refs;

DROP TABLE mq_unresolved_refs;
ALTER TABLE mq_unresolved_refs_rebuilt RENAME TO mq_unresolved_refs;

-- 005's retry-queue index, recreated on the rebuilt table (a DROP TABLE takes
-- its indexes with it).
CREATE INDEX IF NOT EXISTS idx_mq_unresolved_refs_queue
    ON mq_unresolved_refs(scope_id, status);

-- Candidate destinations of an `ambiguous` ref (Mejora 1: "mantener explícitos
-- los casos ambiguos; no escoger una definición arbitrariamente").
--
-- A candidate is a FILE, not a symbol, because a proven module destination is
-- itself the ambiguity in the cases this round measures (two alias targets, a
-- member crate and a crate-root module, two nested Go modules). `symbol_id` is
-- filled when the ref named a binding and exactly one declaration in that file
-- matches it — so a candidate carries as much proof as it earned, never more.
--
-- `ON DELETE CASCADE` keeps the list attached to the verdict it explains: a
-- changed file deletes and re-inserts its refs (`codegraph::persist`), and a
-- stale candidate row would then describe a verdict that no longer exists.
-- The store opens with `PRAGMA foreign_keys = ON`, so the cascade is real.
CREATE TABLE IF NOT EXISTS mq_ref_candidates (
    id         INTEGER PRIMARY KEY,
    ref_id     INTEGER NOT NULL REFERENCES mq_unresolved_refs(id) ON DELETE CASCADE,
    path       TEXT NOT NULL,
    -- No FK for the same reason `target_symbol_id` has none: the code graph is
    -- re-written underneath the list, and a candidate whose symbol row is gone is
    -- read as "the destination, binding not proven" instead of blocking the write.
    symbol_id  INTEGER,
    rule       TEXT NOT NULL,
    CONSTRAINT uniq_mq_ref_candidates_target UNIQUE (ref_id, path)
);

-- Listing one ambiguous ref's candidates, and the cascade's own scan.
CREATE INDEX IF NOT EXISTS idx_mq_ref_candidates_ref
    ON mq_ref_candidates(ref_id);
