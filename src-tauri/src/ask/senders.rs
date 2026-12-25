//! Sender classification and the uncapped human-sender rollup for
//! ask. The classification cascade here is the ONE implementation
//! shared with the listing path: an effective
//! sender_class fact outranks the address heuristic, which outranks
//! the volume-without-replies cadence probe. On top of it, the
//! `rollup` module gives every distinct human sender in a time window
//! exactly one row (no cap) while automated senders compress into
//! counted labels. Plain functions on `&Connection` with
//! caller-supplied time in unix seconds (the executor ledger
//! contract). Nothing logs: rows are message-derived data and stay in
//! the payload.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, params_from_iter, Connection};

use crate::ask::executor::own_addresses;
use crate::ask::identity::automated_sender;
use crate::store::facts::{contact_display_names, effective_facts_by_kind};

const CADENCE_VOLUME_MIN: i64 = 10;
const CADENCE_WINDOW_DAYS: i64 = 90;
const SECONDS_PER_DAY: i64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SenderKind {
    Human,
    Automated,
}

/// Decision table for one sender: a live sender_class fact outranks
/// the address heuristics — "person" is human, the machine vocab is
/// automated — then the sender's own address declaration, then the
/// cadence probe. Unknown fact values fall through to the heuristics;
/// writers only emit the four known ones.
pub(crate) fn sender_kind(
    fact: Option<&str>,
    address: &str,
    cadence_automated: bool,
) -> SenderKind {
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
pub(crate) fn effective_sender_classes(
    conn: &Connection,
) -> rusqlite::Result<HashMap<i64, String>> {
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
pub(crate) fn contact_name_map(conn: &Connection) -> rusqlite::Result<HashMap<String, String>> {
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
pub(crate) struct SenderClassifier<'a> {
    facts: &'a HashMap<i64, String>,
    own_lower: HashSet<String>,
    cadence: Cadence,
    cache: HashMap<String, SenderKind>,
}

impl<'a> SenderClassifier<'a> {
    pub(crate) fn new(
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

    pub(crate) fn is_own(&self, address: &str) -> bool {
        self.own_lower.contains(&address.to_lowercase())
    }

    /// `ids_newest_first` are the sender's messages in scope: the
    /// newest message carrying a sender_class fact decides the sender,
    /// else the heuristics run on the address alone.
    pub(crate) fn kind(&mut self, address: &str, ids_newest_first: &[i64]) -> SenderKind {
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

/// The uncapped sender-list rollup: query and row construction are
/// test-pinned; the sender-list answer path is the consumer.
pub(crate) mod rollup {
    use std::collections::{HashMap, HashSet};

    use rusqlite::{params, Connection};
    use unicode_normalization::char::is_combining_mark;

    use super::SECONDS_PER_DAY;
    use super::{contact_name_map, effective_sender_classes, SenderClassifier, SenderKind};

    /// Default sender-list window: the trailing fortnight.
    pub(crate) const DEFAULT_WINDOW_DAYS: u32 = 14;

    /// One human sender as a person-list row: the address for
    /// identity, the best display name for rendering, and a summary
    /// of their mail in the window. Deliberately free of mail-only
    /// vocabulary beyond these fields — a Person form row renders
    /// from it directly.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct SenderRow {
        pub(crate) address: String,
        pub(crate) display: String,
        pub(crate) message_count: u32,
        pub(crate) latest_subject: String,
        pub(crate) latest_date_unix: i64,
        /// Rows whose normalized display names match share an ordinal
        /// and sit adjacent: one person across several addresses, or
        /// two people sharing a name, stand side by side — never
        /// merged.
        pub(crate) group: u32,
    }

    /// An automated sender compressed to a display label and a count:
    /// no row, no subject — just which machine wrote and how often.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct AutomatedSenderCount {
        pub(crate) display: String,
        pub(crate) message_count: u32,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct SenderRollup {
        pub(crate) people: Vec<SenderRow>,
        pub(crate) automated: Vec<AutomatedSenderCount>,
    }

    struct RollupMessage {
        message_id: i64,
        sender: String,
        sender_name: Option<String>,
        subject: Option<String>,
        date_received: i64,
    }

    /// Every live, sender-bearing, non-sent message inside the
    /// window, newest-first. Uncapped on purpose: the sender list's
    /// contract is completeness, every distinct human sender gets a
    /// row, bounded only by the caller's window. An undated row
    /// (an import may carry no date) reads as epoch
    /// 0 and lands outside any real window instead of failing the
    /// rollup.
    fn fetch_window_messages(
        conn: &Connection,
        cutoff_unix: i64,
    ) -> rusqlite::Result<Vec<RollupMessage>> {
        let mut stmt = conn.prepare(
            "SELECT m.message_id, m.sender, m.sender_name, m.subject,
                    COALESCE(m.date_received, 0)
               FROM messages m
               JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
              WHERE m.deleted = 0
                AND m.sender IS NOT NULL AND m.sender != ''
                AND COALESCE(m.date_received, 0) >= ?
                AND mb.kind != 'sent'
              ORDER BY COALESCE(m.date_received, 0) DESC, m.mail_rowid DESC",
        )?;
        let rows = stmt.query_map(params![cutoff_unix], |row| {
            Ok(RollupMessage {
                message_id: row.get(0)?,
                sender: row.get(1)?,
                sender_name: row.get(2)?,
                subject: row.get(3)?,
                date_received: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// Grouping key for adjacency: the case-folded alphanumeric
    /// content of the display name after Unicode accent folding
    /// (NFKD, combining marks stripped). Punctuation, whitespace,
    /// and accent differences do not distinguish two spellings of one
    /// name. A display that folds to nothing (punctuation-only) falls
    /// back to the address, so an empty key never groups distinct
    /// senders.
    fn normalized_name_key(display: &str, address: &str) -> String {
        use unicode_normalization::UnicodeNormalization;

        let fold = |text: &str| {
            text.chars()
                .nfkd()
                .filter(|c| !is_combining_mark(*c))
                .filter(|c| c.is_alphanumeric())
                .flat_map(|c| c.to_lowercase())
                .collect::<String>()
        };
        let key = fold(display);
        if !key.is_empty() {
            return key;
        }
        let address_key = fold(address);
        if !address_key.is_empty() {
            return address_key;
        }
        address.to_string()
    }

    /// Re-order newest-first rows so same-normalized-name senders
    /// sit adjacent: each name cluster takes the position of its
    /// newest member and keeps newest-first order inside, and every
    /// row carries its cluster's ordinal. Same-name rows are never
    /// merged or deduplicated — only placed side by side.
    fn group_adjacent_by_name(rows: &mut Vec<SenderRow>) {
        let mut clusters: Vec<Vec<SenderRow>> = Vec::new();
        let mut cluster_of: HashMap<String, usize> = HashMap::new();
        for row in std::mem::take(rows) {
            let key = normalized_name_key(&row.display, &row.address);
            let index = *cluster_of.entry(key).or_insert_with(|| {
                clusters.push(Vec::new());
                clusters.len() - 1
            });
            clusters[index].push(row);
        }
        for (ordinal, cluster) in clusters.into_iter().enumerate() {
            for mut row in cluster {
                row.group = ordinal as u32;
                rows.push(row);
            }
        }
    }

    /// Every distinct human sender in the trailing `window_days` gets
    /// exactly one row, uncapped. Automated senders compress into
    /// counted labels sorted by volume. Own addresses and sent
    /// mailboxes never surface. The same message in several mailboxes
    /// counts once.
    pub(crate) fn sender_rollup(
        conn: &Connection,
        now_unix: i64,
        window_days: u32,
    ) -> rusqlite::Result<SenderRollup> {
        let cutoff = now_unix - i64::from(window_days) * SECONDS_PER_DAY;
        let facts = effective_sender_classes(conn)?;
        let contact_names = contact_name_map(conn)?;
        let mut classifier = SenderClassifier::new(conn, &facts, now_unix * 1000)?;

        let mut seen = HashSet::new();
        let mut per_sender: HashMap<String, Vec<RollupMessage>> = HashMap::new();
        for message in fetch_window_messages(conn, cutoff)? {
            if !seen.insert(message.message_id) {
                continue;
            }
            per_sender
                .entry(message.sender.clone())
                .or_default()
                .push(message);
        }

        let mut people: Vec<SenderRow> = Vec::new();
        let mut automated: Vec<AutomatedSenderCount> = Vec::new();
        for (sender, messages) in &per_sender {
            if classifier.is_own(sender) {
                continue;
            }
            let ids: Vec<i64> = messages.iter().map(|m| m.message_id).collect();
            let newest = &messages[0];
            let display = contact_names
                .get(&sender.to_lowercase())
                .cloned()
                .or_else(|| {
                    messages
                        .iter()
                        .find_map(|m| m.sender_name.clone().filter(|name| !name.is_empty()))
                })
                .unwrap_or_else(|| sender.to_string());
            let count = messages.len() as u32;
            match classifier.kind(sender, &ids) {
                SenderKind::Human => people.push(SenderRow {
                    address: sender.clone(),
                    display,
                    message_count: count,
                    latest_subject: newest.subject.clone().unwrap_or_default(),
                    latest_date_unix: newest.date_received,
                    group: 0,
                }),
                SenderKind::Automated => automated.push(AutomatedSenderCount {
                    display,
                    message_count: count,
                }),
            }
        }

        people.sort_by(|a, b| {
            b.latest_date_unix
                .cmp(&a.latest_date_unix)
                .then_with(|| a.address.cmp(&b.address))
        });
        group_adjacent_by_name(&mut people);
        automated.sort_by(|a, b| {
            b.message_count
                .cmp(&a.message_count)
                .then_with(|| a.display.cmp(&b.display))
        });

        Ok(SenderRollup { people, automated })
    }
}

#[cfg(test)]
mod tests {
    use super::rollup::{
        sender_rollup, AutomatedSenderCount, SenderRollup, SenderRow, DEFAULT_WINDOW_DAYS,
    };
    use super::*;
    use crate::import::{import_mbox_bytes, MailboxKind};
    use crate::store::facts::{record_aggregate_facts, record_model_facts, Fact, FactStatus};
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use crate::store::Store;

    struct Harness {
        dir: std::path::PathBuf,
        conn: Connection,
    }

    /// One inbox message from a@example.test and one sent message
    /// from b@example.test, both import-written: b@ is the own
    /// address the rollup must never surface.
    fn synced(tag: &str) -> Harness {
        let dir = scratch(tag);
        let db = dir.join("anymatter.db");
        {
            let store = Store::new(db.clone());
            store.ensure_open(1_000).unwrap();
            let sent = b"From b@example.test Wed Feb 19 23:05:00 2025\n\
                 From: b@example.test\n\
                 To: me@x.test\n\
                 Subject: sent note\n\
                 Date: Wed, 19 Feb 2025 23:05:00 +0000\n\
                 Message-ID: <sent-note@x.test>\n\
                 \n\
                 Sent body words.\n";
            import_mbox_bytes(&store, sent, "Sent", MailboxKind::Sent).unwrap();
            let inbox = b"From a@example.test Wed Feb 19 23:11:40 2025\n\
                 From: a@example.test\n\
                 To: me@x.test\n\
                 Subject: inbox note\n\
                 Date: Wed, 19 Feb 2025 23:11:40 +0000\n\
                 Message-ID: <inbox-note@x.test>\n\
                 \n\
                 Inbox body words.\n";
            import_mbox_bytes(&store, inbox, "Inbox", MailboxKind::Archive).unwrap();
        }
        let conn = schema::open(&db).unwrap();
        Harness { dir, conn }
    }

    /// One day past the newest corpus message (1740000700): a
    /// 1-day window excludes every base message; the 14-day
    /// default window still sees the inbox sender
    /// (a@example.test).
    const NOW_S: i64 = 1_740_100_000;

    #[derive(Default)]
    struct Seed<'a> {
        message_id: i64,
        sender: Option<&'a str>,
        sender_name: Option<&'a str>,
        subject: Option<&'a str>,
        date_received: i64,
        sent: bool,
        deleted: bool,
    }

    fn at(message_id: i64, date_received: i64) -> Seed<'static> {
        Seed {
            message_id,
            date_received,
            ..Default::default()
        }
    }

    /// The imported sent mailbox carries own-address mail; the
    /// archive mailbox is the rollup's inbox side.
    fn mailbox_id(conn: &Connection, sent: bool) -> i64 {
        let sql = if sent {
            "SELECT mail_rowid FROM mailboxes WHERE kind = 'sent' LIMIT 1"
        } else {
            "SELECT mail_rowid FROM mailboxes WHERE kind != 'sent' LIMIT 1"
        };
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn seed(conn: &Connection, s: Seed<'_>) {
        conn.execute(
            "INSERT INTO messages
               (mailbox_id, message_id, sender, sender_name, subject,
                date_sent, date_received, read, flagged, deleted)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 0, 0, ?7)",
            params![
                mailbox_id(conn, s.sent),
                s.message_id,
                s.sender,
                s.sender_name,
                s.subject,
                s.date_received,
                s.deleted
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
            Some("senders-test"),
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
            "senders-test",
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

    fn rollup(conn: &Connection, window_days: u32) -> SenderRollup {
        sender_rollup(conn, NOW_S, window_days).unwrap()
    }

    fn row<'a>(doc: &'a SenderRollup, address: &str) -> &'a SenderRow {
        doc.people
            .iter()
            .find(|row| row.address == address)
            .unwrap_or_else(|| panic!("{address} missing from people rows"))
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

    // ---- rollup ----

    /// Thirty distinct human senders in-window all become rows — no
    /// cap anywhere — and the row set matches the same predicates run
    /// as plain SQL (minus the own-address exclusion).
    #[test]
    fn every_human_sender_gets_a_row_beyond_any_cap() {
        let h = synced("rollup-uncapped");
        for i in 0..30 {
            seed(
                &h.conn,
                Seed {
                    sender: Some(&format!("p{i}@humans.example")),
                    subject: Some("note"),
                    ..at(12_000 + i, NOW_S - 10 - i)
                },
            );
        }
        let doc = rollup(&h.conn, DEFAULT_WINDOW_DAYS);

        let mut expected: Vec<String> = {
            let cutoff = NOW_S - i64::from(DEFAULT_WINDOW_DAYS) * SECONDS_PER_DAY;
            let mut stmt = h
                .conn
                .prepare(
                    "SELECT DISTINCT m.sender FROM messages m
                       JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
                      WHERE m.deleted = 0
                        AND m.sender IS NOT NULL AND m.sender != ''
                        AND COALESCE(m.date_received, 0) >= ?
                        AND mb.kind != 'sent'",
                )
                .unwrap();
            let rows = stmt
                .query_map(params![cutoff], |r| r.get::<_, String>(0))
                .unwrap();
            rows.collect::<rusqlite::Result<_>>().unwrap()
        };
        // b@example.test owns the sent mailbox via the imported sent
        // message and is excluded as an own address.
        expected.retain(|sender| !sender.eq_ignore_ascii_case("b@example.test"));
        expected.sort();

        let mut addresses: Vec<String> = doc.people.iter().map(|row| row.address.clone()).collect();
        addresses.sort();
        assert_eq!(addresses, expected);
        assert!(
            doc.people.len() > 20,
            "the rollup never truncates at a fixed cap"
        );
        let newest = row(&doc, "p0@humans.example");
        assert_eq!(newest.message_count, 1);
        assert_eq!(newest.latest_subject, "note");
        assert_eq!(newest.latest_date_unix, NOW_S - 10);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn automated_senders_compress_to_counted_labels() {
        let h = synced("rollup-automated");
        for i in 0..5 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("service@brand.example"),
                    ..at(13_000 + i, NOW_S - 10 - i)
                },
            );
        }
        for i in 0..2 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("noreply@machines.example"),
                    ..at(13_100 + i, NOW_S - 10 - i)
                },
            );
        }
        seed(
            &h.conn,
            Seed {
                sender: Some("friend@humans.example"),
                ..at(13_200, NOW_S - 10)
            },
        );
        let doc = rollup(&h.conn, 1);

        assert_eq!(doc.people.len(), 1);
        assert_eq!(doc.people[0].address, "friend@humans.example");
        assert_eq!(doc.automated.len(), 2);
        assert_eq!(
            doc.automated[0],
            AutomatedSenderCount {
                display: "service@brand.example".to_string(),
                message_count: 5,
            }
        );
        assert_eq!(
            doc.automated[1],
            AutomatedSenderCount {
                display: "noreply@machines.example".to_string(),
                message_count: 2,
            }
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A fact moves a human-address sender into the automated counts:
    /// the rollup runs the full cascade, not the address heuristic.
    #[test]
    fn fact_moves_a_human_address_into_the_automated_counts() {
        let h = synced("rollup-fact-automated");
        seed(
            &h.conn,
            Seed {
                sender: Some("friend@humans.example"),
                subject: Some("lunch"),
                ..at(13_300, NOW_S - 10)
            },
        );
        land_fact(&h.conn, sender_class_fact(13_300, "newsletter"));
        let doc = rollup(&h.conn, 1);
        assert!(doc.people.is_empty());
        assert_eq!(doc.automated.len(), 1);
        assert_eq!(doc.automated[0].message_count, 1);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A promoted fact keeps source='model' while carrying a user
    /// STATUS: the precedence law counts it as a user word (source
    /// alone would miss it), so it outranks a later model row. The
    /// user word "person" flips a sender the address heuristic
    /// itself files as automated.
    #[test]
    fn promoted_user_word_flips_a_heuristic_classified_sender() {
        let h = synced("rollup-fact-promoted");
        seed(
            &h.conn,
            Seed {
                sender: Some("noreply@machines.example"),
                subject: Some("receipts"),
                ..at(13_400, NOW_S - 50)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("plain@humans.example"),
                ..at(13_401, NOW_S - 60)
            },
        );
        land_fact(&h.conn, sender_class_fact(13_400, "person"));
        // A second live model row on the same key from a different
        // message: newer, so without user authority it wins.
        record_model_facts(
            &h.conn,
            13_500,
            Some(13_500),
            1,
            Some("senders-test"),
            None,
            &[sender_class_fact(13_400, "newsletter")],
            2_000,
        )
        .unwrap();
        let before = rollup(&h.conn, 1);
        assert!(
            before
                .people
                .iter()
                .all(|row| row.address != "noreply@machines.example"),
            "the newer model row and the address heuristic both say automated"
        );

        let fact_id: i64 = h
            .conn
            .query_row(
                "SELECT id FROM facts WHERE subject = '13400' AND value = 'person'
                  AND status != 'superseded'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        set_user_status(&h.conn, fact_id, FactStatus::UserConfirmed, 3_000);
        let classes = effective_sender_classes(&h.conn).unwrap();
        assert_eq!(classes.get(&13_400).map(String::as_str), Some("person"));

        let after = rollup(&h.conn, 1);
        assert!(after.automated.is_empty());
        assert!(after
            .people
            .iter()
            .any(|row| row.address == "noreply@machines.example"));
        assert!(after
            .people
            .iter()
            .any(|row| row.address == "plain@humans.example"));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn cadence_compresses_high_volume_no_reply_senders() {
        let h = synced("rollup-cadence");
        for i in 0..10 {
            seed(
                &h.conn,
                Seed {
                    sender: Some("hello@brand.example"),
                    ..at(13_600 + i, NOW_S - 10 - i)
                },
            );
        }
        let doc = rollup(&h.conn, 1);
        assert!(doc.people.is_empty());
        assert_eq!(doc.automated.len(), 1);
        assert_eq!(doc.automated[0].message_count, 10);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// The window is caller-parameterized: a message exactly at the
    /// cutoff rides the edge (>=), one second older is out, and a
    /// narrower window drops both.
    #[test]
    fn window_parameterization_bounds_the_rollup() {
        let h = synced("rollup-window");
        let cutoff = NOW_S - 14 * SECONDS_PER_DAY;
        seed(
            &h.conn,
            Seed {
                sender: Some("edge@humans.example"),
                ..at(13_700, cutoff)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("far@humans.example"),
                ..at(13_701, cutoff - 1)
            },
        );
        let doc = rollup(&h.conn, 14);
        let addresses: Vec<&str> = doc.people.iter().map(|row| row.address.as_str()).collect();
        assert!(addresses.contains(&"edge@humans.example"));
        assert!(addresses.contains(&"a@example.test"));
        assert!(!addresses.contains(&"far@humans.example"));

        let narrow = rollup(&h.conn, 1);
        assert!(narrow.people.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Same-name variants sit adjacent with one group ordinal, even
    /// when a differently-named sender's mail is newer than the
    /// cluster's older member: adjacency pulls the whole cluster to
    /// its newest member's position.
    #[test]
    fn same_name_variants_sit_adjacent_marked_as_one_group() {
        let h = synced("rollup-adjacent");
        land_contact(&h.conn, "v1@humans.example", "Alice Aster");
        land_contact(&h.conn, "v2@humans.example", "alice  aster.");
        seed(
            &h.conn,
            Seed {
                sender: Some("v1@humans.example"),
                subject: Some("from v1"),
                ..at(13_800, NOW_S - 100)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("mid@humans.example"),
                sender_name: Some("Bob Brier"),
                ..at(13_801, NOW_S - 200)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("v2@humans.example"),
                subject: Some("from v2"),
                ..at(13_802, NOW_S - 300)
            },
        );
        let doc = rollup(&h.conn, 1);

        let addresses: Vec<&str> = doc.people.iter().map(|row| row.address.as_str()).collect();
        assert_eq!(
            addresses,
            vec![
                "v1@humans.example",
                "v2@humans.example",
                "mid@humans.example"
            ],
            "the whole name cluster precedes the newer-in-between sender"
        );
        assert_eq!(doc.people[0].group, doc.people[1].group);
        assert_ne!(doc.people[1].group, doc.people[2].group);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Two different people who share a display name stay two rows —
    /// never merged, never deduped — but side by side under one group
    /// ordinal.
    #[test]
    fn distinct_people_with_the_same_name_stay_separate_rows() {
        let h = synced("rollup-same-name");
        land_contact(&h.conn, "c1@humans.example", "Chris Case");
        land_contact(&h.conn, "c2@humans.example", "Chris Case");
        seed(
            &h.conn,
            Seed {
                sender: Some("c1@humans.example"),
                ..at(13_900, NOW_S - 400)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("d@humans.example"),
                sender_name: Some("Dana Dale"),
                ..at(13_901, NOW_S - 450)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("c2@humans.example"),
                ..at(13_902, NOW_S - 500)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("c2@humans.example"),
                ..at(13_903, NOW_S - 600)
            },
        );
        let doc = rollup(&h.conn, 1);

        let addresses: Vec<&str> = doc.people.iter().map(|row| row.address.as_str()).collect();
        assert_eq!(
            addresses,
            vec!["c1@humans.example", "c2@humans.example", "d@humans.example"]
        );
        assert_eq!(doc.people[0].group, doc.people[1].group);
        assert_ne!(doc.people[1].group, doc.people[2].group);
        assert_eq!(row(&doc, "c1@humans.example").message_count, 1);
        assert_eq!(row(&doc, "c2@humans.example").message_count, 2);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Accented and unaccented spellings of one name cluster together:
    /// the key folds via NFKD, so "Élodie Martin" and "Elodie Martin"
    /// share a group ordinal and sit adjacent.
    #[test]
    fn accented_name_variants_cluster_together() {
        let h = synced("rollup-accents");
        land_contact(&h.conn, "v1@humans.example", "Élodie Martin");
        land_contact(&h.conn, "v2@humans.example", "Elodie Martin");
        seed(
            &h.conn,
            Seed {
                sender: Some("v1@humans.example"),
                subject: Some("from v1"),
                ..at(13_950, NOW_S - 100)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("mid@humans.example"),
                sender_name: Some("Bob Brier"),
                ..at(13_951, NOW_S - 200)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("v2@humans.example"),
                subject: Some("from v2"),
                ..at(13_952, NOW_S - 300)
            },
        );
        let doc = rollup(&h.conn, 1);

        let addresses: Vec<&str> = doc.people.iter().map(|row| row.address.as_str()).collect();
        assert_eq!(
            addresses,
            vec![
                "v1@humans.example",
                "v2@humans.example",
                "mid@humans.example"
            ],
            "accent-folded name variants sit side by side ahead of the newer in-between sender"
        );
        assert_eq!(doc.people[0].group, doc.people[1].group);
        assert_ne!(doc.people[1].group, doc.people[2].group);
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// A display name that folds to nothing (punctuation-only) falls
    /// back to the address key: distinct senders with punctuation-only
    /// names never share one empty-key group.
    #[test]
    fn punctuation_only_names_key_to_unique_groups_by_address() {
        let h = synced("rollup-punct");
        seed(
            &h.conn,
            Seed {
                sender: Some("p1@humans.example"),
                sender_name: Some("..."),
                ..at(13_960, NOW_S - 100)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("p2@humans.example"),
                sender_name: Some("***"),
                ..at(13_961, NOW_S - 200)
            },
        );
        let doc = rollup(&h.conn, 1);

        assert_eq!(doc.people.len(), 2);
        assert_ne!(
            doc.people[0].group, doc.people[1].group,
            "punctuation-only displays key by address, never one shared empty group"
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn own_addresses_never_become_rows() {
        let h = synced("rollup-own-skip");
        // b@example.test owns the sent mailbox via the imported sent
        // message.
        seed(
            &h.conn,
            Seed {
                sender: Some("b@example.test"),
                subject: Some("note to self"),
                ..at(14_000, NOW_S - 10)
            },
        );
        let doc = rollup(&h.conn, 14);
        assert!(doc
            .people
            .iter()
            .all(|row| !row.address.eq_ignore_ascii_case("b@example.test")));
        assert!(doc
            .automated
            .iter()
            .all(|row| !row.display.eq_ignore_ascii_case("b@example.test")));
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[test]
    fn empty_window_yields_an_empty_rollup() {
        let h = synced("rollup-empty");
        let doc = rollup(&h.conn, 1);
        assert!(doc.people.is_empty());
        assert!(doc.automated.is_empty());
        let degenerate = rollup(&h.conn, 0);
        assert!(degenerate.people.is_empty() && degenerate.automated.is_empty());
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    /// Display resolution is contact fact > the sender's newest
    /// non-empty message display name > the bare address — no new
    /// canonicalization.
    #[test]
    fn display_prefers_contact_fact_then_message_name() {
        let h = synced("rollup-display");
        land_contact(&h.conn, "fact@humans.example", "Marc Aurel");
        seed(
            &h.conn,
            Seed {
                sender: Some("fact@humans.example"),
                sender_name: Some("Marc Byline"),
                ..at(14_100, NOW_S - 10)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("name@humans.example"),
                sender_name: Some("Noa Sender"),
                ..at(14_101, NOW_S - 20)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("older-name@humans.example"),
                sender_name: Some(""),
                ..at(14_102, NOW_S - 30)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("older-name@humans.example"),
                sender_name: Some("From Older"),
                ..at(14_103, NOW_S - 40)
            },
        );
        seed(
            &h.conn,
            Seed {
                sender: Some("bare@humans.example"),
                ..at(14_104, NOW_S - 50)
            },
        );
        let doc = rollup(&h.conn, 1);
        assert_eq!(row(&doc, "fact@humans.example").display, "Marc Aurel");
        assert_eq!(row(&doc, "name@humans.example").display, "Noa Sender");
        assert_eq!(row(&doc, "older-name@humans.example").display, "From Older");
        assert_eq!(
            row(&doc, "bare@humans.example").display,
            "bare@humans.example"
        );
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }
}
