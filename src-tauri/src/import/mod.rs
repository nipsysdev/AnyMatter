//! mbox import provider: an mboxrd file becomes the same store rows
//! the Apple mirror writes, so downstream (extraction, ask)
//! cannot tell the rows apart. Threading is computed in-app at import
//! time and spans imports: a batch mid matching a message already in
//! the store (origin='import' only) joins that message's
//! conversation, merging referenced conversations when a batch cites
//! several. Bodies are cleaned once, up front — imported rows are
//! never left `pending`, which the emlx backfill would claim and
//! destroy.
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
mod owner;
mod parse;
mod threading;

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use rusqlite::{params, Connection, Transaction};

use crate::body::clean_message_bytes;
use crate::store::body_sync::BODIES_DERIVATION_VERSION;
use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
use crate::store::typefloor::{clear_type_floor, floor_type, stamp_type_floor};
use crate::store::{now_unix_ms, Store};
use mboxrd::read_mboxrd;
use parse::{parse_message, ParsedMessage};
use threading::{
    group_threads, mentioned_mids, plan_threads, GroupDestination, ThreadMessage, Threads,
};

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
    Superseded,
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
            Self::Superseded => write!(f, "active source changed mid-import"),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub messages: u64,
    pub conversations: u64,
    pub bodies_ready: u64,
    pub bodies_unavailable: u64,
    pub mailbox_mail_rowid: i64,
    /// The mailbox owner's address derived from the file's headers;
    /// None keeps the registry row on its file-name label.
    pub owner_address: Option<String>,
}

pub fn import_mbox(
    store: &Store,
    mbox_path: &Path,
    kind: MailboxKind,
) -> Result<ImportReport, ImportError> {
    import_mbox_with_progress(store, mbox_path, kind, &mut |_, _| {}, &mut || true)
}

/// `import_mbox` with per-message progress: the callback receives
/// (done, total), `total` = the message count from the mboxrd split
/// (one linear scan over the bytes already in memory — no extra pass),
/// `done` advancing inside the single write transaction. A callback
/// must not touch the store. `source_still_current` is re-checked
/// immediately before and immediately after the write transaction: an
/// out-of-band wipe that landed while the bytes were parsed must not
/// commit into the post-wipe store, so the import answers
/// `Superseded` instead of success.
pub fn import_mbox_with_progress(
    store: &Store,
    mbox_path: &Path,
    kind: MailboxKind,
    progress: &mut dyn FnMut(u64, u64),
    source_still_current: &mut dyn FnMut() -> bool,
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
    import_mbox_bytes_with_progress(store, &bytes, &stem, kind, progress, source_still_current)
}

/// The in-memory variant: test-fixture entry point (the production
/// path reads the file through `import_mbox`).
#[cfg(test)]
pub(crate) fn import_mbox_bytes(
    store: &Store,
    bytes: &[u8],
    name: &str,
    kind: MailboxKind,
) -> Result<ImportReport, ImportError> {
    import_mbox_bytes_with_progress(store, bytes, name, kind, &mut |_, _| {}, &mut || true)
}

fn import_mbox_bytes_with_progress(
    store: &Store,
    bytes: &[u8],
    name: &str,
    kind: MailboxKind,
    progress: &mut dyn FnMut(u64, u64),
    source_still_current: &mut dyn FnMut() -> bool,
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
    progress(0, messages.len() as u64);
    let parsed: Vec<ParsedMessage> = messages
        .iter()
        .map(|m| parse_message(&m.bytes, Some(&m.envelope_sender)))
        .collect();
    let owner_address = owner::derive_owner_address(kind, &parsed);
    let bodies: Vec<Option<String>> = messages
        .iter()
        .map(|m| clean_message_bytes(&m.bytes))
        .collect();
    let threading_input: Vec<ThreadMessage> = parsed.iter().map(|p| p.threading.clone()).collect();
    let threads = group_threads(&threading_input);

    if store.ensure_open(now_unix_ms()).is_err() {
        return Err(ImportError::StoreInactive);
    }
    if !source_still_current() {
        eprintln!("[anymatter:import] failed ({})", ImportError::Superseded);
        return Err(ImportError::Superseded);
    }
    let stem = sanitize_stem(name);
    let outcome = store.with_conn(|conn| {
        write_import(
            conn,
            ImportBatch {
                stem: &stem,
                kind,
                parsed: &parsed,
                bodies: &bodies,
                messages: &threading_input,
                threads: &threads,
                owner_address,
                progress,
            },
        )
    });
    if !source_still_current() {
        eprintln!("[anymatter:import] failed ({})", ImportError::Superseded);
        return Err(ImportError::Superseded);
    }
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
}

/// The store side of cross-import joining: every batch mid mapped to
/// the conversation its stored message lives in (already pointing at
/// a legacy split's survivor), plus the merge pairs that fold those
/// splits away.
struct ExistingConversations {
    by_mid: HashMap<String, i64>,
    split_merges: Vec<(i64, i64)>,
}

/// Map every batch mid that already exists in the store to the
/// conversation its message lives in, and surface legacy splits —
/// the same mid filed under two conversations — as (absorbed,
/// survivor) merge pairs. The map points every mid at its split's
/// surviving (minimum) conversation so the batch joins the
/// conversation that outlives the merge. Import-origin rows only,
/// and only conversations inside the reserved band — apple
/// conversations can never be joined or merged, and one scan of the
/// import-origin rows beats per-mid lookups (no index serves
/// rfc_message_id). Stored ids are normalized with the same
/// `normalize_mid` the batch keys use, so a stored angle-bracketed
/// or padded form still joins.
fn existing_import_conversations(
    tx: &Transaction,
    mids: &[String],
) -> Result<ExistingConversations, ImportError> {
    if mids.is_empty() {
        return Ok(ExistingConversations {
            by_mid: HashMap::new(),
            split_merges: Vec::new(),
        });
    }
    let wanted: std::collections::HashSet<&str> = mids.iter().map(String::as_str).collect();
    let mut stmt = tx
        .prepare(&format!(
            "SELECT rfc_message_id, conversation_id FROM messages
               WHERE rfc_message_id IS NOT NULL
                 AND conversation_id >= {IMPORT_CONVERSATION_BAND_BASE}
                 AND mailbox_id IN (SELECT mail_rowid FROM mailboxes WHERE origin = 'import')"
        ))
        .map_err(store_err)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(store_err)?;
    let mut split_parent: HashMap<i64, i64> = HashMap::new();
    let mut conversations_of_mid: HashMap<String, Vec<i64>> = HashMap::new();
    for row in rows {
        let (stored_mid, conversation) = row.map_err(store_err)?;
        let mid = threading::normalize_mid(&stored_mid);
        if !wanted.contains(mid) {
            continue;
        }
        split_parent.entry(conversation).or_insert(conversation);
        let conversations = conversations_of_mid.entry(mid.to_string()).or_default();
        if !conversations.contains(&conversation) {
            conversations.push(conversation);
        }
    }
    for conversations in conversations_of_mid.values() {
        for pair in conversations.windows(2) {
            let (a, b) = (
                split_root(&mut split_parent, pair[0]),
                split_root(&mut split_parent, pair[1]),
            );
            let (survivor, absorbed) = (a.min(b), a.max(b));
            if survivor != absorbed {
                split_parent.insert(absorbed, survivor);
            }
        }
    }
    let stored_conversations: Vec<i64> = split_parent.keys().copied().collect();
    let mut class_members: HashMap<i64, Vec<i64>> = HashMap::new();
    for conversation in stored_conversations {
        let root = split_root(&mut split_parent, conversation);
        class_members.entry(root).or_default().push(conversation);
    }
    let mut merges: Vec<(i64, i64)> = Vec::new();
    for (_, mut members) in class_members {
        if members.len() > 1 {
            members.sort_unstable();
            let survivor = members[0];
            merges.extend(members[1..].iter().map(|&absorbed| (absorbed, survivor)));
        }
    }
    let existing = ExistingConversations {
        by_mid: conversations_of_mid
            .into_iter()
            .map(|(mid, conversations)| (mid, split_root(&mut split_parent, conversations[0])))
            .collect(),
        split_merges: merges,
    };
    Ok(existing)
}

/// Union-find root over legacy-split conversations, path-compressed;
/// unions always point at the smaller id, so the class root doubles
/// as the merge survivor.
fn split_root(parent: &mut HashMap<i64, i64>, id: i64) -> i64 {
    let mut root = id;
    while parent[&root] != root {
        root = parent[&root];
    }
    let mut current = id;
    while parent[&current] != root {
        let next = parent[&current];
        parent.insert(current, root);
        current = next;
    }
    root
}

/// Re-point every member of an absorbed conversation at its survivor
/// (messages and conversation_members), then drop the absorbed
/// conversation row. The batch's fresh band allocation sits above
/// every existing id, so survivors stay stable while merging.
fn merge_conversations(tx: &Transaction, merges: &[(i64, i64)]) -> Result<(), ImportError> {
    for (absorbed, survivor) in merges {
        tx.execute(
            "UPDATE conversation_members SET conversation_id = ?1 WHERE conversation_id = ?2",
            params![survivor, absorbed],
        )
        .map_err(store_err)?;
        tx.execute(
            "UPDATE messages SET conversation_id = ?1 WHERE conversation_id = ?2",
            params![survivor, absorbed],
        )
        .map_err(store_err)?;
        tx.execute(
            "DELETE FROM conversations WHERE conversation_id = ?1",
            params![absorbed],
        )
        .map_err(store_err)?;
    }
    Ok(())
}

/// Recompute message_count and last_date_sent from the member table
/// for every conversation that gained members this import (joined
/// conversations and merge survivors).
fn roll_up_touched_conversations(tx: &Transaction, touched: &[i64]) -> Result<(), ImportError> {
    let mut rollup = tx
        .prepare(
            "UPDATE conversations SET
               message_count = (SELECT COUNT(*) FROM conversation_members
                                 WHERE conversation_id = conversations.conversation_id),
               last_date_sent = (SELECT MAX(date_sent) FROM conversation_members
                                  WHERE conversation_id = conversations.conversation_id)
             WHERE conversation_id = ?1",
        )
        .map_err(store_err)?;
    for conversation in touched {
        rollup.execute(params![conversation]).map_err(store_err)?;
    }
    Ok(())
}

/// Everything one import write needs about the parsed mailbox plus
/// its progress callback, grouped so the writer takes the connection
/// and one data argument.
struct ImportBatch<'a> {
    stem: &'a str,
    kind: MailboxKind,
    parsed: &'a [ParsedMessage],
    bodies: &'a [Option<String>],
    messages: &'a [ThreadMessage],
    threads: &'a Threads,
    owner_address: Option<String>,
    progress: &'a mut dyn FnMut(u64, u64),
}

/// The whole import lands in one transaction. Parse and body cleaning
/// happened before the store lock was taken; this closure only writes.
fn write_import(conn: &Connection, batch: ImportBatch<'_>) -> Result<ImportReport, ImportError> {
    let ImportBatch {
        stem,
        kind,
        parsed,
        bodies,
        messages,
        threads,
        owner_address,
        progress,
    } = batch;
    let tx = conn.unchecked_transaction().map_err(store_err)?;
    let now = now_unix_ms();
    let existing = existing_import_conversations(&tx, &mentioned_mids(messages))?;
    let mut plan = plan_threads(messages, threads, &existing.by_mid);
    // Split pairs re-point first: a split's survivor can itself be
    // absorbed by a plan merge, never the reverse, so the chain of
    // re-pointing must flow forward through the survivor.
    let mut merges = existing.split_merges;
    merges.append(&mut plan.merges);
    plan.merges = merges;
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

    merge_conversations(&tx, &plan.merges)?;

    let mut next_fresh = ids.first_conversation_id;
    let group_conversation: Vec<i64> = plan
        .destination
        .iter()
        .map(|destination| match destination {
            GroupDestination::Fresh => {
                let id = next_fresh;
                next_fresh += 1;
                id
            }
            GroupDestination::Existing(conversation) => *conversation,
        })
        .collect();

    {
        let mut insert_conversation = tx
            .prepare(
                "INSERT INTO conversations (conversation_id, message_count, last_date_sent)
                 VALUES (?1, ?2, ?3)",
            )
            .map_err(store_err)?;
        for (group_index, members) in threads.groups.iter().enumerate() {
            if !matches!(plan.destination[group_index], GroupDestination::Fresh) {
                continue;
            }
            let last_date_sent = members.iter().filter_map(|&i| parsed[i].date_sent).max();
            insert_conversation
                .execute(params![
                    group_conversation[group_index],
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
            let conversation_id = group_conversation[threads.group_of[i]];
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
            // The type floor rides the same import transaction — the
            // OTP rule needs no headers, so it runs even when the
            // sniff capture stayed unwritten. No rule firing means
            // no rules pointer: a stale one on the allocated id is
            // deleted here.
            let sniff = if row.sniff.is_absent() {
                None
            } else {
                Some(&row.sniff)
            };
            match floor_type(sniff, row.subject.as_deref(), bodies[i].as_deref()) {
                Some(category) => {
                    stamp_type_floor(&tx, message_id, category, now).map_err(store_err)?;
                }
                None => {
                    clear_type_floor(&tx, message_id).map_err(store_err)?;
                }
            }
            progress(i as u64 + 1, parsed.len() as u64);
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

    let mut touched: Vec<i64> = plan
        .destination
        .iter()
        .filter_map(|destination| match destination {
            GroupDestination::Existing(conversation) => Some(*conversation),
            GroupDestination::Fresh => None,
        })
        .collect();
    touched.extend(plan.merges.iter().map(|&(_, survivor)| survivor));
    touched.sort_unstable();
    touched.dedup();
    roll_up_touched_conversations(&tx, &touched)?;

    tx.commit().map_err(store_err)?;
    let bodies_ready = bodies.iter().filter(|body| body.is_some()).count() as u64;
    Ok(ImportReport {
        messages: parsed.len() as u64,
        // Only groups with no cross-import join create a conversation.
        conversations: plan.fresh as u64,
        bodies_ready,
        bodies_unavailable: bodies.len() as u64 - bodies_ready,
        mailbox_mail_rowid: ids.mailbox_rowid,
        owner_address,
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
    use rusqlite::OptionalExtension;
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

    /// A message whose delivery line carries a sender but whose
    /// headers have no From: records the envelope address as sender —
    /// bare, with no display name.
    #[test]
    fn headerless_message_takes_the_envelope_sender() {
        let (store, dir) = store_with("envelope-sender");
        let mbox = b"From daemon@example.test Thu Feb 20 14:04:05 2025\n\
                     Subject: bounce notice\n\
                     \n\
                     Undeliverable body words.\n";
        let report = import_mbox_bytes(&store, mbox, "envelope", MailboxKind::Archive).unwrap();
        assert_eq!(report.messages, 1);

        store
            .with_conn(|conn| {
                let (sender, sender_name): (Option<String>, Option<String>) = conn
                    .query_row(
                        "SELECT sender, sender_name FROM messages WHERE mail_rowid = -1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(sender.as_deref(), Some("daemon@example.test"));
                assert_eq!(sender_name, None);
            })
            .unwrap();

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
                assert_eq!(conversations, 3);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Re-importing the same content under a new stem: the duplicate
    /// mids join the first import's conversations (the same mail is
    /// the same thread), so only the mid-less newsletter group stays
    /// fresh — the report counts conversations CREATED, not joined.
    #[test]
    fn second_import_joins_first_imports_conversations() {
        let (store, dir) = store_with("twice-join");
        import_mbox_bytes(&store, &parity_mbox(), "one", MailboxKind::Archive).unwrap();
        let second =
            import_mbox_bytes(&store, &parity_mbox(), "two", MailboxKind::Archive).unwrap();
        assert_eq!(second.conversations, 1);

        store
            .with_conn(|conn| {
                let thread: (i64, i64, Option<i64>) = conn
                    .query_row(
                        "SELECT conversation_id, message_count, last_date_sent
                           FROM conversations WHERE conversation_id = ?1",
                        [IMPORT_CONVERSATION_BAND_BASE],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!(thread, (IMPORT_CONVERSATION_BAND_BASE, 4, Some(REPLY_DATE)));
                let thread_members: Vec<i64> = conn
                    .prepare(
                        "SELECT message_id FROM conversation_members
                          WHERE conversation_id = ?1 ORDER BY message_id",
                    )
                    .unwrap()
                    .query_map([IMPORT_CONVERSATION_BAND_BASE], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(thread_members, vec![-5, -4, -2, -1]);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The two-phase corpus shape: a sent mailbox imported after the
    /// archive joins replies to their corpus-side parents instead of
    /// landing as singleton conversations.
    #[test]
    fn cross_import_reply_joins_existing_conversation() {
        let (store, dir) = store_with("cross-join");
        let corpus =
            import_mbox_bytes(&store, &two_message_mbox(), "corpus", MailboxKind::Archive).unwrap();
        assert_eq!(corpus.conversations, 1);

        let later = b"From bob@example.test Sat Feb 22 10:00:00 2025\n\
             From: Bob <bob@example.test>\n\
             To: ann@example.test\n\
             Subject: Re: Root note\n\
             Date: Sat, 22 Feb 2025 10:00:00 +0000\n\
             Message-ID: <later@example.test>\n\
             In-Reply-To: <root@example.test>\n\
             References: <root@example.test>\n\
             \n\
             Later reply body.\n";
        let sent = import_mbox_bytes(&store, later, "sent", MailboxKind::Sent).unwrap();
        assert_eq!(sent.conversations, 0);
        assert_eq!(sent.messages, 1);

        store
            .with_conn(|conn| {
                let conversations: i64 = conn
                    .query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(conversations, 1);
                let rollup: (i64, Option<i64>) = conn
                    .query_row(
                        "SELECT message_count, last_date_sent FROM conversations",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                let later_date = 1_740_218_400;
                assert_eq!(rollup, (3, Some(later_date)));
                let conversation_of: Vec<i64> = conn
                    .prepare("SELECT conversation_id FROM messages ORDER BY mail_rowid")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    conversation_of,
                    vec![
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE
                    ]
                );
                let members: i64 = conn
                    .query_row("SELECT COUNT(*) FROM conversation_members", [], |r| {
                        r.get(0)
                    })
                    .unwrap();
                assert_eq!(members, 3);
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A batch message referencing messages from TWO existing
    /// conversations merges them into one: all members re-point to
    /// the smaller conversation id, the absorbed row disappears, and
    /// the survivor's rollup reflects the union.
    #[test]
    fn cross_import_batch_merges_two_existing_conversations() {
        let (store, dir) = store_with("cross-merge");
        let roots = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             From: a@example.test\n\
             To: x@example.test\n\
             Subject: Root A\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             Message-ID: <a@example.test>\n\
             \n\
             Root A body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             From: b@example.test\n\
             To: x@example.test\n\
             Subject: Root B\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             Message-ID: <b@example.test>\n\
             \n\
             Root B body.\n";
        import_mbox_bytes(&store, roots, "roots", MailboxKind::Archive).unwrap();
        let before: Vec<i64> = store
            .with_conn(|conn| {
                conn.prepare("SELECT conversation_id FROM conversations ORDER BY conversation_id")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap()
            })
            .unwrap();
        assert_eq!(
            before,
            vec![
                IMPORT_CONVERSATION_BAND_BASE,
                IMPORT_CONVERSATION_BAND_BASE + 1
            ]
        );

        let stitcher = b"From c@example.test Sat Feb 22 10:00:00 2025\n\
             From: c@example.test\n\
             To: x@example.test\n\
             Subject: Re: Root A and Root B\n\
             Date: Sat, 22 Feb 2025 10:00:00 +0000\n\
             Message-ID: <c@example.test>\n\
             References: <a@example.test> <b@example.test>\n\
             \n\
             Stitching reply body.\n";
        let report = import_mbox_bytes(&store, stitcher, "stitcher", MailboxKind::Archive).unwrap();
        assert_eq!(report.conversations, 0);

        store
            .with_conn(|conn| {
                let conversations: Vec<(i64, i64)> = conn
                    .prepare("SELECT conversation_id, message_count FROM conversations")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(conversations, vec![(IMPORT_CONVERSATION_BAND_BASE, 3)]);
                let conversation_of: Vec<i64> = conn
                    .prepare("SELECT conversation_id FROM messages ORDER BY mail_rowid")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    conversation_of,
                    vec![
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE
                    ]
                );
                let members: Vec<i64> = conn
                    .prepare("SELECT conversation_id FROM conversation_members ORDER BY message_id")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    members,
                    vec![
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE
                    ]
                );
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Two batch groups that share no mid within the file still land
    /// together when both reference mids of the SAME existing
    /// conversation — the union is transitive through the store.
    #[test]
    fn cross_import_groups_union_through_shared_conversation() {
        let (store, dir) = store_with("cross-transitive");
        let thread = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             From: a@example.test\n\
             To: x@example.test\n\
             Subject: Root\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             Message-ID: <a@example.test>\n\
             \n\
             Root body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             From: b@example.test\n\
             To: x@example.test\n\
             Subject: Re: Root\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             Message-ID: <b@example.test>\n\
             In-Reply-To: <a@example.test>\n\
             \n\
             Reply body.\n";
        import_mbox_bytes(&store, thread, "corpus", MailboxKind::Archive).unwrap();

        let siblings = b"From c@example.test Sat Feb 22 10:00:00 2025\n\
             From: c@example.test\n\
             To: x@example.test\n\
             Subject: Re: Root\n\
             Date: Sat, 22 Feb 2025 10:00:00 +0000\n\
             Message-ID: <c@example.test>\n\
             References: <a@example.test>\n\
             \n\
             First sibling body.\n\
             \n\
             From d@example.test Sun Feb 23 10:00:00 2025\n\
             From: d@example.test\n\
             To: x@example.test\n\
             Subject: Re: Root\n\
             Date: Sun, 23 Feb 2025 10:00:00 +0000\n\
             Message-ID: <d@example.test>\n\
             References: <b@example.test>\n\
             \n\
             Second sibling body.\n";
        let report = import_mbox_bytes(&store, siblings, "siblings", MailboxKind::Archive).unwrap();
        assert_eq!(report.conversations, 0);

        store
            .with_conn(|conn| {
                let rollup: (i64, i64) = conn
                    .query_row(
                        "SELECT COUNT(*), SUM(message_count) FROM conversations",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(rollup, (1, 4));
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A legacy store can hold the same mid filed under two
    /// conversations (imports written before mid-based joining could
    /// produce that split; current imports cannot, so the split is
    /// planted directly). The next import that cites the duplicated
    /// mid must converge the store loudly: the two conversations
    /// merge into the smaller id, every member re-points there, and
    /// the citing message lands in the survivor — never a silent
    /// last-wins pick of one side.
    #[test]
    fn duplicate_mid_across_conversations_merges_on_next_import() {
        let (store, dir) = store_with("legacy-split");
        let original = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             From: a@example.test\n\
             To: x@example.test\n\
             Subject: Original\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             Message-ID: <dup@example.test>\n\
             \n\
             Original body.\n";
        import_mbox_bytes(&store, original, "one", MailboxKind::Archive).unwrap();
        let twin = b"From b@example.test Fri Feb 21 09:00:00 2025\n\
             From: b@example.test\n\
             To: x@example.test\n\
             Subject: Split twin\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             Message-ID: <twin@example.test>\n\
             \n\
             Twin body.\n";
        import_mbox_bytes(&store, twin, "two", MailboxKind::Archive).unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET rfc_message_id = 'dup@example.test'
                      WHERE subject = 'Split twin'",
                    [],
                )
                .unwrap();
            })
            .unwrap();

        let citing = b"From c@example.test Sat Feb 22 10:00:00 2025\n\
             From: c@example.test\n\
             To: x@example.test\n\
             Subject: Re: Original\n\
             Date: Sat, 22 Feb 2025 10:00:00 +0000\n\
             Message-ID: <reply@example.test>\n\
             References: <dup@example.test>\n\
             \n\
             Citing reply body.\n";
        let report = import_mbox_bytes(&store, citing, "three", MailboxKind::Archive).unwrap();
        assert_eq!(report.conversations, 0);

        store
            .with_conn(|conn| {
                let conversations: Vec<(i64, i64, Option<i64>)> = conn
                    .prepare(
                        "SELECT conversation_id, message_count, last_date_sent
                           FROM conversations ORDER BY conversation_id",
                    )
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    conversations,
                    vec![(IMPORT_CONVERSATION_BAND_BASE, 3, Some(1_740_218_400))]
                );
                let conversation_of: Vec<i64> = conn
                    .prepare("SELECT conversation_id FROM messages ORDER BY mail_rowid")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    conversation_of,
                    vec![
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE
                    ]
                );
                let members: Vec<i64> = conn
                    .prepare("SELECT conversation_id FROM conversation_members ORDER BY message_id")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    members,
                    vec![
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE,
                        IMPORT_CONVERSATION_BAND_BASE
                    ]
                );
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The stored side of the join is normalized with the same
    /// `normalize_mid` the batch keys use, so a legacy row whose
    /// rfc_message_id carries an angle-bracketed, whitespace-padded
    /// form still joins a citing import. Normal imports store bare
    /// mids, so the padded form is planted with the planted-UPDATE
    /// pattern.
    #[test]
    fn stored_padded_or_bracketed_mid_still_joins() {
        let (store, dir) = store_with("stored-mid-normalization");
        let original = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             From: a@example.test\n\
             To: x@example.test\n\
             Subject: Original\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             Message-ID: <norm@example.test>\n\
             \n\
             Original body.\n";
        import_mbox_bytes(&store, original, "one", MailboxKind::Archive).unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET rfc_message_id = ' <norm@example.test> '
                      WHERE subject = 'Original'",
                    [],
                )
                .unwrap();
            })
            .unwrap();

        let citing = b"From c@example.test Sat Feb 22 10:00:00 2025\n\
             From: c@example.test\n\
             To: x@example.test\n\
             Subject: Re: Original\n\
             Date: Sat, 22 Feb 2025 10:00:00 +0000\n\
             Message-ID: <reply@example.test>\n\
             References: <norm@example.test>\n\
             \n\
             Citing reply body.\n";
        let report = import_mbox_bytes(&store, citing, "two", MailboxKind::Archive).unwrap();
        assert_eq!(report.conversations, 0);

        let conversation_of: Vec<i64> = store
            .with_conn(|conn| {
                conn.prepare("SELECT conversation_id FROM messages ORDER BY mail_rowid")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap()
            })
            .unwrap();
        assert_eq!(conversation_of.len(), 2);
        assert_eq!(
            conversation_of[0], conversation_of[1],
            "the citing reply joins the stored conversation despite the stored mid's form"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The join lookup only ever matches import-origin rows: even an
    /// apple message carrying the referenced mid keeps its own
    /// conversation, and the batch lands in a fresh band id.
    #[test]
    fn apple_origin_conversations_are_never_joined() {
        let (store, dir) = store_with("apple-guard");
        let fix = fixture::build();
        assert!(matches!(sync_tick(&store, &fix.db), SyncTick::Ran(_)));

        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET rfc_message_id = 'root@example.test'
                      WHERE message_id = 1001",
                    [],
                )
                .unwrap();
            })
            .unwrap();
        let apple_conversation: Option<i64> = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT conversation_id FROM messages WHERE message_id = 1001",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();

        let reply = b"From bob@example.test Fri Feb 21 09:00:00 2025\n\
             From: bob@example.test\n\
             To: ann@example.test\n\
             Subject: Re: Root note\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             Message-ID: <reply@example.test>\n\
             In-Reply-To: <root@example.test>\n\
             \n\
             Reply body.\n";
        import_mbox_bytes(&store, reply, "late", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let apple_now: Option<i64> = conn
                    .query_row(
                        "SELECT conversation_id FROM messages WHERE message_id = 1001",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(apple_now, apple_conversation);
                assert!(apple_conversation.unwrap() < IMPORT_CONVERSATION_BAND_BASE);
                let imported: Option<i64> = conn
                    .query_row(
                        "SELECT conversation_id FROM messages WHERE mail_rowid < 0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(imported.unwrap() >= IMPORT_CONVERSATION_BAND_BASE);
                assert_ne!(imported, apple_conversation);
                let apple_members: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM conversation_members WHERE conversation_id = ?1",
                        [apple_conversation],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(apple_members, 2);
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

    fn delivered_to_mbox() -> Vec<u8> {
        "From a@example.test Thu Feb 20 14:04:05 2025\n\
             Delivered-To: owner@example.test\n\
             From: a@example.test\n\
             To: owner@example.test\n\
             Subject: First note\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             First body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             Delivered-To: owner@example.test\n\
             From: b@example.test\n\
             To: owner@example.test\n\
             Subject: Second note\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n"
            .to_string()
            .into_bytes()
    }

    /// The account import always declares Archive, so the full chain is
    /// exercised on received-mail fixtures: a consistent Delivered-To
    /// wins even though To names the same address.
    #[test]
    fn import_derives_the_owner_address_from_delivered_to() {
        let (store, dir) = store_with("owner-delivered-to");
        let report =
            import_mbox_bytes(&store, &delivered_to_mbox(), "corpus", MailboxKind::Archive)
                .unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A fixture with a Delivered-To tie: the clear-winner rule falls
    /// through to the To majority instead of guessing.
    #[test]
    fn import_falls_back_to_to_when_delivered_to_has_no_winner() {
        let (store, dir) = store_with("owner-to-fallback");
        let mbox = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             Delivered-To: a@example.test\n\
             From: a@example.test\n\
             To: owner@example.test\n\
             Subject: Root\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             Root body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             Delivered-To: b@example.test\n\
             From: b@example.test\n\
             To: owner@example.test\n\
             Subject: Second root\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n";
        let report = import_mbox_bytes(&store, mbox, "corpus", MailboxKind::Archive).unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A sent mailbox's To lists the correspondents, so the chain skips
    /// it: the owner is the clear From majority.
    #[test]
    fn a_sent_import_derives_the_owner_address_from_from() {
        let (store, dir) = store_with("owner-from-fallback");
        let mbox = b"From owner@example.test Thu Feb 20 14:04:05 2025\n\
             From: owner@example.test\n\
             To: client@example.test\n\
             Subject: First note\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             First body.\n\
             \n\
             From owner@example.test Fri Feb 21 09:00:00 2025\n\
             From: owner@example.test\n\
             To: other@example.test\n\
             Subject: Second note\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n";
        let report = import_mbox_bytes(&store, mbox, "sent", MailboxKind::Sent).unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No step yields a clear winner: the report carries None and the
    /// registry row keeps its file-name label.
    #[test]
    fn an_import_without_a_derivable_owner_answers_none() {
        let (store, dir) = store_with("owner-none");
        let mbox = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             From: a@example.test\n\
             To: x@example.test\n\
             Subject: Root\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             Root body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             From: b@example.test\n\
             To: y@example.test\n\
             Subject: Second root\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n";
        let report = import_mbox_bytes(&store, mbox, "corpus", MailboxKind::Archive).unwrap();
        assert_eq!(report.owner_address, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn superseded_source_aborts_before_and_after_the_write() {
        let (store, dir) = store_with("superseded-guard");
        let mut calls = 0;
        {
            let mut superseded = || {
                calls += 1;
                calls <= 1
            };
            let outcome = import_mbox_bytes_with_progress(
                &store,
                &two_message_mbox(),
                "superseded",
                MailboxKind::Archive,
                &mut |_, _| {},
                &mut superseded,
            );
            assert_eq!(outcome, Err(ImportError::Superseded));
            assert_eq!(
                calls, 2,
                "the source check runs before AND after the write transaction"
            );
        }
        // First check passed, so the write committed — the caller (the
        // command) sees Superseded and rolls its registry row back; a
        // following wipe removes the messages with the store itself.
        let messages: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM messages", [], |message_row| {
                    message_row.get(0)
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(messages, 2);
        // A source that is already gone must not let the write happen.
        let outcome = import_mbox_bytes_with_progress(
            &store,
            &two_message_mbox(),
            "superseded",
            MailboxKind::Archive,
            &mut |_, _| {},
            &mut || false,
        );
        assert_eq!(outcome, Err(ImportError::Superseded));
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

    /// The type floor rides the import transaction: a planted
    /// mailing-list message and a planted OTP message land rules
    /// pointers keyed on the import's negative message_id — the OTP
    /// verdict comes from subject and body alone, no list headers.
    #[test]
    fn import_stamps_type_floor() {
        let (store, dir) = store_with("typefloor");
        let mbox = "From news.example.test Thu Feb 20 14:04:05 2025\n\
             From: digests@example.test\n\
             To: ann@example.test\n\
             Subject: Weekly digest\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             List-Id: <news.digest.example.test>\n\
             Content-Type: text/plain; charset=utf-8\n\
             \n\
             Digest body words.\n\
             \n\
             From no-reply.example.test Thu Feb 20 14:05:05 2025\n\
             From: no-reply@ledgerly.example.test\n\
             To: ann@example.test\n\
             Subject: 842335 — Ledgerly verification code\n\
             Date: Thu, 20 Feb 2025 14:05:05 +0000\n\
             \n\
             Enter this verification code in the application.\n\
             \n\
             842335\n";
        import_mbox_bytes(&store, mbox.as_bytes(), "typefloor", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let pointers: Vec<(i64, String, String)> = conn
                    .prepare(
                        "SELECT m.mail_rowid, c.category, c.source
                           FROM classification_current c
                           JOIN messages m ON m.message_id = c.message_id
                          WHERE c.kind = 'type'
                          ORDER BY m.mail_rowid",
                    )
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(
                    pointers,
                    vec![
                        (-2i64, "verification-code".to_string(), "rules".to_string()),
                        (-1i64, "mailing-list".to_string(), "rules".to_string()),
                    ]
                );
                let gestures: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM classification_current WHERE kind = 'gesture'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(gestures, 0, "the floor stamps the type kind only");
            })
            .unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The import hook's None branch heals: import ids are always
    /// freshly allocated downward, so the stale-pointer case is a
    /// rules pointer stranded on an id this import goes on to
    /// allocate — no rule firing means the pointer must not survive.
    #[test]
    fn import_clears_stale_rules_pointer_when_no_rule_fires() {
        let (store, dir) = store_with("typefloor-clear");
        // A fresh store's first import allocates message_id -1.
        store.ensure_open(1_000).unwrap();
        store
            .with_conn(|conn| stamp_type_floor(conn, -1, "mailing-list", 1_000))
            .unwrap()
            .unwrap();
        let mbox = "From friend.example.test Thu Feb 20 14:04:05 2025\n\
             From: ann@example.test\n\
             To: ben@example.test\n\
             Subject: Lunch on Friday\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             Content-Type: text/plain; charset=utf-8\n\
             \n\
             Plain human words.\n";
        import_mbox_bytes(
            &store,
            mbox.as_bytes(),
            "typefloor-clear",
            MailboxKind::Archive,
        )
        .unwrap();

        store
            .with_conn(|conn| {
                let pointer: Option<(String, String)> = conn
                    .query_row(
                        "SELECT c.category, c.source FROM classification_current c
                           JOIN messages m ON m.message_id = c.message_id
                          WHERE m.mail_rowid = -1 AND c.kind = 'type'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .unwrap();
                assert_eq!(pointer, None, "the stale rules pointer is gone");
                let history: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM classifications
                          WHERE message_id = -1 AND kind = 'type'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(history, 1, "the planted history row stays");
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
