# Seq3 — deterministic wiki: curated pages with frontmatter

Status: in flight · Registered 2026-12-05 on top of `d70599a` · Sources: plan.md §9 backlog (wiki candidate, deferred 2026-12-04), compass round v1.3 (mechanical pattern: materialization + delta watermark + named degradation), RE hindsight §6.6/§9.2-8 (source pattern, NOT the LLM content), user decision 2026-12-05: «Páginas con frontmatter»

## Specs

- **S1** (user format decision 2026-12-05): each page carries frontmatter — deterministic fields only: `title`, `topic` (the topic/scope node the page summarizes), `scope_id`, `freshness` (derived: fresh/stale + the watermark instant), `generated_at`, `hash`. NO free-text fields the LLM could write (D8/D9): the body is a deterministic projection of the graph.
- **S2** (compass pattern reuse, v1.3): pages are REFRESHED ARTIFACTS over a delta watermark on `mq_facts.updated_at`; unchanged watermark ⇒ byte-identical page (HSI-018 shape); five-ish named degradation reasons full-refresh (schema_version_changed, artifact_expired, no_baseline, forced, structured_doc_unreadable) — the compass `DegradeReason` enum is REUSED (not re-invented).
- **S3** (D24-H3, frozen): the wiki never mints bridge edges — reading the graph only; `quipu_link` stays the sole author.
- **S4** (D28-P5, frozen): every page render pays a byte budget like every reading surface; budget config `[wiki] page_max_bytes`,DEFAULT- Respect the same config-driven discipline as `[retrieval]`.
- **S5** (deferred-wiki decision, memory 2026-12-04): the value premise — document ingestion existed — is now REAL (changelog self-dogfood at 1728ebf ingested the root changelog; `_source_versions` rows carry it); pages may cite ingested release-notes versions as SOURCES (evidence-only, like source_versions).

## Tasks

> **STOPPED 2026-12-05 (user decision, mid-flight)**: the wiki is PREMATURE as an isolated round. Its premise is not document-ingestion alone — it is the **substrate that only the Engram-replacement design** will provide (a graph for document ingestion + embeddings). All tasks below are DROPPED (not done) and the wiki candidate returns to plan.md §9 backlog with a new trigger: the approved L3(c) replacement design. This doc remains as the rejected registration for that future round to reuse (frontmatter decision recorded) — nothing landed, tree restored byte-clean.

- **T1** [S1,S2] — route: writer — commit: (pending) — engine `wiki` module: page model (frontmatter + deterministic body), renderer per topic node (per-scope: counts/truth per kind, top facts by rank, pending review count, release-notes block status — the compass section schema generalized to topic granularity), storage over `mq_reader_state` (the compass pattern: ONE artifact stream, watermark in last_cursor), refresh entry with delta watermark + DegradeReason reuse; tests RED-first: byte-identity on unchanged watermark, delta moves it, each degradation named and observable, frontmatter fields exactly the S1 set (no LLM-able field), byte budget respected.
- **T2** [S3,S4] — route: writer — commit: (pending) — daemon exposure: `GET /wiki/<topic>` (or /wiki?topic=) serving the artifact bytes with the page payload; additive at /summary? NO — wiki pages are their own surface (compass already owns /summary), so /wiki is standalone; no bridge edge minted (S3 assertion pin in tests); config keys documented.
- **T3** [S1..S5] — route: writer — commit: (pending) — docs: install.md §wiki (configuration, contract, the deterministic guarantee), plan.md §9 wiki candidate stamped closed (with what was NOT adopted from the source pattern: LLM-written content, source_query prompt, maintenance cron).

## Log

- **L1** (2026-12-05): user «Páginas con frontmatter» (option 1, full pages). Standalone surface (compass owns /summary, wiki owns /wiki). Pattern lineage documented: the deferred-wiki decision's premise (document ingestion) is satisfied by 1728ebf.
