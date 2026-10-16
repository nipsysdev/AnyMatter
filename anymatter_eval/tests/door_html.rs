//! The build-time HTML fairness door: a rendered fixture corpus whose
//! html-only mails carry value and mention facts converts through the
//! app's own cascade (`anymatter_body`), and every fact the composed
//! text carries must still be readable in the converted text. The
//! buried-fact fixture proves the door bites.

use anymatter_body::first_plain_text;
use anymatter_eval::doorcheck::{door_check, DoorFailure};
use anymatter_eval::format::{
    emit, shape_overrides, BodyShape, EmissionInputs, EmittedCorpus, EmittedMessage, FrozenBody,
    Mailbox, Message, Part, TransferEncoding,
};
use anymatter_eval::parse_world;
use anymatter_eval::realify::Severity;
use anymatter_eval::render::{door_gate, render, RenderError, RenderOptions};
use anymatter_eval::schema::{
    HtmlFamily, HtmlMode, HtmlShape, HtmlShapeCharset, TypedValue, ValueAt, ValueRef, ValueTable,
    World,
};
use mail_parser::MessageParser;
use std::collections::BTreeMap;

fn fixture_world() -> World {
    let mut world =
        parse_world(include_str!("fixtures/minimal.yaml")).expect("minimal fixture parses");
    // The Meridian org renders its receipt-desk mail as html-only
    // receipt family: the two-cell summary rows are exactly the
    // structure that splits "Amount: 1240.5 EUR" across table cells.
    // The same-sender trio (E011/E013/E018) must share one address,
    // so the desk's local part replaces notifications@ on all three.
    let org = world
        .cast
        .organizations
        .iter_mut()
        .find(|org| org.id == "O02")
        .expect("Meridian org present");
    org.addresses.push("invoices@meridian.example".to_string());
    org.html_shape = Some(HtmlShape {
        family: HtmlFamily::Receipt,
        mode: HtmlMode::Only,
        charset: HtmlShapeCharset::Utf8,
    });
    for id in ["E011", "E013", "E018"] {
        let email = world
            .emails
            .iter_mut()
            .find(|email| email.id == id)
            .expect("trio email present");
        email.sender.address = "invoices@meridian.example".to_string();
    }
    let email = world
        .emails
        .iter_mut()
        .find(|email| email.id == "E011")
        .expect("E011 present");
    email.value_refs = vec![ValueRef {
        thread: "T007".to_string(),
        key: "amount".to_string(),
        position: 0,
    }];
    world.value_tables.push(ValueTable {
        thread: "T007".to_string(),
        key: "amount".to_string(),
        positions: vec![ValueAt {
            position: 0,
            value: TypedValue::Number { number: 1240.5 },
        }],
    });
    world
}

fn fixture_bodies(world: &World) -> BTreeMap<String, FrozenBody> {
    let mut bodies = BTreeMap::new();
    for email in &world.emails {
        let body = match email.id.as_str() {
            // Receipt desk mail: label:value lines become two-cell
            // summary rows in the receipt family's HTML.
            "E011" => (
                "Account statement March",
                "Account statement for your Meridian account.\n\
                 Amount: 1240.5 EUR\n\
                 Status: settled\n\
                 Date: 2025-03-14\n\
                 Reference: TX-90412\n\
                 This statement covers the card and transfer activity of March.\n\
                 Contact the desk if any line looks wrong.\n\
                 Meridian Bank",
            ),
            "E013" => (
                "Statement ready",
                "Your March statement is ready.\n\
                 Open your secure space to view it.\n\
                 Meridian Bank",
            ),
            _ => (
                "Ordinary mail",
                "Hello,\n\nSome ordinary text about the work.\n\nBye now.",
            ),
        };
        bodies.insert(
            email.id.clone(),
            FrozenBody {
                subject: body.0.to_string(),
                body: body.1.to_string(),
                signature: None,
            },
        );
    }
    bodies
}

fn rendered_corpus(world: &World, bodies: &BTreeMap<String, FrozenBody>) -> EmittedCorpus {
    let overrides = shape_overrides(world, bodies);
    emit(&EmissionInputs {
        world,
        bodies: bodies.clone(),
        envelope_senders: BTreeMap::new(),
        shape_overrides: overrides,
    })
    .expect("fixture corpus emits")
}

fn write_bodies_dir(dir: &std::path::Path, bodies: &BTreeMap<String, FrozenBody>) {
    let bodies_dir = dir.join("bodies");
    std::fs::create_dir_all(&bodies_dir).expect("bodies dir");
    for (id, body) in bodies {
        let envelope = match body.signature.as_deref() {
            Some(signature) => serde_json::json!({
                "subject": body.subject,
                "body": body.body,
                "signature": signature,
            }),
            None => serde_json::json!({
                "subject": body.subject,
                "body": body.body,
            }),
        };
        std::fs::write(
            bodies_dir.join(format!("{id}.json")),
            serde_json::to_string(&envelope).expect("body serializes"),
        )
        .expect("body written");
    }
}

fn html_only_count(corpus: &EmittedCorpus) -> usize {
    corpus
        .messages
        .iter()
        .filter(|message| {
            MessageParser::default()
                .parse(&message.bytes)
                .is_some_and(|parsed| first_plain_text(&parsed).is_none())
        })
        .count()
}

/// The fixture world renders end to end — lint, round-trip, and
/// manifest gates included — so the door check below runs on a real
/// render, not a hand-assembled corpus.
#[test]
fn fixture_world_renders_cleanly() {
    let world = fixture_world();
    let dir = std::env::temp_dir().join(format!("anymatter-door-fixture-{}", std::process::id()));
    write_bodies_dir(&dir, &fixture_bodies(&world));
    let report = render(
        &world,
        &dir.join("bodies"),
        &dir,
        &RenderOptions {
            severity: Severity::None,
        },
    )
    .expect("fixture corpus renders");
    assert_eq!(report.email_count, world.emails.len());
    std::fs::remove_dir_all(&dir).ok();
}

/// Every fact the composed texts carry survives the app's conversion:
/// the receipt rows split across table cells still read as the same
/// facts after the door's normalization, and the door passes empty.
#[test]
fn every_fact_survives_the_conversion() {
    let world = fixture_world();
    let bodies = fixture_bodies(&world);
    let corpus = rendered_corpus(&world, &bodies);

    // Guard the guard: the fixture really contains html-only mail, and
    // the receipt's label:value line really lands in separate cells —
    // plain whitespace collapse alone cannot rejoin them, which is why
    // the door's normalization strips table strokes first.
    assert!(html_only_count(&corpus) >= 1, "fixture has html-only mail");
    let receipt = corpus
        .messages
        .iter()
        .find(|message| message.email_id == "E011")
        .expect("E011 emitted");
    let parsed = MessageParser::default()
        .parse(&receipt.bytes)
        .expect("parses");
    let converted = anymatter_body::html_body_text(&parsed).expect("html branch converts");
    let plain_collapse = converted.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !plain_collapse.contains("Amount: 1240.5 EUR"),
        "cells are split on the wire: {plain_collapse}"
    );

    assert_eq!(door_check(&world, &corpus), Vec::<DoorFailure>::new());
}

/// The hand-assembled buried corpus: the composed fact sits only in
/// an HTML comment and a data attribute, so no text node carries it.
fn buried_corpus(world: &World) -> EmittedCorpus {
    let bodies = fixture_bodies(world);
    let composed = bodies.get("E011").expect("E011 body").body.clone();
    let html = "<html><body>\
<p>Account statement for your Meridian account.</p>\
<!-- Amount: 1240.5 EUR -->\
<div data-value=\"Amount: 1240.5 EUR\" style=\"display:none\"></div>\
<p>Meridian Bank</p></body></html>";
    let mut wire = Message::new();
    wire.raw_header("From", "invoices@meridian.example");
    wire.raw_header("To", "sarah@northlight.studio");
    wire.raw_header("Subject", "Account statement March");
    wire.raw_header("Date", "Fri, 14 Mar 2025 06:12:00 +0000");
    wire.body_part(Part::Html {
        body: html.as_bytes().to_vec(),
        charset: "utf-8".to_string(),
        encoding: TransferEncoding::QuotedPrintable,
    });
    EmittedCorpus {
        messages: vec![EmittedMessage {
            email_id: "E011".to_string(),
            subject: "Account statement March".to_string(),
            body: composed,
            message_id: "<door-fixture@meridian.example>".to_string(),
            transfer: TransferEncoding::QuotedPrintable,
            shape: BodyShape::HtmlOnly {
                html: html.to_string(),
                charset: HtmlShapeCharset::Utf8,
            },
            zone_offset_secs: 0,
            bytes: wire.render(),
            mailbox: Mailbox::Archive,
        }],
        mbox: Vec::new(),
        sent_mbox: Vec::new(),
    }
}

/// The door bites: a mail whose fact is buried where no text node
/// carries it — an HTML comment, a data attribute — loses the fact in
/// the converted text, and the failure names the mail and the fact.
#[test]
fn buried_fact_fails_the_door() {
    let world = fixture_world();
    let corpus = buried_corpus(&world);

    let failures = door_check(&world, &corpus);
    assert_eq!(failures.len(), 1, "exactly the buried fact fails");
    let failure = &failures[0];
    assert_eq!(failure.email_id, "E011");
    assert!(failure.fact.contains("1240.5"), "{failure}");
    assert!(failure.fact.contains("amount"), "{failure}");
    let message = failure.to_string();
    assert!(
        message.contains("E011") && message.contains("1240.5"),
        "failure names mail and fact: {message}"
    );
}

/// The gate blocks the freeze: the same buried corpus handed to the
/// render gate comes back as the door error naming mail and fact.
#[test]
fn render_gate_blocks_a_buried_corpus() {
    let world = fixture_world();
    let corpus = buried_corpus(&world);
    let err = door_gate(&world, &corpus).expect_err("a buried fact must block the freeze");
    let RenderError::Door(detail) = err else {
        panic!("expected the door error, got: {err}");
    };
    assert!(detail.contains("E011"), "failure names the mail: {detail}");
    assert!(
        detail.contains("1240.5"),
        "failure names the lost value: {detail}"
    );
}

/// The gate passes the healthy rendered fixture: every fact the
/// composed texts carry survives the conversion of the full corpus.
#[test]
fn render_gate_passes_the_healthy_fixture() {
    let world = fixture_world();
    let bodies = fixture_bodies(&world);
    let corpus = rendered_corpus(&world, &bodies);
    door_gate(&world, &corpus).expect("the healthy fixture passes the gate");
}

/// The committed frozen corpus holds the door on every future change:
/// the direct emit's corpus passes the check explicitly, and the
/// freeze render (realified, moderate) gates on the door inside
/// render(), so CI re-runs the door over the shipped corpus on every
/// suite run.
#[test]
fn door_holds_on_the_committed_frozen_corpus() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml"))
        .expect("frozen world parses");
    let scenario =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine");
    let bodies = emit::load_bodies_dir(&scenario.join("bodies")).expect("frozen bodies load");
    let overrides = shape_overrides(&world, &bodies);
    let corpus = emit(&EmissionInputs {
        world: &world,
        bodies,
        envelope_senders: BTreeMap::new(),
        shape_overrides: overrides,
    })
    .expect("frozen corpus emits");
    assert_eq!(
        door_check(&world, &corpus),
        Vec::<DoorFailure>::new(),
        "every fact the frozen composed texts carry survives the conversion"
    );

    let dir = std::env::temp_dir().join(format!("anymatter-door-frozen-{}", std::process::id()));
    let report = render(
        &world,
        &scenario.join("bodies"),
        &dir,
        &RenderOptions::default(),
    )
    .expect("the frozen corpus freezes: the door gate passed inside render");
    assert_eq!(report.email_count, 175);
    std::fs::remove_dir_all(&dir).ok();
}
