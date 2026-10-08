//! The fairness-law gate: every strict-count answer must be
//! reader-derivable from the mail itself, through varied evidence
//! (docs/spec-112-corpus-v2.md §7). A counted matter whose members
//! carry no sanctioned anchoring never freezes.

use super::{error, warn, Ctx, Finding};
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
        .chain(
            projection_errors(ctx.world)
                .into_iter()
                .map(|(target, message)| warn("projection-evidence", target, message)),
        )
        .collect()
}

/// WARN findings for projection questions whose organization answer is
/// not derivable from the mail. Scope: dial-present worlds, and
/// queries whose steps are exactly `[resolve_alias, project]` with an
/// organization field. The entity comes from an explicit tie-break
/// when set; otherwise the alias form must resolve to exactly one cast
/// entity through the shared surface derivation — ambiguous or
/// unresolvable forms emit their own warning, so the rule's own
/// defect class cannot escape detection exactly when the tie-break is
/// absent. A query passes when at least one email shows the entity
/// (participant or designated mention) together with a designated
/// mention of its canonical organization: the designated mention is
/// the one surface the generator guarantees lands in a body
/// (Anchor::Mention), so the tie stays reader-derivable.
///
/// Severity is WARN, not ERROR. The violation class is real — the
/// corpus-v2 defect this rule was written for was a collision query
/// whose organization answer existed only in the world file. But the
/// skeleton does not yet mint org-mention evidence for projection
/// queries, so until that minting pass exists, dial-bearing worlds
/// carry members that can only pass by hand-authoring mentions — the
/// frozen corpus's French projection query (Q09) is exactly such a
/// member and stays red until the minting pass lands. The rule
/// remains WARN until the skeleton mints org-mention evidence for
/// collision queries; promotion to ERROR happens together with that
/// minting. An organization appearing as a participant (sender or
/// recipient) rather than a designated mention does not satisfy the
/// rule today; widening that surface is part of the same promotion.
/// Until then, the interim regression protection for the fixed defect
/// is the frozen byte-pins: the skeleton snapshot and frozen-world
/// fixtures pin the planted org co-mention exactly, so losing it
/// redds those tests even while this rule only warns. Non-organization
/// fields, ValueAt and FirstByDate evidence, and body-level checking
/// are deferred scope.
pub fn projection_errors(world: &World) -> Vec<(String, String)> {
    if !dial_present(world) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for query in &world.queries {
        let [LookupStep::ResolveAlias { form }, LookupStep::Project { fields }] =
            &query.lookup.steps[..]
        else {
            continue;
        };
        if !fields
            .iter()
            .any(|field| matches!(field, crate::schema::ProjectField::Organization))
        {
            continue;
        }
        let entity = match &query.tie_break {
            crate::schema::TieBreak {
                rule: crate::schema::TieBreakRule::Explicit,
                entity: Some(id),
            } => Some(id.clone()),
            _ => match resolve_form(world, form) {
                FormResolution::Unique(id) => Some(id),
                FormResolution::Ambiguous => {
                    out.push((
                        query.id.clone(),
                        format!(
                            "projection evidence: {} alias form is ambiguous: '{form}' is claimed by multiple cast entities and no explicit tie-break names one",
                            query.id
                        ),
                    ));
                    None
                }
                FormResolution::NoEntity => {
                    out.push((
                        query.id.clone(),
                        format!(
                            "projection evidence: {} alias form resolves to no entity: '{form}' matches no cast surface",
                            query.id
                        ),
                    ));
                    None
                }
            },
        };
        let Some(entity) = entity else { continue };
        let Some(person) = world.cast.people.iter().find(|person| person.id == entity) else {
            continue;
        };
        let Some(org_id) = person.canonical.organization.clone() else {
            continue;
        };
        let org_name = world
            .cast
            .organizations
            .iter()
            .find(|org| org.id == org_id)
            .map(|org| org.name.clone())
            .unwrap_or_else(|| org_id.clone());
        let evidenced = world.emails.iter().any(|email| {
            entity_appears(email, &entity) && email.mentions.iter().any(|m| m == &org_id)
        });
        if !evidenced {
            out.push((
                query.id.clone(),
                format!(
                    "projection evidence: {} projects an organization onto {} ({}) but no email shows the entity together with a designated mention of {} — the tie must be reader-derivable from the mail",
                    query.id,
                    entity,
                    person.canonical.name,
                    org_name
                ),
            ));
        }
    }
    out
}

/// How an alias form resolved against the cast through the shared
/// surface derivation.
enum FormResolution {
    Unique(String),
    Ambiguous,
    NoEntity,
}

/// Resolve an alias form to exactly one cast entity; zero or multiple
/// claimants report their own failure shape so the caller can warn.
fn resolve_form(world: &World, form: &str) -> FormResolution {
    let mut hits = world
        .cast
        .people
        .iter()
        .map(|person| person.id.clone())
        .chain(world.cast.organizations.iter().map(|org| org.id.clone()))
        .filter(|id| {
            crate::generate::compile::entity_surfaces(world, id, false)
                .iter()
                .any(|surface| surface == form)
        });
    let Some(first) = hits.next() else {
        return FormResolution::NoEntity;
    };
    if hits.next().is_some() {
        return FormResolution::Ambiguous;
    }
    FormResolution::Unique(first)
}

/// True when the entity takes part in the email as sender, recipient,
/// or designated mention.
fn entity_appears(email: &Email, entity: &str) -> bool {
    if email.sender.person.as_deref() == Some(entity)
        || email.sender.organization.as_deref() == Some(entity)
    {
        return true;
    }
    email
        .to
        .iter()
        .chain(&email.cc)
        .chain(&email.reply_to)
        .any(|participant| {
            participant.person.as_deref() == Some(entity)
                || participant.organization.as_deref() == Some(entity)
        })
        || email.mentions.iter().any(|m| m == entity)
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
