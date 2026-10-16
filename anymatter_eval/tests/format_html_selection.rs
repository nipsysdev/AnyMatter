//! The selection wiring end to end: the synthesized world's per-org
//! html_shape config resolves per mail into emission shapes, and the
//! emitted RFC 5322 bytes carry the right multipart shape and family
//! fingerprints. Zero API: the roster is the scenario's committed one,
//! bodies are fabricated envelopes.

mod common;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use anymatter_eval::format::emit::{emit, EmissionInputs, EmittedCorpus, FrozenBody};
use anymatter_eval::format::headers::BodyShape;
use anymatter_eval::format::selection::shape_overrides;
use anymatter_eval::generate::compile::mint_otp;
use anymatter_eval::lint;
use anymatter_eval::schema::{
    Attachment, CalendarMethod, Email, EmailClass, HtmlShapeCharset, World,
};
use mail_parser::MessageParser;
use std::collections::BTreeMap;
use std::path::Path;

fn northlight() -> World {
    let roster: Roster = serde_json::from_str(
        &std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine/roster.json"),
        )
        .expect("roster reads"),
    )
    .expect("roster parses");
    synthesize(&roster, "northlight-machine")
        .expect("skeleton synthesizes")
        .world
}

fn frozen_world() -> World {
    anymatter_eval::parse_world(include_str!("../scenarios/northlight-machine/world.yaml"))
        .expect("frozen world parses")
}

/// One fabricated envelope per email: a subject and a body whose first
/// line exercises the template's content mapping. OTP bodies embed the
/// minted code so the code box renders, receipt bodies carry
/// label/value lines for the summary table.
fn fabricate_bodies(world: &World) -> BTreeMap<String, FrozenBody> {
    let scenario = world.meta.scenario_id.as_str();
    world
        .emails
        .iter()
        .map(|email| {
            let subject = format!("Subject for {}", email.id);
            let mut body = match email.class {
                anymatter_eval::schema::EmailClass::Newsletter => format!(
                    "Dans ce numéro: les nouveautés de {}.\n\nPremière section du numéro.\n\nDeuxième section du numéro.\n\nTroisième section du numéro.",
                    email.id
                ),
                anymatter_eval::schema::EmailClass::Calendar => format!(
                    "Vous êtes invité à la réunion {}.\n\nMerci de confirmer votre présence.",
                    email.id
                ),
                _ => format!("Voici le détail de {} pour votre dossier.\n\nMontant: 125,50 $\nRéférence: REF-{}", email.id, email.id),
            };
            if let Some(otp) = &email.otp {
                let code = mint_otp(scenario, &email.id, otp.format);
                match otp.placement {
                    anymatter_eval::schema::OtpPlacement::Subject => {
                        body = format!("Votre code de vérification est {code}.\n\nIl expire dans dix minutes.");
                    }
                    anymatter_eval::schema::OtpPlacement::Body => {
                        body = format!("Votre code de vérification: {code}\n\nIl expire dans dix minutes.");
                    }
                }
            }
            (
                email.id.clone(),
                FrozenBody {
                    subject,
                    body,
                    signature: None,
                },
            )
        })
        .collect()
}

fn emit_with_selection(world: &World) -> EmittedCorpus {
    let bodies = fabricate_bodies(world);
    let overrides = shape_overrides(world, &bodies);
    emit(&EmissionInputs {
        world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: overrides,
    })
    .expect("emits")
}

fn overrides_for(world: &World) -> BTreeMap<String, BodyShape> {
    shape_overrides(world, &fabricate_bodies(world))
}

fn find_email(world: &World, pred: impl Fn(&Email) -> bool) -> &Email {
    world
        .emails
        .iter()
        .find(|email| pred(email))
        .expect("an email matching the predicate")
}

fn wire(corpus: &EmittedCorpus, email_id: &str) -> String {
    let message = corpus
        .messages
        .iter()
        .find(|message| message.email_id == email_id)
        .expect("emitted message");
    String::from_utf8_lossy(&message.bytes).into_owned()
}

#[test]
fn synthesized_orgs_carry_the_d1_config() {
    let world = northlight();
    let shape_of = |domain: &str| {
        world
            .cast
            .organizations
            .iter()
            .find(|org| org.domain == domain)
            .expect("org")
            .html_shape
    };
    let bank = shape_of("meridianbank.example").expect("bank shape");
    assert_eq!(
        (bank.family, bank.mode, bank.charset),
        (
            anymatter_eval::schema::HtmlFamily::Ops,
            anymatter_eval::schema::HtmlMode::Only,
            anymatter_eval::schema::HtmlShapeCharset::Utf8,
        ),
    );
    let wise = shape_of("wise.example").expect("wise shape");
    assert_eq!(
        (wise.family, wise.mode, wise.charset),
        (
            anymatter_eval::schema::HtmlFamily::Ops,
            anymatter_eval::schema::HtmlMode::Only,
            anymatter_eval::schema::HtmlShapeCharset::Windows1252,
        ),
        "the windows-1252 band drew the transfer service"
    );

    let ledgerly = shape_of("ledgerly.example").expect("ledgerly shape");
    let northbeam = shape_of("northbeam.example").expect("northbeam shape");
    assert_eq!(ledgerly.family, anymatter_eval::schema::HtmlFamily::Receipt);
    assert_eq!(
        northbeam.family,
        anymatter_eval::schema::HtmlFamily::Receipt
    );
    assert_eq!(
        (ledgerly.mode, northbeam.mode),
        (
            anymatter_eval::schema::HtmlMode::Alternative,
            anymatter_eval::schema::HtmlMode::Only,
        ),
        "the receipt split lands sender-level: one desk alternative, one only"
    );
    assert_eq!(
        shape_of("fieldnotesweekly.example")
            .expect("newsletter shape")
            .family,
        anymatter_eval::schema::HtmlFamily::Newsletter
    );
    for plain_domain in [
        "designmtl.example",
        "edsmtl.example",
        "enseigneslumiere.example",
    ] {
        assert!(
            shape_of(plain_domain).is_none(),
            "{plain_domain} stays plain"
        );
    }
}

#[test]
fn newsletters_render_two_format_with_digest_fingerprints() {
    let world = northlight();
    let corpus = emit_with_selection(&world);
    let digest = find_email(&world, |email| {
        email.class == anymatter_eval::schema::EmailClass::Newsletter
            && email.flags.is_mailing_list
            && email.sender.organization.is_some()
    });
    let shape = overrides_for(&world)
        .get(&digest.id)
        .cloned()
        .expect("digest dressed");
    let BodyShape::HtmlAlternative { html, charset } = shape else {
        panic!("digest must be alternative");
    };
    assert_eq!(charset, anymatter_eval::schema::HtmlShapeCharset::Utf8);
    assert!(html.contains("Se désabonner"), "newsletter footer: {html}");
    assert!(
        html.contains("display:none;max-height:0;overflow:hidden"),
        "preheader"
    );
    assert!(html.contains("/o/"), "tracking pixel");
    let text = wire(&corpus, &digest.id);
    assert!(
        text.contains("Content-Type: multipart/alternative"),
        "{text}"
    );
    assert!(text.contains("Content-Type: text/html; charset=utf-8"));
}

#[test]
fn ops_mail_renders_html_only_in_the_1252_band() {
    let world = northlight();
    let corpus = emit_with_selection(&world);
    // The transfer service's org charset is windows-1252, so its ops
    // mail declares the legacy charset on the wire and still decodes
    // byte-exact through the roundtrip layer.
    let ops = find_email(&world, |email| {
        email.attachments.is_empty()
            && email.otp.is_none()
            && email.class != anymatter_eval::schema::EmailClass::Newsletter
            && email.sender.address.ends_with("@wise.example")
    });
    let shape = overrides_for(&world)
        .get(&ops.id)
        .cloned()
        .expect("wise ops dressed");
    let BodyShape::HtmlOnly { html, charset } = shape else {
        panic!("wise ops must be html-only");
    };
    assert!(
        html.contains("max-width:560px"),
        "ops single-column: {html}"
    );
    assert_eq!(
        charset,
        anymatter_eval::schema::HtmlShapeCharset::Windows1252
    );
    let text = wire(&corpus, &ops.id);
    assert!(
        text.contains("Content-Type: text/html; charset=windows-1252"),
        "{text}"
    );
    assert!(!text.contains("multipart/"), "single text/html root");

    // The bank rides the same family at utf-8.
    let bank_ops = find_email(&world, |email| {
        email.attachments.is_empty()
            && email.otp.is_none()
            && email.class != anymatter_eval::schema::EmailClass::Newsletter
            && email.sender.address.ends_with("@meridianbank.example")
            && email.sender.organization.is_some()
            && !anymatter_eval::format::is_dsn(email)
    });
    let shape = overrides_for(&world)
        .get(&bank_ops.id)
        .cloned()
        .expect("bank ops dressed");
    let BodyShape::HtmlOnly { charset, .. } = shape else {
        panic!("bank ops must be html-only");
    };
    assert_eq!(charset, anymatter_eval::schema::HtmlShapeCharset::Utf8);
    let text = wire(&corpus, &bank_ops.id);
    assert!(
        text.contains("Content-Type: text/html; charset=utf-8"),
        "{text}"
    );
}

#[test]
fn otp_mail_renders_html_only_with_the_code_box() {
    let world = northlight();
    let corpus = emit_with_selection(&world);
    let otp = find_email(&world, |email| email.otp.is_some());
    let shape = overrides_for(&world)
        .get(&otp.id)
        .cloned()
        .expect("otp dressed");
    let BodyShape::HtmlOnly { html, charset } = shape else {
        panic!("otp mail must be html-only");
    };
    assert_eq!(charset, anymatter_eval::schema::HtmlShapeCharset::Utf8);
    assert!(html.contains("letter-spacing:8px"), "code box: {html}");
    let code = mint_otp(
        world.meta.scenario_id.as_str(),
        &otp.id,
        otp.otp.as_ref().unwrap().format,
    );
    assert!(
        html.contains(&code),
        "the minted code renders inside the box"
    );
    let _ = corpus;
}

#[test]
fn spam_renders_phishing_html_only() {
    let world = northlight();
    let overrides = overrides_for(&world);
    // Attachment-bearing spam (the suspicious-zip phish) stays plain
    // until the HTML+attachment pair has its own shape; the unattached
    // trio dresses.
    let dressed = world
        .emails
        .iter()
        .filter(|email| email.flags.spam && email.attachments.is_empty());
    let mut count = 0;
    for spam in dressed {
        count += 1;
        let shape = overrides.get(&spam.id).cloned().expect("spam dressed");
        let BodyShape::HtmlOnly { html, charset } = shape else {
            panic!("spam mail {} must be html-only", spam.id);
        };
        assert_eq!(charset, anymatter_eval::schema::HtmlShapeCharset::Utf8);
        assert!(html.contains("#c0392b"), "urgency action button: {html}");
        assert!(
            !html.contains("Se désabonner"),
            "no unsubscribe machinery on phishing"
        );
    }
    assert!(count >= 1, "the unattached spam subset dresses");
    let attached_spam = find_email(&world, |email| {
        email.flags.spam && !email.attachments.is_empty()
    });
    assert!(
        !overrides.contains_key(&attached_spam.id),
        "attached spam stays plain: the HTML+attachment pair has no shape yet"
    );
}

#[test]
fn receipt_desks_split_alternative_and_only_per_sender() {
    let world = northlight();
    let corpus = emit_with_selection(&world);
    let overrides = overrides_for(&world);
    for (domain, expected_mode) in [
        ("ledgerly.example", "alternative"),
        ("northbeam.example", "only"),
    ] {
        let desk = find_email(&world, |email| {
            let (local, mail_domain) = email
                .sender
                .address
                .split_once('@')
                .expect("sender address has a domain");
            mail_domain == domain
                && matches!(local, "invoices" | "billing")
                && email.attachments.is_empty()
        });
        let shape = overrides.get(&desk.id).cloned().expect("receipt dressed");
        match (expected_mode, shape) {
            ("alternative", BodyShape::HtmlAlternative { html, charset }) => {
                assert_eq!(charset, anymatter_eval::schema::HtmlShapeCharset::Utf8);
                assert!(
                    html.contains("ne pas répondre"),
                    "receipt small print: {html}"
                );
                let text = wire(&corpus, &desk.id);
                assert!(
                    text.contains("Content-Type: multipart/alternative"),
                    "{text}"
                );
            }
            ("only", BodyShape::HtmlOnly { html, charset: _ }) => {
                assert!(
                    html.contains("ne pas répondre"),
                    "receipt small print: {html}"
                );
                let text = wire(&corpus, &desk.id);
                assert!(!text.contains("multipart/"), "{text}");
            }
            _ => panic!("desk {domain} shape mismatch"),
        }
    }
}

#[test]
fn the_personal_pick_is_small_and_gmail_shaped() {
    let world = northlight();
    let corpus = emit_with_selection(&world);
    let overrides = overrides_for(&world);
    let scenario = world.meta.scenario_id.as_str();
    let expected_count = 3
        + (anymatter_eval::generate::stable_hash(&["personal-html-count", scenario]) % 3) as usize;
    let owner = world.owner_person_id().unwrap_or_default();
    let picked: Vec<(&String, &BodyShape)> = overrides
        .iter()
        .filter(|(id, shape)| {
            matches!(shape, BodyShape::HtmlAlternative { .. })
                && world.emails.iter().any(|email| {
                    &email.id == *id && email.class == anymatter_eval::schema::EmailClass::Personal
                })
        })
        .collect();
    assert_eq!(
        picked.len(),
        expected_count as usize,
        "the pick lands in its band: {picked:?}"
    );
    for (id, shape) in &picked {
        let email = world.emails.iter().find(|email| &email.id == *id).unwrap();
        assert!(email.sender.person.is_some() && email.sender.person.as_deref() != Some(owner));
        let BodyShape::HtmlAlternative { html, .. } = shape else {
            unreachable!()
        };
        assert!(html.contains("<div dir=\"ltr\">"), "gmail wrapper: {html}");
        let text = wire(&corpus, id);
        assert!(
            text.contains("Content-Type: multipart/alternative"),
            "{text}"
        );
    }
}

#[test]
fn d1_boundaries_stay_plain() {
    let world = northlight();
    let overrides = overrides_for(&world);
    let calendar = find_email(&world, |email| {
        email.class == anymatter_eval::schema::EmailClass::Calendar
    });
    assert!(
        !overrides.contains_key(&calendar.id),
        "calendar stays plain"
    );
    let dsn = find_email(&world, anymatter_eval::format::is_dsn);
    assert!(!overrides.contains_key(&dsn.id), "DSNs stay plain");
    let human_list = find_email(&world, |email| {
        email.flags.is_mailing_list && email.sender.person.is_some()
    });
    assert!(
        !overrides.contains_key(&human_list.id),
        "human list mail stays plain"
    );
    let attached_receipt = find_email(&world, |email| {
        email
            .attachments
            .iter()
            .any(|attachment| attachment.filename.contains("-receipt-"))
    });
    assert!(
        !overrides.contains_key(&attached_receipt.id),
        "attached receipts stay plain: the HTML+attachment pair has no shape yet"
    );
    let saas_notice = find_email(&world, |email| {
        email.sender.address.starts_with("notifications@ledgerly")
    });
    assert!(
        !overrides.contains_key(&saas_notice.id),
        "saas push notifications stay plain: the shape is receipt-desk scoped"
    );
}

#[test]
fn emitted_corpus_with_shapes_validates_and_lints_clean() {
    let world = northlight();
    let corpus = emit_with_selection(&world);
    anymatter_eval::format::validate(&world, &corpus.messages)
        .expect("roundtrip holds with html shapes on the wire");
    anymatter_eval::format::validate_structure(&world, &corpus.messages)
        .expect("matrix structure holds with html shapes");
    let findings = lint::run(&world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|finding| finding.severity == lint::Severity::Error)
        .map(|finding| format!("{}: {}", finding.check, finding.message))
        .collect();
    assert!(
        common::frozen_space_divergence_only(&errors),
        "the synthesized world lints clean beyond the known frozen-space divergence: {errors:?}"
    );
}

#[test]
fn selection_is_deterministic() {
    let world = northlight();
    let first = overrides_for(&world);
    let second = overrides_for(&world);
    assert_eq!(first, second);
}

#[test]
fn the_committed_frozen_world_yields_the_frozen_shape_census() {
    let world = frozen_world();
    let resolved = anymatter_eval::format::selection::resolved_shapes(&world);
    let mut census: BTreeMap<String, usize> = BTreeMap::new();
    let mut charsets: BTreeMap<String, usize> = BTreeMap::new();
    for shape in resolved.values() {
        let mode = match shape.mode {
            anymatter_eval::schema::HtmlMode::Alternative => "alt",
            anymatter_eval::schema::HtmlMode::Only => "html-only",
        };
        *census
            .entry(format!("{:?}/{mode}", shape.family).to_lowercase())
            .or_default() += 1;
        let charset = match shape.charset {
            anymatter_eval::schema::HtmlShapeCharset::Utf8 => "utf-8",
            anymatter_eval::schema::HtmlShapeCharset::Windows1252 => "windows-1252",
        };
        *charsets.entry(charset.to_string()).or_default() += 1;
    }
    let mut expected: BTreeMap<String, usize> = BTreeMap::new();
    for (key, count) in [
        ("newsletter/alt", 12),
        ("ops/html-only", 10),
        ("otp/html-only", 4),
        ("personal/alt", 5),
        ("phishing/html-only", 2),
        ("receipt/alt", 4),
        ("receipt/html-only", 1),
    ] {
        expected.insert(key.to_string(), count);
    }
    assert_eq!(
        census, expected,
        "the frozen world's dressed-mail census is pinned; a change here means emission drifted"
    );
    assert_eq!(resolved.len(), 38, "137 of the 175 frozen mails stay plain");
    let mut expected_charsets: BTreeMap<String, usize> = BTreeMap::new();
    expected_charsets.insert("utf-8".to_string(), 36);
    expected_charsets.insert("windows-1252".to_string(), 2);
    assert_eq!(
        charsets, expected_charsets,
        "the two legacy-charset mails are pinned"
    );
}

#[test]
fn the_personal_pick_skips_attachment_and_calendar_mail() {
    let personal_pick_ids = |world: &World| -> Vec<String> {
        shape_overrides(world, &fabricate_bodies(world))
            .into_iter()
            .filter(|(id, shape)| {
                matches!(shape, BodyShape::HtmlAlternative { .. })
                    && world
                        .emails
                        .iter()
                        .any(|email| &email.id == id && email.class == EmailClass::Personal)
            })
            .map(|(id, _)| id)
            .collect()
    };
    let baseline = personal_pick_ids(&northlight());
    assert!(
        baseline.len() >= 3,
        "the pick band holds on the synthesized world"
    );

    let mut world = northlight();
    let member = baseline.first().expect("a picked mail").clone();
    let email = world
        .emails
        .iter_mut()
        .find(|email| email.id == member)
        .expect("picked mail present");
    email.attachments.push(Attachment {
        filename: "photo-jardin.jpg".to_string(),
        mime: "image/jpeg".to_string(),
        size_kb: 180,
        suspicious: false,
    });
    let after = personal_pick_ids(&world);
    assert!(
        !after.contains(&member),
        "an attachment-bearing mail never dresses personal: {after:?}"
    );
    assert_eq!(
        after.len(),
        baseline.len(),
        "the pick keeps its band, re-drawn from the remaining pool"
    );

    let mut world = northlight();
    let member = baseline.first().expect("a picked mail").clone();
    let email = world
        .emails
        .iter_mut()
        .find(|email| email.id == member)
        .expect("picked mail present");
    email.method = Some(CalendarMethod::Request);
    let after = personal_pick_ids(&world);
    assert!(
        !after.contains(&member),
        "a calendar-method mail never dresses personal: {after:?}"
    );
    assert_eq!(
        after.len(),
        baseline.len(),
        "the pick keeps its band, re-drawn from the remaining pool"
    );
}

#[test]
fn an_unencodable_body_downgrades_the_1252_shape_to_utf8_everywhere() {
    let world = northlight();
    let wise_shape = world
        .cast
        .organizations
        .iter()
        .find(|org| org.domain == "wise.example")
        .and_then(|org| org.html_shape)
        .expect("the legacy-charset org carries a shape");
    assert_eq!(
        wise_shape.charset,
        HtmlShapeCharset::Windows1252,
        "the transfer service draws the 1252 band"
    );
    let email_id = world
        .emails
        .iter()
        .find(|email| {
            email.attachments.is_empty()
                && email.otp.is_none()
                && email.class != EmailClass::Newsletter
                && email.sender.address.ends_with("@wise.example")
        })
        .map(|email| email.id.clone())
        .expect("a dressed wise ops mail");

    // U+202F (narrow no-break space) has no windows-1252 byte: the
    // shape must downgrade to utf-8 before the render so bytes, MIME
    // label, and meta all agree.
    let mut bodies = fabricate_bodies(&world);
    let envelope = bodies.get_mut(&email_id).expect("body envelope");
    envelope.body = "Montant confirmé\u{202F}: 125,50 EUR".to_string();

    let overrides = shape_overrides(&world, &bodies);
    let BodyShape::HtmlOnly { html, charset } = overrides.get(&email_id).expect("dressed") else {
        panic!("wise ops mail must be html-only");
    };
    assert_eq!(
        *charset,
        HtmlShapeCharset::Utf8,
        "the unencodable character downgrades the shape"
    );
    assert!(
        html.contains("charset=UTF-8"),
        "the meta agrees with the downgraded label: {html}"
    );
    assert!(!html.contains("windows-1252"), "{html}");
    let html = html.clone();

    let corpus = emit(&EmissionInputs {
        world: &world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: overrides,
    })
    .expect("emits");
    let text = wire(&corpus, &email_id);
    assert!(
        text.contains("Content-Type: text/html; charset=utf-8"),
        "{text}"
    );
    assert!(!text.contains("charset=windows-1252"), "{text}");
    let message = corpus
        .messages
        .iter()
        .find(|message| message.email_id == email_id)
        .expect("emitted message");
    let parsed = MessageParser::default()
        .parse(&message.bytes)
        .expect("parses");
    assert_eq!(
        parsed.body_html(0).as_deref(),
        Some(html.as_str()),
        "the utf-8 bytes decode to the re-rendered source"
    );
}

#[test]
fn the_charset_lint_rejects_1252_on_alternative_shapes() {
    let shape = |mode, charset| anymatter_eval::schema::HtmlShape {
        family: anymatter_eval::schema::HtmlFamily::Ops,
        mode,
        charset,
    };
    let lint_check = |shape| {
        let mut world = frozen_world();
        world
            .cast
            .organizations
            .first_mut()
            .expect("an org")
            .html_shape = Some(shape);
        lint::run(&world)
    };
    let findings = lint_check(shape(
        anymatter_eval::schema::HtmlMode::Alternative,
        anymatter_eval::schema::HtmlShapeCharset::Windows1252,
    ));
    assert!(
        findings
            .iter()
            .any(|finding| finding.check == "html-charset-alternative"
                && finding.severity == lint::Severity::Error),
        "1252 on an alternative shape is a structural violation: {findings:?}"
    );
    let findings = lint_check(shape(
        anymatter_eval::schema::HtmlMode::Only,
        anymatter_eval::schema::HtmlShapeCharset::Windows1252,
    ));
    assert!(
        !findings
            .iter()
            .any(|finding| finding.check == "html-charset-alternative"),
        "the legal html-only pairing stays clean"
    );
}
