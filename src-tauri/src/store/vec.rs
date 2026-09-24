//! sqlite-vec vec0 support for `message_vectors`: process-global
//! module registration plus the thin write/search seam — the embed
//! sweep writes through it, and the ask stage's hybrid search reads
//! KNN through it. Registration is an SQLite auto-extension — it
//! applies to connections opened AFTER it runs, so every entry point
//! that constructs a store connection (schema::open, the raw read-only
//! openers) registers first, and pre-existing connections never gain
//! the module.

use std::ffi::{c_char, c_int};
use std::sync::Once;

use rusqlite::ffi;
use rusqlite::{params, Connection, OptionalExtension};

use crate::store::schema::{EMBEDDING_DIMS, EMBEDDING_VERSION};

// The link name repeats the sqlite-vec crate's directive on purpose:
// its own declaration is never referenced, so rustc drops the native
// library unless a referencing crate re-declares it.
#[link(name = "sqlite_vec0")]
extern "C" {
    // The crate declares this entry point with no arguments, which
    // cannot be called; redeclared with the signature SQLite invokes
    // so it passes to register_auto_extension untouched.
    fn sqlite3_vec_init(
        db: *mut ffi::sqlite3,
        pz_err_msg: *mut *mut c_char,
        p_api: *const ffi::sqlite3_api_routines,
    ) -> c_int;
}

/// Make every connection this process opens from now on resolve the
/// vec0 module. Idempotent.
pub(crate) fn ensure_vec0_registered() {
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| {
        // SAFETY: sqlite3_vec_init only registers SQL functions and the
        // vec0 module on each new connection handle; it opens no
        // databases and never touches the auto-extension list itself.
        unsafe {
            rusqlite::auto_extension::register_auto_extension(sqlite3_vec_init)
                .expect("sqlite-vec auto extension registration");
        }
    });
}

pub(crate) const META_EMBEDDINGS_STAMP: &str = "derivation.embeddings";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EmbeddingsStamp {
    pub(crate) model_hash: String,
    pub(crate) dims: usize,
}

/// Read the embeddings layer stamp. Stored stamps are hand-editable
/// text: a missing or unparseable row reads as None so the sweep
/// re-stamps it.
pub(crate) fn embeddings_meta_get(conn: &Connection) -> rusqlite::Result<Option<EmbeddingsStamp>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT v FROM meta WHERE k = ?1",
            [META_EMBEDDINGS_STAMP],
            |r| r.get(0),
        )
        .optional()?;
    Ok(parse_stamp(stored.as_deref()))
}

fn parse_stamp(stored: Option<&str>) -> Option<EmbeddingsStamp> {
    let parsed: serde_json::Value = serde_json::from_str(stored?).ok()?;
    Some(EmbeddingsStamp {
        model_hash: parsed.get("model_hash")?.as_str()?.to_string(),
        dims: parsed.get("dims")?.as_u64()? as usize,
    })
}

pub(crate) fn embeddings_meta_set(conn: &Connection, model_hash: &str) -> rusqlite::Result<()> {
    let value = serde_json::json!({
        "model_hash": model_hash,
        "dims": EMBEDDING_DIMS,
    })
    .to_string();
    conn.execute(
        "INSERT INTO meta (k, v) VALUES (?1, ?2)
          ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![META_EMBEDDINGS_STAMP, value],
    )?;
    Ok(())
}

/// Replace every embedding row for one message in a single
/// transaction: stale chunk vectors delete first, then bookkeeping and
/// vec0 rows land together — a crash leaves the old or the new set,
/// never a mix. Sweeps batch through the caller-owned-transaction
/// form below; this standalone wrapper serves one-off writes.
#[allow(dead_code)]
pub(crate) fn upsert_embeddings_for_message(
    conn: &Connection,
    message_id: i64,
    conversation_id: i64,
    model_hash: &str,
    source_body_version: i64,
    now_unix: i64,
    vectors: &[Vec<f32>],
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    upsert_embeddings_for_message_tx(
        &tx,
        message_id,
        conversation_id,
        model_hash,
        source_body_version,
        now_unix,
        vectors,
    )?;
    tx.commit()
}

/// The caller-owned-transaction form for sweeps that land many
/// messages plus their cursor and layer stamp in ONE transaction.
pub(crate) fn upsert_embeddings_for_message_tx(
    tx: &rusqlite::Transaction<'_>,
    message_id: i64,
    conversation_id: i64,
    model_hash: &str,
    source_body_version: i64,
    now_unix: i64,
    vectors: &[Vec<f32>],
) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM message_vectors WHERE message_id = ?1",
        params![message_id],
    )?;
    tx.execute(
        "INSERT INTO message_embeddings
            (message_id, embedding_version, source_body_version, model_hash,
             chunk_count, updated_unix)
          VALUES (?1, ?2, ?3, ?4, ?5, ?6)
          ON CONFLICT(message_id) DO UPDATE SET
            embedding_version = excluded.embedding_version,
            source_body_version = excluded.source_body_version,
            model_hash = excluded.model_hash,
            chunk_count = excluded.chunk_count,
            updated_unix = excluded.updated_unix",
        params![
            message_id,
            EMBEDDING_VERSION,
            source_body_version,
            model_hash,
            vectors.len() as i64,
            now_unix
        ],
    )?;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO message_vectors
                (embedding, message_id, conversation_id, chunk_index)
              VALUES (?1, ?2, ?3, ?4)",
        )?;
        for (chunk_index, vector) in vectors.iter().enumerate() {
            stmt.execute(params![
                vector_blob(vector),
                message_id,
                conversation_id,
                chunk_index as i64
            ])?;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct KnnHit {
    pub(crate) message_id: i64,
    /// Tests pin chunk-level ordering; ask-stage fusion collapses
    /// chunks and reads only the distance.
    #[allow(dead_code)]
    pub(crate) chunk_index: i64,
    pub(crate) distance: f32,
}

/// Brute-force KNN over every chunk vector, nearest first. The
/// optional conversation filter rides vec0 metadata columns, applied
/// inside the scan, so k counts only matching rows.
pub(crate) fn knn_search(
    conn: &Connection,
    query: &[f32],
    k: i64,
    conversation_id: Option<i64>,
) -> rusqlite::Result<Vec<KnnHit>> {
    let sql = if conversation_id.is_some() {
        "SELECT message_id, chunk_index, distance FROM message_vectors
           WHERE embedding MATCH ?1 AND k = ?2 AND conversation_id = ?3"
    } else {
        "SELECT message_id, chunk_index, distance FROM message_vectors
           WHERE embedding MATCH ?1 AND k = ?2"
    };
    let mut stmt = conn.prepare(sql)?;
    let map_hit = |row: &rusqlite::Row<'_>| {
        Ok(KnnHit {
            message_id: row.get(0)?,
            chunk_index: row.get(1)?,
            distance: row.get(2)?,
        })
    };
    let rows = match conversation_id {
        Some(cid) => stmt
            .query_map(params![vector_blob(query), k, cid], map_hit)?
            .collect::<Result<Vec<_>, _>>()?,
        None => stmt
            .query_map(params![vector_blob(query), k], map_hit)?
            .collect::<Result<Vec<_>, _>>()?,
    };
    Ok(rows)
}

/// One message's stored chunk vectors in chunk order. A message with
/// no stored rows (not yet backfilled, or wiped) reads as an empty
/// list — callers degrade, never fail.
pub(crate) fn message_chunk_vectors(
    conn: &Connection,
    message_id: i64,
) -> rusqlite::Result<Vec<Vec<f32>>> {
    let mut stmt = conn.prepare(
        "SELECT embedding FROM message_vectors
           WHERE message_id = ?1 ORDER BY chunk_index",
    )?;
    let rows = stmt.query_map(params![message_id], |row| {
        let blob: Vec<u8> = row.get(0)?;
        Ok(blob_to_vector(&blob))
    })?;
    rows.collect()
}

/// vec0 takes float vectors as little-endian f32 bytes; a wrong-length
/// blob (dims mismatch) rejects at insert.
fn vector_blob(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vector.len() * 4);
    for f in vector {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

/// The inverse of [`vector_blob`]: the blob vec0 hands back for a
/// float column is the same little-endian f32 byte stream.
fn blob_to_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|word| f32::from_le_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

#[cfg(test)]
mod tests {
    use rusqlite::OpenFlags;

    use super::*;
    use crate::store::schema;
    use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
    use crate::store::testutil::scratch;

    /// One-hot unit vectors: cosine distances between them are exact
    /// (0, 1 - 1/sqrt(2), 1) — no float tolerance guessing.
    fn one_hot(axis: usize) -> Vec<f32> {
        let mut v = vec![0.0; EMBEDDING_DIMS];
        v[axis] = 1.0;
        v
    }

    fn diagonal() -> Vec<f32> {
        let mut v = vec![0.0; EMBEDDING_DIMS];
        v[0] = 1.0;
        v[1] = 1.0;
        v
    }

    fn seeded(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        (conn, dir)
    }

    fn assert_close(actual: f32, expected: f64, what: &str) {
        assert!(
            (actual as f64 - expected).abs() < 1e-5,
            "{what}: got {actual}, want {expected}"
        );
    }

    /// Roundtrip the write/search seam: two chunks for one message,
    /// one chunk for an imported (negative-id) message, nearest-first
    /// cosine ordering, and the conversation metadata filter scoping
    /// KNN without starving k.
    #[test]
    fn upsert_then_knn_orders_by_cosine_and_filters_by_conversation() {
        let (conn, dir) = seeded("vec-knn");
        upsert_embeddings_for_message(
            &conn,
            1001,
            10,
            "model-hash-a",
            1,
            5_000,
            &[one_hot(0), one_hot(1)],
        )
        .unwrap();
        upsert_embeddings_for_message(
            &conn,
            -5,
            IMPORT_CONVERSATION_BAND_BASE,
            "model-hash-a",
            1,
            5_001,
            &[diagonal()],
        )
        .unwrap();

        let hits = knn_search(&conn, &one_hot(0), 3, None).unwrap();
        assert_eq!(hits.len(), 3);
        assert_eq!((hits[0].message_id, hits[0].chunk_index), (1001, 0));
        assert_close(hits[0].distance, 0.0, "identical vector");
        assert_eq!((hits[1].message_id, hits[1].chunk_index), (-5, 0));
        assert_close(hits[1].distance, 1.0 - 1.0 / 2.0_f64.sqrt(), "diagonal");
        assert_eq!((hits[2].message_id, hits[2].chunk_index), (1001, 1));
        assert_close(hits[2].distance, 1.0, "orthogonal vector");

        let scoped = knn_search(&conn, &one_hot(0), 3, Some(10)).unwrap();
        assert_eq!(scoped.len(), 2);
        assert!(scoped.iter().all(|h| h.message_id == 1001));

        let imported =
            knn_search(&conn, &one_hot(0), 3, Some(IMPORT_CONVERSATION_BAND_BASE)).unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].message_id, -5);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A message's own chunks read back in chunk order, byte-exact
    /// with what the writer landed; an unbackfilled message reads as
    /// an empty list, not an error.
    #[test]
    fn message_chunk_vectors_roundtrip_chunk_order() {
        let (conn, dir) = seeded("vec-readback");
        upsert_embeddings_for_message(
            &conn,
            1001,
            10,
            "model-hash-a",
            1,
            5_000,
            &[one_hot(2), one_hot(0), one_hot(1)],
        )
        .unwrap();

        let chunks = message_chunk_vectors(&conn, 1001).unwrap();
        assert_eq!(chunks, vec![one_hot(2), one_hot(0), one_hot(1)]);

        assert!(message_chunk_vectors(&conn, 4242).unwrap().is_empty());

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Re-embedding a message replaces its chunks wholesale: old chunk
    /// rows are gone, the new set lands, and bookkeeping tracks the
    /// new count and model.
    #[test]
    fn re_upsert_replaces_chunks_and_updates_bookkeeping() {
        let (conn, dir) = seeded("vec-reupsert");
        upsert_embeddings_for_message(
            &conn,
            1001,
            10,
            "model-hash-a",
            1,
            5_000,
            &[one_hot(0), one_hot(1), one_hot(2)],
        )
        .unwrap();

        upsert_embeddings_for_message(&conn, 1001, 10, "model-hash-b", 2, 6_000, &[one_hot(3)])
            .unwrap();

        let (chunk_rows, distinct_messages): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), COUNT(DISTINCT message_id) FROM message_vectors",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((chunk_rows, distinct_messages), (1, 1));
        let (version, body_version, model, chunks, updated): (i64, i64, String, i64, i64) = conn
            .query_row(
                "SELECT embedding_version, source_body_version, model_hash,
                        chunk_count, updated_unix
                   FROM message_embeddings WHERE message_id = 1001",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            (version, body_version, model.as_str(), chunks, updated),
            (EMBEDDING_VERSION, 2, "model-hash-b", 1, 6_000)
        );

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The livecheck shape: a plain read-only rusqlite Connection, not
    /// schema::open, resolves vec0 and answers KNN — registration is
    /// process-global, so any connection opened after it works.
    #[test]
    fn raw_read_only_connection_runs_knn() {
        let (conn, dir) = seeded("vec-raw-ro");
        upsert_embeddings_for_message(&conn, 1001, 10, "model-hash-a", 1, 5_000, &[one_hot(0)])
            .unwrap();
        let db = dir.join("anymatter.db");
        drop(conn);

        ensure_vec0_registered();
        let uri = format!("file:{}?mode=ro", db.to_string_lossy());
        let raw = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap();
        let hits = knn_search(&raw, &one_hot(0), 1, Some(10)).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, 1001);
        drop(raw);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The dims pin is self-enforcing: a vector of any other width
    /// rejects at insert, so the migration's float[384] and
    /// EMBEDDING_DIMS can never drift apart silently.
    #[test]
    fn wrong_width_vector_rejects_at_insert() {
        let (conn, dir) = seeded("vec-wrong-dims");
        let short = vec![1.0; EMBEDDING_DIMS - 1];
        assert!(
            upsert_embeddings_for_message(&conn, 1001, 10, "model-hash-a", 1, 5_000, &[short],)
                .is_err()
        );
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM message_embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0, "the failed upsert rolled back wholesale");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn embeddings_meta_roundtrip_and_garbage_reads_none() {
        let (conn, dir) = seeded("vec-meta");
        assert_eq!(embeddings_meta_get(&conn).unwrap(), None);

        embeddings_meta_set(&conn, "model-hash-a").unwrap();
        assert_eq!(
            embeddings_meta_get(&conn).unwrap(),
            Some(EmbeddingsStamp {
                model_hash: "model-hash-a".to_string(),
                dims: EMBEDDING_DIMS,
            })
        );

        conn.execute(
            "UPDATE meta SET v = 'not json' WHERE k = ?1",
            [META_EMBEDDINGS_STAMP],
        )
        .unwrap();
        assert_eq!(embeddings_meta_get(&conn).unwrap(), None);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
