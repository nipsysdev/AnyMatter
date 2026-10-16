mod common;

use anymatter_eval::format::{
    self, boundary, emit, load_bodies_dir, validate, validate_mbox_roundtrip, validate_structure,
    Address, BodyShape, EmissionInputs, EmitError, FrozenBody, Message, MultipartSubtype, Part,
    TransferEncoding,
};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{ThreadKind, World};
use mail_parser::{MessageParser, MimeHeaders};
use std::collections::BTreeMap;
use std::path::Path;

use common::mid_shape;

fn minimal_world() -> World {
    parse_world(include_str!("fixtures/minimal.yaml")).expect("minimal fixture parses")
}

fn fixture_bodies() -> BTreeMap<String, FrozenBody> {
    let mut bodies = BTreeMap::new();
    let mut add = |id: &str, subject: &str, body: String, signature: Option<&str>| {
        bodies.insert(
            id.to_string(),
            FrozenBody {
                subject: subject.to_string(),
                body,
                signature: signature.map(str::to_string),
            },
        );
    };
    add(
        "E001",
        "Wire follow-up",
        "Hi Marc,\n\nThe kickoff went well. Wire details follow.".to_string(),
        Some("Sarah"),
    );
    add(
        "E002",
        "Re: Re: Wire follow-up",
        "Sarah,\n\nConfirmed for the 27th.\n\nFrom the desk of Marc".to_string(),
        None,
    );
    add(
        "E003",
        "Palette variants",
        "Devi,\n\nCould you prep two palette variants?".to_string(),
        Some("Sarah"),
    );
    add(
        "E004",
        "Re: Palette variants",
        "On it — phone-typing this one.".to_string(),
        None,
    );
    add(
        "E005",
        "Quick take on the notes",
        "I can scaffold the preview today.".to_string(),
        None,
    );
    add(
        "E006",
        "Staging preview",
        "The staging preview is up.".to_string(),
        Some("Sarah"),
    );
    add(
        "E007",
        "Re: Staging preview",
        "Looks good from here.".to_string(),
        None,
    );
    add(
        "E008",
        "model wrote something",
        "Circling back on planning.".to_string(),
        Some("Sarah"),
    );
    add(
        "E009",
        "model wrote something else",
        "As discussed separately.".to_string(),
        None,
    );
    add(
        "E010",
        "Sujet français accentué",
        "Bonjour,\n\nVoici un message très accentué — pièce jointe bientôt.\n\nCafé au lait et crème glacée à reviewer: éàçùû.".to_string(),
        Some("Marc"),
    );
    add(
        "E011",
        "Your March statement is ready",
        format!("Your statement for March is attached.\n{}", "x".repeat(120)).to_string(),
        None,
    );
    add(
        "E012",
        "Fieldnotes Weekly #41",
        "This week in field notes.".to_string(),
        None,
    );
    add(
        "E013",
        "You were mentioned",
        "Sarah mentioned you.".to_string(),
        None,
    );
    add(
        "E014",
        "Invite: design review",
        "Please join the review.".to_string(),
        None,
    );
    add(
        "E015",
        "Out of office",
        "Away until Friday.".to_string(),
        None,
    );
    add(
        "E016",
        "URGENT verify your mailbox",
        "Your mailbox will be deleted.".to_string(),
        None,
    );
    add("E017", "Your code", "Code follows.".to_string(), None);
    add(
        "E018",
        "Weekly digest",
        "The week in banking.".to_string(),
        None,
    );
    add(
        "E019",
        "Undeliverable mail",
        "The message could not be delivered.".to_string(),
        None,
    );
    add(
        "E020",
        "List: staging refresh",
        "Deployed the refresh.".to_string(),
        None,
    );
    bodies
}

fn emit_fixture() -> format::EmittedCorpus {
    let world = minimal_world();
    let inputs = EmissionInputs {
        world: &world,
        bodies: fixture_bodies(),
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    };
    emit(&inputs).expect("fixture emission succeeds")
}

#[test]
fn minimal_world_emits_and_round_trips_completely() {
    let corpus = emit_fixture();
    let world = minimal_world();
    assert_eq!(corpus.messages.len(), 20);
    validate(&world, &corpus.messages).expect("every message round-trips");
    validate_mbox_roundtrip(&corpus).expect("mbox layer round-trips");
    let sent = corpus
        .messages
        .iter()
        .filter(|m| m.mailbox == format::Mailbox::Sent)
        .count();
    assert_eq!(sent, 4, "E001/E003/E006/E008 are the owner's sends");
}

#[test]
fn emission_is_byte_deterministic() {
    let first = emit_fixture();
    let second = emit_fixture();
    assert_eq!(first.mbox, second.mbox);
    assert_eq!(first.sent_mbox, second.sent_mbox);
}

#[test]
fn message_ids_carry_per_persona_fingerprints() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    // RHS always stays the sender domain (locked decision).
    assert!(by_id["E001"].message_id.ends_with("@northlight.studio>"));
    assert!(by_id["E011"].message_id.ends_with("@meridian.example>"));
    // The owner's four sends share one client fingerprint.
    let owner_lefts: Vec<&str> = ["E001", "E003", "E006", "E008"]
        .iter()
        .map(|id| by_id[*id].message_id.split('@').next().unwrap())
        .collect();
    let owner_shapes: std::collections::BTreeSet<&str> =
        owner_lefts.iter().map(|left| mid_shape(left)).collect();
    assert_eq!(owner_shapes.len(), 1, "one client per persona");
    // The corpus leaves the id monoculture behind.
    let shapes: std::collections::BTreeSet<&str> = corpus
        .messages
        .iter()
        .map(|m| mid_shape(m.message_id.split('@').next().unwrap()))
        .collect();
    assert!(shapes.len() >= 2, "id shapes: {shapes:?}");
    let distinct: std::collections::BTreeSet<&str> = corpus
        .messages
        .iter()
        .map(|m| m.message_id.as_str())
        .collect();
    assert_eq!(distinct.len(), corpus.messages.len(), "ids unique");
}

#[test]
fn threading_headers_match_the_truth_graph() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    let bytes: BTreeMap<&str, &[u8]> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m.bytes.as_slice()))
        .collect();

    let header = |id: &str, name: &str| -> Option<String> {
        let text = std::str::from_utf8(bytes[id]).unwrap();
        text.split("\n\n")
            .next()
            .unwrap()
            .split('\n')
            .find(|line| line.starts_with(&format!("{name}:")))
            .map(|line| line.split_once(": ").unwrap().1.to_string())
    };

    // In-Reply-To and References derive from the minted parent ids —
    // the threading mint is the single source both sides share.
    // Chain: E002 replies to root E001.
    assert_eq!(
        header("E002", "In-Reply-To").as_deref(),
        Some(by_id["E001"].message_id.as_str())
    );
    assert_eq!(
        header("E002", "References").as_deref(),
        Some(by_id["E001"].message_id.as_str())
    );

    // Fork: both children point at E005's twin E003 with References [E003].
    for id in ["E004", "E005"] {
        assert_eq!(
            header(id, "In-Reply-To").as_deref(),
            Some(by_id["E003"].message_id.as_str())
        );
        assert_eq!(
            header(id, "References").as_deref(),
            Some(by_id["E003"].message_id.as_str())
        );
    }

    // Broken: E007's edge is omit_references — nothing on the wire.
    assert_eq!(header("E007", "In-Reply-To"), None);
    assert_eq!(header("E007", "References"), None);

    // Roots, singletons, and both collision sides carry no threading.
    for id in ["E001", "E003", "E006", "E008", "E009", "E010", "E011"] {
        assert_eq!(header(id, "In-Reply-To"), None, "{id} root");
        assert_eq!(header(id, "References"), None, "{id} root");
    }
}

#[test]
fn subject_lines_follow_the_plan_on_the_wire() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    assert_eq!(by_id["E002"].subject, "Re: Wire follow-up");
    assert_eq!(
        by_id["E004"].subject, "Palette variants",
        "fork keeps the parent line"
    );
    assert_eq!(
        by_id["E005"].subject, "Palette variants",
        "fork discards its own subject"
    );
    assert_eq!(by_id["E007"].subject, "Re: Staging preview");
    assert_eq!(
        by_id["E008"].subject, "RE: Meeting",
        "collision pin verbatim"
    );
    assert_eq!(by_id["E009"].subject, "RE: Meeting");
}

#[test]
fn transfer_encodings_vary_and_respect_eligibility() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    let distinct: std::collections::BTreeSet<_> =
        corpus.messages.iter().map(|m| m.transfer).collect();
    assert!(
        distinct.len() >= 2,
        "more than one encoding across the corpus"
    );
    assert_ne!(
        by_id["E010"].transfer,
        TransferEncoding::SevenBit,
        "French body never 7bit"
    );
    // E010's exact encoding is hash-chosen; UTF-8 validity and 7bit
    // ineligibility are what is pinned.
    let _ = std::str::from_utf8(&by_id["E010"].bytes).unwrap();
}

#[test]
fn signature_composition_uses_the_standard_delimiter() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    assert_eq!(
        by_id["E001"].body,
        "Hi Marc,\n\nThe kickoff went well. Wire details follow.\n-- \nSarah"
    );
    assert_eq!(
        by_id["E002"].body,
        "Sarah,\n\nConfirmed for the 27th.\n\nFrom the desk of Marc"
    );
}

#[test]
fn missing_body_is_an_error_naming_the_email() {
    let world = minimal_world();
    let inputs = EmissionInputs {
        world: &world,
        bodies: BTreeMap::new(),
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    };
    match emit(&inputs) {
        Err(EmitError::MissingBody(id)) => assert_eq!(id, "E001"),
        other => panic!("expected MissingBody(E001), got {other:?}"),
    }
}

#[test]
fn envelope_sender_override_reaches_the_from_line() {
    let world = minimal_world();
    let mut envelope_senders = BTreeMap::new();
    envelope_senders.insert("E002".to_string(), "bounce@halcyon.example".to_string());
    let inputs = EmissionInputs {
        world: &world,
        bodies: fixture_bodies(),
        envelope_senders,
        shape_overrides: BTreeMap::new(),
    };
    let corpus = emit(&inputs).expect("emits");
    let read = format::read_mboxrd(&corpus.mbox).unwrap();
    // E002's sender is not the owner, so the override rides the
    // archive mbox — as the archive's first message now that the
    // owner's own first send (E001) opens sent.mbox instead.
    assert!(corpus.mbox.starts_with(b"From bounce@halcyon.example "));
    assert!(corpus
        .sent_mbox
        .starts_with(b"From sarah@northlight.studio "));
    assert!(read
        .iter()
        .any(|m| m.envelope_sender == "bounce@halcyon.example"));
}

#[test]
fn frozen_body_json_parses_runner_files_and_bare_envelopes() {
    let wrapped =
        r#"{"envelope": {"subject": "s", "body": "b", "signature": null}, "attempts": 4}"#;
    assert_eq!(
        FrozenBody::from_json(wrapped).unwrap(),
        FrozenBody {
            subject: "s".into(),
            body: "b".into(),
            signature: None
        }
    );
    let bare = r#"{"subject": "s", "body": "b", "signature": "sig"}"#;
    assert_eq!(
        FrozenBody::from_json(bare).unwrap().signature.as_deref(),
        Some("sig")
    );
    assert!(FrozenBody::from_json("{}").is_err());
}

#[test]
fn frozen_northlight_machine_round_trips_end_to_end() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml"))
        .expect("frozen world parses");
    let bodies =
        load_bodies_dir(Path::new("scenarios/northlight-machine/bodies")).expect("bodies load");
    assert_eq!(bodies.len(), 175, "index.json excluded from the body map");
    let inputs = EmissionInputs {
        world: &world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    };
    let corpus = emit(&inputs).expect("frozen scenario emits");
    assert_eq!(corpus.messages.len(), 175);

    let failures = validate(&world, &corpus.messages).err().unwrap_or_default();
    assert!(
        failures.is_empty(),
        "round-trip failures: {:#?}",
        failures.iter().take(5).collect::<Vec<_>>()
    );
    validate_mbox_roundtrip(&corpus).expect("mbox layer round-trips");

    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    assert_eq!(
        by_id["E002"].subject, "Re: Rebrand files deadline check",
        "stacked model prefixes collapse"
    );
    assert_eq!(
        by_id["E006"].subject, "Logo direction feedback",
        "fork keeps the parent line"
    );
    assert_eq!(
        by_id["E005"].subject, by_id["E006"].subject,
        "fork child matches its parent exactly"
    );

    let broken: Vec<&str> = world
        .threads
        .iter()
        .flat_map(|thread| {
            let broken_children = thread
                .structure
                .iter()
                .flatten()
                .filter(|edge| edge.omit_references)
                .map(|edge| edge.email.as_str())
                .collect::<Vec<_>>();
            broken_children
                .into_iter()
                .filter(|_| matches!(thread.kind, ThreadKind::Broken))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        !broken.is_empty(),
        "the frozen world has a broken-thread email"
    );
    for email_id in broken {
        let text = std::str::from_utf8(&by_id[email_id].bytes).unwrap();
        let header_block = text.split("\n\n").next().unwrap();
        assert!(
            !header_block.contains("References:") && !header_block.contains("In-Reply-To:"),
            "{email_id} (omit_references) carries no threading headers"
        );
    }

    let collision_subjects: Vec<&str> = world
        .threads
        .iter()
        .filter(|t| t.kind == ThreadKind::SubjectCollision)
        .filter_map(|t| t.subject_pinned.as_deref())
        .collect();
    assert_eq!(collision_subjects, ["Menu update"; 2]);
    for (id, message) in by_id.iter() {
        if world
            .threads
            .iter()
            .any(|t| t.kind == ThreadKind::SubjectCollision && t.emails.contains(&id.to_string()))
        {
            assert_eq!(message.subject, "Menu update");
        }
    }

    let non_ascii_subjects = corpus
        .messages
        .iter()
        .filter(|m| !m.subject.is_ascii())
        .count();
    // Corpus v2 recalibrated this floor: real-mail subject shapes
    // (style-guide-realism §1 — mean ~4.8 words, throwaway short
    // forms) produce fewer accented French subjects than v1's long
    // descriptive lines did; natural accent-free French subjects
    // ("livraison samedi") cannot be forced without de-realizing the
    // corpus. Eight keeps the encoded-word path exercised with
    // regen margin while respecting the measured subject style.
    assert!(
        non_ascii_subjects >= 8,
        "encoded-word coverage: {non_ascii_subjects}"
    );
    let encodings: std::collections::BTreeSet<_> =
        corpus.messages.iter().map(|m| m.transfer).collect();
    assert_eq!(encodings.len(), 3, "all transfer encodings exercised");
}

#[test]
fn minimal_fixture_holds_matrix_structure() {
    let corpus = emit_fixture();
    let world = minimal_world();
    validate_structure(&world, &corpus.messages).expect("minimal matrix structure holds");
}

#[test]
fn minimal_dsn_report_anatomy_through_mail_parser() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    let bytes = &by_id["E019"].bytes;
    let parsed = MessageParser::default().parse(bytes).expect("DSN parses");

    // message/delivery-status is NOT nested-parsed: assert on the raw
    // part bytes.
    let delivery = parsed
        .attachments()
        .find(|part| part.is_content_type("message", "delivery-status"))
        .expect("delivery-status part present");
    let status = String::from_utf8_lossy(delivery.contents());
    assert!(status.contains("Reporting-MTA: dns; meridian.example"));
    assert!(status.contains("Action: failed"));
    assert!(status.contains("Status: 5.1.1"));
    assert!(status.contains("Diagnostic-Code: smtp; 550 5.1.1"));

    // the message/rfc822 inner IS parsed via .message(): the wrapped
    // Fieldnotes newsletter keeps its identity and its List-Id inside.
    let inner_part = parsed
        .attachments()
        .find(|part| part.is_message())
        .expect("rfc822 part present");
    let inner = inner_part.message().expect("inner parses");
    assert_eq!(inner.subject(), Some(by_id["E012"].subject.as_str()));
    let inner_from = match inner.from() {
        Some(mail_parser::Address::List(list)) => list.first().and_then(|a| a.address.clone()),
        _ => None,
    };
    assert_eq!(inner_from.as_deref(), Some("hello@fieldnotes.example"));
    assert_eq!(
        inner.header_raw("List-Id").map(str::trim),
        Some("<announce.fieldnotes.example>"),
        "the wrapped newsletter's List-Id survives inside"
    );

    let text = String::from_utf8_lossy(bytes);
    assert!(text.contains("From: mailer-daemon@meridian.example\n"));
    assert_eq!(by_id["E019"].subject, "Undelivered Mail Returned to Sender");
    assert!(text.contains("Auto-Submitted: auto-replied"));
    let read = format::read_mboxrd(&corpus.mbox).unwrap();
    let dsn_entry = read
        .iter()
        .find(|m| m.envelope_sender.contains("mailer-daemon"))
        .expect("DSN From_ envelope line");
    assert_eq!(
        dsn_entry.envelope_sender, "mailer-daemon@meridian.example",
        "the envelope carries the world's daemon address verbatim"
    );
}

#[test]
fn minimal_calendar_part_matches_method_property() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    let parsed = MessageParser::default()
        .parse(&by_id["E014"].bytes)
        .expect("invite parses");
    let calendar = parsed
        .attachments()
        .find(|part| part.is_content_type("text", "calendar"))
        .expect("calendar part present");
    assert_eq!(
        calendar
            .content_type()
            .and_then(|ct| ct.attribute("method")),
        Some("REQUEST")
    );
    let body = String::from_utf8_lossy(calendar.contents());
    assert!(body.contains("METHOD:REQUEST"));
    assert!(body.contains("BEGIN:VEVENT"));
    assert!(body.contains("STATUS:CONFIRMED"));
    for line in body.split('\n') {
        assert!(line.len() <= 75, "folded at 75 octets: {line:?}");
    }
    // text/plain remains the decoded body (body_text(0) equality is
    // already pinned by validate()).
    assert_eq!(
        parsed.body_text(0).as_deref(),
        Some(by_id["E014"].body.as_str())
    );
}

#[test]
fn minimal_esp_split_and_authentication_results() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();

    let esp = MessageParser::default()
        .parse(&by_id["E011"].bytes)
        .expect("ESP receipt parses");
    let from_domain = match esp.from() {
        Some(mail_parser::Address::List(list)) => list
            .first()
            .and_then(|a| a.address.as_deref())
            .and_then(|a| a.rsplit_once('@').map(|(_, d)| d.to_string())),
        _ => None,
    }
    .unwrap();
    let return_path = esp
        .header_raw("Return-Path")
        .map(str::trim)
        .expect("ESP mail carries Return-Path");
    let rp_domain = return_path
        .trim_start_matches('<')
        .trim_end_matches('>')
        .rsplit_once('@')
        .map(|(_, d)| d.to_string())
        .unwrap();
    assert_eq!(from_domain, "meridian.example");
    assert_ne!(
        rp_domain, from_domain,
        "ESP stress mail splits envelope from From"
    );
    let ar = esp
        .header_raw("Authentication-Results")
        .map(str::trim)
        .expect("ESP mail carries A-R");
    assert!(
        ar.contains("dkim=pass") && ar.contains("dmarc=pass"),
        "{ar}"
    );
    assert!(
        esp.header_raw("DKIM-Signature").is_none(),
        "no DKIM-Signature ever"
    );

    // Every non-ESP, non-DSN mail keeps envelope == From domain.
    let world = minimal_world();
    for message in &corpus.messages {
        let email = world
            .emails
            .iter()
            .find(|e| e.id == message.email_id)
            .unwrap();
        if format::is_esp_mail(&world, email) || format::is_dsn(email) {
            continue;
        }
        let parsed = MessageParser::default()
            .parse(&message.bytes)
            .expect("parses");
        let from_domain = match parsed.from() {
            Some(mail_parser::Address::List(list)) => list
                .first()
                .and_then(|a| a.address.as_deref())
                .and_then(|a| a.rsplit_once('@').map(|(_, d)| d.to_string())),
            _ => None,
        };
        let return_path = parsed.header_raw("Return-Path").map(str::trim);
        if let (Some(from), Some(rp)) = (
            from_domain,
            return_path.map(|rp| {
                rp.trim_start_matches('<')
                    .trim_end_matches('>')
                    .rsplit_once('@')
                    .map(|(_, d)| d.to_string())
            }),
        ) {
            assert_eq!(
                from,
                rp.unwrap(),
                "{} envelope equals From",
                message.email_id
            );
        }
    }

    // The spam leg's A-R is deterministic fail-or-absent.
    let spam = MessageParser::default()
        .parse(&by_id["E016"].bytes)
        .expect("spam parses");
    if let Some(ar) = spam.header_raw("Authentication-Results").map(str::trim) {
        assert!(
            ar.contains("dkim=fail") && ar.contains("dmarc=fail"),
            "{ar}"
        );
    }
}

#[test]
fn minimal_mailman_list_entry_is_mail_only() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    let text = String::from_utf8_lossy(&by_id["E020"].bytes);
    assert!(
        !text.contains("List-Unsubscribe-Post"),
        "real Mailman never emits the RFC 8058 pair"
    );
    assert!(
        text.contains("List-Unsubscribe: <mailto:studio-team-unsubscribe@lists.example>"),
        "mail-only entry: {}",
        common::unfolded_headers(text.as_bytes(), "List-Unsubscribe").join(" ")
    );
    assert!(text.contains("List-Id: <studio-team.lists.example>"));
    assert!(text.contains("Precedence: list"));
    assert!(text.contains("X-Mailman-Version:"));
}

#[test]
fn minimal_ooo_and_otp_surface() {
    let corpus = emit_fixture();
    let by_id: BTreeMap<&str, &format::EmittedMessage> = corpus
        .messages
        .iter()
        .map(|m| (m.email_id.as_str(), m))
        .collect();
    let ooo = String::from_utf8_lossy(&by_id["E015"].bytes);
    assert!(ooo.contains("Auto-Submitted: auto-replied"));
    assert!(by_id["E015"].subject.starts_with("Auto: "));

    let code = format::mint_otp(
        "minimal-fixture",
        "E017",
        anymatter_eval::schema::OtpFormat::Digits6,
    );
    assert!(
        by_id["E017"].subject.contains(&code),
        "OTP code {code} embedded in subject {:?}",
        by_id["E017"].subject
    );
    let otp = String::from_utf8_lossy(&by_id["E017"].bytes);
    assert!(otp.contains("Auto-Submitted: auto-generated"));
}

#[test]
fn frozen_world_holds_matrix_structure_too() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml"))
        .expect("frozen world parses");
    let bodies =
        load_bodies_dir(Path::new("scenarios/northlight-machine/bodies")).expect("bodies load");
    let corpus = emit(&EmissionInputs {
        world: &world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: BTreeMap::new(),
    })
    .expect("frozen scenario emits");
    validate_structure(&world, &corpus.messages).expect("frozen matrix structure holds");
}

// ---- HTML part plumbing ----

/// Authored HTML source without a trailing LF (the no-trailing-LF
/// contract trims one at render time). Carries accents, entities, and
/// an attribute `=` so the quoted-printable path is exercised.
const HTML_SOURCE: &str = "<html>\n<body>\n<h1>Récap mensuel</h1>\n<p>Bonjour — voici le <b>café</b> du récap: 5 &lt; 10 &amp; plus.</p>\n<a href=\"https://example.test/x?a=1&b=2\">le lien</a>\n</body>\n</html>";

fn emit_with_shape(shape: BodyShape) -> format::EmittedCorpus {
    let world = minimal_world();
    let mut overrides = BTreeMap::new();
    overrides.insert("E001".to_string(), shape);
    emit(&EmissionInputs {
        world: &world,
        bodies: fixture_bodies(),
        envelope_senders: BTreeMap::new(),
        shape_overrides: overrides,
    })
    .expect("emits with the html shape override")
}

#[test]
fn html_alternative_round_trips_text_and_html() {
    let corpus = emit_with_shape(BodyShape::HtmlAlternative {
        html: HTML_SOURCE.to_string(),
        charset: anymatter_eval::schema::HtmlShapeCharset::Utf8,
    });
    let world = minimal_world();
    validate(&world, &corpus.messages).expect("html shapes round-trip");
    validate_structure(&world, &corpus.messages).expect("matrix structure holds");

    let message = corpus
        .messages
        .iter()
        .find(|m| m.email_id == "E001")
        .unwrap();
    assert!(matches!(&message.shape, BodyShape::HtmlAlternative { .. }));
    let text = String::from_utf8_lossy(&message.bytes);
    assert!(text.contains("Content-Type: multipart/alternative; boundary=\"----=_Part_"));
    assert!(text.contains("Content-Type: text/html; charset=utf-8"));
    assert!(text.contains("Content-Transfer-Encoding: quoted-printable"));
    assert!(text.contains("=C3=A9"), "accents are QP-escaped: {text}");

    let parsed = MessageParser::default()
        .parse(&message.bytes)
        .expect("alternative parses");
    assert_eq!(
        parsed.body_text(0).as_deref(),
        Some(message.body.as_str()),
        "the text part stays the decoded body_text(0)"
    );
    assert_eq!(parsed.body_html(0).as_deref(), Some(HTML_SOURCE));
}

#[test]
fn alternative_shape_plain_part_is_the_apps_first_plain_text() {
    let corpus = emit_with_shape(BodyShape::HtmlAlternative {
        html: HTML_SOURCE.to_string(),
        charset: anymatter_eval::schema::HtmlShapeCharset::Utf8,
    });
    let message = corpus
        .messages
        .iter()
        .find(|m| m.email_id == "E001")
        .unwrap();
    let parsed = MessageParser::default()
        .parse(&message.bytes)
        .expect("alternative parses");
    assert_eq!(
        anymatter_body::first_plain_text(&parsed).as_deref(),
        Some(message.body.as_str()),
        "the app's plain-first branch reads exactly the composed body off the wire"
    );
}

#[test]
fn html_only_message_round_trips_byte_exact() {
    let corpus = emit_with_shape(BodyShape::HtmlOnly {
        html: HTML_SOURCE.to_string(),
        charset: anymatter_eval::schema::HtmlShapeCharset::Utf8,
    });
    let world = minimal_world();
    validate(&world, &corpus.messages).expect("html-only round-trips");

    let message = corpus
        .messages
        .iter()
        .find(|m| m.email_id == "E001")
        .unwrap();
    let text = String::from_utf8_lossy(&message.bytes);
    assert!(text.contains("Content-Type: text/html; charset=utf-8"));
    assert!(!text.contains("multipart/"), "no multipart wrapper: {text}");
    assert!(text.contains("Content-Transfer-Encoding: quoted-printable"));

    let parsed = MessageParser::default()
        .parse(&message.bytes)
        .expect("html-only parses");
    assert_eq!(parsed.body_html(0).as_deref(), Some(HTML_SOURCE));
    // mail-parser synthesizes a text rendering of the html for
    // body_text(0); the decoded html part is the only world truth.
    assert_ne!(parsed.body_text(0).as_deref(), Some(HTML_SOURCE));
}

#[test]
fn related_html_with_inline_attachment_round_trips() {
    let html = "<html>\n<body>\n<p>Dashboard mock inline below.</p>\n<img src=\"cid:logo-1\" alt=\"logo\">\n</body>\n</html>";
    let payload = b"\x89PNG-bytes-for-the-inline-image".to_vec();
    let mut message = Message::new();
    message.from(&Address::new("Nora Vex", "nora@loopworks.example"));
    message.to(&[Address::bare("sam@northlight.studio")]);
    message.subject("New dashboard look");
    message.message_id("<r1@loopworks.example>");
    message.body_part(Part::Multipart {
        subtype: MultipartSubtype::Related,
        report_type: None,
        boundary: boundary("html-probe", "R1", "related"),
        parts: vec![
            Part::Html {
                body: html.as_bytes().to_vec(),
                charset: "utf-8".to_string(),
                encoding: TransferEncoding::QuotedPrintable,
            },
            Part::InlineAttachment {
                cid: "logo-1".to_string(),
                filename: "logo.png".to_string(),
                mime: "image/png".to_string(),
                payload: payload.clone(),
            },
        ],
    });
    let bytes = message.render();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("Content-Type: multipart/related; boundary=\"----=_Part_"));
    // fold_header wraps past the soft limit; the param survives unfolded.
    assert!(text.contains("type=\"text/html\""), "{text}");
    assert!(text.contains("Content-ID: <logo-1>"));
    assert!(text.contains("Content-Disposition: inline; filename=\"logo.png\""));

    let parsed = MessageParser::default()
        .parse(&bytes)
        .expect("related parses");
    assert_eq!(parsed.body_html(0).as_deref(), Some(html));
    let inline = parsed
        .attachments()
        .find(|part| part.is_content_type("image", "png"))
        .expect("inline image present");
    assert_eq!(inline.contents(), payload.as_slice());
}

#[test]
fn attachment_filenames_survive_as_escaped_quoted_strings() {
    let mut message = Message::new();
    message.from(&Address::new("Nora Vex", "nora@loopworks.example"));
    message.to(&[Address::bare("sam@northlight.studio")]);
    message.subject("Statement with a hostile filename");
    message.message_id("<r3@loopworks.example>");
    message.body_part(Part::Multipart {
        subtype: MultipartSubtype::Mixed,
        report_type: None,
        boundary: boundary("html-probe", "R3", "mixed"),
        parts: vec![
            Part::Text {
                body: "The statement follows.".to_string(),
                encoding: TransferEncoding::SevenBit,
            },
            Part::Attachment {
                filename: "re\"port\r\nv2.pdf".to_string(),
                mime: "application/pdf".to_string(),
                payload: b"pdf".to_vec(),
            },
        ],
    });
    let bytes = message.render();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("filename=\"re\\\"port v2.pdf\""),
        "the quote is escaped and the break becomes a space: {text}"
    );
    assert!(
        text.contains("name=\"re\\\"port v2.pdf\""),
        "the name param carries the same escaping: {text}"
    );
    assert!(
        !text.contains("\r\nv2.pdf"),
        "the raw break never reaches the wire: {text}"
    );
}

#[test]
fn nested_html_alternative_inside_related_uses_distinct_boundary() {
    let html = "<html>\n<body>\n<p>Two-format inside a related tree.</p>\n</body>\n</html>";
    let text_body = "Two-format inside a related tree.";
    let alt_boundary = boundary("html-probe", "R2", "html");
    let related_boundary = boundary("html-probe", "R2", "related");
    assert_ne!(alt_boundary, related_boundary, "path labels diverge");
    let (alt_line, related_line) = (format!("--{alt_boundary}"), format!("--{related_boundary}"));

    let mut message = Message::new();
    message.from(&Address::new("Nora Vex", "nora@loopworks.example"));
    message.to(&[Address::bare("sam@northlight.studio")]);
    message.subject("Two-format inline");
    message.message_id("<r2@loopworks.example>");
    message.body_part(Part::Multipart {
        subtype: MultipartSubtype::Related,
        report_type: None,
        boundary: related_boundary,
        parts: vec![
            Part::Multipart {
                subtype: MultipartSubtype::Alternative,
                report_type: None,
                boundary: alt_boundary,
                parts: vec![
                    Part::Text {
                        body: text_body.to_string(),
                        encoding: TransferEncoding::SevenBit,
                    },
                    Part::Html {
                        body: html.as_bytes().to_vec(),
                        charset: "utf-8".to_string(),
                        encoding: TransferEncoding::QuotedPrintable,
                    },
                ],
            },
            Part::InlineAttachment {
                cid: "logo-2".to_string(),
                filename: "logo.png".to_string(),
                mime: "image/png".to_string(),
                payload: b"png".to_vec(),
            },
        ],
    });
    let bytes = message.render();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains(&alt_line));
    assert!(text.contains(&related_line));

    let parsed = MessageParser::default().parse(&bytes).expect("parses");
    assert_eq!(parsed.body_text(0).as_deref(), Some(text_body));
    assert_eq!(parsed.body_html(0).as_deref(), Some(html));
}

#[test]
fn html_shape_render_is_byte_deterministic() {
    let shape = BodyShape::HtmlAlternative {
        html: HTML_SOURCE.to_string(),
        charset: anymatter_eval::schema::HtmlShapeCharset::Utf8,
    };
    let world = minimal_world();
    let mut overrides = BTreeMap::new();
    overrides.insert("E001".to_string(), shape);
    let inputs = || EmissionInputs {
        world: &world,
        bodies: fixture_bodies(),
        envelope_senders: BTreeMap::new(),
        shape_overrides: overrides.clone(),
    };
    let first = emit(&inputs()).expect("first render");
    let second = emit(&inputs()).expect("second render");
    assert_eq!(first.mbox, second.mbox);
    assert_eq!(first.sent_mbox, second.sent_mbox);

    let message = first
        .messages
        .iter()
        .find(|m| m.email_id == "E001")
        .unwrap();
    // The alternative boundary is the stable hash over the "alt" path.
    let expected = boundary("minimal-fixture", "E001", "alt");
    assert!(String::from_utf8_lossy(&message.bytes).contains(&format!("boundary=\"{expected}\"")));
}
