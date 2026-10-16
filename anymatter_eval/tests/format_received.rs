//! The receiver-layer fixture: Received chains, receiver
//! Authentication-Results, Delivered-To, per-persona Message-ID
//! pools, calendar local windows, and DSN party coherence — the
//! emission realism inventory, asserted on real shapes.

mod common;

use anymatter_eval::format::{
    self, emit, validate, validate_structure, EmissionInputs, FrozenBody,
};
use anymatter_eval::schema::{
    CalendarMethod, Canonical, Cast, Coverage, DsnFacts, Email, EmailClass, Event, Flags, Language,
    Meta, Organization, Participant, Person, Span, StressCase, Style, StyleSlot, Thread,
    ThreadKind, Timeline, World, ZoneId,
};
use chrono::{DateTime, TimeZone, Utc};
use common::unfolded_headers;
use std::collections::BTreeMap;

const SCENARIO: &str = "received-fixture";

fn style_slot() -> StyleSlot {
    StyleSlot {
        length_words: (20, 40),
        formality: "neutral".into(),
        greeting_family: "hi".into(),
        signoff_family: "best".into(),
        typo_budget: 0,
        phone_sent: false,
        subject_shape: "words_3_5".into(),
    }
}

fn person(id: &str, name: &str, address: &str, zone: Option<ZoneId>) -> Person {
    Person {
        id: id.into(),
        canonical: Canonical {
            name: name.into(),
            organization: None,
            role: None,
        },
        addresses: vec![address.into()],
        aliases: vec![],
        persona: None,
        collision_group: None,
        trap: false,
        appears_in: vec![],
        zone,
    }
}

fn org(id: &str, name: &str, domain: &str, addresses: &[&str]) -> Organization {
    Organization {
        id: id.into(),
        name: name.into(),
        domain: domain.into(),
        addresses: addresses.iter().map(|a| a.to_string()).collect(),
        aliases: vec![],
        zone: None,
        html_shape: None,
    }
}

fn participant_person(id: &str, name: &str, address: &str) -> Participant {
    Participant {
        person: Some(id.into()),
        organization: None,
        alias: name.into(),
        address: address.into(),
    }
}

fn participant_org(id: &str, name: &str, address: &str) -> Participant {
    Participant {
        person: None,
        organization: Some(id.into()),
        alias: name.into(),
        address: address.into(),
    }
}

fn email(
    id: &str,
    index: usize,
    class: EmailClass,
    sender: Participant,
    to: Vec<Participant>,
) -> Email {
    Email {
        id: id.into(),
        thread: format!("T{index:03}"),
        date: Utc
            .with_ymd_and_hms(2025, 6, 10, 13, 0, 37 + (index % 3) as u32)
            .unwrap(),
        class,
        flags: Flags::default(),
        sender,
        to,
        language: Language::En,
        style_slot: style_slot(),
        event_refs: vec![],
        value_refs: vec![],
        mentions: vec![],
        cc: vec![],
        reply_to: None,
        attachments: vec![],
        method: None,
        otp: None,
        evidence: None,
        dsn: None,
        notes: None,
    }
}

/// The receiver-layer fixture world: the owner, one foreign-zone
/// colleague, the ESP-operated bank, a self-hosted newsletter org, a
/// third org so the Exchange pick has a real choice, phish, a DSN
/// wrapping owner-sent mail, and two calendar events with authored
/// local windows on either side of a DST boundary.
fn trace_world() -> World {
    let owner = participant_person("P01", "Sarah Chen", "sarah@studio.example");
    let colleague = participant_person("P02", "Marc Tremblay", "marc@halcyon.example");
    let parisian = participant_person("P03", "Claire Fontaine", "claire@atelier.example");
    let phisher = participant_person("P04", "IT Desk", "desk@freemail.example");
    let bank = participant_org("O01", "Meridian Bank", "notifications@meridian.example");
    let news = participant_org("O02", "Fieldnotes", "news@fieldnotes.example");
    let school = participant_org("O03", "Design MTL", "info@designmtl.example");
    let daemon = participant_org("O04", "Lavoie Delivery", "mailer-daemon@lavoie.example");

    let mut emails = vec![
        email(
            "E01",
            1,
            EmailClass::Personal,
            colleague.clone(),
            vec![owner.clone()],
        ),
        email(
            "E02",
            2,
            EmailClass::Personal,
            owner.clone(),
            vec![colleague.clone()],
        ),
        email(
            "E03",
            3,
            EmailClass::Personal,
            parisian.clone(),
            vec![owner.clone()],
        ),
        email(
            "E04",
            4,
            EmailClass::Newsletter,
            news.clone(),
            vec![owner.clone()],
        ),
        email(
            "E05",
            5,
            EmailClass::Transactional,
            bank.clone(),
            vec![owner.clone()],
        ),
        email(
            "E06",
            6,
            EmailClass::Notification,
            school.clone(),
            vec![owner.clone()],
        ),
        email(
            "E07",
            7,
            EmailClass::Personal,
            phisher.clone(),
            vec![owner.clone()],
        ),
        email(
            "E08",
            8,
            EmailClass::Personal,
            owner.clone(),
            vec![colleague.clone()],
        ),
    ];
    emails[3].flags.is_mailing_list = true;
    emails[6].flags.spam = true;

    let mut dsn = email(
        "E09",
        9,
        EmailClass::Automated,
        daemon.clone(),
        vec![owner.clone()],
    );
    dsn.dsn = Some(DsnFacts {
        wrapped_sent: "E02".into(),
        final_recipient: "pierre.lavoie@lavoie.example".into(),
        status_code: "5.1.2".into(),
    });

    let mut july = email(
        "E10",
        10,
        EmailClass::Calendar,
        colleague.clone(),
        vec![owner.clone()],
    );
    july.method = Some(CalendarMethod::Request);
    july.event_refs = vec!["EV01".into()];
    let mut january = email(
        "E11",
        11,
        EmailClass::Calendar,
        school.clone(),
        vec![owner.clone()],
    );
    january.method = Some(CalendarMethod::Request);
    january.event_refs = vec!["EV02".into()];
    emails.push(dsn);
    emails.push(july);
    emails.push(january);

    let threads: Vec<Thread> = emails
        .iter()
        .map(|e| Thread {
            id: e.thread.clone(),
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![e.id.clone()],
            structure: None,
        })
        .collect();

    World {
        meta: Meta {
            scenario_id: SCENARIO.into(),
            title: "trace fixture".into(),
            seed: 7,
            span: Span {
                start: chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(),
                end: chrono::NaiveDate::from_ymd_opt(2025, 12, 31).unwrap(),
            },
            calibration: default_calibration(),
            taxonomy: vec![],
            flags: vec![],
            mail_provider: None,
        },
        cast: Cast {
            people: vec![
                person("P01", "Sarah Chen", "sarah@studio.example", None),
                person("P02", "Marc Tremblay", "marc@halcyon.example", None),
                person(
                    "P03",
                    "Claire Fontaine",
                    "claire@atelier.example",
                    Some(ZoneId::Paris),
                ),
                person("P04", "IT Desk", "desk@freemail.example", None),
            ],
            organizations: vec![
                org(
                    "O01",
                    "Meridian Bank",
                    "meridian.example",
                    &[
                        "notifications@meridian.example",
                        "mailer-daemon@meridian.example",
                    ],
                ),
                org(
                    "O02",
                    "Fieldnotes",
                    "fieldnotes.example",
                    &["news@fieldnotes.example"],
                ),
                org(
                    "O03",
                    "Design MTL",
                    "designmtl.example",
                    &["info@designmtl.example"],
                ),
                org(
                    "O04",
                    "Lavoie Delivery",
                    "lavoie.example",
                    &["mailer-daemon@lavoie.example"],
                ),
            ],
        },
        personas: vec![],
        timeline: Timeline {
            events: vec![
                Event {
                    id: "EV01".into(),
                    date: chrono::NaiveDate::from_ymd_opt(2025, 7, 15).unwrap(),
                    description: "July review".into(),
                    key: None,
                    local_start: Some("14:00".into()),
                    local_end: Some("15:30".into()),
                    zone: Some(ZoneId::Montreal),
                },
                Event {
                    id: "EV02".into(),
                    date: chrono::NaiveDate::from_ymd_opt(2025, 1, 15).unwrap(),
                    description: "January check".into(),
                    key: None,
                    local_start: Some("09:00".into()),
                    local_end: Some("10:30".into()),
                    zone: Some(ZoneId::Montreal),
                },
            ],
        },
        matters: vec![],
        threads,
        emails,
        value_tables: vec![],
        style: Style {
            length_histogram: BTreeMap::new(),
            formality: BTreeMap::new(),
            greeting_families: vec![],
            signoff_families: vec![],
            greeting_weights: BTreeMap::new(),
            signoff_weights: BTreeMap::new(),
            subject_shapes: BTreeMap::new(),
            typo_rate: 0.0,
        },
        queries: vec![],
        coverage: Coverage {
            stress_cases: vec![StressCase::SameNameCollision {
                people: vec!["P01".into(), "P02".into()],
            }],
        },
    }
}

fn default_calibration() -> anymatter_eval::schema::Calibration {
    anymatter_eval::schema::Calibration {
        automated_share: full(),
        top10_sender_share: full(),
        senders_appearing_once: full(),
        singleton_thread_share: full(),
        min_span_months: 1,
        french_thread_min: 0,
        per_class_floor: anymatter_eval::schema::PerClassFloor {
            personal: 0,
            newsletter: 0,
            transactional: 0,
            notification: 0,
            calendar: 0,
            automated: 0,
        },
    }
}

fn full() -> anymatter_eval::schema::Range {
    anymatter_eval::schema::Range { min: 0.0, max: 1.0 }
}

fn trace_bodies(world: &World) -> BTreeMap<String, FrozenBody> {
    world
        .emails
        .iter()
        .map(|e| {
            (
                e.id.clone(),
                FrozenBody {
                    subject: format!("subject of {}", e.id),
                    body: format!("Body text of {}.", e.id),
                    signature: None,
                },
            )
        })
        .collect()
}

fn trace_corpus() -> format::EmittedCorpus {
    let world = trace_world();
    emit(&EmissionInputs {
        world: &world,
        bodies: trace_bodies(&world),
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .expect("trace fixture emits")
}

fn by_id(corpus: &format::EmittedCorpus) -> BTreeMap<String, &format::EmittedMessage> {
    corpus
        .messages
        .iter()
        .map(|m| (m.email_id.clone(), m))
        .collect()
}

/// The `;`-terminated stamp of a Received line, parsed to an instant.
fn received_stamp(line: &str) -> DateTime<Utc> {
    let stamp = line.rsplit_once("; ").expect("Received carries a stamp").1;
    DateTime::parse_from_rfc2822(stamp)
        .expect("stamp parses as RFC 5322")
        .with_timezone(&Utc)
}

#[test]
fn every_inbound_message_carries_one_to_three_hops_newest_first() {
    let corpus = trace_corpus();
    let world = trace_world();
    for message in &corpus.messages {
        let email = world
            .emails
            .iter()
            .find(|e| e.id == message.email_id)
            .unwrap();
        let hops = unfolded_headers(&message.bytes, "Received");
        let expected_sent = email.sender.person.as_deref() == Some("P01");
        assert_eq!(
            expected_sent,
            message.mailbox == format::Mailbox::Sent,
            "{} mailbox",
            email.id
        );
        if expected_sent {
            assert_eq!(hops.len(), 1, "{} sent copy: one submission hop", email.id);
            assert!(hops[0].contains("submission.northmail.example"));
            assert!(hops[0].contains("ESMTPSA"));
            assert!(hops[0].contains("(authenticated)"));
            continue;
        }
        assert!(
            (1..=3).contains(&hops.len()),
            "{} hop count {}",
            email.id,
            hops.len()
        );
        assert!(
            hops[0].contains("by mx.northmail.example"),
            "{} newest hop is the receiver",
            email.id
        );
        // Newest first: stamps never increase going down the chain,
        // and every stamp sits within the 0-2s-per-boundary window
        // after the Date header.
        let mut previous = received_stamp(&hops[0]);
        for hop in &hops[1..] {
            let stamp = received_stamp(hop);
            assert!(
                stamp <= previous,
                "{} stamps must not increase downward",
                email.id
            );
            previous = stamp;
        }
        for hop in &hops {
            let stamp = received_stamp(hop);
            let delta = (stamp - email.date).num_seconds();
            assert!(
                (0..=4).contains(&delta),
                "{} hop stamp {delta}s after Date",
                email.id
            );
        }
    }
}

#[test]
fn received_ips_come_from_documentation_ranges_only() {
    let corpus = trace_corpus();
    for message in &corpus.messages {
        for hop in unfolded_headers(&message.bytes, "Received") {
            for ip in bracketed_ips(&hop) {
                if ip.starts_with("2001:db8:") {
                    let parsed: std::net::Ipv6Addr = ip
                        .parse()
                        .unwrap_or_else(|_| panic!("IPv6 shape must parse: {ip} in {hop}"));
                    assert!(ip.contains("::"), "compressed form: {ip}");
                    assert_eq!(parsed.segments()[0], 0x2001, "documentation prefix: {ip}");
                } else {
                    let octets: Vec<&str> = ip.split('.').collect();
                    assert_eq!(
                        octets.len(),
                        4,
                        "IPv4 carries exactly four octets: {ip} in {hop}"
                    );
                    let ok = ip.starts_with("203.0.113.")
                        || ip.starts_with("198.51.100.")
                        || ip.starts_with("192.0.2.");
                    assert!(ok, "non-documentation IP {ip} in {hop}");
                    for octet in octets {
                        let value: u16 = octet
                            .parse()
                            .unwrap_or_else(|_| panic!("numeric octet: {octet} in {ip}"));
                        assert!(value <= 255, "octet in range: {ip}");
                    }
                }
            }
        }
    }
}

fn bracketed_ips(line: &str) -> Vec<String> {
    let mut ips = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('[') {
        let Some(end) = rest[start..].find(']') else {
            break;
        };
        ips.push(rest[start + 1..start + end].to_string());
        rest = &rest[start + end..];
    }
    ips
}

#[test]
fn sender_families_get_their_chain_shapes() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    // ESP-fronted bank mail: originating MTA -> fictional ESP relay ->
    // receiver, the relay matching the envelope split.
    let esp = unfolded_headers(&by_id["E05"].bytes, "Received");
    assert_eq!(esp.len(), 2, "ESP mail: two hops");
    assert!(esp[0].contains("by mx.northmail.example with ESMTPS"));
    assert!(esp[0].contains("version=TLS1_3 cipher=TLS_AES_256_GCM_SHA384 bits=256/256"));
    assert!(esp[1].contains(" with ESMTP id "));
    let relay = esp[1]
        .split(" by ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap();
    let return_path = unfolded_headers(&by_id["E05"].bytes, "Return-Path")
        .first()
        .cloned()
        .unwrap_or_default();
    let return_path = return_path.trim_start_matches('<').trim_end_matches('>');
    let relay_esp = relay.split('.').nth(1).expect("relay subdomain");
    assert!(
        return_path.contains(relay_esp),
        "relay {relay} matches envelope {return_path}"
    );
    // Self-hosted org mail: one hop from the org MTA.
    let news = unfolded_headers(&by_id["E04"].bytes, "Received");
    assert!(
        news.len() == 1 || news[1..].iter().any(|h| h.contains("Frontend Transport")),
        "org mail is one hop unless it is the Exchange pick"
    );
    // The DSN arrives from the remote party's daemon host.
    let dsn = &unfolded_headers(&by_id["E09"].bytes, "Received")[0];
    assert!(dsn.contains("from mail.lavoie.example"), "{dsn}");
    // The phish leaves from unrelated infrastructure.
    let phish = &unfolded_headers(&by_id["E07"].bytes, "Received")[0];
    assert!(!phish.contains("freemail.example"), "{phish}");
}

#[test]
fn exactly_one_org_cast_member_uses_the_exchange_shape() {
    let corpus = trace_corpus();
    let world = trace_world();
    let mut exchange_orgs: Vec<&str> = Vec::new();
    for message in &corpus.messages {
        let email = world
            .emails
            .iter()
            .find(|e| e.id == message.email_id)
            .unwrap();
        if unfolded_headers(&message.bytes, "Received")
            .iter()
            .any(|hop| hop.contains("via Frontend Transport"))
        {
            let org = email.sender.organization.as_deref().unwrap_or("");
            if !exchange_orgs.contains(&org) {
                exchange_orgs.push(org);
            }
        }
    }
    assert_eq!(
        exchange_orgs.len(),
        1,
        "one Exchange-derived org, got {exchange_orgs:?}"
    );
    let org_id = exchange_orgs[0];
    for message in &corpus.messages {
        let email = world
            .emails
            .iter()
            .find(|e| e.id == message.email_id)
            .unwrap();
        if email.sender.organization.as_deref() == Some(org_id) {
            let hops = unfolded_headers(&message.bytes, "Received");
            assert_eq!(hops.len(), 2, "{} two receiving hops", email.id);
            assert!(
                hops[1].contains("protection."),
                "{} edge hop is a protection server",
                email.id
            );
            assert!(
                hops[1].contains(
                    "with Microsoft SMTP Server (version=TLS1_2, \
 cipher=TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384) id 15.20."
                ),
                "{} Exchange wording",
                email.id
            );
        }
    }
}

#[test]
fn receiver_auth_results_pass_on_legit_and_fail_on_phish() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    for id in ["E01", "E03", "E04", "E05", "E06", "E10", "E11"] {
        let ar = &unfolded_headers(&by_id[id].bytes, "Authentication-Results")[0];
        assert!(ar.starts_with("mx.northmail.example;"), "{id}: {ar}");
        assert!(
            ar.contains("spf=pass") && ar.contains("dkim=pass") && ar.contains("dmarc=pass"),
            "{id} legit verdicts: {ar}"
        );
        assert!(ar.contains("header.d=") && ar.contains("header.s=") && ar.contains("header.b="));
        assert!(ar.contains("(p=NONE) header.from="));
    }
    let phish = &unfolded_headers(&by_id["E07"].bytes, "Authentication-Results")[0];
    assert!(
        phish.contains("spf=fail") && phish.contains("dkim=fail") && phish.contains("dmarc=fail"),
        "{phish}"
    );
    // The DSN's null envelope carries no MAIL FROM, so the receiver
    // records spf=none (RFC 7208 §2.4) while DKIM/DMARC still report.
    let dsn = &unfolded_headers(&by_id["E09"].bytes, "Authentication-Results")[0];
    assert!(dsn.contains("spf=none"), "DSN spf=none: {dsn}");
    assert!(
        dsn.contains("dkim=pass") && dsn.contains("dmarc=pass"),
        "{dsn}"
    );
    // Sent copies carry no verdicts at all.
    assert!(unfolded_headers(&by_id["E08"].bytes, "Authentication-Results").is_empty());
}

#[test]
fn the_receiver_line_is_the_only_authentication_results() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    // The receiver's own stamp is the ONLY A-R ever minted — a second
    // line (origin-side pass/fail) would hand the reader a perfect
    // sender-class oracle. ESP and phish included.
    for id in ["E01", "E05", "E07", "E09"] {
        let ar = unfolded_headers(&by_id[id].bytes, "Authentication-Results");
        assert_eq!(ar.len(), 1, "{id} carries exactly one A-R: {ar:?}");
        assert!(
            ar[0].starts_with("mx.northmail.example;"),
            "{id}: {}",
            ar[0]
        );
        assert!(
            !ar[0].starts_with("freemail.example;"),
            "{id} no origin-side authservid: {}",
            ar[0]
        );
    }
}

#[test]
fn delivered_to_names_the_owner_on_inbound_only() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    for (id, mailbox) in [
        ("E01", "inbound"),
        ("E05", "inbound"),
        ("E09", "inbound"),
        ("E08", "sent"),
    ] {
        let delivered = unfolded_headers(&by_id[id].bytes, "Delivered-To");
        if mailbox == "inbound" {
            assert_eq!(
                delivered.first().map(String::as_str),
                Some("sarah@studio.example"),
                "{id}"
            );
        } else {
            assert!(delivered.is_empty(), "{id} sent copy has no Delivered-To");
        }
    }
    // Return-Path rides the trace: present inbound, absent on sent.
    assert_eq!(
        unfolded_headers(&by_id["E09"].bytes, "Return-Path")[0],
        "<>",
        "DSN null envelope"
    );
    assert!(unfolded_headers(&by_id["E08"].bytes, "Return-Path").is_empty());
}

#[test]
fn delivered_to_is_omitted_when_no_address_resolves() {
    // An owner who is not a participant on the mail and has no
    // registered address leaves nothing truthful to assert — the
    // header is omitted rather than stamped with an empty value.
    let mut world = trace_world();
    world.cast.people[0].addresses.clear();
    let e01 = world.emails.iter_mut().find(|e| e.id == "E01").unwrap();
    e01.to
        .retain(|participant| participant.person.as_deref() != Some("P01"));
    let corpus = emit(&EmissionInputs {
        world: &world,
        bodies: trace_bodies(&world),
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .expect("fixture emits");
    let by_id = by_id(&corpus);
    assert_eq!(
        unfolded_headers(&by_id["E01"].bytes, "Delivered-To"),
        Vec::<String>::new(),
        "unresolvable delivery omits the header entirely"
    );
    let text = String::from_utf8_lossy(&by_id["E01"].bytes);
    assert!(!text.contains("Delivered-To:"), "never an empty value");
}

#[test]
fn an_authored_provider_brand_stamps_the_trace() {
    // The seam: a scenario that authors its own brand leaves the
    // default provider behind on every trace line.
    let mut world = trace_world();
    world.meta.mail_provider = Some("harborpost".into());
    let corpus = emit(&EmissionInputs {
        world: &world,
        bodies: trace_bodies(&world),
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .expect("fixture emits");
    let by_id = by_id(&corpus);
    let inbound = unfolded_headers(&by_id["E01"].bytes, "Received");
    assert!(
        inbound[0].contains("by mx.harborpost.example with ESMTPS"),
        "{}",
        inbound[0]
    );
    assert!(
        unfolded_headers(&by_id["E01"].bytes, "Authentication-Results")[0]
            .starts_with("mx.harborpost.example;")
    );
    let sent = unfolded_headers(&by_id["E02"].bytes, "Received");
    assert!(
        sent[0].contains("submission.harborpost.example"),
        "{}",
        sent[0]
    );
}

#[test]
fn message_id_fingerprints_follow_sender_families() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    // DSN daemon: Postfix date.queueid stamp.
    let dsn_left = by_id["E09"].message_id.split('@').next().unwrap();
    assert_eq!(dsn_left.trim_start_matches('<').len(), 26);
    assert!(dsn_left
        .trim_start_matches('<')
        .ends_with(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit()));
    // The list manager keeps a sequence shape.
    let list_left = by_id["E04"].message_id.split('@').next().unwrap();
    assert_eq!(
        list_left.trim_start_matches('<').split('.').count(),
        3,
        "list-sequence shape: {list_left}"
    );
    assert!(by_id["E04"].message_id.ends_with("@fieldnotes.example>"));
    // Person senders: one of the three client shapes, stable per
    // persona across sends.
    for (persona, ids) in [("P01", vec!["E02", "E08"]), ("P02", vec!["E01", "E10"])] {
        let shapes: std::collections::BTreeSet<&str> = ids
            .iter()
            .map(|id| common::mid_shape(by_id[*id].message_id.split('@').next().unwrap()))
            .collect();
        assert_eq!(shapes.len(), 1, "{persona} keeps one client: {shapes:?}");
    }
    // The foreign colleague's Date header renders her home zone.
    let date = unfolded_headers(&by_id["E03"].bytes, "Date")[0].clone();
    assert!(date.ends_with("+0200"), "Paris in June is CEST: {date}");
}

#[test]
fn calendar_windows_derive_from_authored_local_times() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    let july = String::from_utf8_lossy(&by_id["E10"].bytes);
    assert!(
        july.contains("DTSTART:20250715T180000Z"),
        "14:00 EDT = 18:00Z"
    );
    assert!(
        july.contains("DTEND:20250715T193000Z"),
        "15:30 EDT = 19:30Z"
    );
    let january = String::from_utf8_lossy(&by_id["E11"].bytes);
    assert!(
        january.contains("DTSTART:20250115T140000Z"),
        "09:00 EST = 14:00Z"
    );
    assert!(
        january.contains("DTEND:20250115T153000Z"),
        "10:30 EST = 15:30Z"
    );
    for text in [&july, &january] {
        let prodid = text
            .lines()
            .find(|l| l.starts_with("PRODID:"))
            .expect("PRODID");
        assert!(prodid.starts_with("PRODID:-//"), "{prodid}");
        assert!(!prodid.contains("AnyMatter"), "{prodid}");
    }
    let prodids: std::collections::BTreeSet<String> = [&july, &january]
        .iter()
        .map(|text| {
            text.lines()
                .find(|l| l.starts_with("PRODID:"))
                .unwrap()
                .to_string()
        })
        .collect();
    let all_vendors = [
        "-//Cedarworks//Schedule 3.2//EN",
        "-//Northbeam Software//CalendarPro 5.1//EN",
        "-//Verdant Labs//MeetDeck 2.4//EN",
        "-//Harborline Systems//EventKit 1.7//EN",
    ];
    for prodid in prodids {
        let bare = prodid.trim_start_matches("PRODID:");
        assert!(all_vendors.contains(&bare), "pool member: {bare}");
    }
}

#[test]
fn dsn_parties_are_coherent_with_world_facts() {
    let corpus = trace_corpus();
    let by_id = by_id(&corpus);
    let text = String::from_utf8_lossy(&by_id["E09"].bytes);
    assert!(text.contains("Final-Recipient: rfc822; pierre.lavoie@lavoie.example"));
    assert!(!text.contains("Final-Recipient: rfc822; sarah@studio.example"));
    assert!(text.contains("Status: 5.1.2"));
    assert!(text.contains("Diagnostic-Code: smtp; 550 5.1.2 <pierre.lavoie@lavoie.example>:"));
    assert!(
        text.contains("timed out"),
        "the 5.1.2 phrasing is load-bearing"
    );
    // The wrapped original is the owner's sent mail, not a newsletter.
    let parsed = mail_parser::MessageParser::default()
        .parse(&by_id["E09"].bytes)
        .expect("DSN parses");
    let inner = parsed
        .attachments()
        .find(|part| part.is_message())
        .and_then(|part| part.message())
        .expect("rfc822 part parses");
    assert_eq!(inner.subject(), Some("subject of E02"));
    assert_eq!(
        inner.header_raw("Delivered-To"),
        None,
        "the sent copy's shape inside"
    );
}

#[test]
fn trace_fixture_round_trips_and_holds_structure() {
    let corpus = trace_corpus();
    let world = trace_world();
    validate(&world, &corpus.messages).expect("trace world round-trips");
    validate_structure(&world, &corpus.messages).expect("trace world structure holds");
    format::validate_mbox_roundtrip(&corpus).expect("mbox layer");
    assert_eq!(trace_corpus().mbox, corpus.mbox, "byte-deterministic");
}
