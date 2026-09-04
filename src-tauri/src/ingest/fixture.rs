//! Synthetic Envelope Index fixture (Tier 0): a temp WAL-mode database
//! with the verbatim macOS 26 table DDL and fake, PII-free rows — no
//! real data in tests, ever.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

/// `db` lives under `dir/MailData/` like the real store (exercises the
/// percent-encoded read-only open). Removes the temp dir on drop.
pub(crate) struct Fixture {
    dir: PathBuf,
    pub(crate) db: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Clock granularity on macOS is ~1µs, so pid+nanos alone collides
/// when parallel test threads build fixtures in the same tick — an
/// atomic counter keeps every dir unique.
static BUILD_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn build() -> Fixture {
    let seq = BUILD_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "anymatter-ingest-fixture-{}-{}-{seq}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let data = dir.join("MailData");
    std::fs::create_dir_all(&data).unwrap();
    let db = data.join("Envelope Index");
    let conn = Connection::open(&db).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(SEED).unwrap();
    drop(conn);
    Fixture { dir, db }
}

const SCHEMA: &str = r#"
CREATE TABLE addresses (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
address TEXT COLLATE NOCASE NOT NULL,
comment TEXT COLLATE BINARY NOT NULL,
UNIQUE(address, comment) ON CONFLICT ABORT);
CREATE TABLE conversation_id_message_id (conversation_id INTEGER NOT NULL REFERENCES conversations(conversation_id) ON DELETE CASCADE ON UPDATE CASCADE,
message_id INTEGER NOT NULL DEFAULT 0,
date_sent INTEGER NOT NULL DEFAULT 0,
PRIMARY KEY(conversation_id, message_id)) WITHOUT ROWID;
CREATE TABLE conversations (conversation_id INTEGER PRIMARY KEY AUTOINCREMENT,
flags INTEGER NOT NULL DEFAULT 0,
sync_key TEXT COLLATE BINARY);
CREATE TABLE mailboxes (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
url TEXT COLLATE BINARY NOT NULL,
total_count INTEGER NOT NULL DEFAULT 0,
unread_count INTEGER NOT NULL DEFAULT 0,
deleted_count INTEGER NOT NULL DEFAULT 0,
unseen_count INTEGER NOT NULL DEFAULT 0,
unread_count_adjusted_for_duplicates INTEGER NOT NULL DEFAULT 0,
change_identifier TEXT COLLATE BINARY,
source INTEGER,
alleged_change_identifier TEXT COLLATE BINARY,
UNIQUE(url) ON CONFLICT ABORT);
CREATE TABLE messages (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
message_id INTEGER NOT NULL DEFAULT 0,
global_message_id INTEGER NOT NULL,
remote_id INTEGER,
document_id TEXT COLLATE BINARY,
sender INTEGER,
subject_prefix TEXT COLLATE BINARY,
subject INTEGER NOT NULL,
summary INTEGER,
date_sent INTEGER,
date_received INTEGER,
mailbox INTEGER NOT NULL,
remote_mailbox INTEGER,
flags INTEGER NOT NULL DEFAULT 0,
read INTEGER NOT NULL DEFAULT 0,
flagged INTEGER NOT NULL DEFAULT 0,
deleted INTEGER NOT NULL DEFAULT 0,
size INTEGER NOT NULL DEFAULT 0,
conversation_id INTEGER NOT NULL DEFAULT 0,
date_last_viewed INTEGER,
list_id_hash INTEGER,
unsubscribe_type INTEGER,
searchable_message INTEGER,
brand_indicator INTEGER,
display_date INTEGER,
flag_color INTEGER,
is_urgent INTEGER NOT NULL DEFAULT 0,
color TEXT COLLATE BINARY,
type INTEGER,
fuzzy_ancestor INTEGER,
automated_conversation INTEGER DEFAULT 0,
root_status INTEGER DEFAULT -1);
CREATE TABLE recipients (ROWID INTEGER PRIMARY KEY,
message INTEGER NOT NULL,
address INTEGER NOT NULL,
type INTEGER,
position INTEGER,
UNIQUE(message, type, position) ON CONFLICT ABORT);
CREATE TABLE subjects (ROWID INTEGER PRIMARY KEY AUTOINCREMENT,
subject TEXT COLLATE RTRIM NOT NULL,
UNIQUE(subject) ON CONFLICT ABORT);
CREATE TABLE summaries (ROWID INTEGER PRIMARY KEY, summary TEXT);
"#;

/// Two mailboxes, four messages (one soft-deleted zombie; senders on
/// three of them, Apple-style summaries on two), two conversations
/// linked through conversation_id_message_id, recipients of type 0
/// (to) and 1 (cc) with display names in addresses.comment ('' =
/// nameless; 'Rollo Dupont' = named; 'null' = a comment that is itself
/// valid JSON text — it mirrors through as the string "null", since
/// only json()-produced values carry the JSON subtype), unix-epoch
/// dates, fake addresses only.
const SEED: &str = r#"
INSERT INTO subjects (subject) VALUES ('Hello'), ('Quarterly report');
INSERT INTO summaries (summary) VALUES ('quarterly numbers overview'), ('lunch on friday');
INSERT INTO addresses (address, comment) VALUES
 ('a@example.test', ''),
 ('b@example.test', 'Rollo Dupont'),
 ('c@example.test', 'null');
INSERT INTO mailboxes (url) VALUES
 ('imap://FD0BACE8-1111-2222-3333-444455556666/INBOX'),
 ('imap://FD0BACE8-1111-2222-3333-444455556666/Sent%20Messages');
INSERT INTO conversations (flags, sync_key) VALUES (0, 'c1'), (0, 'c2');
INSERT INTO messages (message_id, global_message_id, sender, subject, summary, date_sent, date_received, mailbox, flags, read, flagged, deleted, size, conversation_id) VALUES
 (1001, 2001, NULL, 1, 1, 1740000000, 1740000100, 1, 0, 0, 0, 0, 1024, 1),
 (1002, 2002, 1, 1, NULL, 1740000200, 1740000300, 1, 0, 1, 0, 0, 2048, 1),
 (1003, 2003, 2, 2, 2, 1740000400, 1740000500, 2, 0, 0, 0, 0, 4096, 2),
 (1004, 2004, 2, 2, NULL, 1740000600, 1740000700, 1, 0, 0, 0, 1, 8192, 2);
INSERT INTO recipients (message, address, type, position) VALUES
 (1, 1, 0, 0),
 (1, 2, 1, 0),
 (1, 3, 0, 1),
 (3, 1, 0, 0);
INSERT INTO conversation_id_message_id (conversation_id, message_id, date_sent) VALUES
 (1, 1001, 1740000000),
 (1, 1002, 1740000200),
 (2, 1003, 1740000400);
"#;
