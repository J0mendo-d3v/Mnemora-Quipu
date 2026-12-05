# Runbook

Day-two operations: one symptom, one command, the output that means it worked. Every command below is checked
against `crates/daemon/src/main.rs` (CLI), `crates/daemon/src/api.rs` (routes) and the rendered
`systemd --user` unit; install and unit rendering stay in [`install.md`](install.md) §2, §6, §9.

Defaults: port **7461**, bind **127.0.0.1**, data dir **`~/.mnemora/data`** (`mnemora.db`, SQLite in WAL mode,
~5 MB with three scopes), unit **`mnemora.service`**, log **`~/.mnemora/mnemora.log`** (+ `mnemora.log.1`, rotated
past 8 MiB).

## 1. Is it up?

```bash
systemctl --user is-active mnemora.service   # → active    (inactive / failed = not serving)
curl -s http://127.0.0.1:7461/health         # → {"ok":true,"schema_version":14,"version":"1.3.0"}
```

`active` is the unit, `/health` is the daemon answering: `ok:true` plus a `schema_version` that matches your binary
means the store and the build agree (an upgrade interrupted halfway shows the old number — restart, §4). This is
liveness only; `/status` adds scope, uptime and jobs, `/doctor` the nine checks ([`install.md`](install.md) §2).

## 2. Which scope am I in?

```bash
curl -s "http://127.0.0.1:7461/scope?root=$(pwd)"   # → {"root":"/abs/path","scope":"<project>@<rev>"}
```

Send that `scope` on every scoped request (`?scope=<id>`). A request that names none is answered for the **daemon's
own** scope, and the rendered unit sets no `WorkingDirectory=`, so in a service deployment that unnamed scope is
the service cwd's junk scope — never trust it. `/scope` is read-only (no scope row, no store read); a parent with
several candidate repositories fails closed and lists them ([`install.md`](install.md) §9).

## 3. Nothing matches a search I just captured

```bash
curl -s "http://127.0.0.1:7461/summary?scope=<id>"              # → {"totals":{"facts_total":14,…}}
curl -s "http://127.0.0.1:7461/search?q=stale+lock&scope=<id>"  # → {"rows":[{"kind":"fact",…}],"bytes":1345}
```

Search is a **keyword bag**, not a phrase: every word must occur somewhere in the fact, in any order, and words
shorter than 3 characters are dropped — the whole sentence only matches while every word of it is present, so
search the two or three words that must appear. Check `totals.facts_total` first: zero means the capture landed in
another scope (§2), not that search is broken.

## 4. The service died, or I need it reloaded

```bash
systemctl --user restart mnemora.service && systemctl --user is-active mnemora.service   # → active
```

The unit is `Restart=on-failure` with `RestartSec=2`, so a crash restarts itself; `failed` surviving a restart is a
start failure — read `systemctl --user status mnemora.service`, then the log (§5). `mnemora run` refuses to start
while a healthy instance answers, and a second opener on the same data dir can hit "database is locked"
([`install.md`](install.md) §7).

## 5. Follow the logs

```bash
mnemora logs -f                       # prints the whole file, then follows it (there is no -n flag)
tail -n 50 ~/.mnemora/mnemora.log     # just the last 50 lines
journalctl --user -u mnemora.service  # systemd's view: start failures, `run`'s own stdout
```

Request lines are `<rfc3339> <LEVEL> <request_id> <message>` (startup lines carry no request id); rotation to
`mnemora.log.1` happens past 8 MiB and the follower reopens the live file instead of stalling. Widen with
`--log-level debug` (rendered as `Environment=` `MNEMORA_LOG_LEVEL=` in the unit), then restart (§4).

## 6. One scope's data is wrong

```bash
curl -s -X POST http://127.0.0.1:7461/sync -H 'content-type: application/json' \
  -d '{"root":"/abs/path/to/project","mode":"full"}'   # → {"root":"…","mode":"full","files_persisted":62,…}
```

`POST /sync` rebuilds the **code graph** for that root: files, symbols, drift, manifests, git attribution. It is
the only rebuild step v1.1 gives you, and it is code-only — a sync never rewrites a fact, so a wrong fact is fixed
with `quipu_capture` / `quipu_lifecycle` instead. `mode` is accepted (`incremental` is the default; both values run
the same content-hash reconcile today). Read back `files_scanned|parsed|persisted|skipped`, `symbols`, `drift`.

## 7. Manual daemon for debugging

```bash
cargo build -p daemon
./target/debug/mnemora run --log-level debug --data-dir /tmp/mnemora-debug
# → mnemora pid 12345 / mnemora listening on http://127.0.0.1:7461
```

Flags: `--port N`, `--bind ADDR`, `--data-dir DIR`, `--mnemora-url URL`, `--log-level error|warn|info|debug`. Keep
it off the service's store with its own `--data-dir` (and `--port`): one SQLite writer per database — stop it with
`mnemora stop --data-dir /tmp/mnemora-debug` or Ctrl-C. Its scope is the directory you launch it from.

## 8. Post-commit hook (opt-in, S2/S4)

```bash
mnemora hook commit --root "$PWD"   # → hook commit: candidates enqueued: 2, facts: [14, 22], commit: 8913e32
```

Run it after a commit and it fills the review queue instead of writing anything itself: it resolves `--root`'s
canonical scope (default: the cwd, fail-closed like every command, §2), reads the paths the last commit touched
(`git log -1 --name-only -z`, under `LC_ALL=C`), finds the code symbols stored under them, follows the bridge edges
that touch them on **either** end (`mq_edges`, the frozen four relations) and queues one `fact_revalidation`
candidate per fact/symbol/relation, and a later commit that touches the same triple updates that pending
candidate instead of queueing a duplicate (its payload stamps the newest commit and counts `affected_commits`;
a decided candidate never coalesces — a new touch after a review starts a fresh candidate). The human decides it in `quipu_review`
([`install.md`](install.md) §4) — the hook writes no fact, enqueues no job and executes none, and needs no daemon
restart (one write transaction on the store's single writer, so a running daemon is fine). Replaying a commit is
idempotent, so `candidates enqueued: 0` with a `facts: […]` list means that proposal was already queued; a
`--data-dir` without an installed database and an ambiguous root are refused with nothing written; positional
arguments after `commit` are ignored (git passes its own). Flags: `--root DIR` (default: cwd), `--data-dir DIR`.

Install it as a git hook — one line each, nothing watches the filesystem:

```bash
echo 'exec ~/.local/bin/mnemora hook commit --root "$PWD"' > .git/hooks/post-commit && chmod +x .git/hooks/post-commit
echo 'exec ~/.local/bin/mnemora hook commit --root "$PWD"' > .git/hooks/post-rewrite && chmod +x .git/hooks/post-rewrite
```

`post-commit` covers each commit, `post-rewrite` the rebase/amend rewrite (both read `HEAD`, so the rewritten tip is
what gets inspected). Placement is honest by design: **explicit invocation only** — no daemon watches the
filesystem, and a commit made where the hook is not installed proposes nothing; and a **merge commit's combined
diff names no paths**, so it enqueues nothing (`candidates enqueued: 0, facts: []`, `commit: none` in a repository
with no commits yet).

## 9. Full reset (destructive)

```bash
systemctl --user disable --now mnemora.service
rm -rf ~/.mnemora    # every scope's facts, graph, log and pidfile — all of it is gone
mnemora install && systemctl --user daemon-reload && systemctl --user enable --now mnemora.service
```

`~/.mnemora` holds only this daemon's state (`data/mnemora.db`, `mnemora.pid`, `mnemora.log`) plus a hand-written
`config.toml` ([`install.md`](install.md) §11) — this reset drops that file too. The unit's `ExecStart` embeds this
binary's `current_exe()`, so re-render after the binary moves:
`mnemora install` does that (it rewrites only the unit it wrote, and says `updated`), or
`mnemora install --check` prints the unit it would write and writes nothing — the same one
`mnemora service > ~/.config/systemd/user/mnemora.service` renders by hand
([`install.md`](install.md) §9). Uninstall commands and the Engram note: [`install.md`](install.md) §6.

## 10. The job queue drains at startup (S2)

```bash
grep 'jobs drain' ~/.mnemora/mnemora.log   # → … jobs drain: executed=1 retried=0 cap=8
curl -s -X POST http://127.0.0.1:7461/jobs/run -H 'content-type: application/json' -d '{}'   # → {"executed":0,"job":null}
```

`mnemora run` drains the job queue **once at startup, before it announces `listening on`**: the rows (`evidence_fetch`,
enqueued inside a `/sync` manifest version bump — never by §8's hook) are durable at COMMIT, so what a restart could
lose is the execution, and this pass is that missing trigger. Bounded at **8 jobs per drain**, one log line
`jobs drain: executed=N retried=N cap=8` (plus `error=…` when the pass stopped early — it never fails the start). A
refused context7 fetch is requeued, not lost: the row survives as `queued` and retries on the next start or on a manual
`POST /jobs/run`, and the claim (`queued` → `running`, one write transaction on the single writer) keeps the drain and a
concurrent `/jobs/run` from executing the same job twice. Jobs in explicitly named scopes stay manual: the drain asks
for the daemon's own scope, so another scope's queue moves only through `POST /jobs/run` with that scope (§2).

Three caveats, honestly. **Readiness waits for the drain** — it runs before `listening on`, so a slow context7 base
(30 s per request, the client's own timeout) delays readiness and a restart looks hung; that is a slow fetch, not a
daemon failure. **A deterministically failing payload requeues forever**: there is no max-attempt rule (`attempts` only
grows), so a payload that can never succeed comes back on every start. **A crashed daemon's `running` job is not reclaimed** — nothing
returns it to `queued`, so that job's fetch never runs again and `/doctor`'s `stuck_jobs` keeps warning about a `running`
row older than 10 minutes ([`install.md`](install.md) §2).

## 11. Release notes: the counter and the `changelog_parse` row (S4)

```bash
curl -s "http://127.0.0.1:7461/summary?scope=<id>"   # → …, "release_notes":{"files_seen":1,"versions_found":3,"drift_candidates":1}
mnemora doctor                                       # → ok    changelog_parse CHANGELOG.md: 3 version(s) from 1 file(s), hash <sha256>
```

Both read the same record the release-notes stage of the last `/sync` wrote (one writer, two readers, so the two
surfaces cannot disagree). `release_notes` is that **run's** outcome, not a cumulative count: `files_seen` is the
root-level `CHANGELOG`/`CHANGELOG*.md`/`RELEASES`/`RELEASES.md` files it found, `versions_found` the version blocks
they yielded — parsed, not necessarily new, since re-parsing identical content stores nothing — and
`drift_candidates` the version-drift candidates it raised or reused. A scope that never had such a file holds no
record and reports zeros; `changelog_parse` then says so in words and stays `ok`, because a project may ship no
release notes at all. Only a run that could not read a file it found turns that row `warn`, naming the file and the
error.

Four things worth knowing, honestly. **Nothing is deleted.** The version rows are append-only (D25), so deleting the
changelog leaves the stored blocks in place and the previous record behind them: `/summary` and `changelog_parse`
keep naming the last file they parsed until a later run finds one. **The coupling sees this run's adoptions**,
because the stage runs after the manifest stage of the same `/sync` — a manifest and a changelog edited in one
commit agree immediately, while a changed adoption that reached the store another way is only compared on the next
sync. **The stage makes no network call**: it never fetches a changelog URL and never requests a keep-a-changelog
footer destination (`[1.2.3]: https://…`), which is captured as evidence only; the `evidence_fetch` jobs stay the
manifest stage's (§10). **A database that already holds duplicates refuses to migrate**: migration 012's identity
index is created on open, so a store with two rows for the same `(source, hash, version)` — a hand-edited or foreign
file, never one this binary wrote — fails the migration and does not open, instead of the migration deduplicating
rows behind your back.
