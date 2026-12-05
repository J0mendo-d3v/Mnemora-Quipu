# v1.3.0 formal release — cut the Unreleased block, tag, GitHub Release

Status: in flight · Registered 2026-12-05 on top of `5d3b113` (v1.3 dogfood CI green) · Sequence 2.1 (the "formalize what exists" step of the all-green ordering)

## Specs

- **S1** (ordering plan, user «ok vamos por lo propuesto»): v1.3.0 formal = the Unreleased block in root CHANGELOG.md becomes dated `1.3.0`, tag v1.3.0, GitHub Release. The changelog parser already accepts `1.3.0` as a version block (pinned in changelog_drift), so the only mutations are: retitle the block, set its date, tag.
- **S2** (frozen D26/S10 version discipline): the release-notes stage reads the root changelog each sync; after this unit the adopted version in `mq_source_versions` becomes 1.3.0 and `version_drift` reports current→1.3.0 (no pending drift candidates).
- **S3** (frozen quality bar): suites stay green before and after; no code change beyond the changelog date/header text and the release packaging.

## Tasks

- **T1** [S1] — route: writer — commit: (pending) — CHANGELOG.md: the `Unreleased` section header becomes `## [1.3.0] - 2026-12-05` (Keep-a-Changelog), content identical; the previous `[1.3.0]` placeholder heading (if any) reconciled so exactly one 1.3.0 block exists; `docs/install.md` release-notes prose unchanged (parser contract is the file's shape, not its version label).
- **T2** [S1,S3] — route: writer — commit: (pending) — test pins updated where they name the round: changelog_drift's "flag 1.3.0 as Unreleased/latest" assertion becomes "1.3.0 is the latest dated block"; no engine/daemon behavior change. Suite green run reported.
- **T3** [S2] — route: parent — commit: (parent-owned) — tag v1.3.0 on the tip, `gh release create` with the binary + SHA-256 (first release carried the artifact; this one repeats that pattern), release notes verbatim from the CHANGELOG 1.3.0 block.

## Log

- **L1** (2026-12-05): user approved the all-green ordering; sequence 1 begins with the formal cut. Precedent: v1.2.0 was the first tagged release (binary + sha).
