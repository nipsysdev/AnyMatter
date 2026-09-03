//! The read-only Envelope Index layer: URI open (WAL-concurrent),
//! schema feature-detection, stat()-only change fingerprints, and the
//! single DEFERRED-transaction count snapshot.
//!
//! SAFETY: on the live database, never write, checkpoint, or use
//! `immutable=1`; never open()/read() the main/-wal/-shm files while a
//! connection is open — `close()` cancels the process's POSIX advisory
//! locks on them. Fingerprinting is stat()-only for exactly that reason.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};

use super::IngestStats;

/// (dev, ino, mtime_ns, size) — detects a rebuilt/replaced file
/// (dev/ino change), a move, or an in-place rewrite such as a
/// checkpoint (mtime/size change) without opening the file.
pub(crate) type Fingerprint = (u64, u64, u64, u64);

/// Percent-encode a filesystem path for a SQLite URI: keep unreserved
/// characters (and `/`), encode everything else as `%XX` UTF-8 bytes —
/// e.g. the space in `Envelope Index`.
pub(crate) fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(*byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Open the live database read-only alongside the maild writer
/// (WAL concurrent readers). busy_timeout absorbs residual lock
/// contention; NO_MUTEX is safe because each connection is owned by
/// one thread.
pub(crate) fn open_read_only(path: &Path) -> Result<Connection, rusqlite::Error> {
    let encoded = percent_encode_path(&path.to_string_lossy());
    let conn = Connection::open_with_flags(
        format!("file:{encoded}?mode=ro"),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(1500))?;
    Ok(conn)
}

/// Feature-detect the macOS 26+ schema: refuse anything without the
/// conversation tables rather than guessing at older layouts.
pub(crate) fn schema_check(conn: &Connection) -> Result<(), String> {
    for table in ["conversations", "conversation_id_message_id"] {
        let present: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .map_err(|e| format!("schema check failed: {e}"))?;
        if present == 0 {
            return Err(format!("unsupported mail database schema: missing {table}"));
        }
    }
    Ok(())
}

/// All counts from one BEGIN DEFERRED transaction — the WAL end-mark
/// gives a consistent snapshot and the ms-scale read never blocks the
/// writer.
pub(crate) fn read_snapshot(conn: &Connection) -> Result<IngestStats, rusqlite::Error> {
    let tx = conn.unchecked_transaction()?;
    let count =
        |sql: &str| -> Result<i64, rusqlite::Error> { tx.query_row(sql, [], |row| row.get(0)) };
    let stats = IngestStats {
        message_count: count("SELECT COUNT(*) FROM messages WHERE deleted = 0")? as u64,
        mailbox_count: count("SELECT COUNT(*) FROM mailboxes")? as u64,
        conversation_count: count("SELECT COUNT(*) FROM conversations")? as u64,
        address_count: count("SELECT COUNT(*) FROM addresses")? as u64,
        last_sync_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    };
    tx.commit()?;
    Ok(stats)
}

/// Change counter that bumps only when another connection committed —
/// read on the persistent RO connection between polls.
pub(crate) fn data_version(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0))
}

pub(crate) fn file_fingerprint(path: &Path) -> Option<Fingerprint> {
    let meta = fs::metadata(path).ok()?;
    Some((
        meta.dev(),
        meta.ino(),
        meta.mtime_nsec() as u64,
        meta.size(),
    ))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::ingest::fixture;

    #[test]
    fn percent_encode_leaves_unreserved_and_slash_alone() {
        assert_eq!(
            percent_encode_path("/Users/x/Mail/V10/MailData/Envelope Index"),
            "/Users/x/Mail/V10/MailData/Envelope%20Index"
        );
        assert_eq!(percent_encode_path("plain.v10_beta-~"), "plain.v10_beta-~");
    }

    #[test]
    fn percent_encode_escapes_uri_and_percent_bytes() {
        assert_eq!(percent_encode_path("a#b?c%d e"), "a%23b%3Fc%25d%20e");
        assert_eq!(percent_encode_path("héllo"), "h%C3%A9llo");
        assert_eq!(percent_encode_path("it's"), "it%27s");
    }

    #[test]
    fn schema_check_accepts_the_fixture() {
        let fix = fixture::build();
        let conn = open_read_only(&fix.db).unwrap();
        schema_check(&conn).unwrap();
    }

    #[test]
    fn schema_check_rejects_a_foreign_database() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE other (x);").unwrap();
        let err = schema_check(&conn).unwrap_err();
        assert!(err.contains("unsupported mail database schema"), "{err}");
    }

    #[test]
    fn read_snapshot_counts_exclude_deleted_messages() {
        let fix = fixture::build();
        let conn = open_read_only(&fix.db).unwrap();
        let stats = read_snapshot(&conn).unwrap();
        assert_eq!(stats.message_count, 3);
        assert_eq!(stats.mailbox_count, 2);
        assert_eq!(stats.conversation_count, 2);
        assert_eq!(stats.address_count, 3);
        assert!(stats.last_sync_unix_ms > 0);
    }

    #[test]
    fn data_version_is_stable_without_other_writers() {
        let fix = fixture::build();
        let conn = open_read_only(&fix.db).unwrap();
        let first = data_version(&conn).unwrap();
        assert_eq!(data_version(&conn).unwrap(), first);
    }

    #[test]
    fn fingerprint_is_some_and_tracks_file_changes() {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-ingest-fp-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("probe.db");
        fs::write(&file, b"abc").unwrap();
        let before = file_fingerprint(&file).unwrap();
        fs::write(&file, b"abcdef").unwrap();
        let after = file_fingerprint(&file).unwrap();
        assert_ne!(before, after);
        assert!(file_fingerprint(&dir.join("gone")).is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
