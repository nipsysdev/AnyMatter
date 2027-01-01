use std::fmt;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;

/// Bottom of the reserved conversation-id band for mbox imports: import conversations allocate ascending
/// from here, in a band no other writer touches, so origin-scoped wipes target everything below the band.
/// Single home: import and rebuild both reference it.
pub(crate) const IMPORT_CONVERSATION_BAND_BASE: i64 = 1 << 62;

/// The schema stamp, carried in `PRAGMA user_version`: a store stamped by another build is wiped
/// and recreated at open; every schema change ships as a SCHEMA_VERSION bump plus the CREATE
/// text below, never an in-place upgrade.
pub(crate) const SCHEMA_VERSION: i64 = 5;

/// The complete current schema, created in one transaction on a fresh file or after a stamp-mismatch wipe.
/// Facts, filings, extractions and the KB-adjacent tables carry no FK to the message store on purpose — their
/// rows survive derivation wipes keyed on the stable messages.message_id. The vec0 virtual table requires the
/// sqlite-vec module registered before the connection opens.
const CREATE_SQL: &str = r#"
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
  change_identifier INTEGER,
  origin TEXT NOT NULL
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
  conversation_id INTEGER,
  recipients TEXT,
  body_text TEXT,
  body_state TEXT NOT NULL DEFAULT 'pending',
  body_version INTEGER,
  sender_name TEXT,
  to_names TEXT,
  rfc_message_id TEXT,
  typed_facts_version INTEGER,
  subject_normalized TEXT NOT NULL DEFAULT '',
  body_text_normalized TEXT NOT NULL DEFAULT '',
  sender_name_normalized TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_messages_message_id ON messages(message_id);
CREATE INDEX idx_messages_conversation ON messages(conversation_id);
CREATE INDEX idx_messages_date_received ON messages(date_received);
CREATE INDEX idx_messages_sender_lower ON messages(lower(sender));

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
  kind TEXT NOT NULL DEFAULT 'type' CHECK (kind IN ('type','gesture')),
  category TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('model','rules','user')),
  model_id TEXT,
  prompt_version TEXT,
  confidence REAL,
  created_at_unix_ms INTEGER NOT NULL
);
CREATE INDEX idx_classifications_message ON classifications(message_id);

CREATE TABLE classification_current (
  message_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('type','gesture')),
  category TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('model','rules','user')),
  updated_at_unix_ms INTEGER NOT NULL,
  PRIMARY KEY (message_id, kind)
);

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

-- FTS twin over the normalized columns; the bm25 weights sit in the table's column order.
CREATE VIRTUAL TABLE messages_fts_normalized USING fts5(
  subject, body_text, sender_name,
  content='messages', content_rowid='mail_rowid'
);
INSERT INTO messages_fts_normalized(messages_fts_normalized) VALUES ('rebuild');
INSERT INTO messages_fts_normalized(messages_fts_normalized, rank) VALUES ('rank', 'bm25(10.0, 1.0, 6.0)');

CREATE TRIGGER messages_fts_normalized_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts_normalized(rowid, subject, body_text, sender_name)
  VALUES (new.mail_rowid, new.subject_normalized, new.body_text_normalized, new.sender_name_normalized);
END;
CREATE TRIGGER messages_fts_normalized_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts_normalized(messages_fts_normalized, rowid, subject, body_text, sender_name)
  VALUES ('delete', old.mail_rowid, old.subject_normalized, old.body_text_normalized, old.sender_name_normalized);
END;
CREATE TRIGGER messages_fts_normalized_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts_normalized(messages_fts_normalized, rowid, subject, body_text, sender_name)
  VALUES ('delete', old.mail_rowid, old.subject_normalized, old.body_text_normalized, old.sender_name_normalized);
  INSERT INTO messages_fts_normalized(rowid, subject, body_text, sender_name)
  VALUES (new.mail_rowid, new.subject_normalized, new.body_text_normalized, new.sender_name_normalized);
END;

CREATE TABLE meta (
  k TEXT PRIMARY KEY,
  v TEXT NOT NULL
);

-- facts: extracted knowledge with provenance; deliberately NO foreign key to
-- messages/mailboxes so knowledge survives mirror rebuilds (keyed on the
-- stable mail message_id, never mail_rowid). 'superseded' marks displaced
-- model rows during re-extraction — rows are never deleted (audit trail).
-- The temporal/polarity columns arrive NULL/defaulted; populating them is
-- the KB projection's job. value_date carries the ISO date a
-- deadline/promise resolves to, value_number the canonical decimal text
-- of an amount; both NULL for text-only facts. conversation_id anchors a
-- fact to ONE conversation: the conversation of its evidence message.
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
  created_at_unix_ms INTEGER NOT NULL,
  message_id INTEGER,
  entity_id INTEGER,
  polarity TEXT NOT NULL DEFAULT 'positive'
    CHECK (polarity IN ('positive','negated')),
  valid_from_unix_ms INTEGER,
  valid_to_unix_ms INTEGER,
  temporal_status TEXT NOT NULL DEFAULT 'unscoped'
    CHECK (temporal_status IN ('verbatim','rule_resolved','unscoped')),
  value_date TEXT,
  value_number TEXT,
  conversation_id INTEGER
);
CREATE INDEX idx_facts_kind_subject ON facts(kind, subject);
CREATE INDEX idx_facts_subject_predicate_status ON facts(subject, predicate, status);
CREATE INDEX idx_facts_entity_kind_status ON facts(entity_id, kind, status);
CREATE INDEX idx_facts_conversation ON facts(conversation_id);
CREATE INDEX idx_facts_kind_conversation ON facts(kind, conversation_id);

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

-- KB entity skeleton. Projection tables are recomputed by the KB
-- rebuild; entity ids are allocated explicitly by that engine (no
-- AUTOINCREMENT) so rebuilds stay byte-stable. Ledger tables are
-- authored: deliberately no FKs anywhere — ids are data, not
-- references, and the tables must survive every derivation wipe.
CREATE TABLE entities (
  entity_id INTEGER PRIMARY KEY,
  type TEXT NOT NULL CHECK (type IN ('person','shared_mailbox','organization','matter')),
  created_at_unix_ms INTEGER NOT NULL,
  updated_at_unix_ms INTEGER NOT NULL
);

CREATE TABLE persons (
  entity_id INTEGER PRIMARY KEY,
  display_name TEXT NOT NULL,
  display_source TEXT NOT NULL CHECK (display_source IN ('user','signature','header'))
);

CREATE TABLE shared_mailboxes (
  entity_id INTEGER PRIMARY KEY,
  address TEXT NOT NULL UNIQUE
);

-- domain is the registrable domain the deterministic mint resolved
-- (eTLD+1, never freeware); UNIQUE so the domain is the mint's
-- identity key, NULL until the mint populates it.
CREATE TABLE organizations (
  entity_id INTEGER PRIMARY KEY,
  display_name TEXT NOT NULL,
  domain TEXT
);
CREATE UNIQUE INDEX idx_organizations_domain ON organizations(domain);

-- status is the derived current value; the authored transition log
-- lives in matter_status_events
CREATE TABLE matters (
  entity_id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  summary TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL CHECK (status IN ('active','paused','closed'))
);

CREATE TABLE matter_status_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  matter_entity_id INTEGER NOT NULL,
  from_status TEXT,
  to_status TEXT NOT NULL,
  at_unix_ms INTEGER NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('user','model'))
);

-- at least one of source_rfc_message_id / source_fact_id non-null is
-- a writer-enforced rule, not a SQL constraint
CREATE TABLE entity_aliases (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  entity_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('address','name')),
  value TEXT NOT NULL,
  source_rfc_message_id TEXT,
  source_fact_id INTEGER,
  rule TEXT NOT NULL,
  confidence TEXT NOT NULL CHECK (confidence IN ('exact','strong','suggested','user')),
  created_at_unix_ms INTEGER NOT NULL,
  UNIQUE (entity_id, kind, value, rule)
);
CREATE INDEX idx_entity_aliases_kind_value ON entity_aliases(kind, value);
CREATE INDEX idx_entity_aliases_entity ON entity_aliases(entity_id);

CREATE TABLE entity_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at_unix_ms INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('merge','split','unlink','override','matter_file','matter_unfile','retire','matter_create','matter_update','retype','org_pin')),
  winner_entity_id INTEGER,
  loser_entity_id INTEGER,
  matter_entity_id INTEGER,
  conversation_id INTEGER,
  payload TEXT NOT NULL DEFAULT '{}',
  source TEXT NOT NULL CHECK (source IN ('user','model'))
);

-- The persistent address-id map: authored state the seed fills on
-- first observation and every wipe must spare, so entity ids stay
-- bound to their addresses across rebuilds.
CREATE TABLE entity_id_assignments (
  address TEXT PRIMARY KEY,
  entity_id INTEGER NOT NULL UNIQUE
);

CREATE TABLE matter_members (
  matter_entity_id INTEGER NOT NULL,
  conversation_id INTEGER NOT NULL,
  provenance TEXT NOT NULL CHECK (provenance IN ('user','model')),
  first_seen_unix_ms INTEGER NOT NULL,
  PRIMARY KEY (matter_entity_id, conversation_id)
);
CREATE INDEX idx_matter_members_conversation ON matter_members(conversation_id);

CREATE TABLE action_items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  assignee_entity_id INTEGER NOT NULL,
  matter_entity_id INTEGER NOT NULL,
  description TEXT NOT NULL,
  deadline_unix_ms INTEGER,
  status TEXT NOT NULL CHECK (status IN ('open','done','dismissed')),
  source TEXT NOT NULL CHECK (source IN ('user','model')),
  source_message_id INTEGER,
  created_at_unix_ms INTEGER NOT NULL,
  updated_at_unix_ms INTEGER NOT NULL
);

CREATE TABLE person_sightings (
  entity_id INTEGER NOT NULL,
  message_id INTEGER NOT NULL,
  direction TEXT NOT NULL CHECK (direction IN ('in','out')),
  role TEXT NOT NULL CHECK (role IN ('from','to','cc','bcc')),
  conversation_id INTEGER,
  date_unix INTEGER NOT NULL,
  PRIMARY KEY (entity_id, message_id, role)
);
CREATE INDEX idx_person_sightings_entity_date ON person_sightings(entity_id, date_unix);
CREATE INDEX idx_person_sightings_message ON person_sightings(message_id);

CREATE TABLE entity_links (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  from_entity_id INTEGER NOT NULL,
  to_entity_id INTEGER NOT NULL,
  relation TEXT NOT NULL,
  role TEXT,
  valid_from_unix_ms INTEGER,
  valid_to_unix_ms INTEGER,
  temporal_status TEXT NOT NULL DEFAULT 'unscoped' CHECK (temporal_status IN ('verbatim','rule_resolved','unscoped')),
  is_primary INTEGER NOT NULL DEFAULT 0,
  source TEXT NOT NULL CHECK (source IN ('user','model')),
  source_fact_id INTEGER,
  created_at_unix_ms INTEGER NOT NULL
);
CREATE INDEX idx_entity_links_from_relation ON entity_links(from_entity_id, relation);
CREATE INDEX idx_entity_links_to ON entity_links(to_entity_id);

-- message_filings: per-message filing bookkeeping for the
-- incremental pipeline, mirroring message_extractions semantics —
-- keyed on the stable messages.message_id (never mail_rowid),
-- deliberately NO foreign key so decisions survive mirror rebuilds,
-- and per-row filing_version enables selective distrust on re-file.
-- matter_id is the filed matter (NULL until filed); tags_only is the
-- gate's third outcome: machine mail with no stated tie to existing
-- work, and human subject-less gestures. fail_reason is a fixed code
-- string, never message-derived text.
CREATE TABLE message_filings (
  message_id INTEGER PRIMARY KEY,
  state TEXT NOT NULL CHECK (state IN ('pending','filed','tags_only','terminal_failed')),
  filing_version INTEGER NOT NULL,
  fail_reason TEXT,
  matter_id INTEGER,
  updated_ms INTEGER NOT NULL
);

-- message_sniff_headers: the human/automated sniff inputs captured
-- once at ingestion (mbox import at parse), feeding the filing
-- scheduler's lane hint. No FK —
-- same survival law as message_filings. NULL/0 = header absent; rows
-- are write-once, never updated. x_auto_flags is a bitmask:
-- 1 = X-Autoreply, 2 = X-Autorespond, 4 = X-Loop. PII class: identical
-- to what messages already stores (addresses) — store only, never logs.
CREATE TABLE message_sniff_headers (
  message_id INTEGER PRIMARY KEY,
  auto_submitted TEXT,
  list_id TEXT,
  list_unsubscribe TEXT,
  precedence TEXT,
  content_type TEXT,
  x_auto_flags INTEGER,
  return_path_local TEXT,
  from_local TEXT
);

-- message_embeddings: per-message embedding bookkeeping, the same law
-- as message_extractions — keyed on stable messages.message_id (never
-- mail_rowid), deliberately NO foreign key so rows survive mirror
-- rebuilds, and per-row embedding_version + model_hash enable
-- selective distrust on re-embed.
CREATE TABLE message_embeddings (
  message_id INTEGER PRIMARY KEY,
  embedding_version INTEGER NOT NULL,
  source_body_version INTEGER NOT NULL,
  model_hash TEXT NOT NULL,
  chunk_count INTEGER NOT NULL,
  updated_unix INTEGER NOT NULL
);

-- One row per embedded chunk. vec0 owns the rowid space (imported
-- messages carry negative message ids, which vec0 rowids cannot be),
-- so message_id and conversation_id ride as INTEGER metadata columns —
-- filterable inside KNN scans — and chunk_index as auxiliary payload.
-- Cosine distance: embeddings rank by direction, and the model's
-- magnitudes carry no meaning. The 384 must equal EMBEDDING_DIMS; a
-- drift rejects every insert, never an open-time check.
CREATE VIRTUAL TABLE message_vectors USING vec0(
  embedding float[384] distance_metric=cosine,
  message_id integer,
  conversation_id integer,
  +chunk_index integer
);

-- Occasion tags: the governed vocabulary naming recurring series
-- across years, attached to matters. MIXED law (see the wipe law on the
-- open reset path): rows
-- with origin/source 'user' are authored and survive every
-- derivation wipe; 'auto' rows are detector output re-derived under
-- the derivation.occasions stamp. No FKs, same convention as the
-- KB-adjacent tables.
CREATE TABLE occasion_tags (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  normalized_name TEXT NOT NULL,
  origin TEXT NOT NULL CHECK (origin IN ('user','auto')),
  created_at_unix_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_occasion_tags_normalized ON occasion_tags(normalized_name);

CREATE TABLE matter_occasion_tags (
  matter_entity_id INTEGER NOT NULL,
  occasion_tag_id INTEGER NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('user','auto')),
  PRIMARY KEY (matter_entity_id, occasion_tag_id)
);

-- Occasion suppressions: the authored delete markers keeping the
-- detector from re-minting a tag the user deleted. AUTHORED law (see
-- the wipe law on the open reset path): rows survive every derivation
-- wipe; only store_reset,
-- which deletes the database files wholesale, clears them.
CREATE TABLE occasion_suppressions (
  normalized_name TEXT PRIMARY KEY,
  created_at_unix_ms INTEGER NOT NULL
);

-- Occasion pair suppressions: the authored unassign markers keeping
-- the detector from re-attaching a pair the user removed. Keyed by
-- (matter, tag normalized name), not tag id — a derivation wipe
-- re-mints an auto series at a new id and the authored unassign must
-- keep holding. AUTHORED law (see the wipe law on the open reset
-- path): rows survive every
-- derivation wipe; only store_reset, which deletes the database
-- files wholesale, clears them. Assign deletes the pair's row by the
-- tag's current name — a fresh user attach outranks a past unassign.
CREATE TABLE occasion_pair_suppressions (
  matter_entity_id INTEGER NOT NULL,
  tag_normalized_name TEXT NOT NULL,
  created_at_unix_ms INTEGER NOT NULL,
  PRIMARY KEY(matter_entity_id, tag_normalized_name)
);

-- fact_matters resolves facts to matters LIVE through
-- matter_members — a view, never a stored link, so re-filing a
-- conversation cannot leave stale fact links.
CREATE VIEW fact_matters AS
  SELECT f.id AS fact_id, mm.matter_entity_id AS matter_entity_id
    FROM facts f
    JOIN matter_members mm ON mm.conversation_id = f.conversation_id;

-- The account registry: at most one active mbox import; the dialog
-- blocks until exactly one exists. Message counts are read live from
-- messages, never stored. active is a
-- 0/1 marker; the partial unique index is the db-level backstop to
-- the write path's check. The registry lives in this database, so a
-- store reset clears it — intended.
CREATE TABLE sources (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('mbox')),
  label TEXT NOT NULL,
  -- The mailbox owner's derived address; NULL keeps the label as the identity.
  address TEXT,
  active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0,1)),
  created_at_unix_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_sources_one_active ON sources(active) WHERE active = 1;

-- ask traces: one derived diagnosis row per GUI ask, keyed on the request id. No FK — message
-- ids are data (same convention as the KB-adjacent tables). Wiped with the store on a stamp
-- mismatch; never pruned and subject to no retention setting.
CREATE TABLE ask_traces (
    request_id INTEGER PRIMARY KEY,
    created_at_unix_ms INTEGER NOT NULL,
    question TEXT NOT NULL,
    lang TEXT,
    tool TEXT,
    outcome TEXT,
    router_json TEXT NOT NULL,
    candidates_json TEXT NOT NULL,
    empty_lanes_json TEXT NOT NULL,
    facts_json TEXT NOT NULL,
    dropped_rows INTEGER NOT NULL DEFAULT 0
);
"#;

// Filing-stage contract constants live beside the table that
// stores them. The stage (store::filing) owns the reads.
pub(crate) const FILING_VERSION: u64 = 1;
pub(crate) const FILING_ANCHOR_MS_KEY: &str = "filing_anchor_ms";
pub(crate) const FILING_CURSOR_KEY: &str = "filing_cursor";

// Embedding-stage contract constants; dims must match the bundled embedding model — a mismatch
// is an EMBEDDING_VERSION bump and re-embed sweep, never an open-time check.
pub(crate) const EMBEDDING_VERSION: i64 = 1;
pub(crate) const EMBEDDING_DIMS: usize = 384;

#[derive(Debug)]
pub(crate) enum OpenStoreError {
    Sqlite(rusqlite::Error),
    Io(io::Error),
}

impl From<rusqlite::Error> for OpenStoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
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
            Self::Io(e) => write!(f, "io: {e}"),
        }
    }
}

/// Open (creating if needed) the store; the stamp decides: a fresh file builds the current
/// schema, a store stamped by another build is wiped and recreated, a matching stamp opens
/// as-is. The stamp is set inside the creation transaction, so a half-built file can never carry
/// it. WAL is persistent in the file header; the rest are per-connection.
pub(crate) fn open(path: &Path) -> Result<Connection, OpenStoreError> {
    // The vec0 module must exist before any connection opens — the schema creates a vec0 table,
    // and registration only reaches connections opened after it.
    crate::store::vec::ensure_vec0_registered();
    let mut conn = connect(path)?;
    let stamped: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if stamped != SCHEMA_VERSION {
        if stamped != 0 {
            eprintln!("[anymatter:store] schema version mismatch — store reset");
        }
        // The wipe law, for this wholesale reset and `store_reset` alike (both delete the database
        // files). DERIVED (job-recomputable): mailboxes, messages, conversations, conversation_members,
        // contacts, messages_fts, messages_fts_normalized, sync_state — imported rows survive every derivation wipe (no source to
        // re-derive). AUTHORED (only a wholesale reset deletes): user classifications +
        // classification_current pointers, user facts, meta. MIXED (documented, never wiped):
        // model/rules classifications and model facts — no re-derivation job exists, so deletion is
        // permanent; per-row prompt_version/model_id enables selective distrust; any future
        // re-derivation needs a user-wins source guard. Each layer repeats the law under its own
        // stamp in CREATE_SQL below.
        drop(conn);
        crate::store::reset_files(path)?;
        conn = connect(path)?;
        create_current_schema(&mut conn)?;
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    enforce_private(path)?;
    Ok(conn)
}

/// Pre-create 0600: a store holding message-derived PII must never exist group- or
/// world-readable, even briefly. FK enforcement stays OFF through schema creation; `open` turns
/// it ON afterwards.
fn connect(path: &Path) -> Result<Connection, OpenStoreError> {
    if !path.exists() {
        drop(std::fs::File::create(path)?);
        set_private(path)?;
    }
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    Ok(conn)
}

/// Build the full current schema in one transaction and stamp it; a crash mid-creation leaves a
/// file that fails the stamp check and wipes at the next open.
fn create_current_schema(conn: &mut Connection) -> Result<(), OpenStoreError> {
    let tx = conn.transaction()?;
    tx.execute_batch(CREATE_SQL)?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

/// Keep the database and its WAL/SHM siblings user-private; siblings may not exist yet (they
/// appear on first write), and SQLite copies the main file's permissions when it creates them.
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

    /// Open on a new path builds the complete current shape and carries the build's stamp; the
    /// CREATE text is fossil-free, and mailboxes.origin is NOT NULL with no default — every
    /// writer names 'import' explicitly.
    #[test]
    fn open_on_a_new_path_builds_the_current_shape_and_stamp() {
        let dir = scratch("schema");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        assert!(db.is_file());
        assert_eq!(user_version(&conn), SCHEMA_VERSION);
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
            "messages_fts_normalized",
            "meta",
            "facts",
            "message_extractions",
            "message_filings",
            "message_sniff_headers",
            "message_embeddings",
            "message_vectors",
            "entities",
            "persons",
            "shared_mailboxes",
            "organizations",
            "matters",
            "matter_status_events",
            "entity_aliases",
            "entity_events",
            "entity_id_assignments",
            "matter_members",
            "action_items",
            "person_sightings",
            "entity_links",
            "occasion_tags",
            "matter_occasion_tags",
            "occasion_suppressions",
            "occasion_pair_suppressions",
            "sources",
            "ask_traces",
        ] {
            assert_eq!(table_count(&conn, name), 1, "table {name}");
        }
        for name in [
            "messages_fts_ai",
            "messages_fts_ad",
            "messages_fts_au",
            "messages_fts_normalized_ai",
            "messages_fts_normalized_ad",
            "messages_fts_normalized_au",
        ] {
            assert_eq!(trigger_count(&conn, name), 1, "trigger {name}");
        }
        let views: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'view' AND name = 'fact_matters'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(views, 1, "the fact_matters view exists");

        let mailboxes_sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'mailboxes'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            mailboxes_sql.contains("origin TEXT NOT NULL"),
            "origin is NOT NULL: {mailboxes_sql}"
        );
        assert!(
            !mailboxes_sql.contains("DEFAULT"),
            "origin carries no default: {mailboxes_sql}"
        );

        let create_sqls: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert!(
            create_sqls
                .iter()
                .all(|sql| !sql.to_lowercase().contains("apple")),
            "no legacy origin marker in any CREATE text"
        );

        // Every final messages column lands and accepts a full row.
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox', 'import')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, recipients, body_text,
                                   body_state, body_version, sender_name, to_names,
                                   rfc_message_id, typed_facts_version)
             VALUES (10, 1, 1001, 'b@example.test', 'body', 'ready', 1, 'Sender Name',
                     'To Name', '<m@example.test>', 1)",
            [],
        )
        .unwrap();

        // The registry's one-active invariant holds at the db level.
        conn.execute(
            "INSERT INTO sources (kind, label, active, created_at_unix_ms)
             VALUES ('mbox', 'Archive.mbox', 1, 1)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES ('mbox', 'Letters.mbox', 1, 2)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES ('imap', 'Other', 1, 3)",
                [],
            )
            .is_err());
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

    /// A store stamped by a different build is wiped and recreated in BOTH directions — older
    /// and newer stamps alike reset — and the account registry clears with it, so the first-run
    /// dialog blocks again.
    #[test]
    fn schema_version_mismatch_wipes_and_recreates_the_store() {
        for stamped in [SCHEMA_VERSION + 1, SCHEMA_VERSION - 1] {
            let dir = scratch("mismatch-wipe");
            let db = dir.join("anymatter.db");
            {
                let conn = open(&db).unwrap();
                conn.execute(
                    "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
                     VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox', 'import')",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO messages (mail_rowid, mailbox_id, message_id)
                     VALUES (10, 1, 1001)",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                     VALUES ('mbox', 'Archive.mbox', 1, 1)",
                    [],
                )
                .unwrap();
                conn.execute("INSERT INTO meta (k, v) VALUES ('x', 'y')", [])
                    .unwrap();
                assert_eq!(table_count(&conn, "messages"), 1);
            }
            {
                let conn = Connection::open(&db).unwrap();
                conn.pragma_update(None, "user_version", stamped).unwrap();
            }

            let conn = open(&db).unwrap();
            assert_eq!(user_version(&conn), SCHEMA_VERSION);
            let rows = |table: &str| -> i64 {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                    .unwrap()
            };
            assert_eq!(rows("mailboxes"), 0, "mailboxes wiped");
            assert_eq!(rows("messages"), 0, "messages wiped");
            assert_eq!(rows("sources"), 0, "the registry clears with the store");
            assert_eq!(rows("meta"), 0, "meta wiped");
            for name in [
                "facts",
                "message_vectors",
                "entity_events",
                "occasion_tags",
                "messages_fts_normalized",
            ] {
                assert_eq!(table_count(&conn, name), 1, "table {name} rebuilt");
            }
            drop(conn);
            fs::remove_dir_all(&dir).unwrap();
        }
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
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, origin)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox', 'import')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, summary, sender, recipients,
                                   subject_normalized, body_text_normalized)
             VALUES (10, 1, 1001, 'quarterly fixture report', 'numbers only', 'a@example.test', 'b@example.test c@example.test',
                     'quarterly fixture report', 'numbers only')",
            [],
        )
        .unwrap();
        let match_count = |table: &str, term: &str| -> i64 {
            conn.query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE {table} MATCH ?1"),
                [term],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(match_count("messages_fts", "quarterly"), 1);
        assert_eq!(match_count("messages_fts", "\"c@example.test\""), 1);
        assert_eq!(match_count("messages_fts_normalized", "quarterly"), 1);
        assert_eq!(match_count("messages_fts_normalized", "numbers"), 1);
        conn.execute(
            "UPDATE messages SET summary = NULL, body_text = 'renamed body terms', body_text_normalized = 'renamed body terms'
             WHERE mail_rowid = 10",
            [],
        )
        .unwrap();
        assert_eq!(match_count("messages_fts", "numbers"), 0);
        assert_eq!(match_count("messages_fts", "renamed"), 1);
        assert_eq!(match_count("messages_fts_normalized", "numbers"), 0);
        assert_eq!(match_count("messages_fts_normalized", "renamed"), 1);
        conn.execute("DELETE FROM messages WHERE mail_rowid = 10", [])
            .unwrap();
        assert_eq!(match_count("messages_fts", "quarterly"), 0);
        assert_eq!(match_count("messages_fts", "\"c@example.test\""), 0);
        assert_eq!(match_count("messages_fts_normalized", "quarterly"), 0);
        assert_eq!(match_count("messages_fts_normalized", "renamed"), 0);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A store holding vector rows reopens through the ordinary funnel with no error — open
    /// never queries vec0 tables, so a matching-stamp open serves as-is.
    #[test]
    fn store_with_vectors_reopens_untouched() {
        let dir = scratch("vec-reopen");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        let vector: Vec<f32> = vec![0.25; EMBEDDING_DIMS];
        crate::store::vec::upsert_embeddings_for_message(
            &conn,
            1001,
            10,
            "model-hash",
            1,
            1,
            std::slice::from_ref(&vector),
        )
        .unwrap();
        drop(conn);

        let reopened = open(&db).unwrap();
        assert_eq!(user_version(&reopened), SCHEMA_VERSION);
        let hits = crate::store::vec::knn_search(&reopened, &vector, 1, None).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, 1001);
        drop(reopened);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn trace_row(request_id: i64, question: &str) -> crate::store::trace::AskTraceRow {
        crate::store::trace::AskTraceRow {
            request_id,
            created_at_unix_ms: 1_000,
            question: question.to_string(),
            lang: Some("en".to_string()),
            tool: Some("count_mail".to_string()),
            outcome: Some("answered".to_string()),
            router_json: "{}".to_string(),
            candidates_json: "{}".to_string(),
            empty_lanes_json: "{}".to_string(),
            facts_json: "{}".to_string(),
            dropped_rows: 0,
        }
    }

    #[test]
    fn ask_trace_rows_roundtrip_and_replace_by_request_id() {
        let dir = scratch("trace-roundtrip");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        crate::store::trace::insert_ask_trace(&conn, &trace_row(7, "first")).unwrap();
        crate::store::trace::insert_ask_trace(&conn, &trace_row(8, "kept")).unwrap();
        crate::store::trace::insert_ask_trace(&conn, &trace_row(7, "second")).unwrap();
        let (question, count): (String, i64) = conn
            .query_row(
                "SELECT question, (SELECT COUNT(*) FROM ask_traces) FROM ask_traces
                  WHERE request_id = 7",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(question, "second");
        assert_eq!(count, 2);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// An ordinary close+reopen keeps its stamp, so the trace rows survive it — only a stamp
    /// mismatch wipes them.
    #[test]
    fn ask_trace_rows_survive_an_ordinary_close_and_reopen() {
        let dir = scratch("trace-reopen");
        let db = dir.join("anymatter.db");
        let conn = open(&db).unwrap();
        crate::store::trace::insert_ask_trace(&conn, &trace_row(9, "why")).unwrap();
        drop(conn);
        let reopened = open(&db).unwrap();
        let count: i64 = reopened
            .query_row("SELECT COUNT(*) FROM ask_traces", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        drop(reopened);
        fs::remove_dir_all(&dir).unwrap();
    }
}
