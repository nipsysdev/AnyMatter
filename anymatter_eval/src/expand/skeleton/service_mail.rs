use super::super::{OrgHint, Roster};
use super::filler::slot;
use super::{base_email, org_participant, participant, DateMint};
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
    for (address, class, _, _) in purposes.iter_mut() {
        let Some((org_id, domain, kind)) = org_of_address.get(address.as_str()).cloned() else {
            continue;
        };
        // Publication coherence beats the address cap: newsletter
        // issues stay on the canonical publication address no matter
        // how many pile up (a real bulletin never rotates sender
        // addresses), and the top-10 census lint still guards overall
        // concentration.
        if *class == EmailClass::Newsletter {
            continue;
        }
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
        // Newsletter deficits land on the canonical publication address
        // (news@) so the top-up never fragments the publication across
        // a second sender address.
        let address = if class == EmailClass::Newsletter {
            format!("news@{}", org.domain)
        } else {
            format!("{}@{}", spill_local(org_kind), org.domain)
        };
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
    // The mix carries no newsletter leg: fresh top-up addresses must
    // never carry issues of a publication (that would fragment its
    // sender identity), and the automated share counts all machine
    // classes equally, so transactional/notification legs fill in.
    let mix: [(EmailClass, &str, &str, &str); 3] = [
        (EmailClass::Transactional, "saas", "receipt", "billing"),
        (EmailClass::Notification, "school", "notice", "updates"),
        (EmailClass::Transactional, "bank", "esp", "statements"),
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
pub(super) fn purpose_context(purpose: &str, class: &EmailClass) -> String {
    let what = match purpose {
        "esp" => "an e-statement receipt from the bank with a marketing footer",
        "receipt" => "an automated purchase or payment receipt",
        "notice" => "an account notification from an institution",
        "digest" => "a periodic newsletter digest",
        "dsn_mailbox" => {
            "a mailer-daemon delivery-failure bounce: the recipient's mailbox is full, so the message was returned"
        }
        "dsn_no_user" => {
            "a mailer-daemon delivery-failure bounce: no such recipient exists at the domain, address rejected"
        }
        "dsn_timeout" => {
            "a mailer-daemon delivery-failure bounce: the receiving server timed out, delivery abandoned"
        }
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
        "signage_order" => "a shopfront-signage vendor's order confirmation for studio client work",
        "wise_in" => "a money-received notification from the transfer service",
        "wise_out" => "a money-sent notification from the transfer service",
        "occasion_invite" => "an institution's recurring calendar invitation, next year's occurrence of an annual series",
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

/// Org-kind purpose mix: each organization kind carries a deterministic
/// set of service purposes and overflow addresses.
pub(super) fn build_org_purposes(
    roster: &Roster,
    world: &World,
    org_ids: &HashMap<String, String>,
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
    extra_addresses: &mut Vec<(String, String)>,
) {
    for org in &roster.organizations {
        let id = &org_ids[&org.name];
        let org_ref = world
            .cast
            .organizations
            .iter()
            .find(|o| &o.id == id)
            .unwrap();
        match org.kind.as_str() {
            "bank" => {
                let notifications = org_ref.addresses[0].clone();
                purposes.push((
                    notifications.clone(),
                    EmailClass::Transactional,
                    Flags::default(),
                    "esp",
                ));
                for _ in 0..2 {
                    purposes.push((
                        notifications.clone(),
                        EmailClass::Transactional,
                        Flags::default(),
                        "receipt",
                    ));
                }
                for _ in 0..2 {
                    purposes.push((
                        notifications.clone(),
                        EmailClass::Notification,
                        Flags::default(),
                        "notice",
                    ));
                }
                // The bank's newsletter-shaped digests speak from the
                // same bulletin@ address as the divergent-verbs trio:
                // one publication, one address.
                let bulletin = format!("bulletin@{}", org_ref.domain);
                if !extra_addresses
                    .iter()
                    .any(|(owner, a)| owner == id && a == &bulletin)
                {
                    extra_addresses.push((id.clone(), bulletin.clone()));
                }
                for _ in 0..2 {
                    purposes.push((
                        bulletin.clone(),
                        EmailClass::Newsletter,
                        Flags::default(),
                        "digest",
                    ));
                }
                let daemon = org_ref.addresses.last().unwrap().clone();
                // The bank's three bounces fail for different reasons so
                // their bodies never read as one template stamped thrice.
                for purpose in ["dsn_mailbox", "dsn_no_user", "dsn_timeout"] {
                    purposes.push((
                        daemon.clone(),
                        EmailClass::Automated,
                        Flags::default(),
                        purpose,
                    ));
                }
            }
            "saas" => {
                let invoices = org_ref.addresses[0].clone();
                for _ in 0..3 {
                    purposes.push((
                        invoices.clone(),
                        EmailClass::Transactional,
                        Flags::default(),
                        "invoice",
                    ));
                }
                let notifications = org_ref.addresses.get(1).cloned().unwrap_or(invoices);
                purposes.push((
                    notifications,
                    EmailClass::Notification,
                    Flags::default(),
                    "price",
                ));
                let noreply = org_ref.addresses.last().unwrap().clone();
                purposes.push((
                    noreply.clone(),
                    EmailClass::Automated,
                    Flags::default(),
                    "confirm",
                ));
                for _ in 0..2 {
                    purposes.push((
                        noreply.clone(),
                        EmailClass::Transactional,
                        Flags {
                            is_otp: true,
                            ..Flags::default()
                        },
                        "otp",
                    ));
                }
            }
            "newsletter" => {
                // One publication, one address: every issue leaves from
                // news@ — multiple sender addresses fragment the
                // publication's identity (issue numbering, branding).
                // Signup confirmations come from the bureau desk.
                let news = org_ref.addresses[0].clone();
                for _ in 0..5 {
                    purposes.push((
                        news.clone(),
                        EmailClass::Newsletter,
                        Flags {
                            is_mailing_list: true,
                            ..Flags::default()
                        },
                        "issue",
                    ));
                }
                for _ in 0..3 {
                    purposes.push((
                        news.clone(),
                        EmailClass::Newsletter,
                        Flags::default(),
                        "issue",
                    ));
                }
                let bureau = org_ref.addresses[1].clone();
                for _ in 0..2 {
                    purposes.push((
                        bureau.clone(),
                        EmailClass::Automated,
                        Flags::default(),
                        "confirm",
                    ));
                }
            }
            "school" => {
                let comms = org_ref.addresses[0].clone();
                for _ in 0..2 {
                    purposes.push((
                        comms.clone(),
                        EmailClass::Calendar,
                        Flags::default(),
                        "invite",
                    ));
                }
                for _ in 0..3 {
                    purposes.push((
                        comms.clone(),
                        EmailClass::Notification,
                        Flags::default(),
                        "notice",
                    ));
                }
                let cantine = org_ref.addresses.last().unwrap().clone();
                for _ in 0..3 {
                    purposes.push((
                        cantine.clone(),
                        EmailClass::Notification,
                        Flags::default(),
                        "menu",
                    ));
                }
            }
            // Story-planted org kinds (spec #112 §5): their mail is
            // minted by the plantings pass after the last numbered
            // email, so this loop must never add early purposes under
            // their ids — the frozen E-numbering and the gold key over
            // it stay byte-stable.
            "signage" | "fintech" => {}
            _ => {
                let info = org_ref.addresses[0].clone();
                purposes.push((info, EmailClass::Transactional, Flags::default(), "receipt"));
            }
        }
    }
}

/// Person-driven stress purposes: out-of-office autoreplies from staff.
pub(super) fn add_ooo_purposes(
    roster: &Roster,
    world: &World,
    staff: &[(String, String)],
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
) {
    if roster.stress.iter().any(|s| s == "ooo") {
        for member in staff.iter().take(3) {
            purposes.push((
                world
                    .cast
                    .people
                    .iter()
                    .find(|p| p.id == member.0)
                    .unwrap()
                    .addresses[0]
                    .clone(),
                EmailClass::Automated,
                Flags::default(),
                "ooo",
            ));
        }
    }
}

/// Mailing-list signup confirmation from the list org's first address.
pub(super) fn add_list_confirm_purpose(
    roster: &Roster,
    world: &World,
    org_ids: &HashMap<String, String>,
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
) {
    if let Some(list_org) = roster.organizations.iter().find(|o| o.kind == "list") {
        let list_address = world
            .cast
            .organizations
            .iter()
            .find(|o| o.id == org_ids[&list_org.name])
            .unwrap()
            .addresses[0]
            .clone();
        purposes.push((
            list_address,
            EmailClass::Automated,
            Flags::default(),
            "confirm",
        ));
    }
}

/// A post a studio member sent to the mailing list: the list address is
/// the recipient, so the sender stays a person.
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_list_post(
    roster: &Roster,
    world: &World,
    org_ids: &HashMap<String, String>,
    staff: &[(String, String)],
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
) {
    if roster.stress.iter().any(|s| s == "list_post") {
        if let (Some(list_org), Some(staff_second)) = (
            roster.organizations.iter().find(|o| o.kind == "list"),
            staff.get(1).or(staff.first()),
        ) {
            let list_address = world
                .cast
                .organizations
                .iter()
                .find(|o| o.id == org_ids[&list_org.name])
                .unwrap()
                .addresses[0]
                .clone();
            let thread_id = format!("T{:03}", threads.len() + 1);
            let id = format!("E{:03}", emails.len() + 1);
            emails.push(Email {
            flags: Flags {
                is_mailing_list: true,
                ..Flags::default()
            },
            ..base_email(
                &id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_service(),
                    chrono::Utc,
                ),
                EmailClass::Personal,
                participant(world, &staff_second.0),
                vec![org_participant(
                    world,
                    &org_ids[&list_org.name],
                    &list_address,
                )],
                Some(slot(
                    slots,
                    "note",
                    "note for a post this studio member sent to a mailing list (the list address is the recipient)",
                )),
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
    }
}

/// Coverage requires one address speaking in three classes (the
/// same-sender divergent-verbs stress case): a dedicated bulletin@
/// trio, volume 3, within the address cap.
pub(super) fn add_bulletin_trio(
    roster: &Roster,
    org_ids: &HashMap<String, String>,
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
    extra_addresses: &mut Vec<(String, String)>,
) {
    // Coverage requires one address speaking in three classes (the
    // same-sender divergent-verbs stress case): a dedicated bulletin@
    // trio, volume 3, within the address cap.
    if let Some(org) = roster
        .organizations
        .iter()
        .find(|o| o.kind == "bank")
        .or_else(|| roster.organizations.first())
    {
        let trio = format!("bulletin@{}", org.domain);
        extra_addresses.push((org_ids[&org.name].clone(), trio.clone()));
        purposes.push((
            trio.clone(),
            EmailClass::Transactional,
            Flags::default(),
            "trio_receipt",
        ));
        purposes.push((
            trio.clone(),
            EmailClass::Notification,
            Flags::default(),
            "trio_notice",
        ));
        purposes.push((
            trio,
            EmailClass::Newsletter,
            Flags {
                is_mailing_list: true,
                ..Flags::default()
            },
            "trio_digest",
        ));
    }
}

/// Days behind the newest existing mail that each recent-service email
/// lands: the notice a week back, the digest three days back, so both
/// sit inside any final-days window while the personal filler keeps
/// the newest spot.
const RECENT_NOTICE_DAYS_BEHIND: i64 = 7;
const RECENT_DIGEST_DAYS_BEHIND: i64 = 3;

/// Fresh service mail at the corpus tail (stress tag
/// `recent_service`): one account notice and one bulletin digest from
/// the bank's publication address, dated behind the newest existing
/// mail. Sender-class fixtures resolve a sender by their newest
/// message, so a final-days window with only trailing personal filler
/// can never demonstrate an automated sender. Census-guarded like
/// every post-solver addition: the pair mints only when the simulated
/// volumes keep the top-10 concentration and the automated share
/// inside their calibration ranges. Runs after every enrichment pass —
/// the pair joins no matter, carries no anchors, and mints only its
/// own note slots.
pub(super) fn mint_recent_service_mail(
    roster: &Roster,
    world: &mut World,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
) {
    if !roster.stress.iter().any(|s| s == "recent_service") {
        return;
    }
    let Some(latest) = world.emails.iter().map(|email| email.date).max() else {
        return;
    };
    // Same org pick as add_bulletin_trio: the bank's bulletin@ address
    // is always registered on the org, so no new sender appears.
    let Some(bank) = roster
        .organizations
        .iter()
        .find(|o| o.kind == "bank")
        .or_else(|| roster.organizations.first())
        .and_then(|org| {
            world
                .cast
                .organizations
                .iter()
                .find(|o| o.domain == org.domain)
        })
    else {
        return;
    };
    let bulletin = format!("bulletin@{}", bank.domain);
    let total_after = world.emails.len() + 2;
    let mut simulated: HashMap<String, usize> = HashMap::new();
    for email in &world.emails {
        *simulated.entry(email.sender.address.clone()).or_default() += 1;
    }
    *simulated.entry(bulletin.clone()).or_default() += 2;
    let mut volumes: Vec<usize> = simulated.values().copied().collect();
    volumes.sort_unstable_by(|a, b| b.cmp(a));
    let top10: usize = volumes.iter().take(10).sum();
    let cal = world.meta.calibration.clone();
    if top10 as f64 / total_after as f64 > cal.top10_sender_share.max {
        return;
    }
    let automated = world
        .emails
        .iter()
        .filter(|email| email.class.is_automated())
        .count();
    if (automated + 2) as f64 / total_after as f64 > cal.automated_share.max {
        return;
    }
    let Some(owner_id) = world.cast.people.first().map(|person| person.id.clone()) else {
        return;
    };
    let noon_behind = |days_behind: i64| -> chrono::NaiveDateTime {
        (latest.date_naive() - chrono::Duration::days(days_behind))
            .and_hms_opt(12, 0, 0)
            .unwrap_or(latest.naive_utc())
    };
    let planned = [
        (
            EmailClass::Notification,
            Flags::default(),
            "notice",
            noon_behind(RECENT_NOTICE_DAYS_BEHIND),
        ),
        (
            EmailClass::Newsletter,
            Flags::default(),
            "digest",
            noon_behind(RECENT_DIGEST_DAYS_BEHIND),
        ),
    ];
    for (class, flags, purpose, day) in planned {
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let id = format!("E{:03}", world.emails.len() + 1);
        let sender = org_or_person_sender(world, &bulletin);
        let to = vec![participant(world, &owner_id)];
        let note = Some(slot(slots, "note", &purpose_context(purpose, &class)));
        let date = chrono::DateTime::from_naive_utc_and_offset(mint.at_instant(day), chrono::Utc);
        world.emails.push(Email {
            flags,
            ..base_email(&id, &thread_id, date, class, sender, to, note)
        });
        world.threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![id],
            structure: None,
        });
    }
}
