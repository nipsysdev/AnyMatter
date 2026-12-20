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
/// `classification_current` pointers — one pointer per (message,
/// kind): the kind axis ('type' / 'gesture') keeps type tags and
/// gesture tags independent on the same message; `facts` rows
/// with source='user' (the temporal/polarity columns stay
/// nullable/defaulted — population is the KB projection's job);
/// `meta` (the mirror stamp + wipe bookkeeping). Off-DB authored
/// surface for completeness: the ingest consent flag file.
///
/// MIXED (documented, never wiped by derivation rebuilds):
/// `classifications` rows with source='model' or 'rules' — model
/// output and deterministic-rules output, derived-in-principle,
/// but no background job re-derives classifications so deletion
/// would be permanent; both kinds share the axis law and the
/// closed category vocabularies; per-row
/// prompt_version/model_id enable selective distrust; any future
/// re-derivation requires a user-wins source guard first. `facts`
/// rows with source='model' and `message_extractions` follow the
/// same law: no FK to the mirror so they survive wipes, per-row
/// extraction_version enables selective distrust, and re-extraction
/// supersedes displaced model rows without ever touching user rows.
/// `message_filings` follows the same law under `filing_version`.
///
/// The KB projection follows the same law under its own
/// `derivation.kb` stamp (a wipe records scope `kb`). DERIVED:
/// `entities`; `persons`; `shared_mailboxes`; `organizations`
/// (rows carry the org's registrable domain, UNIQUE across rows —
/// the deterministic mint's identity key, NULL only for rows
/// predating the domain column); `matters` — LEDGER-DERIVED: a matter exists iff its event history
/// says so (a matter_create, or any filing event naming it), and its
/// current-status column is the derived view of the last
/// `matter_status_events` row; `entity_aliases`; `matter_members`;
/// `person_sightings`; `entity_links`. Entity ids carry no
/// AUTOINCREMENT: the rebuild engine allocates them deterministically
/// so rebuilds stay byte-stable. AUTHORED: `entity_events` and
/// `matter_status_events` — the correction ledger; and
/// `entity_id_assignments` — the persistent address→entity-id map
/// the seed allocates from (first assignment is final; rows survive
/// every wipe so ledger ids keep binding the same addresses). Ids
/// inside these tables are data, not references, hence FK-free.
/// MIXED-AUTHORED:
/// `action_items` — model rows land once with provenance, user
/// flips status, nothing recomputes them. All KB tables are FK-free
/// on purpose: the store runs with FK ON, but the projection is
/// wiped wholesale by derivation wipes and cross-table FKs would add
/// cascade complexity for no integrity win. Writers enforce two
/// rules SQL cannot: an alias row carries at least one non-null
/// provenance column (source_rfc_message_id or source_fact_id), and
/// an action item's assignee is a person entity.
///
/// The occasions layer follows the same mixed law under its own
/// `derivation.occasions` stamp: `occasion_tags` rows with
/// origin='user' and `matter_occasion_tags` rows with source='user'
/// are authored and survive every derivation wipe; origin='auto'
/// tags and source='auto' assignments are version-stamped detector
/// output, re-derived over the matters after every KB rebuild. No
/// FKs — tag ids are data, not references, same as the ledger
/// tables. `occasion_suppressions` is AUTHORED outright: the delete
/// markers a user authored keep the detector from re-minting a
/// deleted tag, so only store_reset clears them (it deletes the
/// database files wholesale — no wipe list needed).
/// `occasion_pair_suppressions` follows the same AUTHORED law: the
/// unassign markers a user authored keep the detector from
/// re-attaching a removed pair. Rows key by (matter, tag normalized
/// name), so an authored unassign survives even a detector re-mint
/// of the same series at a fresh tag id; assign clears the pair's
/// row by the tag's current name (the user outranks a past
/// unassign).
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
    M::up(
        r#"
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

CREATE TABLE organizations (
  entity_id INTEGER PRIMARY KEY,
  display_name TEXT NOT NULL
);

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
  kind TEXT NOT NULL CHECK (kind IN ('merge','split','unlink','override','matter_file','matter_unfile','retire')),
  winner_entity_id INTEGER,
  loser_entity_id INTEGER,
  matter_entity_id INTEGER,
  conversation_id INTEGER,
  payload TEXT NOT NULL DEFAULT '{}',
  source TEXT NOT NULL CHECK (source IN ('user','model'))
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
"#,
    ),
    M::up(
        "
-- facts temporal/polarity extension: entity keying and validity
-- windows arrive NULL and polarity/temporal_status default for
-- existing rows; populating them is the KB projection's job.
ALTER TABLE facts ADD COLUMN entity_id INTEGER;
ALTER TABLE facts ADD COLUMN polarity TEXT NOT NULL DEFAULT 'positive'
  CHECK (polarity IN ('positive','negated'));
ALTER TABLE facts ADD COLUMN valid_from_unix_ms INTEGER;
ALTER TABLE facts ADD COLUMN valid_to_unix_ms INTEGER;
ALTER TABLE facts ADD COLUMN temporal_status TEXT NOT NULL DEFAULT 'unscoped'
  CHECK (temporal_status IN ('verbatim','rule_resolved','unscoped'));
CREATE INDEX idx_facts_entity_kind_status ON facts(entity_id, kind, status);
",
    ),
    M::up(
        "
-- Widen the ledger vocabulary with matter_create / matter_update. A
-- CHECK cannot be ALTERed, so entity_events is rebuilt table-wise;
-- every row survives and the AUTOINCREMENT cursor is carried forward
-- so ids that were used and deleted are never re-offered.
CREATE TABLE entity_events_v15 (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at_unix_ms INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('merge','split','unlink','override','matter_file','matter_unfile','retire','matter_create','matter_update')),
  winner_entity_id INTEGER,
  loser_entity_id INTEGER,
  matter_entity_id INTEGER,
  conversation_id INTEGER,
  payload TEXT NOT NULL DEFAULT '{}',
  source TEXT NOT NULL CHECK (source IN ('user','model'))
);
INSERT INTO entity_events_v15
  SELECT id, at_unix_ms, kind, winner_entity_id, loser_entity_id,
         matter_entity_id, conversation_id, payload, source
    FROM entity_events ORDER BY id;
INSERT INTO sqlite_sequence (name, seq)
  SELECT 'entity_events_v15', MAX(cursor) FROM (
    SELECT COALESCE(seq, 0) AS cursor FROM sqlite_sequence WHERE name = 'entity_events'
    UNION ALL
    SELECT COALESCE(MAX(id), 0) AS cursor FROM entity_events_v15
  )
  WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'entity_events_v15');
UPDATE sqlite_sequence SET seq = (
    SELECT MAX(cursor) FROM (
      SELECT COALESCE(seq, 0) AS cursor FROM sqlite_sequence WHERE name = 'entity_events'
      UNION ALL
      SELECT COALESCE(MAX(id), 0) AS cursor FROM entity_events_v15
    )
  )
  WHERE name = 'entity_events_v15';
DROP TABLE entity_events;
ALTER TABLE entity_events_v15 RENAME TO entity_events;
",
    ),
    M::up(
        "
-- Organizations gain their domain identity: the registrable domain
-- the deterministic mint resolved (eTLD+1, never freemail). Existing
-- rows arrive NULL — the mint repopulates them on the next rebuild.
-- UNIQUE admits many NULLs, so pre-mint rows coexist.
ALTER TABLE organizations ADD COLUMN domain TEXT;
CREATE UNIQUE INDEX idx_organizations_domain ON organizations(domain);
",
    ),
    M::up(
        "
-- Widen the ledger vocabulary with retype / org_pin. A CHECK cannot
-- be ALTERed, so entity_events is rebuilt table-wise again: every
-- row survives and the AUTOINCREMENT cursor is carried forward so
-- ids that were used and deleted are never re-offered (the same
-- carry the v15 rebuild uses).
CREATE TABLE entity_events_v17 (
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
INSERT INTO entity_events_v17
  SELECT id, at_unix_ms, kind, winner_entity_id, loser_entity_id,
         matter_entity_id, conversation_id, payload, source
    FROM entity_events ORDER BY id;
INSERT INTO sqlite_sequence (name, seq)
  SELECT 'entity_events_v17', MAX(cursor) FROM (
    SELECT COALESCE(seq, 0) AS cursor FROM sqlite_sequence WHERE name = 'entity_events'
    UNION ALL
    SELECT COALESCE(MAX(id), 0) AS cursor FROM entity_events_v17
  )
  WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'entity_events_v17');
UPDATE sqlite_sequence SET seq = (
    SELECT MAX(cursor) FROM (
      SELECT COALESCE(seq, 0) AS cursor FROM sqlite_sequence WHERE name = 'entity_events'
      UNION ALL
      SELECT COALESCE(MAX(id), 0) AS cursor FROM entity_events_v17
    )
  )
  WHERE name = 'entity_events_v17';
DROP TABLE entity_events;
ALTER TABLE entity_events_v17 RENAME TO entity_events;

-- The persistent address-id map: authored state the seed fills on
-- first observation and every wipe must spare, so entity ids stay
-- bound to their addresses across rebuilds.
CREATE TABLE entity_id_assignments (
  address TEXT PRIMARY KEY,
  entity_id INTEGER NOT NULL UNIQUE
);
",
    ),
    M::up(
        "
-- Expression index on the canonical sender form. It serves equality
-- lookups by address (the resolver's shape) and the senders rollup's
-- GROUP BY lower(sender); the seed's rebuild passes are set-based
-- single scans over the mirror and do not ride it — their win was
-- replacing the per-address query loop.
CREATE INDEX idx_messages_sender_lower ON messages(lower(sender));
",
    ),
    M::up(
        "
-- message_filings: per-message filing bookkeeping for the
-- incremental pipeline, mirroring message_extractions semantics —
-- keyed on the stable messages.message_id (never mail_rowid),
-- deliberately NO foreign key so decisions survive mirror rebuilds,
-- and per-row filing_version enables selective distrust on re-file.
-- matter_id is the filed matter (NULL until filed); fail_reason is a
-- fixed code string, never message-derived text.
CREATE TABLE message_filings (
  message_id INTEGER PRIMARY KEY,
  state TEXT NOT NULL CHECK (state IN ('pending','filed','terminal_failed')),
  filing_version INTEGER NOT NULL,
  fail_reason TEXT,
  matter_id INTEGER,
  updated_ms INTEGER NOT NULL
);
",
    ),
    M::up(
        "
-- message_sniff_headers: the human/automated sniff inputs captured
-- once at ingestion (mbox import at parse, Apple mirror during the
-- .emlx body pass), feeding the filing scheduler's lane hint. No FK —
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
",
    ),
    M::up(
        r#"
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
"#,
    ),
    M::up(
        "
-- The filing gate's third outcome: machine mail with no stated tie
-- to existing work, and human subject-less gestures, decide
-- tags_only instead of being force-filed into a matter. Same law as
-- the original table (stable message_id key, no FK, per-row
-- filing_version) — only the state CHECK gains the value. Rows carry
-- matter_id NULL by construction: no matter was chosen.
CREATE TABLE message_filings_v22 (
  message_id INTEGER PRIMARY KEY,
  state TEXT NOT NULL CHECK (state IN ('pending','filed','tags_only','terminal_failed')),
  filing_version INTEGER NOT NULL,
  fail_reason TEXT,
  matter_id INTEGER,
  updated_ms INTEGER NOT NULL
);
INSERT INTO message_filings_v22
  SELECT message_id, state, filing_version, fail_reason, matter_id, updated_ms FROM message_filings;
DROP TABLE message_filings;
ALTER TABLE message_filings_v22 RENAME TO message_filings;
",
    ),
    M::up(
        r#"
-- The ledger's kind axis and the rules source. classifications and
-- classification_current gain kind ('type' / 'gesture') with closed
-- vocabularies enforced at the write API, the pointer's primary key
-- becomes (message_id, kind) so each kind tracks independently, and
-- the source CHECK widens to admit 'rules' — deterministic rules sit
-- between user and model in precedence. CHECKs and the primary key
-- cannot be ALTERed, so both tables are rebuilt; every existing row
-- carries kind='type'. No FK to messages, same as before — user rows
-- must survive mirror rebuilds.
CREATE TABLE classifications_v23 (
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
INSERT INTO classifications_v23
  SELECT id, message_id, 'type', category, source, model_id,
         prompt_version, confidence, created_at_unix_ms
    FROM classifications ORDER BY id;
DROP TABLE classifications;
ALTER TABLE classifications_v23 RENAME TO classifications;
CREATE INDEX idx_classifications_message ON classifications(message_id);

CREATE TABLE classification_current_v23 (
  message_id INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('type','gesture')),
  category TEXT NOT NULL,
  source TEXT NOT NULL CHECK (source IN ('model','rules','user')),
  updated_at_unix_ms INTEGER NOT NULL,
  PRIMARY KEY (message_id, kind)
);
INSERT INTO classification_current_v23
  SELECT message_id, 'type', category, source, updated_at_unix_ms
    FROM classification_current;
DROP TABLE classification_current;
ALTER TABLE classification_current_v23 RENAME TO classification_current;
"#,
    ),
    M::up(
        r#"
-- Occasion tags: the governed vocabulary naming recurring series
-- across years, attached to matters. MIXED law (see header): rows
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
"#,
    ),
    M::up(
        r#"
-- Occasion suppressions: the authored delete markers keeping the
-- detector from re-minting a tag the user deleted. AUTHORED law (see
-- header): rows survive every derivation wipe; only store_reset,
-- which deletes the database files wholesale, clears them.
CREATE TABLE occasion_suppressions (
  normalized_name TEXT PRIMARY KEY,
  created_at_unix_ms INTEGER NOT NULL
);
"#,
    ),
    M::up(
        r#"
-- Occasion pair suppressions: the authored unassign markers keeping
-- the detector from re-attaching a pair the user removed. Keyed by
-- (matter, tag normalized name), not tag id — a derivation wipe
-- re-mints an auto series at a new id and the authored unassign must
-- keep holding. AUTHORED law (see header): rows survive every
-- derivation wipe; only store_reset, which deletes the database
-- files wholesale, clears them. Assign deletes the pair's row by the
-- tag's current name — a fresh user attach outranks a past unassign.
CREATE TABLE occasion_pair_suppressions (
  matter_entity_id INTEGER NOT NULL,
  tag_normalized_name TEXT NOT NULL,
  created_at_unix_ms INTEGER NOT NULL,
  PRIMARY KEY(matter_entity_id, tag_normalized_name)
);
"#,
    ),
    M::up(
        r#"
-- Typed facts: value_date carries the ISO date a deadline/promise
-- resolves to, value_number the canonical decimal text of an amount;
-- both NULL for text-only facts. typed_facts_version stamps the
-- per-message typed-facts sweep (same shape as body_version).
ALTER TABLE facts ADD COLUMN value_date TEXT;
ALTER TABLE facts ADD COLUMN value_number TEXT;
ALTER TABLE messages ADD COLUMN typed_facts_version INTEGER;
"#,
    ),
    M::up(
        r#"
-- Facts anchor to ONE conversation: the conversation of their
-- evidence message. Pre-existing rows backfill from the messages
-- ledger by the same stable message_id the evidence gate joins on;
-- rows with no message stay NULL. fact_matters resolves facts to
-- matters LIVE through matter_members — a view, never a stored link,
-- so re-filing a conversation cannot leave stale fact links. No FK —
-- facts survive mirror rebuilds, same convention as before.
ALTER TABLE facts ADD COLUMN conversation_id INTEGER;
CREATE VIEW fact_matters AS
  SELECT f.id AS fact_id, mm.matter_entity_id AS matter_entity_id
    FROM facts f
    JOIN matter_members mm ON mm.conversation_id = f.conversation_id;
UPDATE facts SET conversation_id = (
  SELECT m.conversation_id FROM messages m
   WHERE m.message_id = facts.message_id
   ORDER BY m.mail_rowid LIMIT 1
) WHERE message_id IS NOT NULL AND conversation_id IS NULL;
CREATE INDEX idx_facts_conversation ON facts(conversation_id);
CREATE INDEX idx_facts_kind_conversation ON facts(kind, conversation_id);
"#,
    ),
    M::up(
        r#"
-- The account registry: at most one active source (Apple Mail or one
-- mbox import); the dialog blocks until exactly one exists. Message
-- counts are read live from messages, never stored. active is a
-- 0/1 marker; the partial unique index is the db-level backstop to
-- the write path's check. The registry lives in this database, so a
-- store reset clears it — intended.
CREATE TABLE sources (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('apple','mbox')),
  label TEXT NOT NULL,
  active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0,1)),
  created_at_unix_ms INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_sources_one_active ON sources(active) WHERE active = 1;
"#,
    ),
    M::up(
        r#"
-- The mailbox owner's email address, derived from the imported file's
-- headers at import time. NULL keeps the label as the identity: the
-- store holds no Delivered-To copy, so nothing can backfill older
-- rows.
ALTER TABLE sources ADD COLUMN address TEXT;
"#,
    ),
];

pub(crate) const MIGRATIONS: Migrations = Migrations::from_slice(MIGRATION_ARRAY);

// Filing-stage contract constants live beside the v19 table that
// stores them; the stage (store::filing) owns the reads.
pub(crate) const FILING_VERSION: u64 = 1;
pub(crate) const FILING_ANCHOR_MS_KEY: &str = "filing_anchor_ms";
pub(crate) const FILING_CURSOR_KEY: &str = "filing_cursor";

// Embedding-stage contract constants; the seam (store::vec) and the
// embed sweep consume them. Dims must match the bundled embedding
// model — a mismatch is an EMBEDDING_VERSION bump and re-embed
// sweep, never an open-time check.
pub(crate) const EMBEDDING_VERSION: i64 = 1;
pub(crate) const EMBEDDING_DIMS: usize = 384;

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
    // The vec0 module must exist before any connection opens — the
    // v21 migration creates a vec0 table, and registration only
    // reaches connections opened after it.
    crate::store::vec::ensure_vec0_registered();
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

    use rusqlite::params;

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
            "matter_members",
            "action_items",
            "person_sightings",
            "entity_links",
            "occasion_tags",
            "matter_occasion_tags",
            "occasion_suppressions",
            "occasion_pair_suppressions",
            "sources",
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

    /// The sources migration applies on a database parked at the
    /// previous head without touching existing rows, and the partial
    /// unique index keeps the one-active invariant at the db level.
    #[test]
    fn sources_migration_applies_from_the_previous_head() {
        let dir = scratch("sources-migration");
        let db = dir.join("anymatter.db");
        {
            let mut conn = Connection::open(&db).unwrap();
            MIGRATIONS
                .to_version(&mut conn, MIGRATION_ARRAY.len() - 2)
                .unwrap();
            assert_eq!(table_count(&conn, "sources"), 0);
            conn.execute(
                "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
                 VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
                [],
            )
            .unwrap();
        }
        let conn = open(&db).unwrap();
        assert_eq!(table_count(&conn, "sources"), 1);
        let mailboxes: i64 = conn
            .query_row("SELECT COUNT(*) FROM mailboxes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mailboxes, 1);
        conn.execute(
            "INSERT INTO sources (kind, label, active, created_at_unix_ms)
             VALUES ('apple', 'Apple Mail', 1, 1)",
            [],
        )
        .unwrap();
        let second_active = conn.execute(
            "INSERT INTO sources (kind, label, active, created_at_unix_ms)
             VALUES ('mbox', 'Archive', 1, 2)",
            [],
        );
        assert!(second_active.is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The address migration applies on a database parked at the
    /// previous head without touching existing rows: the column
    /// arrives NULL, which is the label-fallback signal.
    #[test]
    fn address_migration_applies_from_the_previous_head() {
        let dir = scratch("address-migration");
        let db = dir.join("anymatter.db");
        {
            let mut conn = Connection::open(&db).unwrap();
            MIGRATIONS
                .to_version(&mut conn, MIGRATION_ARRAY.len() - 1)
                .unwrap();
            conn.execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES ('mbox', 'Archive.mbox', 1, 1)",
                [],
            )
            .unwrap();
        }
        let conn = open(&db).unwrap();
        let (label, address): (String, Option<String>) = conn
            .query_row(
                "SELECT label, address FROM sources WHERE active = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(label, "Archive.mbox");
        assert_eq!(address, None);
        drop(conn);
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
        assert_eq!(user_version(&conn), 30);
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

        MIGRATIONS.to_version(&mut conn, 17).unwrap();
        assert_eq!(user_version(&conn), 17);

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

    /// v9 adds the date_received index the ask recency reads order
    /// by: an upgraded store keeps its rows and the index arrives.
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

    fn columns_of(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }

    /// Seed a v12 store the way a pre-KB build left it: mirror rows,
    /// facts, classifications. Returns the connection at v12.
    fn v12_store_with_rows(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 12).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
             VALUES (10, 1, 1001, 'pre-kb row', 'a@example.test')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO facts
                (kind, subject, predicate, value, status, source,
                 extraction_version, created_at_unix_ms)
              VALUES ('topic', '1001', 'topic', 'legacy-topic', 'candidate', 'model', 1, 1)",
            [],
        )
        .unwrap();
        (conn, dir)
    }

    /// v13 adds the KB entity skeleton: every projection and ledger
    /// table arrives with its columns and CHECKs, existing rows stay,
    /// and the FTS triggers keep indexing through the upgrade.
    #[test]
    fn v12_upgrade_creates_kb_entity_skeleton() {
        let (mut conn, dir) = v12_store_with_rows("v12-upgrade-kb");
        MIGRATIONS.to_version(&mut conn, 13).unwrap();
        assert_eq!(user_version(&conn), 13);

        for table in [
            "entities",
            "persons",
            "shared_mailboxes",
            "organizations",
            "matters",
            "matter_status_events",
            "entity_aliases",
            "entity_events",
            "matter_members",
            "action_items",
            "person_sightings",
            "entity_links",
        ] {
            assert!(
                !columns_of(&conn, table).is_empty(),
                "table {table} exists with columns"
            );
        }
        assert_eq!(
            columns_of(&conn, "matters"),
            vec!["entity_id", "name", "summary", "status",]
        );
        assert_eq!(
            columns_of(&conn, "entity_events"),
            vec![
                "id",
                "at_unix_ms",
                "kind",
                "winner_entity_id",
                "loser_entity_id",
                "matter_entity_id",
                "conversation_id",
                "payload",
                "source",
            ]
        );

        // Rows land and read back through every CHECK-gated column.
        conn.execute(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
             VALUES (1, 'person', 1, 1), (5, 'matter', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO persons (entity_id, display_name, display_source)
             VALUES (1, 'Alice Martin', 'signature')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matters (entity_id, name, summary, status)
             VALUES (5, 'Estate transfer', '', 'active')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_status_events
                (matter_entity_id, from_status, to_status, at_unix_ms, source)
              VALUES (5, NULL, 'active', 1, 'model')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_aliases
                (entity_id, kind, value, source_rfc_message_id, rule, confidence, created_at_unix_ms)
              VALUES (1, 'address', 'alice@example.test', '<a@example.test>', 'from_header', 'exact', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_events (at_unix_ms, kind, winner_entity_id, loser_entity_id, source)
              VALUES (1, 'merge', 1, 2, 'user')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_members (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
              VALUES (5, 42, 'model', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO action_items
                (assignee_entity_id, matter_entity_id, description, status, source, created_at_unix_ms, updated_at_unix_ms)
              VALUES (1, 5, 'Send notary letter', 'open', 'model', 1, 1)",
            [],
        )
        .unwrap();
        // message_id may be negative (mbox imports) — sightings key on it.
        conn.execute(
            "INSERT INTO person_sightings (entity_id, message_id, direction, role, conversation_id, date_unix)
              VALUES (1, -7, 'in', 'from', 42, 1740000000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_links (from_entity_id, to_entity_id, relation, temporal_status, source, created_at_unix_ms)
              VALUES (1, 5, 'works_on', 'unscoped', 'model', 1)",
            [],
        )
        .unwrap();

        // CHECK constraints reject values outside every vocabulary.
        assert!(conn
            .execute(
                "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
                 VALUES (2, 'place', 1, 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO persons (entity_id, display_name, display_source)
                 VALUES (2, 'X', 'guessed')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO matters (entity_id, name, status) VALUES (6, 'X', 'dormant')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO matter_status_events (matter_entity_id, to_status, at_unix_ms, source)
                 VALUES (5, 'active', 1, 'bot')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO entity_aliases
                    (entity_id, kind, value, source_fact_id, rule, confidence, created_at_unix_ms)
                  VALUES (1, 'address', 'alice@example.test', 9, 'other_rule', 'weak', 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO entity_aliases
                    (entity_id, kind, value, source_rfc_message_id, rule, confidence, created_at_unix_ms)
                  VALUES (1, 'nickname', 'ali', '<a@example.test>', 'r', 'exact', 1)",
                [],
            )
            .is_err());
        // The UNIQUE(entity_id, kind, value, rule) dedupe key.
        assert!(conn
            .execute(
                "INSERT INTO entity_aliases
                    (entity_id, kind, value, source_fact_id, rule, confidence, created_at_unix_ms)
                  VALUES (1, 'address', 'alice@example.test', 9, 'from_header', 'strong', 2)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO entity_events (at_unix_ms, kind, source) VALUES (1, 'rename', 'user')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO matter_members (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
                  VALUES (5, 43, 'derived', 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO action_items
                    (assignee_entity_id, matter_entity_id, description, status, source,
                     created_at_unix_ms, updated_at_unix_ms)
                  VALUES (1, 5, 'X', 'archived', 'model', 1, 1)",
                [],
            )
            .is_err());
        // The matter link is required by the schema itself.
        assert!(conn
            .execute(
                "INSERT INTO action_items
                    (assignee_entity_id, description, status, source,
                     created_at_unix_ms, updated_at_unix_ms)
                  VALUES (1, 'X', 'open', 'model', 1, 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO person_sightings (entity_id, message_id, direction, role, date_unix)
                  VALUES (1, -8, 'sideways', 'from', 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO person_sightings (entity_id, message_id, direction, role, date_unix)
                  VALUES (1, -8, 'in', 'reply_to', 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO entity_links (from_entity_id, to_entity_id, relation, temporal_status, source, created_at_unix_ms)
                  VALUES (1, 5, 'works_on', 'timeless', 'model', 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO entity_links (from_entity_id, to_entity_id, relation, temporal_status, source, created_at_unix_ms)
                  VALUES (1, 5, 'works_on', 'unscoped', 'inferred', 1)",
                [],
            )
            .is_err());

        // Pre-KB rows and the FTS triggers survived the upgrade.
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM facts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let legacy: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH '\"pre-kb\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 1);
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject)
              VALUES (11, 1, 1002, 'post-kb subject')",
            [],
        )
        .unwrap();
        let fresh: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'post'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fresh, 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v14 extends facts with the KB temporal/polarity columns:
    /// existing rows upgrade safely to positive/unscoped with a NULL
    /// entity key and windows, new writes can populate them, and the
    /// (entity_id, kind, status) index arrives.
    #[test]
    fn v13_upgrade_adds_facts_temporal_columns() {
        let (mut conn, dir) = v12_store_with_rows("v13-upgrade-facts-temporal");
        MIGRATIONS.to_version(&mut conn, 13).unwrap();
        MIGRATIONS.to_version(&mut conn, 14).unwrap();
        assert_eq!(user_version(&conn), 14);

        let (entity_id, polarity, from, to, temporal): (
            Option<i64>,
            String,
            Option<i64>,
            Option<i64>,
            String,
        ) = conn
            .query_row(
                "SELECT entity_id, polarity, valid_from_unix_ms, valid_to_unix_ms, temporal_status
                    FROM facts WHERE value = 'legacy-topic'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!((entity_id, from, to), (None, None, None));
        assert_eq!(
            (polarity.as_str(), temporal.as_str()),
            ("positive", "unscoped")
        );

        conn.execute(
            "INSERT INTO facts
                (kind, subject, predicate, value, status, source, extraction_version,
                 created_at_unix_ms, entity_id, polarity, valid_from_unix_ms, valid_to_unix_ms, temporal_status)
              VALUES ('role', '1001', 'role', 'project-lead', 'candidate', 'model', 1, 2,
                      1, 'negated', 100, 200, 'verbatim')",
            [],
        )
        .unwrap();
        let (entity_id, polarity, temporal): (i64, String, String) = conn
            .query_row(
                "SELECT entity_id, polarity, temporal_status FROM facts WHERE value = 'project-lead'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(entity_id, 1);
        assert_eq!(
            (polarity.as_str(), temporal.as_str()),
            ("negated", "verbatim")
        );

        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                   WHERE type = 'index' AND name = 'idx_facts_entity_kind_status'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);

        assert!(conn
            .execute(
                "INSERT INTO facts
                    (kind, subject, predicate, value, status, source, extraction_version,
                     created_at_unix_ms, polarity)
                  VALUES ('k','s','p','v','candidate','model',1,1,'maybe')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO facts
                    (kind, subject, predicate, value, status, source, extraction_version,
                     created_at_unix_ms, temporal_status)
                  VALUES ('k','s','p','v','candidate','model',1,1,'approximate')",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "UPDATE facts SET temporal_status = 'forever' WHERE value = 'legacy-topic'",
                [],
            )
            .is_err());

        // FTS triggers still fire through the final version.
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject)
              VALUES (11, 1, 1002, 'temporal upgrade subject')",
            [],
        )
        .unwrap();
        let fresh: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'temporal'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fresh, 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v15 widens the ledger vocabulary: entity_events is rebuilt with
    /// matter_create/matter_update admitted, every row survives, and
    /// the AUTOINCREMENT cursor is carried forward so an id that was
    /// used and deleted is never re-offered.
    #[test]
    fn v14_upgrade_widens_entity_events_vocabulary() {
        let dir = scratch("v14-upgrade-ledger-vocabulary");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 14).unwrap();
        for (id, kind) in [(1, "merge"), (2, "matter_file"), (3, "retire")] {
            conn.execute(
                "INSERT INTO entity_events (id, at_unix_ms, kind, source)
                  VALUES (?1, ?2, ?3, 'user')",
                params![id, id * 100, kind],
            )
            .unwrap();
        }
        // The top event is deleted after its id bumped the cursor: a
        // faithful rebuild must keep allocating past it.
        conn.execute("DELETE FROM entity_events WHERE id = 3", [])
            .unwrap();
        let seq: i64 = conn
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'entity_events'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(seq, 3);

        MIGRATIONS.to_version(&mut conn, 15).unwrap();
        assert_eq!(user_version(&conn), 15);

        let kinds: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT kind FROM entity_events ORDER BY id")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(kinds, vec!["merge".to_string(), "matter_file".to_string()]);

        // The new vocabulary lands and the id sequence continued past
        // the pre-upgrade cursor.
        conn.execute(
            "INSERT INTO entity_events
                (at_unix_ms, kind, matter_entity_id, payload, source)
              VALUES (1, 'matter_create', 1099511627776, '{}', 'user')",
            [],
        )
        .unwrap();
        assert_eq!(
            conn.last_insert_rowid(),
            4,
            "no id reuse across the rebuild"
        );
        conn.execute(
            "INSERT INTO entity_events
                (at_unix_ms, kind, matter_entity_id, payload, source)
              VALUES (1, 'matter_update', 1099511627776, '{}', 'model')",
            [],
        )
        .unwrap();
        // Unknown kinds still reject through the wider CHECK.
        assert!(conn
            .execute(
                "INSERT INTO entity_events (at_unix_ms, kind, source)
                  VALUES (1, 'rename', 'user')",
                [],
            )
            .is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v16 gives organizations their domain identity: an upgraded
    /// store keeps its rows, which arrive with a NULL domain, the
    /// UNIQUE index arrives, and duplicate non-null domains reject
    /// while any number of NULLs coexist.
    #[test]
    fn v15_upgrade_adds_organization_domain_identity() {
        let dir = scratch("v15-upgrade-org-domain");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 15).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
             VALUES (10, 1, 1001, 'pre-domain row', 'a@example.test')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
              VALUES (7, 'organization', 1, 1), (8, 'organization', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO organizations (entity_id, display_name)
              VALUES (7, 'Legacy One'), (8, 'Legacy Two')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 16).unwrap();
        assert_eq!(user_version(&conn), 16);

        let domains: Vec<Option<String>> = {
            let mut stmt = conn
                .prepare("SELECT domain FROM organizations ORDER BY entity_id")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(domains, vec![None, None], "legacy rows gain NULL domains");
        let names: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT display_name FROM organizations ORDER BY entity_id")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            names,
            vec!["Legacy One".to_string(), "Legacy Two".to_string()]
        );

        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                   WHERE type = 'index' AND name = 'idx_organizations_domain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);

        conn.execute(
            "UPDATE organizations SET domain = 'halcyon.com' WHERE entity_id = 7",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "UPDATE organizations SET domain = 'halcyon.com' WHERE entity_id = 8",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "UPDATE organizations SET domain = 'atelier.co.uk' WHERE entity_id = 8",
                [],
            )
            .is_ok());

        // The mirror row and the FTS trigger survived the upgrade.
        let legacy: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH '\"pre-domain\"'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 1);
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v17 widens the ledger vocabulary with retype / org_pin and
    /// adds the persistent address-id map: the ledger rebuild keeps
    /// every row and the AUTOINCREMENT cursor, the new kinds land,
    /// unknown kinds still reject, and the map enforces one id per
    /// address and one address per id.
    #[test]
    fn v16_upgrade_widens_vocabulary_and_adds_id_map() {
        let dir = scratch("v16-upgrade-ledger-and-id-map");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 16).unwrap();
        for (id, kind) in [(1, "merge"), (2, "matter_create"), (3, "retire")] {
            conn.execute(
                "INSERT INTO entity_events (id, at_unix_ms, kind, source)
                  VALUES (?1, ?2, ?3, 'user')",
                params![id, id * 100, kind],
            )
            .unwrap();
        }
        // The top event is deleted after its id bumped the cursor: a
        // faithful rebuild must keep allocating past it.
        conn.execute("DELETE FROM entity_events WHERE id = 3", [])
            .unwrap();

        MIGRATIONS.to_version(&mut conn, 17).unwrap();
        assert_eq!(user_version(&conn), 17);

        let kinds: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT kind FROM entity_events ORDER BY id")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            kinds,
            vec!["merge".to_string(), "matter_create".to_string()]
        );

        conn.execute(
            "INSERT INTO entity_events (at_unix_ms, kind, winner_entity_id, payload, source)
              VALUES (1, 'retype', 9, '{\"new_type\":\"person\"}', 'user')",
            [],
        )
        .unwrap();
        assert_eq!(
            conn.last_insert_rowid(),
            4,
            "no id reuse across the rebuild"
        );
        conn.execute(
            "INSERT INTO entity_events (at_unix_ms, kind, payload, source)
              VALUES (1, 'org_pin', '{\"domain\":\"halcyon.com\",\"action\":\"promote\"}', 'model')",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO entity_events (at_unix_ms, kind, source)
                  VALUES (1, 'rename', 'user')",
                [],
            )
            .is_err());

        let map_columns = columns_of(&conn, "entity_id_assignments");
        assert_eq!(map_columns, vec!["address", "entity_id"]);
        let map_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM entity_id_assignments", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(map_rows, 0, "the map starts empty; the seed fills it");
        conn.execute(
            "INSERT INTO entity_id_assignments (address, entity_id)
              VALUES ('a@example.test', 1)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO entity_id_assignments (address, entity_id)
                  VALUES ('b@example.test', 1)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO entity_id_assignments (address, entity_id)
                  VALUES ('a@example.test', 2)",
                [],
            )
            .is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v18 adds the lower(sender) expression index: an upgraded store
    /// keeps its rows, the index arrives, and the planner serves the
    /// shapes it exists for — equality lookups by canonical address
    /// (the resolver's probe) and the senders rollup's GROUP BY —
    /// from the index. The seed's set-based rebuild passes are single
    /// scans and do not depend on it.
    #[test]
    fn v17_upgrade_adds_sender_lower_index() {
        let dir = scratch("v17-upgrade-sender-index");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 17).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
              VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender)
              VALUES (10, 1, 1001, 'Alice@Example.Test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 18).unwrap();
        assert_eq!(user_version(&conn), 18);

        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                   WHERE type = 'index' AND name = 'idx_messages_sender_lower'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);
        let sender: String = conn
            .query_row(
                "SELECT sender FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sender, "Alice@Example.Test");
        let plan: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT lower(sender) FROM messages
                   WHERE lower(sender) = 'alice@example.test'",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("idx_messages_sender_lower"),
            "an equality lookup by canonical address rides the expression index: {plan}"
        );
        let rollup: String = conn
            .query_row(
                "EXPLAIN QUERY PLAN SELECT lower(sender), COUNT(*)
                   FROM messages
                  WHERE date_received > 0 AND deleted = 0
                    AND sender IS NOT NULL AND sender != ''
                  GROUP BY lower(sender)",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            rollup.contains("idx_messages_sender_lower"),
            "the senders rollup GROUP BY rides the expression index: {rollup}"
        );
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v19 adds the filing bookkeeping table: it mirrors
    /// message_extractions — keyed on the stable messages.message_id,
    /// no FK so decisions survive mirror rebuilds — arrives empty on
    /// upgrade (no data migration), accepts all three states, and
    /// rejects anything else through the CHECK.
    #[test]
    fn v18_upgrade_adds_message_filings() {
        let dir = scratch("v18-upgrade-filings");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 18).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
              VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
              VALUES (10, 1, 1001, 'pre-filing row', 'a@example.test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 19).unwrap();
        assert_eq!(user_version(&conn), 19);

        assert_eq!(
            columns_of(&conn, "message_filings"),
            vec![
                "message_id",
                "state",
                "filing_version",
                "fail_reason",
                "matter_id",
                "updated_ms",
            ]
        );
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM message_filings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0, "the table arrives empty; no data migration");

        conn.execute(
            "INSERT INTO message_filings (message_id, state, filing_version, updated_ms)
              VALUES (1001, 'pending', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_filings (message_id, state, filing_version, matter_id, updated_ms)
              VALUES (1002, 'filed', 1, 5, 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_filings
                (message_id, state, filing_version, fail_reason, updated_ms)
              VALUES (1003, 'terminal_failed', 1, 'parse', 3)",
            [],
        )
        .unwrap();
        // A second decision for the same message_id rejects through the
        // PRIMARY KEY — one row per message, updates land in place.
        assert!(conn
            .execute(
                "INSERT INTO message_filings (message_id, state, filing_version, updated_ms)
                  VALUES (1001, 'filed', 1, 4)",
                [],
            )
            .is_err());
        // States outside the vocabulary reject through the CHECK.
        for bad in ["extracted", "queued"] {
            assert!(conn
                .execute(
                    "INSERT INTO message_filings (message_id, state, filing_version, updated_ms)
                      VALUES (1004, ?1, 1, 4)",
                    [bad],
                )
                .is_err());
        }

        // The mirror row survived the upgrade untouched.
        let subject: String = conn
            .query_row(
                "SELECT subject FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(subject, "pre-filing row");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v20 adds the sniff-header capture table: it arrives empty on
    /// upgrade (rows are written only at ingestion), has no FK (the
    /// survival law message_filings follows), rejects a second row per
    /// message through the PRIMARY KEY (write-once), and accepts
    /// every shape the capture writes.
    #[test]
    fn v19_upgrade_adds_message_sniff_headers() {
        let dir = scratch("v19-upgrade-sniff");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 19).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
              VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
              VALUES (10, 1, 1001, 'pre-sniff row', 'a@example.test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 20).unwrap();
        assert_eq!(user_version(&conn), 20);

        assert_eq!(
            columns_of(&conn, "message_sniff_headers"),
            vec![
                "message_id",
                "auto_submitted",
                "list_id",
                "list_unsubscribe",
                "precedence",
                "content_type",
                "x_auto_flags",
                "return_path_local",
                "from_local",
            ]
        );
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM message_sniff_headers", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "the table arrives empty; no data migration");
        let fk_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('message_sniff_headers')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk_count, 0, "no FK — rows survive mirror rebuilds");

        conn.execute(
            "INSERT INTO message_sniff_headers
                (message_id, auto_submitted, precedence, content_type, x_auto_flags, from_local)
              VALUES (1001, 'auto-generated', 'bulk',
                      'multipart/report; report-type=delivery-status', 5, 'a')",
            [],
        )
        .unwrap();
        // Write-once: a second capture for the same message rejects
        // through the PRIMARY KEY instead of updating the row.
        assert!(conn
            .execute(
                "INSERT INTO message_sniff_headers (message_id, from_local) VALUES (1001, 'b')",
                [],
            )
            .is_err());
        let from_local: String = conn
            .query_row(
                "SELECT from_local FROM message_sniff_headers WHERE message_id = 1001",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(from_local, "a");

        // The mirror row survived the upgrade untouched.
        let subject: String = conn
            .query_row(
                "SELECT subject FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(subject, "pre-sniff row");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v21 adds the embedding tables: both arrive, the bookkeeping
    /// table has its columns, the vec0 table answers KNN on the same
    /// connection the migration ran in, and pre-existing mirror rows
    /// survive.
    #[test]
    fn v20_upgrade_adds_embedding_tables() {
        crate::store::vec::ensure_vec0_registered();
        let dir = scratch("v20-upgrade-embeddings");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 20).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
              VALUES (10, 1, 1001, 'pre-embedding row', 'a@example.test')",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 21).unwrap();
        assert_eq!(user_version(&conn), 21);

        assert_eq!(
            columns_of(&conn, "message_embeddings"),
            vec![
                "message_id",
                "embedding_version",
                "source_body_version",
                "model_hash",
                "chunk_count",
                "updated_unix",
            ]
        );
        let vector: Vec<f32> = vec![0.5; EMBEDDING_DIMS];
        crate::store::vec::upsert_embeddings_for_message(
            &conn,
            1001,
            10,
            "model-hash",
            1,
            1,
            &[vector],
        )
        .unwrap();
        let hits =
            crate::store::vec::knn_search(&conn, &vec![0.5; EMBEDDING_DIMS], 1, Some(10)).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, 1001);

        // The mirror row survived the upgrade untouched.
        let subject: String = conn
            .query_row(
                "SELECT subject FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(subject, "pre-embedding row");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A store holding vector rows reopens through the ordinary funnel
    /// with no error and its rows intact — open never queries vec0
    /// tables, so a same-version (or newer-build) open serves as-is.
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
        assert_eq!(user_version(&reopened), 30);
        let hits = crate::store::vec::knn_search(&reopened, &vector, 1, None).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, 1001);
        drop(reopened);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn v22_upgrade_adds_tags_only_state_and_preserves_rows() {
        crate::store::vec::ensure_vec0_registered();
        let dir = scratch("v22-upgrade-tags-only");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 21).unwrap();

        // Pre-gate decisions across every existing state, plus an
        // older-version row (a decision from before the current
        // filing_version) — the rebuild must carry all of them over
        // verbatim.
        conn.execute(
            "INSERT INTO message_filings
                 (message_id, state, filing_version, fail_reason, matter_id, updated_ms)
             VALUES (10, 'filed', 1, NULL, 77, 100),
                    (11, 'terminal_failed', 1, 'parse', NULL, 200),
                    (12, 'pending', 1, NULL, NULL, 300),
                    (13, 'filed', 0, NULL, 55, 50)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 22).unwrap();
        assert_eq!(user_version(&conn), 22);

        let rows: Vec<(i64, String, Option<String>, Option<i64>)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT message_id, state, fail_reason, matter_id
                       FROM message_filings ORDER BY message_id",
                )
                .unwrap();
            let mapped = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            rows,
            vec![
                (10, "filed".to_string(), None, Some(77)),
                (
                    11,
                    "terminal_failed".to_string(),
                    Some("parse".to_string()),
                    None
                ),
                (12, "pending".to_string(), None, None),
                (13, "filed".to_string(), None, Some(55)),
            ],
            "the table rebuild preserves every pre-upgrade row, older versions included"
        );

        // The widened CHECK accepts the gate's new state through the
        // migrated table, and the primary key survived the rebuild.
        conn.execute(
            "INSERT INTO message_filings
                 (message_id, state, filing_version, fail_reason, matter_id, updated_ms)
             VALUES (20, 'tags_only', 1, NULL, NULL, 400)",
            [],
        )
        .unwrap();
        let state: String = conn
            .query_row(
                "SELECT state FROM message_filings WHERE message_id = 20",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "tags_only");
        assert!(conn
            .execute(
                "INSERT INTO message_filings
                     (message_id, state, filing_version, updated_ms)
                  VALUES (20, 'filed', 1, 500)",
                [],
            )
            .is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v23 adds the ledger kind axis and the rules source: both
    /// classification tables are rebuilt with a kind column (existing
    /// rows carry 'type'), the pointer primary key becomes
    /// (message_id, kind) so a type and a gesture coexist on one
    /// message, and the widened CHECKs admit 'rules' while rejecting
    /// everything outside the vocabularies.
    #[test]
    fn v23_upgrade_adds_kind_axis_and_rules_source() {
        let dir = scratch("v23-upgrade-kind-axis");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 22).unwrap();

        // A legacy ledger exactly as a pre-v23 build left it.
        conn.execute(
            "INSERT INTO classifications
                 (id, message_id, category, source, model_id, prompt_version,
                  confidence, created_at_unix_ms)
              VALUES (1, 1001, 'receipt', 'model', 'gemma', 'v1', 0.8, 100),
                     (2, 1001, 'personal', 'user', NULL, NULL, NULL, 200)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO classification_current
                  (message_id, category, source, updated_at_unix_ms)
              VALUES (1001, 'personal', 'user', 200)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 23).unwrap();
        assert_eq!(user_version(&conn), 23);

        // Every history row survives, stamped kind='type'.
        let rows: Vec<(i64, String, String, String)> = {
            let mut stmt = conn
                .prepare(
                    "SELECT id, kind, category, source
                       FROM classifications ORDER BY id",
                )
                .unwrap();
            let mapped = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .unwrap();
            mapped.collect::<Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(
            rows,
            vec![
                (
                    1,
                    "type".to_string(),
                    "receipt".to_string(),
                    "model".to_string()
                ),
                (
                    2,
                    "type".to_string(),
                    "personal".to_string(),
                    "user".to_string()
                ),
            ]
        );
        let pointer: (String, String, String) = conn
            .query_row(
                "SELECT kind, category, source FROM classification_current",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            pointer,
            (
                "type".to_string(),
                "personal".to_string(),
                "user".to_string()
            )
        );

        // The message_id index was recreated with the table.
        let index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                   WHERE type = 'index' AND name = 'idx_classifications_message'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index, 1);

        // A gesture pointer lands beside the type pointer on the same
        // message — the composite primary key admits both.
        conn.execute(
            "INSERT INTO classification_current
                  (message_id, kind, category, source, updated_at_unix_ms)
              VALUES (1001, 'gesture', 'thank-you', 'rules', 300)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO classification_current
                      (message_id, kind, category, source, updated_at_unix_ms)
                  VALUES (1001, 'type', 'newsletter', 'model', 400)",
                [],
            )
            .is_err());
        // The widened CHECKs: 'rules' lands, strangers reject.
        conn.execute(
            "INSERT INTO classifications
                  (message_id, kind, category, source, created_at_unix_ms)
              VALUES (1001, 'gesture', 'well-wishes', 'rules', 400)",
            [],
        )
        .unwrap();
        for bad in [
            "INSERT INTO classifications
                        (message_id, kind, category, source, created_at_unix_ms)
                      VALUES (1001, 'tone', 'thank-you', 'rules', 1)",
            "INSERT INTO classifications
                        (message_id, kind, category, source, created_at_unix_ms)
                      VALUES (1001, 'type', 'receipt', 'bot', 1)",
            "INSERT INTO classification_current
                        (message_id, kind, category, source, updated_at_unix_ms)
                      VALUES (1002, 'gesture', 'thank-you', 'sync', 1)",
        ] {
            assert!(conn.execute(bad, []).is_err(), "rejected: {bad}");
        }
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v24 adds the occasion-tag vocabulary tables: both arrive with
    /// their columns, the UNIQUE normalized twin rejects a second tag
    /// of the same normalized form, the composite PK rejects a
    /// duplicate assignment, and the origin/source CHECKs enforce the
    /// user/auto vocabulary. No FKs — user rows must survive
    /// derivation wipes.
    #[test]
    fn v24_upgrade_adds_occasion_tag_tables() {
        let dir = scratch("v24-upgrade-occasions");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 23).unwrap();
        MIGRATIONS.to_version(&mut conn, 24).unwrap();
        assert_eq!(user_version(&conn), 24);

        assert_eq!(
            columns_of(&conn, "occasion_tags"),
            vec![
                "id",
                "name",
                "normalized_name",
                "origin",
                "created_at_unix_ms",
            ]
        );
        assert_eq!(
            columns_of(&conn, "matter_occasion_tags"),
            vec!["matter_entity_id", "occasion_tag_id", "source"]
        );
        for table in ["occasion_tags", "matter_occasion_tags"] {
            let fk_count: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM pragma_foreign_key_list('{table}')"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fk_count, 0, "no FK on {table}");
        }

        conn.execute(
            "INSERT INTO occasion_tags (id, name, normalized_name, origin, created_at_unix_ms)
              VALUES (1, 'Annual report', 'annual report', 'user', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_occasion_tags (matter_entity_id, occasion_tag_id, source)
              VALUES (9001, 1, 'user')",
            [],
        )
        .unwrap();
        // The normalized twin rejects regardless of display form.
        assert!(conn
            .execute(
                "INSERT INTO occasion_tags (name, normalized_name, origin, created_at_unix_ms)
                  VALUES ('ANNUEL rapport', 'annual report', 'auto', 2)",
                [],
            )
            .is_err());
        // Origin/source vocabularies are closed.
        assert!(conn
            .execute(
                "INSERT INTO occasion_tags (name, normalized_name, origin, created_at_unix_ms)
                  VALUES ('Other', 'other', 'model', 2)",
                [],
            )
            .is_err());
        assert!(conn
            .execute(
                "INSERT INTO matter_occasion_tags (matter_entity_id, occasion_tag_id, source)
                  VALUES (9002, 1, 'rules')",
                [],
            )
            .is_err());
        // One assignment per (matter, tag).
        assert!(conn
            .execute(
                "INSERT INTO matter_occasion_tags (matter_entity_id, occasion_tag_id, source)
                   VALUES (9001, 1, 'auto')",
                [],
            )
            .is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v25 adds the authored suppression table: it arrives with its
    /// columns, admits one row per normalized name through the
    /// PRIMARY KEY, and carries no FK (rows survive derivation wipes).
    #[test]
    fn v25_upgrade_adds_occasion_suppressions() {
        let dir = scratch("v25-upgrade-suppressions");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 24).unwrap();
        MIGRATIONS.to_version(&mut conn, 25).unwrap();
        assert_eq!(user_version(&conn), 25);

        assert_eq!(
            columns_of(&conn, "occasion_suppressions"),
            vec!["normalized_name", "created_at_unix_ms"]
        );
        let fk_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('occasion_suppressions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk_count, 0, "no FK — rows survive derivation wipes");

        conn.execute(
            "INSERT INTO occasion_suppressions (normalized_name, created_at_unix_ms)
              VALUES ('annual report', 1)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO occasion_suppressions (normalized_name, created_at_unix_ms)
                   VALUES ('annual report', 2)",
                [],
            )
            .is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v26 adds the authored pair-suppression table: it arrives with
    /// its columns, admits one row per (matter, tag name) pair
    /// through the PRIMARY KEY, and carries no FK (rows survive
    /// derivation wipes).
    #[test]
    fn v26_upgrade_adds_occasion_pair_suppressions() {
        let dir = scratch("v26-upgrade-pair-suppressions");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 25).unwrap();
        MIGRATIONS.to_version(&mut conn, 26).unwrap();
        assert_eq!(user_version(&conn), 26);

        assert_eq!(
            columns_of(&conn, "occasion_pair_suppressions"),
            vec![
                "matter_entity_id",
                "tag_normalized_name",
                "created_at_unix_ms",
            ]
        );
        let fk_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('occasion_pair_suppressions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fk_count, 0, "no FK — rows survive derivation wipes");

        conn.execute(
            "INSERT INTO occasion_pair_suppressions
                (matter_entity_id, tag_normalized_name, created_at_unix_ms)
              VALUES (9001, 'annual report', 1)",
            [],
        )
        .unwrap();
        // The same matter under a different tag name is a distinct
        // pair; the same (matter, name) pair admits one row.
        conn.execute(
            "INSERT INTO occasion_pair_suppressions
                (matter_entity_id, tag_normalized_name, created_at_unix_ms)
              VALUES (9001, 'estate transfer', 1)",
            [],
        )
        .unwrap();
        assert!(conn
            .execute(
                "INSERT INTO occasion_pair_suppressions
                    (matter_entity_id, tag_normalized_name, created_at_unix_ms)
                   VALUES (9001, 'annual report', 2)",
                [],
            )
            .is_err());
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v27 adds the typed-fact columns: facts gains value_date and
    /// value_number (NULL on pre-existing rows), messages gains
    /// typed_facts_version, and both pre-upgrade rows survive the
    /// ALTERs untouched.
    #[test]
    fn v27_upgrade_adds_typed_fact_columns() {
        let dir = scratch("v27-upgrade-typed-facts");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 26).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
              VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender)
              VALUES (10, 1, 1001, 'typed facts row', 'a@example.test')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                extraction_version, created_at_unix_ms)
              VALUES ('role', 'alice@example.test', 'project_role', 'lead',
                      'auto_accepted', 'model', 0, 1)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 27).unwrap();
        assert_eq!(user_version(&conn), 27);

        let facts_columns = columns_of(&conn, "facts");
        let trailing: Vec<String> = facts_columns[facts_columns.len() - 2..].to_vec();
        assert_eq!(trailing, vec!["value_date", "value_number"]);
        assert_eq!(
            columns_of(&conn, "messages").last(),
            Some(&"typed_facts_version".to_string())
        );

        let (value_date, value_number): (Option<String>, Option<String>) = conn
            .query_row(
                "SELECT value_date, value_number FROM facts WHERE kind = 'role'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(value_date, None);
        assert_eq!(value_number, None);
        let typed_facts_version: Option<i64> = conn
            .query_row(
                "SELECT typed_facts_version FROM messages WHERE mail_rowid = 10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(typed_facts_version, None);

        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                extraction_version, created_at_unix_ms,
                                value_date, value_number)
              VALUES ('deadline', 'alice@example.test', 'report_delivery', '8 May 2026',
                      'auto_accepted', 'model', 0, 2, '2026-05-08', '1840.00')",
            [],
        )
        .unwrap();
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// v28 gives facts their conversation anchor: pre-upgrade rows
    /// backfill from their evidence message's conversation, message-
    /// less rows stay NULL, the live fact_matters view resolves facts
    /// to matters through matter_members, and both lookup indexes
    /// exist. A message_id appearing in two conversations backfills
    /// deterministically from the lowest mail_rowid row — the same
    /// ORDER BY the forward-write stamp applies.
    #[test]
    fn v28_upgrade_backfills_conversations_and_creates_fact_matters_view() {
        let dir = scratch("v28-upgrade-conversation-facts");
        let db = dir.join("anymatter.db");
        let mut conn = Connection::open(&db).unwrap();
        MIGRATIONS.to_version(&mut conn, 27).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
              VALUES (1, 'imap://fixture/INBOX', 'acct-uuid', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender,
                                   conversation_id)
              VALUES (10, 1, 1001, 'upgrade row', 'a@example.test', 500)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender,
                                   conversation_id)
              VALUES (11, 1, 1002, 'second thread', 'a@example.test', 501)",
            [],
        )
        .unwrap();
        // The same message_id in two conversations, the lower
        // mail_rowid row inserted LAST — the pick must follow
        // mail_rowid, not insertion order.
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender,
                                   conversation_id)
              VALUES (12, 1, 1003, 'duplicate first seen', 'a@example.test', 502)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (mail_rowid, mailbox_id, message_id, subject, sender,
                                   conversation_id)
              VALUES (4, 1, 1003, 'duplicate second copy', 'a@example.test', 503)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                extraction_version, message_id, created_at_unix_ms)
              VALUES ('role', 'alice@example.test', 'project_role', 'lead',
                      'auto_accepted', 'model', 0, 1001, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                extraction_version, message_id, created_at_unix_ms)
              VALUES ('role', 'bob@example.test', 'project_role', 'reviewer',
                      'auto_accepted', 'model', 0, 1002, 2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                extraction_version, message_id, created_at_unix_ms)
              VALUES ('role', 'carol@example.test', 'project_role', 'signer',
                      'auto_accepted', 'model', 0, 1003, 4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                extraction_version, message_id, created_at_unix_ms)
              VALUES ('topic', 'devnull@example.test', 'topic', 'general',
                      'auto_accepted', 'model', 0, NULL, 3)",
            [],
        )
        .unwrap();

        MIGRATIONS.to_version(&mut conn, 28).unwrap();
        assert_eq!(user_version(&conn), 28);
        assert_eq!(
            columns_of(&conn, "facts").last(),
            Some(&"conversation_id".to_string())
        );
        for name in ["idx_facts_conversation", "idx_facts_kind_conversation"] {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    [name],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "index {name}");
        }

        let stamped: Vec<(i64, Option<i64>)> = conn
            .prepare("SELECT id, conversation_id FROM facts ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            stamped,
            vec![(1, Some(500)), (2, Some(501)), (3, Some(503)), (4, None)],
            "pre-upgrade rows backfill from the evidence message; a duplicated \
             message_id picks the lowest-mail_rowid conversation (503, rowid 4); \
             message-less rows stay NULL"
        );

        conn.execute(
            "INSERT INTO matter_members (matter_entity_id, conversation_id, provenance,
                                         first_seen_unix_ms)
              VALUES (9001, 500, 'user', 1), (9002, 500, 'model', 1),
                     (9003, 501, 'user', 1)",
            [],
        )
        .unwrap();
        let view: Vec<(i64, i64)> = conn
            .prepare(
                "SELECT fact_id, matter_entity_id FROM fact_matters ORDER BY fact_id,
                      matter_entity_id",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            view,
            vec![(1, 9001), (1, 9002), (2, 9003)],
            "the view resolves facts to every matter of their conversation"
        );

        // The view is live: re-filing conversation 500 away from
        // matter 9001 drops that link with no rewrite of facts.
        conn.execute(
            "UPDATE matter_members SET conversation_id = 501 WHERE matter_entity_id = 9001",
            [],
        )
        .unwrap();
        let after_move: Vec<i64> = conn
            .prepare(
                "SELECT matter_entity_id FROM fact_matters WHERE fact_id = 1
                      ORDER BY matter_entity_id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(after_move, vec![9002], "no stale link after re-filing");
        drop(conn);
        fs::remove_dir_all(&dir).unwrap();
    }
}
