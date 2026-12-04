-- Mnemora-Quipu — changelog version-row provenance (round
-- `release-notes-ingestion`, task R1 [S1,S2]; odd/tasks/release-notes-ingestion.md).
--
-- WHY THESE COLUMNS EXIST: S2 stores every parsed release-notes version block
-- as a document-derived `mq_source_versions` row keyed to the CHANGELOG file
-- itself. The 001 table could already name the file (one `mq_sources` row with
-- `source_type = 'changelog'`, `uri` = the repo-relative path, `content_hash` =
-- the hash of the whole file) and the version string (`version_label`), but it
-- had no place for the rest of the provenance S2 requires: WHERE in the file
-- the block sits (`line_start`/`line_end`) and how much body it carries
-- (`body_bullets`). The link-reference footer destination (`[1.2.3]:
-- https://...`, keep-a-changelog convention) is captured as evidence but is
-- NEVER fetched: no column here is read by anything that performs network I/O.
--
-- COLUMN CONTRACT: all four columns are NULLABLE, because the same table also
-- holds the context7 served-version rows the daemon pipeline writes (`source_id`
-- of a library source, one row per served content hash) which have no line
-- range and no footer. NULL therefore means "this row does not describe a
-- block inside a file", never "zero lines".
--   * `line_start` — 1-based line of the version heading.
--   * `line_end` — 1-based last line of the block body (`>= line_start`).
--   * `body_bullets` — bullet lines in the block body, counted by the parser's
--     one documented rule (see `changelog.rs`).
--   * `link_url` — destination of the matching link-reference footer, verbatim.
--
-- IDEMPOTENCY (S5 pin): re-parsing the SAME file content produces zero new
-- rows. The uniqueness key is the pair the parser can prove stable — the file
-- hash plus the version string of that source row — and it is an index rather
-- than a table constraint because SQLite cannot add a constraint in place.
-- `COALESCE(content_hash,'')` folds "no hash" to '' so the rule is total, the
-- same expression shape migration 004 used for `mq_sources`. `version_label`
-- stays NULL-able: sqlite treats NULLs as distinct, so an unlabelled row never
-- collides. This index also backstops the one writer that exists today (the
-- daemon pipeline already checks `EXISTS (source_id, content_hash)` before
-- inserting, so no stored database can violate it on upgrade).
--
-- SCOPE: a changed file gets a NEW `mq_sources` row (its identity includes the
-- content hash, migration 004), so its blocks are recorded against that new
-- observation instead of rewriting the old one: the history of "what this
-- changelog said" stays append-only, in the D25 spirit.

ALTER TABLE mq_source_versions ADD COLUMN line_start INTEGER;
ALTER TABLE mq_source_versions ADD COLUMN line_end INTEGER;
ALTER TABLE mq_source_versions ADD COLUMN body_bullets INTEGER;
ALTER TABLE mq_source_versions ADD COLUMN link_url TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_mq_source_versions_identity
    ON mq_source_versions(source_id, COALESCE(content_hash, ''), version_label);
