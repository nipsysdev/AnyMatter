use super::super::OrgHint;
use super::filler::slot;
use super::{base_email, participant, DateMint};
use crate::schema::*;
use std::collections::HashMap;

pub(super) const ORG_ADDRESS_CAP: usize = 4;

/// A second local part per org kind, used when one address would carry
/// more service mail than ORG_ADDRESS_CAP allows.
fn spill_local(kind: &str) -> &'static str {
    match kind {
        "bank" => "alerts",
        "newsletter" => "dispatch",
        "school" => "notices",
        "saas" => "bulletins",
        _ => "office",
    }
}

pub(super) fn spread_purposes(
    purposes: &mut [(String, EmailClass, Flags, &'static str)],
    world: &World,
    roster_orgs: &[OrgHint],
    extra_addresses: &mut Vec<(String, String)>,
) {
    let org_of_address: HashMap<&str, (String, String, String)> = world
        .cast
        .organizations
        .iter()
        .flat_map(|org| {
            let kind = roster_orgs
                .iter()
                .find(|hint| hint.domain == org.domain)
                .map(|hint| hint.kind.clone())
                .unwrap_or_default();
            org.addresses.iter().map(move |a| {
                (
                    a.as_str(),
                    (org.id.clone(), org.domain.clone(), kind.clone()),
                )
            })
        })
        .collect();
    let mut load: HashMap<String, usize> = HashMap::new();
    let mut spills: usize = 0;
    for (address, _, _, _) in purposes.iter_mut() {
        let Some((org_id, domain, kind)) = org_of_address.get(address.as_str()).cloned() else {
            continue;
        };
        let count = load.entry(address.clone()).or_insert(0);
        *count += 1;
        if *count <= ORG_ADDRESS_CAP {
            continue;
        }
        spills += 1;
        let base = spill_local(&kind);
        let spill = if spills == 1 {
            format!("{base}@{domain}")
        } else {
            format!("{base}{spills}@{domain}")
        };
        let spill_count = load.entry(spill.clone()).or_insert(0);
        *spill_count += 1;
        if *spill_count == 1
            && !extra_addresses
                .iter()
                .any(|(id, a)| id == &org_id && a == &spill)
        {
            extra_addresses.push((org_id, spill.clone()));
        }
        *address = spill;
    }
}

/// Rosters without an org of the needed kind can leave an automated
/// class under its floor; deterministic top-up purposes close the gap
/// before the census solver runs.
pub(super) fn top_up_class_floors(
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
    world: &World,
    roster_orgs: &[OrgHint],
    extra_addresses: &mut Vec<(String, String)>,
) {
    let floors = &world.meta.calibration.per_class_floor;
    let wanted: [(EmailClass, usize, &str, &str); 4] = [
        (
            EmailClass::Newsletter,
            floors.newsletter,
            "newsletter",
            "digest",
        ),
        (
            EmailClass::Transactional,
            floors.transactional,
            "saas",
            "receipt",
        ),
        (
            EmailClass::Notification,
            floors.notification,
            "school",
            "notice",
        ),
        (EmailClass::Automated, floors.automated, "bank", "confirm"),
    ];
    for (class, floor, org_kind, purpose) in wanted {
        let have = purposes.iter().filter(|(_, c, _, _)| *c == class).count();
        let deficit = floor.saturating_sub(have);
        if deficit == 0 {
            continue;
        }
        let org = roster_orgs
            .iter()
            .find(|o| o.kind == org_kind)
            .or_else(|| roster_orgs.first());
        let Some(org) = org else { continue };
        let org_id = world
            .cast
            .organizations
            .iter()
            .find(|o| o.domain == org.domain)
            .map(|o| o.id.clone());
        let Some(org_id) = org_id else { continue };
        let address = format!("{}@{}", spill_local(org_kind), org.domain);
        if !extra_addresses
            .iter()
            .any(|(id, a)| id == &org_id && a == &address)
        {
            extra_addresses.push((org_id, address.clone()));
        }
        for _ in 0..deficit {
            let flags = if class == EmailClass::Newsletter {
                Flags {
                    is_mailing_list: true,
                    ..Flags::default()
                }
            } else {
                Flags::default()
            };
            purposes.push((address.clone(), class, flags, purpose));
        }
    }
}

/// Direct search for filler counts satisfying every calibration range.
/// The space is tiny (total x chains x dual split), so exhaustive search
/// beats analytic solving and stays exact for any roster shape.
/// Returns the plan and its total calibration violation (0.0 when a
/// fully feasible point exists).
/// Feasibility needs the automated pool big enough that its share floor
/// permits the total the top-10 concentration demands: when the solver
/// cannot land, more service mail widens the viable range. Additions go
/// to FRESH addresses (never the current top-10) so the concentration
/// sum freezes while the pool grows.
pub(super) fn top_up_automated(
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
    count: usize,
    world: &World,
    roster_orgs: &[OrgHint],
    extra_addresses: &mut Vec<(String, String)>,
) {
    let mix: [(EmailClass, &str, &str, &str); 3] = [
        (EmailClass::Transactional, "saas", "receipt", "billing"),
        (EmailClass::Notification, "school", "notice", "updates"),
        (EmailClass::Newsletter, "newsletter", "issue", "dispatch"),
    ];
    let taken: std::collections::HashSet<String> = purposes
        .iter()
        .map(|(address, _, _, _)| address.clone())
        .chain(extra_addresses.iter().map(|(_, a)| a.clone()))
        .collect();
    let mut seq = 0usize;
    let mut issued = 0usize;
    while issued < count {
        let (class, org_kind, purpose, local) = mix[issued % mix.len()];
        let org = roster_orgs
            .iter()
            .find(|o| o.kind == org_kind)
            .or_else(|| roster_orgs.first());
        let Some(org) = org else { continue };
        let Some(org_id) = world
            .cast
            .organizations
            .iter()
            .find(|o| o.domain == org.domain)
            .map(|o| o.id.clone())
        else {
            continue;
        };
        seq += 1;
        let mut address = format!("{local}{seq}@{}", org.domain);
        while taken.contains(&address) {
            seq += 1;
            address = format!("{local}{seq}@{}", org.domain);
        }
        extra_addresses.push((org_id, address.clone()));
        let flags = if class == EmailClass::Newsletter {
            Flags {
                is_mailing_list: true,
                ..Flags::default()
            }
        } else {
            Flags::default()
        };
        // Pairs of emails per fresh address: under the spread cap and
        // below the top-10 cut for any realistic concentration.
        for _ in 0..2 {
            if issued >= count {
                break;
            }
            purposes.push((address.clone(), class, flags.clone(), purpose));
            issued += 1;
        }
    }
}

/// Human-readable fill context per service purpose tag: the note is the
/// eval intent for the future email-content generator, so the model
/// needs to know what kind of email it is describing.
fn purpose_context(purpose: &str, class: &EmailClass) -> String {
    let what = match purpose {
        "esp" => "an e-statement receipt from the bank with a marketing footer",
        "receipt" => "an automated purchase or payment receipt",
        "notice" => "an account notification from an institution",
        "digest" => "a periodic newsletter digest",
        "dsn" => "a mailer-daemon delivery-failure bounce report",
        "invoice" => "a subscription invoice from a SaaS provider",
        "price" => "a pricing-change announcement",
        "confirm" => "a no-reply signup or delivery confirmation",
        "otp" => "a one-time passcode email",
        "issue" => "a regular newsletter issue",
        "invite" => "a calendar invite from an institution",
        "menu" => "a weekly menu notification from the school canteen",
        "ooo" => "an out-of-office autoreply sent by a person's mail client",
        "trio_receipt" => "the transactional leg of the same-sender trio (receipt)",
        "trio_notice" => "the notification leg of the same-sender trio (account notice)",
        "trio_digest" => "the newsletter leg of the same-sender trio (digest)",
        other => return format!("note for an automated email ({other})"),
    };
    format!("note for {what} (class {class:?}, sent to the studio owner)")
}

/// Registers spread-cap overflow addresses on their owning orgs.
pub(super) fn register_extra_addresses(world: &mut World, extra: &[(String, String)]) {
    for (org_id, address) in extra {
        if let Some(org) = world
            .cast
            .organizations
            .iter_mut()
            .find(|o| &o.id == org_id)
        {
            if !org.addresses.contains(address) {
                org.addresses.push(address.clone());
            }
        }
    }
}

fn org_or_person_sender(world: &World, address: &str) -> Participant {
    if let Some(org) = world
        .cast
        .organizations
        .iter()
        .find(|o| o.addresses.iter().any(|a| a == address))
    {
        return Participant {
            person: None,
            organization: Some(org.id.clone()),
            alias: org.name.clone(),
            address: address.to_string(),
        };
    }
    if let Some(person) = world
        .cast
        .people
        .iter()
        .find(|p| p.addresses.iter().any(|a| a == address))
    {
        return participant(world, &person.id);
    }
    Participant {
        person: None,
        organization: world.cast.organizations.first().map(|o| o.id.clone()),
        alias: "Unknown Sender".to_string(),
        address: address.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn add_purpose_email(
    mint: &mut DateMint,
    world: &World,
    owner_id: &str,
    address: &str,
    class: EmailClass,
    flags: Flags,
    purpose: &str,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
) {
    let thread_id = format!("T{:03}", threads.len() + 1);
    let id = format!("E{:03}", emails.len() + 1);
    let sender = org_or_person_sender(world, address);
    emails.push(Email {
        flags,
        ..base_email(
            &id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(mint.next_service(), chrono::Utc),
            class,
            sender,
            vec![participant(world, owner_id)],
            Some(slot(slots, "note", &purpose_context(purpose, &class))),
        )
    });
    threads.push(Thread {
        id: thread_id,
        kind: ThreadKind::Singleton,
        subject_pinned: None,
        collides_with: None,
        emails: vec![id],
        structure: None,
    });
}
