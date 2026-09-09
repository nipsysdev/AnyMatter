use super::{error, warn, Ctx, Finding};
use crate::generate::compile;
use crate::schema::{Alias, Person};
use std::collections::{HashMap, HashSet};

pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(alias_refs(ctx));
    findings.extend(alias_collisions(ctx));
    findings.extend(alias_pins(ctx));
    findings.extend(addresses(ctx));
    findings.extend(participants(ctx));
    findings.extend(mention_refs(ctx));
    findings.extend(surface_nesting(ctx));
    findings
}

/// Mentions are entity-resolution ground truth: every id must resolve to
/// a declared person or organization.
fn mention_refs(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for email in &ctx.world.emails {
        for mention in &email.mentions {
            if !ctx.people.contains_key(mention.as_str())
                && !ctx.orgs.contains_key(mention.as_str())
            {
                findings.push(error(
                    "mention-ref",
                    format!("{}/{}", email.id, mention),
                    format!(
                        "{} mentions {} which is neither a person nor an organization",
                        email.id, mention
                    ),
                ));
            }
        }
    }
    findings
}

fn alias_refs(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let check_entity = |owner: &str, aliases: &[Alias], findings: &mut Vec<Finding>| {
        let mut seen: HashSet<&str> = HashSet::new();
        for alias in aliases {
            if alias.form.trim().is_empty() {
                findings.push(error(
                    "alias-empty",
                    owner,
                    format!("{owner} has an empty alias form"),
                ));
            }
            if !seen.insert(alias.form.as_str()) {
                findings.push(error(
                    "alias-duplicate",
                    owner,
                    format!("{owner} lists alias '{}' more than once", alias.form),
                ));
            }
            for email_id in &alias.emails {
                if !ctx.emails.contains_key(email_id.as_str()) {
                    findings.push(error(
                        "alias-ref",
                        format!("{owner}/alias '{}'", alias.form),
                        format!("pins email '{email_id}' which does not exist"),
                    ));
                }
            }
        }
    };
    for person in &ctx.world.cast.people {
        check_entity(&person.id, &person.aliases, &mut findings);
    }
    for org in &ctx.world.cast.organizations {
        check_entity(&org.id, &org.aliases, &mut findings);
    }
    findings
}

/// The same surface form on two different people is legal ONLY as a
/// declared same-name collision: both carry the same collision_group and
/// the shared form is a shared_surname or display_name alias.
fn alias_collisions(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut by_form: HashMap<String, Vec<&Person>> = HashMap::new();
    for person in &ctx.world.cast.people {
        for alias in &person.aliases {
            by_form
                .entry(alias.form.to_lowercase())
                .or_default()
                .push(person);
        }
    }
    for (form, people) in by_form {
        if people.len() < 2 {
            continue;
        }
        let groups: HashSet<Option<&str>> = people
            .iter()
            .map(|p| p.collision_group.as_deref())
            .collect();
        let same_group = groups.len() == 1 && groups.iter().all(|g| g.is_some());
        let kinds_ok = people.iter().all(|p| {
            p.aliases
                .iter()
                .filter(|a| a.form.to_lowercase() == form)
                .all(|a| {
                    matches!(
                        a.kind,
                        crate::schema::AliasKind::SharedSurname
                            | crate::schema::AliasKind::DisplayName
                    )
                })
        });
        let ids: Vec<&str> = people.iter().map(|p| p.id.as_str()).collect();
        if !same_group {
            findings.push(error(
                "alias-collision",
                ids.join(", "),
                format!("alias form '{form}' is shared by distinct people without a common collision_group"),
            ));
        } else if !kinds_ok {
            findings.push(error(
                "alias-collision",
                ids.join(", "),
                format!("shared alias form '{form}' must be kind shared_surname or display_name"),
            ));
        }
    }
    findings
}

/// A pinned alias is the exact surface form its emails must use: if the
/// pinned email involves the aliased person, that person's participant
/// entry in the email must carry the pinned form verbatim.
fn alias_pins(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let check_pins = |owner: &str, aliases: &[Alias], findings: &mut Vec<Finding>| {
        for alias in aliases {
            for email_id in &alias.emails {
                let Some(email) = ctx.emails.get(email_id.as_str()) else {
                    continue;
                };
                let uses = email
                    .to
                    .iter()
                    .chain(std::iter::once(&email.sender))
                    .filter(|p| p.person.as_deref() == Some(owner));
                let mut involved = false;
                for participant in uses {
                    involved = true;
                    if participant.alias != alias.form {
                        findings.push(error(
                            "alias-pin",
                            format!("{owner}/alias '{}'/{email_id}", alias.form),
                            format!(
                                "alias is pinned to {email_id} but the email uses '{}'",
                                participant.alias
                            ),
                        ));
                    }
                }
                if !involved {
                    findings.push(warn(
                        "alias-pin",
                        format!("{owner}/alias '{}'/{email_id}", alias.form),
                        format!(
                            "alias pinned to {email_id} but that email does not involve {owner}"
                        ),
                    ));
                }
            }
        }
    };
    for person in &ctx.world.cast.people {
        check_pins(&person.id, &person.aliases, &mut findings);
    }
    for org in &ctx.world.cast.organizations {
        check_pins(&org.id, &org.aliases, &mut findings);
    }
    findings
}

fn addresses(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut owners: Vec<(&str, &str)> = Vec::new();
    for person in &ctx.world.cast.people {
        if person.addresses.is_empty() {
            findings.push(error(
                "address-missing",
                person.id.as_str(),
                format!("{} has no address", person.id),
            ));
        }
        for addr in &person.addresses {
            owners.push((person.id.as_str(), addr.as_str()));
        }
    }
    for org in &ctx.world.cast.organizations {
        for addr in &org.addresses {
            owners.push((org.id.as_str(), addr.as_str()));
        }
    }
    let mut seen: HashMap<String, &str> = HashMap::new();
    for (owner, addr) in owners {
        let parts: Vec<&str> = addr.split('@').collect();
        if addr.chars().any(|c| c.is_uppercase())
            || parts.len() != 2
            || parts[0].is_empty()
            || parts[1].is_empty()
        {
            findings.push(error(
                "address-format",
                format!("{owner}/{addr}"),
                format!("address '{addr}' must be lowercase with exactly one '@' and non-empty local/domain"),
            ));
            continue;
        }
        if let Some(first) = seen.get(addr).copied() {
            findings.push(error(
                "address-unique",
                format!("{first}/{owner}"),
                format!("address '{addr}' belongs to both {first} and {owner}"),
            ));
            continue;
        }
        seen.insert(addr.to_string(), owner);
    }
    findings
}

/// No entity's surface may sit word-bound-nested inside another
/// entity's surface ("Marc" in "Marc Dubois"): the forbidden-alias
/// machinery blanks pinned displays before scanning, so nesting both
/// hides genuine violations and false-positives innocent mail. Identical
/// shared forms (collision twins) are legal; addresses are exempt
/// because subdomain nesting is legitimate.
fn surface_nesting(ctx: &Ctx) -> Vec<Finding> {
    let entities: Vec<(&str, Vec<String>)> = ctx
        .world
        .cast
        .people
        .iter()
        .map(|p| {
            (
                p.id.as_str(),
                compile::entity_surfaces(ctx.world, &p.id, false),
            )
        })
        .chain(ctx.world.cast.organizations.iter().map(|o| {
            (
                o.id.as_str(),
                compile::entity_surfaces(ctx.world, &o.id, false),
            )
        }))
        .collect();
    let mut findings = Vec::new();
    for (index, entity) in entities.iter().enumerate() {
        for other in entities.iter().skip(index + 1) {
            findings.extend(nesting_between((entity.0, &entity.1), (other.0, &other.1)));
            findings.extend(nesting_between((other.0, &other.1), (entity.0, &entity.1)));
        }
    }
    findings
}

fn nesting_between(inner: (&str, &[String]), outer: (&str, &[String])) -> Vec<Finding> {
    let (inner_id, inner_forms) = inner;
    let (outer_id, outer_forms) = outer;
    let mut findings = Vec::new();
    for form in inner_forms {
        for outer_form in outer_forms {
            if nests_bounded(form, outer_form) {
                findings.push(error(
                    "surface-nesting",
                    format!("{inner_id}/{outer_id}"),
                    format!(
                        "form '{form}' of {inner_id} nests inside form '{outer_form}' of {outer_id}; rename so no surface is word-bound inside another's",
                    ),
                ));
            }
        }
    }
    findings
}

/// Strict containment of `inner` inside `outer`, flanked by word
/// boundaries on both sides of the inner form: "Marc" nests in
/// "Marc Dubois" but neither in "Marcq" nor in an equal string.
/// Case-insensitive, matching how the scanners match surfaces.
fn nests_bounded(inner: &str, outer: &str) -> bool {
    let inner: Vec<char> = inner.to_lowercase().chars().collect();
    let outer: Vec<char> = outer.to_lowercase().chars().collect();
    if inner.is_empty() || inner.len() >= outer.len() {
        return false;
    }
    (0..=outer.len() - inner.len()).any(|start| {
        let end = start + inner.len();
        outer[start..end] == inner[..]
            && (start == 0 || !outer[start - 1].is_alphanumeric())
            && (end >= outer.len() || !outer[end].is_alphanumeric())
    })
}

fn participants(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for email in &ctx.world.emails {
        let sender = std::iter::once(("sender", &email.sender));
        let to = email.to.iter().map(|p| ("to", p));
        let cc = email.cc.iter().map(|p| ("cc", p));
        let reply_to = email.reply_to.iter().map(|p| ("reply_to", p));
        for (role, participant) in sender.chain(to).chain(cc).chain(reply_to) {
            match (&participant.person, &participant.organization) {
                (Some(_), Some(_)) | (None, None) => findings.push(error(
                    "participant-cardinality",
                    format!("{}/{} {role}", email.id, participant.address),
                    format!(
                        "{}: participant {} must set exactly one of person or organization",
                        email.id, participant.address
                    ),
                )),
                (Some(person_id), None) => {
                    let Some(person) = ctx.people.get(person_id.as_str()) else {
                        findings.push(error(
                            "participant-ref",
                            format!("{}/{}", email.id, person_id),
                            format!("{} references unknown person {person_id}", email.id),
                        ));
                        continue;
                    };
                    check_alias_form(
                        &mut findings,
                        &email.id,
                        person_id,
                        &participant.alias,
                        &person.aliases,
                        &person.canonical.name,
                        &person.addresses,
                        participant.address.as_str(),
                    );
                }
                (None, Some(org_id)) => {
                    let Some(org) = ctx.orgs.get(org_id.as_str()) else {
                        findings.push(error(
                            "participant-ref",
                            format!("{}/{}", email.id, org_id),
                            format!("{} references unknown organization {org_id}", email.id),
                        ));
                        continue;
                    };
                    check_alias_form(
                        &mut findings,
                        &email.id,
                        org_id,
                        &participant.alias,
                        &org.aliases,
                        &org.name,
                        &org.addresses,
                        participant.address.as_str(),
                    );
                }
            }
        }
    }
    findings
}

#[allow(clippy::too_many_arguments)]
fn check_alias_form(
    findings: &mut Vec<Finding>,
    email_id: &str,
    entity_id: &str,
    used: &str,
    aliases: &[Alias],
    canonical_name: &str,
    entity_addresses: &[String],
    address: &str,
) {
    let allowed = aliases
        .iter()
        .map(|a| a.form.as_str())
        .chain([canonical_name]);
    if !allowed.clone().any(|form| form == used) {
        findings.push(error(
            "participant-alias",
            format!("{email_id}/{entity_id}"),
            format!(
                "{email_id} uses '{}' for {entity_id}; allowed forms: {}",
                used,
                allowed.collect::<Vec<_>>().join(", ")
            ),
        ));
    }
    if !entity_addresses.iter().any(|a| a == address) {
        findings.push(error(
            "participant-address",
            format!("{email_id}/{entity_id}"),
            format!("{email_id} uses address {address} which does not belong to {entity_id}"),
        ));
    }
}
