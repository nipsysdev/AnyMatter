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
            "a mailer-daemon delivery-failure bounce returning a message the studio owner had sent to an external contact: the recipient's mailbox is full, so the message was returned to her"
        }
        "dsn_no_user" => {
            "a mailer-daemon delivery-failure bounce returning a message the studio owner had sent to an external contact: no such recipient exists at the domain — the address was mistyped, address rejected"
        }
        "dsn_timeout" => {
            "a mailer-daemon delivery-failure bounce returning a message the studio owner had sent to an external contact: the message could not be routed onward — the receiving server timed out and delivery was abandoned"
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
        "signage_status" => "a signage vendor's production-status update for studio client work",
        "balance_reminder" => "a payment reminder from the billing system for an outstanding invoice",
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
            // Story-planted org kinds (corpus spec §5): their mail is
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

/// The external failed-delivery fictions keyed by RFC 3463 status:
/// each daemon bounce wraps the owner-sent message addressed to its
/// matching external party.
const DSN_EXTERNAL: [(&str, &str); 3] = [
    ("desk@vregelgraphics.example", "5.2.2"),
    ("contato@estudiolume.example", "5.1.1"),
    ("team@harborline.example", "5.1.2"),
];

/// Late person activity: a live observed mailbox carries recent HUMAN
/// mail, and the corpus battery's sender-list window keys on it. The
/// window is the 14 days ending at the pinned observation date (the
/// day after the newest email, the same derivation the manifest's
/// `observed_as_of` row uses). When fewer than two person-sent
/// non-automated emails landed there, one-off correspondents (the
/// friends/family clock window) resurface: two or three singletons
/// dated at fixed offsets behind the newest mail. Every addition is
/// census-guarded exactly like the other post-solver mints — when the
/// simulation cannot fit, the pass mints less (or nothing) rather
/// than mail the lint would reject.
pub(super) fn mint_recent_person_activity(
    roster: &Roster,
    world: &mut World,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
) {
    if !roster.stress.iter().any(|s| s == "recent_person") {
        return;
    }
    let Some(latest) = world.emails.iter().map(|email| email.date).max() else {
        return;
    };
    let observed = latest.date_naive() + chrono::Duration::days(1);
    let window_start = observed - chrono::Duration::days(14);
    let in_window = |email: &Email| {
        let day = email.date.date_naive();
        day >= window_start && day < observed
    };
    let recent_person = world
        .emails
        .iter()
        .filter(|email| in_window(email) && is_person_mail(email))
        .count();
    if recent_person >= RECENT_PERSON_FLOOR {
        return;
    }

    let cal = world.meta.calibration.clone();
    let mut volumes: HashMap<String, usize> = HashMap::new();
    for email in &world.emails {
        *volumes.entry(email.sender.address.clone()).or_default() += 1;
    }
    let automated = world
        .emails
        .iter()
        .filter(|email| email.class.is_automated())
        .count();
    // One-off correspondents with no concentration risk (a sender the
    // top-10 already claims would move the capped share), rotated
    // deterministically by the scenario seed. Collected as owned ids
    // so the world borrow ends before the mint below.
    let mut candidates: Vec<(String, String, Language)> = world
        .cast
        .people
        .iter()
        .filter(|person| {
            person.canonical.role.as_deref() == Some("oneoff")
                && !person.trap
                && person
                    .addresses
                    .first()
                    .is_some_and(|address| volumes.get(address).is_none_or(|v| *v <= 2))
        })
        .filter_map(|person| {
            let language = world
                .emails
                .iter()
                .find(|email| {
                    email.sender.person.as_deref() == Some(&person.id) && is_person_mail(email)
                })
                .map(|email| email.language)
                .unwrap_or(Language::En);
            person
                .addresses
                .first()
                .cloned()
                .map(|address| (person.id.clone(), address, language))
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let rotate = (super::hash_seed(&world.meta.scenario_id) % candidates.len() as u64) as usize;
    candidates.rotate_left(rotate);

    let owner_id = world.cast.people.first().map(|person| person.id.clone());
    let Some(owner_id) = owner_id else {
        return;
    };
    let desired = RECENT_PERSON_FLOOR + 1 - recent_person.min(1);
    for count in (RECENT_PERSON_FLOOR..=desired).rev() {
        if count > candidates.len() {
            continue;
        }
        let plants: Vec<&str> = candidates[..count]
            .iter()
            .map(|(_, address, _)| address.as_str())
            .collect();
        if !person_addition_fits(
            &volumes,
            automated,
            world.emails.len(),
            world.threads.len(),
            world.threads.iter().filter(|t| t.emails.len() == 1).count(),
            &cal,
            &plants,
        ) {
            continue;
        }
        for (index, (person_id, _address, language)) in candidates.iter().take(count).enumerate() {
            let days_behind: i64 = 3 + 5 * index as i64;
            let day = (latest.date_naive() - chrono::Duration::days(days_behind))
                .and_hms_opt(12, 0, 0)
                .unwrap_or(latest.naive_utc());
            let mut note_context = if days_behind == 3 {
                "note for a recent message from this correspondent, some time after their \
                 earlier mail: a friendly catch-up — what they have been doing lately and \
                 one question or piece of news they share; casual and warm"
                    .to_string()
            } else {
                "note for a recent short message from this correspondent: a quick note \
                 touching base — a thanks, a reminder, or a one-line follow-up on something \
                 they mentioned before; casual and warm"
                    .to_string()
            };
            if *language == Language::Fr {
                note_context.push_str(" (write the note in French)");
            }
            let thread_id = format!("T{:03}", world.threads.len() + 1);
            let id = format!("E{:03}", world.emails.len() + 1);
            let date =
                chrono::DateTime::from_naive_utc_and_offset(mint.at_instant(day), chrono::Utc);
            let note = slot(slots, "note", &note_context);
            let sender = participant(world, person_id);
            let to = vec![participant(world, &owner_id)];
            world.emails.push(Email {
                language: *language,
                style_slot: super::outgoing_style(&id, *language, index % 2 == 0),
                ..base_email(
                    &id,
                    &thread_id,
                    date,
                    EmailClass::Personal,
                    sender,
                    to,
                    Some(note),
                )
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
        return;
    }
}

/// Two person-sent emails is the smallest window that is not
/// degenerate; the pass tops up to at least that, three when the
/// window is completely empty.
const RECENT_PERSON_FLOOR: usize = 2;

fn is_person_mail(email: &Email) -> bool {
    email.sender.person.is_some() && !email.class.is_automated()
}

/// The census simulation over the post-solver addition: `plants` are
/// the exact addresses that each gain one send — same guarded shares
/// as the DSN compensation loop (top-10 max, automated band,
/// singleton cap), plus the once-share band checked on BOTH sides
/// because reusing one-send correspondents RETIRES a one-send address
/// while a fresh one would mint one.
fn person_addition_fits(
    volumes: &HashMap<String, usize>,
    automated: usize,
    emails: usize,
    threads: usize,
    singletons: usize,
    cal: &Calibration,
    plants: &[&str],
) -> bool {
    let mut simulated = volumes.clone();
    for address in plants {
        *simulated.entry(address.to_string()).or_default() += 1;
    }
    let distinct = simulated.len();
    let once = simulated.values().filter(|volume| **volume == 1).count();
    let mut values: Vec<usize> = simulated.values().copied().collect();
    values.sort_unstable_by(|a, b| b.cmp(a));
    let top10: usize = values.iter().take(10).sum();
    let total = emails + plants.len();
    top10 as f64 / total as f64 <= cal.top10_sender_share.max
        && automated as f64 / total as f64 >= cal.automated_share.min
        && automated as f64 / total as f64 <= cal.automated_share.max
        && once as f64 / distinct as f64 <= cal.senders_appearing_once.max
        && once as f64 / distinct as f64 >= cal.senders_appearing_once.min
        && (singletons + plants.len()) as f64 / (threads + plants.len()) as f64
            <= cal.singleton_thread_share.max
}

/// The status code a daemon bounce reports, read from its authored
/// note context (the same phrases the generator keys on). Skeleton
/// notes carry the fill token, so the slot context is resolved first.
fn dsn_status_of(note: &str, slots: &[(String, String, String)]) -> Option<&'static str> {
    let resolved = note
        .strip_prefix("{{k:")
        .and_then(|rest| rest.strip_suffix("}}"))
        .and_then(|key| {
            slots
                .iter()
                .find(|(slot_key, _, _)| slot_key == key)
                .map(|(_, _, context)| context.as_str())
        })
        .unwrap_or(note);
    let lower = resolved.to_lowercase();
    if lower.contains("mailbox is full") {
        Some("5.2.2")
    } else if lower.contains("no such recipient") {
        Some("5.1.1")
    } else if lower.contains("timed out") {
        Some("5.1.2")
    } else {
        None
    }
}

/// The DSN fiction: the mailbox owner SENT messages to external
/// parties whose delivery failed, and the daemon returned them to
/// her. The bounces themselves minted long before (with the bank's
/// service purposes, keeping the frozen E-numbering stable); this
/// pass mints the wrapped sent messages at the tail, attaches the
/// delivery-status facts to each bounce, and keeps the census inside
/// its calibration ranges with fresh-address automated singletons —
/// post-solver additions are always census-guarded. When the
/// simulation cannot converge, the pass leaves the world untouched
/// rather than minting mail the lint would reject.
pub(super) fn mint_dsn_wrapped_sent(
    roster: &Roster,
    world: &mut World,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
) {
    let bank = roster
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
                .cloned()
        });
    let Some(bank) = bank else { return };
    let daemon = bank
        .addresses
        .iter()
        .find(|a| a.starts_with("mailer-daemon"))
        .cloned();
    let Some(daemon) = daemon else { return };

    let mut bounces: Vec<(String, chrono::DateTime<chrono::Utc>, &'static str)> = Vec::new();
    for email in &world.emails {
        if email.sender.address != daemon || email.class != EmailClass::Automated {
            continue;
        }
        let Some(note) = email.notes.as_deref() else {
            continue;
        };
        let Some(status) = dsn_status_of(note, slots) else {
            continue;
        };
        bounces.push((email.id.clone(), email.date, status));
    }
    bounces.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    if bounces.is_empty() {
        return;
    }
    let Some(owner_id) = world.cast.people.first().map(|p| p.id.clone()) else {
        return;
    };

    // Census simulation: +1 owner-sent personal email per bounce, then
    // fresh-address automated singletons until every guarded share is
    // back inside its calibration range.
    let added = bounces.len();
    let mut volumes: HashMap<String, usize> = HashMap::new();
    for email in &world.emails {
        *volumes.entry(email.sender.address.clone()).or_default() += 1;
    }
    let owner_address = world
        .cast
        .people
        .iter()
        .find(|p| p.id == owner_id)
        .map(|p| p.addresses[0].clone())
        .unwrap_or_default();
    *volumes.entry(owner_address).or_default() += added;
    let mut total = world.emails.len() + added;
    let mut automated = world
        .emails
        .iter()
        .filter(|e| e.class.is_automated())
        .count();
    let mut threads_total = world.threads.len() + added;
    let mut singletons = world.threads.iter().filter(|t| t.emails.len() == 1).count() + added;
    let cal = world.meta.calibration.clone();
    let shares_ok = |total: usize,
                     automated: usize,
                     volumes: &HashMap<String, usize>,
                     singletons: usize,
                     threads_total: usize|
     -> bool {
        let mut values: Vec<usize> = volumes.values().copied().collect();
        values.sort_unstable_by(|a, b| b.cmp(a));
        let top10: usize = values.iter().take(10).sum();
        let distinct = values.len();
        let once = values.iter().filter(|v| **v == 1).count();
        top10 as f64 / total as f64 <= cal.top10_sender_share.max
            && automated as f64 / total as f64 >= cal.automated_share.min
            && automated as f64 / total as f64 <= cal.automated_share.max
            && once as f64 / distinct as f64 <= cal.senders_appearing_once.max
            && singletons as f64 / threads_total as f64 <= cal.singleton_thread_share.max
    };
    let mut compensation = 0usize;
    while !shares_ok(total, automated, &volumes, singletons, threads_total) {
        if compensation >= 12 {
            return;
        }
        compensation += 1;
        total += 1;
        automated += 1;
        threads_total += 1;
        singletons += 1;
        volumes.insert(format!("notices{compensation}@{}", bank.domain), 1);
    }

    let owner = world
        .cast
        .people
        .iter()
        .find(|p| p.id == owner_id)
        .cloned()
        .unwrap();
    let mut wrapped_ids: Vec<String> = Vec::new();
    for (index, (_bounce_id, bounce_date, status)) in bounces.iter().enumerate() {
        let fiction = DSN_EXTERNAL
            .iter()
            .find(|(_, code)| code == status)
            .or_else(|| DSN_EXTERNAL.get(index))
            .map(|(address, _)| *address)
            .unwrap_or("team@harborline.example");
        let label = world.cast.people.len() + 1;
        let person_id = format!("P{label:02}");
        let name_token = slot(
            slots,
            "person_name",
            &format!(
                "external contact {label} — a plausible name for an independent professional the studio owner writes to (they are abroad)"
            ),
        );
        world.cast.people.push(Person {
            id: person_id.clone(),
            canonical: Canonical {
                name: name_token.clone(),
                organization: None,
                role: Some("external".to_string()),
            },
            addresses: vec![fiction.to_string()],
            aliases: vec![Alias {
                form: name_token.clone(),
                kind: AliasKind::DisplayName,
                emails: Vec::new(),
            }],
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
            zone: None,
        });
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let sent_id = format!("E{:03}", world.emails.len() + 1);
        let delay = 300 + super::hash_seed(&format!("dsn-wrap\u{1f}{sent_id}")) % (6 * 3600 - 300);
        // The wrapped send sits the queue delay ahead of its bounce,
        // and the reservation nudges backward on collision so the
        // uniqueness walk can never reach the bounce slot itself.
        let sent_date = chrono::DateTime::from_naive_utc_and_offset(
            mint.at_instant_before(
                (*bounce_date - chrono::Duration::seconds(delay as i64)).naive_utc(),
                (*bounce_date).naive_utc(),
            ),
            chrono::Utc,
        );
        let note = slot(
            slots,
            "note",
            "note for a message the studio owner sends to an external contact: a short outgoing \
             business note — a question, a confirmation, or a follow-up about ongoing work, plain \
             and friendly; write it as mail the owner composed herself (its delivery later \
             fails: never mention bounces or delivery problems)",
        );
        world.emails.push(Email {
            style_slot: super::outgoing_style(&sent_id, Language::En, index % 2 == 1),
            ..base_email(
                &sent_id,
                &thread_id,
                sent_date,
                EmailClass::Personal,
                Participant {
                    person: Some(owner.id.clone()),
                    organization: None,
                    alias: owner
                        .aliases
                        .iter()
                        .find(|a| a.kind == AliasKind::DisplayName)
                        .map(|a| a.form.clone())
                        .unwrap_or_else(|| owner.canonical.name.clone()),
                    address: owner.addresses[0].clone(),
                },
                vec![Participant {
                    person: Some(person_id),
                    organization: None,
                    alias: name_token,
                    address: fiction.to_string(),
                }],
                Some(note),
            )
        });
        world.threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![sent_id.clone()],
            structure: None,
        });
        wrapped_ids.push(sent_id);
    }

    for ((bounce_id, _, status), sent_id) in bounces.iter().zip(&wrapped_ids) {
        let fiction = DSN_EXTERNAL
            .iter()
            .find(|(_, code)| code == status)
            .map(|(address, _)| *address)
            .unwrap_or("team@harborline.example");
        if let Some(email) = world.emails.iter_mut().find(|e| &e.id == bounce_id) {
            email.dsn = Some(DsnFacts {
                wrapped_sent: sent_id.clone(),
                final_recipient: fiction.to_string(),
                status_code: status.to_string(),
            });
        }
    }

    // The census compensation: fresh automated singletons on the bank
    // domain, one per simulated dilution step.
    for index in 1..=compensation {
        let address = format!("notices{index}@{}", bank.domain);
        if let Some(org) = world
            .cast
            .organizations
            .iter_mut()
            .find(|o| o.id == bank.id)
        {
            if !org.addresses.contains(&address) {
                org.addresses.push(address.clone());
            }
        }
        let thread_id = format!("T{:03}", world.threads.len() + 1);
        let id = format!("E{:03}", world.emails.len() + 1);
        let sender = org_or_person_sender(world, &address);
        let (class, purpose) = if index.is_multiple_of(2) {
            (EmailClass::Transactional, "receipt")
        } else {
            (EmailClass::Notification, "notice")
        };
        let note = Some(slot(slots, "note", &purpose_context(purpose, &class)));
        world.emails.push(Email {
            ..base_email(
                &id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(mint.next_service(), chrono::Utc),
                class,
                sender,
                vec![participant(world, &owner_id)],
                note,
            )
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
