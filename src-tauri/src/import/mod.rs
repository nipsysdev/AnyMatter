//! mbox import provider: an mboxrd file becomes the same store rows
//! the Apple mirror writes, so downstream (extraction, ask, briefing)
//! cannot tell the rows apart. Threading is computed in-app at import
//! time; bodies are cleaned once, up front — imported rows are never
//! left `pending`, which the emlx backfill would claim and destroy.
//!
//! Id allocation is disjoint from Apple by construction: import
//! mail_rowids and message_ids are strictly negative and continue
//! downward (the mirror's watermark and sweeps operate on positive
//! ranges only), while conversation ids live in a reserved high band —
//! downstream code treats any id <= 0 as "unthreaded", so imports must
//! stay positive yet can never collide with Apple's sequential ids.
//!
//! PRIVACY: log lines carry counts and fixed codes only — never
//! message-derived text or file names.

mod mboxrd;
mod parse;
mod threading;

use std::fmt;
use std::path::Path;

use rusqlite::{params, Connection, Transaction};

use crate::body::clean_message_bytes;
use crate::store::body_sync::BODIES_DERIVATION_VERSION;
use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
use crate::store::{now_unix_ms, Store};
use mboxrd::read_mboxrd;
use parse::{parse_message, ParsedMessage};
use threading::{group_threads, ThreadMessage, Threads};

/// mbox files beyond this would spike memory several times their
/// size during parse and body cleaning — refused up front instead.
const MAX_MBOX_BYTES: usize = 256 * 1024 * 1024;

fn mbox_too_large(len: usize) -> bool {
    len > MAX_MBOX_BYTES
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportError {
    Read,
    TooLarge,
    LeadingGarbage,
    NoMessages,
    StoreInactive,
    Store,
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read => write!(f, "mbox file unreadable"),
            Self::TooLarge => write!(f, "mbox file too large"),
            Self::LeadingGarbage => write!(f, "mbox has content before the first From_ line"),
            Self::NoMessages => write!(f, "mbox contains no messages"),
            Self::StoreInactive => write!(f, "store inactive"),
            Self::Store => write!(f, "store write failed"),
        }
    }
}

impl std::error::Error for ImportError {}

/// Which mailbox role an import declares for its mailboxes row:
/// archive mail (the default, the historical behavior) or mail the
/// account owner sent. The kind is declared by the caller — never
/// sniffed from the file name — and `sent` activates the store's
/// sent-mail consumers (own-address derivation, greeting partners,
/// reply evidence, rollup exclusion).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MailboxKind {
    #[default]
    Archive,
    Sent,
}

impl MailboxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Sent => "sent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportReport {
    pub messages: u64,
    pub conversations: u64,
    pub bodies_ready: u64,
    pub bodies_unavailable: u64,
    pub mailbox_mail_rowid: i64,
}

pub fn import_mbox(
    store: &Store,
    mbox_path: &Path,
    kind: MailboxKind,
) -> Result<ImportReport, ImportError> {
    match std::fs::metadata(mbox_path) {
        Ok(metadata) if mbox_too_large(metadata.len() as usize) => {
            eprintln!("[anymatter:import] failed ({})", ImportError::TooLarge);
            return Err(ImportError::TooLarge);
        }
        Err(_) => {
            eprintln!("[anymatter:import] failed ({})", ImportError::Read);
            return Err(ImportError::Read);
        }
        Ok(_) => {}
    }
    let bytes = match std::fs::read(mbox_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("[anymatter:import] failed ({})", ImportError::Read);
            return Err(ImportError::Read);
        }
    };
    let stem = mbox_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    import_mbox_bytes(store, &bytes, &stem, kind)
}

pub(crate) fn import_mbox_bytes(
    store: &Store,
    bytes: &[u8],
    name: &str,
    kind: MailboxKind,
) -> Result<ImportReport, ImportError> {
    if mbox_too_large(bytes.len()) {
        eprintln!("[anymatter:import] failed ({})", ImportError::TooLarge);
        return Err(ImportError::TooLarge);
    }
    let messages = match read_mboxrd(bytes) {
        Ok(messages) => messages,
        Err(e) => {
            eprintln!("[anymatter:import] failed ({e})");
            return Err(e);
        }
    };
    if messages.is_empty() {
        eprintln!("[anymatter:import] failed ({})", ImportError::NoMessages);
        return Err(ImportError::NoMessages);
    }
    let parsed: Vec<ParsedMessage> = messages.iter().map(|m| parse_message(&m.bytes)).collect();
    let bodies: Vec<Option<String>> = messages
        .iter()
        .map(|m| clean_message_bytes(&m.bytes))
        .collect();
    let threading_input: Vec<ThreadMessage> = parsed.iter().map(|p| p.threading.clone()).collect();
    let threads = group_threads(&threading_input);

    if store.ensure_open(now_unix_ms()).is_err() {
        return Err(ImportError::StoreInactive);
    }
    let stem = sanitize_stem(name);
    let outcome =
        store.with_conn(|conn| write_import(conn, &stem, kind, &parsed, &bodies, &threads));
    let report = match outcome {
        Some(Ok(report)) => report,
        Some(Err(e)) => {
            eprintln!("[anymatter:import] failed ({e})");
            return Err(e);
        }
        None => return Err(ImportError::StoreInactive),
    };
    eprintln!(
        "[anymatter:import] mbox imported (messages={} conversations={} bodies_ready={} bodies_unavailable={})",
        report.messages,
        report.conversations,
        report.bodies_ready,
        report.bodies_unavailable
    );
    Ok(report)
}

/// Collapse a rusqlite failure to the fixed Store error, logging the
/// SQLite code only — error text can embed SQL and message-derived
/// values (PII bar).
fn store_err(e: rusqlite::Error) -> ImportError {
    let code = match e.sqlite_error_code() {
        Some(code) => format!("{code:?}"),
        None => "none".to_string(),
    };
    eprintln!("[anymatter:import] store error (code={code})");
    ImportError::Store
}

/// The id block one import allocates up front; every row id written
/// by the import derives from these four.
struct ImportIds {
    mailbox_rowid: i64,
    first_mail_rowid: i64,
    first_message_id: i64,
    first_conversation_id: i64,
}

impl ImportIds {
    fn allocate(tx: &Transaction) -> Result<Self, ImportError> {
        let next_id = |sql: &str| -> Result<i64, ImportError> {
            tx.query_row(sql, [], |r| r.get(0)).map_err(store_err)
        };
        // SAFETY: import mail_rowids/message_ids are strictly negative,
        // continuing downward — the Apple mirror's watermark and range
        // sweeps operate on positive ranges only, so these allocations
        // can never collide with or be swept by a sync. Conversation ids
        // are the opposite case: consumers treat id <= 0 as "unthreaded",
        // so imports allocate from a reserved high band, ascending from
        // IMPORT_CONVERSATION_BAND_BASE — ids Apple's sequential
        // assignments can never reach, and every band member satisfies
        // `>= base` by construction. Direction: mailbox, mail_rowid and
        // message_ids DESCEND from the new minimum; conversation ids
        // ASCEND from the band max.
        let mailbox_rowid = next_id(
            "SELECT COALESCE(MIN(CASE WHEN mail_rowid < 0 THEN mail_rowid END), 0) - 1 FROM mailboxes",
        )?;
        let first_mail_rowid = next_id(
            "SELECT COALESCE(MIN(CASE WHEN mail_rowid < 0 THEN mail_rowid END), 0) - 1 FROM messages",
        )?;
        let first_message_id = next_id(
            "SELECT COALESCE(MIN(CASE WHEN message_id < 0 THEN message_id END), 0) - 1 FROM messages",
        )?;
        let first_conversation_id = next_id(&format!(
            "SELECT COALESCE(MAX(CASE WHEN conversation_id >= {IMPORT_CONVERSATION_BAND_BASE} THEN conversation_id END), {}) + 1 FROM conversations",
            IMPORT_CONVERSATION_BAND_BASE - 1
        ))?;
        Ok(Self {
            mailbox_rowid,
            first_mail_rowid,
            first_message_id,
            first_conversation_id,
        })
    }

    fn conversation_id(&self, group: usize) -> i64 {
        self.first_conversation_id + group as i64
    }
}

/// The whole import lands in one transaction. Parse and body cleaning
/// happened before the store lock was taken; this closure only writes.
fn write_import(
    conn: &Connection,
    stem: &str,
    kind: MailboxKind,
    parsed: &[ParsedMessage],
    bodies: &[Option<String>],
    threads: &Threads,
) -> Result<ImportReport, ImportError> {
    let tx = conn.unchecked_transaction().map_err(store_err)?;
    let ids = ImportIds::allocate(&tx)?;

    tx.execute(
        "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, change_identifier, origin)
         VALUES (?1, ?2, 'mbox-import', ?3, ?4, NULL, 'import')",
        params![
            ids.mailbox_rowid,
            format!("mbox-import://{stem}"),
            stem,
            kind.as_str()
        ],
    )
    .map_err(store_err)?;

    {
        let mut insert_conversation = tx
            .prepare(
                "INSERT INTO conversations (conversation_id, message_count, last_date_sent)
                 VALUES (?1, ?2, ?3)",
            )
            .map_err(store_err)?;
        for (group_index, members) in threads.groups.iter().enumerate() {
            let last_date_sent = members.iter().filter_map(|&i| parsed[i].date_sent).max();
            insert_conversation
                .execute(params![
                    ids.conversation_id(group_index),
                    members.len() as i64,
                    last_date_sent
                ])
                .map_err(store_err)?;
        }
    }

    {
        let mut insert_message = tx
            .prepare(&format!(
                "INSERT INTO messages
                   (mail_rowid, mailbox_id, message_id, remote_id, subject, summary, sender,
                    recipients, sender_name, to_names, date_sent, date_received, read, flagged,
                    deleted, conversation_id, body_text, body_state, body_version,
                    rfc_message_id)
                  VALUES (?1, ?2, ?3, NULL, ?4, NULL, ?5, ?6, ?7, ?8, ?9, ?10, 0, 0, 0, ?11,
                          ?12, ?13, {BODIES_DERIVATION_VERSION}, ?14)"
            ))
            .map_err(store_err)?;
        let mut insert_member = tx
            .prepare(
                "INSERT INTO conversation_members (conversation_id, message_id, date_sent)
                 VALUES (?1, ?2, ?3)",
            )
            .map_err(store_err)?;
        for (i, row) in parsed.iter().enumerate() {
            let mail_rowid = ids.first_mail_rowid - i as i64;
            let message_id = ids.first_message_id - i as i64;
            let conversation_id = ids.conversation_id(threads.group_of[i]);
            let (body_text, body_state) = match bodies[i] {
                Some(ref text) => (Some(text.as_str()), "ready"),
                None => (None, "unavailable"),
            };
            // date_received mirrors date_sent — an mbox carries no
            // separate arrival time.
            let date = row.date_sent;
            insert_message
                .execute(params![
                    mail_rowid,
                    ids.mailbox_rowid,
                    message_id,
                    row.subject,
                    row.sender,
                    row.recipients,
                    row.sender_name,
                    row.to_names,
                    date,
                    date,
                    conversation_id,
                    body_text,
                    body_state,
                    row.threading.message_id.as_deref()
                ])
                .map_err(store_err)?;
            insert_member
                .execute(params![conversation_id, message_id, date])
                .map_err(store_err)?;
            // Sniff capture, write-once: an all-absent scan stays
            // unwritten so the loader's sender fallback stays live.
            if !row.sniff.is_absent() {
                row.sniff.write_once(&tx, message_id).map_err(store_err)?;
            }
        }
    }

    let last_mail_rowid = ids.first_mail_rowid - parsed.len() as i64 + 1;
    tx.execute(
        "INSERT INTO contacts (address, first_seen, last_seen, message_count)
         SELECT sender,
                COALESCE(MIN(date_received), 0),
                COALESCE(MAX(date_received), 0),
                COUNT(*)
         FROM messages
         WHERE mail_rowid >= ?1 AND mail_rowid <= ?2
           AND sender IS NOT NULL AND sender != ''
         GROUP BY sender
         ON CONFLICT(address) DO UPDATE SET
           last_seen = MAX(last_seen, excluded.last_seen),
           first_seen = MIN(first_seen, excluded.first_seen),
           message_count = message_count + excluded.message_count",
        params![last_mail_rowid, ids.first_mail_rowid],
    )
    .map_err(store_err)?;

    tx.commit().map_err(store_err)?;
    let bodies_ready = bodies.iter().filter(|body| body.is_some()).count() as u64;
    Ok(ImportReport {
        messages: parsed.len() as u64,
        conversations: threads.groups.len() as u64,
        bodies_ready,
        bodies_unavailable: bodies.len() as u64 - bodies_ready,
        mailbox_mail_rowid: ids.mailbox_rowid,
    })
}

/// Mailbox stem → URL-safe, stable identifier segment: keep ASCII
/// alphanumerics and `_`; collapse every other character run to a
/// single `-`; fall back to `mbox` when nothing survives.
fn sanitize_stem(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "mbox".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Canonical small mbox builders for tests across the crate. The
/// integration test in tests/cli_mcp.rs keeps its own copy (external
/// integration tests cannot see cfg(test) items); drift there must
/// mirror these bytes deliberately.
#[cfg(test)]
pub(crate) mod testdata {
    /// Root+reply thread plus one unthreaded newsletter; the root
    /// carries Cc and multiple To recipients.
    pub(crate) fn parity_mbox() -> Vec<u8> {
        "From ann@example.test Thu Feb 20 14:04:05 2025\n\
         From: Ann One <ann@example.test>\n\
         To: Ben Two <ben@example.test>, cid@example.test\n\
         Cc: Dee Three <dee@example.test>\n\
         Subject: Parity quarterly check\n\
         Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
         Message-ID: <root@example.test>\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         The quarterly xenonflax body.\n\
         \n\
         From bob@example.test Fri Feb 21 09:00:00 2025\n\
         From: bob@example.test\n\
         To: ann@example.test\n\
         Subject: Re: Parity quarterly check\n\
         Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
         Message-ID: <reply@example.test>\n\
         In-Reply-To: <root@example.test>\n\
         References: <root@example.test>\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         Reply body words.\n\
         \n\
         From news@example.test Sat Feb 22 10:00:00 2025\n\
         From: newsletter@example.test\n\
         Subject: Newsletter digest\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         Digest body prose.\n"
            .to_string()
            .into_bytes()
    }

    /// A two-message root+reply thread.
    pub(crate) fn two_message_mbox() -> Vec<u8> {
        "From ann@example.test Thu Feb 20 14:04:05 2025\n\
         From: Ann One <ann@example.test>\n\
         To: Ben Two <ben@example.test>\n\
         Subject: Root note\n\
         Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
         Message-ID: <root@example.test>\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         The root body words.\n\
         \n\
         From bob@example.test Fri Feb 21 09:00:00 2025\n\
         From: bob@example.test\n\
         To: ann@example.test\n\
         Subject: Re: Root note\n\
         Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
         Message-ID: <reply@example.test>\n\
         In-Reply-To: <root@example.test>\n\
         References: <root@example.test>\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         Reply body words.\n"
            .to_string()
            .into_bytes()
    }

    /// Root+reply thread plus one unthreaded digest message.
    pub(crate) fn three_message_mbox() -> Vec<u8> {
        "From ann@example.test Thu Feb 20 14:04:05 2025\n\
         From: ann@example.test\n\
         To: ben@example.test\n\
         Subject: Scope root\n\
         Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
         Message-ID: <root@example.test>\n\
         \n\
         Root body.\n\
         \n\
         From bob@example.test Fri Feb 21 09:00:00 2025\n\
         From: bob@example.test\n\
         Subject: Re: Scope root\n\
         Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
         Message-ID: <reply@example.test>\n\
         In-Reply-To: <root@example.test>\n\
         \n\
         Reply body.\n\
         \n\
         From news@example.test Sat Feb 22 10:00:00 2025\n\
         From: newsletter@example.test\n\
         Subject: Scope digest\n\
         \n\
         Digest body.\n"
            .to_string()
            .into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::testdata::{parity_mbox, two_message_mbox};
    use super::*;
    use crate::ingest::fixture;
    use crate::store::sync::{sync_tick, SyncTick};
    use crate::store::testutil::scratch;
    use std::path::PathBuf;

    const ROOT_DATE: i64 = 1_740_060_245;
    const REPLY_DATE: i64 = 1_740_128_400;

    fn store_with(tag: &str) -> (Store, PathBuf) {
        let dir = scratch(tag);
        (Store::new(dir.join("anymatter.db")), dir)
    }

    /// The claimable-exists shape from facts/extraction.rs: body-ready
    /// rows without a message_extractions decision.
    fn claimable_ready(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM messages m
              WHERE m.body_state = 'ready'
                AND NOT EXISTS (SELECT 1 FROM message_extractions me
                                 WHERE me.message_id = m.message_id)",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn fts_hits(store: &Store, term: &str) -> Vec<i64> {
        store
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("SELECT rowid FROM messages_fts WHERE messages_fts MATCH ?1")
                    .unwrap();
                let rows = stmt
                    .query_map([term], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<Vec<i64>, _>>()
                    .unwrap();
                rows
            })
            .unwrap()
    }

    #[test]
    fn import_writes_parity_rows() {
        let (store, dir) = store_with("parity");
        let report =
            import_mbox_bytes(&store, &parity_mbox(), "Parity Mail", MailboxKind::Archive).unwrap();

        assert_eq!(report.messages, 3);
        assert_eq!(report.conversations, 2);
        assert_eq!(report.bodies_ready, 3);
        assert_eq!(report.bodies_unavailable, 0);
        assert_eq!(report.mailbox_mail_rowid, -1);

        store
            .with_conn(|conn| {
                let mailbox: (String, String, String, Option<i64>, String) = conn
                    .query_row(
                        "SELECT url, account_uuid, kind, change_identifier, origin
                           FROM mailboxes WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .unwrap();
                assert_eq!(
                    mailbox,
                    (
                        "mbox-import://Parity-Mail".to_string(),
                        "mbox-import".to_string(),
                        "archive".to_string(),
                        None,
                        "import".to_string()
                    )
                );
                let path: String = conn
                    .query_row(
                        "SELECT path FROM mailboxes WHERE mail_rowid = -1",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(path, "Parity-Mail");

                let (subject, remote_id, sender): (Option<String>, Option<i64>, Option<String>) =
                    conn.query_row(
                        "SELECT subject, remote_id, sender
                           FROM messages WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!(subject.as_deref(), Some("Parity quarterly check"));
                assert_eq!(remote_id, None);
                assert_eq!(sender.as_deref(), Some("ann@example.test"));

                let (recipients, sender_name, to_names, summary): (
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                ) = conn
                    .query_row(
                        "SELECT recipients, sender_name, to_names, summary
                           FROM messages WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .unwrap();
                assert_eq!(
                    recipients.as_deref(),
                    Some("ben@example.test cid@example.test dee@example.test")
                );
                assert_eq!(sender_name.as_deref(), Some("Ann One"));
                assert_eq!(
                    to_names.as_deref(),
                    Some(r#"{"ben@example.test":"Ben Two","cid@example.test":null}"#)
                );
                assert_eq!(summary, None);

                let (date_sent, date_received, read, flagged, deleted): (
                    Option<i64>,
                    Option<i64>,
                    i64,
                    i64,
                    i64,
                ) = conn
                    .query_row(
                        "SELECT date_sent, date_received, read, flagged, deleted
                           FROM messages WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .unwrap();
                assert_eq!(date_sent, Some(ROOT_DATE));
                assert_eq!(date_received, Some(ROOT_DATE));
                assert_eq!((read, flagged, deleted), (0, 0, 0));

                let (conversation_id, version): (Option<i64>, i64) = conn
                    .query_row(
                        "SELECT conversation_id, body_version
                           FROM messages WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(conversation_id, Some(IMPORT_CONVERSATION_BAND_BASE));
                assert_eq!(version, BODIES_DERIVATION_VERSION as i64);

                let body: (String, String) = conn
                    .query_row(
                        "SELECT body_state, body_text FROM messages WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(body.0, "ready");
                assert!(body.1.contains("xenonflax"), "{}", body.1);

                let reply: (Option<String>, Option<String>, Option<String>, Option<i64>) = conn
                    .query_row(
                        "SELECT sender, sender_name, recipients, date_sent
                           FROM messages WHERE mail_rowid = -2",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .unwrap();
                assert_eq!(reply.0.as_deref(), Some("bob@example.test"));
                assert_eq!(reply.1, None);
                assert_eq!(reply.2.as_deref(), Some("ann@example.test"));
                assert_eq!(reply.3, Some(REPLY_DATE));

                let news: (Option<i64>, Option<i64>, Option<i64>) = conn
                    .query_row(
                        "SELECT date_sent, date_received, conversation_id
                           FROM messages WHERE mail_rowid = -3",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!((news.0, news.1), (None, None));
                assert_eq!(news.2, Some(IMPORT_CONVERSATION_BAND_BASE + 1));

                let rfc: Vec<Option<String>> = conn
                    .prepare("SELECT rfc_message_id FROM messages ORDER BY mail_rowid DESC")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    rfc,
                    vec![
                        Some("root@example.test".to_string()),
                        Some("reply@example.test".to_string()),
                        None
                    ]
                );
            })
            .unwrap();

        assert_eq!(fts_hits(&store, "xenonflax"), vec![-1]);
        assert_eq!(fts_hits(&store, "digest"), vec![-3]);
        assert_eq!(store.with_conn(claimable_ready).unwrap(), 3);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn conversations_and_members_roll_up() {
        let (store, dir) = store_with("rollup");
        import_mbox_bytes(&store, &parity_mbox(), "rollup", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let threads: Vec<(i64, i64, Option<i64>)> = conn
                    .prepare("SELECT conversation_id, message_count, last_date_sent FROM conversations ORDER BY conversation_id")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    threads,
                    vec![
                        (
                            IMPORT_CONVERSATION_BAND_BASE,
                            2,
                            Some(REPLY_DATE)
                        ),
                        (
                            IMPORT_CONVERSATION_BAND_BASE + 1,
                            1,
                            None
                        )
                    ]
                );

                let members: Vec<(i64, i64, Option<i64>)> = conn
                    .prepare(
                        "SELECT conversation_id, message_id, date_sent
                           FROM conversation_members
                          ORDER BY conversation_id, message_id",
                    )
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    members,
                    vec![
                        (IMPORT_CONVERSATION_BAND_BASE, -2, Some(REPLY_DATE)),
                        (IMPORT_CONVERSATION_BAND_BASE, -1, Some(ROOT_DATE)),
                        (IMPORT_CONVERSATION_BAND_BASE + 1, -3, None)
                    ]
                );
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn contacts_roll_up_scoped_to_import() {
        let (store, dir) = store_with("contacts");
        import_mbox_bytes(&store, &parity_mbox(), "contacts", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let contacts: Vec<(String, i64, i64, i64)> = conn
                    .prepare("SELECT address, first_seen, last_seen, message_count FROM contacts ORDER BY address")
                    .unwrap()
                    .query_map([], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    contacts,
                    vec![
                        ("ann@example.test".to_string(), ROOT_DATE, ROOT_DATE, 1),
                        ("bob@example.test".to_string(), REPLY_DATE, REPLY_DATE, 1),
                        ("newsletter@example.test".to_string(), 0, 0, 1)
                    ]
                );
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn imported_conversations_are_visible_to_thread_consumers() {
        let (store, dir) = store_with("consumer-visibility");
        import_mbox_bytes(
            &store,
            &parity_mbox(),
            "consumer-visibility",
            MailboxKind::Archive,
        )
        .unwrap();

        store
            .with_conn(|conn| {
                let unthreaded: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages
                          WHERE conversation_id IS NULL OR conversation_id <= 0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(unthreaded, 0);
                let visible: i64 = conn
                    .query_row(
                        "SELECT COUNT(DISTINCT conversation_id) FROM messages
                          WHERE deleted = 0
                            AND conversation_id IS NOT NULL
                            AND conversation_id > 0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(visible, 2);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_import_allocates_further_negative_ids() {
        let (store, dir) = store_with("twice");
        let first = import_mbox_bytes(&store, &parity_mbox(), "one", MailboxKind::Archive).unwrap();
        assert_eq!(first.mailbox_mail_rowid, -1);

        let second =
            import_mbox_bytes(&store, &parity_mbox(), "two", MailboxKind::Archive).unwrap();
        assert_eq!(second.mailbox_mail_rowid, -2);

        store
            .with_conn(|conn| {
                let rowids: Vec<i64> = conn
                    .prepare("SELECT mail_rowid FROM messages ORDER BY mail_rowid DESC")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(rowids, vec![-1, -2, -3, -4, -5, -6]);
                let (min_message_id, max_message_id): (i64, i64) = conn
                    .query_row(
                        "SELECT MIN(message_id), MAX(message_id) FROM messages",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert!(min_message_id <= -6);
                assert_eq!(max_message_id, -1);
                let conversations: i64 = conn
                    .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(conversations, 4);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn same_stem_twice_is_a_store_error() {
        let (store, dir) = store_with("collision");
        import_mbox_bytes(&store, &parity_mbox(), "dupe", MailboxKind::Archive).unwrap();
        assert_eq!(
            import_mbox_bytes(&store, &parity_mbox(), "dupe", MailboxKind::Archive),
            Err(ImportError::Store)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A sent-kind import declares `kind='sent'` on its mailbox row and
    /// nothing else changes: same url contract, same origin, same id
    /// allocation — the two-file corpus layout (corpus.mbox +
    /// sent.mbox) imports both as distinct stems.
    #[test]
    fn sent_kind_lands_in_a_sent_mailbox() {
        let (store, dir) = store_with("sent-kind");
        let archive =
            import_mbox_bytes(&store, &two_message_mbox(), "corpus", MailboxKind::Archive).unwrap();
        let sent = import_mbox_bytes(&store, &parity_mbox(), "sent", MailboxKind::Sent).unwrap();
        assert_eq!(archive.mailbox_mail_rowid, -1);
        assert_eq!(sent.mailbox_mail_rowid, -2);

        store
            .with_conn(|conn| {
                let mailboxes: Vec<(i64, String, String)> = conn
                    .prepare("SELECT mail_rowid, url, kind FROM mailboxes ORDER BY mail_rowid")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    mailboxes,
                    vec![
                        (-2, "mbox-import://sent".to_string(), "sent".to_string()),
                        (
                            -1,
                            "mbox-import://corpus".to_string(),
                            "archive".to_string()
                        ),
                    ]
                );
                let origins: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM mailboxes WHERE origin = 'import'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(origins, 2);
                let sent_message_rows: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE mailbox_id = -2",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(sent_message_rows, 3);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn table_counts(conn: &Connection) -> [i64; 5] {
        let mut counts = [0i64; 5];
        for (slot, table) in [
            "messages",
            "conversations",
            "conversation_members",
            "mailboxes",
            "contacts",
        ]
        .into_iter()
        .enumerate()
        {
            counts[slot] = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
        }
        counts
    }

    /// The whole import is one transaction: a mid-flow failure (the
    /// UNIQUE(url) mailbox collision) leaves zero partial rows.
    #[test]
    fn failed_import_leaves_store_unchanged() {
        let (store, dir) = store_with("atomic");
        import_mbox_bytes(&store, &parity_mbox(), "atomic", MailboxKind::Archive).unwrap();
        let before = store.with_conn(table_counts).unwrap();
        assert_eq!(
            import_mbox_bytes(&store, &parity_mbox(), "atomic", MailboxKind::Archive),
            Err(ImportError::Store)
        );
        assert_eq!(store.with_conn(table_counts).unwrap(), before);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_import_into_synced_store_descends_below_first() {
        let (store, dir) = store_with("synced-twice");
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));

        import_mbox_bytes(&store, &parity_mbox(), "one", MailboxKind::Archive).unwrap();
        let second =
            import_mbox_bytes(&store, &parity_mbox(), "two", MailboxKind::Archive).unwrap();
        assert_eq!(second.mailbox_mail_rowid, -2);

        store
            .with_conn(|conn| {
                let import_mailboxes: Vec<i64> = conn
                    .prepare(
                        "SELECT mail_rowid FROM mailboxes WHERE origin = 'import'
                          ORDER BY mail_rowid",
                    )
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(import_mailboxes, vec![-2, -1]);
                let second_rowids: Vec<i64> = conn
                    .prepare("SELECT mail_rowid FROM messages WHERE mailbox_id = -2")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(second_rowids, vec![-6, -5, -4]);
                let apple: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE mailbox_id > 0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(apple, 4);
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An import sender matching an Apple contact merges into it:
    /// counts accumulate and seen windows min/max across origins.
    #[test]
    fn import_sender_merges_into_existing_apple_contact() {
        let (store, dir) = store_with("contact-merge");
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));

        let mbox = b"From a@example.test Fri Feb 21 09:00:00 2025\n\
                     From: a@example.test\n\
                     To: x@example.test\n\
                     Subject: later reply\n\
                     Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
                     Message-ID: <later@example.test>\n\
                     \n\
                     Later body words.\n";
        import_mbox_bytes(&store, mbox, "merge", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let (first, last, count): (i64, i64, i64) = conn
                    .query_row(
                        "SELECT first_seen, last_seen, message_count
                           FROM contacts WHERE address = 'a@example.test'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!((first, last, count), (1_740_000_300, REPLY_DATE, 2));
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn crlf_mbox_imports() {
        let (store, dir) = store_with("crlf");
        let crlf: Vec<u8> = parity_mbox()
            .into_iter()
            .flat_map(|byte| {
                if byte == b'\n' {
                    vec![b'\r', b'\n']
                } else {
                    vec![byte]
                }
            })
            .collect();
        let report = import_mbox_bytes(&store, &crlf, "crlf", MailboxKind::Archive).unwrap();
        assert_eq!(report.messages, 3);
        assert_eq!(report.conversations, 2);
        assert_eq!(report.bodies_ready, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mbox_size_cap_decision_is_the_constant() {
        assert!(!mbox_too_large(MAX_MBOX_BYTES));
        assert!(mbox_too_large(MAX_MBOX_BYTES + 1));
    }

    #[test]
    fn oversized_mbox_is_refused_before_reading() {
        let (store, dir) = store_with("too-large");
        let path = dir.join("huge.mbox");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_MBOX_BYTES as u64 + 1).unwrap();
        drop(file);
        assert_eq!(
            import_mbox(&store, &path, MailboxKind::Archive),
            Err(ImportError::TooLarge)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unparseable_body_is_unavailable_and_not_claimable() {
        let (store, dir) = store_with("unavailable");
        let mbox = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
                     From: a@example.test\n\
                     Subject: headers only prose\n\
                     \n";
        let report = import_mbox_bytes(&store, mbox, "headers", MailboxKind::Archive).unwrap();
        assert_eq!(report.messages, 1);
        assert_eq!(report.bodies_ready, 0);
        assert_eq!(report.bodies_unavailable, 1);

        store
            .with_conn(|conn| {
                let (state, text, version): (String, Option<String>, Option<i64>) = conn
                    .query_row(
                        "SELECT body_state, body_text, body_version FROM messages",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!(state, "unavailable");
                assert_eq!(text, None);
                assert_eq!(version, Some(BODIES_DERIVATION_VERSION as i64));
                assert_eq!(claimable_ready(conn), 0);
            })
            .unwrap();
        assert!(fts_hits(&store, "xenonflax").is_empty());
        assert_eq!(fts_hits(&store, "headers").len(), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn imported_rows_survive_apple_sync_sweeps() {
        let (store, dir) = store_with("coexist");
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        assert_eq!(store.status().messages, 4);

        import_mbox_bytes(&store, &parity_mbox(), "coexist", MailboxKind::Archive).unwrap();

        for _ in 0..3 {
            assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));
        }

        store
            .with_conn(|conn| {
                let imported_mailboxes: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM mailboxes WHERE origin = 'import'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(imported_mailboxes, 1);
                let imported_messages: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE mailbox_id IN
                           (SELECT mail_rowid FROM mailboxes WHERE origin = 'import')",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(imported_messages, 3);
                let imported_ready: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages
                          WHERE mailbox_id IN
                            (SELECT mail_rowid FROM mailboxes WHERE origin = 'import')
                            AND body_state = 'ready'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(imported_ready, 3);
                let apple_messages: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM messages WHERE mailbox_id IN
                           (SELECT mail_rowid FROM mailboxes WHERE origin = 'apple')",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(apple_messages, 4);
                let conversations: i64 = conn
                    .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(conversations, 4);
            })
            .unwrap();
        assert_eq!(store.status().messages, 7);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn leading_garbage_empty_and_missing_file_are_errors() {
        let (store, dir) = store_with("errors");
        assert_eq!(
            import_mbox_bytes(
                &store,
                b"junk before any From_ line\n",
                "x",
                MailboxKind::Archive
            ),
            Err(ImportError::LeadingGarbage)
        );
        assert_eq!(
            import_mbox_bytes(&store, b"\n\n", "x", MailboxKind::Archive),
            Err(ImportError::NoMessages)
        );
        assert_eq!(
            import_mbox(&store, &dir.join("missing.mbox"), MailboxKind::Archive),
            Err(ImportError::Read)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unopenable_store_reports_inactive() {
        let dir = scratch("inactive");
        let store = Store::new(dir.join("no-such-dir").join("anymatter.db"));
        assert_eq!(
            import_mbox_bytes(&store, &parity_mbox(), "x", MailboxKind::Archive),
            Err(ImportError::StoreInactive)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sanitize_stem_shapes_urls() {
        assert_eq!(sanitize_stem("Parity Mail"), "Parity-Mail");
        assert_eq!(sanitize_stem("  "), "mbox");
        assert_eq!(sanitize_stem("---"), "mbox");
        assert_eq!(sanitize_stem("a--b!.mbox"), "a-b-mbox");
        assert_eq!(sanitize_stem("Inbox_2026"), "Inbox_2026");
        assert_eq!(sanitize_stem("Bä old"), "B-old");
    }

    /// The sniff capture rides the import: List-Unsubscribe /
    /// Auto-Submitted / Precedence headers land as one populated
    /// message_sniff_headers row per imported message, keyed on the
    /// import's negative message_id.
    #[test]
    fn import_captures_sniff_headers() {
        let (store, dir) = store_with("sniff");
        let mbox = b"From bounce.news.example.test Thu Feb 20 14:04:05 2025\n\
             From: Newsletter <No-Reply@News.example.test>\n\
             To: ann@example.test\n\
             Subject: Digest\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             Auto-Submitted: auto-generated\n\
             List-Id: <news.digest.example.test>\n\
             List-Unsubscribe: <https://news.example.test/unsub?u=1>\n\
             Precedence: bulk\n\
             Content-Type: text/plain; charset=utf-8\n\
             \n\
             Digest body words.\n";
        import_mbox_bytes(&store, mbox, "sniff", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                #[derive(Debug, PartialEq)]
                struct SniffRow {
                    auto: Option<String>,
                    list_id: Option<String>,
                    list_unsub: Option<String>,
                    precedence: Option<String>,
                    content_type: Option<String>,
                    from_local: Option<String>,
                }
                let row: SniffRow = conn
                    .query_row(
                        "SELECT s.auto_submitted, s.list_id, s.list_unsubscribe,
                                s.precedence, s.content_type, s.from_local
                           FROM message_sniff_headers s JOIN messages m
                             ON m.message_id = s.message_id
                          WHERE m.mail_rowid = -1",
                        [],
                        |r| {
                            Ok(SniffRow {
                                auto: r.get(0)?,
                                list_id: r.get(1)?,
                                list_unsub: r.get(2)?,
                                precedence: r.get(3)?,
                                content_type: r.get(4)?,
                                from_local: r.get(5)?,
                            })
                        },
                    )
                    .unwrap();
                assert_eq!(row.auto.as_deref(), Some("auto-generated"));
                assert_eq!(row.list_id.as_deref(), Some("<news.digest.example.test>"));
                assert_eq!(
                    row.list_unsub.as_deref(),
                    Some("<https://news.example.test/unsub?u=1>")
                );
                assert_eq!(row.precedence.as_deref(), Some("bulk"));
                assert_eq!(
                    row.content_type.as_deref(),
                    Some("text/plain; charset=utf-8")
                );
                assert_eq!(row.from_local.as_deref(), Some("no-reply"));
                let rows: i64 = conn
                    .query_row("SELECT COUNT(*) FROM message_sniff_headers", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(rows, 1);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn error_display_is_fixed_strings() {
        let all = [
            ImportError::Read,
            ImportError::TooLarge,
            ImportError::LeadingGarbage,
            ImportError::NoMessages,
            ImportError::StoreInactive,
            ImportError::Store,
        ];
        for e in all {
            let text = e.to_string();
            assert!(!text.contains('{') && !text.contains('?'), "{text}");
        }
        let boxed: Box<dyn std::error::Error> = Box::new(ImportError::Read);
        assert_eq!(boxed.to_string(), "mbox file unreadable");
    }
}
