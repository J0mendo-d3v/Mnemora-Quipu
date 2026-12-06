# Install and run Mnemora-Quipu

For a checkout you already have. Paths are relative to the repo root; every command below is checked against
`crates/daemon/src/main.rs` (CLI), `crates/daemon/src/api.rs` (routes) and `tools/typescript/src/` (extension).

## 1. Build and run the daemon

```bash
cargo build -p daemon
./target/debug/mnemora run      # foreground: prints the pid, then the listening URL

./target/debug/mnemora ps             # pid + /health probe; exit 1 when down
./target/debug/mnemora stop           # graceful stop, removes the pidfile
./target/debug/mnemora logs -f        # follow ~/.mnemora/mnemora.log
./target/debug/mnemora doctor         # the /doctor checks; needs no daemon
./target/debug/mnemora doctor --json  # raw payload; exit 1 if a check fails
```

Defaults: port **7461**, bind **127.0.0.1** (loopback only), data dir **`~/.mnemora/data`**; the pidfile, log and
stop flag live in `~/.mnemora/` (`mnemora.pid`, `mnemora.log`, `mnemora.stop`). Start it from the directory to
serve: the scope and `/sync`'s default root come from that cwd. Flags: `--port N`, `--bind ADDR`, `--data-dir DIR`,
`--mnemora-url URL`, `--log-level error|warn|info|debug`.

## 2. Verify it is healthy

```bash
curl -s localhost:7461/health
curl -s localhost:7461/status
curl -s localhost:7461/doctor
curl -s "localhost:7461/metrics?since=2026-12-01T00:00:00Z"
```

`/health` is liveness only (`{ok, version, schema_version}`). `/status` adds `daemon`, `db_path`, `scope`,
`healthy`, `port`, `uptime`, `migrations_applied`, `jobs{queued,running,failed}`, `engram.last_run_at` and
`usage{calls,bytes_served,label,kinds{<kind>:{calls,bytes_served}}}`.
`/status` and `/summary` name their scope in the payload and accept `?scope=<id>` (an unnamed request answers the
daemon's own scope, §9). `usage` (both payloads) counts the reads the daemon served for that scope and the bytes
they carried, and its `label` says so in words (`served 12 reads · 3402 bytes`): the counters accrue from served
reads only, and no "tokens saved" estimate is invented. `usage.kinds` lists the same counters **per reading
kind**, keyed by the daemon's endpoint identity (`/summary`, `/search`, `/graph/query`, `/trace`, `/review`,
`/status`, `/decisions`, `/entity`), so the section says where the bytes went instead of only how many there
were. The kind rows live in two tables: the seven v1 kinds in `mq_usage` (migration 011, whose closed kind list
is frozen) and any later kind in `mq_usage_free` (migration 015, free-form). A `(scope, kind)` pair has exactly
one home, so the totals — and each `kinds` entry — are the sum of two disjoint sets, never a double count; adding
a read kind is a code change, not a migration. Neither payload mutates a counter while building it: the read
being served is counted *after* the bytes are known, so the numbers describe the reads that came before.
`/summary` also serves the **compass** artifact under the sibling `compass` key: the standing question ("what does
the brain hold now") materialized as a deterministic, totals-only projection over a delta watermark on
`mq_facts.updated_at` — the scope id, the fact/node/edge/source/symbol counts, the unvalidated and stale counts, the
pending-review queue by kind and the release-notes counter, and nothing a human wrote (counts, never claim text).
`mode` is `full` or `delta`; `reason` names why a full refresh was taken (`no_baseline_artifact`,
`structured_doc_unreadable`, `forced_refresh`, `schema_version_changed`, `artifact_expired`) and is absent on a delta;
`refreshed` says whether that read wrote a new artifact; `hash` and `materialized_at` identify it, so an unchanged
watermark serves the same bytes again. `?compass=full` forces a full refresh. The key is **additive** — the `totals`
block keeps its shape — and the artifact's own `bytes` are part of the payload the usage counter counts (D28-P5).
`[compass] enabled = false` (§11) serves `{"enabled": false}` and materializes nothing.
`totals.incidents_open` counts the waiting incidents per category (`bug`, `gap`, `confusion`, `perf`, zeros
included) and `totals.pending_reviews_by_kind.incident` counts them beside the typed review kinds, so one queue
composition covers both — the ledger, and how to file/triage/resolve one, is §12.
`/doctor` is `{ok, scope, checks:[{name,status,detail}]}` over nine checks: `db_integrity`, `migrations`,
`stale_lock`, `orphan_refs`, `stuck_jobs`, `changelog_parse`, `engram`, `context7`, `disk`. `/metrics?since=<rfc3339>`
returns
per-operation `count/avg/p50/p95/max` for the window (`since` defaults to the last 24 h; at most 40 series).

**`fail`** means the store or schema is broken (today only `db_integrity` and `migrations` fail): `/doctor` reports
`ok:false` and `mnemora doctor` exits 1. **`warn`** means degraded but usable (`orphan_refs`, `stuck_jobs`, a
release-notes file the last sync could not read, an unreachable optional dependency, low disk): `ok:true`, exit 0.

## 3. Install the pi extension

The package is `tools/typescript`: name `mnemora-quipu`, entry `./src/main.ts` (loaded through jiti; it
re-exports the plain-ESM `src/*.js`, so nothing is compiled), bin `mnemora-quipu-mcp` → `dist/mcp.js`.

Use **pnpm only**: `packageManager: pnpm@12.25.1` pins it (Corepack honours the pin), `.npmrc` records the
determinism rationale, and a `preinstall` guard rejects npm/yarn. Runtime dependencies are zero (only the
`@types/node` dev dep), so the extension needs no build:

```bash
cd tools/typescript
pnpm install
pnpm test        # 77 tests
```

Install it into pi — the local path is what works today:

```bash
pi install /absolute/path/to/Mnemora-Quipu/tools/typescript
pi list          # confirm it is configured
```

`pi install` records the declaration in `~/.pi/agent/settings.json` (a `packages` entry) and a local source loads
from that path without being copied, so nothing is written inside pi's own installation tree. There is no npm
registry path and there never will be one — npm is not part of this project's distribution; the path form above is
the form. Default target `http://127.0.0.1:7461`; override it with `MNEMORA_QUIPU_URL`.

## 4. First real use

Run the daemon in the repo to index, then let the agent drive the tools (`quipu_brief`, `quipu_link`,
`quipu_graph_query`, `quipu_code_map`, `quipu_entity_partners`, `quipu_status`, `quipu_lifecycle` are the other
seven, already registered):

- `quipu_sync` — index the code graph (`POST /sync`). `{"mode":"incremental"}` (or `"full"`: both run the same
  content-hash reconcile today); the root defaults to the daemon's cwd, `{"root":"/abs/path"}` overrides it. The
  schema also accepts `paths`, but `/sync` ignores it today: it syncs the whole root.

  The same run also reads **release notes**, and only from the root: `CHANGELOG`, `CHANGELOG*.md`, `RELEASES` and
  `RELEASES.md` that are regular files of the root itself — matched case-sensitively, one `read_dir`, no descent,
  no symlink followed, so `sub/dir/CHANGELOG.md` is never ingested and nothing is ever fetched (the stage opens no
  socket). Each version block becomes a provenance row, never a paraphrase (D9): the file's SHA-256, the block's
  1-based line range, the version string exactly as the heading wrote it (`v1.2.3` keeps its `v`; `Unreleased` is
  kept as a block) and the body's bullet count, plus a keep-a-changelog footer destination (`[1.2.3]: https://…`)
  as evidence only. Re-syncing unchanged content adds no row; an edited file appends a new observation instead of
  rewriting the old one (append-only, D25).

  Those versions are then coupled to the adoptions the same sync just recorded (the stage runs after the manifest
  stage). A latest version equal to an adopted one is freshness OK — no candidate and no write; a latest version
  numerically above an adoption surfaces ONE `fact_revalidation` candidate per library (the summary's
  `drift_candidates`; the kind already exists, with `version_drift <library> <adopted>→<seen>` as its reason)
  carrying the adopted version(s), the seen version, the changelog path, the block's line range and its verbatim
  heading; a changelog behind every adoption drifts nothing, and a file with no numeric version is not an error.
  Groups compare as integers (`18.2` equals `18.2.0`), an adoption that states no exact version (`^18.2.0`,
  `latest`) is skipped, `Unreleased` is never the latest numeric version — so it never reads as drift — and
  pre-release **ordering** is out of scope: the suffix is dropped before comparing, so `2.0.0-rc.1` equals `2.0.0`.
  `/summary` reports the run as `release_notes {files_seen, versions_found, drift_candidates}` and `doctor`'s
  `changelog_parse` row reports the last file it read — no new tool and no new route ([`RUNBOOK.md`](RUNBOOK.md) §11).

  **Self-dogfood:** this repository's own root `CHANGELOG.md` is one of those files. Since v1.3 it is the first
  ingestion the stage is expected to read on our own next `/sync` — `Unreleased` plus the released blocks, each with
  its line range, verbatim version string and body bullet count — so the document that describes the stage is
  verified by the stage itself. Keep new release notes in the same Keep-a-Changelog shape the parser accepts
  (`## [1.2.3] - 2024-01-15`, `## [1.2.3]`, `# Version 1.2.3`, `## [Unreleased]`; `###` sections belong to the block
  above them): a heading the parser cannot read is a broken note, not a formatting preference.
- `quipu_capture` — record one decision (`POST /capture`):
  `{"text":"…","why":"…","where":"crates/daemon/src/api.rs","evidence":["docs/plan.md"],"operation_id":"dec-1"}`
  → `{fact_id, class, created, lifecycle_state, derived_freshness, …}`; `operation_id` is the idempotency key, so
  a retry never duplicates.

  A body with `anchors:[…]` writes a **batch**, and a batch takes a per-item verdict:
  `{"anchors":[…],"verdicts":[{"index":0,"keep":true},{"index":1,"keep":false}]}` →
  `{items_total, items_kept, items_rejected, counts_written, facts:[{item_index, fact_id, class, supersedes}], …}`.
  Each verdict is about the item its `index` names — never "the n-th accepted is the n-th item" — and a rejected item
  is not written at all. A list whose length differs from `anchors` (or that repeats an index, or names one the batch
  does not have) is a **400** naming both counts, with **zero** writes: the write boundary refuses a batch on a
  mismatch instead of accepting the whole batch. Omitting `verdicts` keeps every item, which is what `/capture`
  always did.

  `anchors[i].supersedes_anchor: j` makes item *i* replace item *j* of the same batch (*j* is written first, whatever
  the batch order). If *j* is rejected the reference is **dropped** — the answer says
  `{"anchor_index":j,"dropped":true}` — and is never re-pointed at a surviving neighbour; if *j* is kept the answer
  carries `{"anchor_index":j,"fact_id":N}` and that fact is the one sealed as superseded.
- `quipu_search` — previews and ids first (`GET /search`): `{"query":"stale lock"}` →
  `{rows:[{kind,id,label,score}],truncated,bytes,tokens}`.
- `quipu_trace` — provenance plus the freshness verdict (`GET /trace/{id}`): `{"fact_id":1}` → `verdict`
  (`active|needs_review|orphaned|superseded`), `reason`, `evidences[]`, `bridge[]`,
  `provenance{entries[{source_id,uri,tokens}],omitted,missing,tokens,truncated}`.
- **Entity partners** — the materialized co-occurrence read (`GET /entity/<id>/partners?scope=<id>`,
  migration 014): `{"entity":{"id":3,"name":"SQLite"},"partners":[{"id":4,"name":"FTS5","cooccurrence_count":2}],
  "count":1,"truncated":false,"max_rows":25,"max_bytes":8192}`. A pair is written once per fact whose
  subject **and** object are both resolved entities, unordered (`a < b`), so capturing *A → B* and *B → A*
  increments one row, and a replayed capture (same `operation_id`, or the same content) never double-counts
  because the increment rides the fact **insert**, not the capture call. A fact with a scalar object, or one
  that names a single entity twice, writes no row. Reads are ordered by `cooccurrence_count` descending (ties
  by partner id) and carry the usual D28-P5 budgets as **request** parameters — `max_rows` (default 25) and
  `max_bytes` (default 8192), the same pair `/search` uses; there is no config key for them. An id that is not
  an entity of the resolved scope is a **404** naming both (`entity 42 does not exist in scope project@…`),
  because an empty list would read as "this entity has no partners".

  What this table is **not**: it is an exploration structure for the entity graph, never a ranking input. The
  count is a count (nothing is scored), and the recall page is byte-identical with and without the table
  populated — the S5 pin in `crates/engine/tests/cooccurrence.rs`. `/summary` grows no counter for it.
  `mq_entity_cooccurrence` is a canonical table (`mnemora backup`/`restore` carry it), and a pair fact that is
  superseded and archived keeps its pair hot: the count is a fact about the pair, not about one row.

  The read has a tool: **`quipu_entity_partners`** — `{"entity_id":3,"max_bytes":4096}` reads the page for one
  id, and `{"entity":"SQLite"}` resolves the name first through the same node lookup `quipu_graph_query` uses
  (`/graph/query?query=`, one row) and then reads the id it answered, so no second resolution rule exists. The
  result is the daemon's page (`entity`, `partners[{id,name,cooccurrence_count}]`, `count`, `truncated`,
  `max_rows`, `max_bytes`), with `max_bytes` on the wire as the D28-P5 budget and `truncated` reporting every
  cut. An entity this scope never saw is the daemon's own **404** message (`entity 42 does not exist in scope
  …`, plus the `(HTTP 404 /entity/42/partners)` form), and an unknown name is the lookup's 404 — neither is
  reported as `offline:`, which only a daemon that cannot be reached is. A call with neither `entity_id` nor
  `entity` answers `entity_id or entity (name) is required` without requesting anything. Every served
  partnership read accrues usage under the `/entity` kind (see §2), so the disclosure discipline covers this
  surface like the other eleven.
- `quipu_review` — the queue (`POST /review`): `{"action":"list"}` → `{candidates:[…]}`; decide with
  `{"action":"accept","candidate_id":1}` or `"reject"` (it never auto-merges).

  A `fact_revalidation` candidate is about the fact named in its payload, so the decision moves that fact
  (never deletes it, D25): **approve** promotes it like `quipu_lifecycle` `revalidate` — `lifecycle_state`
  `validated` (a `superseded` fact keeps its state) and `derived_freshness` `active`, so `/trace` reads
  `verdict: active`; **reject** expires it softly — `derived_freshness` `expired`, `/trace` reads
  `verdict: needs_review` and the row, its text and its evidence stay, recoverable with
  `{"kind":"lifecycle","fact_id":N,"action":"revalidate"}`; **dismiss** records the reviewer's note about the
  proposal and leaves the fact exactly as it was. Re-deciding is allowed and the latest decision wins, so a fact
  follows whichever verdict came last.

  A `fact_revalidation` candidate can also be queued from a promoted Engram episode ref (§10): it names the ref and
  Engram's preview as suggested text, carries no `fact_id`, and deciding it writes no fact.

  A `fact_revalidation` candidate can also be queued by `mnemora hook commit`, which a git `post-commit` hook calls
  after each commit: it reads the paths that commit touched and proposes the facts whose bridge points at that code,
  for the same human decision — it runs only when invoked, and a merge commit proposes nothing. Sample hook, the
  `post-rewrite` line for rebase and the placement note: [`RUNBOOK.md`](RUNBOOK.md) §8.

- **Invalidating and archiving** (`POST /review` `kind=lifecycle`): `{"fact_id":N,"action":"archive","note":"superseded"}`
  moves an **already invalidated** fact out of the hot tables into the cold archive (migration 013), and
  `{"action":"restore"}` moves it back. Both answer `{reviewed:1, fact:{fact_id, action, archived, lifecycle_state,
  evidence_rows, access_rows, archived_at?, archive_reason?}}`. Archiving a live fact is a **400**
  (`fact N is candidate, not invalidated: the cold archive stores a verdict, it never makes one`), because our D25
  order is: invalidate (supersede/expire — the verdict stays readable through `quipu_trace`) → archive (cold and
  reversible) → restore.

  What the move carries, and what it refuses to duplicate: the fact's own columns **verbatim**, its **evidence rows**
  (source, locator, excerpt hash, episode ref, role — the references nothing else can rebuild) and its ≤32 **access
  timestamps**. Nothing derived is copied: the FTS5 entry is evicted by the existing trigger and rebuilt on revert, so
  there is no archive-side index to fall out of sync (we have no embeddings at all, D8 — the analogue of Hindsight's
  "the archive stores no vector"). `mq_nodes` and `mq_edges` are never touched, so a bridge edge minted by
  `quipu_link` survives the round trip and the revert never re-authors one (D24-H3). `restore` returns every column
  it had except `updated_at`, which is rederived because the revert *is* a change. While a fact is archived
  `quipu_trace` answers 404 and the hot totals drop, which is the point: recall reads a table that holds no archived
  row, so no state predicate keeps an invalidated claim out of an answer. The archive is per scope and reversible; it
  is not a delete (D25).

## 5. Reading the three extension states

The footer chip always names the state; the widget only appears when something is wrong, so a healthy session
leaves your screen untouched.

- **ok** — chip `🧠 Mnemora Quipu · Online`; no widget at all (it is hidden while the daemon is healthy). Every
  interaction that the daemon answered — a save, a search, any `quipu_*` call — turns the chip into
  `🧠 Mnemora Quipu · Online 🟢` for about 0.7 s, then it returns to the plain online text. A new interaction inside
  that window re-arms the same timer instead of stacking; a starting, degraded or offline chip never blinks green.
- **degraded** — chip `🧠 Mnemora Quipu · degraded: <check names>`; the widget `Mnemora Quipu · <scope>` (scopes are
  per named project, so the global daemon of §9 shows each project its own), then
  `facts N · nodes N · edges N`, `review N pending`, `sync <age>` (`sin datos todavía` while the graph is still
  empty), plus a `degraded · …` line ending in `error since 14:32`, the local clock time the failure started.
  `/status` always reports `healthy:true` today, so degradation comes from `/doctor` checks (`warn` or `fail`),
  fetched on demand.
- **offline** — chip `🧠 Mnemora Quipu · offline`; widget `Mnemora Quipu` + `offline since 14:32` (with the date,
  `offline since 2026-12-01 14:32`, when it started on an earlier local day). The times are absolute because the
  widget only repaints when its text changes, so a relative age would sit frozen on screen.
- **busy (a timeout, not a state)** — each request has its own budget: 2 s for the cheap probes (`/status`,
  `/summary`, the reading tools), 60 s for `quipu_sync`, 65 s for `/doctor` (its Engram and Context7 probes are
  each allowed 30 s). A request that runs out of its budget answers
  `timeout after 60000ms — daemon may still be working; check /quipu doctor or quipu_brief` and leaves the chip
  and widget exactly as they were: a slow sync never turns a healthy daemon `offline`.

`/quipu doctor` opens the panel with the nine checks (`↑↓` move, `q` close); `/quipu` alone (or `ctrl+q`) opens
the review queue. Routine refreshes never call `/doctor`.

Back up and restore: `mnemora backup ~/mnemora-backup.db` writes a `VACUUM INTO` copy and prints the bytes written
(`--force` replaces an existing file); `mnemora restore ~/mnemora-backup.db --verify-only` prints the integrity,
schema-version and canonical-table report without touching anything. `restore <path> --yes` replaces `--data-dir`'s
`mnemora.db` (dropping stale `-wal`/`-shm`, installed owner-only); it refuses without `--yes`, on a data dir that
holds no database, and while the daemon recorded in that data dir's pidfile answers — stop that daemon first.

## 6. Uninstall / reset

```bash
./target/debug/mnemora stop
pi remove /absolute/path/to/Mnemora-Quipu/tools/typescript
rm -rf ~/.mnemora
```

`pi remove` deletes the entry it created in `~/.pi/agent/settings.json`; if you added it by hand, delete that one
`packages` entry instead. `~/.mnemora` holds only this daemon's SQLite database, pidfile and log, plus the
`config.toml` only you write (§11). Engram is untouched: the reader in `crates/engine/src/engram_reader.rs` only
issues HTTP GETs against Engram (`http://127.0.0.1:7437` by default) and never writes to it.

## 7. Troubleshooting

- **`~/.mnemora/data/.mnemora.db.migrate.lock` left behind** — the startup migration lock (`pid unix_millis`); it
  is stale when its owner pid is dead or it is older than 120 s, and the next open breaks it. `mnemora doctor`
  reports `warn stale_lock` for a lock it judges abandoned; if `mnemora ps` reports nothing running, it is safe to
  remove.
- **"database is locked"** — one SQLite writer per database, `busy_timeout` 5 s; a second opener (`mnemora doctor`,
  a second daemon on the same `--data-dir`) can hit it. Wait and retry; `mnemora run` itself refuses to start while
  a healthy instance answers on the recorded URL.
- **`engram` check degraded** — the optional Engram reader cannot reach its base URL. Engram is optional: capture,
  search, trace and review keep working.
- **`context7 … not probed`** — the probe is hand-rolled over std, which cannot speak TLS, so an `https://` base is
  reported `ok` with that note instead of a guess. Point `MNEMORA_CONTEXT7_URL` at an `http://` mirror for a probe.
- **`timeout after …ms — daemon may still be working`** — the client gave up waiting, the daemon did not fail. A
  full `/sync` runs for seconds on a big root; check the result with `quipu_brief` or `/quipu doctor` instead of
  retrying blind. The chip and widget keep their previous state, so `🧠 Mnemora Quipu · Online` after a timeout is
  accurate.
- **`offline: …`** — the opposite case: nothing answered at the socket level (daemon stopped, wrong port in
  `MNEMORA_QUIPU_URL`). This is the only complaint that flips the chip to `🧠 Mnemora Quipu · offline`.
- **Log** — `~/.mnemora/mnemora.log` (state files live in the data dir's parent), lines of
  `<rfc3339> <LEVEL> <request_id> <message>`, rotated to `mnemora.log.1` past 8 MiB; `mnemora logs -f` follows it,
  `--log-level`/`MNEMORA_LOG_LEVEL` widen it.

Day-two operations — is it up, which scope am I in, restart, follow the log, re-sync one scope, full reset — are in
[`RUNBOOK.md`](RUNBOOK.md), one symptom per section.

## 8. Dogfood without touching your other projects

The install above is **project-scoped**: `.pi/settings.json` in this repo declares the
package by absolute path, so the extension loads only while pi runs here — your other
projects never see it.

```bash
# already prepared in this repo (adjust the absolute path if you move the clone):
cat .pi/settings.json
# → { "packages": [ { "source": "/…/Mnemora-Quipu/tools/typescript" } ] }
```

First use, in order:

1. Open pi inside this repo → grant **project trust** when asked (it is your own code).
2. Start the daemon: `./target/debug/mnemora run` (or `mnemora run` once installed).
3. Verify: the footer chip shows `🧠 Mnemora Quipu · Online` and no widget appears — the widget only shows while the
   daemon is offline or degraded.
4. Work normally — `quipu_capture`, `quipu_search`, `quipu_trace` — and check `/quipu doctor`.

Notes:

- The daemon does **not** need to be running in other projects: without it the chip shows
  `🧠 Mnemora Quipu · offline` and the widget says `Mnemora Quipu` + `offline since 14:32` (a clock time, so it stays
  accurate); nothing breaks, nothing injects.
- Data lives in `~/.mnemora/data` regardless of project; **who** uses the brain is scoped,
  **where the brain lives** is not.
- To go global later: move the package entry from `.pi/settings.json` to
  `~/.pi/agent/settings.json` (`pi install <path>` without `--local`). One step, no reinstall.
- `.pi/settings.json.README.md` explains why the file is project-scoped and portable.

## 9. Global deployment (v1.1)

Section 8 is per-repo; this is the same daemon and extension serving every project. Build once, then install the
user service and the extension.

### The shortcut: `mnemora install`

```bash
cargo build --release
./target/release/mnemora install           # writes the unit, prints what to run next
./target/release/mnemora install --check   # the report plus the exact unit text, writing nothing
systemctl --user daemon-reload && systemctl --user enable --now mnemora.service
systemctl --user is-active mnemora.service # active
curl http://127.0.0.1:7461/status          # the service's scope and health
```

`install` renders the same unit `mnemora service` prints below — this binary's `current_exe()` plus the absolute
`--data-dir` (and `--port`/`--bind`/`--log-level` when given, the level as `Environment=MNEMORA_LOG_LEVEL`) — and
writes exactly one file: `$XDG_CONFIG_HOME/systemd/user/mnemora.service`, else
`~/.config/systemd/user/mnemora.service`. It never writes a system path, so it never needs `sudo`. It also prints,
and never runs, the `systemctl --user` lines above and the extension's `pnpm install` / `pi install` commands (§3):
no socket is opened and no process is managed. Nothing is written into the data directory.

Re-running is idempotent, and the file's first line (`# Generated by …`) is the ownership
record: an unchanged unit is left untouched (`unchanged`, same bytes, same mtime), a stale one this command owns is
rewritten (`updated` — after the binary moves or a flag changes). Everything else is refused with one legible line
and nothing written: a unit file without that marker (it is not this command's to overwrite — `mv` it aside first),
a relative `--data-dir` (the unit sets no `WorkingDirectory=`, so a relative path would resolve against systemd's
cwd), and a run with neither `HOME` nor `XDG_CONFIG_HOME` set. `--check` takes the same path with the writes
removed: it prints what it would do and the bytes it would write, and reports `would overwrite` for a stale unit of
its own instead of touching it.

### The manual path (the reference)

The three steps by hand, for a machine where the binary is already built:

```bash
cargo build --release
./target/release/mnemora service > ~/.config/systemd/user/mnemora.service
systemctl --user daemon-reload && systemctl --user enable --now mnemora.service
systemctl --user is-active mnemora.service     # active
curl http://127.0.0.1:7461/status              # the service's scope and health
```

`mnemora service` prints one `systemd --user` unit: `ExecStart` is this binary's `current_exe()` plus the flags you
passed (`--log-level` becomes `Environment=MNEMORA_LOG_LEVEL`), `Restart=on-failure`; `--unit-path <absolute file>`
writes it instead of printing (no directory is created); `service start|stop` print the `systemctl` lines.

**The extension, everywhere.** Declare the package by absolute path in pi's user settings — the only global
location; what pi loads there, and when, stays pi's own rule:

```bash
pi install /absolute/path/to/Mnemora-Quipu/tools/typescript   # writes ~/.pi/agent/settings.json
pi list                                                       # confirm the declaration
```

That file holds `{"packages":[{"source":"/absolute/path/to/tools/typescript"}]}` alongside anything else;
`~/.pi/settings.json` is **not** a path pi reads — an entry parked there loads in no project.

**One daemon, many scopes.** Every project is served by that one daemon: **who** uses the brain stays scoped,
**where** it lives does not. The unnamed default scope is the daemon's cwd, and the rendered unit sets no
`WorkingDirectory=`, so never rely on it — ask instead, read-only:

```bash
curl -s "http://127.0.0.1:7461/scope?root=/abs/path/to/project"   # → {"scope":"project@…","root":"/abs/path"}
```

`/scope` creates no scope row and reads no store. A missing root is a `400` naming it; a parent holding several
candidate repositories fails closed and lists them (`ambiguous scope (fail-closed D10/D15): …`). The extension
resolves its own cwd this way once at session start and names that scope on every scoped request, `quipu_brief`
(`/summary`) and `quipu_status` (`/status`) included: their payloads echo the scope they counted, so the widget and
the briefing describe your project instead of the service daemon's cwd. `/doctor` keeps answering for the daemon
itself, and an unnamed request still gets the daemon's own scope (that is what `mnemora run` from a repo does).

## 10. Second-brain sources

**(a) Bind once.** `./target/debug/mnemora bind-scope Mnemora-Quipu@318b177d --project mnemora-quipu` is the only
writer of `mq_scope_bindings`; `--show <scope>` reads one scope's active bindings, `--force` rebinds a project that
already points at another scope, and like `restore` it refuses while the daemon in that data dir answers.

**(b) Every successful `/sync`** pulls one bounded page of Engram previews for the bound project and stores episode
refs — metadata only, the observation bodies stay in Engram (`promote_full_text` stays off). The response adds
`engram_promote {candidates,promoted}` and `timings.engram_promote_ms`.

**(c) Every promoted ref** of an active observation also enters the review queue as a `fact_revalidation`
candidate: nothing becomes a fact without the human verdict (D25).

**(d) `doctor`'s `orphan_refs`** counts only refs that are neither cited by a fact nor in review.

**(e) Endpoint.** `ENGRAM_URL` (full base URL) or `ENGRAM_PORT` override the default `http://127.0.0.1:7437`;
Engram offline is not a sync failure: `/sync` still answers 200, logs one line and promotes no refs.

## 11. Retrieval gate (opt-in)

`~/.mnemora/config.toml` is hand-written — the daemon never creates or rewrites it — and one section lives there:

```toml
[retrieval]
min_lexical_fraction = 0.5   # 0 < f <= 1; enables the gate
lexical_gate = false         # explicit off, wins over the floor
max_tokens = 2048            # fact page budget; 0 = no facts
provenance_max_tokens = 1000 # provenance map budget; 0 = empty map
cap_per_source = 0           # per-arm cap before fusion; 0 = disabled
```

`min_lexical_fraction` is a **relative** lexical admission gate on the FTS5 page, applied before RRF fusion (and before
the graph walk seeds from that page): a candidate whose bm25 relevance is below `fraction ×` the best relevance **of
the same hit kind** is dropped. Per kind, because nodes, facts and symbols are three bm25 corpora the indexes do not
share: normalizing inside a kind cancels the idf scale, so one value works across corpora, and a kind whose page holds
a sole candidate is never emptied. The gate is **OFF by default** — no config file, no `min_lexical_fraction` or an
out-of-range floor (`0`, `>1`, `NaN`) leaves the pipeline byte-identical to the one before the gate existed.
`MNEMORA_LEXICAL_GATE` is the operator kill switch: `0`, `off`, `false` or `no` disables it whatever the file says, and
no other value enables it (`1` alone changes nothing — the file's fraction is what turns the gate on). Nothing is
cached, so an edit takes effect on the next retrieval.

Honest limitation: `bm25()` magnitude is not a quality score. A word that appears in most rows has its idf clamped (FTS5
floors a non-positive idf at `1e-6`), so it carries almost no absolute lexical weight — the fraction is a relative
threshold over the candidates of one page, never a promise that whatever survives is relevant.

The other three keys of the same section are the hindsight budgets — D28-P5's config-driven side, each shipped with a
default so no read ever runs without one:

- `max_tokens` (default `2048`) — the token budget of a `/search` page, spent in **rank order**: a fact whose cost does
  not fit steps aside for the shorter facts ranked behind it instead of evicting them, and a floor of one returns the
  top-ranked fact whole (deliberately over budget, because that is the answer that was returned) rather than an empty
  page that reads as "this scope knows nothing about that". `0` means **no facts** — the explicit "references only"
  request — so the page answers `rows: []` with `tokens: 0` and `truncated: true` when the query did match. The page
  always reports what it cost (`tokens`) next to the byte/row ceiling (`bytes`, `truncated`, `max_bytes`, `max_rows`),
  which stays the primary budget.
- `provenance_max_tokens` (default `1000`) — the same budget over the `/trace` provenance map, spent in reference order
  with the same skip rule. Its `truncated` is exactly "the budget discarded something", which is why `omitted` (the row
  exists, it did not fit) and `missing` (nothing to resolve, not a budget cut) are separate arrays: a dangling reference
  never reads as a budget verdict, nor the reverse. `0` yields an empty map, with every resolved reference in `omitted`.
- `cap_per_source` (default `0`, **disabled**) — a per-arm cap applied at the RRF fusion point, so an expanding graph
  walk cannot crowd the lexical arm out of the merged pool. Off by default on purpose (RE doc §4.3): until our own
  distribution of arms per query is measured, a cap would tune a constant nothing observed.

The unit is one **estimated token = `ceil(words / 4)`** of the text the payload actually carries — a row's preview, a
provenance uri — a deterministic heuristic, never a tokenizer: no model, no table, no network (D8), and the same text
always costs the same.

The same hand-written file carries the compass section — two keys, both defaulted, so writing neither is the shipped
behaviour:

```toml
[compass]
enabled = true          # false = serve {"enabled": false} and materialize nothing
max_age_seconds = 0     # 0 = delta only: the clock alone never revalidates the artifact
```

`max_age_seconds` is the named degradation's window: an artifact older than it **with no delta activity pending** is
revalidated in full (`reason: "artifact_expired"`). An expired artifact that does have a fact written after its
watermark takes the cheap delta arm instead — the watermark is what the artifact is for, not the clock. `0` disables
that window entirely and leaves the artifact refreshed by delta plus the two other named reasons
(`schema_version_changed` after an upgrade, `forced_refresh` on `?compass=full`). An edit takes effect on the next
`/summary` read: nothing is cached outside the store.

## 12. Incident workflow: record → triage → resolve

Mnemora has a first-party incident ledger: **your** record of what failed, what was missing and what was confusing in
your own daily workflow, so the product's developer can improve it. It is not telemetry and not auto-capture — nothing
is recorded unless you record it, and nothing leaves the machine: an incident is one local row in your own database
(migration 016, `mq_incidents`).

**Record.** One command, and the category is printed back:

```bash
./target/debug/mnemora incident "quipu_search returned zero rows for a fact I captured an hour before" --category bug
# → incident 1 filed: category bug, status open
./target/debug/mnemora incident "no command told me which scope my search used"
# → incident 2 filed: category bug, status open        (--category defaults to bug)
```

Categories: `bug` (something failed), `gap` (something was missing), `confusion` (something was unclear), `perf`
(something was slow). The scope resolves from the cwd with the same fail-closed cascade every command uses (§9), the
write rides the store's single writer, and the daemon may be running — like `hook commit` it needs no `mnemora stop`.
Text marked `<private>...</private>` is stored as `[REDACTED]`, and the command says so when it had to
(`note: declared-private spans are stored as [REDACTED]`); an unclosed `<private>` redacts the rest of the text (fail
closed). Nothing else is rewritten: the ledger stores what you typed, redacted rather than refused.

From inside a session, `quipu_incident` files the same row. It exists for the one thing the CLI cannot see: the agent
attaches the session context (`{"tool":"quipu_search","query":"pending reviews by kind"}`, stored with the scope it was
filed in) as `context_json`. It is human-triggered only — the agent registers what you ask it to register, never on
its own initiative (D15), and the tool description says so.

**Triage.** The waiting queue, one line per incident:

```bash
./target/debug/mnemora incident --list
# → incident 1: bug · 2026-12-05T10:00:00.000Z · quipu_search returned zero rows for a fact I captured an hour…
# → incident 2: bug · 2026-12-05T10:04:11.000Z · no command told me which scope my search used
```

`--list` prints what waits in filing order — `open`, plus `triaged` if a row was acknowledged (no shipped command sets
`triaged`: it is schema vocabulary for a later surface, and an acknowledged incident is still in the queue) — with the
text cut at 80 characters, `…` marking the cut. Nothing waits answers `no incidents waiting`. The same queue is
readable from `/summary`: `totals.pending_reviews_by_kind.incident` counts it beside the typed review kinds and
`totals.incidents_open` breaks it down per category (`{"bug":2,"gap":0,"confusion":0,"perf":0}`, always the full
vocabulary so the shape is stable). The two queue scalars — `pending_review` and the widget alias `pending_reviews` —
keep counting the typed candidates alone: the by-kind map is what composes the whole queue, which is why a waiting
incident inflates the map and not those scalars. `quipu_brief` is the same `/summary` payload, so it carries both keys
without a second projection.

**Resolve.** One decision per incident:

```bash
./target/debug/mnemora incident --resolve 1   # → incident 1 resolved
./target/debug/mnemora incident --dismiss 2   # → incident 2 dismissed
```

Both leave the queue and both counts, and neither deletes the row: the text, the category, the context and the filing
instant stay readable. Neither is repeatable — a second `--resolve 1` is refused with
`incident 1 is already resolved (mnemora incident --list lists the waiting ones)` — and an id that is not a waiting
incident of your scope is refused by id with the same remedy. Status moves only here: the table carries no trigger and
nothing promotes a row automatically.

**Out of scope for this round (S5).** Exporting an incident to a GitHub issue. The ledger comes first; distribution is
a later decision with its own round, so no incident is ever sent anywhere by this build.

## 13. The deterministic multi-index

The graph does not have one index: it has six. They were built one at a time, each for the query that needed it, and
until version 1.6 they were only *implied* by the schema, which made them a declared thing — the structural half of
KAG's multi-index, without its reasoning engine (see "What is deliberately NOT adopted" at the end of this section).
Version 1.8 adds the sixth (`evidence_inverse`, §18), declared exactly like the other five.

### The registry (`GET /indexes`, migration 017)

`mq_indexes` holds one row per declared index, and each row answers four questions: what key it orders by
(`key_shape`), which query it serves (`serves_query`), when it is fresh (`freshness_contract`), and that it never
feeds ranking (`ranking_never`). The five declarations of version 1.6 are the indexes that already existed:

| index | orders/looks up by | serves | fresh |
|---|---|---|---|
| `entity_cooccurrence` | the materialized unordered node pair, canonicalized `node_a < node_b` (migration 014) | `/entity/<id>/partners` | on fact-write, one increment per inserted fact row |
| `source_versions` | `mq_source_versions` rows keyed by `(source_id, content_hash, version_label)` | `version_drift` coupling and a unit's version history | on changelog sync (same content, no new row) |
| `bridge` | `mq_edges` ends, either side: knowledge node ↔ projected `code_symbol` node | `/trace` edges and a unit's linked symbols | on capture — `quipu_link` writes, readers never mint |
| `subject` | `mq_facts.subject_node_id` (the B-tree `idx_mq_facts_subject` of migration 001) | `/graph/query` node walk, `/trace` | on fact-write: the fact row *is* the index |
| `object` | `mq_facts.object_node_id` (the B-tree `idx_mq_facts_object` of migration 001) | `/graph/query` node walk, a unit's linked edges | on fact-write: the fact row *is* the index |
| `evidence_inverse` | `mq_fact_evidence.source_id` read backwards, plus the bridge ends (migration 021, version 1.8) | `/source/<id>/facts` and `/file/facts` | on capture: the evidence row *is* the index |

```bash
curl -s 127.0.0.1:7461/indexes | jq .
# {"count":6,"indexes":[{"name":"bridge","key_shape":"…","serves_query":"…",
#                        "freshness_contract":"…","ranking_never":true}, …],
#  "truncated":false,"max_bytes":8192}
```

`/indexes` is a registry, not a lookup: it has **no 404 arm** and answers the same six rows for every scope, because
the declarations are schema data rather than per-scope data. It pays the D28-P5 byte budget like every reading surface
(`max_bytes`, default 8192, trimming whole declarations and reporting `truncated`), and `/summary` carries one
additive key — `indexes`, the count of declared indexes — beside the frozen `totals` block. Per-index state belongs to
`/indexes`, never to the totals.

**One index, one home.** A declared index is written by a migration and read by `engine::store::indexes`; nothing else
in the daemon re-lists it. Adding an index in a later round means a migration (the row) plus the read that uses it —
never a second hand-maintained list in code, which is exactly the duplication this round removed.

### The `ranking_never` rule is LAW, not a convention

This is the one rule the schema enforces rather than describes:

```sql
ranking_never BOOLEAN NOT NULL DEFAULT 1 CHECK (ranking_never = 1)
```

No index row may ever declare itself a ranking input. A hand-written `INSERT` with `0` is refused, an `UPDATE` to `0`
is refused, and omitting the column takes the default, which *is* the rule — there is no configuration key, no flag
and no code path that lifts it. The reason is the same one that keeps the co-occurrence table out of the scores (its
migration's "honesty note"): an index that shaped a ranking would stop being a deterministic lookup over stored keys
and become a relevance mechanism, which is a different thing with a different admission bar (D8: retrieval is FTS5 +
graph traversal + RRF + the ACT-R salience term). If such a mechanism is ever proposed, it arrives as its own round
with its own evidence — not as a row in this table.

### The Knowledge Unit reader (`GET /ku/<fact_id>`)

A **Knowledge Unit** is not a new table. `mq_facts` already carries subject, predicate, object, the bitemporal columns,
the provenance and the lifecycle; the unit is the declaration of that shape as the unit of *retrieval*. `GET
/ku/<fact_id>` serves it as ONE budgeted payload:

```bash
curl -s "127.0.0.1:7461/ku/12?scope=mnemora-quipu@318b177d" | jq 'keys'
# ["evidences","fact","max_bytes","object","reason","scope","symbols","topic","truncated","verdict","versions"]
```

- `fact` — the fact row (predicate, text, lifecycle, derived freshness, expiry, supersede link, recorded_at,
  attributes);
- `evidences` — its `mq_fact_evidence` rows, each with the state the trace classifies (`present`, `stale_source`,
  `orphan`, `missing`);
- `versions` — the version history of the sources it cites (`mq_source_versions`: verbatim label, file hash, line
  range, bullet count, footer destination) — empty when it cites nothing;
- `symbols` — the code symbols bridged to it, resolved through `mq_edges` to `mq_code_symbols` at **either** end
  (`end: "source"|"target"`, plus the file path, kind and declaration lines); a projected node whose symbol row is
  gone still reports its identity, so a link is never hidden;
- `verdict` + `reason` — the freshness verdict, produced by the same `engine::trace` call `/trace` makes, so a unit
  and a trace of one fact can never disagree (including the honesty line that a fact with no evidence is never
  `active` — it is `needs_review` / `no_evidence`);
- `topic`, `object`, `scope` — the context: the subject node, the object node or scalar value, and the canonical scope
  id.

This is the multi-index **entry point**: one fact is reachable from any of the declared indexes (its subject, its
object, the pairs it forms, the versions it cites, the symbols it is bridged to, and its evidence — §18 reads that last
one backwards), and the unit hands back all of those at once instead of making the caller run five reads. It is a read, full stop: no edge is minted (D24-H3 — `quipu_link`
stays the only bridge author, pinned by a test), no access-log row is written, no freshness transition happens.

An unknown fact id is a `404` naming the fact and the scope; a non-integer id is a `400`. Budget: the collectable rows
are trimmed in a documented order — linked symbols first, then version rows, then evidence rows, whole rows only —
until the payload fits `max_bytes` (default 8192) with `truncated: true`. The fact row and its verdict are the answer
and are never dropped, so a budget below the envelope returns the envelope, exactly like `/decisions`.

Both reads are served reads in the D28-P5 sense and accrue under their own kinds: `/indexes` and `/ku` appear in the
per-kind listing of `/summary` and `/status` (`usage.kinds`), measured on the payload the caller received.

### What is deliberately NOT adopted

KAG ships three things; this round took one.

- **The Solver (a reasoning engine) — never.** D8/D9 exclude it from the daemon for good: multi-step querying is the
  host agent's pattern, not a resident service's. Nothing in this round plans multi-step reasoning here.
- **Semantic embeddings — v2 candidate, with its own trigger.** `docs/plan.md` §9 registers it as v2's L3(c) design
  with the explicit `>50k facts` trigger (or a measured cross-repo lexical failure). Not a default, not an option in
  this build: retrieval today is FTS5 + graph traversal + RRF + ACT-R, all deterministic.
- **Knowledge Units as a new store — no.** The unit is a reader over rows that already existed; the multi-index is a
  declaration of indexes that already existed. That is the whole point of calling this the *structural* piece.

## 14. Extractor identity and re-parse invalidation

An index can be stale without a single byte changing: upgrade a grammar, or change how this build names and hashes
declarations, and every stored symbol row becomes the answer of a *different* extractor. Version 1.7 makes that
observable, and makes it invalidate.

### The three columns (migration 018)

`mq_files` now records, per indexed file, the identity of the extractor that produced its symbols:

| column | what it names |
|---|---|
| `parser_id` | the parser that read the grammar — the tree-sitter grammar crate (`tree-sitter-typescript`, `tree-sitter-rust`, …) |
| `grammar_revision` | that crate's version, i.e. which grammar tables the parse ran against |
| `extractor_version` | the revision of this build's **own** extraction rules (kinds, qualified names, canonical body, deferred imports) |

They are three dimensions of one fact on purpose: "the grammar moved" and "we changed how we name things" invalidate
the same way but are not the same event, and a diagnosis that could not tell them apart would be guesswork. The
content hash stays exactly what it always was — the hash of the file's bytes, never of the parser.

```bash
sqlite3 ~/.mnemora/data/mnemora.db \
  "SELECT path, parser_id, grammar_revision, extractor_version FROM mq_files ORDER BY path;"
# src/auth.ts|tree-sitter-typescript|0.23.2|1
```

### The rule

- a stored identity **equal** to the running one ⇒ the stored symbols were produced by this build ⇒ the warm-sync
  stat gate still skips the file (unchanged content, unchanged identity);
- any **difference** ⇒ the file is stale ⇒ the next `/sync` re-parses it, even when its bytes, size, mtime and content
  hash are all unchanged. The symbol rows are reused by identity (`qualified_name` + `body_hash`), so the rewrite is
  not churn: same rows, refreshed metadata, one parse;
- rows written before migration 018 hold `legacy/unknown` in all three columns. That is a deliberate placeholder, not
  a claim: it matches nothing, so the first sync after the upgrade re-parses those files once and then converges.

```bash
curl -s -XPOST 127.0.0.1:7461/sync -d '{"root":"/path/to/repo"}' | jq '{files_persisted,files_skipped}'
# first sync after a grammar bump: the affected files appear as persisted, once
```

The literals live with the packs (`Lang::parser_id` / `Lang::grammar_revision` in
`crates/engine/src/codegraph/langs/mod.rs`), and `EXTRACTOR_VERSION` in `crates/engine/src/codegraph.rs` is bumped by
hand in the same commit that changes a pack's output. `crates/engine/tests/codegraph.rs` reads `Cargo.lock` and fails
when a declared grammar revision drifts from the dependency the workspace actually builds, so the declaration cannot
become fiction.

## 15. The retrieval gold set (eval corpus and ablations)

Version 1.7 adds a **frozen** retrieval corpus to the engine test tree. It measures; it never tunes. No ranking knob,
no ablation switch, no config key reaches production: the corpus reads the shipped arms through their existing public
entry points and nothing in `query` knows it exists.

```bash
cargo test -p engine --test eval -- --nocapture
# fts-only   recall@5=0.958333 mrr=1.000000
# graph-only recall@5=0.041667 mrr=0.166667
# fused      recall@5=1.000000 mrr=1.000000
```

The pinned baseline for corpus `v17.0-1`:

| mode | what it ranks by | Recall@5 | MRR |
|---|---|---|---|
| `fts-only` | the lexical (FTS5) arm alone | 23/24 | 1.000 |
| `graph-only` | the graph arm alone, seeded by the pipeline's own rule | 1/24 | 0.167 |
| `fused` | the shipped weighted fusion (no salience term) | 24/24 | 1.000 |

What the first baseline already says (and why the corpus is worth having): the lexical arm cannot see a node whose
name shares no trigram with the query (`billing` ↛ `Invoice ledger`), the graph arm alone reaches almost nothing, and
the fusion recovers exactly the id the lexical arm misses. That is a measured claim, not an argument.

The corpus lives in `crates/engine/tests/eval/`:

| path | what it is |
|---|---|
| `eval/fixture/src/*.ts` | the fixture repository the symbol ids come from |
| `eval/corpus.rs` | the curated facts and edges, the queries with their gold ids, the id map, `VERSION`/`SHA256` |
| `eval/runner.rs` | the three modes, Recall@K / MRR, and the per-case report |
| `eval.rs` | the test target: frozen pin, id map, determinism, baseline, ablation distinctness |

### How to extend the corpus

1. Add the case (and, if it needs new knowledge, the fixture file / fact / edge) in `eval/corpus.rs`.
2. Bump `VERSION` (a new baseline is a new version, never a silent edit) and run
   `cargo test -p engine --test eval the_gold_corpus_is_frozen` — it prints the hash the corpus now has; copy it into
   `SHA256`.
3. Run `cargo test -p engine --test eval report_the_corpus_numbers -- --nocapture`: it prints the id map the fixture
   produced (fill `FIXTURE_IDS`) and each mode's `recall@5`/`mrr` per case.
4. Repin `BASELINE` in `eval.rs` with those numbers (write exact fractions where the value is one, e.g. `23.0/24.0`,
   so the pin documents itself), and add the new case's gold ids **by intent** — never by reading what the engine
   returned, which would fit the corpus to the answer.

Gold ids are row ids, which is why the fixture's insertion order is part of the contract: `the_fixture_still_produces_
the_ids_the_corpus_names` fails the moment an id stops naming what the corpus says it names.

## 16. Per-endpoint telemetry (`GET /status`)

`/status` now answers two questions per endpoint: what it costs, and how often it answers with less than was asked for.

```bash
curl -s 127.0.0.1:7461/status | jq .telemetry
# {"window":"-24 hours","endpoints":[
#   {"endpoint":"/search","calls":12,"p50_ms":2.0,"p95_ms":9.0,"truncated":3,"partial":0}, …]}
```

- **Latency** — `p50_ms` / `p95_ms` are the nearest-rank percentiles of the series the daemon already records on every
  request (`request.<endpoint>.duration_ms`, migration 009). `/status` aggregates the same rows `/metrics` reports and
  uses the same `MetricSummary`, so there is one definition of percentile in the product, not two.
- **`truncated`** — how many answers of this endpoint declared `truncated: true`: rows were dropped to fit a budget
  (D28-P5).
- **`partial`** — how many answers served the documented **floor** whole, over the byte budget the payload itself
  reports. `/indexes`, `/ku`, `/search`, `/entity` and `/graph/query?kind=code` never return an empty answer for a
  budget that cannot hold the envelope, because an empty answer reads as "this scope knows nothing"; those answers
  count here instead of in `truncated`, since nothing was dropped. A page that does not report its budget (like
  `/decisions`) is not counted — an honest gap in the measurement, not a verdict guessed from a request parameter.
- **Window** — the same 24 h default `/metrics` uses, echoed as `window`.
- **Not counted** — a refused read (4xx) is not an answer, an answer that fits counts nothing, and agent ROLE is
  **out of scope**: the daemon cannot observe which role a caller has, and a field nobody can measure is a claim.

`telemetry` is an additive sibling of `usage`, `jobs` and `engram`; every key `/status` had before keeps its name,
type and meaning. The counts describe the calls served *before* this read (the payload is built first), exactly like
the `usage` counters — so `/status` never counts itself.

## 17. Reference and module resolution (`mq_unresolved_refs`)

Until version 1.8 the code graph *stored* imports and resolved none of them: every import is a `pending` row in
`mq_unresolved_refs`, and "pending" was the whole story. Version 1.8 adds the pass that answers where each import
points, using the project's own declared rules rather than a string concatenation — Mejoras 1 and 18 of
`docs/review/`, which is the "big bet" the earlier rounds deferred.

### The four verdicts (migration 019)

Migration 019 rebuilds the ref table (a `CHECK` cannot be `ALTER`ed) with the widened state vocabulary and the evidence
columns. Every ref lands in exactly one state:

| state | meaning | recorded evidence |
|---|---|---|
| `resolved` | one destination, proven by the project's rules | `target_path`, plus `target_symbol_id` when the import names a binding that the resolved file declares |
| `external` | the dependency is outside this repository — **not a failure** | `resolution_reason` (`declared_dependency`, `outside_the_module`, `standard_library`) |
| `ambiguous` | several plausible destinations; nothing is chosen | one `mq_ref_candidates` row per destination |
| `failed` | no destination | `resolution_reason` (`module_not_found`, `ambiguous`-free cases, `no_module_provider:<lang>`, …) |

Every verdict also records the rule that produced it (`resolution_rule`: `ts.relative`, `tsconfig.paths`,
`tsconfig.baseUrl`, `package.exports`, `package.imports`, `package.dependency`, `cargo.module`, `cargo.member`,
`cargo.dependency`, `go.module_path`, `relative`), the attempts, and the resolver version.

```bash
sqlite3 ~/.mnemora/data/mnemora.db \
  "SELECT f.path, r.ref_name, r.status, r.resolution_rule, r.target_path, r.resolution_reason
     FROM mq_unresolved_refs r JOIN mq_files f ON f.id = r.from_file_id
    ORDER BY f.path, r.id;"
# src/main.ts|@lib/util|resolved|tsconfig.paths|src/lib/util.ts|
# src/main.ts|left-pad|external|package.dependency||declared_dependency
```

A name is never a relation: a binding that merely *matches* a declaration somewhere proves nothing (Mejora 18's
acceptance criterion 2). A `resolved` verdict always names the file it proved; the symbol id is filled only when the
declaring file really holds the binding — a side-effect import, a Go package and a re-export prove the module and claim
nothing more. Overloads share a name by design, so the lowest symbol id wins (the same rule `POST /link` applies).

### Who resolves what (S4)

| pack | rules |
|---|---|
| TypeScript / TSX / JS | relative paths; `tsconfig.json`/`jsconfig.json` `paths` (most specific pattern wins, every target probed) and `baseUrl`; `package.json` `exports`/`imports` (every declared condition is a candidate) and its dependency lists |
| Rust | `crate`/`self`/`super` module paths, crate-root items, workspace members from the root `Cargo.toml` (literal members and one trailing `/*` glob), each member's `[dependencies]`, `std`/`core`/`alloc` |
| Go | the `go.mod` module path (the longest matching module wins), nested modules included |
| every other pack | **relative specifiers only**; anything else is `failed` with `no_module_provider:<lang>` |

That last row is deliberate: Mejora 18 says a provider lands "sólo cuando exista evidencia suficiente", so a pack
without one reports the absence instead of filing a Python/Java/C# module as `external`, which nothing in the tree
proves.

Two honest limits, stated rather than discovered: a *conditional* `exports` branch that exists on disk is a candidate,
not a pick (the compiler resolves differently from the runtime/bundler, and this pass does not guess which one is
speaking); and a nested `tsconfig.json`/`package.json` is not read in v1.8 — only the repository root's.

### When it runs, and when it goes stale

Resolution runs inside `/sync` right after the parse phase, and only over the refs that are **due**:

- the ref is `pending` (a new or rewritten import);
- its stored `resolver_version` is not this build's (`RESOLVER_VERSION` in `crates/engine/src/codegraph/resolution.rs`);
- the manifests that govern *its* ecosystem changed (`config_fingerprint`: `tsconfig.json`/`jsconfig.json`/
  `package.json` for TS, the root and member `Cargo.toml`s for Rust, every `go.mod` for Go) — so editing a tsconfig
  re-resolves the TypeScript refs and leaves the Go ones alone;
- or a `resolved` verdict's destination stopped being true (the target file is no longer indexed, or the symbol row it
  named is gone).

A sync with nothing due resolves nothing: `resolution.attempted` is `0` and no attempt counter moves, so the warm-sync
skip of version 1.7 keeps intact. The phase reports itself additively:

```bash
curl -s -XPOST 127.0.0.1:7461/sync -d '{"root":"/path/to/repo"}' | jq '{timings, resolution}'
# {"timings":{"resolve_ms":1,…},
#  "resolution":{"attempted":4,"unchanged":0,"resolved":1,"external":1,"failed":2,"ambiguous":0,"candidates":0}}
```

**The resolver identity is not the extractor identity.** Version 1.7 records *what parsed the bytes* (`parser_id`,
`grammar_revision`, `extractor_version`); resolution is a second question — *what decided where the import points* — so
it carries its own version in its own column. Bumping `RESOLVER_VERSION` re-resolves every stored ref **without
re-parsing a single file**: no content hash, parser id or extractor version is touched, and the file phase still skips
unchanged files. A pre-019 row holds `legacy/unknown`, which matches no running resolver, so the first pass after the
upgrade converges instead of trusting a verdict nobody wrote.

**Resolution writes code-ref state only.** No `mq_edges` row is minted, no node is created, no fact changes: `quipu_link`
remains the sole author of bridge edges (D24-H3), and `crates/engine/tests/resolution.rs` pins the edge count across a
pass.

## 18. The reverse index (`GET /source/<id>/facts`, `GET /file/facts`)

KAG keeps typed cross-links between the structured knowledge and the fragment that produced it, so retrieval runs in
both directions (§5.5 of `docs/review/MNEMORA_QUIPU_KAG_REVERSE_ENGINEERING.md`). This graph already stored both
directions — a fact cites its sources through `mq_fact_evidence`, and `quipu_link` bridges knowledge nodes to code
symbols — but nothing answered the inverse question. Version 1.8 declares it (migration 021 adds the
`evidence_inverse` row to `mq_indexes`, `ranking_never = 1`) and serves it:

```bash
curl -s "127.0.0.1:7461/source/12/facts?max_rows=10" | jq .
# {"scope":"…","id":12,"source_type":"file","uri":"docs/ledger.md","count":1,"total":1,
#  "facts":[{"fact_id":3,"predicate":"written_to","locators":["lines 12-20"],"symbols":[],…}],
#  "truncated":false,"max_rows":10,"max_bytes":8192}

curl -s "127.0.0.1:7461/file/facts?path=src/ledger.ts" | jq '.facts[] | {fact_id, locators, symbols}'
```

A repo-relative path reaches knowledge through **both** stored relations, and the two proof arrays keep them apart:

- `locators` — the evidence rows whose source `uri` is that path (what capture and the changelog reader write);
- `symbols` — the `mq_code_symbols` the file declares, projected onto `code_symbol` nodes, the `mq_edges` touching
  them, and the facts at the other end of such an edge.

A fact reached by both is **one** row carrying both proofs. Rows are ordered by fact id, capped at `FACT_CAP` (200) in
the engine and at `max_rows` (default 25) on the wire, and byte-budgeted (`max_bytes`, default 8192) with whole rows
dropped and `truncated` reporting every cut.

A source id that is not of the resolved scope is a `404` naming both. A path is not an identity of the store, so a path
nothing reaches answers an empty page (what a repo contains belongs to `/sync`, not here). Both reads are served reads
under D28-P5 and accrue under their own kinds (`/source`, `/file`); neither mints an edge or records an access. Cold
facts (migration 013's archive) are not in the answer: a "which facts cite this" read names live claims.

## 19. The declared ontology (`ontology_term` review kind, migration 020)

KAG's schema-constrained extractor feeds a project schema to a model pipeline so the model emits only allowed types
(§5.2). There is no model here, and the agent — not a pipeline — authors facts. So version 1.8 adopts the *declaration*
and its consequence is a review, never a rejection:

> a capture whose predicate or node type is outside the vocabulary is still written (a novel predicate is exactly the
> Complementary case: `lifecycle_state = candidate`) and an `ontology_term` proposal is queued. Accepting it declares
> the term, or records it as a synonym of the term it names — the human decides which (D15).

`mq_ontology_terms` holds one row per declared term: `kind` (`predicate` | `node_type`), the normalized `term`,
`declared_by` (`seed` | `capture` | `review`) and `synonym_of` for a declared equivalence.

### The seed, and the two modes

The vocabulary is seeded from what the graph already says — every predicate in `mq_facts` and every `node_type` in
`mq_nodes` — and the seed runs **at every store open** (`ontology::seed_vocabulary`, idempotent), not once inside the
migration: a seed baked into the DDL would declare only the terms that existed at the upgrade instant.

KAG §5.2's own lesson is that a project needs both modes, and the empty case is what expresses the first one:

- a kind with **no declared term** is **open** (discovery mode): nothing is declared, so no capture can be "outside"
  it. A brand-new store is here, so it is not buried in proposals;
- a kind with **at least one declared term** is **closed**: a novel term is outside and queues one proposal.

```bash
sqlite3 ~/.mnemora/data/mnemora.db "SELECT kind, term, declared_by FROM mq_ontology_terms ORDER BY kind, term;"
# node_type|entity|seed
# node_type|topic|seed
# predicate|requires|seed
# predicate|uses|seed
```

### Capture and the review

An in-vocabulary capture is byte-for-byte what it always was. An out-of-vocabulary one gains
`ontology_review_ids` (additive, on the response and per item) and one pending proposal:

```bash
curl -s -XPOST 127.0.0.1:7461/capture -d '{"anchors":[{"node":"Invoice","predicate":"requires","object":"review"}]}' \
  | jq '{fact_id, lifecycle_state, ontology_review_ids}'
# {"fact_id":4,"lifecycle_state":"candidate","ontology_review_ids":[7]}
```

One open proposal per `(scope, kind, term)`: a second capture of the same undeclared term reuses it, so a novel
predicate costs a reviewer one decision, not one per fact. The queue is the same `/review` endpoint, filtered by kind:

```bash
curl -s -XPOST 127.0.0.1:7461/review -d '{"kind":"ontology_term"}' | jq '.candidates[] | {id, proposed_a, reason}'
# {"id":7,"proposed_a":"requires","reason":"outside_declared_vocabulary"}

# declare it…
curl -s -XPOST 127.0.0.1:7461/review -d '{"id":7,"decision":"approve","decided_by":"me"}'
# …or record it as a declared synonym of an existing term:
curl -s -XPOST 127.0.0.1:7461/review -d '{"id":7,"decision":"approve","synonym_of":"uses","decided_by":"me"}'
```

`reject`/`dismiss` leave the vocabulary untouched (a decision about the proposal, not about the knowledge), and a
`synonym_of` that names no declared term is a `400` naming the term — a synonym that points nowhere is not recorded.
Nothing computes a synonym (D8): the only way a term enters the vocabulary is the seed or a reviewer's decision.
