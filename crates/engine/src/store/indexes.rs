//! The declared index registry — migration 017 (round v1.6.0, T1 [S2,S5];
//! `odd/tasks/kag-lite-v16.md`).
//!
//! The graph already held five indexes; this module is the reader of the table
//! that DECLARES them. A declaration answers four questions per index — what key
//! it orders by, what query it serves, when it is fresh, and that it never feeds
//! ranking — and it is data a migration owns, so `GET /indexes` serves the
//! stored rows instead of a hand-maintained list in code.
//!
//! ## The rule the schema enforces
//!
//! `ranking_never` is `NOT NULL DEFAULT 1 CHECK (ranking_never = 1)`, so no
//! writer — this module has none — can store an index that declares itself a
//! ranking input (§9.3/S5, the co-occurrence precedent of migration 014). This
//! reader therefore reports [`DeclaredIndex::ranking_never`] as a fact of the
//! data, and its only job is to hand back exactly what the schema allowed.
//!
//! ## Budgets belong to the caller
//!
//! The reader is unbounded-by-design (the registry is schema-sized: five rows
//! today), and the D28-P5 byte budget of a payload is the daemon's to spend:
//! `GET /indexes` trims whole declarations, never slices one. Keeping the read
//! whole here is what makes "one registry row per declared index" auditable.

use rusqlite::Connection;

/// One declared index, exactly as `mq_indexes` stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredIndex {
    /// The canonical name (the reader orders by it).
    pub name: String,
    /// What the index orders/looks up by, named as the schema names it.
    pub key_shape: String,
    /// The query the index exists for.
    pub serves_query: String,
    /// The write that keeps it honest.
    pub freshness_contract: String,
    /// Always `true`: the schema's CHECK is what makes the anti-pattern rule a
    /// physical constraint, so this field can never be `false` for a stored row.
    pub ranking_never: bool,
}

/// Every declared index, ordered by name (deterministic: two reads of the same
/// registry answer the same list, D28).
///
/// A registry with no rows — a database whose migration 017 has not run, which
/// [`crate::store::Store::open`] rules out — answers an empty list rather than an
/// error: the caller reads "nothing is declared", never a failure it cannot act
/// on.
pub fn index_registry(conn: &Connection) -> rusqlite::Result<Vec<DeclaredIndex>> {
    let mut statement = conn.prepare(
        "SELECT name, key_shape, serves_query, freshness_contract, ranking_never
           FROM mq_indexes
          ORDER BY name ASC",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(DeclaredIndex {
            name: row.get(0)?,
            key_shape: row.get(1)?,
            serves_query: row.get(2)?,
            freshness_contract: row.get(3)?,
            ranking_never: row.get::<_, i64>(4)? == 1,
        })
    })?;
    rows.collect()
}
