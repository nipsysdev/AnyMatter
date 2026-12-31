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
use crate::store::normalize::normalize_search_text;
use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
use crate::store::stem::stem_tokens;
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

/// The mailbox role an import declares: archive (default) or sent. Declared by the caller, never
/// sniffed from the file name; `sent` activates the store's sent-mail consumers.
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
    pub owner_address: Option<String>,
}

pub fn import_mbox(
    store: &Store,
    mbox_path: &Path,
    kind: MailboxKind,
) -> Result<ImportReport, ImportError> {
    import_mbox_with_progress(store, mbox_path, kind, &mut |_, _| {}, &mut || true)
}

/// `import_mbox` with per-message progress; `done` advances inside the single write transaction and a callback
/// must not touch the store. `source_still_current` is re-checked immediately before and after the write
/// transaction — an out-of-band wipe that landed while the bytes were parsed must not commit into the post-wipe
/// store; the import answers `Superseded`.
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

/// The in-memory variant: test-fixture entry point (the production path reads the file through `import_mbox`).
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
    let owner_address = owner::derive_owner_address(&parsed);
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
    // PRIVACY: the import log carries counts and fixed codes only.
    eprintln!(
        "[anymatter:import] mbox imported (messages={} conversations={} bodies_ready={} bodies_unavailable={})",
        report.messages,
        report.conversations,
        report.bodies_ready,
        report.bodies_unavailable
    );
    Ok(report)
}

/// Collapse a rusqlite failure to the fixed Store error, logging the SQLite code only — error
/// text can embed SQL and message-derived values.
fn store_err(e: rusqlite::Error) -> ImportError {
    let code = match e.sqlite_error_code() {
        Some(code) => format!("{code:?}"),
        None => "none".to_string(),
    };
    eprintln!("[anymatter:import] store error (code={code})");
    ImportError::Store
}

/// The id block one import allocates up front; every row id written by the import derives from these four.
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
        // SAFETY: import mail_rowids/message_ids are strictly negative and descend — the store's watermark and
        // range sweeps operate on positive ranges, so these allocations can never collide with or be swept by
        // them. Conversation ids are the opposite case: consumers treat id <= 0 as "unthreaded", so imports
        // allocate ascending from IMPORT_CONVERSATION_BAND_BASE, above every other conversation id.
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

/// Every batch mid mapped to the conversation its stored message lives in, plus the merge pairs
/// folding legacy splits away.
struct ExistingConversations {
    by_mid: HashMap<String, i64>,
    split_merges: Vec<(i64, i64)>,
}

/// Map every batch mid already in the store to its conversation; surface legacy splits as (absorbed, survivor)
/// merge pairs pointing every mid at its split's surviving conversation. Import-origin rows only, only
/// conversations inside the reserved band; legacy conversations are never joined or merged. One scan beats
/// per-mid lookups (no index serves rfc_message_id); stored ids are normalized with the same `normalize_mid`,
/// so an angle-bracketed or padded form still joins.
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

/// Unions always point at the smaller id, so the class root doubles as the merge survivor.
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

/// Re-point every member of an absorbed conversation at its survivor, then drop the absorbed
/// row; the batch's fresh band allocation sits above every existing id.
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

/// Recompute rollups for every conversation that gained members this import.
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

/// Grouped so the writer takes the connection and one data argument.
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
/// Imported rows are indistinguishable downstream.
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
    // Split pairs re-point first: a split's survivor can itself be absorbed by a plan merge,
    // never the reverse.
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
                    rfc_message_id, subject_normalized, body_text_normalized, sender_name_normalized)
                  VALUES (?1, ?2, ?3, NULL, ?4, NULL, ?5, ?6, ?7, ?8, ?9, ?10, 0, 0, 0, ?11,
                          ?12, ?13, {BODIES_DERIVATION_VERSION}, ?14, ?15, ?16, ?17)"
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
                // Imported rows are never left `pending`: each inserts `ready` or `unavailable`.
                Some(ref text) => (Some(text.as_str()), "ready"),
                None => (None, "unavailable"),
            };
            // date_received mirrors date_sent — an mbox carries no separate arrival time.
            let date = row.date_sent;
            let french = french_detected(
                body_text,
                row.subject.as_deref().unwrap_or_default(),
                row.sender_name.as_deref().unwrap_or_default(),
            );
            let subject_normalized = twin_text(
                normalize_search_text(row.subject.as_deref().unwrap_or_default()),
                french,
            );
            let body_text_normalized =
                twin_text(normalize_search_text(body_text.unwrap_or_default()), french);
            let sender_name_normalized = twin_text(
                normalize_search_text(row.sender_name.as_deref().unwrap_or_default()),
                french,
            );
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
                    row.threading.message_id.as_deref(),
                    subject_normalized,
                    body_text_normalized,
                    sender_name_normalized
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
            // The type floor rides the same import transaction — the OTP rule needs no headers;
            // no rule firing means a stale rules pointer on the allocated id is deleted here.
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

/// Mailbox stem → URL-safe segment: keep ASCII alphanumerics and `_`, collapse other runs to one
/// `-`, fall back to `mbox`.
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

fn french_detected(body_text: Option<&str>, subject: &str, sender_name: &str) -> bool {
    let probe = match body_text {
        Some(text) if !text.trim().is_empty() => text.to_string(),
        _ => format!("{subject} {sender_name}"),
    };
    whatlang::detect(&probe).is_some_and(|info| info.lang() == whatlang::Lang::Fra)
}

fn twin_text(normalized_text: String, french: bool) -> String {
    if french {
        stem_tokens(&normalized_text)
    } else {
        normalized_text
    }
}

/// Canonical small mbox builders for tests across the crate; the integration test keeps its own
/// copy — drift there must mirror these bytes deliberately.
#[cfg(test)]
pub(crate) mod testdata {
    /// Root+reply thread plus one unthreaded newsletter; the root carries Cc and multiple To recipients.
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

    /// One French message: accented elided subject, separator-formatted amount in the body.
    pub(crate) fn french_mbox() -> Vec<u8> {
        "From camille@example.test Thu Feb 20 14:04:05 2025\n\
         From: Camille Four <camille@example.test>\n\
         To: ann@example.test\n\
         Subject: L'année prochaine à Paris\n\
         Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
         Message-ID: <french-root@example.test>\n\
         Content-Type: text/plain; charset=utf-8\n\
         \n\
         La facture s'élève à 1 250,50 € pour l'œuvre commandée.\n"
            .to_string()
            .into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::testdata::{french_mbox, parity_mbox, two_message_mbox};
    use super::*;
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

    /// A delivery-line sender with no From: header records the envelope address as sender, bare.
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

    /// Re-importing the same content under a new stem joins the first import's conversations;
    /// the report counts conversations CREATED, not joined.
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

    /// A sent mailbox imported after the archive joins replies to their corpus-side parents.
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

    /// A batch citing two existing conversations merges them; all members re-point to the smaller id.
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

    /// The union is transitive through the store.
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

    /// A legacy split (the same mid under two conversations) is planted directly; the next
    /// import citing it must converge the store loudly — the conversations merge into the
    /// smaller id and the citing message lands in the survivor, never a silent last-wins pick.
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

    /// The stored side is normalized with the same `normalize_mid`, so a padded legacy row still
    /// joins; normal imports store bare mids, so the padded form is planted with the
    /// planted-UPDATE pattern.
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

    /// A sent-kind import declares `kind='sent'`; nothing else changes.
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

    /// A sender seen in two imports merges into one contact row:
    /// counts accumulate and the seen window spans both imports.
    #[test]
    fn import_sender_merges_across_imports() {
        let (store, dir) = store_with("contact-merge");
        import_mbox_bytes(&store, &parity_mbox(), "first", MailboxKind::Archive).unwrap();

        let later = b"From bob@example.test Sat Feb 22 09:00:00 2025\n\
                     From: bob@example.test\n\
                     To: ann@example.test\n\
                     Subject: another note\n\
                     Date: Sat, 22 Feb 2025 09:00:00 +0000\n\
                     Message-ID: <later@example.test>\n\
                     \n\
                     Later body words.\n";
        import_mbox_bytes(&store, later, "second", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let (first, last, count): (i64, i64, i64) = conn
                    .query_row(
                        "SELECT first_seen, last_seen, message_count
                           FROM contacts WHERE address = 'bob@example.test'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!((first, last, count), (REPLY_DATE, 1_740_214_800, 2));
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
        // First check passed, so the write committed; the caller sees Superseded and rolls its
        // registry row back.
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

    /// The sniff capture rides the import: one populated message_sniff_headers row per message.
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

    /// The type floor rides the import transaction; the OTP verdict comes from subject and body alone.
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

    /// Import ids are always freshly allocated downward, so a stale rules pointer stranded on an
    /// id this import allocates must not survive.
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

    #[test]
    fn a_french_body_gets_stemmed_twins_and_an_english_body_keeps_normalized_twins() {
        let (store, dir) = store_with("twin-stem");
        import_mbox_bytes(&store, &parity_mbox(), "Parity Mail", MailboxKind::Archive).unwrap();
        import_mbox_bytes(&store, &french_mbox(), "French Mail", MailboxKind::Archive).unwrap();
        store
            .with_conn(|conn| {
                let (subject_twin, body_twin, sender_twin): (String, String, String) = conn
                    .query_row(
                        "SELECT subject_normalized, body_text_normalized, sender_name_normalized
                           FROM messages WHERE rfc_message_id = 'french-root@example.test'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap();
                assert_eq!(subject_twin, "anne prochain a paris", "subject twin");
                assert_eq!(
                    body_twin, "la factur elev a 1250.50 € pour oeuvr commande",
                    "body twin"
                );
                assert_eq!(sender_twin, "camill four", "sender name twin");

                let english_subject_twin: String = conn
                    .query_row(
                        "SELECT subject_normalized FROM messages
                          WHERE rfc_message_id = 'root@example.test'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    english_subject_twin,
                    normalize_search_text("Parity quarterly check"),
                    "an English body keeps twins equal to the normalize-only pipeline"
                );
            })
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn imported_rows_carry_their_normalized_twins() {
        let (store, dir) = store_with("twin-import");
        import_mbox_bytes(&store, &parity_mbox(), "Parity Mail", MailboxKind::Archive).unwrap();
        import_mbox_bytes(&store, &french_mbox(), "French Mail", MailboxKind::Archive).unwrap();

        store
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT rfc_message_id, subject, body_text, sender_name,
                                subject_normalized, body_text_normalized, sender_name_normalized
                           FROM messages ORDER BY mail_rowid",
                    )
                    .unwrap();
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                        ))
                    })
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert!(!rows.is_empty());
                for (rfc_message_id, subject, body_text, sender_name, subject_normalized, body_text_normalized, sender_name_normalized) in rows {
                    let french_body =
                        rfc_message_id.as_deref() == Some("french-root@example.test");
                    let twin = |text: Option<&str>| {
                        let normalized = normalize_search_text(text.unwrap_or_default());
                        if french_body {
                            stem_tokens(&normalized)
                        } else {
                            normalized
                        }
                    };
                    assert_eq!(
                        subject_normalized,
                        twin(subject.as_deref()),
                        "subject_normalized {subject_normalized:?} of subject {subject:?}"
                    );
                    assert_eq!(
                        body_text_normalized,
                        twin(body_text.as_deref()),
                        "body_text_normalized {body_text_normalized:?} of body {body_text:?}"
                    );
                    assert_eq!(
                        sender_name_normalized,
                        twin(sender_name.as_deref()),
                        "sender_name_normalized {sender_name_normalized:?} of sender name {sender_name:?}"
                    );
                }
            })
            .unwrap();

        // The twin index answers a term that exists only in normalized+stemmed form: the elided, accented subject word carries no standalone ASCII token in any raw column.
        let twin_hits: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM messages_fts_normalized
                      WHERE messages_fts_normalized MATCH 'anne'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        assert_eq!(twin_hits, 1, "the twin index finds the stemmed term");
        let raw_carriers: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM messages
                      WHERE subject LIKE '%annee%' OR body_text LIKE '%annee%'
                         OR sender_name LIKE '%annee%'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        assert_eq!(raw_carriers, 0, "no raw column holds the token standalone");

        let body_hits: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM messages_fts_normalized
                      WHERE messages_fts_normalized MATCH '{body_text} : 1250'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        assert_eq!(
            body_hits, 1,
            "the twin index finds the folded amount token in body_text"
        );

        let sender_hits: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM messages_fts_normalized
                      WHERE messages_fts_normalized MATCH '{sender_name} : camill'",
                    [],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        assert_eq!(
            sender_hits, 1,
            "the twin index finds the sender token in sender_name"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn twin_import_is_byte_stable_across_fresh_stores() {
        let import = |tag: &str| {
            let (store, dir) = store_with(tag);
            import_mbox_bytes(&store, &parity_mbox(), "Parity Mail", MailboxKind::Archive).unwrap();
            import_mbox_bytes(&store, &french_mbox(), "French Mail", MailboxKind::Archive).unwrap();
            let messages = store
                .with_conn(|conn| crate::store::kb::testkit::dump(conn, "messages", "mail_rowid"))
                .unwrap();
            let twins = store
                .with_conn(|conn| {
                    crate::store::kb::testkit::dump(conn, "messages_fts_normalized", "rowid")
                })
                .unwrap();
            (messages, twins, dir)
        };
        let (messages_first, twins_first, dir_first) = import("twin-stable-a");
        let (messages_second, twins_second, dir_second) = import("twin-stable-b");
        assert_eq!(messages_first, messages_second, "messages dump identical");
        assert_eq!(twins_first, twins_second, "twin index dump identical");
        std::fs::remove_dir_all(&dir_first).unwrap();
        std::fs::remove_dir_all(&dir_second).unwrap();
    }
}
