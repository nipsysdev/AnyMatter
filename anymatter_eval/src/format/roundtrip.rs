//! Round-trip validation: parse every emitted message with
//! mail-parser and assert the wire decodes back to the world truth.
//! Covers (a) decoded Subject equality, (b) Date instant equality,
//! (c) the parent-edge graph — omit_references edges absent on the
//! wire, everything else equal, roots and singletons headerless —
//! plus decoded-body and Message-ID equality and the mbox layer.
//! `validate_structure` adds the per-type matrix checks: DSN report
//! anatomy, calendar method agreement, one-click strings, A-R
//! outcomes, and the ESP envelope split.

use super::emit::EmittedCorpus;
use super::emit::EmittedMessage;
use super::headers::{is_dsn, is_esp_mail, is_ooo, pick_wrapped};
use super::mbox_io::read_mboxrd;
use super::threading::{message_id_for, sender_domain, ThreadMap};
use crate::generate::validate::otp_code_present;
use crate::schema::{Email, OtpPlacement, ThreadKind, World};
use mail_parser::{MessageParser, MimeHeaders};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct RoundtripFailure {
    pub email_id: String,
    pub detail: String,
}

pub fn validate(
    world: &World,
    emitted: &[super::emit::EmittedMessage],
) -> Result<(), Vec<RoundtripFailure>> {
    let scenario_id = world.meta.scenario_id.as_str();
    let emails: BTreeMap<&str, &crate::schema::Email> = world
        .emails
        .iter()
        .map(|email| (email.id.as_str(), email))
        .collect();
    let thread_map = ThreadMap::new(world);
    let mut failures = Vec::new();

    for message in emitted {
        let Some(email) = emails.get(message.email_id.as_str()).copied() else {
            failures.push(failure(
                &message.email_id,
                "emitted message has no email in the world",
            ));
            continue;
        };
        let Some(parsed) = MessageParser::default().parse(&message.bytes) else {
            failures.push(failure(&message.email_id, "message does not parse"));
            continue;
        };

        // mail-parser decodes an empty Subject header (the pinned-empty
        // subject shape) as None — same information as "".
        let decoded = parsed.subject().unwrap_or_default();
        if decoded != message.subject {
            failures.push(failure(
                &message.email_id,
                format!(
                    "decoded subject {:?} != expected {:?}",
                    parsed.subject(),
                    message.subject
                ),
            ));
        }
        // mail-parser strips the angle brackets from Message-ID.
        let minted_bare = message
            .message_id
            .trim_start_matches('<')
            .trim_end_matches('>');
        match parsed.message_id() {
            Some(id) if id == minted_bare => {}
            other => failures.push(failure(
                &message.email_id,
                format!(
                    "wire Message-ID {other:?} != minted {:?}",
                    message.message_id
                ),
            )),
        }
        let wire_instant = parsed.date().map(|date| date.to_timestamp());
        if wire_instant != Some(email.date.timestamp()) {
            failures.push(failure(
                &message.email_id,
                format!(
                    "parsed Date instant {wire_instant:?} != world instant {}",
                    email.date.timestamp()
                ),
            ));
        }
        match parsed.body_text(0) {
            Some(text) if text == message.body => {}
            other => failures.push(failure(
                &message.email_id,
                format!(
                    "decoded body {:?} != composed body {:?}",
                    other.map(|text| text.into_owned()),
                    message.body
                ),
            )),
        }

        let in_reply_to = raw_msg_ids(parsed.header_raw("In-Reply-To"));
        let references = raw_msg_ids(parsed.header_raw("References"));
        match thread_map.edge(&message.email_id) {
            Some(edge) if edge.omit_references => {
                if !in_reply_to.is_empty() || !references.is_empty() {
                    failures.push(failure(
                        &message.email_id,
                        "omit_references edge carries threading headers on the wire",
                    ));
                }
            }
            Some(edge) => {
                let expected_in_reply_to = thread_map
                    .email(&edge.parent)
                    .map(|parent| vec![message_id_for(scenario_id, parent)]);
                if Some(&in_reply_to) != expected_in_reply_to.as_ref() {
                    failures.push(failure(
                        &message.email_id,
                        format!(
                            "In-Reply-To {in_reply_to:?} != expected {:?}",
                            expected_in_reply_to.unwrap_or_default()
                        ),
                    ));
                }
                let expected_references = thread_map
                    .ancestors(&message.email_id)
                    .iter()
                    .map(|ancestor| message_id_for(scenario_id, ancestor))
                    .collect::<Vec<_>>();
                if references != expected_references {
                    failures.push(failure(
                        &message.email_id,
                        format!(
                            "References {references:?} != expected chain {expected_references:?}"
                        ),
                    ));
                }
            }
            None => {
                if !in_reply_to.is_empty() || !references.is_empty() {
                    failures.push(failure(
                        &message.email_id,
                        "root email carries threading headers on the wire",
                    ));
                }
            }
        }
        if let Some(thread) = world.threads.iter().find(|t| t.id == email.thread) {
            if matches!(
                thread.kind,
                ThreadKind::Singleton | ThreadKind::SubjectCollision
            ) && (!in_reply_to.is_empty() || !references.is_empty())
            {
                failures.push(failure(
                    &message.email_id,
                    format!("{:?} thread carries threading headers", thread.kind),
                ));
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

/// Reader-vs-writer agreement at the container layer, for both mbox
/// files: same message count per mailbox, and each read-back message
/// equals its emitted bytes after the single-trailing-LF normalization
/// both layers share.
pub fn validate_mbox_roundtrip(corpus: &EmittedCorpus) -> Result<(), String> {
    let mut archive = Vec::new();
    let mut sent = Vec::new();
    for message in &corpus.messages {
        match message.mailbox {
            super::emit::Mailbox::Archive => archive.push(message),
            super::emit::Mailbox::Sent => sent.push(message),
        }
    }
    validate_mbox_blob("corpus.mbox", &corpus.mbox, &archive)?;
    validate_mbox_blob("sent.mbox", &corpus.sent_mbox, &sent)
}

fn validate_mbox_blob(
    label: &str,
    blob: &[u8],
    messages: &[&super::emit::EmittedMessage],
) -> Result<(), String> {
    let read = read_mboxrd(blob)?;
    if read.len() != messages.len() {
        return Err(format!(
            "{label}: {} messages in the mbox, {} emitted",
            read.len(),
            messages.len()
        ));
    }
    for (read, message) in read.iter().zip(messages) {
        let mut expected = message.bytes.clone();
        while expected.last() == Some(&b'\n') {
            expected.pop();
        }
        expected.push(b'\n');
        if read.bytes != expected {
            return Err(format!(
                "{label}: message {} differs after the mbox round-trip",
                message.email_id
            ));
        }
    }
    Ok(())
}

/// Matrix-level checks over every emitted message: the per-type header
/// families and MIME shapes the fixture table pins in bulk.
pub fn validate_structure(
    world: &World,
    emitted: &[EmittedMessage],
) -> Result<(), Vec<RoundtripFailure>> {
    let scenario_id = world.meta.scenario_id.as_str();
    let emails: BTreeMap<&str, &Email> = world
        .emails
        .iter()
        .map(|email| (email.id.as_str(), email))
        .collect();
    let mut failures = Vec::new();

    for message in emitted {
        let Some(email) = emails.get(message.email_id.as_str()).copied() else {
            continue;
        };
        let Some(parsed) = MessageParser::default().parse(&message.bytes) else {
            failures.push(failure(&message.email_id, "message does not parse"));
            continue;
        };

        if email.flags.is_mailing_list {
            match header_trimmed(&parsed, "List-Unsubscribe-Post") {
                Some("List-Unsubscribe=One-Click") => {}
                other => failures.push(failure(
                    &message.email_id,
                    format!("List-Unsubscribe-Post must be the exact RFC 8058 pair, got {other:?}"),
                )),
            }
            if header_trimmed(&parsed, "List-Id").is_none() {
                failures.push(failure(&message.email_id, "list mail lacks List-Id"));
            }
        }

        if let Some(otp) = &email.otp {
            let code = crate::generate::compile::mint_otp(scenario_id, &email.id, otp.format);
            let target_ok = match otp.placement {
                OtpPlacement::Subject => otp_code_present(&message.subject, &code, otp.format),
                OtpPlacement::Body => otp_code_present(&message.body, &code, otp.format),
            };
            if !target_ok {
                failures.push(failure(
                    &message.email_id,
                    format!(
                        "minted OTP code {code} missing from its {:?}",
                        otp.placement
                    ),
                ));
            }
        }

        let from_domain = parsed
            .from()
            .and_then(|address| match address {
                mail_parser::Address::List(list) => list.first(),
                mail_parser::Address::Group(groups) => {
                    groups.first().and_then(|group| group.addresses.first())
                }
            })
            .and_then(|addr| addr.address.as_deref())
            .map(|address| sender_domain(address).to_string())
            .unwrap_or_default();
        match header_trimmed(&parsed, "Authentication-Results") {
            Some(results) if is_esp_mail(world, email) => {
                if !results.contains("dkim=pass") || !results.contains("dmarc=pass") {
                    failures.push(failure(
                        &message.email_id,
                        format!("ESP mail A-R must pass, got {results:?}"),
                    ));
                }
            }
            Some(results) if email.flags.spam => {
                if !results.contains("dkim=fail") || !results.contains("dmarc=fail") {
                    failures.push(failure(
                        &message.email_id,
                        format!("spam A-R must fail, got {results:?}"),
                    ));
                }
            }
            Some(results) => {
                failures.push(failure(
                    &message.email_id,
                    format!("unexpected Authentication-Results: {results:?}"),
                ));
            }
            None => {
                if is_esp_mail(world, email) {
                    failures.push(failure(&message.email_id, "ESP mail lacks A-R"));
                }
                if email.flags.spam && !stable_parity(scenario_id, &email.id) {
                    failures.push(failure(&message.email_id, "spam mail lost its fail A-R"));
                }
            }
        }
        if is_esp_mail(world, email) {
            let return_path_domain = header_trimmed(&parsed, "Return-Path")
                .and_then(|value| value.split('@').next_back().map(str::to_string))
                .unwrap_or_default();
            if return_path_domain == from_domain || return_path_domain.is_empty() {
                failures.push(failure(
                    &message.email_id,
                    format!(
                        "ESP envelope split missing: Return-Path domain {return_path_domain:?} == From domain {from_domain:?}"
                    ),
                ));
            }
        } else if let Some(return_path) = header_trimmed(&parsed, "Return-Path") {
            let same_mailbox = return_path
                .trim_start_matches('<')
                .trim_end_matches('>')
                .split_once('@')
                .is_some_and(|(_, domain)| domain == from_domain);
            if !same_mailbox && return_path != "<>" {
                failures.push(failure(
                    &message.email_id,
                    format!("non-ESP Return-Path {return_path:?} diverges from From domain"),
                ));
            }
        }

        if is_ooo(email) && header_trimmed(&parsed, "Auto-Submitted") != Some("auto-replied") {
            failures.push(failure(&message.email_id, "OOO mail lacks auto-replied"));
        }
        if is_dsn(email) {
            failures.extend(validate_dsn(world, email, &parsed, &message.email_id));
        }
        if email.method.is_some() {
            failures.extend(validate_calendar(&parsed, &message.email_id));
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

/// mail-parser leaves message/delivery-status unparsed (raw bytes in
/// the attachment list) but nests message/rfc822 via `.message()`.
fn validate_dsn(
    world: &World,
    email: &Email,
    parsed: &mail_parser::Message<'_>,
    email_id: &str,
) -> Vec<RoundtripFailure> {
    let mut failures = Vec::new();
    let delivery = parsed
        .attachments()
        .find(|part| part.is_content_type("message", "delivery-status"));
    let Some(delivery) = delivery else {
        return vec![failure(email_id, "DSN lacks message/delivery-status part")];
    };
    let status = String::from_utf8_lossy(delivery.contents());
    for needle in ["Reporting-MTA: dns;", "Action: failed", "Status: 5.1.1"] {
        if !status.contains(needle) {
            failures.push(failure(
                email_id,
                format!("delivery-status block misses {needle:?}"),
            ));
        }
    }
    let Some(wrapped) = pick_wrapped(world, email) else {
        return failures;
    };
    let Some(inner_part) = parsed.attachments().find(|part| part.is_message()) else {
        failures.push(failure(email_id, "DSN lacks message/rfc822 part"));
        return failures;
    };
    let Some(inner) = inner_part.message() else {
        failures.push(failure(email_id, "embedded rfc822 part does not parse"));
        return failures;
    };
    if inner.subject().is_none() {
        failures.push(failure(email_id, "wrapped message lacks a Subject"));
    }
    let inner_list_id = inner.header_raw("List-Id").map(str::trim);
    if wrapped.flags.is_mailing_list && inner_list_id.is_none() {
        failures.push(failure(
            email_id,
            "wrapped list newsletter lost its List-Id inside the rfc822 copy",
        ));
    }
    failures
}

fn validate_calendar(parsed: &mail_parser::Message<'_>, email_id: &str) -> Vec<RoundtripFailure> {
    let Some(calendar) = parsed
        .attachments()
        .find(|part| part.is_content_type("text", "calendar"))
    else {
        return vec![failure(email_id, "calendar mail lacks text/calendar part")];
    };
    let method_param = calendar
        .content_type()
        .and_then(|ct| ct.attribute("method"))
        .map(str::to_string);
    let body = String::from_utf8_lossy(calendar.contents());
    let method_property = body
        .lines()
        .find_map(|line| line.strip_prefix("METHOD:"))
        .map(str::to_string);
    match (method_param, method_property) {
        (Some(param), Some(property)) if param == property => Vec::new(),
        (param, property) => vec![failure(
            email_id,
            format!("calendar method param {param:?} != METHOD property {property:?}"),
        )],
    }
}

fn stable_parity(scenario_id: &str, email_id: &str) -> bool {
    crate::generate::stable_hash(&["ar-outcome", scenario_id, email_id]).is_multiple_of(2)
}

/// A plain fn so the returned borrow outlives the closure call.
fn header_trimmed<'m>(parsed: &'m mail_parser::Message<'m>, name: &'m str) -> Option<&'m str> {
    parsed.header_raw(name).map(str::trim)
}

fn failure(email_id: &str, detail: impl Into<String>) -> RoundtripFailure {
    RoundtripFailure {
        email_id: email_id.to_string(),
        detail: detail.into(),
    }
}

fn raw_msg_ids(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        ids.push(rest[start..start + end + 1].to_string());
        rest = &rest[start + end + 1..];
    }
    ids
}
