//! Threading truth: Message-ID minting, the parent-edge graph from
//! Thread.structure, References/In-Reply-To chains, and the final
//! subject line per email (reply normalization, fork passthrough,
//! collision pins).

use super::emit::FrozenBody;
use crate::schema::{Email, StructureEdge, ThreadKind, World};
use std::collections::{BTreeMap, HashSet};

pub fn sender_domain(address: &str) -> &str {
    match address.rsplit_once('@') {
        Some((_, domain)) => domain,
        None => address,
    }
}

/// `<{email_id_lowercase}.{scenario_id}@{sender_domain}>`
pub fn message_id_for(scenario_id: &str, email: &Email) -> String {
    format!(
        "<{}.{}@{}>",
        email.id.to_lowercase(),
        scenario_id,
        sender_domain(&email.sender.address)
    )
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
    while rest.len() >= 3 && rest[..3].eq_ignore_ascii_case("re:") && rest.is_char_boundary(3) {
        rest = rest[3..].trim_start_matches([' ', '\t']);
    }
    rest.to_string()
}
