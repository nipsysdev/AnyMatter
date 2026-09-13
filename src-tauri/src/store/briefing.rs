//! Briefing and active-conversation reads for the HUD: deterministic
//! SQL over the mirror, no model on the path. The mirror stores
//! Apple Mail's unix-SECOND dates while the wire contract is unix
//! MILLISECONDS, so every ms bound converts to seconds once at the
//! Rust boundary (`bound_ms.div_euclid(1000)`, exact because
//! `d * 1000 > c` holds exactly when `d > floor(c / 1000)` does)
//! and every SQL predicate compares plain `date_received` — the
//! only form the date index can constrain. Rows serialize ms dates
//! and 63-bit ids as strings/numbers the frontend can hold.
//!
//! The briefing watermark ("since you last looked") is read and
//! advanced under the store lock in one pass — the read computes the
//! window from the PREVIOUS watermark, the write moves it to now.
//!
//! PRIVACY: rows carry sender addresses, subjects, and display names
//! — message-derived data that lives in the payload only and never
//! reaches logs or error strings.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

use crate::ask::executor::own_addresses;
use crate::ask::identity::automated_sender;
use crate::store::facts::{contact_display_names, effective_facts_by_kind};
use crate::store::Store;

const WATERMARK_KEY: &str = "briefing_watermark_unix_ms";

const PEOPLE_CAP: usize = 20;
const AUTOMATED_CAP: usize = 20;
const CONVERSATIONS_CAP: usize = 50;
const ACTIVE_WINDOW_DAYS: i64 = 14;
const FIRST_RUN_WINDOW_HOURS: i64 = 24;
const CADENCE_VOLUME_MIN: i64 = 10;
const CADENCE_WINDOW_DAYS: i64 = 90;

/// One bounded newest-first scan serves the briefing window; anything
/// beyond it is mail-system pathology, not a briefing.
const WINDOW_FETCH: i64 = 1000;
/// Conversation candidates (most recently active first) and the hard
/// ceiling on thread rows pulled for them.
const CANDIDATE_CONVERSATIONS: usize = 200;
const THREAD_ROWS_FETCH: i64 = 20_000;

const MS_PER_DAY: i64 = 86_400_000;
const MS_PER_HOUR: i64 = 3_600_000;
const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Debug, Serialize)]
pub struct BriefingDoc {
    pub since_unix_ms: i64,
    pub generated_at_unix_ms: i64,
    pub people: Vec<PersonRow>,
    pub automated: Vec<AutomatedRow>,
}

#[derive(Debug, Serialize)]
pub struct PersonRow {
    pub sender: String,
    pub display: String,
    pub subject: String,
    pub message_count: u32,
    pub message_id: String,
    pub date_unix_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct AutomatedRow {
    pub sender: String,
    pub display: String,
    pub message_count: u32,
    pub latest_subject: String,
    pub latest_date_unix_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct ConversationsDoc {
    pub conversations: Vec<ConversationRow>,
}

#[derive(Debug, Serialize)]
pub struct ConversationRow {
    pub conversation_id: String,
    pub subject: String,
    pub participants: Vec<Participant>,
    pub participant_count: u32,
    pub message_count: u32,
    pub last_date_unix_ms: i64,
    pub last_direction: String,
}

#[derive(Debug, Serialize)]
pub struct Participant {
    pub address: String,
    pub display: String,
}

pub(crate) fn read_watermark(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT v FROM meta WHERE k = ?1",
            params![WATERMARK_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(stored.and_then(|v| v.parse().ok()))
}

/// Store `now_unix_ms` as the watermark unless a larger value is
/// already stored — a clock step-back must not re-open a window the
/// briefing already consumed. Returns the value now in force.
pub(crate) fn advance_watermark(conn: &Connection, now_unix_ms: i64) -> rusqlite::Result<i64> {
    let stored: String = conn.query_row(
        "INSERT INTO meta (k, v) VALUES (?1, ?2)
          ON CONFLICT(k) DO UPDATE
           SET v = CAST(MAX(CAST(meta.v AS INTEGER), CAST(excluded.v AS INTEGER)) AS TEXT)
          RETURNING v",
        params![WATERMARK_KEY, now_unix_ms.to_string()],
        |r| r.get(0),
    )?;
    Ok(stored.parse().unwrap_or(now_unix_ms))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SenderKind {
    Human,
    Automated,
}

/// Decision table for one sender: a live sender_class fact outranks
/// the address heuristics — "person" is human, the machine vocab is
/// automated — then the sender's own address declaration, then the
/// cadence probe. Unknown fact values fall through to the heuristics;
/// writers only emit the four known ones.
fn sender_kind(fact: Option<&str>, address: &str, cadence_automated: bool) -> SenderKind {
    match fact {
        Some("person") => SenderKind::Human,
        Some("business") | Some("system") | Some("newsletter") => SenderKind::Automated,
        _ if automated_sender(address) => SenderKind::Automated,
        _ if cadence_automated => SenderKind::Automated,
        _ => SenderKind::Human,
    }
}

/// Effective sender_class value per message id: the canonical facts
/// precedence law via `effective_facts_by_kind`, narrowed to the
/// sender_class predicate. User authority is the STATUS — a promoted
/// row keeps source='model' and still outranks every model row.
fn effective_sender_classes(conn: &Connection) -> rusqlite::Result<HashMap<i64, String>> {
    let mut effective = HashMap::new();
    for fact in effective_facts_by_kind(conn, "message_meta")? {
        if fact.predicate == "sender_class" {
            if let Ok(message_id) = fact.subject.parse::<i64>() {
                effective.insert(message_id, fact.value);
            }
        }
    }
    Ok(effective)
}

/// Contact display names keyed by lowercase address (contact_name
/// facts resolve their own user-over-model precedence internally).
fn contact_name_map(conn: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    Ok(contact_display_names(conn)?
        .into_iter()
        .map(|(address, name)| (address.to_lowercase(), name))
        .collect())
}

/// High-volume, zero-reply senders behave like machines even when the
/// address reads human: at least CADENCE_VOLUME_MIN messages inside
/// the trailing CADENCE_WINDOW_DAYS and no own-sent message in any
/// conversation that also carries one of theirs. Both halves load
/// set-wide in two queries (senders lowercase everywhere, matching
/// `is_own`'s case-insensitive own-address matching).
struct Cadence {
    volume: HashMap<String, i64>,
    replied: HashSet<String>,
}

impl Cadence {
    fn load(conn: &Connection, now_unix: i64, own: &[String]) -> rusqlite::Result<Self> {
        let cutoff_s = now_unix - CADENCE_WINDOW_DAYS * SECONDS_PER_DAY;
        let mut volume = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT lower(sender), COUNT(*)
                   FROM messages
                  WHERE date_received > ? AND deleted = 0
                    AND sender IS NOT NULL AND sender != ''
                  GROUP BY lower(sender)",
            )?;
            let rows = stmt.query_map(params![cutoff_s], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (sender, count) = row?;
                volume.insert(sender, count);
            }
        }
        // No own addresses means no sent mail at all: zero reply
        // evidence by definition (and an empty IN list is not valid
        // SQL).
        let replied = if own.is_empty() {
            HashSet::new()
        } else {
            let placeholders = vec!["?"; own.len()].join(",");
            let sql = format!(
                "SELECT DISTINCT lower(s.sender)
                   FROM messages s
                   JOIN messages mine ON mine.conversation_id = s.conversation_id
                   JOIN mailboxes mb ON mb.mail_rowid = mine.mailbox_id
                  WHERE s.deleted = 0
                    AND s.conversation_id IS NOT NULL AND s.conversation_id > 0
                    AND mb.kind = 'sent'
                    AND lower(mine.sender) IN ({placeholders})"
            );
            let own_lower: Vec<String> = own.iter().map(|a| a.to_lowercase()).collect();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(own_lower.iter()), |row| {
                row.get::<_, String>(0)
            })?;
            rows.collect::<rusqlite::Result<HashSet<_>>>()?
        };
        Ok(Self { volume, replied })
    }

    fn automated(&self, address: &str) -> bool {
        let key = address.to_lowercase();
        self.volume
            .get(&key)
            .is_some_and(|&count| count >= CADENCE_VOLUME_MIN)
            && !self.replied.contains(&key)
    }
}

/// Sender classification: facts come from the preloaded map and the
/// cadence evidence from set-wide maps loaded once — no per-sender
/// SQL anywhere on the path.
struct SenderClassifier<'a> {
    facts: &'a HashMap<i64, String>,
    own_lower: HashSet<String>,
    cadence: Cadence,
    cache: HashMap<String, SenderKind>,
}

impl<'a> SenderClassifier<'a> {
    fn new(
        conn: &'a Connection,
        facts: &'a HashMap<i64, String>,
        now_unix_ms: i64,
    ) -> rusqlite::Result<Self> {
        let own = own_addresses(conn)?;
        let own_lower = own.iter().map(|a| a.to_lowercase()).collect();
        let cadence = Cadence::load(conn, now_unix_ms / 1000, &own)?;
        Ok(Self {
            facts,
            own_lower,
            cadence,
            cache: HashMap::new(),
        })
    }

    fn is_own(&self, address: &str) -> bool {
        self.own_lower.contains(&address.to_lowercase())
    }

    /// `ids_newest_first` are the sender's messages in scope: the
    /// newest message carrying a sender_class fact decides the sender,
    /// else the heuristics run on the address alone.
    fn kind(&mut self, address: &str, ids_newest_first: &[i64]) -> SenderKind {
        if let Some(kind) = self.cache.get(address) {
            return *kind;
        }
        let fact = ids_newest_first
            .iter()
            .find_map(|id| self.facts.get(id).map(String::as_str));
        let fact_decides = matches!(
            fact,
            Some("person") | Some("business") | Some("system") | Some("newsletter")
        );
        let cadence = if fact_decides || automated_sender(address) {
            false
        } else {
            self.cadence.automated(address)
        };
        let kind = sender_kind(fact, address, cadence);
        self.cache.insert(address.to_string(), kind);
        kind
    }
}

struct WindowMessage {
    message_id: i64,
    sender: String,
    subject: Option<String>,
    date_received: i64,
}

/// Own sent copies never become briefing rows: the window fetch
/// excludes sent mailboxes outright, so an alias beyond the
/// own-address cap cannot surface as "From people". Conversations
/// keep sent rows on purpose (direction and counts need them).
fn fetch_window(conn: &Connection, since_unix_ms: i64) -> rusqlite::Result<Vec<WindowMessage>> {
    let since_s = since_unix_ms.div_euclid(1000);
    let mut stmt = conn.prepare(
        "SELECT m.message_id, m.sender, m.subject, m.date_received
           FROM messages m
           JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
          WHERE m.deleted = 0
            AND m.sender IS NOT NULL AND m.sender != ''
            AND m.date_received > ?
            AND mb.kind != 'sent'
          ORDER BY m.date_received DESC, m.mail_rowid DESC
          LIMIT ?",
    )?;
    let rows = stmt.query_map(params![since_s, WINDOW_FETCH], |row| {
        Ok(WindowMessage {
            message_id: row.get(0)?,
            sender: row.get(1)?,
            subject: row.get(2)?,
            date_received: row.get(3)?,
        })
    })?;
    rows.collect()
}

/// The briefing over `since_unix_ms` (the watermark actually used).
/// The same message sitting in several mailboxes counts once; each
/// sender gets one row from their newest message, classified per the
/// sender rule.
pub(crate) fn briefing_doc(
    conn: &Connection,
    now_unix_ms: i64,
    since_unix_ms: i64,
) -> rusqlite::Result<BriefingDoc> {
    let facts = effective_sender_classes(conn)?;
    let names = contact_name_map(conn)?;
    let mut classifier = SenderClassifier::new(conn, &facts, now_unix_ms)?;

    let mut seen = HashSet::new();
    let mut per_sender: HashMap<String, Vec<WindowMessage>> = HashMap::new();
    for message in fetch_window(conn, since_unix_ms)? {
        if !seen.insert(message.message_id) {
            continue;
        }
        per_sender
            .entry(message.sender.clone())
            .or_default()
            .push(message);
    }

    let display = |sender: &str| -> String {
        names
            .get(&sender.to_lowercase())
            .cloned()
            .unwrap_or_else(|| sender.to_string())
    };

    let mut people: Vec<PersonRow> = Vec::new();
    let mut automated: Vec<AutomatedRow> = Vec::new();
    for (sender, messages) in &per_sender {
        if classifier.is_own(sender) {
            continue;
        }
        let ids: Vec<i64> = messages.iter().map(|m| m.message_id).collect();
        let newest = &messages[0];
        let count = messages.len() as u32;
        match classifier.kind(sender, &ids) {
            SenderKind::Human => people.push(PersonRow {
                sender: sender.clone(),
                display: display(sender),
                // The newest message's own subject, empty or not: the row
                // previews that exact message (conversations fall back to
                // the latest non-empty subject instead).
                subject: newest.subject.clone().unwrap_or_default(),
                message_count: count,
                message_id: newest.message_id.to_string(),
                date_unix_ms: newest.date_received * 1000,
            }),
            SenderKind::Automated => automated.push(AutomatedRow {
                sender: sender.clone(),
                display: display(sender),
                message_count: count,
                latest_subject: newest.subject.clone().unwrap_or_default(),
                latest_date_unix_ms: newest.date_received * 1000,
            }),
        }
    }

    people.sort_by(|a, b| {
        b.date_unix_ms
            .cmp(&a.date_unix_ms)
            .then_with(|| a.sender.cmp(&b.sender))
    });
    people.truncate(PEOPLE_CAP);
    automated.sort_by(|a, b| {
        b.message_count
            .cmp(&a.message_count)
            .then_with(|| b.latest_date_unix_ms.cmp(&a.latest_date_unix_ms))
            .then_with(|| a.sender.cmp(&b.sender))
    });
    automated.truncate(AUTOMATED_CAP);

    Ok(BriefingDoc {
        since_unix_ms,
        generated_at_unix_ms: now_unix_ms,
        people,
        automated,
    })
}

struct ThreadMessage {
    message_id: i64,
    sender: Option<String>,
    subject: Option<String>,
    recipients: Option<String>,
    date_received: i64,
}

/// Conversations with a message newer than the cutoff, most recently
/// active first (thread recency = its newest live message).
fn active_conversation_ids(conn: &Connection, cutoff_ms: i64) -> rusqlite::Result<Vec<i64>> {
    let cutoff_s = cutoff_ms.div_euclid(1000);
    let mut stmt = conn.prepare(
        "SELECT conversation_id FROM messages
          WHERE deleted = 0
            AND conversation_id IS NOT NULL AND conversation_id > 0
            AND date_received > ?
          GROUP BY conversation_id
          ORDER BY MAX(date_received) DESC
          LIMIT ?",
    )?;
    let rows = stmt.query_map(params![cutoff_s, CANDIDATE_CONVERSATIONS as i64], |r| {
        r.get(0)
    })?;
    rows.collect()
}

/// Thread rows for the candidate conversations, fetched newest
/// candidate first under one shared row ceiling: overflow trims the
/// least-recent threads' oldest rows, never a whole most-recent
/// thread. Within a conversation rows stay (date_received,
/// mail_rowid)-ascending; an undated member (import-only shape)
/// reads as epoch 0 — oldest, never a NULL crash.
fn fetch_threads(conn: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<(i64, ThreadMessage)>> {
    let mut stmt = conn.prepare(
        "SELECT message_id, sender, subject, recipients, COALESCE(date_received, 0)
           FROM messages
          WHERE deleted = 0 AND conversation_id = ?1
          ORDER BY COALESCE(date_received, 0), mail_rowid
          LIMIT ?2",
    )?;
    let mut out = Vec::new();
    let mut remaining = THREAD_ROWS_FETCH;
    for &conversation_id in ids {
        if remaining <= 0 {
            break;
        }
        let rows: Vec<ThreadMessage> = stmt
            .query_map(params![conversation_id, remaining], |row| {
                Ok(ThreadMessage {
                    message_id: row.get(0)?,
                    sender: row.get(1)?,
                    subject: row.get(2)?,
                    recipients: row.get(3)?,
                    date_received: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        remaining -= rows.len() as i64;
        out.extend(rows.into_iter().map(|message| (conversation_id, message)));
    }
    Ok(out)
}

/// Active conversations, Apple Mail threading untouched: a thread
/// surfaces when it has a message inside the ACTIVE_WINDOW_DAYS and
/// at least one in-window message from a human-classified non-own
/// sender — the gate that keeps notification threads out.
pub(crate) fn conversations_doc(
    conn: &Connection,
    now_unix_ms: i64,
) -> rusqlite::Result<ConversationsDoc> {
    let cutoff_ms = now_unix_ms - ACTIVE_WINDOW_DAYS * MS_PER_DAY;
    let facts = effective_sender_classes(conn)?;
    let names = contact_name_map(conn)?;
    let mut classifier = SenderClassifier::new(conn, &facts, now_unix_ms)?;

    let mut by_conversation: HashMap<i64, Vec<ThreadMessage>> = HashMap::new();
    for (conversation_id, message) in
        fetch_threads(conn, &active_conversation_ids(conn, cutoff_ms)?)?
    {
        by_conversation
            .entry(conversation_id)
            .or_default()
            .push(message);
    }

    let display = |address: &str| -> String {
        names
            .get(&address.to_lowercase())
            .cloned()
            .unwrap_or_else(|| address.to_string())
    };

    let mut rows: Vec<ConversationRow> = Vec::new();
    for (conversation_id, thread) in &by_conversation {
        let mut seen = HashSet::new();
        let deduped: Vec<&ThreadMessage> = thread
            .iter()
            .filter(|m| seen.insert(m.message_id))
            .collect();
        let Some(last) = deduped.last() else {
            continue;
        };

        let mut in_window_senders: HashMap<&str, Vec<i64>> = HashMap::new();
        for message in deduped.iter().rev() {
            if message.date_received * 1000 <= cutoff_ms {
                continue;
            }
            if let Some(sender) = message.sender.as_deref().filter(|s| !s.is_empty()) {
                if !classifier.is_own(sender) {
                    in_window_senders
                        .entry(sender)
                        .or_default()
                        .push(message.message_id);
                }
            }
        }
        let mut human_signal = false;
        for (sender, ids) in &in_window_senders {
            if classifier.kind(sender, ids) == SenderKind::Human {
                human_signal = true;
                break;
            }
        }
        if !human_signal {
            continue;
        }

        let subject = deduped
            .iter()
            .rev()
            .find_map(|m| m.subject.clone().filter(|s| !s.is_empty()))
            .unwrap_or_default();

        let mut order: Vec<String> = Vec::new();
        let mut seen_addresses: HashSet<String> = HashSet::new();
        for message in deduped.iter() {
            let mut record = |address: &str| {
                let address = address.trim();
                if !address.is_empty() && seen_addresses.insert(address.to_lowercase()) {
                    order.push(address.to_string());
                }
            };
            if let Some(sender) = message.sender.as_deref().filter(|s| !s.is_empty()) {
                if !classifier.is_own(sender) {
                    record(sender);
                }
            }
            if let Some(recipients) = message.recipients.as_deref() {
                for address in recipients.split_whitespace() {
                    if !classifier.is_own(address) {
                        record(address);
                    }
                }
            }
        }
        let participants: Vec<Participant> = order
            .iter()
            .take(4)
            .map(|address| Participant {
                address: address.clone(),
                display: display(address),
            })
            .collect();

        rows.push(ConversationRow {
            conversation_id: conversation_id.to_string(),
            subject,
            participant_count: order.len() as u32,
            participants,
            message_count: deduped.len() as u32,
            last_date_unix_ms: last.date_received * 1000,
            last_direction: match last.sender.as_deref() {
                Some(sender) if classifier.is_own(sender) => "out".to_string(),
                _ => "in".to_string(),
            },
        });
    }

    rows.sort_by(|a, b| {
        b.last_date_unix_ms
            .cmp(&a.last_date_unix_ms)
            // ids are numeric text: "9" must sort before "10"
            .then_with(|| {
                let a_id = a.conversation_id.parse::<i64>().unwrap_or(0);
                let b_id = b.conversation_id.parse::<i64>().unwrap_or(0);
                a_id.cmp(&b_id)
            })
    });
    rows.truncate(CONVERSATIONS_CAP);
    Ok(ConversationsDoc {
        conversations: rows,
    })
}

// ---- Tauri commands ----

/// "Since you last looked" as one composed read-compute-advance
/// pass: the window comes from the PREVIOUS watermark (first run
/// falls back to the trailing day), the doc computes from it, and
/// only a successful compute advances the watermark — so a window is
/// never observed twice and a failure never burns one. Returns the
/// doc plus the watermark now in force.
pub(crate) fn briefing_snapshot(
    conn: &Connection,
    now_unix_ms: i64,
) -> rusqlite::Result<(BriefingDoc, i64)> {
    let previous = read_watermark(conn)?;
    let since = previous.unwrap_or(now_unix_ms - FIRST_RUN_WINDOW_HOURS * MS_PER_HOUR);
    let doc = briefing_doc(conn, now_unix_ms, since)?;
    let watermark = advance_watermark(conn, now_unix_ms)?;
    Ok((doc, watermark))
}

/// Fixed error strings only — rusqlite messages can embed SQL.
#[tauri::command]
pub async fn briefing(state: tauri::State<'_, Store>) -> Result<BriefingDoc, String> {
    let guard = state.inner.lock().unwrap();
    let Some(conn) = guard.conn.as_ref() else {
        return Err("store inactive".to_string());
    };
    briefing_snapshot(conn, super::now_unix_ms() as i64)
        .map(|(doc, _)| doc)
        .map_err(|_| "briefing failed".to_string())
}

/// Active-conversation listing; read-only, no watermark involved.
#[tauri::command]
pub async fn conversations(state: tauri::State<'_, Store>) -> Result<ConversationsDoc, String> {
    let guard = state.inner.lock().unwrap();
    let Some(conn) = guard.conn.as_ref() else {
        return Err("store inactive".to_string());
    };
    conversations_doc(conn, super::now_unix_ms() as i64)
        .map_err(|_| "conversations failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::fixture;
    use crate::store::facts::{record_aggregate_facts, record_model_facts, Fact, FactStatus};
    use crate::store::schema;
    use crate::store::sync::sync_with;
    use crate::store::testutil::scratch;

    struct Harness {
        dir: std::path::PathBuf,
        conn: Connection,
    }

    fn synced(tag: &str) -> Harness {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        drop(fix);
        Harness { dir, conn }
    }

    /// One day past the fixture's newest message (1740000700): the
    /// 24-hour fallback window excludes every fixture message while
    /// the 14-day conversation window still sees them.
    const NOW_S: i64 = 1_740_100_000;
    const NOW_MS: i64 = NOW_S * 1000;

    #[derive(Default)]
    struct Seed<'a> {
        message_id: i64,
        sender: Option<&'a str>,
        recipients: Option<&'a str>,
        subject: Option<&'a str>,
        date_sent: i64,
        date_received: i64,
        conversation_id: Option<i64>,
        sent: bool,
        deleted: bool,
        read: bool,
    }

    fn at(message_id: i64, date_received: i64) -> Seed<'static> {
        Seed {
            message_id,
            date_sent: date_received,
            date_received,
            ..Default::default()
        }
    }

    /// Mailbox 1 is the fixture INBOX, mailbox 2 its Sent Messages —
    /// sent copies from b@example.test feed own_addresses.
    fn seed(conn: &Connection, s: Seed<'_>) {
        conn.execute(
            "INSERT INTO messages
               (mailbox_id, message_id, sender, recipients, subject, date_sent, date_received,
                read, flagged, deleted, conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10)",
            params![
                if s.sent { 2 } else { 1 },
                s.message_id,
                s.sender,
                s.recipients,
                s.subject,
                s.date_sent,
                s.date_received,
                s.read,
                s.deleted,
                s.conversation_id
            ],
        )
        .unwrap();
    }

    fn sender_class_fact(message_id: i64, value: &str) -> Fact {
        Fact {
            kind: "message_meta".to_string(),
            subject: message_id.to_string(),
            predicate: "sender_class".to_string(),
            value: value.to_string(),
            status: FactStatus::Candidate,
            evidence: vec![],
        }
    }

    fn land_fact(conn: &Connection, fact: Fact) {
        let message_id: i64 = fact.subject.parse().unwrap();
        record_model_facts(
            conn,
            message_id,
            Some(message_id),
            1,
            Some("briefing-test"),
            None,
            &[fact],
            1_000,
        )
        .unwrap();
    }

    /// Turn an existing fact row into a user word: the status and
    /// recency stamp a user decision carries.
    fn set_user_status(conn: &Connection, fact_id: i64, status: FactStatus, now_unix_ms: i64) {
        let changed = conn
            .execute(
                "UPDATE facts SET status = ?1, created_at_unix_ms = ?2 WHERE id = ?3",
                params![status.as_str(), now_unix_ms, fact_id],
            )
            .unwrap();
        assert_eq!(changed, 1);
    }

    fn land_contact(conn: &Connection, address: &str, name: &str) {
        record_aggregate_facts(
            conn,
            "briefing-test",
            1,
            &[Fact {
                kind: "contact_name".to_string(),
                subject: address.to_string(),
                predicate: "display_name".to_string(),
                value: name.to_string(),
                status: FactStatus::AutoAccepted,
                evidence: vec![],
            }],
            1_000,
        )
        .unwrap();
    }

    // ---- classification table ----

    #[test]
    fn sender_kind_fact_then_heuristics() {
        use SenderKind::{Automated, Human};
        assert_eq!(
            sender_kind(Some("person"), "noreply@machines.example", true),
            Human
        );
        for value in ["business", "system", "newsletter"] {
            assert_eq!(
                sender_kind(Some(value), "friend@humans.example", false),
                Automated
            );
        }
        assert_eq!(
            sender_kind(None, "noreply@machines.example", false),
            Automated
        );
        assert_eq!(sender_kind(None, "friend@humans.example", true), Automated);
        assert_eq!(sender_kind(None, "friend@humans.example", false), Human);
        // Unknown fact values are not writer vocabulary: heuristics decide.
        assert_eq!(
            sender_kind(Some("guessed"), "friend@humans.example", false),
            Human
        );
        assert_eq!(
            sender_kind(Some("guessed"), "friend@humans.example", true),
            Automated
        );
    }

    // ---- watermark ----

    #[test]
    fn watermark_is_absent_until_advanced_and_advance_is_monotonic() {
        let h = synced("watermark");
        assert_eq!(read_watermark(&h.conn).unwrap(), None);
        h.conn
            .execute(
                "INSERT INTO meta (k, v) VALUES ('briefing_watermark_unix_ms', 'junk')",
                [],
            )
            .unwrap();
        assert_eq!(
            read_watermark(&h.conn).unwrap(),
            None,
            "an unparseable stamp degrades to the fallback, never to a panic"
        );
        assert_eq!(advance_watermark(&h.conn, 5_000).unwrap(), 5_000);
        assert_eq!(read_watermark(&h.conn).unwrap(), Some(5_000));
        assert_eq!(advance_watermark(&h.conn, 9_000).unwrap(), 9_000);
        assert_eq!(read_watermark(&h.conn).unwrap(), Some(9_000));
        assert_eq!(
            advance_watermark(&h.conn, 7_000).unwrap(),
            9_000,
            "a clock step-back cannot re-open an already-consumed window"
        );
        assert_eq!(read_watermark(&h.conn).unwrap(), Some(9_000));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    // ---- briefing ----

    #[test]
    fn first_run_fallback_window_is_24_hours() {
        let h = synced("fallback-window");
        let since = NOW_MS - FIRST_RUN_WINDOW_HOURS * MS_PER_HOUR;
        let doc = briefing_doc(&h.conn, NOW_MS, since).unwrap();
        assert_eq!(doc.since_unix_ms, since);
        assert_eq!(doc.generated_at_unix_ms, NOW_MS);
        assert!(doc.people.is_empty() && doc.automated.is_empty());

        seed(
            &h.conn,
            Seed {
                sender: Some("fresh@humans.example"),
                ..at(5001, NOW_S - 3_600)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, since).unwrap();
        assert_eq!(doc.people.len(), 1);
        assert_eq!(doc.people[0].sender, "fresh@humans.example");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn briefing_snapshot_never_observes_a_window_twice() {
        let h = synced("snapshot-chain");
        seed(
            &h.conn,
            Seed {
                sender: Some("fresh@humans.example"),
                subject: Some("first window only"),
                ..at(5401, NOW_S - 3_600)
            },
        );
        let (doc1, mark1) = briefing_snapshot(&h.conn, NOW_MS).unwrap();
        assert_eq!(
            doc1.since_unix_ms,
            NOW_MS - FIRST_RUN_WINDOW_HOURS * MS_PER_HOUR
        );
        assert_eq!(mark1, NOW_MS);
        assert_eq!(doc1.people[0].sender, "fresh@humans.example");

        let later = NOW_MS + MS_PER_HOUR;
        let (doc2, mark2) = briefing_snapshot(&h.conn, later).unwrap();
        assert_eq!(
            doc2.since_unix_ms, NOW_MS,
            "the second window starts where the first advanced to"
        );
        assert_eq!(mark2, later);
        assert!(
            doc2.people
                .iter()
                .all(|row| row.sender != "fresh@humans.example"),
            "a message inside the first window is never re-served"
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn failed_snapshot_compute_leaves_the_watermark_untouched() {
        let h = synced("snapshot-failure");
        let seeded_mark = NOW_MS - 10 * MS_PER_HOUR;
        assert_eq!(
            advance_watermark(&h.conn, seeded_mark).unwrap(),
            seeded_mark
        );
        h.conn.execute("DROP TABLE messages", []).unwrap();
        assert!(briefing_snapshot(&h.conn, NOW_MS).is_err());
        assert_eq!(read_watermark(&h.conn).unwrap(), Some(seeded_mark));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn snapshot_watermark_read_failure_propagates_instead_of_degrading() {
        let h = synced("snapshot-read-fail");
        h.conn.execute("DROP TABLE meta", []).unwrap();
        // A transient read error must fail the briefing, not narrow
        // the window to the 24-hour fallback and burn the watermark.
        assert!(briefing_snapshot(&h.conn, NOW_MS).is_err());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn people_and_automated_split_with_display_fallback() {
        let h = synced("split");
        land_contact(&h.conn, "a@example.test", "Alice Aster");
        seed(
            &h.conn,
            Seed {
                sender: Some("c@humans.example"),
                subject: Some("plain note"),
                ..at(5002, NOW_S - 3_600)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("noreply@machines.example"),
                subject: Some("first receipt"),
                ..at(5003, NOW_S - 2_000)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("noreply@machines.example"),
                subject: Some("second receipt"),
                ..at(5004, NOW_S - 1_000)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("seen@humans.example"),
                subject: Some("already read"),
                read: true,
                ..at(5007, NOW_S - 1_500)
            },
        );

        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.people.len(), 3);
        assert_eq!(doc.people[0].sender, "seen@humans.example");
        // The window is watermark-gated only; read status never filters it.
        assert_eq!(doc.people[1].sender, "c@humans.example");
        assert_eq!(doc.people[1].display, "c@humans.example");
        assert_eq!(doc.people[1].subject, "plain note");
        assert_eq!(doc.people[2].sender, "a@example.test");
        assert_eq!(doc.people[2].display, "Alice Aster");
        assert_eq!(doc.people[2].message_id, "1002");
        assert_eq!(doc.automated.len(), 1);
        assert_eq!(doc.automated[0].sender, "noreply@machines.example");
        assert_eq!(doc.automated[0].message_count, 2);
        assert_eq!(doc.automated[0].latest_subject, "second receipt");
        assert_eq!(doc.automated[0].latest_date_unix_ms, (NOW_S - 1_000) * 1000);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn own_senders_never_become_rows() {
        let h = synced("own-skip");
        // b@example.test owns the sent mailbox via fixture message 1003.
        seed(
            &h.conn,
            Seed {
                sender: Some("b@example.test"),
                subject: Some("note to self"),
                ..at(5005, NOW_S - 100)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert!(doc.people.iter().all(|row| row.sender != "b@example.test"));
        assert!(doc
            .automated
            .iter()
            .all(|row| row.sender != "b@example.test"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Six aliases in the sent mailbox plus the fixture's own sender
    /// exceed the own_addresses LIMIT-5 cap: a6 and b are NOT own by
    /// classification, and only the sent-mailbox exclusion keeps
    /// their sent copies out of "From people".
    #[test]
    fn sent_mailbox_rows_are_excluded_from_the_briefing_window() {
        let h = synced("sent-excluded");
        for i in 1..=6 {
            seed(
                &h.conn,
                Seed {
                    sender: Some(&format!("a{i}@aliases.test")),
                    subject: Some("from an alias"),
                    sent: true,
                    ..at(5300 + i, NOW_S - 100 - i)
                },
            );
        }
        seed(
            &h.conn,
            Seed {
                sender: Some("inbox@humans.example"),
                subject: Some("control row"),
                ..at(5310, NOW_S - 50)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        for sender in ["a6@aliases.test", "b@example.test"] {
            assert!(
                doc.people.iter().all(|row| row.sender != sender),
                "{sender} must not surface from a sent-mailbox row"
            );
            assert!(doc.automated.iter().all(|row| row.sender != sender));
        }
        assert_eq!(doc.people[0].sender, "inbox@humans.example");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn one_row_per_sender_counts_the_window() {
        let h = synced("sender-dedupe");
        for (id, subject, at_s) in [
            (5101, Some("oldest"), 300),
            (5102, Some("middle"), 200),
            (5103, Some("newest subject"), 100),
        ] {
            seed(
                &h.conn,
                Seed {
                    sender: Some("chatty@humans.example"),
                    subject,
                    ..at(id, NOW_S - at_s)
                },
            );
        }
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        let chatty: Vec<&PersonRow> = doc
            .people
            .iter()
            .filter(|row| row.sender == "chatty@humans.example")
            .collect();
        assert_eq!(chatty.len(), 1);
        assert_eq!(chatty[0].message_count, 3);
        assert_eq!(chatty[0].subject, "newest subject");
        assert_eq!(chatty[0].message_id, "5103");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn deleted_messages_are_excluded() {
        let h = synced("deleted-excluded");
        seed(
            &h.conn,
            Seed {
                sender: Some("zombie@humans.example"),
                deleted: true,
                ..at(5104, NOW_S - 100)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert!(doc
            .people
            .iter()
            .all(|row| row.sender != "zombie@humans.example"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn duplicated_message_ids_count_once() {
        let h = synced("briefing-dedupe");
        for _ in 0..2 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("dup@humans.example"),
                    ..at(5105, NOW_S - 100)
                },
            );
        }
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        let dup: Vec<&PersonRow> = doc
            .people
            .iter()
            .filter(|row| row.sender == "dup@humans.example")
            .collect();
        assert_eq!(dup.len(), 1);
        assert_eq!(dup[0].message_count, 1);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn high_volume_no_reply_sender_is_automated_by_cadence() {
        let h = synced("cadence");
        for i in 0..10 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("hello@brand.example"),
                    subject: Some("offer"),
                    ..at(6000 + i, NOW_S - 100 - i)
                },
            );
        }
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert!(doc
            .people
            .iter()
            .all(|row| row.sender != "hello@brand.example"));
        assert_eq!(doc.automated[0].sender, "hello@brand.example");
        assert_eq!(doc.automated[0].message_count, 10);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn cadence_volume_below_minimum_stays_human() {
        let h = synced("cadence-low-volume");
        for i in 0..9 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("hello@brand.example"),
                    ..at(6100 + i, NOW_S - 100 - i)
                },
            );
        }
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.people[0].sender, "hello@brand.example");
        assert!(doc.automated.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn cadence_sender_with_reply_evidence_stays_human() {
        let h = synced("cadence-replied");
        for i in 0..10 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("hello@brand.example"),
                    conversation_id: Some(900),
                    ..at(6200 + i, NOW_S - 100 - i)
                },
            );
        }
        seed(
            &h.conn,
            Seed {
                sender: Some("b@example.test"),
                sent: true,
                conversation_id: Some(900),
                ..at(6299, NOW_S - 50)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.people[0].sender, "hello@brand.example");
        assert!(doc.automated.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The own-address match in the reply-evidence query is
    /// case-insensitive, mirroring is_own: a mixed-case alias in the
    /// sent mailbox still counts as the user replying.
    #[test]
    fn cadence_reply_evidence_matches_own_addresses_case_insensitively() {
        let h = synced("cadence-case-reply");
        for i in 0..10 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("hello@brand.example"),
                    conversation_id: Some(901),
                    ..at(6400 + i, NOW_S - 100 - i)
                },
            );
        }
        seed(
            &h.conn,
            Seed {
                sender: Some("B@Example.Test"),
                sent: true,
                conversation_id: Some(901),
                ..at(6499, NOW_S - 50)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.people[0].sender, "hello@brand.example");
        assert!(doc.automated.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Volume counts key on the lowercased sender, so casing variants
    /// of one address pool into a single cadence judgment.
    #[test]
    fn cadence_volume_merges_casing_variants() {
        let h = synced("cadence-case-volume");
        for i in 0..5 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("hello@brand.example"),
                    ..at(6600 + i, NOW_S - 100 - i)
                },
            );
            seed(
                &h.conn,
                Seed {
                    sender: Some("HELLO@BRAND.EXAMPLE"),
                    ..at(6650 + i, NOW_S - 100 - i)
                },
            );
        }
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert!(doc
            .people
            .iter()
            .all(|row| !row.sender.eq_ignore_ascii_case("hello@brand.example")));
        let variants: Vec<&str> = doc
            .automated
            .iter()
            .map(|row| row.sender.as_str())
            .collect();
        assert!(variants.contains(&"hello@brand.example"));
        assert!(variants.contains(&"HELLO@BRAND.EXAMPLE"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A promoted fact keeps source='model' while carrying a user
    /// STATUS: the precedence law counts it as a user word (source
    /// alone would miss it), so it outranks every later model row and
    /// a rejection hides the key outright.
    #[test]
    fn promoted_user_word_decides_sender_class() {
        let h = synced("fact-promoted");
        seed(
            &h.conn,
            Seed {
                sender: Some("friend@humans.example"),
                subject: Some("lunch"),
                ..at(7101, NOW_S - 50)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("plain@humans.example"),
                ..at(7102, NOW_S - 60)
            },
        );
        // Two live model rows on the same key: the second lands from a
        // different message so the first survives the supersede pass.
        land_fact(&h.conn, sender_class_fact(7101, "newsletter"));
        record_model_facts(
            &h.conn,
            7200,
            Some(7200),
            1,
            Some("briefing-test"),
            None,
            &[sender_class_fact(7101, "person")],
            2_000,
        )
        .unwrap();
        let fact_id: i64 = h
            .conn
            .query_row(
                "SELECT id FROM facts WHERE value = 'newsletter' AND status != 'superseded'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        set_user_status(&h.conn, fact_id, FactStatus::UserConfirmed, 3_000);
        let classes = effective_sender_classes(&h.conn).unwrap();
        assert_eq!(classes.get(&7101).map(String::as_str), Some("newsletter"));

        land_fact(&h.conn, sender_class_fact(7102, "system"));
        let fact_id: i64 = h
            .conn
            .query_row(
                "SELECT id FROM facts WHERE subject = '7102' AND status != 'superseded'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        set_user_status(&h.conn, fact_id, FactStatus::UserRejected, 4_000);
        assert!(!effective_sender_classes(&h.conn)
            .unwrap()
            .contains_key(&7102));

        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.automated[0].sender, "friend@humans.example");
        assert!(doc
            .people
            .iter()
            .any(|row| row.sender == "plain@humans.example"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn sender_class_fact_outranks_address_heuristics() {
        let h = synced("fact-precedence");
        seed(
            &h.conn,
            Seed {
                sender: Some("friend@humans.example"),
                subject: Some("lunch"),
                ..at(7001, NOW_S - 50)
            },
        );
        land_fact(&h.conn, sender_class_fact(7001, "newsletter"));
        seed(
            &h.conn,
            Seed {
                sender: Some("noreply@machines.example"),
                ..at(7002, NOW_S - 60)
            },
        );
        land_fact(&h.conn, sender_class_fact(7002, "person"));

        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert!(doc
            .people
            .iter()
            .all(|row| row.sender != "friend@humans.example"));
        assert_eq!(doc.automated[0].sender, "friend@humans.example");
        assert!(doc
            .automated
            .iter()
            .all(|row| row.sender != "noreply@machines.example"));
        assert!(doc
            .people
            .iter()
            .any(|row| row.sender == "noreply@machines.example"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn caps_bound_both_briefing_sections() {
        let h = synced("briefing-caps");
        for i in 0..25 {
            seed(
                &h.conn,
                Seed {
                    sender: Some(&format!("p{i}@humans.example")),
                    ..at(8000 + i, NOW_S - 10 - i)
                },
            );
            seed(
                &h.conn,
                Seed {
                    sender: Some(&format!("noreply{i}@machines.example")),
                    ..at(8100 + i, NOW_S - 20 - i)
                },
            );
        }
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.people.len(), PEOPLE_CAP);
        assert_eq!(doc.automated.len(), AUTOMATED_CAP);
        assert_eq!(doc.people[0].sender, "p0@humans.example");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn briefing_json_is_snake_case_with_string_ids() {
        let h = synced("briefing-json");
        seed(
            &h.conn,
            Seed {
                sender: Some("json@humans.example"),
                ..at(8300, NOW_S - 100)
            },
        );
        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        let value = serde_json::to_value(&doc).unwrap();
        assert!(value["since_unix_ms"].is_i64());
        assert!(value["generated_at_unix_ms"].is_i64());
        let person = serde_json::to_value(&doc.people[0]).unwrap();
        assert!(person["message_id"].is_string());
        assert!(person["message_count"].is_u64());
        assert!(person["date_unix_ms"].is_i64());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    // ---- conversations ----

    #[test]
    fn conversations_baseline_shape_on_fixture() {
        let h = synced("conv-baseline");
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        assert_eq!(doc.conversations.len(), 1);
        let row = &doc.conversations[0];
        assert_eq!(row.conversation_id, "1");
        assert_eq!(row.subject, "Hello");
        assert_eq!(row.message_count, 2);
        assert_eq!(row.participant_count, 2);
        let mut addresses: Vec<&str> = row
            .participants
            .iter()
            .map(|p| p.address.as_str())
            .collect();
        addresses.sort_unstable();
        assert_eq!(addresses, vec!["a@example.test", "c@example.test"]);
        assert_eq!(row.last_direction, "in");
        assert_eq!(row.last_date_unix_ms, 1_740_000_300_000);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A NULL date_received member (import-only shape; Apple always
    /// writes dates) renders as epoch-0 instead of failing the whole
    /// conversations command.
    #[test]
    fn null_date_member_renders_as_oldest_without_failing() {
        let h = synced("conv-null-date");
        seed(
            &h.conn,
            Seed {
                sender: Some("nd@humans.example"),
                subject: Some("null dated"),
                conversation_id: Some(105),
                ..at(9601, NOW_S - 100)
            },
        );
        h.conn
            .execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, conversation_id, date_received)
                 VALUES (1, 9602, 'nd@humans.example', 105, NULL)",
                [],
            )
            .unwrap();
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let row = doc
            .conversations
            .iter()
            .find(|row| row.conversation_id == "105")
            .unwrap();
        assert_eq!(row.message_count, 2);
        assert_eq!(row.last_date_unix_ms, (NOW_S - 100) * 1000);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn same_sender_in_two_threads_yields_two_rows() {
        let h = synced("conv-two-threads");
        for (id, subject, conversation) in [(9101, "Thread A", 101), (9102, "Thread B", 102)] {
            seed(
                &h.conn,
                Seed {
                    sender: Some("f@humans.example"),
                    subject: Some(subject),
                    conversation_id: Some(conversation),
                    ..at(id, NOW_S - 100)
                },
            );
        }
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let rows: Vec<&ConversationRow> = doc
            .conversations
            .iter()
            .filter(|row| {
                !row.participants.is_empty() && row.participants[0].address == "f@humans.example"
            })
            .collect();
        assert_eq!(rows.len(), 2);
        let mut subjects: Vec<&str> = rows.iter().map(|row| row.subject.as_str()).collect();
        subjects.sort_unstable();
        assert_eq!(subjects, vec!["Thread A", "Thread B"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn group_thread_collects_participants_in_first_appearance_order() {
        let h = synced("conv-group");
        land_contact(&h.conn, "g1@humans.example", "Group One");
        seed(
            &h.conn,
            Seed {
                sender: Some("g1@humans.example"),
                subject: Some("planning"),
                conversation_id: Some(103),
                ..at(9201, NOW_S - 500)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("g2@humans.example"),
                recipients: Some("g1@humans.example extra@humans.example"),
                conversation_id: Some(103),
                ..at(9202, NOW_S - 400)
            },
        );
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let row = doc
            .conversations
            .iter()
            .find(|row| {
                row.participants
                    .first()
                    .is_some_and(|p| p.address == "g1@humans.example")
            })
            .unwrap();
        assert_eq!(row.participant_count, 3);
        let addresses: Vec<&str> = row
            .participants
            .iter()
            .map(|p| p.address.as_str())
            .collect();
        assert_eq!(
            addresses,
            vec![
                "g1@humans.example",
                "g2@humans.example",
                "extra@humans.example"
            ]
        );
        assert_eq!(row.participants[0].display, "Group One");
        assert_eq!(row.participants[1].display, "g2@humans.example");
        assert_eq!(row.message_count, 2);
        assert_eq!(row.last_direction, "in");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn automated_only_threads_are_excluded() {
        let h = synced("conv-automated-only");
        seed(
            &h.conn,
            Seed {
                sender: Some("noreply@machines.example"),
                subject: Some("build failed"),
                conversation_id: Some(104),
                ..at(9301, NOW_S - 100)
            },
        );
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        assert!(doc
            .conversations
            .iter()
            .all(|row| row.subject != "build failed"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn threads_with_only_old_messages_are_excluded() {
        let h = synced("conv-old-thread");
        seed(
            &h.conn,
            Seed {
                sender: Some("old@humans.example"),
                subject: Some("ancient"),
                conversation_id: Some(105),
                ..at(9401, NOW_S - ACTIVE_WINDOW_DAYS * 86_400 - 1_000)
            },
        );
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        assert!(doc.conversations.iter().all(|row| row.subject != "ancient"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn last_direction_is_out_when_the_user_answered_last() {
        let h = synced("conv-direction");
        seed(
            &h.conn,
            Seed {
                sender: Some("h@humans.example"),
                subject: Some("question"),
                conversation_id: Some(106),
                ..at(9501, NOW_S - 500)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("b@example.test"),
                sent: true,
                conversation_id: Some(106),
                ..at(9502, NOW_S - 100)
            },
        );
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let row = doc
            .conversations
            .iter()
            .find(|row| row.subject == "question")
            .unwrap();
        assert_eq!(row.last_direction, "out");
        assert!(row
            .participants
            .iter()
            .all(|p| p.address != "b@example.test"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn unthreaded_messages_are_excluded() {
        let h = synced("conv-orphans");
        seed(
            &h.conn,
            Seed {
                sender: Some("orphan@humans.example"),
                subject: Some("no thread"),
                ..at(9601, NOW_S - 100)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("zero@humans.example"),
                subject: Some("zero sentinel"),
                conversation_id: Some(0),
                ..at(9602, NOW_S - 100)
            },
        );
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        assert!(doc
            .conversations
            .iter()
            .all(|row| row.subject != "no thread"));
        assert!(doc
            .conversations
            .iter()
            .all(|row| row.subject != "zero sentinel"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn subject_falls_back_to_the_latest_non_empty() {
        let h = synced("conv-subject-fallback");
        seed(
            &h.conn,
            Seed {
                sender: Some("subj@humans.example"),
                subject: Some("real subject"),
                conversation_id: Some(107),
                ..at(9701, NOW_S - 500)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("subj@humans.example"),
                subject: Some(""),
                conversation_id: Some(107),
                ..at(9702, NOW_S - 100)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("subj@humans.example"),
                conversation_id: Some(107),
                ..at(9703, NOW_S - 50)
            },
        );
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let row = doc
            .conversations
            .iter()
            .find(|row| row.message_count == 3)
            .unwrap();
        assert_eq!(row.subject, "real subject");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn duplicated_thread_messages_count_once() {
        let h = synced("conv-dedupe");
        for _ in 0..2 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("dup@humans.example"),
                    subject: Some("counted once"),
                    conversation_id: Some(108),
                    ..at(9801, NOW_S - 100)
                },
            );
        }
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let row = doc
            .conversations
            .iter()
            .find(|row| row.subject == "counted once")
            .unwrap();
        assert_eq!(row.message_count, 1);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn conversations_cap_binds_at_fifty() {
        let h = synced("conv-caps");
        for i in 0..55 {
            seed(
                &h.conn,
                Seed {
                    sender: Some(&format!("t{i}@humans.example")),
                    conversation_id: Some(200 + i),
                    ..at(9900 + i, NOW_S - i)
                },
            );
        }
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        assert_eq!(doc.conversations.len(), CONVERSATIONS_CAP);
        let dates: Vec<i64> = doc
            .conversations
            .iter()
            .map(|row| row.last_date_unix_ms)
            .collect();
        let mut sorted = dates.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(dates, sorted, "rows arrive newest-thread-first");
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Equal-recency threads tiebreak on the numeric conversation id:
    /// text order would put "10" before "9".
    #[test]
    fn conversation_tiebreak_sorts_ids_numerically() {
        let h = synced("conv-tiebreak");
        for (id, conversation) in [(9901, 9), (9902, 10)] {
            seed(
                &h.conn,
                Seed {
                    sender: Some(&format!("t{id}@humans.example")),
                    subject: Some("same instant"),
                    conversation_id: Some(conversation),
                    ..at(id, NOW_S - 100)
                },
            );
        }
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let tiebroken: Vec<&str> = doc
            .conversations
            .iter()
            .filter(|row| row.subject == "same instant")
            .map(|row| row.conversation_id.as_str())
            .collect();
        assert_eq!(tiebroken, vec!["9", "10"]);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn conversations_json_is_snake_case_with_string_ids() {
        let h = synced("conv-json");
        let doc = conversations_doc(&h.conn, NOW_MS).unwrap();
        let row = serde_json::to_value(&doc.conversations[0]).unwrap();
        assert!(row["conversation_id"].is_string());
        assert!(row["participant_count"].is_u64());
        assert!(row["message_count"].is_u64());
        assert!(row["last_date_unix_ms"].is_i64());
        assert!(row["last_direction"].is_string());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }
}
