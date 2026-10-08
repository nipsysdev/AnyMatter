//! The fairness-law gate: every strict-count answer must be
//! reader-derivable from the mail itself, through varied evidence
//! (docs/spec-112-corpus-v2.md §7). A counted matter whose members
//! carry no sanctioned anchoring never freezes.

use super::{error, Ctx, Finding};
use crate::schema::{Email, Evidence, LookupStep, Matter, Query, World};
use std::collections::{BTreeSet, HashMap, HashSet};

/// A fully-evidenced matter with at least this many members must carry
/// all three evidence forms.
const ALL_FORMS_FLOOR: usize = 6;

/// Matters a strict-count query counts: emails_of_matter or
/// threads_of_matter directly followed by count. Generic over the
/// query set — no query id is ever hardcoded.
pub fn strict_count_matters(queries: &[Query]) -> BTreeSet<String> {
    let mut strict = BTreeSet::new();
    for query in queries {
        for pair in query.lookup.steps.windows(2) {
            if let [LookupStep::EmailsOfMatter { matter } | LookupStep::ThreadsOfMatter { matter }, LookupStep::Count] =
                pair
            {
                strict.insert(matter.clone());
            }
        }
    }
    strict
}

/// True when the world carries the corpus-v2 anchoring dial: any
/// evidence form or evidence profile anywhere. Pre-v2 frozen worlds
/// predate the dial and the fairness law's enforcement, so the gate
/// stays silent on them; it arms the moment a dial-bearing world is
/// authored, and a dial-bearing world with missing evidence errors.
fn dial_present(world: &World) -> bool {
    world.emails.iter().any(|email| email.evidence.is_some())
        || world
            .matters
            .iter()
            .any(|matter| matter.evidence_profile.is_some())
}

/// ERROR lines for every strict-count matter whose gold members are
/// not derivable through varied evidence. Empty = pass.
pub fn strict_count_evidence(world: &World) -> Vec<String> {
    matter_evidence_errors(world)
        .into_iter()
        .map(|(_, line)| line)
        .collect()
}

pub(super) fn check(ctx: &Ctx) -> Vec<Finding> {
    matter_evidence_errors(ctx.world)
        .into_iter()
        .map(|(target, message)| error("strict-evidence", target, message))
        .collect()
}

fn matter_evidence_errors(world: &World) -> Vec<(String, String)> {
    if !dial_present(world) {
        return Vec::new();
    }
    let strict = strict_count_matters(&world.queries);
    let emails: HashMap<&str, &Email> = world.emails.iter().map(|e| (e.id.as_str(), e)).collect();
    let mut out = Vec::new();
    for matter in world.matters.iter().filter(|m| strict.contains(&m.id)) {
        out.extend(matter_errors(world, matter, &emails));
    }
    out
}

/// The names of every entity this email involves — participants and
/// mentions — whose mention in a note is participation, not matter
/// evidence. A matter's short reference form can equal an involved
/// org's name ("Fondation Rivière"), so those names mask out of the
/// mis-mint scan before surfaces are matched.
fn involved_entity_names(world: &World, email: &Email) -> Vec<String> {
    let mut ids: Vec<&str> = Vec::new();
    if let Some(person) = email.sender.person.as_deref() {
        ids.push(person);
    }
    if let Some(org) = email.sender.organization.as_deref() {
        ids.push(org);
    }
    for participant in email.to.iter().chain(&email.cc).chain(&email.reply_to) {
        if let Some(person) = participant.person.as_deref() {
            ids.push(person);
        }
        if let Some(org) = participant.organization.as_deref() {
            ids.push(org);
        }
    }
    ids.extend(email.mentions.iter().map(String::as_str));
    let mut names = Vec::new();
    for id in ids {
        if let Some(person) = world.cast.people.iter().find(|p| p.id == id) {
            names.push(person.canonical.name.clone());
        }
        if let Some(org) = world.cast.organizations.iter().find(|o| o.id == id) {
            names.push(org.name.clone());
        }
    }
    names
}

/// Blank every involved-entity name out of a note (case-insensitive),
/// so a surface match cannot ride a participant's name.
fn mask_names(note: &str, names: &[String]) -> String {
    let mut chars: Vec<char> = note.chars().collect();
    for name in names {
        let needle: Vec<char> = name.chars().collect();
        if needle.is_empty() || chars.len() < needle.len() {
            continue;
        }
        for start in 0..=chars.len() - needle.len() {
            let end = start + needle.len();
            let matches = chars[start..end]
                .iter()
                .zip(&needle)
                .all(|(c, n)| c.eq_ignore_ascii_case(n));
            if matches {
                for slot in &mut chars[start..end] {
                    *slot = '□';
                }
            }
        }
    }
    chars.into_iter().collect()
}

fn matter_errors(
    world: &World,
    matter: &Matter,
    emails: &HashMap<&str, &Email>,
) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let members: Vec<&Email> = matter
        .emails
        .iter()
        .filter_map(|link| emails.get(link.email.as_str()).copied())
        .filter(|email| seen.insert(email.id.as_str()))
        .collect();
    if members.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for member in &members {
        if member.evidence.is_none() {
            out.push((
                format!("{}/{}", matter.id, member.id),
                format!(
                    "strict-count evidence: {} member {} carries no evidence form — a counted answer must be reader-derivable",
                    matter.id, member.id
                ),
            ));
        }
    }
    let evidenced: Vec<(&Email, Evidence)> = members
        .iter()
        .filter_map(|email| email.evidence.map(|form| (*email, form)))
        .collect();
    let count_of = |form: Evidence| evidenced.iter().filter(|(_, f)| *f == form).count();
    let distinct = {
        let forms: HashSet<Evidence> = evidenced.iter().map(|(_, f)| *f).collect();
        forms.len()
    };
    if !evidenced.is_empty() && distinct < 2 {
        out.push((
            matter.id.clone(),
            format!(
                "strict-count evidence: {} shows {} distinct evidence forms across {} members — needs ≥2",
                matter.id, distinct, members.len()
            ),
        ));
    }
    if members.len() >= ALL_FORMS_FLOOR && distinct < 3 {
        let missing: Vec<&str> = [Evidence::Name, Evidence::Content, Evidence::Chain]
            .iter()
            .filter(|form| count_of(**form) == 0)
            .map(|form| match form {
                Evidence::Name => "name",
                Evidence::Content => "content",
                Evidence::Chain => "chain",
            })
            .collect();
        out.push((
            matter.id.clone(),
            format!(
                "strict-count evidence: {} ({} members) lacks evidence form {} — matters with ≥{} members need name+content+chain",
                matter.id,
                members.len(),
                missing.join(", "),
                ALL_FORMS_FLOOR
            ),
        ));
    }
    let anchored_threads: HashSet<&str> = evidenced
        .iter()
        .filter(|(_, form)| matches!(form, Evidence::Name | Evidence::Content))
        .map(|(email, _)| email.thread.as_str())
        .collect();
    for (member, form) in &evidenced {
        match form {
            Evidence::Chain => {
                if !anchored_threads.contains(member.thread.as_str()) {
                    out.push((
                        format!("{}/{}", matter.id, member.id),
                        format!(
                            "strict-count evidence: {} chain-evidenced {} shares no thread with a name- or content-evidenced member",
                            matter.id, member.id
                        ),
                    ));
                }
            }
            Evidence::Content => {
                let note = member.notes.as_deref().map(str::trim);
                match note {
                    None | Some("") => out.push((
                        format!("{}/{}", matter.id, member.id),
                        format!(
                            "strict-count evidence: {} content-evidenced {} has no authored note carrying the work's substance",
                            matter.id, member.id
                        ),
                    )),
                    Some(note) => {
                        // The surfaces a reader counts as naming the
                        // matter: the full name and its sanctioned short
                        // form. Involved-entity names mask out first so a
                        // participant org whose name equals the short
                        // form is participation, not a name leak.
                        let surfaces =
                            crate::expand::skeleton::vocabulary::matter_surfaces(&matter.name);
                        let masked = mask_names(note, &involved_entity_names(world, member));
                        if let Some(surface) = surfaces
                            .iter()
                            .find(|surface| masked.to_lowercase().contains(&surface.to_lowercase()))
                        {
                            out.push((
                                format!("{}/{}", matter.id, member.id),
                                format!(
                                    "strict-count evidence: {} content-evidenced {} names the matter in its note ('{surface}' — mis-minted name evidence)",
                                    matter.id, member.id
                                ),
                            ));
                        }
                    }
                }
            }
            Evidence::Name => {}
        }
    }
    if count_of(Evidence::Name) == 0 {
        out.push((
            matter.id.clone(),
            format!(
                "strict-count evidence: {} has no name-evidenced member — a counted matter needs at least one name surface",
                matter.id
            ),
        ));
    }
    out
}
