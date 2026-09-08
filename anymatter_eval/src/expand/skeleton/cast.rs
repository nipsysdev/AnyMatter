use super::super::{PersonHint, Roster};
use super::filler::slot;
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
    });
    id
}

pub(super) fn initials_token(person: &PersonHint) -> String {
    let parts: Vec<&str> = person.name.split_whitespace().collect();
    let initials: Vec<String> = parts
        .iter()
        .filter_map(|p| p.chars().next())
        .map(|c| format!("{c}."))
        .collect();
    initials.join(" ")
}

pub(super) fn org_addresses(kind: &str, domain: &str) -> Vec<String> {
    let local = match kind {
        "bank" => vec!["notifications", "mailer-daemon"],
        "saas" => vec!["invoices", "notifications", "no-reply"],
        "newsletter" => vec!["hello"],
        "list" => vec!["list"],
        "school" => vec!["communications", "cantine"],
        _ => vec!["info"],
    };
    local.iter().map(|l| format!("{l}@{domain}")).collect()
}

pub(super) fn person_address(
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
