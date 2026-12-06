//! The deterministic multi-index registry — round v1.6.0, T1 [S2,S5]
//! (`odd/tasks/kag-lite-v16.md`).
//!
//! Contracts pinned here, each by the test named after it:
//! - migration 017 creates `mq_indexes` and SEEDS the five indexes the graph
//!   already has (the three by accident of design plus the two B-tree columns
//!   `mq_facts` already carries), so the registry is data a migration owns;
//! - `ranking_never` is a PHYSICAL constraint, not a convention: the CHECK is
//!   what makes "no index may ever declare itself a ranking input" (S5) a rule
//!   the store enforces, so a hand-written INSERT or UPDATE with `0` is refused;
//! - `name` is the registry's identity (UNIQUE), so one index cannot be
//!   declared twice with two different contracts;
//! - the reader ([`index_registry`]) round-trips exactly what the schema holds,
//!   ordered by name, with no row whose `ranking_never` is false.
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use rusqlite::params;
use tempfile::{TempDir, tempdir};

use engine::Store;
use engine::store::indexes::{DeclaredIndex, index_registry};

/// The six declared indexes of the shipped registry, in reader order.
const SEEDED: [&str; 6] = [
    "bridge",
    "entity_cooccurrence",
    "evidence_inverse",
    "object",
    "source_versions",
    "subject",
];

fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

/// A schema constraint rejection (the store reports it as a SQLite failure).
fn constraint_error(result: rusqlite::Result<usize>) -> rusqlite::Error {
    match result {
        Ok(changed) => panic!("the store accepted what the schema forbids ({changed} row(s) written)"),
        Err(error) => error,
    }
}

fn registry(store: &Store) -> Vec<DeclaredIndex> {
    store
        .read(index_registry)
        .expect("read the index registry")
}

/// S2: migration 017 declares the indexes the graph already held and migration
/// 021 adds the reverse one — one row per index, each naming its key shape, the
/// query it serves and its freshness contract — and the reader hands them back
/// in name order.
#[test]
fn migration_017_seeds_the_declared_indexes_and_021_adds_the_reverse_one() {
    let (_dir, store) = open_store();
    assert_eq!(
        store.schema_version().expect("schema version"),
        21,
        "migration 017 (the registry) is applied and 019 is the latest"
    );

    let declared = registry(&store);
    let names: Vec<&str> = declared.iter().map(|index| index.name.as_str()).collect();
    assert_eq!(names, SEEDED.to_vec(), "one row per declared index: {declared:?}");

    for index in &declared {
        // Every declaration answers the four S2 questions. A blank contract is
        // a declaration that says nothing, so the schema keeps them NOT NULL
        // and the seed rows carry real text.
        for (field, value) in [
            ("key_shape", &index.key_shape),
            ("serves_query", &index.serves_query),
            ("freshness_contract", &index.freshness_contract),
        ] {
            assert!(
                !value.trim().is_empty(),
                "{} declares no {field}",
                index.name
            );
        }
        assert!(
            index.ranking_never,
            "{} must never feed ranking (S5)",
            index.name
        );
    }

    // The three indexes the graph has by accident of design are the seeds the
    // round formalizes; the two B-tree columns are the trivially derivable pair.
    let cooccurrence = declared
        .iter()
        .find(|index| index.name == "entity_cooccurrence")
        .expect("the co-occurrence index is declared");
    assert!(
        cooccurrence.key_shape.contains('<'),
        "the canonical unordered pair: {}",
        cooccurrence.key_shape
    );
    assert!(
        cooccurrence.serves_query.contains("/entity"),
        "the partnership read: {}",
        cooccurrence.serves_query
    );
    assert!(
        cooccurrence.freshness_contract.contains("fact-write"),
        "{}",
        cooccurrence.freshness_contract
    );
}

/// S5 (anti-pattern rule §9.3): `ranking_never` is enforced by the schema, so no
/// writer — not even a hand-written statement — can declare an index a ranking
/// input. `UPDATE` is refused on the same CHECK, and the default is the rule.
#[test]
fn ranking_never_is_a_physical_constraint() {
    let (_dir, store) = open_store();
    store
        .write(|tx| {
            // An INSERT that declares itself a ranking input: refused.
            let insert = tx.execute(
                "INSERT INTO mq_indexes
                     (name, key_shape, serves_query, freshness_contract, ranking_never)
                 VALUES ('rogue_rank', 'score DESC', '/search', 'never', 0)",
                [],
            );
            let error = constraint_error(insert);
            assert!(
                error.to_string().to_lowercase().contains("check"),
                "the refusal is the CHECK constraint: {error}"
            );

            // The same statement without the column takes the default (the
            // rule), so the omission is never a way to opt out.
            tx.execute(
                "INSERT INTO mq_indexes (name, key_shape, serves_query, freshness_contract)
                 VALUES ('declared_default', 'row id', '/health', 'static')",
                [],
            )?;
            let defaulted: i64 = tx.query_row(
                "SELECT ranking_never FROM mq_indexes WHERE name = 'declared_default'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(defaulted, 1, "the default IS the rule");

            // And the rule cannot be lifted afterwards: the row it protects is
            // a seed row of the shipped registry.
            let update = tx.execute(
                "UPDATE mq_indexes SET ranking_never = 0 WHERE name = 'bridge'",
                [],
            );
            let error = constraint_error(update);
            assert!(
                error.to_string().to_lowercase().contains("check"),
                "the refusal is the CHECK constraint: {error}"
            );

            // `name` is the registry identity: the same index cannot be
            // declared twice with two different contracts.
            let duplicate = tx.execute(
                "INSERT INTO mq_indexes (name, key_shape, serves_query, freshness_contract)
                 VALUES ('bridge', 'a different shape', '/search', 'never')",
                [],
            );
            let error = constraint_error(duplicate);
            assert!(
                error.to_string().to_lowercase().contains("unique"),
                "the refusal is the UNIQUE identity: {error}"
            );
            Ok(())
        })
        .expect("the fixture writes commit");
}

/// S2: the reader is a plain read of the stored rows — a row a later migration
/// (or an operator) adds is served by the same reader, and the ordering is the
/// name, so two calls answer the same list.
#[test]
fn the_reader_serves_whatever_the_registry_holds_in_name_order() {
    let (_dir, store) = open_store();
    store
        .write(|tx| {
            tx.execute(
                "INSERT INTO mq_indexes (name, key_shape, serves_query, freshness_contract)
                 VALUES ('alias_lookup', 'mq_aliases normalized_alias', '/graph/query', 'fresh on node write')",
                [],
            )
        })
        .expect("declare one more index");

    let declared = registry(&store);
    assert_eq!(declared.len(), 7, "the registry is data: {declared:?}");
    let names: Vec<&str> = declared.iter().map(|index| index.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "alias_lookup",
            "bridge",
            "entity_cooccurrence",
            "evidence_inverse",
            "object",
            "source_versions",
            "subject"
        ],
        "name order, no rowid luck (D28)"
    );
    assert_eq!(registry(&store), declared, "two reads, one answer");

    // Nothing the reader hands back can claim a ranking role (S5).
    let ranking_rows: i64 = store
        .read(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM mq_indexes WHERE ranking_never <> 1",
                [],
                |row| row.get(0),
            )
        })
        .expect("count the ranking rows");
    assert_eq!(ranking_rows, 0, "the schema forbids a ranking index");

    // The stored columns are exactly the ones the declaration names.
    let columns: Vec<String> = store
        .read(|conn| {
            let mut statement = conn.prepare("PRAGMA table_info(mq_indexes)")?;
            let rows = statement.query_map(params![], |row| row.get::<_, String>(1))?;
            rows.collect()
        })
        .expect("table info");
    assert_eq!(
        columns,
        vec![
            "id",
            "name",
            "key_shape",
            "serves_query",
            "freshness_contract",
            "ranking_never",
            "declared_at",
        ],
        "the registry table shape"
    );
}
