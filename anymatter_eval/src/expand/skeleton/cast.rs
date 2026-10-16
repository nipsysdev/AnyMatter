use super::super::{PersonHint, Roster};
use super::filler::{padded_token, slot};
use super::slug;
use crate::schema::*;
use std::collections::HashMap;

/// Collision pairs share a display name by design, so person ids are
/// keyed by (name, kind). Senders resolve through the kind they act as;
/// the roster-order fallback covers hints with a looser kind.
pub(super) fn pid(
    person_ids: &HashMap<(String, String), String>,
    roster: &Roster,
    name: &str,
    kind: &str,
) -> Option<String> {
    if let Some(id) = person_ids.get(&(name.to_string(), kind.to_string())) {
        return Some(id.clone());
    }
    let fallback_kind = roster
        .people
        .iter()
        .find(|p| p.name == name)
        .map(|p| p.kind.clone())?;
    person_ids.get(&(name.to_string(), fallback_kind)).cloned()
}

/// Synthesizes a one-off correspondent: canonical name and address are
/// fill slots (the model owns both), everything structural is minted.
pub(super) fn mint_correspondent(
    world: &mut World,
    slots: &mut Vec<(String, String, String)>,
    domain: &str,
) -> String {
    let label = world.cast.people.len() + 1;
    let id = format!("P{label:02}");
    let name_token = slot(
        slots,
        "person_name",
        &format!("one-off correspondent {label} (a plausible name for the scenario's city)"),
    );
    let address_token = slot(
        slots,
        "address",
        &format!(
            "email local part for one-off correspondent {label}, derived from their name (lowercase, dots allowed)"
        ),
    );
    world.cast.people.push(Person {
        id: id.clone(),
        canonical: Canonical {
            name: name_token.clone(),
            organization: None,
            role: Some("oneoff".to_string()),
        },
        addresses: vec![format!("{address_token}@{domain}")],
        aliases: vec![Alias {
            form: name_token,
            kind: AliasKind::DisplayName,
            emails: Vec::new(),
        }],
        persona: None,
        collision_group: None,
        trap: false,
        appears_in: Vec::new(),
        zone: None,
    });
    id
}

fn initials_token(person: &PersonHint) -> String {
    let parts: Vec<&str> = person.name.split_whitespace().collect();
    let initials: Vec<String> = parts
        .iter()
        .filter_map(|p| p.chars().next())
        .map(|c| format!("{c}."))
        .collect();
    initials.join(" ")
}

fn org_addresses(kind: &str, domain: &str) -> Vec<String> {
    let local = match kind {
        "bank" => vec!["notifications", "mailer-daemon"],
        "saas" => vec!["invoices", "notifications", "no-reply"],
        // news@ is THE publication address — every issue of the
        // newsletter leaves from it; bureau@ carries signup
        // confirmations so the publication stream stays pure.
        "newsletter" => vec!["news", "bureau"],
        "list" => vec!["list"],
        "school" => vec!["communications", "cantine"],
        // Story-planted org kinds (spec #112 §5): the signage vendor
        // confirms from its orders desk, the transfer service from
        // its notifications desk.
        "signage" => vec!["orders"],
        "fintech" => vec!["notifications"],
        _ => vec!["info"],
    };
    local.iter().map(|l| format!("{l}@{domain}")).collect()
}

/// The per-sender HTML dressing config (story #151 D1), minted from
/// the roster kind: bank/fintech notifications render ops-flat,
/// receipt desks (saas/client/vendor) split alternative/only per org
/// by stable hash, newsletter orgs dress their digests. The
/// windows-1252 band lands on one in four ops orgs. Shapes mint no
/// fill slots — pure structure, and the D1 map's plain families
/// (list/school/signage and every person-only sender) stay
/// unconfigured.
fn html_shape_for(kind: &str, scenario: &str, domain: &str) -> Option<HtmlShape> {
    let band = |salt: &str| crate::generate::stable_hash(&[salt, scenario, domain]);
    let (family, mode) = match kind {
        "bank" | "fintech" => (HtmlFamily::Ops, HtmlMode::Only),
        "saas" | "client" | "vendor" => {
            let mode = if band("receipt-two-format") % 3 == 0 {
                HtmlMode::Alternative
            } else {
                HtmlMode::Only
            };
            (HtmlFamily::Receipt, mode)
        }
        "newsletter" => (HtmlFamily::Newsletter, HtmlMode::Alternative),
        _ => return None,
    };
    let charset = if family == HtmlFamily::Ops && band("html-charset-1252") % 4 == 0 {
        HtmlShapeCharset::Windows1252
    } else {
        HtmlShapeCharset::Utf8
    };
    Some(HtmlShape {
        family,
        mode,
        charset,
    })
}

fn person_address(
    person: &PersonHint,
    org_id: Option<&str>,
    world: &World,
    roster: &Roster,
) -> String {
    let slug_name = slug(&person.name).replace('-', ".");
    if let Some(org_id) = org_id {
        if let Some(org) = world.cast.organizations.iter().find(|o| o.id == org_id) {
            return format!("{slug_name}@{}", org.domain);
        }
    }
    // One-off correspondents write from personal mailboxes, not the
    // studio domain, so they cannot be mistaken for staff.
    if person.kind == "oneoff" {
        return format!("{slug_name}@freemail.example");
    }
    let fallback_domain = roster
        .organizations
        .first()
        .map(|o| o.domain.clone())
        .unwrap_or_else(|| "personal.example".to_string());
    format!("{slug_name}@{fallback_domain}")
}

/// Roster organizations and people become the cast: ids, addresses,
/// aliases, and collision groups. Returns the person/org id maps and
/// the persona hints (roster names) the later passes anchor on.
#[allow(clippy::type_complexity)]
pub(super) fn expand_cast(
    roster: &Roster,
    world: &mut World,
    slots: &mut Vec<(String, String, String)>,
    seed: u64,
) -> (
    HashMap<(String, String), String>,
    HashMap<String, String>,
    HashMap<String, String>,
) {
    let mut org_ids: HashMap<String, String> = HashMap::new();
    for (index, org) in roster.organizations.iter().enumerate() {
        let id = format!("O{:02}", index + 1);
        let addresses = org_addresses(&org.kind, &org.domain);
        world.cast.organizations.push(Organization {
            id: id.clone(),
            name: slot(
                slots,
                "org_name",
                &format!(
                    "organization of kind {} — use the exact name \"{}\"",
                    org.kind, org.name
                ),
            ),
            domain: org.domain.clone(),
            addresses,
            aliases: Vec::new(),
            zone: None,
            html_shape: html_shape_for(&org.kind, &world.meta.scenario_id, &org.domain),
        });
        org_ids.insert(org.name.clone(), id);
    }
    let mut person_ids: HashMap<(String, String), String> = HashMap::new();
    let mut persona_hints: HashMap<String, String> = HashMap::new();
    let mut collision_groups: HashMap<String, Vec<String>> = HashMap::new();
    // Collision partners share ONE name slot so the shared display name
    // (the point of the stress case) cannot diverge at fill time.
    let mut shared_name_tokens: HashMap<String, String> = HashMap::new();
    // Initials aliases must be unique across the cast — two different
    // J. P.s would trip the alias-collision lint.
    let mut initials_counts: HashMap<String, usize> = HashMap::new();
    for person in &roster.people {
        *initials_counts.entry(initials_token(person)).or_default() += 1;
    }
    for (index, person) in roster.people.iter().enumerate() {
        let id = format!("P{:02}", index + 1);
        let org_id = person
            .at_org
            .as_ref()
            .and_then(|org| org_ids.get(org).cloned());
        let address = person_address(person, org_id.as_deref(), world, roster);
        // A collision twin either declares collision_with itself or is
        // the declared partner's namesake; both sides share the group.
        let inferred_collision = person.collision_with.is_none()
            && roster
                .people
                .iter()
                .any(|other| other.name == person.name && other.collision_with.is_some());
        let in_collision = person.collision_with.is_some() || inferred_collision;
        // The roster call read the outline and named these people; the
        // fill call never sees the roster, so the slot context carries
        // the name to use exactly — keeping identities, addresses, and
        // outline flavor coherent.
        let name_token = if in_collision {
            shared_name_tokens
                .entry(slug(&person.name))
                .or_insert_with(|| {
                    slot(
                        slots,
                        "person_name",
                        &format!(
                            "display name shared by the collision pair — use the exact name \"{}\"",
                            person.name
                        ),
                    )
                })
                .clone()
        } else {
            slot(
                slots,
                "person_name",
                &format!(
                    "person of kind {} (language {}) — use the exact name \"{}\"",
                    person.kind, person.language, person.name
                ),
            )
        };
        let mut aliases = vec![Alias {
            form: name_token.clone(),
            kind: AliasKind::DisplayName,
            emails: Vec::new(),
        }];
        let unique_initials = initials_counts.get(&initials_token(person)) == Some(&1);
        if !in_collision && unique_initials {
            aliases.push(Alias {
                form: initials_token(person),
                kind: AliasKind::Initials,
                emails: Vec::new(),
            });
        }
        if in_collision {
            let group = format!("auto-{}", slug(&person.name));
            collision_groups.entry(group).or_default().push(id.clone());
        }
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                // Same slot as the display alias: after the fill call
                // both hold the identical name (traps included).
                name: name_token.clone(),
                organization: org_id,
                role: Some(person.kind.clone()),
            },
            addresses: vec![address],
            aliases,
            persona: None,
            collision_group: None,
            trap: person.trap,
            appears_in: Vec::new(),
            zone: None,
        });
        person_ids.insert((person.name.clone(), person.kind.clone()), id.clone());
        // Persona prose needs to know WHO it describes; roster names are
        // the anchor (synthesized correspondents register at minting).
        persona_hints.insert(id, person.name.clone());
    }
    // Collision groups need a shared concrete value (empty strings
    // collide); sorted so group numbering is run-to-run stable.
    let mut group_values: HashMap<String, String> = HashMap::new();
    let mut counter = 0;
    let mut ordered_groups: Vec<&String> = collision_groups.keys().collect();
    ordered_groups.sort();
    for group in ordered_groups {
        counter += 1;
        group_values.insert(group.clone(), format!("{group}-{counter}"));
    }
    for person in &mut world.cast.people {
        if let Some((group, _)) = collision_groups
            .iter()
            .find(|(_, ids)| ids.contains(&person.id))
        {
            person.collision_group = group_values.get(group).cloned();
        }
    }
    assign_cast_geography(world, seed);
    (person_ids, org_ids, persona_hints)
}

/// Cast geography: the dense local cast stays on the default zone;
/// a hash-sized handful (3..=6) of org-less correspondents — clients,
/// vendors, one-offs writing from personal mailboxes — carry the
/// deliberate outlier zones, so a Montréal-heavy cast still shows a
/// few genuinely foreign senders. Staff at the studio and everyone
/// bound to a local org stays local by construction.
fn assign_cast_geography(world: &mut World, seed: u64) {
    const OUTLIERS: [ZoneId; 5] = [
        ZoneId::LosAngeles,
        ZoneId::London,
        ZoneId::Paris,
        ZoneId::Kolkata,
        ZoneId::Johannesburg,
    ];
    let candidates: Vec<String> = world
        .cast
        .people
        .iter()
        .filter(|person| {
            !person.trap
                && person.canonical.organization.is_none()
                && person.canonical.role.as_deref() != Some("studio")
        })
        .map(|person| person.id.clone())
        .collect();
    let wanted = (3 + (seed % 4) as usize).min(candidates.len());
    let start = (seed / 7 % candidates.len().max(1) as u64) as usize;
    let mut assigned = 0usize;
    for offset in 0..candidates.len() {
        if assigned == wanted {
            break;
        }
        let id = &candidates[(start + offset) % candidates.len()];
        if let Some(person) = world.cast.people.iter_mut().find(|p| &p.id == id) {
            person.zone = Some(OUTLIERS[assigned % OUTLIERS.len()]);
            assigned += 1;
        }
    }
}

/// Personas for personal-mail writers: one persona per non-trap person
/// who sends personal mail. Facts and samples are padded fill slots.
pub(super) fn mint_personas(
    world: &mut World,
    emails: &[Email],
    persona_hints: &HashMap<String, String>,
    slots: &mut Vec<(String, String, String)>,
) {
    let mut persona_index = 0usize;
    for person in &mut world.cast.people {
        let writes_personal = emails.iter().any(|e| {
            e.sender.person.as_deref() == Some(&person.id) && e.class == EmailClass::Personal
        });
        if person.trap || !writes_personal {
            continue;
        }
        // Facts and samples must describe THIS person; the anchored name
        // keeps the model from writing about whoever shares the chunk.
        let who = persona_hints
            .get(&person.id)
            .cloned()
            .unwrap_or_else(|| "this person".to_string());
        let pid = format!("PER{:02}", persona_index + 1);
        persona_index += 1;
        let fact = padded_token(slots, "fact", &format!("fact about {who} themself"));
        let sample1 = padded_token(
            slots,
            "sample",
            &format!("first writing sample in {who}'s own voice"),
        );
        let sample2 = padded_token(
            slots,
            "sample",
            &format!("second writing sample in {who}'s own voice"),
        );
        person.persona = Some(pid.clone());
        person.aliases[0].emails.clear();
        world.personas.push(Persona {
            id: pid,
            facts: vec![fact],
            relationships: Vec::new(),
            writing_samples: vec![sample1, sample2],
        });
    }
}
