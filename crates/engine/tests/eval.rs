//! Retrieval gold set + ablations — round v1.7.0, T2 [S3,S5]
//! (`odd/tasks/v17-integrity-measure.md` S3; Mejora 16 of
//! `docs/review/MNEMORA_QUIPU_PLAN_MEJORAS_INTELIGENCIA_CODIGO.md`).
//!
//! The corpus, the fixture repository and the runner live in the `eval` module
//! beside this file ([`corpus`], [`runner`]). This test target pins the four
//! properties the round asks for:
//!
//! 1. the corpus is FROZEN — its content hashes to the versioned pin, so an
//!    edit is a new baseline, never a silent one;
//! 2. the fixture still produces the ids the corpus names — a shifted id fails
//!    instead of re-pointing a curated label;
//! 3. the runner is DETERMINISTIC — two runs over the same corpus (and a fresh
//!    store) yield identical bits, per case and per mode;
//! 4. the BASELINE is pinned per mode, and the three ablation modes are
//!    different answers over the same corpus (the entire point of measuring
//!    `fts-only` / `graph-only` / `fused` separately).
//!
//! Scratch state lives in the system temp dir, never inside the worktree; the
//! fixture repository is read in place (nothing writes to it).

// The corpus and the runner live beside this target as plain modules: the
// `#[path]` form keeps a test-only directory layout without making either file
// a test target of its own (`tests/eval/corpus.rs` is not compiled alone).
#[path = "eval/corpus.rs"]
mod corpus;
#[path = "eval/runner.rs"]
mod runner;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runner::{Mode, ModeReport};
use engine::codegraph::{self, ChangedFile, Lang, parse_file, scan_changed_files};
use engine::scope::ScopeId;
use engine::scope::sha256;
use engine::store::Store;
use engine::store::scope_bindings::ensure_scope;
use tempfile::TempDir;

/// The fixture repository, read in place from the test tree.
fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(corpus::FIXTURE_DIR)
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

/// One store holding the whole frozen fixture: the three source files (through
/// the code graph's own parse/persist path, so the symbol ids are the real ones
/// the engine assigns), then the curated nodes, facts and edges in corpus order.
fn fixture_store() -> (TempDir, Store, i64) {
    let dir = tempfile::tempdir().expect("system temp dir");
    let store = Store::open(&dir.path().join("mnemora.db")).expect("open");
    let scope = acme();
    let root = fixture_root();
    let scan = scan_changed_files(&root, &[]).expect("scan the fixture repository");
    let scope_row = store
        .write(|tx| ensure_scope(tx, &scope))
        .expect("scope row");

    for rel in corpus::FIXTURE_FILES {
        let file: ChangedFile = scan
            .files
            .iter()
            .find(|file| file.path == *rel)
            .unwrap_or_else(|| panic!("{rel} is missing from the fixture scan"))
            .clone();
        let lang = Lang::from_path(Path::new(rel))
            .unwrap_or_else(|| panic!("{rel} is not claimed by a language pack"));
        let parsed = parse_file(&root.join(rel), rel, lang).expect("parse the fixture file");
        store
            .write_codegraph(|tx| codegraph::persist(tx, &scope, &file, &parsed))
            .expect("persist the fixture file");
    }

    let mut node_ids: BTreeMap<&str, i64> = BTreeMap::new();
    for name in corpus::NODES {
        let id = store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_nodes (scope_id, node_type, canonical_name, normalized_name)
                     VALUES (?1, 'technology', ?2, ?3)",
                    rusqlite::params![scope_row, name, name.to_lowercase()],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .expect("insert a fixture node");
        node_ids.insert(name, id);
    }
    for fact in corpus::FACTS {
        let subject = node_ids[fact.subject];
        let object = node_ids[fact.object];
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_facts
                         (scope_id, subject_node_id, predicate, object_node_id, fact_text,
                          confidence, derived_freshness)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0.9, 'active')",
                    rusqlite::params![scope_row, subject, fact.predicate, object, fact.text],
                )?;
                Ok(())
            })
            .expect("insert a fixture fact");
    }
    for edge in corpus::EDGES {
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO mq_edges
                         (scope_id, source_node_id, target_node_id, relation_type, provenance,
                          confidence, status)
                     VALUES (?1, ?2, ?3, ?4, 'curated', 0.9, 'active')",
                    rusqlite::params![
                        scope_row,
                        node_ids[edge.source],
                        node_ids[edge.target],
                        edge.relation
                    ],
                )?;
                Ok(())
            })
            .expect("insert a fixture edge");
    }

    (dir, store, scope_row)
}

/// Run the corpus against a store.
fn reports(store: &Store, scope_row: i64) -> Vec<ModeReport> {
    store
        .read(|conn| runner::run(conn, scope_row))
        .expect("run the gold-set corpus")
}

/// Pinned baseline, one line per mode: `(mode, recall@K, mrr)`.
/// Regenerating these is a corpus VERSION bump (see `corpus::VERSION`).
/// The `recall@K` values are exact fractions of the gold ids, written as the
/// arithmetic that produces them (`23/24`: one of `business-billing`'s four gold
/// ids is a node the lexical arm cannot see — "Invoice ledger" holds no
/// "billing" trigram — and the graph arm reaches it through the curated edge).
const BASELINE: &[(Mode, f64, f64)] = &[
    // 23 of 24 gold ids are lexically reachable; the first gold id is rank 1 in
    // every case the arm answers.
    (Mode::FtsOnly, 23.0 / 24.0, 1.0),
    // The graph arm alone reaches exactly one gold id (the one the lexical arm
    // misses), from the `billing` seed.
    (Mode::GraphOnly, 1.0 / 24.0, 1.0 / 6.0),
    // The shipped fusion reaches every gold id, each at the top of its case.
    (Mode::Fused, 1.0, 1.0),
];

/// S3: the corpus is frozen by version — its canonical rendering hashes to the
/// pin, so editing a case, a fact, a query, an expected id or a fixture source
/// is a new baseline (version + hash + [`BASELINE`]) and never a silent edit.
#[test]
fn the_gold_corpus_is_frozen() {
    let canonical = corpus::canonical();
    assert_eq!(
        sha256::hex(canonical.as_bytes()),
        corpus::SHA256,
        "the corpus changed: bump corpus::VERSION and corpus::SHA256 together, re-measure, \
         and repin BASELINE (a corpus is frozen by version, not by hope)\n{canonical}"
    );
    assert!(!corpus::VERSION.is_empty(), "a corpus without a version is not frozen");
}

/// S3: every gold id still names what the corpus says it names. Ids are the
/// gold set's vocabulary, so a fixture edit that shifts one must fail here
/// instead of quietly re-pointing a curated label at another row.
#[test]
fn the_fixture_still_produces_the_ids_the_corpus_names() {
    let (_dir, store, _scope_row) = fixture_store();
    for (key, expected) in corpus::FIXTURE_IDS {
        let parsed = runner::parse_key(key);
        let actual: String = store
            .read(|conn| {
                Ok(match parsed.kind {
                    engine::query::HitKind::Node => conn.query_row(
                        "SELECT canonical_name FROM mq_nodes WHERE id = ?1",
                        rusqlite::params![parsed.id],
                        |row| row.get(0),
                    )?,
                    engine::query::HitKind::Fact => conn.query_row(
                        "SELECT COALESCE(fact_text, '') FROM mq_facts WHERE id = ?1",
                        rusqlite::params![parsed.id],
                        |row| row.get(0),
                    )?,
                    engine::query::HitKind::Symbol => conn.query_row(
                        "SELECT name FROM mq_code_symbols WHERE id = ?1",
                        rusqlite::params![parsed.id],
                        |row| row.get(0),
                    )?,
                })
            })
            .expect("read the fixture identity of a gold id");
        assert_eq!(&actual, expected, "gold id {key} changed identity");
    }
}

/// S3: the runner is deterministic — the same corpus over the same fixture is
/// byte-identical, twice in a row on one store, and identical again on a second
/// store built from scratch. No clock, no config, no ranking knob: the numbers
/// are a function of the corpus and the code.
#[test]
fn the_runner_is_deterministic() {
    let (_dir, store, scope_row) = fixture_store();
    let first = reports(&store, scope_row);
    let second = reports(&store, scope_row);
    assert_eq!(
        first,
        second,
        "a second run over the same store moved the numbers:\n{}",
        first.iter().map(ModeReport::render).collect::<Vec<_>>().join("\n")
    );

    let (_other_dir, other_store, other_scope_row) = fixture_store();
    let independent = reports(&other_store, other_scope_row);
    assert_eq!(
        first,
        independent,
        "an independent store over the same corpus moved the numbers:\n{}",
        first.iter().map(ModeReport::render).collect::<Vec<_>>().join("\n")
    );
}

/// S3: the pinned baseline per mode. A change here is a measured change of the
/// retrieval ranking (or of the corpus) — it is reported, never absorbed.
#[test]
fn the_frozen_baseline_holds_for_every_mode() {
    let (_dir, store, scope_row) = fixture_store();
    let observed = reports(&store, scope_row);
    let rendered: Vec<String> = observed.iter().map(ModeReport::render).collect();
    for (mode, recall_at_k, mrr) in BASELINE {
        let report = observed
            .iter()
            .find(|report| report.mode == *mode)
            .unwrap_or_else(|| panic!("the runner must report {}", mode.as_str()));
        assert_eq!(
            report.recall_at_k, *recall_at_k,
            "{} recall@{} moved:\n{}",
            mode.as_str(),
            runner::K,
            rendered.join("\n")
        );
        assert_eq!(
            report.mrr, *mrr,
            "{} MRR moved:\n{}",
            mode.as_str(),
            rendered.join("\n")
        );
        assert_eq!(report.cases.len(), corpus::QUERIES.len(), "one score per case");
    }
}

/// S3: the ablation modes are different answers over the same corpus — the
/// reason to measure them at all. `fts-only` and `graph-only` differ (they are
/// different arms), and the shipped fusion is at least as good as either single
/// arm on Recall@K while outranking the graph arm alone on MRR.
#[test]
fn the_ablation_modes_measure_different_answers() {
    let (_dir, store, scope_row) = fixture_store();
    let observed = reports(&store, scope_row);
    let by_mode = |mode: Mode| {
        observed
            .iter()
            .find(|report| report.mode == mode)
            .unwrap_or_else(|| panic!("the runner must report {}", mode.as_str()))
            .clone()
    };
    let fts = by_mode(Mode::FtsOnly);
    let graph = by_mode(Mode::GraphOnly);
    let fused = by_mode(Mode::Fused);

    assert_ne!(
        fts.recall_at_k, graph.recall_at_k,
        "the two arms are not the same retriever:\n{}\n{}",
        fts.render(),
        graph.render()
    );
    assert!(
        fused.recall_at_k >= fts.recall_at_k && fused.recall_at_k >= graph.recall_at_k,
        "fusion must not lose reach against either arm it fuses:\n{}\n{}\n{}",
        fts.render(),
        graph.render(),
        fused.render()
    );
    assert!(
        fused.mrr > graph.mrr,
        "the lexical arm participates in the fused ranking:\n{}\n{}",
        graph.render(),
        fused.render()
    );
}

/// Manual reading aid: `cargo test -p engine --test eval -- --nocapture` prints
/// the whole per-case report, so a person can see WHY a number moved.
#[test]
fn report_the_corpus_numbers() {
    let (_dir, store, scope_row) = fixture_store();
    // The id map, as the fixture produced it (the curated labels' ground truth).
    let ids: Vec<(String, String, String)> = store
        .read(|conn| {
            let mut rows: Vec<(String, String, String)> = Vec::new();
            let mut nodes = conn.prepare("SELECT id, canonical_name FROM mq_nodes ORDER BY id")?;
            for row in nodes.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })? {
                let (id, name) = row?;
                rows.push((format!("node:{id}"), name.clone(), name));
            }
            let mut facts =
                conn.prepare("SELECT id, COALESCE(fact_text, '') FROM mq_facts ORDER BY id")?;
            for row in facts.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })? {
                let (id, text) = row?;
                rows.push((format!("fact:{id}"), text.clone(), text));
            }
            let mut symbols =
                conn.prepare("SELECT id, name, qualified_name FROM mq_code_symbols ORDER BY id")?;
            for row in symbols.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })? {
                let (id, name, qualified) = row?;
                rows.push((format!("symbol:{id}"), name, qualified));
            }
            Ok(rows)
        })
        .expect("read the fixture id map");
    for (key, name, qualified) in ids {
        println!("id {key} -> name={name:?} qualified={qualified:?}");
    }
    for report in reports(&store, scope_row) {
        println!("{}", report.render());
    }
}
