//! Layer 0 deterministic miners: free, high-precision contact-name and
//! own-identity facts from mirrored metadata and cleaned bodies — no
//! model, no network. The miners are pure functions over fetched rows;
//! one orchestrator reads the mirror and lands everything through
//! `record_aggregate_facts`, so a re-run is idempotent and other
//! layers writing the same keys are never clobbered.
//!
//! PRIVACY: names, addresses, and evidence spans are message-derived —
//! they live in the store and never reach logs, errors, or events;
//! `Layer0Counts` carries counts only.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::Connection;
use unicode_normalization::UnicodeNormalization;

use super::{record_aggregate_facts, EvidenceSpan, Fact, FactStatus};
use crate::ask::executor::own_addresses;

pub(crate) const LAYER0_MODEL_ID: &str = "builtin/layer0-v1";
pub(crate) const LAYER0_VERSION: u64 = 1;

const KIND_CONTACT_NAME: &str = "contact_name";
const KIND_OWN_IDENTITY: &str = "own_identity";
const PREDICATE_DISPLAY_NAME: &str = "display_name";

const SIGNATURE_TAIL_LINES: usize = 4;
const SALUTATION_MAX_NAME_TOKENS: usize = 4;
const MAX_EVIDENCE_SPANS: usize = 3;

/// Weight added to a message's contribution when the contact replied
/// in the same conversation after that message.
const REPLY_BONUS: f64 = 1.0;
/// Weight of one header sighting whose name merely echoes the address
/// local part — mail clients synthesize such names from the address
/// itself, so they are weak evidence.
const ECHO_BONUS: f64 = 0.5;
/// Total sighting weight one message may contribute to a name key.
const SIGHTING_CAP: f64 = 2.0;

const PARTICLES: [&str; 9] = ["de", "du", "del", "della", "van", "von", "da", "la", "le"];

const HONORIFICS: [&str; 15] = [
    "madame",
    "monsieur",
    "messieurs",
    "sir",
    "madam",
    "team",
    "équipe",
    "all",
    "tous",
    "à tous",
    "tous les deux",
    "both",
    "mr",
    "mme",
    "dr",
];

const SALUTATION_CUES: [&str; 12] = [
    "bonjour", "bonsoir", "salut", "coucou", "hello", "hey", "hi", "cher", "chère", "chers",
    "chères", "dear",
];

const SIGNOFF_CUES: [&str; 13] = [
    "cordialement",
    "bien cordialement",
    "bien à vous",
    "bonne journée",
    "amitiés",
    "bises",
    "best",
    "best regards",
    "regards",
    "thanks",
    "cheers",
    "sincerely",
    "warm regards",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum CandidateSource {
    Header,
    Signature,
    Salutation,
}

#[derive(Clone, Debug)]
struct NameCandidate {
    address: String,
    name: String,
    source: CandidateSource,
    message_id: i64,
    span: String,
}

struct MirrorRow {
    message_id: i64,
    #[allow(dead_code)]
    mail_rowid: i64,
    sender: Option<String>,
    sender_name: Option<String>,
    recipients: Option<String>,
    to_names: Option<String>,
    body_text: Option<String>,
    mailbox_kind: String,
    #[allow(dead_code)]
    conversation_id: Option<i64>,
    #[allow(dead_code)]
    date_sent: Option<i64>,
}

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// NFC + casefold for matching keys; `str::to_lowercase` is the
/// closest std has to a full casefold and is exact for name-shaped
/// text.
fn fold(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase()
}

/// The shared person-shape guard: 1–4 tokens of 2–20 letters
/// (Unicode), hyphens, or apostrophes, at least one capitalized token,
/// no address/http noise, not an honorific, and not the bare local
/// part or domain of `address`.
fn person_shaped(name: &str, address: &str) -> bool {
    let normalized = nfc(name);
    let trimmed = normalized.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed.contains('/')
        || fold(trimmed).contains("http")
    {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if !(1..=4).contains(&tokens.len()) {
        return false;
    }
    for (i, token) in tokens.iter().enumerate() {
        let count = token.chars().count();
        if !(2..=20).contains(&count) {
            return false;
        }
        if !token
            .chars()
            .all(|c| c.is_alphabetic() || c == '-' || c == '\'' || c == '’')
        {
            return false;
        }
        if i == 0 && PARTICLES.contains(&token.to_lowercase().as_str()) {
            return false;
        }
    }
    if !tokens
        .iter()
        .any(|t| t.chars().next().is_some_and(|c| c.is_uppercase()))
    {
        return false;
    }
    let folded = fold(trimmed);
    if HONORIFICS.contains(&folded.as_str()) {
        return false;
    }
    if let Some((local, domain)) = address.split_once('@') {
        if folded == local.to_lowercase() || folded == domain.to_lowercase() {
            return false;
        }
    }
    true
}

/// Drop quoted-reply header lines a mail client may have stuffed into
/// a display-name field: EN "On … wrote", FR "Le … a écrit", and the
/// "De : … / Envoyé : …" forward-header block (one line or several),
/// plus '>'-quoted lines.
fn strip_quoted_reply_prefix(raw: &str) -> String {
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            let lower = trimmed.to_lowercase();
            !(trimmed.starts_with('>')
                || (lower.starts_with("on ") && lower.contains("wrote"))
                || (lower.starts_with("le ")
                    && (lower.contains("a écrit") || lower.contains("a ecrit")))
                || lower.starts_with("de :")
                || lower.starts_with("de:")
                || lower.starts_with("envoyé :")
                || lower.starts_with("envoyé:")
                || lower.starts_with("envoyé "))
        })
        .collect();
    kept.join(" ").trim().to_string()
}

fn header_names(row: &MirrorRow) -> Option<NameCandidate> {
    let sender = row.sender.as_deref()?;
    let raw = row.sender_name.as_deref()?;
    let name = nfc(strip_quoted_reply_prefix(raw).trim());
    if name.is_empty() || !person_shaped(&name, sender) {
        return None;
    }
    Some(NameCandidate {
        address: sender.to_string(),
        span: name.clone(),
        name,
        source: CandidateSource::Header,
        message_id: row.message_id,
    })
}

fn is_signoff_cue(line: &str) -> bool {
    let stripped = line
        .trim()
        .trim_end_matches(|c: char| ".,;:!…?".contains(c))
        .trim_end();
    SIGNOFF_CUES.contains(&stripped.to_lowercase().as_str())
}

/// The name after the last sign-off cue, ignoring '>'-quoted lines:
/// within the first few non-empty, non-quoted lines after the cue, the
/// first line that is itself a person-shaped name.
fn signature_names(row: &MirrorRow) -> Option<NameCandidate> {
    let body = row.body_text.as_deref()?;
    let sender = row.sender.as_deref()?;
    let lines: Vec<&str> = body.lines().collect();
    let last_cue = lines
        .iter()
        .rposition(|line| !line.trim_start().starts_with('>') && is_signoff_cue(line))?;
    let mut scanned = 0;
    for line in lines.iter().skip(last_cue + 1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('>') {
            continue;
        }
        scanned += 1;
        if scanned > SIGNATURE_TAIL_LINES {
            break;
        }
        let name = nfc(trimmed.trim_end_matches(|c: char| ",.;".contains(c)));
        if person_shaped(&name, sender) {
            return Some(NameCandidate {
                address: sender.to_string(),
                span: trimmed.to_string(),
                name,
                source: CandidateSource::Signature,
                message_id: row.message_id,
            });
        }
    }
    None
}

/// The addressee when a sent message has exactly one To recipient and
/// no Cc: one address token in the recipients column and exactly one
/// key in to_names (any JSON shape — a nameless recipient still
/// counts as addressed).
fn sole_to_recipient(row: &MirrorRow) -> Option<String> {
    let recipients = row.recipients.as_deref()?;
    let mut tokens = recipients.split_whitespace();
    let sole = tokens.next()?.to_string();
    if tokens.next().is_some() {
        return None;
    }
    let to_names = row.to_names.as_deref()?;
    let map = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(to_names).ok()?;
    if map.len() != 1 {
        return None;
    }
    let key = map.keys().next()?;
    if key != &sole {
        return None;
    }
    Some(sole)
}

/// The greeted name from a salutation line: leading cue word, then up
/// to 4 tokens ending at a comma/colon/semicolon/!/¿/. boundary (a
/// bare newline ends the no-comma form). Honorifics — as the whole
/// name or as its first token ("Monsieur Dupont") — yield nothing.
fn salutation_name(line: &str, address: &str) -> Option<String> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let cue = tokens
        .first()?
        .trim_end_matches(|c: char| ".,;:!?".contains(c))
        .to_lowercase();
    if !SALUTATION_CUES.contains(&cue.as_str()) {
        return None;
    }
    let mut name_tokens: Vec<&str> = Vec::new();
    for token in tokens.iter().skip(1) {
        if name_tokens.len() == SALUTATION_MAX_NAME_TOKENS {
            break;
        }
        if let Some(boundary) = token.find(|c: char| ",:;!?.".contains(c)) {
            let head = &token[..boundary];
            if !head.is_empty() {
                name_tokens.push(head);
            }
            break;
        }
        name_tokens.push(token);
    }
    if name_tokens.is_empty() {
        return None;
    }
    let name = nfc(&name_tokens.join(" "));
    if HONORIFICS.contains(&fold(&name).as_str())
        || HONORIFICS.contains(&fold(name_tokens[0]).as_str())
    {
        return None;
    }
    if !person_shaped(&name, address) {
        return None;
    }
    Some(name)
}

fn sent_salutations(row: &MirrorRow) -> Option<NameCandidate> {
    if row.mailbox_kind != "sent" {
        return None;
    }
    let to = sole_to_recipient(row)?;
    let body = row.body_text.as_deref()?;
    let first = body.lines().map(str::trim).find(|l| !l.is_empty())?;
    let name = salutation_name(first, &to)?;
    Some(NameCandidate {
        address: to,
        span: first.to_string(),
        name,
        source: CandidateSource::Salutation,
        message_id: row.message_id,
    })
}

/// The local part read as a name — dots and underscores become
/// spaces, case-folded — so "roch.dupont@x" normalizes to
/// "roch dupont".
fn local_part_name(address: &str) -> String {
    let local = address.split('@').next().unwrap_or(address);
    fold(
        &local
            .chars()
            .map(|c| match c {
                '.' | '_' => ' ',
                _ => c,
            })
            .collect::<String>(),
    )
}

/// Most frequent surface form; ties go to the most recently seen, so
/// the choice is deterministic for a fixed row order.
fn best_surface(surfaces: &[String]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut last: HashMap<&str, usize> = HashMap::new();
    for (i, surface) in surfaces.iter().enumerate() {
        *counts.entry(surface.as_str()).or_insert(0) += 1;
        last.insert(surface.as_str(), i);
    }
    surfaces
        .iter()
        .max_by(|a, b| {
            counts[a.as_str()]
                .cmp(&counts[b.as_str()])
                .then(last[a.as_str()].cmp(&last[b.as_str()]))
        })
        .cloned()
        .unwrap_or_default()
}

struct KeyStat {
    echo: bool,
    independent: bool,
    weight: f64,
    distinct_messages: usize,
    sources: HashSet<CandidateSource>,
    surfaces: Vec<String>,
    evidence: Vec<(i64, String)>,
}

/// Promote contact names per address: group candidates by casefolded
/// NFC name key, weight sightings (per-source, capped per message,
/// reply bonus), and land one fact per surviving key. A key whose name
/// merely echoes the address local part never promotes on header
/// sightings alone — client-synthesized names are exactly that noise —
/// but those echoes add their half-weight once the key was seen
/// independently (a typed signature or a salutation).
fn promote_contacts(candidates: &[NameCandidate], reply: &HashSet<(i64, String)>) -> Vec<Fact> {
    let mut by_address: HashMap<&str, Vec<&NameCandidate>> = HashMap::new();
    for candidate in candidates {
        by_address
            .entry(candidate.address.as_str())
            .or_default()
            .push(candidate);
    }
    let mut facts = Vec::new();
    for (address, address_candidates) in by_address {
        let local = local_part_name(address);
        let mut groups: HashMap<String, Vec<&NameCandidate>> = HashMap::new();
        for candidate in &address_candidates {
            groups
                .entry(fold(&candidate.name))
                .or_default()
                .push(candidate);
        }
        let mut ordered: Vec<(&String, &Vec<&NameCandidate>)> = groups.iter().collect();
        ordered.sort_by(|a, b| a.0.cmp(b.0));

        let mut stats: Vec<KeyStat> = Vec::new();
        for (key, group) in &ordered {
            let echo = key.as_str() == local;
            let independent = group.iter().any(|c| c.source != CandidateSource::Header);
            let mut per_message: BTreeMap<i64, BTreeSet<CandidateSource>> = BTreeMap::new();
            for candidate in group.iter() {
                per_message
                    .entry(candidate.message_id)
                    .or_default()
                    .insert(candidate.source);
            }
            let mut weight = 0.0;
            for (message_id, sources) in &per_message {
                let mut message_weight = 0.0;
                for source in sources {
                    message_weight += if echo && *source == CandidateSource::Header {
                        ECHO_BONUS
                    } else {
                        1.0
                    };
                }
                message_weight = message_weight.min(SIGHTING_CAP);
                if reply.contains(&(*message_id, address.to_string())) {
                    message_weight += REPLY_BONUS;
                }
                weight += message_weight;
            }
            stats.push(KeyStat {
                echo,
                independent,
                weight,
                distinct_messages: per_message.len(),
                sources: group.iter().map(|c| c.source).collect(),
                surfaces: group.iter().map(|c| c.name.clone()).collect(),
                evidence: group
                    .iter()
                    .map(|c| (c.message_id, c.span.clone()))
                    .collect(),
            });
        }
        let total_weight: f64 = stats.iter().map(|s| s.weight).sum();
        for stat in stats {
            if (stat.echo && !stat.independent) || stat.distinct_messages < 2 {
                continue;
            }
            let majority = total_weight > 0.0 && stat.weight / total_weight > 0.5;
            let status = if (stat.distinct_messages >= 3 && majority)
                || (stat.sources.len() >= 2 && stat.distinct_messages >= 2)
            {
                FactStatus::AutoAccepted
            } else {
                FactStatus::Candidate
            };
            let evidence: Vec<EvidenceSpan> = stat
                .evidence
                .iter()
                .rev()
                .take(MAX_EVIDENCE_SPANS)
                .rev()
                .map(|(message_id, span)| EvidenceSpan {
                    message_id: *message_id,
                    span: span.clone(),
                })
                .collect();
            facts.push(Fact {
                kind: KIND_CONTACT_NAME.to_string(),
                subject: address.to_string(),
                predicate: PREDICATE_DISPLAY_NAME.to_string(),
                value: best_surface(&stat.surfaces),
                status,
                evidence,
            });
        }
    }
    facts
}

struct Sighting {
    surface: String,
    message_id: i64,
    span: String,
}

/// Own-identity personas for each own address (addresses the user
/// sends from): sent-mail sender names plus corroboration from
/// received to_names, grouped by casefolded name. Every persona with
/// ≥2 sightings lands (≥3 auto-accepts) — a mailbox with several
/// signatures stays multi-name, never collapsed to one. Received
/// salutations addressed to us are deliberately skipped: bulk and
/// newsletter greetings dominate that signal.
fn own_identity_facts(rows: &[MirrorRow], own: &[String]) -> Vec<Fact> {
    let own_set: HashSet<&str> = own.iter().map(String::as_str).collect();
    let mut sightings: HashMap<(String, String), Vec<Sighting>> = HashMap::new();
    for row in rows {
        if row.mailbox_kind == "sent" {
            let (Some(sender), Some(sender_name)) =
                (row.sender.as_deref(), row.sender_name.as_deref())
            else {
                continue;
            };
            if !own_set.contains(sender) {
                continue;
            }
            let name = nfc(strip_quoted_reply_prefix(sender_name).trim());
            if name.is_empty() || !person_shaped(&name, sender) {
                continue;
            }
            sightings
                .entry((sender.to_string(), fold(&name)))
                .or_default()
                .push(Sighting {
                    surface: name.clone(),
                    message_id: row.message_id,
                    span: name,
                });
        } else {
            let Some(to_names) = row.to_names.as_deref() else {
                continue;
            };
            let Ok(map) =
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(to_names)
            else {
                continue;
            };
            for (address, value) in &map {
                if !own_set.contains(address.as_str()) {
                    continue;
                }
                let Some(raw) = value.as_str() else {
                    continue;
                };
                let name = nfc(raw.trim());
                if name.is_empty() || !person_shaped(&name, address) {
                    continue;
                }
                sightings
                    .entry((address.clone(), fold(&name)))
                    .or_default()
                    .push(Sighting {
                        surface: name.clone(),
                        message_id: row.message_id,
                        span: name,
                    });
            }
        }
    }
    let mut facts = Vec::new();
    for ((address, _key), group) in sightings {
        if group.len() < 2 {
            continue;
        }
        let status = if group.len() >= 3 {
            FactStatus::AutoAccepted
        } else {
            FactStatus::Candidate
        };
        let evidence: Vec<EvidenceSpan> = group[group.len().saturating_sub(MAX_EVIDENCE_SPANS)..]
            .iter()
            .map(|sighting| EvidenceSpan {
                message_id: sighting.message_id,
                span: sighting.span.clone(),
            })
            .collect();
        facts.push(Fact {
            kind: KIND_OWN_IDENTITY.to_string(),
            subject: address,
            predicate: PREDICATE_DISPLAY_NAME.to_string(),
            value: best_surface(&group.iter().map(|s| s.surface.clone()).collect::<Vec<_>>()),
            status,
            evidence,
        });
    }
    facts
}

fn fetch_rows(conn: &Connection) -> rusqlite::Result<Vec<MirrorRow>> {
    let mut stmt = conn.prepare(
        "SELECT m.message_id, m.mail_rowid, m.sender, m.sender_name, m.recipients,
                m.to_names,
                CASE WHEN m.body_state = 'ready' THEN m.body_text END,
                b.kind, m.conversation_id, m.date_sent
           FROM messages m JOIN mailboxes b ON b.mail_rowid = m.mailbox_id
          ORDER BY m.date_sent",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(MirrorRow {
            message_id: row.get(0)?,
            mail_rowid: row.get(1)?,
            sender: row.get(2)?,
            sender_name: row.get(3)?,
            recipients: row.get(4)?,
            to_names: row.get(5)?,
            body_text: row.get(6)?,
            mailbox_kind: row.get(7)?,
            conversation_id: row.get(8)?,
            date_sent: row.get(9)?,
        })
    })?;
    rows.collect()
}

/// One SQL pass: for every message, the addresses that later answered
/// in the same conversation with a received message — the
/// they-replied-to-us signal behind the promotion reply bonus.
fn reply_pairs(conn: &Connection) -> rusqlite::Result<HashSet<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT m.message_id, r.sender
           FROM messages m
           JOIN messages r ON r.conversation_id = m.conversation_id
           JOIN mailboxes rb ON rb.mail_rowid = r.mailbox_id
          WHERE rb.kind != 'sent'
            AND r.sender IS NOT NULL AND r.sender != ''
            AND r.date_sent IS NOT NULL AND m.date_sent IS NOT NULL
            AND r.date_sent > m.date_sent",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    rows.collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Layer0Counts {
    pub(crate) addresses_examined: u64,
    pub(crate) contact_facts: u64,
    pub(crate) own_identity_facts: u64,
}

/// Mine and land every layer-0 fact in one transaction-bound call.
/// Re-running over the same mirror is idempotent: the layer-scoped
/// supersede retires exactly this layer's prior rows for the keys it
/// writes again.
pub(crate) fn run(conn: &Connection, now_unix_ms: u64) -> rusqlite::Result<Layer0Counts> {
    let rows = fetch_rows(conn)?;
    let reply = reply_pairs(conn)?;
    let own = own_addresses(conn)?;
    let mut candidates: Vec<NameCandidate> = Vec::new();
    for row in &rows {
        if let Some(candidate) = header_names(row) {
            candidates.push(candidate);
        }
        if let Some(candidate) = signature_names(row) {
            candidates.push(candidate);
        }
        if let Some(candidate) = sent_salutations(row) {
            candidates.push(candidate);
        }
    }
    let addresses_examined = candidates
        .iter()
        .map(|candidate| candidate.address.as_str())
        .collect::<HashSet<_>>()
        .len() as u64;
    let contact = promote_contacts(&candidates, &reply);
    let identity = own_identity_facts(&rows, &own);
    let counts = Layer0Counts {
        addresses_examined,
        contact_facts: contact.len() as u64,
        own_identity_facts: identity.len() as u64,
    };
    let mut facts = contact;
    facts.extend(identity);
    facts.sort_by(|a, b| a.subject.cmp(&b.subject).then(a.value.cmp(&b.value)));
    record_aggregate_facts(conn, LAYER0_MODEL_ID, LAYER0_VERSION, &facts, now_unix_ms)?;
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::facts::live_facts;
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use rusqlite::params;

    #[derive(Default)]
    struct RowIn<'a> {
        mail_rowid: i64,
        message_id: i64,
        sent: bool,
        sender: Option<&'a str>,
        sender_name: Option<&'a str>,
        recipients: Option<&'a str>,
        to_names: Option<&'a str>,
        body: Option<&'a str>,
        conversation_id: Option<i64>,
        date_sent: i64,
    }

    impl RowIn<'_> {
        fn add(self, conn: &Connection) {
            conn.execute(
                "INSERT INTO messages
                   (mail_rowid, mailbox_id, message_id, sender, sender_name, recipients,
                    to_names, body_text, body_state, conversation_id, date_sent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    CASE WHEN ?8 IS NULL THEN 'pending' ELSE 'ready' END, ?9, ?10)",
                params![
                    self.mail_rowid,
                    if self.sent { 2 } else { 1 },
                    self.message_id,
                    self.sender,
                    self.sender_name,
                    self.recipients,
                    self.to_names,
                    self.body,
                    self.conversation_id,
                    self.date_sent
                ],
            )
            .unwrap();
        }
    }

    fn opened(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind) VALUES
             (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox'),
             (2, 'imap://t/Sent', 'acct', 'Sent Messages', 'sent')",
            [],
        )
        .unwrap();
        (conn, dir)
    }

    fn row(mail_rowid: i64, message_id: i64) -> RowIn<'static> {
        RowIn {
            mail_rowid,
            message_id,
            ..Default::default()
        }
    }

    fn values(facts: &[super::super::FactOutcome]) -> Vec<(String, super::super::FactStatus)> {
        facts.iter().map(|f| (f.value.clone(), f.status)).collect()
    }

    // ---- pure miner tests ----

    #[test]
    fn person_shape_accepts_french_armor() {
        for name in [
            "Jean-Pierre",
            "Élodie",
            "Marie-Claire de la Fontaine",
            "Charles d'Artagnan",
            "O'Brien",
        ] {
            assert!(person_shaped(name, "someone@corp.example"), "{name}");
        }
    }

    #[test]
    fn person_shape_rejects_noise() {
        for name in [
            "roch dupont",
            "de Roch",
            "Roch dupont@example.test",
            "Jean Pierre/http://x",
            "Http Roch",
            "Team",
            "Monsieur",
            "R",
            "Roch Dupont Fontaine Marie Claire",
            "Roch-Dupont-De-La-Fontaine-Extra-Long",
        ] {
            assert!(!person_shaped(name, "someone@corp.example"), "{name}");
        }
        assert!(!person_shaped("Roch", "roch@corp.example"), "local part");
        assert!(!person_shaped("Localhost", "a@LOCALHOST"), "domain");
    }

    #[test]
    fn quoted_reply_prefixes_are_stripped() {
        assert_eq!(strip_quoted_reply_prefix("Roch Dupont"), "Roch Dupont");
        assert_eq!(strip_quoted_reply_prefix("On 1 Jan 2026 Roch wrote:\n"), "");
        assert_eq!(
            strip_quoted_reply_prefix("Le 1 janvier, Roch a écrit :"),
            ""
        );
        assert_eq!(
            strip_quoted_reply_prefix("De : a@x.test\nEnvoyé : hier\nRoch Dupont"),
            "Roch Dupont",
            "multi-line FR forward block"
        );
        assert_eq!(
            strip_quoted_reply_prefix("De : a@x.test Envoyé : hier"),
            "",
            "single-line FR forward block"
        );
        assert_eq!(strip_quoted_reply_prefix("> Roch Dupont"), "");
    }

    #[test]
    fn salutation_name_extracts_and_filters() {
        let addr = "contact@corp.example";
        let extracts = [
            ("Bonjour Roch,", "Roch"),
            ("Salut Roch", "Roch"),
            ("Hi Roch,", "Roch"),
            ("Cher Jean-Pierre,", "Jean-Pierre"),
            ("bonsoir Élodie !", "Élodie"),
        ];
        for (line, expected) in extracts {
            assert_eq!(salutation_name(line, addr).as_deref(), Some(expected));
        }
        for line in [
            "Bonjour Madame,",
            "Bonjour Monsieur Dupont :",
            "Bonjour à tous,",
            "Bonjour,",
            "Voici le dossier.",
        ] {
            assert_eq!(salutation_name(line, addr), None, "{line}");
        }
        assert_eq!(
            salutation_name("Bonjour Roch,", "roch@corp.example"),
            None,
            "the greeted name is the address local part"
        );
    }

    #[test]
    fn signoff_cues_match_exact_lines_only() {
        for line in [
            "Cordialement,",
            "Bien à vous !",
            "Best regards,",
            "best",
            "Bien cordialement.",
        ] {
            assert!(is_signoff_cue(line), "{line}");
        }
        for line in ["Merci beaucoup", "Cordialement et merci", "> Cordialement,"] {
            assert!(!is_signoff_cue(line), "{line}");
        }
    }

    fn miner_row(body: Option<&str>, sender: Option<&str>) -> MirrorRow {
        MirrorRow {
            message_id: 1,
            mail_rowid: 1,
            sender: sender.map(str::to_string),
            sender_name: None,
            recipients: None,
            to_names: None,
            body_text: body.map(str::to_string),
            mailbox_kind: "inbox".to_string(),
            conversation_id: None,
            date_sent: None,
        }
    }

    #[test]
    fn signature_names_takes_last_cue_tail() {
        let body = "Merci pour le retour.\n\nCordialement,\nRoch Dupont\n\n--\nenvoyé depuis mon téléphone";
        let candidate = signature_names(&miner_row(Some(body), Some("roch@corp.example"))).unwrap();
        assert_eq!(candidate.name, "Roch Dupont");
        assert_eq!(candidate.source, CandidateSource::Signature);
        assert_eq!(candidate.span, "Roch Dupont");
    }

    #[test]
    fn signature_names_ignores_quoted_tail() {
        let quoted = "Texte du message.\n\nCordialement,\n> Best,\n> Roch Dupont";
        assert!(signature_names(&miner_row(Some(quoted), Some("roch@corp.example"))).is_none());
        let later_real = "Un mot.\nBest,\n> quoted noise\n\nRoch Dupont";
        let candidate =
            signature_names(&miner_row(Some(later_real), Some("roch@corp.example"))).unwrap();
        assert_eq!(candidate.name, "Roch Dupont");
    }

    #[test]
    fn signature_names_skips_past_four_tail_lines() {
        let body = "Texte.\n\nCordialement,\nLigne 1\nLigne 2\nLigne 3\nLigne 4\nRoch Dupont";
        assert!(signature_names(&miner_row(Some(body), Some("roch@corp.example"))).is_none());
    }

    fn sent_row(body: &str, recipients: &str, to_names: &str) -> MirrorRow {
        MirrorRow {
            message_id: 1,
            mail_rowid: 1,
            sender: Some("me@corp.example".to_string()),
            sender_name: None,
            recipients: Some(recipients.to_string()),
            to_names: Some(to_names.to_string()),
            body_text: Some(body.to_string()),
            mailbox_kind: "sent".to_string(),
            conversation_id: None,
            date_sent: None,
        }
    }

    #[test]
    fn sole_to_recipient_requires_exactly_one() {
        let one = sent_row(
            "Bonjour Roch,\nSuite demain.",
            "contact@corp.example",
            r#"{"contact@corp.example":""}"#,
        );
        let candidate = sent_salutations(&one).unwrap();
        assert_eq!(candidate.name, "Roch");
        assert_eq!(candidate.address, "contact@corp.example");
        assert_eq!(candidate.source, CandidateSource::Salutation);

        let two = sent_row(
            "Bonjour Roch,",
            "contact@corp.example marie@corp.example",
            r#"{"contact@corp.example":""}"#,
        );
        assert!(sent_salutations(&two).is_none());
        let received = MirrorRow {
            mailbox_kind: "inbox".to_string(),
            ..sent_row(
                "Bonjour Roch,",
                "contact@corp.example",
                r#"{"contact@corp.example":""}"#,
            )
        };
        assert!(sent_salutations(&received).is_none());
    }

    // ---- store-level orchestrator tests ----

    #[test]
    fn header_display_names_land_as_contact_evidence() {
        let (conn, dir) = opened("l0-header");
        for (rowid, mid) in [(1, 101), (2, 102), (3, 103)] {
            RowIn {
                sender: Some("roch@corp.example"),
                sender_name: Some("Roch Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(
            (
                counts.addresses_examined,
                counts.contact_facts,
                counts.own_identity_facts
            ),
            (1, 1, 0)
        );
        let live = live_facts(&conn, KIND_CONTACT_NAME, "roch@corp.example").unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].value, "Roch Dupont");
        assert_eq!(live[0].status, FactStatus::AutoAccepted);
        assert_eq!(live[0].evidence.len(), 3);
        assert_eq!(live[0].model_id.as_deref(), Some(LAYER0_MODEL_ID));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn local_part_echo_alone_never_promotes() {
        let (conn, dir) = opened("l0-echo");
        for (rowid, mid) in [(1, 101), (2, 102), (3, 103), (4, 104)] {
            RowIn {
                sender: Some("roch.dupont@corp.example"),
                sender_name: Some("Roch Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(counts.contact_facts, 0);
        assert!(
            live_facts(&conn, KIND_CONTACT_NAME, "roch.dupont@corp.example")
                .unwrap()
                .is_empty()
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn echo_key_promotes_with_an_independently_typed_signature() {
        let (conn, dir) = opened("l0-echo-signature");
        for (rowid, mid) in [(1, 101), (2, 102)] {
            RowIn {
                sender: Some("roch.dupont@corp.example"),
                sender_name: Some("Roch Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        RowIn {
            sender: Some("roch.dupont@corp.example"),
            body: Some("Voici le fichier.\n\nBien cordialement,\nRoch Dupont"),
            date_sent: 1_740_000_200,
            ..row(3, 103)
        }
        .add(&conn);
        run(&conn, 1_000).unwrap();
        let live = live_facts(&conn, KIND_CONTACT_NAME, "roch.dupont@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![("Roch Dupont".to_string(), FactStatus::AutoAccepted)],
            "a typed signature makes the echo key independently seen"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quoted_prefix_garbage_in_sender_name_is_rejected() {
        let (conn, dir) = opened("l0-quoted-prefix");
        for (rowid, mid) in [(1, 101), (2, 102)] {
            RowIn {
                sender: Some("roch@corp.example"),
                sender_name: Some("On 1 Jan 2026, at 10:00, roch@corp.example wrote:"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(counts.contact_facts, 0);

        RowIn {
            sender: Some("roch@corp.example"),
            sender_name: Some("De : a@x.test\nEnvoyé : hier\nRoch Dupont"),
            date_sent: 1_740_000_300,
            ..row(3, 103)
        }
        .add(&conn);
        RowIn {
            sender: Some("roch@corp.example"),
            sender_name: Some("Roch Dupont"),
            date_sent: 1_740_000_400,
            ..row(4, 104)
        }
        .add(&conn);
        run(&conn, 2_000).unwrap();
        let live = live_facts(&conn, KIND_CONTACT_NAME, "roch@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![("Roch Dupont".to_string(), FactStatus::Candidate)]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sent_salutations_promote_the_single_addressee() {
        let (conn, dir) = opened("l0-salutation");
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            recipients: Some("contact@corp.example"),
            to_names: Some(r#"{"contact@corp.example":""}"#),
            body: Some("Bonjour Roch,\n\nVoici le dossier demandé."),
            date_sent: 1_740_000_100,
            ..row(1, 201)
        }
        .add(&conn);
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            recipients: Some("contact@corp.example"),
            to_names: Some(r#"{"contact@corp.example":""}"#),
            body: Some("Salut Roch\nOn voit ça demain."),
            date_sent: 1_740_000_200,
            ..row(2, 202)
        }
        .add(&conn);
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(counts.contact_facts, 1);
        let live = live_facts(&conn, KIND_CONTACT_NAME, "contact@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![("Roch".to_string(), FactStatus::Candidate)]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn salutation_noise_never_lands() {
        let (conn, dir) = opened("l0-salutation-noise");
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            recipients: Some("contact@corp.example"),
            to_names: Some(r#"{"contact@corp.example":""}"#),
            body: Some("Bonjour Madame,\n\nLe dossier."),
            date_sent: 1_740_000_100,
            ..row(1, 201)
        }
        .add(&conn);
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            recipients: Some("contact@corp.example marie@corp.example"),
            to_names: Some(r#"{"contact@corp.example":""}"#),
            body: Some("Bonjour Roch,\n\nLe dossier."),
            date_sent: 1_740_000_200,
            ..row(2, 202)
        }
        .add(&conn);
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            recipients: Some("contact@corp.example"),
            to_names: Some(r#"{"contact@corp.example":""}"#),
            body: Some("Voici le dossier, comme convenu."),
            date_sent: 1_740_000_300,
            ..row(3, 203)
        }
        .add(&conn);
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(
            (counts.contact_facts, counts.own_identity_facts),
            (0, 0),
            "honorific, two recipients, and no-cue bodies all skip"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn two_sources_on_two_messages_auto_accept() {
        let (conn, dir) = opened("l0-two-sources");
        RowIn {
            sender: Some("roch@corp.example"),
            sender_name: Some("Roch Dupont"),
            date_sent: 1_740_000_100,
            ..row(1, 101)
        }
        .add(&conn);
        RowIn {
            sender: Some("roch@corp.example"),
            body: Some("Parfait.\n\nCordialement,\nRoch Dupont"),
            date_sent: 1_740_000_200,
            ..row(2, 102)
        }
        .add(&conn);
        run(&conn, 1_000).unwrap();
        let live = live_facts(&conn, KIND_CONTACT_NAME, "roch@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![("Roch Dupont".to_string(), FactStatus::AutoAccepted)],
            "header + signature agreeing on two messages"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn single_sighting_never_lands() {
        let (conn, dir) = opened("l0-single");
        RowIn {
            sender: Some("roch@corp.example"),
            sender_name: Some("Roch Dupont"),
            date_sent: 1_740_000_100,
            ..row(1, 101)
        }
        .add(&conn);
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(counts.contact_facts, 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn majority_share_flips_to_the_competing_name() {
        let (conn, dir) = opened("l0-majority");
        for (rowid, mid) in [(1, 101), (2, 102)] {
            RowIn {
                sender: Some("contact@corp.example"),
                sender_name: Some("Roch Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        RowIn {
            sender: Some("contact@corp.example"),
            sender_name: Some("Rock Dupont"),
            date_sent: 1_740_000_300,
            ..row(3, 103)
        }
        .add(&conn);
        run(&conn, 1_000).unwrap();
        let live = live_facts(&conn, KIND_CONTACT_NAME, "contact@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![("Roch Dupont".to_string(), FactStatus::Candidate)],
            "the lone competitor stays below the D bar"
        );

        for (rowid, mid) in [(4, 104), (5, 105)] {
            RowIn {
                sender: Some("contact@corp.example"),
                sender_name: Some("Rock Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        run(&conn, 2_000).unwrap();
        let live = live_facts(&conn, KIND_CONTACT_NAME, "contact@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![
                ("Roch Dupont".to_string(), FactStatus::Candidate),
                ("Rock Dupont".to_string(), FactStatus::AutoAccepted),
            ],
            "3 of 5 sightings with majority share auto-accepts"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reply_bonus_tips_the_majority_share() {
        let (conn, dir) = opened("l0-reply-bonus");
        for (rowid, mid, conversation) in [(1, 101, Some(7)), (2, 102, None), (3, 103, None)] {
            RowIn {
                sender: Some("contact@corp.example"),
                sender_name: Some("Roch Dupont"),
                conversation_id: conversation,
                date_sent: 100 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        for (rowid, mid) in [(4, 104), (5, 105), (6, 106)] {
            RowIn {
                sender: Some("contact@corp.example"),
                sender_name: Some("Rock Dupont"),
                date_sent: 100 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        RowIn {
            sender: Some("contact@corp.example"),
            conversation_id: Some(7),
            date_sent: 900,
            ..row(9, 109)
        }
        .add(&conn);
        run(&conn, 1_000).unwrap();
        let live = live_facts(&conn, KIND_CONTACT_NAME, "contact@corp.example").unwrap();
        assert_eq!(
            values(&live),
            vec![
                ("Roch Dupont".to_string(), FactStatus::AutoAccepted),
                ("Rock Dupont".to_string(), FactStatus::Candidate),
            ],
            "weight 4 vs 3 — the reply turned the 3/6 tie into a 4/7 majority"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn own_identity_keeps_multi_name_personas_and_upgrades_by_sightings() {
        let (conn, dir) = opened("l0-own-identity");
        for (rowid, mid) in [(1, 201), (2, 202)] {
            RowIn {
                sent: true,
                sender: Some("me@corp.example"),
                sender_name: Some("Marc Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        for (rowid, mid) in [(3, 203), (4, 204)] {
            RowIn {
                sent: true,
                sender: Some("me@corp.example"),
                sender_name: Some("Marc-André Fortin"),
                date_sent: 1_740_000_100 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        for (rowid, mid) in [(5, 205), (6, 206), (7, 207)] {
            RowIn {
                sent: true,
                sender: Some("solo@corp.example"),
                sender_name: Some("Solo Nomme"),
                date_sent: 1_740_000_200 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        run(&conn, 1_000).unwrap();
        let me = live_facts(&conn, KIND_OWN_IDENTITY, "me@corp.example").unwrap();
        assert_eq!(
            values(&me),
            vec![
                ("Marc Dupont".to_string(), FactStatus::Candidate),
                ("Marc-André Fortin".to_string(), FactStatus::Candidate),
            ],
            "multi-name mailboxes stay multi-name"
        );
        let solo = live_facts(&conn, KIND_OWN_IDENTITY, "solo@corp.example").unwrap();
        assert_eq!(
            values(&solo),
            vec![("Solo Nomme".to_string(), FactStatus::AutoAccepted)]
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn to_names_corroboration_completes_a_persona() {
        let (conn, dir) = opened("l0-corroboration");
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            sender_name: Some("Marc Dupont"),
            date_sent: 1_740_000_100,
            ..row(1, 201)
        }
        .add(&conn);
        RowIn {
            sender: Some("other@corp.example"),
            recipients: Some("me@corp.example"),
            to_names: Some(r#"{"me@corp.example":"Marc Dupont"}"#),
            date_sent: 1_740_000_200,
            ..row(2, 202)
        }
        .add(&conn);
        run(&conn, 1_000).unwrap();
        let me = live_facts(&conn, KIND_OWN_IDENTITY, "me@corp.example").unwrap();
        assert_eq!(
            values(&me),
            vec![("Marc Dupont".to_string(), FactStatus::Candidate)],
            "one sent persona + one received to_names sighting = 2 sightings"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn own_identity_under_two_sightings_lands_nothing() {
        let (conn, dir) = opened("l0-own-single");
        RowIn {
            sent: true,
            sender: Some("me@corp.example"),
            sender_name: Some("Marc Dupont"),
            date_sent: 1_740_000_100,
            ..row(1, 201)
        }
        .add(&conn);
        let counts = run(&conn, 1_000).unwrap();
        assert_eq!(counts.own_identity_facts, 0);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rerun_is_idempotent_on_the_effective_view() {
        let (conn, dir) = opened("l0-idempotent");
        for (rowid, mid) in [(1, 101), (2, 102), (3, 103)] {
            RowIn {
                sender: Some("roch@corp.example"),
                sender_name: Some("Roch Dupont"),
                date_sent: 1_740_000_000 + mid,
                ..row(rowid, mid)
            }
            .add(&conn);
        }
        let first = run(&conn, 1_000).unwrap();
        let first_live = live_facts(&conn, KIND_CONTACT_NAME, "roch@corp.example").unwrap();
        let second = run(&conn, 2_000).unwrap();
        let second_live = live_facts(&conn, KIND_CONTACT_NAME, "roch@corp.example").unwrap();
        assert_eq!(first, second);
        assert_eq!(values(&first_live), values(&second_live));
        assert_eq!(first_live.len(), 1);
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM facts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total, 2, "superseded generation kept as audit");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
