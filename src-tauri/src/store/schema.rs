//! Schema + lifecycle for the AnyMatter-owned database: WAL for
//! concurrent HUD reads, per-connection FK enforcement, migrations via
//! `rusqlite_migration`, and 0600 file permissions — the mirror holds
//! message-derived PII, same discipline as the consent flag files.

use std::fmt;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use rusqlite_migration::{Migrations, M};

/// Table classification — what a derivation rebuild may wipe.
///
/// The mirror layer is versioned wholesale: a `derivation.mirror`
/// stamp in `meta` governs all mirror rows, and a stamp mismatch wipes
/// them (bodies included — the rows are gone). The bodies layer is
/// versioned per row: `messages.body_version` records the
/// `BODIES_DERIVATION_VERSION` that wrote body_text/body_state (NULL =
/// unknown provenance), stale rows are simply claimable again by the
/// backfill, and no open-time bodies wipe exists.
///
/// DERIVED (recomputable by jobs): `mailboxes`; `messages` (both
/// derivations above share one row); `conversations`;
/// `conversation_members`; `contacts`; `messages_fts`
/// (external-content FTS5, follows messages via triggers);
/// `sync_state` (job cursors: messages_max_rowid, reconcile_cursor,
/// body_cursor). Derivation wipes are origin-scoped: Apple-mirrored
/// rows are deleted and re-mirrored, while imported rows (mailboxes
/// with origin='import' and conversations at or above
/// `IMPORT_CONVERSATION_BAND_BASE`) have no source to re-derive from
/// and survive; `contacts` and `sync_state` wipe fully.
///
/// AUTHORED (survives every wipe; only store_reset deletes):
/// `classifications` rows with source='user' and their
/// `classification_current` pointers; `facts` rows with
/// source='user'; `meta` (the mirror stamp + wipe bookkeeping).
/// Off-DB authored surfaces for completeness: consent flag files
/// (ingest/detection/overlay), in-memory overlay placement.
///
/// MIXED (documented, never wiped by derivation rebuilds):
/// `classifications` rows with source='model' — model output,
/// derived-in-principle, but no background job re-derives
/// classifications so deletion would be permanent; per-row
/// prompt_version/model_id enable selective distrust; any future
/// re-derivation requires a user-wins source guard first. `facts`
/// rows with source='model' and `message_extractions` follow the
/// same law: no FK to the mirror so they survive wipes, per-row
/// extraction_version enables selective distrust, and re-extraction
/// supersedes displaced model rows without ever touching user rows.
/// Bottom of the reserved conversation-id band for mbox imports:
/// import conversations allocate ascending from here and stay far
/// above Apple's sequentially-assigned ids, so origin-scoped wipes
/// target everything below the band. Single home — import and
/// rebuild both reference it.
pub(crate) const IMPORT_CONVERSATION_BAND_BASE: i64 = 1 << 62;

const MIGRATION_ARRAY: &[M] = &[
    M::up(
        r#"
CREATE TABLE sync_state (
  k TEXT PRIMARY KEY,
  v INTEGER NOT NULL
);

CREATE TABLE mailboxes (
  mail_rowid INTEGER PRIMARY KEY,
  url TEXT NOT NULL UNIQUE,
  account_uuid TEXT NOT NULL,
  path TEXT NOT NULL,
  kind TEXT NOT NULL,
  change_identifier INTEGER
);

CREATE TABLE messages (
  mail_rowid INTEGER PRIMARY KEY,
  mailbox_id INTEGER NOT NULL REFERENCES mailboxes(mail_rowid),
  message_id INTEGER NOT NULL,
  remote_id INTEGER,
  subject TEXT,
  summary TEXT,
  sender TEXT,
  date_sent INTEGER,
  date_received INTEGER,
  read INTEGER NOT NULL DEFAULT 0,
  flagged INTEGER NOT NULL DEFAULT 0,
  deleted INTEGER NOT NULL DEFAULT 0,
  conversation_id INTEGER
);
CREATE INDEX idx_messages_message_id ON messages(message_id);

CREATE TABLE conversations (
  conversation_id INTEGER PRIMARY KEY,
  message_count INTEGER NOT NULL DEFAULT 0,
  last_date_sent INTEGER
);

CREATE TABLE conversation_members (
  conversation_id INTEGER NOT NULL REFERENCES conversations(conversation_id) ON DELETE CASCADE,
  message_id INTEGER NOT NULL,
  date_sent INTEGER,
  PRIMARY KEY (conversation_id, message_id)
) WITHOUT ROWID;

CREATE TABLE contacts (
  address TEXT PRIMARY KEY,
  first_seen INTEGER NOT NULL,
  last_seen INTEGER NOT NULL,
  message_count INTEGER NOT NULL DEFAULT 0
);

-- ledger: AnyMatter-generated data; deliberately NO foreign key to messages so
-- user classifications survive mirror rebuilds (messages table can be wiped and re-synced)
CREATE TABLE classifications (
  id INTEGER PRIMARY KEY,
  message_id INTEGER NOT NULL,
  category TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('model','user')),
  model_id TEXT,
  prompt_version TEXT,
  confidence REAL,
  created_at_unix_ms INTEGER NOT NULL
);
CREATE INDEX idx_classifications_message ON classifications(message_id);

CREATE TABLE classification_current (
  message_id INTEGER PRIMARY KEY,
  category TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('model','user')),
  updated_at_unix_ms INTEGER NOT NULL
);

CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, summary, sender,
  content='messages', content_rowid='mail_rowid'
);

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, subject, summary, sender)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender);
  INSERT INTO messages_fts(rowid, subject, summary, sender)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender);
END;
"#,
    ),
    M::up(
        r#"
ALTER TABLE messages ADD COLUMN recipients TEXT;

DROP TRIGGER messages_fts_ai;
DROP TRIGGER messages_fts_ad;
DROP TRIGGER messages_fts_au;
DROP TABLE messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, summary, sender, recipients,
  content='messages', content_rowid='mail_rowid'
);
INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, subject, summary, sender, recipients)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender, new.recipients);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender, recipients)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender, old.recipients);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender, recipients)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender, old.recipients);
  INSERT INTO messages_fts(rowid, subject, summary, sender, recipients)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender, new.recipients);
END;
"#,
    ),
    M::up(
        r#"
ALTER TABLE messages ADD COLUMN body_text TEXT;
ALTER TABLE messages ADD COLUMN body_state TEXT NOT NULL DEFAULT 'pending';

DROP TRIGGER IF EXISTS messages_fts_ai;
DROP TRIGGER IF EXISTS messages_fts_ad;
DROP TRIGGER IF EXISTS messages_fts_au;
DROP TABLE IF EXISTS messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, summary, sender, recipients, body_text,
  content='messages', content_rowid='mail_rowid'
);
INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
INSERT INTO messages_fts(messages_fts, rank) VALUES ('rank', 'bm25(10.0, 3.0, 6.0, 6.0, 1.0)');

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, subject, summary, sender, recipients, body_text)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender, new.recipients, new.body_text);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender, recipients, body_text)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender, old.recipients, old.body_text);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender, recipients, body_text)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender, old.recipients, old.body_text);
  INSERT INTO messages_fts(rowid, subject, summary, sender, recipients, body_text)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender, new.recipients, new.body_text);
END;
"#,
    ),
    M::up(
        r#"
CREATE TABLE meta (
  k TEXT PRIMARY KEY,
  v TEXT NOT NULL
);
"#,
    ),
    M::up(
        "
ALTER TABLE messages ADD COLUMN body_version INTEGER;
",
    ),
    M::up(
        r#"
-- facts: extracted knowledge with provenance; deliberately NO foreign key to
-- messages/mailboxes so knowledge survives mirror rebuilds (keyed on the
-- stable mail message_id, never mail_rowid). 'superseded' marks displaced
-- model rows during re-extraction — rows are never deleted (audit trail).
CREATE TABLE facts (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  subject TEXT NOT NULL,
  predicate TEXT NOT NULL,
  value TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('candidate','auto_accepted','user_confirmed','user_rejected','user_override','superseded')),
  source TEXT NOT NULL CHECK (source IN ('model','user')),
  model_id TEXT,
  extraction_version INTEGER NOT NULL,
  evidence TEXT NOT NULL DEFAULT '[]',
  created_at_unix_ms INTEGER NOT NULL
);
CREATE INDEX idx_facts_kind_subject ON facts(kind, subject);
CREATE INDEX idx_facts_subject_predicate_status ON facts(subject, predicate, status);

-- raw_output persists the full model output for audit: store-only, never
-- logged; fail_reason is a fixed code string, never message-derived text
CREATE TABLE message_extractions (
  message_id INTEGER PRIMARY KEY,
  state TEXT NOT NULL CHECK (state IN ('pending','extracted','terminal_failed')),
  extraction_version INTEGER NOT NULL,
  model TEXT,
  raw_output TEXT,
  fail_reason TEXT,
  created_at_unix_ms INTEGER NOT NULL,
  updated_at_unix_ms INTEGER NOT NULL
);
"#,
    ),
    M::up(
        "
ALTER TABLE messages ADD COLUMN sender_name TEXT;
ALTER TABLE messages ADD COLUMN to_names TEXT;
",
    ),
    M::up(
        "
-- facts.message_id: provenance stamp of the source message (no FK — facts
-- survive mirror wipes). Empty-evidence rows (meta/topic/transaction) retire
-- on re-extraction via this stamp instead of an evidence citation.
ALTER TABLE facts ADD COLUMN message_id INTEGER;
CREATE INDEX idx_messages_conversation ON messages(conversation_id);
",
    ),
    M::up(
        "
CREATE INDEX idx_messages_date_received ON messages(date_received);
",
    ),
    M::up(
        "
ALTER TABLE mailboxes ADD COLUMN origin TEXT NOT NULL DEFAULT 'apple';
",
    ),
    M::up(
        "
ALTER TABLE messages ADD COLUMN rfc_message_id TEXT;
",
    ),
    M::up(
        r#"
DROP TRIGGER IF EXISTS messages_fts_ai;
DROP TRIGGER IF EXISTS messages_fts_ad;
DROP TRIGGER IF EXISTS messages_fts_au;
DROP TABLE IF EXISTS messages_fts;

CREATE VIRTUAL TABLE messages_fts USING fts5(
  subject, summary, sender, sender_name, recipients, body_text,
  content='messages', content_rowid='mail_rowid'
);
INSERT INTO messages_fts(messages_fts) VALUES ('rebuild');
INSERT INTO messages_fts(messages_fts, rank) VALUES ('rank', 'bm25(10.0, 3.0, 6.0, 6.0, 6.0, 1.0)');

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, subject, summary, sender, sender_name, recipients, body_text)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender, new.sender_name, new.recipients, new.body_text);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender, sender_name, recipients, body_text)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender, old.sender_name, old.recipients, old.body_text);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, subject, summary, sender, sender_name, recipients, body_text)
  VALUES ('delete', old.mail_rowid, old.subject, old.summary, old.sender, old.sender_name, old.recipients, old.body_text);
  INSERT INTO messages_fts(rowid, subject, summary, sender, sender_name, recipients, body_text)
  VALUES (new.mail_rowid, new.subject, new.summary, new.sender, new.sender_name, new.recipients, new.body_text);
END;
"#,
    ),
];

pub(crate) const MIGRATIONS: Migrations = Migrations::from_slice(MIGRATION_ARRAY);

#[derive(Debug)]
pub(crate) enum OpenStoreError {
    Sqlite(rusqlite::Error),
    Migration(rusqlite_migration::Error),
    Io(io::Error),
}

impl From<rusqlite::Error> for OpenStoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

impl From<rusqlite_migration::Error> for OpenStoreError {
    fn from(e: rusqlite_migration::Error) -> Self {
        Self::Migration(e)
    }
}

impl From<io::Error> for OpenStoreError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl fmt::Display for OpenStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "sqlite: {e}"),
            Self::Migration(e) => write!(f, "migration: {e}"),
            Self::Io(e) => write!(f, "io: {e}"),
        }
    }
}

/// Open (creating if needed) and migrate the store. Pragmas live
/// outside the migrations — they are no-ops inside migration
/// transactions. WAL is persistent in the file header; the rest are
/// per-connection.
pub(crate) fn open(path: &Path) -> Result<Connection, OpenStoreError> {
    // Pre-create 0600: SQLite's own create honors the process umask,
    // and a mirror holding message-derived PII must never exist
    // group- or world-readable, even briefly.
    if !path.exists() {
        drop(std::fs::File::create(path)?);
        set_private(path)?;
    }
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    MIGRATIONS.to_latest(&mut conn)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    enforce_private(path)?;
    Ok(conn)
}

/// The database holds message-derived PII: keep it and its WAL/SHM
/// siblings user-private. Siblings may not exist yet (they appear on
/// first write) — skipping them is fine; SQLite copies the main
/// file's permissions when it creates them.
fn enforce_private(db: &Path) -> io::Result<()> {
    set_private(db)?;
    for suffix in ["-wal", "-shm"] {
        let _ = set_private(&sibling(db, suffix));
    }
    Ok(())
}

fn set_private(path: &Path) -> io::Result<()> {
    std::fs::set_permissions(path, Permissions::from_mode(0o600))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = std::ffi::OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::ingest::fixture;
    use crate::store::sync::sync_with;
    use crate::store::testutil::scratch;

    fn table_count(conn: &Connection, name: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn trigger_count(conn: &Connection, name: &str) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
            [name],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn user_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn open_creates_file_with_full_schema() {
        let dir = scratch("schema");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        assert!(db.is_file());
        assert!(user_version(&conn) > 0);
        for name in [
            "sync_state",
            "mailboxes",
            "messages",
            "conversations",
            "conversation_members",
            "contacts",
            "classifications",
            "classification_current",
            "messages_fts",
            "meta",
            "facts",
            "message_extractions",
        ] {
            assert_eq!(table_count(&conn, name), 1, "table {name}");
        }
        for name in ["messages_fts_ai", "messages_fts_ad", "messages_fts_au"] {
            assert_eq!(trigger_count(&conn, name), 1, "trigger {name}");
        }
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reopen_is_idempotent() {
        let dir = scratch("reopen");
        let db = dir.join("anymatter.db");
        let first = open(&db).unwrap();
        let version = user_version(&first);
        drop(first);
        let second = open(&db).unwrap();
        assert_eq!(user_version(&second), version);
        drop(second);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn open_enforces_0600_on_db_and_wal() {
        let dir = scratch("perms");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        conn.execute("INSERT INTO sync_state (k, v) VALUES ('hw', 7)", [])
            .unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&db), 0o600);
        assert_eq!(mode(&sibling(&db, "-wal")), 0o600);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reopened_connection_keeps_pragmas() {
        let dir = scratch("pragmas");
        let db = dir.join("anymatter.db");
        drop(open(&db).unwrap());
        let conn = open(&db).unwrap();
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        let journal: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(journal.to_lowercase(), "wal");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fts_triggers_track_message_rows() {
        let dir = scratch("fts");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, summary, sender, recipients)
             VALUES (10, 1, 1001, 'quarterly fixture report', 'numbers only', 'a@example.test', 'b@example.test c@example.test')",
            [],
        )
        .unwrap();
        let match_count = |term: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [term],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(match_count("quarterly"), 1);
        assert_eq!(match_count("\"c@example.test\""), 1);
        conn.execute("DELETE FROM messages WHERE mail_rowid = 10", [])
            .unwrap();
        assert_eq!(match_count("quarterly"), 0);
        assert_eq!(match_count("\"c@example.test\""), 0);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A v1 database upgraded to v2: the recipients column arrives, the
    /// FTS table is rebuilt over existing rows, and trigger bookkeeping
    /// stays consistent.
    #[test]
    fn v1_upgrade_adds_recipients_and_rebuilds_fts() {
        let dir = scratch("v1-upgrade");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 1).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
             VALUES (10, 1, 1001, 'legacy row', 'a@example.test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 2).unwrap();
        assert_eq!(user_version(&conn), 2);

        let recipients: Option<String> = conn
            .query_row(
                "SELECT recipients FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(recipients, None);
        let match_count = |term: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [term],
                |r| r.get(0),
            )
            .unwrap()
        };
        // Rebuild preserved v1 content; recipients arrive as NULL.
        assert_eq!(match_count("legacy"), 1);
        conn.execute(
            "UPDATE messages SET recipients = 'b@example.test' WHERE mail_rowid = 10",
            [],
        )
        .unwrap();
        assert_eq!(match_count("\"b@example.test\""), 1);
        assert_eq!(match_count("legacy"), 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fresh_open_defaults_rows_to_pending_body_state() {
        let dir = scratch("fresh-pending");
        let conn = open(&dir.join("anymatter.db")).unwrap();
        assert_eq!(user_version(&conn), 12);
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();

        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        let pending: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE body_state = 'pending'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(total > 0);
        assert_eq!(pending, total);
        let (text, version): (Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT body_text, body_version FROM messages WHERE mail_rowid = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(text, None);
        assert_eq!(version, None);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn v2_upgrade_adds_body_columns_and_rebuilds_fts() {
        let dir = scratch("v2-upgrade");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 2).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender, recipients)
             VALUES (10, 1, 1001, 'legacy upgrade row', 'a@example.test', 'b@example.test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 12).unwrap();
        assert_eq!(user_version(&conn), 12);

        let (state, text): (String, Option<String>) = conn
            .query_row(
                "SELECT body_state, body_text FROM messages WHERE mail_rowid = 10",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "pending");
        assert_eq!(text, None);
        let rank: String = conn
            .query_row(
                "SELECT v FROM messages_fts_config WHERE k = 'rank'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rank, "bm25(10.0, 3.0, 6.0, 6.0, 6.0, 1.0)");
        // Rebuild preserved v2 content; the trigger reindexes new writes.
        let legacy: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'legacy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 1);
        conn.execute(
            "UPDATE messages SET body_text = 'upgrade term xenonflax', body_state = 'ready'
             WHERE mail_rowid = 10",
            [],
        )
        .unwrap();
        let body_term: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'xenonflax'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(body_term, 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn v3_persists_bm25_rank_config_with_body_weight() {
        let dir = scratch("v3-rank");
        let conn = open(&dir.join("anymatter.db")).unwrap();
        let rank: String = conn
            .query_row(
                "SELECT v FROM messages_fts_config WHERE k = 'rank'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rank, "bm25(10.0, 3.0, 6.0, 6.0, 6.0, 1.0)");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn v3_fts_table_exposes_body_text_column() {
        let dir = scratch("v3-column");
        let conn = open(&dir.join("anymatter.db")).unwrap();
        let names: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(messages_fts)").unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert!(names.contains(&"body_text".to_string()), "{names:?}");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v5 adds per-row bodies provenance: an upgraded store keeps its
    /// derived bodies, and every pre-v5 row arrives with unknown
    /// (`NULL`) `body_version` — the legacy sweep claims them from
    /// there.
    #[test]
    fn v4_upgrade_adds_body_version_column_null_for_existing_rows() {
        let dir = scratch("v4-upgrade-body-version");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 4).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, body_text, body_state)
             VALUES (10, 1, 1001, 'legacy derived body', 'ready')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 5).unwrap();
        assert_eq!(user_version(&conn), 5);

        let columns: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(messages)").unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert!(columns.contains(&"body_version".to_string()), "{columns:?}");
        let (text, state, version): (String, String, Option<i64>) = conn
            .query_row(
                "SELECT body_text, body_state, body_version FROM messages WHERE mail_rowid = 10",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            (text.as_str(), state.as_str()),
            ("legacy derived body", "ready")
        );
        assert_eq!(version, None);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v7 adds the display-name mirror columns: an upgraded store
    /// keeps its rows, which arrive NULL — the rotating reconcile scan
    /// fills them through the ordinary change-guarded update.
    #[test]
    fn v6_upgrade_adds_display_name_columns_null_for_existing_rows() {
        let dir = scratch("v6-upgrade-names");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 6).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender, recipients)
             VALUES (10, 1, 1001, 'a@example.test', 'b@example.test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 9).unwrap();
        assert_eq!(user_version(&conn), 9);

        let (sender_name, to_names): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT sender_name, to_names FROM messages WHERE mail_rowid = 10",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(sender_name, None);
        assert_eq!(to_names, None);
        let sender: String = conn
            .query_row(
                "SELECT sender FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sender, "a@example.test");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v8 adds the facts provenance stamp and the conversation index:
    /// an upgraded store keeps its rows, with facts.message_id
    /// arriving NULL for existing rows.
    #[test]
    fn v7_upgrade_adds_facts_message_id_null_for_existing_rows() {
        let dir = scratch("v7-upgrade-facts-stamp");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 7).unwrap();
        conn.execute(
            "INSERT INTO facts
               (kind, subject, predicate, value, status, source,
                extraction_version, created_at_unix_ms)
              VALUES ('topic', '1001', 'topic', 'legacy-topic', 'candidate', 'model', 1, 1)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 9).unwrap();
        assert_eq!(user_version(&conn), 9);

        let stamped: Option<i64> = conn
            .query_row(
                "SELECT message_id FROM facts WHERE value = 'legacy-topic'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stamped, None);
        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                  WHERE type = 'index' AND name = 'idx_messages_conversation'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v9 adds the recency index behind the briefing reads: an
    /// upgraded store keeps its rows and the index arrives.
    #[test]
    fn v8_upgrade_adds_date_received_index() {
        let dir = scratch("v8-upgrade-date-index");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 8).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender, date_received)
             VALUES (10, 1, 1001, 'a@example.test', 1740000100)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 9).unwrap();
        assert_eq!(user_version(&conn), 9);

        let names: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA index_list(messages)").unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert!(
            names.contains(&"idx_messages_date_received".to_string()),
            "{names:?}"
        );
        let sender: String = conn
            .query_row(
                "SELECT sender FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sender, "a@example.test");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v10 adds the mailbox origin marker: existing rows default to
    /// 'apple', so an upgraded store keeps its rows and the mirror
    /// sweeps treat them exactly as before.
    #[test]
    fn v9_upgrade_adds_mailboxes_origin_defaulting_apple() {
        let dir = scratch("v9-upgrade-origin");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 9).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 10).unwrap();
        assert_eq!(user_version(&conn), 10);

        let origin: String = conn
            .query_row(
                "SELECT origin FROM mailboxes WHERE mail_rowid = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(origin, "apple");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v11 adds the eval join key on messages: an upgraded store keeps
    /// its rows, which arrive NULL — only mbox imports write it.
    #[test]
    fn v10_upgrade_adds_rfc_message_id_null_for_existing_rows() {
        let dir = scratch("v10-upgrade-rfc");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 10).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id)
             VALUES (10, 1, 1001)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 11).unwrap();
        assert_eq!(user_version(&conn), 11);

        let rfc: Option<String> = conn
            .query_row(
                "SELECT rfc_message_id FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rfc, None);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v12 adds the verbatim sender display name to FTS: the widened
    /// table is rebuilt over existing rows, and the triggers index
    /// sender_name on every write.
    #[test]
    fn v11_upgrade_widens_fts_with_sender_name() {
        let dir = scratch("v11-upgrade-sender-name-fts");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 11).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender, sender_name)
             VALUES (10, 1, 1001, 'info@northlightstudio.example', 'Northlight Studio')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 12).unwrap();
        assert_eq!(user_version(&conn), 12);

        let columns: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(messages_fts)").unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert!(columns.contains(&"sender_name".to_string()), "{columns:?}");

        let match_count = |term: &str| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [term],
                |r| r.get(0),
            )
            .unwrap()
        };
        // The rebuild indexed the pre-existing row's display name.
        assert_eq!(match_count("\"northlight\""), 1);
        // New writes fire the trigger on the widened column list.
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender, sender_name)
             VALUES (11, 1, 1002, 'org@atelier.example', 'Atelier Verre')",
            [],
        )
        .unwrap();
        assert_eq!(match_count("\"atelier\""), 1);
        assert_eq!(match_count("\"verre\""), 1);
        conn.execute("DELETE FROM messages WHERE mail_rowid = 11", [])
            .unwrap();
        assert_eq!(match_count("\"atelier\""), 0);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }
}
