//! Briefing and active-conversation reads for the HUD: deterministic
//! SQL over the mirror, no model on the path. The mirror stores
//! Apple Mail's unix-SECOND dates; the wire contract is unix
//! MILLISECONDS, so every comparison happens in the ms domain
//! (`date_received * 1000` against an ms bound) and rows serialize
//! ms dates and 63-bit ids as strings/numbers the frontend can hold.
//!
//! The briefing watermark ("since you last looked") is read and
//! advanced under the store lock in one pass — the read computes the
//! window from the PREVIOUS watermark, the write moves it to now.
//!
//! PRIVACY: rows carry sender addresses, subjects, and display names
//! — message-derived data that lives in the payload only and never
//! reaches logs or error strings.

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;

use crate::ask::executor::own_addresses;
use crate::ask::identity::automated_sender;
use crate::store::facts::contact_display_names;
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

pub(crate) fn advance_watermark(conn: &Connection, now_unix_ms: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO meta (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![WATERMARK_KEY, now_unix_ms.to_string()],
    )?;
    Ok(())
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

/// Effective sender_class value per message id, resolved for every
/// subject at once under the facts precedence law: the newest user
/// word decides (a rejection hides the key), and only keys with no
/// user word at all fall to the newest live model row.
fn effective_sender_classes(conn: &Connection) -> rusqlite::Result<HashMap<i64, String>> {
    let mut stmt = conn.prepare(
        "SELECT subject, value, status, source, created_at_unix_ms, id
           FROM facts
          WHERE kind = 'message_meta' AND predicate = 'sender_class'
            AND status != 'superseded'",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;

    struct Best {
        user_word: bool,
        created_at: i64,
        id: i64,
        value: Option<String>,
    }
    let mut best: HashMap<i64, Best> = HashMap::new();
    for row in rows {
        let (subject, value, status, source, created_at, id) = row?;
        let Ok(message_id) = subject.parse::<i64>() else {
            continue;
        };
        let (user_word, value) = match (source.as_str(), status.as_str()) {
            ("user", "user_confirmed") | ("user", "user_override") => (true, Some(value)),
            ("user", "user_rejected") => (true, None),
            ("model", "candidate") | ("model", "auto_accepted") => (false, Some(value)),
            _ => continue,
        };
        let candidate = Best {
            user_word,
            created_at,
            id,
            value,
        };
        match best.get_mut(&message_id) {
            Some(current) => {
                let wins = match (candidate.user_word, current.user_word) {
                    (true, false) => true,
                    (false, true) => false,
                    _ => (candidate.created_at, candidate.id) > (current.created_at, current.id),
                };
                if wins {
                    *current = candidate;
                }
            }
            None => {
                best.insert(message_id, candidate);
            }
        }
    }

    let mut effective = HashMap::new();
    for (message_id, winner) in best {
        if let Some(value) = winner.value {
            effective.insert(message_id, value);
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
/// conversation that also carries one of theirs.
fn cadence_automated(
    conn: &Connection,
    address: &str,
    now_unix: i64,
    own: &[String],
) -> rusqlite::Result<bool> {
    let cutoff_ms = (now_unix - CADENCE_WINDOW_DAYS * SECONDS_PER_DAY) * 1000;
    let volume: i64 = conn.query_row(
        "SELECT COUNT(*) FROM messages
          WHERE deleted = 0 AND sender = ? AND date_received * 1000 > ?",
        params![address, cutoff_ms],
        |r| r.get(0),
    )?;
    if volume < CADENCE_VOLUME_MIN {
        return Ok(false);
    }
    // No own addresses means no sent mail at all: zero reply evidence
    // by definition (and an empty IN list is not valid SQL).
    if own.is_empty() {
        return Ok(true);
    }
    let placeholders = vec!["?"; own.len()].join(",");
    let sql = format!(
        "SELECT EXISTS (
           SELECT 1
             FROM messages s
             JOIN messages mine ON mine.conversation_id = s.conversation_id
             JOIN mailboxes mb ON mb.mail_rowid = mine.mailbox_id
            WHERE s.sender = ?
              AND s.deleted = 0
              AND s.conversation_id IS NOT NULL AND s.conversation_id > 0
              AND mb.kind = 'sent'
              AND mine.sender IN ({placeholders}))"
    );
    let mut values: Vec<Value> = Vec::with_capacity(own.len() + 1);
    values.push(Value::Text(address.to_string()));
    values.extend(own.iter().map(|a| Value::Text(a.clone())));
    let replied: i64 = conn.query_row(&sql, params_from_iter(values.iter()), |r| r.get(0))?;
    Ok(replied == 0)
}

/// Sender classification with per-invocation memoization: facts come
/// from the preloaded map and the cadence probe is the only per-sender
/// SQL, run only when neither a fact nor the address self-declaration
/// decided.
struct SenderClassifier<'a> {
    conn: &'a Connection,
    facts: &'a HashMap<i64, String>,
    own_lower: HashSet<String>,
    own: Vec<String>,
    now_unix: i64,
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
        Ok(Self {
            conn,
            facts,
            own_lower,
            own,
            now_unix: now_unix_ms / 1000,
            cache: HashMap::new(),
        })
    }

    fn is_own(&self, address: &str) -> bool {
        self.own_lower.contains(&address.to_lowercase())
    }

    /// `ids_newest_first` are the sender's messages in scope: the
    /// newest message carrying a sender_class fact decides the sender,
    /// else the heuristics run on the address alone.
    fn kind(&mut self, address: &str, ids_newest_first: &[i64]) -> rusqlite::Result<SenderKind> {
        if let Some(kind) = self.cache.get(address) {
            return Ok(*kind);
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
            cadence_automated(self.conn, address, self.now_unix, &self.own)?
        };
        let kind = sender_kind(fact, address, cadence);
        self.cache.insert(address.to_string(), kind);
        Ok(kind)
    }
}

struct WindowMessage {
    message_id: i64,
    sender: String,
    subject: Option<String>,
    date_received: i64,
}

fn fetch_window(conn: &Connection, since_unix_ms: i64) -> rusqlite::Result<Vec<WindowMessage>> {
    let mut stmt = conn.prepare(
        "SELECT message_id, sender, subject, date_received
           FROM messages
          WHERE deleted = 0
            AND sender IS NOT NULL AND sender != ''
            AND date_received IS NOT NULL
            AND date_received * 1000 > ?
          ORDER BY date_received DESC, mail_rowid DESC
          LIMIT ?",
    )?;
    let rows = stmt.query_map(params![since_unix_ms, WINDOW_FETCH], |row| {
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
        match classifier.kind(sender, &ids)? {
            SenderKind::Human => people.push(PersonRow {
                sender: sender.clone(),
                display: display(sender),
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
    let mut stmt = conn.prepare(
        "SELECT conversation_id FROM messages
          WHERE deleted = 0
            AND conversation_id IS NOT NULL AND conversation_id > 0
            AND date_received IS NOT NULL AND date_received * 1000 > ?
          GROUP BY conversation_id
          ORDER BY MAX(date_received) DESC
          LIMIT ?",
    )?;
    let rows = stmt.query_map(params![cutoff_ms, CANDIDATE_CONVERSATIONS as i64], |r| {
        r.get(0)
    })?;
    rows.collect()
}

fn fetch_threads(conn: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<(i64, ThreadMessage)>> {
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT conversation_id, message_id, sender, subject, recipients, date_received
           FROM messages
          WHERE deleted = 0 AND conversation_id IN ({placeholders})
          ORDER BY conversation_id, date_received, mail_rowid
          LIMIT ?"
    );
    let mut values: Vec<Value> = ids.iter().map(|id| Value::Integer(*id)).collect();
    values.push(Value::Integer(THREAD_ROWS_FETCH));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
        Ok((
            row.get::<_, i64>(0)?,
            ThreadMessage {
                message_id: row.get(1)?,
                sender: row.get(2)?,
                subject: row.get(3)?,
                recipients: row.get(4)?,
                date_received: row.get(5)?,
            },
        ))
    })?;
    rows.collect()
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
    let candidates = active_conversation_ids(conn, cutoff_ms)?;
    if !candidates.is_empty() {
        for (conversation_id, message) in fetch_threads(conn, &candidates)? {
            by_conversation
                .entry(conversation_id)
                .or_default()
                .push(message);
        }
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
            if classifier.kind(sender, ids)? == SenderKind::Human {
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
            .then_with(|| a.conversation_id.cmp(&b.conversation_id))
    });
    rows.truncate(CONVERSATIONS_CAP);
    Ok(ConversationsDoc {
        conversations: rows,
    })
}

// ---- Tauri commands ----

/// "Since you last looked": computes the briefing from the previous
/// watermark (first run falls back to the trailing day) and advances
/// the watermark to now under the same lock, so the window is never
/// observed twice. Fixed error strings only — rusqlite messages can
/// embed SQL.
#[tauri::command]
pub async fn briefing(state: tauri::State<'_, Store>) -> Result<BriefingDoc, String> {
    let guard = state.inner.lock().unwrap();
    let Some(conn) = guard.conn.as_ref() else {
        return Err("store inactive".to_string());
    };
    let now = super::now_unix_ms() as i64;
    let since = read_watermark(conn)
        .ok()
        .flatten()
        .unwrap_or(now - FIRST_RUN_WINDOW_HOURS * MS_PER_HOUR);
    let doc = briefing_doc(conn, now, since).map_err(|_| "briefing failed".to_string())?;
    advance_watermark(conn, now).map_err(|_| "briefing failed".to_string())?;
    Ok(doc)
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
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, ?8, ?9)",
            params![
                if s.sent { 2 } else { 1 },
                s.message_id,
                s.sender,
                s.recipients,
                s.subject,
                s.date_sent,
                s.date_received,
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
    fn watermark_is_absent_until_advanced_and_overwrites() {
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
        advance_watermark(&h.conn, 5_000).unwrap();
        assert_eq!(read_watermark(&h.conn).unwrap(), Some(5_000));
        advance_watermark(&h.conn, 9_000).unwrap();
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

        let doc = briefing_doc(&h.conn, NOW_MS, 0).unwrap();
        assert_eq!(doc.people.len(), 2);
        assert_eq!(doc.people[0].sender, "c@humans.example");
        assert_eq!(doc.people[0].display, "c@humans.example");
        assert_eq!(doc.people[0].subject, "plain note");
        assert_eq!(doc.people[1].sender, "a@example.test");
        assert_eq!(doc.people[1].display, "Alice Aster");
        assert_eq!(doc.people[1].message_id, "1002");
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
