//! Materialized entity co-occurrence — migration 014 (round `cooccurrence-seq4`,
//! T1/T2 [S1,S2,S3,S5]; RE doc §3.4 and §9.2-9, `odd/tasks/cooccurrence-seq4.md`).
//!
//! An **exploration structure**: two entity nodes named by one fact become a
//! pair with a count, so `GET /entity/<id>/partners` is one indexed lookup
//! instead of a `GROUP BY` over `mq_facts`. It is deliberately NOT a ranking
//! input — nothing in [`crate::query`] reads this table, and the HSI-022-shape
//! test pins that a populated table leaves the retrieval page byte-identical
//! (S5).
//!
//! ## The ONE writer ([`record_fact_pair`])
//!
//! Derivation is 100% deterministic (S2, D8): entity resolution already happened
//! at the knowledge write boundary (the alias cascade of [`crate::knowledge`]),
//! so the only input is the two resolved node ids a fact row already carries.
//! There is no model, no threshold and no similarity score anywhere in this
//! file: a pair either is or is not written, and the count is a count.
//!
//! Rules the writer owns, each pinned by a test in `tests/cooccurrence.rs`:
//!
//! - **unordered pair, canonicalized at insert** — `(a, b)` and `(b, a)` are one
//!   row with `node_a < node_b` (also enforced by the migration's CHECK, so no
//!   writer can store the other direction);
//! - **one increment per fact** — a fact that names two entities increments its
//!   pair exactly once, no matter how often the fact mentions them;
//! - **replay is a no-op** — the call is tied to the *fact insert*, not to the
//!   capture call, so a deduped replay (operation-id or content-fingerprint
//!   hit) never reaches it and never double-counts;
//! - **a singleton writes nothing** — a fact whose object is a scalar value, or
//!   whose subject and object are the same node, names fewer than two distinct
//!   entities and therefore has no pair.
//!
//! ## Why the pair survives an archive (no FK on `last_seen_fact_id`)
//!
//! A pair is an aggregate over two facts' worth of history, so it cannot travel
//! with one row. The cold archive ([`crate::store::archive`], migration 013)
//! moves an invalidated fact out of `mq_facts` while preserving its id in
//! `mq_facts_archive`; a foreign key from `last_seen_fact_id` would therefore
//! either refuse that lossless move or cascade a count nobody recomputed into
//! nothing. The column names a fact id that lives in one of the two tables, and
//! the count stays hot — which is what materializing it is for.
//!
//! ## The reader ([`entity_partners`])
//!
//! Ordered by `cooccurrence_count DESC` then the partner id (deterministic ties,
//! no rowid luck, D28), capped at the caller's row budget, and `None` for an
//! entity that is not in the scope — the daemon turns that into a legible 404
//! instead of an empty partnership list that would read as "this entity has no
//! partners".

use rusqlite::{Connection, OptionalExtension, params};

/// One partner of an entity: the other side of the pair plus its count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partner {
    /// `mq_nodes.id` of the other entity.
    pub node_id: i64,
    /// Canonical name of that node (never a copy of its attributes).
    pub canonical_name: String,
    /// How many facts named both entities.
    pub cooccurrence_count: i64,
}

/// One entity's partnership page: the pairs it participates in, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityPartners {
    pub node_id: i64,
    pub canonical_name: String,
    /// At most the caller's cap, ordered by count desc then partner id.
    pub partners: Vec<Partner>,
    /// `true` when more partners existed than the cap carried, so the caller can
    /// tell "that is all of them" from "the cap cut the list".
    pub truncated: bool,
}

/// Derive and record the co-occurrence pair of one freshly inserted fact
/// (S1/S2). Called by the knowledge write boundary exactly once per new fact
/// row, so a deduped capture never reaches it.
///
/// `object_node_id` is `None` for a scalar fact object; a subject and object
/// that are the same node count once, so both cases write nothing.
pub fn record_fact_pair(
    conn: &Connection,
    scope_row: i64,
    subject_node_id: i64,
    object_node_id: Option<i64>,
    fact_id: i64,
) -> rusqlite::Result<()> {
    // Fewer than two distinct entities: a scalar object names one node, and a
    // self-referential fact names the same node twice. No pair exists.
    let Some(object_node_id) = object_node_id else {
        return Ok(());
    };
    if subject_node_id == object_node_id {
        return Ok(());
    }
    // Canonical order, so the identity index sees one row per pair.
    let (node_a, node_b) = if subject_node_id < object_node_id {
        (subject_node_id, object_node_id)
    } else {
        (object_node_id, subject_node_id)
    };
    conn.execute(
        "INSERT INTO mq_entity_cooccurrence
             (scope_id, node_a, node_b, cooccurrence_count, last_seen_fact_id)
         VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT(scope_id, node_a, node_b) DO UPDATE SET
             cooccurrence_count = cooccurrence_count + 1,
             last_seen_fact_id = excluded.last_seen_fact_id,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        params![scope_row, node_a, node_b, fact_id],
    )?;
    Ok(())
}

/// Read one entity's partners (S1/S3), or `None` when the entity is not in the
/// scope (the daemon's legible 404).
pub fn entity_partners(
    conn: &Connection,
    scope_row: i64,
    node_id: i64,
    cap: usize,
) -> rusqlite::Result<Option<EntityPartners>> {
    let Some(canonical_name) = node_in_scope(conn, scope_row, node_id)? else {
        return Ok(None);
    };
    // One row more than the page: the extra row is what makes `truncated`
    // honest ("the cap cut the list") instead of a full page that merely
    // happens to be exactly the cap.
    let fetch = cap.saturating_add(1) as i64;
    let mut statement = conn.prepare(
        "SELECT p.node_id, n.canonical_name, p.cooccurrence_count
           FROM (SELECT node_b AS node_id, cooccurrence_count
                   FROM mq_entity_cooccurrence
                  WHERE scope_id = ?1 AND node_a = ?2
                 UNION ALL
                 SELECT node_a AS node_id, cooccurrence_count
                   FROM mq_entity_cooccurrence
                  WHERE scope_id = ?1 AND node_b = ?2) AS p
           JOIN mq_nodes n ON n.id = p.node_id
          ORDER BY p.cooccurrence_count DESC, p.node_id ASC
          LIMIT ?3",
    )?;
    let mut partners = statement
        .query_map(params![scope_row, node_id, fetch], |row| {
            Ok(Partner {
                node_id: row.get(0)?,
                canonical_name: row.get(1)?,
                cooccurrence_count: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = partners.len() > cap;
    partners.truncate(cap);
    Ok(Some(EntityPartners {
        node_id,
        canonical_name,
        partners,
        truncated,
    }))
}

/// The node's canonical name when it exists in the scope row (internal guard of
/// the reader: an id from another scope is not an entity of this one).
fn node_in_scope(
    conn: &Connection,
    scope_row: i64,
    node_id: i64,
) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT canonical_name FROM mq_nodes WHERE id = ?1 AND scope_id = ?2",
        params![node_id, scope_row],
        |row| row.get(0),
    )
    .optional()
}
