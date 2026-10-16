//! World + frozen bodies -> RFC 5322 messages + two mboxrd files: the
//! archive `corpus.mbox` and the owner's `sent.mbox`.
//! Byte-deterministic: world order drives message order, every choice
//! (timezone, transfer encoding, RFC 2047 B/Q) is a stable hash.
//! Per-type structure (List-*, Auto-Submitted, A-R, MIME trees,
//! envelope senders) comes from the headers matrix.

use super::dates;
use super::encode::{choose_transfer, TransferEncoding};
use super::headers::{
    self, attachment_payload, boundary, delivery_status_body, is_dsn, BodyShape, Envelope,
    MailPlan, SubjectRule,
};
use super::ical;
use super::mbox_io::{write_mboxrd, MboxEntry};
use super::message::{Address, Message, MultipartSubtype, Part};
use super::threading::{message_id_for, sender_domain, subject_plan, ThreadMap};
use crate::format::html::encode_windows_1252;
use crate::generate::compile::mint_otp;
use crate::generate::validate::otp_code_present;
use crate::schema::{CalendarMethod, Email, HtmlShapeCharset, Participant, World};
use std::collections::BTreeMap;
use std::path::Path;

/// The model-facing envelope of one frozen body, as written by the
/// generator (subject, body, optional signature).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrozenBody {
    pub subject: String,
    pub body: String,
    pub signature: Option<String>,
}

impl FrozenBody {
    /// Accepts both a full runner-written body file (`{"envelope": …}`
    /// plus generator bookkeeping) and a bare envelope object.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(raw).map_err(|err| format!("invalid JSON: {err}"))?;
        let envelope = value.get("envelope").unwrap_or(&value);
        let field = |name: &str| -> Result<String, String> {
            envelope
                .get(name)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| format!("envelope field '{name}' missing or not a string"))
        };
        let signature = match envelope.get("signature") {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        "envelope field 'signature' must be a string or null".to_string()
                    })?
                    .to_string(),
            ),
        };
        Ok(FrozenBody {
            subject: field("subject")?,
            body: field("body")?,
            signature,
        })
    }
}

/// Load `E###.json` body files from a bodies directory, keyed by file
/// stem. `index.json` (the runner's corpus report) is not a body.
pub fn load_bodies_dir(dir: &Path) -> std::io::Result<BTreeMap<String, FrozenBody>> {
    let mut bodies = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name == "index.json" {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let raw = std::fs::read_to_string(&path)?;
        let body = FrozenBody::from_json(&raw)
            .map_err(|err| std::io::Error::other(format!("{}: {err}", path.display())))?;
        bodies.insert(stem.to_string(), body);
    }
    Ok(bodies)
}

pub struct EmissionInputs<'a> {
    pub world: &'a World,
    pub bodies: BTreeMap<String, FrozenBody>,
    /// email_id -> envelope sender override; emails absent from the
    /// map use their From address.
    pub envelope_senders: BTreeMap<String, String>,
    /// email_id -> body-shape override; emails absent from the map
    /// use their plan-derived shape. This is the seam the later
    /// per-mail HTML-selection phase plugs into.
    pub shape_overrides: BTreeMap<String, BodyShape>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EmitError {
    #[error("no frozen body for email {0}")]
    MissingBody(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mailbox {
    Archive,
    Sent,
}

impl Mailbox {
    pub fn label(self) -> &'static str {
        match self {
            Mailbox::Archive => "archive",
            Mailbox::Sent => "sent",
        }
    }
}

/// The mailbox a message lands in: mail the inbox owner sent goes to
/// `sent.mbox`, everything else to the archive `corpus.mbox`.
pub fn mailbox_of(world: &World, email: &Email) -> Mailbox {
    match world.owner_person_id() {
        Some(owner) if email.sender.person.as_deref() == Some(owner) => Mailbox::Sent,
        _ => Mailbox::Archive,
    }
}

#[derive(Debug, Clone)]
pub struct EmittedMessage {
    pub email_id: String,
    /// Final subject line (pre-RFC 2047): what decoding must return.
    pub subject: String,
    /// Composed logical body (signature merged): what decoding must
    /// return.
    pub body: String,
    pub message_id: String,
    pub transfer: super::encode::TransferEncoding,
    /// The MIME shape actually rendered (plan-derived or overridden):
    /// what the round-trip layer compares the wire against.
    pub shape: BodyShape,
    pub zone_offset_secs: i32,
    /// Full RFC 5322 message bytes, LF endings.
    pub bytes: Vec<u8>,
    /// Which mbox file the message is written to.
    pub mailbox: Mailbox,
}

#[derive(Debug)]
pub struct EmittedCorpus {
    pub messages: Vec<EmittedMessage>,
    /// The archive mailbox (`corpus.mbox`): every message except the
    /// owner's sent mail.
    pub mbox: Vec<u8>,
    /// The owner's sent mail (`sent.mbox`), in world order.
    pub sent_mbox: Vec<u8>,
}

pub fn emit(inputs: &EmissionInputs) -> Result<EmittedCorpus, EmitError> {
    let world = inputs.world;
    for email in &world.emails {
        if !inputs.bodies.contains_key(&email.id) {
            return Err(EmitError::MissingBody(email.id.clone()));
        }
    }
    let thread_map = ThreadMap::new(world);
    let subjects = subject_plan(world, &inputs.bodies);
    let mut built = Vec::with_capacity(world.emails.len());
    for email in &world.emails {
        let body = inputs
            .bodies
            .get(&email.id)
            .ok_or_else(|| EmitError::MissingBody(email.id.clone()))?;
        let mut plan = headers::plan_for(world, email);
        if let Some(shape) = inputs.shape_overrides.get(&email.id) {
            plan.shape = shape.clone();
        }
        let envelope_sender = inputs
            .envelope_senders
            .get(&email.id)
            .cloned()
            .unwrap_or_else(|| plan_envelope(email, &plan));
        let message = build_planned(
            world,
            &thread_map,
            &subjects,
            email,
            body,
            &plan,
            &inputs.bodies,
            &envelope_sender,
        );
        built.push((envelope_sender, email.date, message));
    }
    let mut entries: Vec<MboxEntry> = Vec::new();
    let mut sent_entries: Vec<MboxEntry> = Vec::new();
    for (sender, date, message) in &built {
        let entry = MboxEntry {
            envelope_sender: sender.as_str(),
            date: *date,
            message: &message.bytes,
        };
        match message.mailbox {
            Mailbox::Archive => entries.push(entry),
            Mailbox::Sent => sent_entries.push(entry),
        }
    }
    let mbox = write_mboxrd(&entries);
    let sent_mbox = write_mboxrd(&sent_entries);
    Ok(EmittedCorpus {
        messages: built.into_iter().map(|(_, _, message)| message).collect(),
        mbox,
        sent_mbox,
    })
}

/// The envelope sender a plan implies, absent an override.
pub fn plan_envelope(email: &Email, plan: &MailPlan) -> String {
    match &plan.envelope {
        Envelope::Sender => email.sender.address.clone(),
        Envelope::Esp(address) | Envelope::Daemon(address) => address.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_planned(
    world: &World,
    thread_map: &ThreadMap,
    subjects: &BTreeMap<String, String>,
    email: &Email,
    body: &FrozenBody,
    plan: &MailPlan,
    bodies: &BTreeMap<String, FrozenBody>,
    envelope_sender: &str,
) -> EmittedMessage {
    let scenario_id = world.meta.scenario_id.as_str();
    let zone = super::received::sender_zone(world, email);
    let mut composed = compose_body(body);
    let transfer = choose_transfer(scenario_id, &email.id, &composed);
    let message_id = message_id_for(scenario_id, email);
    let mut subject = subjects
        .get(&email.id)
        .cloned()
        .unwrap_or_else(|| body.subject.clone());
    match plan.subject {
        SubjectRule::Planned => {}
        SubjectRule::OooPrefix => subject = format!("Auto: {subject}"),
        SubjectRule::DsnFixed => subject = headers::dsn_subject().to_string(),
    }
    if let Some(shape) = &email.otp {
        let code = mint_otp(scenario_id, &email.id, shape.format);
        match shape.placement {
            crate::schema::OtpPlacement::Body => {
                composed = ensure_otp(composed, &code, shape.format)
            }
            crate::schema::OtpPlacement::Subject => {
                if !otp_code_present(&subject, &code, shape.format) {
                    subject = format!("{subject} {code}");
                }
            }
        }
    }

    let mut message = Message::new();
    super::received::trace_for(world, email, envelope_sender, mailbox_of(world, email))
        .push_into(&mut message);
    message.date(email.date, zone);
    if is_dsn(email) {
        // The world's daemon address verbatim: the manifest stores the
        // same form, so wire and ground truth compare byte-for-byte.
        message.from(&Address::bare(email.sender.address.clone()));
    } else {
        message.from(&participant_address(&email.sender));
    }
    if let Some(reply_to) = &email.reply_to {
        message.reply_to(&participant_address(reply_to));
    }
    message.to(&participant_addresses(&email.to));
    message.cc(&participant_addresses(&email.cc));
    message.subject(&subject);
    message.message_id(&message_id);
    if let Some(edge) = thread_map.edge(&email.id) {
        if !edge.omit_references {
            if let Some(parent) = thread_map.email(&edge.parent) {
                message.in_reply_to(&message_id_for(scenario_id, parent));
            }
            let references = thread_map
                .ancestors(&email.id)
                .iter()
                .map(|ancestor| message_id_for(scenario_id, ancestor))
                .collect::<Vec<_>>();
            message.references(&references);
        }
    }
    if plan.shape == BodyShape::Plain {
        message.mime_text(transfer);
        for (name, value) in &plan.extra_headers {
            message.raw_header(name, value);
        }
        message.text_body(&composed, transfer);
    } else {
        for (name, value) in &plan.extra_headers {
            message.raw_header(name, value);
        }
        message.body_part(build_part(
            world, thread_map, subjects, email, plan, &subject, &composed, transfer, bodies,
        ));
    }

    EmittedMessage {
        email_id: email.id.clone(),
        subject,
        body: composed,
        message_id,
        transfer,
        shape: plan.shape.clone(),
        zone_offset_secs: dates::local_offset_at(email.date, zone).local_minus_utc(),
        bytes: message.render(),
        mailbox: mailbox_of(world, email),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_part(
    world: &World,
    thread_map: &ThreadMap,
    subjects: &BTreeMap<String, String>,
    email: &Email,
    plan: &MailPlan,
    subject: &str,
    composed: &str,
    transfer: super::encode::TransferEncoding,
    bodies: &BTreeMap<String, FrozenBody>,
) -> Part {
    let scenario = world.meta.scenario_id.as_str();
    let text = || Part::Text {
        body: composed.to_string(),
        encoding: transfer,
    };
    // The one HTML construction point: quoted-printable on the wire
    // (the real-world HTML convention; only `=` needs escaping and
    // long template lines soft-wrap). Selection resolves encodability
    // before the template render, so the requested charset always
    // encodes here; the utf-8 fallback is the safety net that keeps
    // bytes, MIME label, and meta in agreement for direct callers.
    // The no-trailing-LF contract trims the source's final newline at
    // render time.
    let html_part = |source: &str, requested: HtmlShapeCharset| {
        let encoded = match requested {
            HtmlShapeCharset::Windows1252 => encode_windows_1252(source),
            HtmlShapeCharset::Utf8 => None,
        };
        match encoded {
            Some(bytes) => Part::Html {
                body: bytes,
                charset: HtmlShapeCharset::Windows1252.mime_label().to_string(),
                encoding: TransferEncoding::QuotedPrintable,
            },
            None => Part::Html {
                body: source.as_bytes().to_vec(),
                charset: HtmlShapeCharset::Utf8.mime_label().to_string(),
                encoding: TransferEncoding::QuotedPrintable,
            },
        }
    };
    let attachment_parts = || {
        email
            .attachments
            .iter()
            .map(|attachment| Part::Attachment {
                filename: attachment.filename.clone(),
                mime: attachment.mime.clone(),
                payload: attachment_payload(attachment.size_kb),
            })
            .collect::<Vec<_>>()
    };
    match &plan.shape {
        BodyShape::Plain => text(),
        BodyShape::Calendar(method) => Part::Multipart {
            subtype: MultipartSubtype::Alternative,
            report_type: None,
            boundary: boundary(scenario, &email.id, "alt"),
            parts: vec![text(), calendar_part(world, email, *method, subject)],
        },
        BodyShape::Attachments => Part::Multipart {
            subtype: MultipartSubtype::Mixed,
            report_type: None,
            boundary: boundary(scenario, &email.id, "mixed"),
            parts: std::iter::once(text()).chain(attachment_parts()).collect(),
        },
        BodyShape::CalendarAndAttachments(method) => {
            let mut parts = vec![Part::Multipart {
                subtype: MultipartSubtype::Alternative,
                report_type: None,
                boundary: boundary(scenario, &email.id, "alt"),
                parts: vec![text(), calendar_part(world, email, *method, subject)],
            }];
            parts.extend(attachment_parts());
            Part::Multipart {
                subtype: MultipartSubtype::Mixed,
                report_type: None,
                boundary: boundary(scenario, &email.id, "mixed"),
                parts,
            }
        }
        BodyShape::HtmlAlternative { html, charset } => {
            debug_assert!(
                email.attachments.is_empty(),
                "html shapes never dress attachment mail: {} carries {} attachments",
                email.id,
                email.attachments.len()
            );
            Part::Multipart {
                subtype: MultipartSubtype::Alternative,
                report_type: None,
                boundary: boundary(scenario, &email.id, "alt"),
                parts: vec![text(), html_part(html, *charset)],
            }
        }
        BodyShape::HtmlOnly { html, charset } => {
            debug_assert!(
                email.attachments.is_empty(),
                "html shapes never dress attachment mail: {} carries {} attachments",
                email.id,
                email.attachments.len()
            );
            html_part(html, *charset)
        }
        BodyShape::DsnReport { wrapped } => {
            let mta_domain = sender_domain(&email.sender.address).to_string();
            let wrapped_email = world
                .emails
                .iter()
                .find(|candidate| &candidate.id == wrapped);
            let Some(wrapped_email) = wrapped_email else {
                return text();
            };
            let mut parts = vec![
                text(),
                Part::DeliveryStatus {
                    body: delivery_status_body(wrapped_email, &mta_domain, email.dsn.as_ref()),
                },
            ];
            if let Some(body) = bodies.get(&wrapped_email.id) {
                let wrapped_plan = headers::plan_for(world, wrapped_email);
                let wrapped_envelope = plan_envelope(wrapped_email, &wrapped_plan);
                parts.push(Part::Rfc822 {
                    bytes: build_planned(
                        world,
                        thread_map,
                        subjects,
                        wrapped_email,
                        body,
                        &wrapped_plan,
                        bodies,
                        &wrapped_envelope,
                    )
                    .bytes,
                });
            }
            Part::Multipart {
                subtype: MultipartSubtype::Report,
                report_type: Some("delivery-status".to_string()),
                boundary: boundary(scenario, &email.id, "report"),
                parts,
            }
        }
    }
}

fn calendar_part(world: &World, email: &Email, method: CalendarMethod, subject: &str) -> Part {
    Part::Calendar {
        body: ical::render(world, email, method, subject),
        method: ical::method_word(method).to_string(),
    }
}

/// The frozen bodies already carry the minted OTP code (the generator
/// anchors it); injection is the fallback for a body that lost it —
/// the code lands as its own paragraph after the first sentence.
fn ensure_otp(composed: String, code: &str, format: crate::schema::OtpFormat) -> String {
    if otp_code_present(&composed, code, format) {
        return composed;
    }
    let insert_after = composed
        .find(['.', '!', '?'])
        .and_then(|at| {
            let rest = &composed[at + 1..];
            rest.starts_with(|c: char| c.is_whitespace()).then(|| {
                at + 1
                    + rest
                        .find(|c: char| !c.is_whitespace())
                        .unwrap_or(rest.len())
            })
        })
        .unwrap_or(composed.len());
    format!(
        "{}\n\n{code}\n\n{}",
        composed[..insert_after].trim_end(),
        composed[insert_after..].trim_start()
    )
}

/// Body text plus the RFC 3676 signature delimiter when a signature
/// exists. The degraded pipeline folds the signature into the body
/// (realify's debris variants) and passes `signature: None` here —
/// exactly one delimiter may ever reach the wire per message. The
/// manifest's mention scan composes the same text; mirror any change
/// here there or the scan reads a different mail than emission writes.
fn compose_body(body: &FrozenBody) -> String {
    match body.signature.as_deref() {
        Some(signature) if !signature.is_empty() => {
            format!("{}\n-- \n{}", body.body, signature)
        }
        _ => body.body.clone(),
    }
}

/// The composed body text of every frozen body (see [`compose_body`]),
/// keyed by email id — the text map the manifest's mention scan
/// consumes.
pub fn composed_bodies(bodies: &BTreeMap<String, FrozenBody>) -> BTreeMap<String, String> {
    bodies
        .iter()
        .map(|(id, body)| (id.clone(), compose_body(body)))
        .collect()
}

fn participant_addresses(participants: &[Participant]) -> Vec<Address> {
    participants.iter().map(participant_address).collect()
}

fn participant_address(participant: &Participant) -> Address {
    Address {
        display: if participant.alias.is_empty() {
            None
        } else {
            Some(participant.alias.clone())
        },
        email: participant.address.clone(),
    }
}
