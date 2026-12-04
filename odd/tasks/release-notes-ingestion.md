# release-notes-ingestion — deterministic release notes → source versions → version drift

Approved by user: «ok vamos¡¡». Registered in docs/plan.md §9 at efb7746 ("release-notes ingestion"). Source discipline: D9 deterministic parsers, no LLM writes the graph; D26 defines the versioned-source machinery this unit extends.

## Specs

- **S1 (discovery)** — Where do release notes come from? A repo's own CHANGELOG.md / RELEASES / CHANGELOG-style markdown at the repo root (first-party, deterministic path); plus second-party: release notes ARE already fetched by Context7 library docs, so the unit ALSO ingests a library's CHANGELOG.md if a manifest-adopted library ships one at its repo root (probe feasibility, may defer second-party to a follow-up if it needs remote repo access — report). First-party is the engineering target; second-party is documented candidate, not committed scope.
- **S2 (parser, deterministic)** — New tree-sitter-free deterministic markdown parser (no LLM): detect version blocks by heading conventions (`## [v?]1.2.3` / `## 1.2.3` / `# Version 1.2.3` / keep-a-changelog `## [1.2.3] - 2024-01-15`); extract per-version body (bullet lines); map version → `mq_library_adoptions` when the version matches an adopted library's version string; stores entries as document-derived `mq_source_versions` rows keyed to the CHANGELOG file itself (content_hash of the file) — the graph keeps PROVENANCE (file path + line range + version string), never a paraphrase.
- **S3 (drift coupling)** — After ingest, the version-drift engine (T7 machinery) propagates: a version block that matches an adopted version stamps freshness OK; a CHANGELOG whose latest version EXCEEDS the adopted one surfaces a version_drift candidate (the existing typed enum, no new kind) naming the library, adopted version, and the seen newer version with file:line evidence.
- **S4 (tool surface)** — Ingest runs inside `quipu_sync` (one tool, one concept — PA4), as a file-phase stage over `CHANGELOG*.md`/`RELEASES` patterns at repo root; no new tool. Result visible in `/summary` (a `release_notes` counter: files seen, versions found) and doctor (`mnemora doctor` reports last changelog parse status). No new MCP/CLI surface.
- **S5 (tests)** — RED→GREEN: parser round-trip (keep-a-changelog + plain heading + RELEASES convention fixtures), drift coupling (newer version → candidate with evidence; matching version → no candidate), scope isolation (crate A's changelog doesn't leak into B), idempotency (re-sync same file → no new versions), budget-respect test (F6/T10 rule).

## Tasks

| ID | Linked | Content | Commit |
| --- | --- | --- | --- |
| R1 | S1+S2 | changelog parser (engine: deterministic markdown version-block extraction) + fixtures corpus | (pending) |
| R2 | S3 | version-drift coupling (adopted-version match / newer-version candidate) + tests | (pending) |
| R3 | S4 | sync integration (file phase) + /summary counter + doctor status + budget tests | (pending) |
| R4 | S5 | docs pass (install.md + RUNBOOK ops line) | (pending) |

## Log

- **L1** — Round origin: user «ok vamos¡¡» approving release-notes ingestion (backlog item at efb7746). Concurrency plan: R1 (engine parser, new file) and R2/R3 (drift coupling + sync wiring) overlap engine surfaces → serial writers; R4 docs last. Second-party (remote library changelogs) explicitly NOT committed scope: documented candidate in docs at R4, implementation only by user decision later.
- **L2** — R2 landed (8315587): `couple_changelog_drift` reads a file's own observation back and compares its latest numeric version with every effective adoption of the scope — equal → freshness OK (T7's no-op arm: no candidate, no write, no new vocabulary), numerically above an adoption → ONE `fact_revalidation` candidate per library with `version_drift <library> <adopted>→<seen>` as its reason plus path, line range and verbatim heading, every adoption above it → nothing. `Unreleased` is never the latest numeric version; pre-release ordering stays out of scope (`2.0.0-rc.1 == 2.0.0`); one pending candidate per drift is reused, a decided one never is.
- **L3** — R3 landed (a020f89): sync stage 4b parses the root-level release-notes files (`CHANGELOG`, `CHANGELOG*.md`, `RELEASES`, `RELEASES.md`; case-sensitive, one `read_dir`, no descent) and couples each file with the same text inside the stage's one write transaction; the outcome is recorded once per scope and read by two surfaces — `/summary`'s `release_notes {files_seen, versions_found, drift_candidates}` and `doctor`'s `changelog_parse` row (nine checks now). Zero network work; no new tool, no new route.
- **L4** — R4 landed: docs pass. `install.md` §4 gains the release-notes paragraph block (root-only discovery, provenance rows / D9, drift coupling, `Unreleased` and pre-release honesty) and `RUNBOOK.md` a §11 ops entry (last-run counter semantics, append-only rows after a deletion / D25, `changelog_parse`, the four honest caveats); the stale check count (eight → nine) is corrected in `install.md` §2/§5 and `RUNBOOK.md` §1, where R3's `changelog_parse` row was missing. **Second-party (a manifest-adopted library's remote `CHANGELOG.md`) is still not started**: documented candidate only, no fetch path exists, implementation waits on an explicit user decision.
