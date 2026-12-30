//! Threading truth: Message-ID minting, the parent-edge graph from
//! Thread.structure, References/In-Reply-To chains, and the final
//! subject line per email (reply normalization, fork passthrough,
//! collision pins).

use super::emit::FrozenBody;
use crate::generate::stable_hash;
use crate::schema::{Email, StructureEdge, ThreadKind, World};
use chrono::Utc;
use std::collections::{BTreeMap, HashSet};

pub fn sender_domain(address: &str) -> &str {
    match address.rsplit_once('@') {
        Some((_, domain)) => domain,
        None => address,
    }
}

/// `<{id-left}@{sender_domain}>` — the id-left is a per-persona
/// client fingerprint: Apple Mail mints uppercase UUIDs, provider
/// webmail mints long base64ish tokens, Exchange mints hex. Machine
/// senders keep transport-shaped ids (ESP token, Mailman list
/// sequence, Postfix daemon stamp); the RHS always stays the sender
/// domain. This is the single minting point — In-Reply-To,
/// References, the round-trip validator, and the manifest join key
/// all derive their ids from here.
pub fn message_id_for(scenario_id: &str, email: &Email) -> String {
    message_id_from_parts(
        scenario_id,
        &email.id,
        &email.sender.address,
        email.sender.person.is_some(),
        email.flags.is_mailing_list,
        email.date,
    )
}

/// The minting core every Message-ID derives from — emission over a
/// world `Email`, the expected/manifest side over the projected row
/// (id, sender address, person flag, list flag, instant). The
/// persona-family fingerprint keys on the sender ADDRESS, the one
/// identity both sides hold: addresses are entity-unique in the
/// world, so per-address families are per-persona families.
pub fn message_id_from_parts(
    scenario_id: &str,
    email_id: &str,
    from_addr: &str,
    sender_is_person: bool,
    is_mailing_list: bool,
    date: chrono::DateTime<chrono::Utc>,
) -> String {
    let domain = sender_domain(from_addr);
    format!(
        "<{}@{}>",
        id_left(
            scenario_id,
            email_id,
            from_addr,
            sender_is_person,
            is_mailing_list,
            date,
            domain
        ),
        domain
    )
}

fn id_left(
    scenario: &str,
    email_id: &str,
    from_addr: &str,
    sender_is_person: bool,
    is_mailing_list: bool,
    date: chrono::DateTime<Utc>,
    domain: &str,
) -> String {
    if super::headers::is_dsn_addr(from_addr) {
        return postfix_left(scenario, email_id, date);
    }
    if sender_is_person {
        return match persona_family(scenario, from_addr) {
            PersonaFamily::AppleMail => uuid_upper(stable_hash(&["mid", scenario, email_id])),
            PersonaFamily::ProviderWebmail => webmail_left(
                stable_hash(&["mid", scenario, email_id]),
                (24 + stable_hash(&["mid-len", scenario, email_id]) % 10) as usize,
            ),
            PersonaFamily::Exchange => hex_left(stable_hash(&["mid", scenario, email_id]), 32),
        };
    }
    if is_mailing_list {
        // The list manager posts through its own software.
        let list_name = domain.split('.').next().unwrap_or(domain);
        return format!(
            "{}.{}.{:04}",
            list_name,
            date.format("%Y%m%d"),
            1 + stable_hash(&["mid-seq", scenario, email_id]) % 900
        );
    }
    // Machine senders fronted by a bulk transport.
    format!(
        "{}.{}",
        hex_left(stable_hash(&["mid", scenario, email_id]), 32),
        1_000_000 + stable_hash(&["mid-esp", scenario, email_id]) % 9_000_000
    )
}

/// ≈40% Apple Mail, ≈40% provider webmail, ≈20% Exchange — one
/// client per persona, stable across every email the persona sends.
enum PersonaFamily {
    AppleMail,
    ProviderWebmail,
    Exchange,
}

fn persona_family(scenario: &str, sender_addr: &str) -> PersonaFamily {
    match stable_hash(&["mid-family", scenario, sender_addr]) % 10 {
        0..=3 => PersonaFamily::AppleMail,
        4..=7 => PersonaFamily::ProviderWebmail,
        _ => PersonaFamily::Exchange,
    }
}

/// Apple Mail: uppercase UUID with the v4 version and variant nibbles.
fn uuid_upper(seed: u64) -> String {
    let mut bytes = [0u8; 16];
    let mut stream = seed;
    for byte in bytes.iter_mut() {
        stream = stream
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *byte = (stream >> 33) as u8;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Provider webmail: base64ish token with a couple of dots.
fn webmail_left(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut stream = seed;
    let mut out = String::from("CA");
    for index in 0..len {
        stream = stream
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        if index > 6 && index % 11 == 3 {
            out.push('.');
        } else {
            out.push(ALPHABET[((stream >> 33) % 64) as usize] as char);
        }
    }
    out
}

fn hex_left(seed: u64, len: usize) -> String {
    let mut stream = seed;
    let mut out = String::with_capacity(len);
    while out.len() < len {
        stream = stream
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push_str(&format!("{:016x}", stream));
    }
    out.truncate(len);
    out
}

/// Postfix daemon mint: `yyyymmddHHMMSS.QUEUEID` stamped at the
/// bounce's send instant.
fn postfix_left(scenario: &str, email_id: &str, date: chrono::DateTime<Utc>) -> String {
    format!(
        "{}.{}",
        date.format("%Y%m%d%H%M%S"),
        upper_alnum(stable_hash(&["mid-qid", scenario, email_id]), 11)
    )
}

fn upper_alnum(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut stream = seed;
    (0..len)
        .map(|_| {
            stream = stream
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ALPHABET[((stream >> 33) % 36) as usize] as char
        })
        .collect()
}

/// The parent-edge graph of the whole world: one edge per non-root
/// email, aggregated across threads (email ids are world-unique).
pub struct ThreadMap<'a> {
    parent_edges: BTreeMap<&'a str, &'a StructureEdge>,
    emails: BTreeMap<&'a str, &'a Email>,
}

impl<'a> ThreadMap<'a> {
    pub fn new(world: &'a World) -> Self {
        ThreadMap {
            parent_edges: world
                .threads
                .iter()
                .flat_map(|thread| thread.structure.iter().flatten())
                .map(|edge| (edge.email.as_str(), edge))
                .collect(),
            emails: world
                .emails
                .iter()
                .map(|email| (email.id.as_str(), email))
                .collect(),
        }
    }

    pub fn edge(&self, email_id: &str) -> Option<&'a StructureEdge> {
        self.parent_edges.get(email_id).copied()
    }

    pub fn email(&self, email_id: &str) -> Option<&'a Email> {
        self.emails.get(email_id).copied()
    }

    /// Ancestors of an email, root first, the email itself excluded.
    /// `omit_references` edges still count: the truth chain keeps them,
    /// only the wire header disappears.
    pub fn ancestors(&self, email_id: &str) -> Vec<&'a Email> {
        let mut chain = Vec::new();
        let mut seen: HashSet<&'a str> = HashSet::new();
        let mut current = email_id;
        while let Some(edge) = self.parent_edges.get(current) {
            if !seen.insert(edge.parent.as_str()) {
                break;
            }
            match self.emails.get(edge.parent.as_str()) {
                Some(parent) => {
                    chain.push(*parent);
                    current = edge.parent.as_str();
                }
                None => break,
            }
        }
        chain.reverse();
        chain
    }
}

/// The final subject line for every email: pinned subjects verbatim,
/// roots verbatim, chain/broken replies one `Re: ` over their stripped
/// envelope subject (never stacked), forks the parent's line verbatim.
pub fn subject_plan(
    world: &World,
    bodies: &BTreeMap<String, FrozenBody>,
) -> BTreeMap<String, String> {
    let mut plan = BTreeMap::new();
    for thread in &world.threads {
        let edges: BTreeMap<&str, &StructureEdge> = thread
            .structure
            .iter()
            .flatten()
            .map(|edge| (edge.email.as_str(), edge))
            .collect();
        let mut thread_subjects: BTreeMap<&str, String> = BTreeMap::new();
        for email_id in &thread.emails {
            let envelope_subject = bodies
                .get(email_id)
                .map(|body| body.subject.clone())
                .unwrap_or_default();
            let subject = match (&thread.subject_pinned, edges.get(email_id.as_str())) {
                (Some(pinned), _) => pinned.clone(),
                (None, None) => envelope_subject,
                (None, Some(edge)) => {
                    let parent_subject = thread_subjects
                        .get(edge.parent.as_str())
                        .cloned()
                        .unwrap_or_default();
                    match thread.kind {
                        ThreadKind::Fork => parent_subject,
                        _ => reply_subject(&envelope_subject, &parent_subject),
                    }
                }
            };
            thread_subjects.insert(email_id.as_str(), subject);
        }
        for (email_id, subject) in thread_subjects {
            plan.insert(email_id.to_string(), subject);
        }
    }
    plan
}

fn reply_subject(envelope_subject: &str, parent_subject: &str) -> String {
    let own_base = strip_reply_prefix(envelope_subject);
    if !own_base.is_empty() {
        return format!("Re: {own_base}");
    }
    let parent_base = strip_reply_prefix(parent_subject);
    if !parent_base.is_empty() {
        return format!("Re: {parent_base}");
    }
    "Re:".to_string()
}

/// Peel every leading `Re:` (case-insensitive) plus following space.
pub fn strip_reply_prefix(subject: &str) -> String {
    let mut rest = subject.trim_start_matches([' ', '\t']);
    while rest.len() >= 3 && rest.is_char_boundary(3) && rest[..3].eq_ignore_ascii_case("re:") {
        rest = rest[3..].trim_start_matches([' ', '\t']);
    }
    rest.to_string()
}

#[cfg(test)]
mod tests {
    use super::strip_reply_prefix;

    #[test]
    fn multibyte_char_at_prefix_boundary_leaves_subject_unchanged() {
        assert_eq!(strip_reply_prefix("Re—studio"), "Re—studio");
    }

    #[test]
    fn ascii_reply_prefix_strips_repeatedly() {
        assert_eq!(
            strip_reply_prefix("Re: Re: Prêt matériel studio"),
            "Prêt matériel studio"
        );
        assert_eq!(
            strip_reply_prefix("résumé de la réunion"),
            "résumé de la réunion"
        );
    }
}
