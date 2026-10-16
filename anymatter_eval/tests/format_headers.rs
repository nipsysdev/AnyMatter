//! The header-matrix fixture table: class × flags -> the exact header
//! set and MIME plan each combination produces, plus the frozen
//! northlight-machine run asserting the matrix
//! held for every email.

mod common;

use anymatter_eval::format::{
    self, emit, is_dsn, is_esp_mail, load_bodies_dir, mint_otp, otp_code_present, plan_for,
    validate, validate_structure, BodyShape, EmissionInputs, Envelope, FrozenBody,
};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{
    Attachment, CalendarMethod, Canonical, Cast, Coverage, Email, EmailClass, Event, Flags,
    Language, Meta, Organization, OtpFormat, OtpPlacement, OtpShape, Participant, Person, Span,
    StressCase, Style, StyleSlot, Thread, ThreadKind, Timeline, World,
};
use chrono::{TimeZone, Utc};
use mail_parser::{MessageParser, MimeHeaders};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const SCENARIO: &str = "header-fixture";

fn style_slot() -> StyleSlot {
    StyleSlot {
        length_words: (20, 40),
        formality: "neutral".into(),
        greeting_family: "hi_first".into(),
        signoff_family: "best".into(),
        typo_budget: 0,
        phone_sent: false,
        subject_shape: "words_3_5".into(),
    }
}

fn person(id: &str, name: &str, address: &str) -> Person {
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
        zone: None,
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

struct EmailSpec {
    id: &'static str,
    class: EmailClass,
    flags: Flags,
    sender: Participant,
    to: Vec<Participant>,
    method: Option<CalendarMethod>,
    otp: Option<OtpShape>,
    attachments: Vec<Attachment>,
    reply_to: Option<Participant>,
    event_refs: Vec<String>,
}

impl EmailSpec {
    fn new(id: &'static str, class: EmailClass, sender: Participant, to: Vec<Participant>) -> Self {
        EmailSpec {
            id,
            class,
            flags: Flags::default(),
            sender,
            to,
            method: None,
            otp: None,
            attachments: vec![],
            reply_to: None,
            event_refs: vec![],
        }
    }
}

fn instant(day: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2025, 3, day, 9, 0, 0).unwrap()
}

/// The fixture-table world: one org of each machine kind (the bank
/// operates the mailer-daemon address that marks the ESP sender), a
/// list org, a news org, and one email per matrix row.
fn table_world() -> World {
    let owner = participant_person("P01", "Sarah Chen", "sarah@studio.example");
    let staff = participant_person("P02", "Devi Rao", "devi@studio.example");
    let phisher = participant_person("P03", "IT Service Desk", "invoice.desk@freemail.example");
    let bank = participant_org("O01", "Meridian Bank", "notifications@meridian.example");
    let saas = participant_org("O02", "Ledgerly", "no-reply@ledgerly.example");
    let news = participant_org("O03", "Fieldnotes Weekly", "news@fieldnotes.example");
    let list = participant_org("O04", "Studio Team List", "team@lists.example");

    let mut specs = vec![
        EmailSpec::new(
            "E01",
            EmailClass::Personal,
            staff.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E02",
            EmailClass::Personal,
            staff.clone(),
            vec![list.clone()],
        ),
        EmailSpec::new(
            "E03",
            EmailClass::Newsletter,
            news.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E04",
            EmailClass::Newsletter,
            news.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E05",
            EmailClass::Transactional,
            bank.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E06",
            EmailClass::Transactional,
            saas.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E07",
            EmailClass::Transactional,
            saas.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E08",
            EmailClass::Notification,
            bank.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E09",
            EmailClass::Notification,
            phisher.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E10",
            EmailClass::Automated,
            staff.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E11",
            EmailClass::Automated,
            bank.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E12",
            EmailClass::Automated,
            saas.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E13",
            EmailClass::Calendar,
            staff.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E14",
            EmailClass::Calendar,
            staff.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E15",
            EmailClass::Transactional,
            saas.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E16",
            EmailClass::Transactional,
            phisher.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E17",
            EmailClass::Calendar,
            bank.clone(),
            vec![owner.clone()],
        ),
        EmailSpec::new(
            "E18",
            EmailClass::Personal,
            participant_person("P05", "Bob Reyes", "bob.reyes@meridian.example"),
            vec![owner.clone()],
        ),
    ];
    for spec in &mut specs {
        match spec.id {
            "E02" | "E03" => spec.flags.is_mailing_list = true,
            "E07" => {
                spec.flags.is_otp = true;
                spec.otp = Some(OtpShape {
                    format: OtpFormat::Digits6,
                    placement: OtpPlacement::Subject,
                });
            }
            "E09" => spec.flags.spam = true,
            "E15" => {
                spec.attachments = vec![Attachment {
                    filename: "ledgerly-receipt-2025-03.pdf".into(),
                    mime: "application/pdf".into(),
                    size_kb: 2,
                    suspicious: false,
                }]
            }
            "E16" => {
                spec.flags.spam = true;
                spec.reply_to = Some(participant_person(
                    "P03",
                    "IT Service Desk",
                    "billing.questions@freemail.example",
                ));
                spec.attachments = vec![Attachment {
                    filename: "invoice_48291.zip".into(),
                    mime: "application/zip".into(),
                    size_kb: 1,
                    suspicious: true,
                }];
            }
            "E17" => {
                spec.event_refs = vec!["EV01".into()];
                spec.attachments = vec![Attachment {
                    filename: "agenda.pdf".into(),
                    mime: "application/pdf".into(),
                    size_kb: 1,
                    suspicious: false,
                }];
            }
            _ => {}
        }
        if matches!(spec.id, "E13" | "E14" | "E17") {
            spec.event_refs = vec!["EV01".into()];
        }
        match spec.id {
            "E13" | "E17" => spec.method = Some(CalendarMethod::Request),
            "E14" => spec.method = Some(CalendarMethod::Cancel),
            _ => {}
        }
    }

    let emails: Vec<Email> = specs
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            let sender = if spec.id == "E11" {
                participant_org(
                    "O01",
                    "Mail Delivery System",
                    "mailer-daemon@meridian.example",
                )
            } else {
                spec.sender.clone()
            };
            Email {
                id: spec.id.to_string(),
                thread: format!("T{:03}", index + 1),
                date: instant(1 + index as u32),
                class: spec.class,
                flags: spec.flags.clone(),
                sender,
                to: spec.to.clone(),
                language: Language::En,
                style_slot: style_slot(),
                event_refs: spec.event_refs.clone(),
                value_refs: vec![],
                mentions: vec![],
                cc: vec![],
                reply_to: spec.reply_to.clone(),
                attachments: spec.attachments.clone(),
                method: spec.method,
                otp: spec.otp.clone(),
                evidence: None,
                dsn: None,
                notes: None,
            }
        })
        .collect();
    let threads: Vec<Thread> = emails
        .iter()
        .map(|email| Thread {
            id: email.thread.clone(),
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![email.id.clone()],
            structure: None,
        })
        .collect();

    let mut calibration_people = vec![
        person("P01", "Sarah Chen", "sarah@studio.example"),
        person("P02", "Devi Rao", "devi@studio.example"),
        person("P03", "IT Service Desk", "invoice.desk@freemail.example"),
    ];
    let mut other_bob = person("P05", "Bob Reyes", "bob.reyes@meridian.example");
    other_bob.collision_group = Some("bob-reyes".into());
    calibration_people.push(other_bob);

    World {
        meta: Meta {
            scenario_id: SCENARIO.into(),
            title: "header fixture".into(),
            seed: 7,
            span: Span {
                start: chrono::NaiveDate::from_ymd_opt(2025, 3, 1).unwrap(),
                end: chrono::NaiveDate::from_ymd_opt(2025, 3, 31).unwrap(),
            },
            calibration: anymatter_eval::schema::Calibration {
                automated_share: anymatter_eval::schema::Range { min: 0.0, max: 1.0 },
                top10_sender_share: anymatter_eval::schema::Range { min: 0.0, max: 1.0 },
                senders_appearing_once: anymatter_eval::schema::Range { min: 0.0, max: 1.0 },
                singleton_thread_share: anymatter_eval::schema::Range { min: 0.0, max: 1.0 },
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
            },
            taxonomy: vec![],
            flags: vec![],
            mail_provider: None,
        },
        cast: Cast {
            people: calibration_people,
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
                    "Ledgerly",
                    "ledgerly.example",
                    &["no-reply@ledgerly.example"],
                ),
                org(
                    "O03",
                    "Fieldnotes Weekly",
                    "fieldnotes.example",
                    &["news@fieldnotes.example"],
                ),
                org(
                    "O04",
                    "Studio Team List",
                    "lists.example",
                    &["team@lists.example"],
                ),
            ],
        },
        personas: vec![],
        timeline: Timeline {
            events: vec![Event {
                id: "EV01".into(),
                date: chrono::NaiveDate::from_ymd_opt(2025, 3, 20).unwrap(),
                description: "Portfolio review".into(),
                key: None,
                local_start: None,
                local_end: None,
                zone: None,
            }],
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
                people: vec!["P02".into(), "P05".into()],
            }],
        },
    }
}

fn table_bodies() -> BTreeMap<String, FrozenBody> {
    table_world()
        .emails
        .iter()
        .map(|email| {
            (
                email.id.clone(),
                FrozenBody {
                    subject: format!("subject of {}", email.id),
                    body: format!("Body text of {}.\nSecond sentence here.", email.id),
                    signature: None,
                },
            )
        })
        .collect()
}

fn table_corpus() -> format::EmittedCorpus {
    let world = table_world();
    emit(&EmissionInputs {
        world: &world,
        bodies: table_bodies(),
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .expect("fixture table emits")
}

fn by_id(corpus: &format::EmittedCorpus) -> BTreeMap<String, &format::EmittedMessage> {
    corpus
        .messages
        .iter()
        .map(|m| (m.email_id.clone(), m))
        .collect()
}

fn header_block(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .split("\n\n")
        .next()
        .unwrap()
        .to_string()
}

fn header_names(bytes: &[u8]) -> BTreeSet<String> {
    let block = header_block(bytes);
    block
        .split('\n')
        .filter(|line| !line.starts_with(' ') && !line.starts_with('\t'))
        .filter_map(|line| line.split_once(':').map(|(name, _)| name.to_string()))
        .collect()
}

fn unfolded_header(bytes: &[u8], name: &str) -> Option<String> {
    common::unfolded_headers(bytes, name).into_iter().next()
}

#[test]
fn personal_mail_carries_no_matrix_headers() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let names = header_names(&by_id["E01"].bytes);
    for absent in [
        "List-Id",
        "List-Unsubscribe",
        "List-Unsubscribe-Post",
        "Precedence",
        "Auto-Submitted",
        "X-Mailman-Version",
        "X-BeenThere",
    ] {
        assert!(
            !names.contains(absent),
            "E01 must not carry {absent}: {names:?}"
        );
    }
    // The receiver trace layer wraps every inbound message.
    for present in [
        "Return-Path",
        "Delivered-To",
        "Received",
        "Authentication-Results",
    ] {
        assert!(
            names.contains(present),
            "E01 must carry {present}: {names:?}"
        );
    }
    assert_eq!(by_id["E01"].subject, "subject of E01");
}

#[test]
fn human_list_post_gets_mailman_family_headers() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let bytes = &by_id["E02"].bytes;
    assert_eq!(
        unfolded_header(bytes, "List-Id").as_deref(),
        Some("<team.lists.example>")
    );
    let unsub = unfolded_header(bytes, "List-Unsubscribe").unwrap();
    // Real Mailman never emits the RFC 8058 pair: the human list's
    // entry is mail-only.
    assert_eq!(
        unsub, "<mailto:team-unsubscribe@lists.example>",
        "Mailman entry is mail-only: {unsub}"
    );
    assert_eq!(
        unfolded_header(bytes, "List-Unsubscribe-Post"),
        None,
        "no One-Click on a Mailman list"
    );
    assert_eq!(
        unfolded_header(bytes, "Precedence").as_deref(),
        Some("list")
    );
    let version = unfolded_header(bytes, "X-Mailman-Version").unwrap();
    let been_there = unfolded_header(bytes, "X-BeenThere");
    if version.starts_with("2.") {
        assert_eq!(
            been_there.as_deref(),
            Some("team@lists.example"),
            "Mailman 2 era keeps X-BeenThere"
        );
    } else {
        assert_eq!(been_there, None, "Mailman 3 era drops X-BeenThere");
    }
    assert_eq!(
        unfolded_header(bytes, "Auto-Submitted"),
        None,
        "a human post is not auto-submitted"
    );
}

#[test]
fn esp_newsletter_vs_plain_newsletter_headers() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let flagged = &by_id["E03"].bytes;
    assert_eq!(
        unfolded_header(flagged, "List-Id").as_deref(),
        Some("<announce.fieldnotes.example>")
    );
    assert_eq!(
        unfolded_header(flagged, "Precedence").as_deref(),
        Some("bulk")
    );
    assert_eq!(
        unfolded_header(flagged, "List-Unsubscribe-Post").as_deref(),
        Some("List-Unsubscribe=One-Click")
    );
    let unflagged = &by_id["E04"].bytes;
    assert_eq!(unfolded_header(unflagged, "List-Id"), None);
    assert_eq!(
        unfolded_header(unflagged, "Precedence").as_deref(),
        Some("bulk")
    );
    let ar = unfolded_header(unflagged, "Authentication-Results").unwrap();
    assert!(
        ar.starts_with("mx.northmail.example;"),
        "receiver A-R on plain newsletters too: {ar}"
    );
}

#[test]
fn esp_receipt_mints_both_newsletter_and_transactional_headers() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let bytes = &by_id["E05"].bytes;
    assert_eq!(
        unfolded_header(bytes, "Auto-Submitted").as_deref(),
        Some("auto-generated")
    );
    assert_eq!(
        unfolded_header(bytes, "List-Id").as_deref(),
        Some("<announce.meridian.example>")
    );
    assert_eq!(
        unfolded_header(bytes, "List-Unsubscribe-Post").as_deref(),
        Some("List-Unsubscribe=One-Click")
    );
    assert_eq!(
        unfolded_header(bytes, "Precedence").as_deref(),
        Some("bulk")
    );
    let ar = unfolded_header(bytes, "Authentication-Results").unwrap();
    assert!(
        ar.contains("dkim=pass") && ar.contains("dmarc=pass"),
        "{ar}"
    );
    let return_path = unfolded_header(bytes, "Return-Path").unwrap();
    let rp_domain = return_path
        .trim_start_matches('<')
        .trim_end_matches('>')
        .rsplit('@')
        .next()
        .unwrap();
    assert_ne!(
        rp_domain, "meridian.example",
        "envelope split: {return_path}"
    );
    assert_eq!(
        unfolded_header(bytes, "DKIM-Signature"),
        None,
        "locked decision: no DKIM-Signature headers ever"
    );
    assert!(
        String::from_utf8_lossy(bytes).contains("Content-Type: text/plain"),
        "no attachments: stays single-part"
    );
}

#[test]
fn non_esp_transactional_gets_only_auto_submitted() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let names = header_names(&by_id["E06"].bytes);
    assert!(names.contains("Auto-Submitted"));
    for absent in [
        "List-Id",
        "List-Unsubscribe",
        "Precedence",
        "X-Mailman-Version",
    ] {
        assert!(
            !names.contains(absent),
            "E06 must not carry {absent}: {names:?}"
        );
    }
}

#[test]
fn otp_subject_placement_guarantees_the_minted_code() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let code = mint_otp(SCENARIO, "E07", OtpFormat::Digits6);
    assert!(
        otp_code_present(&by_id["E07"].subject, &code, OtpFormat::Digits6),
        "subject {:?} must embed {code}",
        by_id["E07"].subject
    );
    assert_eq!(
        unfolded_header(&by_id["E07"].bytes, "Auto-Submitted").as_deref(),
        Some("auto-generated")
    );
}

#[test]
fn otp_body_injection_fires_when_the_body_lost_the_code() {
    let world = table_world();
    let mut bodies = table_bodies();
    bodies.insert(
        "E07".to_string(),
        FrozenBody {
            subject: "Your code".into(),
            body: "No code in this body at all.".into(),
            signature: None,
        },
    );
    // Re-shape E07 to body placement directly in the spec world.
    let mut world = world;
    for email in &mut world.emails {
        if email.id == "E07" {
            email.otp = Some(OtpShape {
                format: OtpFormat::Digits6,
                placement: OtpPlacement::Body,
            });
        }
    }
    let corpus = emit(&EmissionInputs {
        world: &world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .unwrap();
    let by_id = by_id(&corpus);
    let code = mint_otp(SCENARIO, "E07", OtpFormat::Digits6);
    assert!(
        otp_code_present(&by_id["E07"].body, &code, OtpFormat::Digits6),
        "injected body must carry {code}: {:?}",
        by_id["E07"].body
    );
    assert_eq!(by_id["E07"].subject, "Your code");
}

#[test]
fn spam_outcome_is_deterministic_fail_or_absent() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    for id in ["E09", "E16"] {
        let bytes = &by_id[id].bytes;
        // The receiver line is the only A-R: it stamps the phish
        // family with fail verdicts; no origin-side line exists.
        let ars = common::unfolded_headers(bytes, "Authentication-Results");
        assert_eq!(ars.len(), 1, "{id}: {}", ars[0]);
        let ar = &ars[0];
        assert!(ar.contains("mx.northmail.example"), "{id}: {ar}");
        for method in ["spf=fail", "dkim=fail", "dmarc=fail"] {
            assert!(ar.contains(method), "{id} misses {method}: {ar}");
        }
        assert!(
            !ar.starts_with("freemail.example;"),
            "{id} no origin-side authservid: {ar}"
        );
        assert_eq!(
            unfolded_header(bytes, "Auto-Submitted"),
            None,
            "person-sent spam is not auto-submitted"
        );
    }
}

#[test]
fn phishing_reply_to_divergence_and_suspicious_zip_survive() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let bytes = &by_id["E16"].bytes;
    let reply_to = unfolded_header(bytes, "Reply-To").unwrap();
    assert!(reply_to.contains("billing.questions@freemail.example"));
    let text = String::from_utf8_lossy(bytes);
    assert!(text.contains("multipart/mixed"));
    assert!(text.contains("application/zip"));
    assert!(
        text.contains("filename=\"invoice_48291.zip\""),
        "suspicious filename stays verbatim"
    );
}

#[test]
fn ooo_autoreply_prefixes_subject_and_auto_replies() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let bytes = &by_id["E10"].bytes;
    assert_eq!(
        unfolded_header(bytes, "Auto-Submitted").as_deref(),
        Some("auto-replied")
    );
    assert_eq!(by_id["E10"].subject, "Auto: subject of E10");
}

#[test]
fn dsn_wrapper_replaces_identity_and_builds_a_report() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let bytes = &by_id["E11"].bytes;
    let text = String::from_utf8_lossy(bytes);
    assert!(text.contains("From: mailer-daemon@meridian.example\n"));
    assert_eq!(by_id["E11"].subject, "Undelivered Mail Returned to Sender");
    assert_eq!(
        unfolded_header(bytes, "Auto-Submitted").as_deref(),
        Some("auto-replied"),
        "RFC 3834 §5.2: DSNs are auto-replied, not auto-generated"
    );
    assert_eq!(unfolded_header(bytes, "Return-Path").as_deref(), Some("<>"));
    assert!(text.contains("multipart/report"));
    assert!(text.contains("report-type=\"delivery-status\""));
    assert!(text.contains("Reporting-MTA: dns; meridian.example"));
    assert!(text.contains("Final-Recipient: rfc822; sarah@studio.example"));
    assert!(text.contains("Action: failed"));
    assert!(text.contains("Status: 5.1.1"));
    assert!(text.contains("Diagnostic-Code: smtp; 550 5.1.1"));
    assert!(text.contains("Content-Type: message/rfc822"));
    let parsed = MessageParser::default().parse(bytes).expect("DSN parses");
    let inner = parsed
        .attachments()
        .find(|part| part.is_message())
        .and_then(|part| part.message())
        .expect("embedded rfc822 parses");
    assert_eq!(inner.subject(), Some("subject of E03"));
    assert_eq!(
        inner.header_raw("List-Id").map(str::trim),
        Some("<announce.fieldnotes.example>"),
        "the wrapped list newsletter's List-Id survives inside"
    );
    let delivery = parsed
        .attachments()
        .find(|part| part.is_content_type("message", "delivery-status"))
        .expect("delivery-status part");
    assert!(String::from_utf8_lossy(delivery.contents()).contains("Status: 5.1.1"));
}

#[test]
fn plain_automated_confirm_is_auto_generated() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    assert_eq!(
        unfolded_header(&by_id["E12"].bytes, "Auto-Submitted").as_deref(),
        Some("auto-generated")
    );
    assert_eq!(
        unfolded_header(&by_id["E12"].bytes, "Return-Path").as_deref(),
        Some("<no-reply@ledgerly.example>"),
        "the receiver records the envelope of direct-send machine mail"
    );
}

#[test]
fn calendar_request_and_cancel_share_uid_with_sequence_bump() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let request = String::from_utf8_lossy(&by_id["E13"].bytes).to_string();
    let cancel = String::from_utf8_lossy(&by_id["E14"].bytes).to_string();
    for text in [&request, &cancel] {
        assert!(text.contains("multipart/alternative"));
        assert!(text.contains("BEGIN:VCALENDAR"));
        assert!(text.contains("VERSION:2.0"));
        assert!(
            text.contains("PRODID:-//") && !text.contains("AnyMatter"),
            "PRODID comes from the fictional vendor pool"
        );
        assert!(text.contains("ORGANIZER:mailto:devi@studio.example"));
        assert!(text.contains("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:sarah@studio.example"));
        assert!(text.contains("DTSTAMP:2025"));
        assert!(text.contains("END:VEVENT\nEND:VCALENDAR"));
        // The 75-octet fold applies to the calendar body, not the
        // envelope's Received/A-R headers around it.
        let calendar_at = text.find("BEGIN:VCALENDAR").expect("calendar body");
        for line in text[calendar_at..].split('\n') {
            assert!(line.len() <= 75, "ical line folded at 75 octets: {line:?}");
        }
        let dtstart = text
            .lines()
            .find(|l| l.starts_with("DTSTART:"))
            .expect("DTSTART present");
        assert!(dtstart.ends_with('Z'), "UTC Z form only: {dtstart}");
        let dtend = text
            .lines()
            .find(|l| l.starts_with("DTEND:"))
            .expect("DTEND");
        assert!(dtend.ends_with('Z'), "UTC Z form only: {dtend}");
    }
    assert!(request.contains("method=REQUEST"));
    assert!(request.contains("METHOD:REQUEST"));
    assert!(request.contains("SEQUENCE:0"));
    assert!(request.contains("STATUS:CONFIRMED"));
    assert!(cancel.contains("method=CANCEL"));
    assert!(cancel.contains("METHOD:CANCEL"));
    assert!(cancel.contains("SEQUENCE:1"));
    assert!(cancel.contains("STATUS:CANCELLED"));
    let uid_of = |text: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix("UID:"))
            .unwrap()
            .to_string()
    };
    assert_eq!(uid_of(&request), uid_of(&cancel), "same event, same UID");
    assert!(uid_of(&request).starts_with("ev01.header-fixture@"));
}

#[test]
fn calendar_method_param_matches_method_property() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    for (id, method) in [("E13", "REQUEST"), ("E14", "CANCEL")] {
        let parsed = MessageParser::default()
            .parse(&by_id[id].bytes)
            .expect("parses");
        let calendar = parsed
            .attachments()
            .find(|part| part.is_content_type("text", "calendar"))
            .expect("calendar part");
        assert_eq!(
            calendar
                .content_type()
                .and_then(|ct| ct.attribute("method")),
            Some(method),
            "Content-Type method param"
        );
        let body = String::from_utf8_lossy(calendar.contents());
        assert!(body.contains(&format!("METHOD:{method}")), "{body}");
    }
}

#[test]
fn attachments_build_mixed_with_deterministic_payload() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let bytes = &by_id["E15"].bytes;
    let text = String::from_utf8_lossy(bytes);
    assert!(text.contains("multipart/mixed"));
    assert!(text.contains("Content-Type: text/plain"));
    assert!(text.contains("name=\"ledgerly-receipt-2025-03.pdf\""));
    assert!(text.contains("filename=\"ledgerly-receipt-2025-03.pdf\""));
    assert!(text.contains("Content-Transfer-Encoding: base64"));
    let parsed = MessageParser::default().parse(bytes).unwrap();
    let attachment = parsed.attachment(0).expect("attachment present");
    assert_eq!(attachment.contents().len(), 2 * 1024);
}

#[test]
fn calendar_with_attachments_composes_alternative_inside_mixed() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let text = String::from_utf8_lossy(&by_id["E17"].bytes);
    assert!(text.contains("multipart/mixed"));
    let alternative_at = text.find("multipart/alternative").expect("alternative");
    let calendar_at = text.find("text/calendar").expect("calendar");
    let attachment_at = text.find("name=\"agenda.pdf\"").expect("attachment");
    assert!(alternative_at < calendar_at);
    assert!(calendar_at < attachment_at);
}

#[test]
fn collision_single_lacks_machine_headers() {
    let corpus = table_corpus();
    let by_id = by_id(&corpus);
    let names = header_names(&by_id["E18"].bytes);
    for absent in ["List-Id", "Auto-Submitted", "Precedence"] {
        assert!(
            !names.contains(absent),
            "E18 must not carry {absent}: {names:?}"
        );
    }
    assert_eq!(by_id["E18"].subject, "subject of E18");
}

#[test]
fn plan_shapes_and_envelopes_match_email_truth() {
    let world = table_world();
    for email in &world.emails {
        let plan = plan_for(&world, email);
        let expected_shape = match email.id.as_str() {
            "E11" => BodyShape::DsnReport {
                wrapped: "E03".into(),
            },
            "E13" | "E14" => BodyShape::Calendar(email.method.unwrap()),
            "E15" | "E16" => BodyShape::Attachments,
            "E17" => BodyShape::CalendarAndAttachments(email.method.unwrap()),
            _ => BodyShape::Plain,
        };
        assert_eq!(plan.shape, expected_shape, "{}", email.id);
        let expected_envelope = match email.id.as_str() {
            "E11" => {
                matches!(plan.envelope, Envelope::Daemon(ref a) if a == "mailer-daemon@meridian.example")
            }
            "E05" | "E08" => {
                matches!(plan.envelope, Envelope::Esp(ref a) if !a.ends_with("@meridian.example"))
            }
            _ => matches!(plan.envelope, Envelope::Sender),
        };
        assert!(
            expected_envelope,
            "{} envelope {:?}",
            email.id, plan.envelope
        );
        assert_eq!(
            is_dsn(email),
            email.id == "E11",
            "daemon detection keys on the sender local part"
        );
        assert_eq!(
            is_esp_mail(&world, email),
            matches!(email.id.as_str(), "E05" | "E08"),
            "{} esp detection (machine classes only; calendar stays direct)",
            email.id
        );
    }
}

#[test]
fn fixture_table_round_trips_and_holds_structure() {
    let corpus = table_corpus();
    let world = table_world();
    assert_eq!(corpus.messages.len(), 18);
    validate(&world, &corpus.messages).expect("table world decodes back to truth");
    format::validate_mbox_roundtrip(&corpus).expect("mbox layer");
    validate_structure(&world, &corpus.messages).expect("matrix structure holds");
    assert_eq!(table_corpus().mbox, corpus.mbox, "byte-deterministic");
    assert_eq!(
        table_corpus().sent_mbox,
        corpus.sent_mbox,
        "byte-deterministic"
    );
}

// ---- frozen world: the full 149-email matrix run ----

fn frozen_world() -> World {
    parse_world(&std::fs::read_to_string("scenarios/northlight-machine/world.yaml").unwrap())
        .unwrap()
}

fn frozen_corpus() -> format::EmittedCorpus {
    let world = frozen_world();
    let bodies = load_bodies_dir(Path::new("scenarios/northlight-machine/bodies")).unwrap();
    emit(&EmissionInputs {
        world: &world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .unwrap()
}

#[test]
fn frozen_world_holds_the_matrix_for_every_email() {
    let corpus = frozen_corpus();
    let world = frozen_world();
    assert_eq!(corpus.messages.len(), 175);
    validate(&world, &corpus.messages).expect("frozen round-trip");
    format::validate_mbox_roundtrip(&corpus).expect("frozen mbox");
    validate_structure(&world, &corpus.messages).expect("frozen structure");
    let sent = corpus
        .messages
        .iter()
        .filter(|m| m.mailbox == format::Mailbox::Sent)
        .count();
    assert_eq!(sent, 14, "the owner's fourteen sends split into sent.mbox");
    assert_eq!(
        frozen_corpus().mbox,
        corpus.mbox,
        "frozen emission is deterministic"
    );
    assert_eq!(
        frozen_corpus().sent_mbox,
        corpus.sent_mbox,
        "frozen sent emission is deterministic"
    );
}

#[test]
fn frozen_esp_receipt_and_phishing_stress_cases() {
    // Coverage names E025 (derive_coverage picks the first
    // transactional, which is the phishing invoice); the actual ESP
    // e-statement receipt is E038. Both sides of the split asserted.
    let corpus = frozen_corpus();
    let by_id = by_id(&corpus);
    let esp = &by_id["E038"].bytes;
    assert_eq!(
        unfolded_header(esp, "Auto-Submitted").as_deref(),
        Some("auto-generated")
    );
    assert_eq!(
        unfolded_header(esp, "List-Id").as_deref(),
        Some("<announce.meridianbank.example>")
    );
    assert_eq!(
        unfolded_header(esp, "List-Unsubscribe-Post").as_deref(),
        Some("List-Unsubscribe=One-Click")
    );
    let ar = unfolded_header(esp, "Authentication-Results").unwrap();
    assert!(ar.contains("dkim=pass") && ar.contains("dmarc=pass"));
    let rp = unfolded_header(esp, "Return-Path").unwrap();
    assert!(!rp.contains("@meridianbank.example>"), "ESP domain: {rp}");

    let phish = &by_id["E025"].bytes;
    assert!(unfolded_header(phish, "Reply-To")
        .unwrap()
        .contains("billing.questions@"));
    assert_eq!(unfolded_header(phish, "List-Id"), None);
    assert_eq!(unfolded_header(phish, "Auto-Submitted"), None);
    for id in ["E025", "E026", "E027"] {
        let bytes = &by_id[id].bytes;
        // The receiver stamps the phish family with fail verdicts;
        // no origin-side A-R line exists anywhere.
        let ar = unfolded_header(bytes, "Authentication-Results").unwrap();
        assert!(ar.contains("mx.northmail.example"), "{id}: {ar}");
        assert!(
            ar.contains("dkim=fail") && ar.contains("dmarc=fail"),
            "{id}: {ar}"
        );
        assert!(
            !ar.starts_with("freemail.example;"),
            "{id} no origin-side authservid: {ar}"
        );
        assert_eq!(
            common::unfolded_headers(bytes, "Authentication-Results").len(),
            1,
            "{id} carries exactly one A-R"
        );
    }
    assert!(unfolded_header(&by_id["E026"].bytes, "Reply-To").is_some());
    assert_eq!(unfolded_header(&by_id["E027"].bytes, "Reply-To"), None);
}

#[test]
fn frozen_human_list_post_and_ooo_stress_cases() {
    let corpus = frozen_corpus();
    let by_id = by_id(&corpus);
    let post = &by_id["E024"].bytes;
    assert_eq!(
        unfolded_header(post, "List-Id").as_deref(),
        Some("<list.designmtl.example>")
    );
    assert_eq!(
        unfolded_header(post, "List-Unsubscribe").as_deref(),
        Some("<mailto:list-unsubscribe@designmtl.example>"),
        "Mailman entry is mail-only"
    );
    assert_eq!(unfolded_header(post, "List-Unsubscribe-Post"), None);
    assert_eq!(unfolded_header(post, "Precedence").as_deref(), Some("list"));
    assert!(unfolded_header(post, "X-Mailman-Version").is_some());
    assert_eq!(unfolded_header(post, "Auto-Submitted"), None);

    for id in ["E082", "E083", "E084"] {
        let bytes = &by_id[id].bytes;
        assert_eq!(
            unfolded_header(bytes, "Auto-Submitted").as_deref(),
            Some("auto-replied"),
            "{id} OOO"
        );
        assert!(
            by_id[id].subject.starts_with("Auto: "),
            "{id} subject {:?}",
            by_id[id].subject
        );
    }
}

#[test]
fn frozen_divergent_verbs_trio() {
    let corpus = frozen_corpus();
    let by_id = by_id(&corpus);
    let receipt = &by_id["E086"].bytes;
    assert_eq!(
        unfolded_header(receipt, "Auto-Submitted").as_deref(),
        Some("auto-generated")
    );
    assert!(unfolded_header(receipt, "List-Id").is_some());
    let notice = &by_id["E087"].bytes;
    assert_eq!(
        unfolded_header(notice, "Auto-Submitted").as_deref(),
        Some("auto-generated")
    );
    assert_eq!(unfolded_header(notice, "List-Id"), None);
    let digest = &by_id["E088"].bytes;
    assert_eq!(unfolded_header(digest, "Auto-Submitted"), None);
    assert!(unfolded_header(digest, "List-Id").is_some());
    assert_eq!(
        unfolded_header(digest, "Precedence").as_deref(),
        Some("bulk")
    );
    for id in ["E086", "E087", "E088"] {
        let rp = unfolded_header(&by_id[id].bytes, "Return-Path").unwrap();
        assert!(
            !rp.contains("@meridianbank.example>"),
            "{id} ESP split: {rp}"
        );
    }
}

#[test]
fn frozen_dsn_wrappers_embed_the_bounced_original() {
    let corpus = frozen_corpus();
    let by_id = by_id(&corpus);
    let world = frozen_world();
    let owner_id = world.cast.people.first().unwrap().id.clone();
    let owner_address = world
        .cast
        .people
        .iter()
        .find(|p| p.id == owner_id)
        .unwrap()
        .addresses[0]
        .clone();
    for id in ["E045", "E046", "E047"] {
        let bytes = &by_id[id].bytes;
        let text = String::from_utf8_lossy(bytes);
        assert!(
            text.contains("From: mailer-daemon@meridianbank.example\n"),
            "{id}"
        );
        assert_eq!(
            unfolded_header(bytes, "Auto-Submitted").as_deref(),
            Some("auto-replied")
        );
        assert_eq!(unfolded_header(bytes, "Return-Path").as_deref(), Some("<>"));
        assert!(text.contains("multipart/report"), "{id}");
        assert!(
            text.contains("Reporting-MTA: dns; meridianbank.example"),
            "{id}"
        );
        let email = world.emails.iter().find(|e| e.id == id).unwrap();
        let facts = email.dsn.as_ref().unwrap();
        let wrapped = world
            .emails
            .iter()
            .find(|e| e.id == facts.wrapped_sent)
            .unwrap();
        assert_eq!(
            wrapped.sender.person.as_deref(),
            Some(owner_id.as_str()),
            "{id} wraps the owner-sent message"
        );
        assert!(
            wrapped.date < email.date,
            "{id} bounces after the wrapped send"
        );
        assert_ne!(
            facts.final_recipient, owner_address,
            "{id} failed party is external"
        );
        assert!(
            text.contains(&format!(
                "Final-Recipient: rfc822; {}",
                facts.final_recipient
            )),
            "{id} Final-Recipient mirrors the facts"
        );
        assert!(
            text.contains(&format!("Status: {}", facts.status_code)),
            "{id} Status mirrors the facts"
        );
        let parsed = MessageParser::default().parse(bytes).expect("{id} parses");
        let inner = parsed
            .attachments()
            .find(|part| part.is_message())
            .and_then(|part| part.message())
            .expect("embedded rfc822 parses");
        assert_eq!(
            inner.subject(),
            Some(by_id[&facts.wrapped_sent].subject.as_str()),
            "{id} embeds the wrapped send's subject"
        );
        let inner_from = match inner.from() {
            Some(mail_parser::Address::List(list)) => list.first().and_then(|a| a.address.clone()),
            _ => None,
        };
        assert_eq!(
            inner_from.as_deref(),
            Some(owner_address.as_str()),
            "{id} wrapped From is the owner"
        );
    }
}

#[test]
fn frozen_calendar_pairs_and_collision_negatives() {
    let corpus = frozen_corpus();
    let by_id = by_id(&corpus);
    let world = frozen_world();
    let requests: Vec<&str> = world
        .emails
        .iter()
        .filter(|e| e.method == Some(CalendarMethod::Request))
        .map(|e| e.id.as_str())
        .collect();
    let cancels: Vec<&str> = world
        .emails
        .iter()
        .filter(|e| e.method == Some(CalendarMethod::Cancel))
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(requests.len(), 7);
    assert_eq!(cancels.len(), 2);
    for id in &requests {
        let text = String::from_utf8_lossy(&by_id[*id].bytes);
        assert!(text.contains("METHOD:REQUEST"), "{id}");
        assert!(text.contains("SEQUENCE:0"), "{id}");
        assert!(text.contains("STATUS:CONFIRMED"), "{id}");
    }
    for id in &cancels {
        let text = String::from_utf8_lossy(&by_id[*id].bytes);
        assert!(text.contains("METHOD:CANCEL"), "{id}");
        assert!(text.contains("SEQUENCE:1"), "{id}");
        assert!(text.contains("STATUS:CANCELLED"), "{id}");
    }

    let collision_people: BTreeSet<String> = world
        .coverage
        .stress_cases
        .iter()
        .find_map(|case| match case {
            StressCase::SameNameCollision { people } => {
                Some(people.iter().cloned().collect::<BTreeSet<String>>())
            }
            _ => None,
        })
        .unwrap();
    for email in &world.emails {
        if email
            .sender
            .person
            .as_deref()
            .is_some_and(|person| collision_people.contains(person))
            && email.class == EmailClass::Personal
            && !email.flags.is_mailing_list
        {
            let names = header_names(&by_id[email.id.as_str()].bytes);
            assert!(
                !names.contains("List-Id") && !names.contains("Auto-Submitted"),
                "collision personal mail {} stays plain: {:?}",
                email.id,
                names
            );
        }
    }
}

#[test]
fn frozen_otp_codes_reach_their_placed_surface() {
    let corpus = frozen_corpus();
    let by_id = by_id(&corpus);
    let world = frozen_world();
    for email in &world.emails {
        let Some(shape) = &email.otp else { continue };
        let code = mint_otp("northlight-machine", &email.id, shape.format);
        let target = match shape.placement {
            OtpPlacement::Subject => by_id[email.id.as_str()].subject.as_str(),
            OtpPlacement::Body => by_id[email.id.as_str()].body.as_str(),
        };
        assert!(
            otp_code_present(target, &code, shape.format),
            "{} carries {code} bare in its {:?}",
            email.id,
            shape.placement
        );
    }
}

/// The corpus-wide Authentication-Results distribution: exactly one
/// receiver line per inbound message (155 of them — the 168-message
/// corpus minus the owner's 13 sends), zero origin-side lines, zero
/// freemail values. A second A-R anywhere would hand the reader a
/// perfect sender-class oracle.
#[test]
fn frozen_ar_distribution_is_one_receiver_line_per_inbound_message() {
    let corpus = frozen_corpus();
    let mut receiver_lines = 0;
    for message in &corpus.messages {
        let ars = common::unfolded_headers(&message.bytes, "Authentication-Results");
        if message.mailbox == format::Mailbox::Sent {
            assert!(ars.is_empty(), "{} sent copy carries A-R", message.email_id);
            continue;
        }
        assert_eq!(
            ars.len(),
            1,
            "{} carries one A-R: {ars:?}",
            message.email_id
        );
        assert!(
            ars[0].starts_with("mx.northmail.example;"),
            "{}: {}",
            message.email_id,
            ars[0]
        );
        assert!(
            !ars[0].starts_with("freemail.example;"),
            "no origin-side authservid: {}",
            ars[0]
        );
        receiver_lines += 1;
    }
    assert_eq!(receiver_lines, 161, "one receiver line per inbound message");
}
