//! The build-time HTML fairness door: every html-only corpus mail is
//! pushed through the exact conversion AnyMatter runs (the shared
//! `anymatter_body` cascade — genuine-plain scan, DOM quote cut,
//! html2text, reply strip), and every fact readable in the composed
//! text must still be readable in the converted text. A lost fact is
//! a template bug, not a realism choice: the check names the mail and
//! the fact so the dressing template gets fixed, never the corpus
//! graded around the loss.
//!
//! Realistic conversion junk is not cleaned: link footnotes, button
//! URLs, surfaced preheaders, and table strokes stay in the converted
//! text; matching normalizes only whitespace and table strokes.

use crate::format::emit::EmittedCorpus;
use crate::generate::validate::bounded_hits;
use crate::manifest::{body_mention_rows, resolved_value, text_names_entity};
use crate::schema::{Email, World};
use anymatter_body::{first_plain_text, html_body_text, strip_quoted};
use mail_parser::MessageParser;
use std::fmt;

/// One fact the composed text carries but the converted text lost.
#[derive(Debug, PartialEq, Eq)]
pub struct DoorFailure {
    pub email_id: String,
    pub fact: String,
}

impl fmt::Display for DoorFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: fact unreadable after HTML conversion: {}",
            self.email_id, self.fact
        )
    }
}

/// Run the door over a rendered corpus. Only html-only mails pass
/// through the conversion (a genuine text/plain part carries its own
/// facts verbatim); every other mail is out of scope. Unparseable
/// bytes are the round-trip layer's contract, not this check's.
pub fn door_check(world: &World, corpus: &EmittedCorpus) -> Vec<DoorFailure> {
    let mut failures = Vec::new();
    for message in &corpus.messages {
        let Some(parsed) = MessageParser::default().parse(&message.bytes) else {
            continue;
        };
        if first_plain_text(&parsed).is_some() {
            continue;
        }
        // The app path for an html-only mail: no genuine plain part,
        // so the HTML branch — never mail-parser's body_text, which
        // fabricates a tag-stripped rendering of html-only mail.
        let Some(html_text) = html_body_text(&parsed) else {
            continue;
        };
        let converted = strip_quoted(&html_text);
        let composed = message.body.as_str();
        let Some(email) = world
            .emails
            .iter()
            .find(|email| email.id == message.email_id)
        else {
            continue;
        };
        check_value_facts(world, email, composed, &converted, &mut failures);
        check_mention_facts(world, email, composed, &converted, &mut failures);
    }
    failures
}

/// Every value fact whose canonical form the composed text carries
/// must still be readable in the converted text.
fn check_value_facts(
    world: &World,
    email: &Email,
    composed: &str,
    converted: &str,
    failures: &mut Vec<DoorFailure>,
) {
    for value_ref in &email.value_refs {
        let Ok(value) = resolved_value(world, value_ref) else {
            continue;
        };
        let canonical = value.canonical();
        if readable(composed, &canonical) && !readable(converted, &canonical) {
            failures.push(DoorFailure {
                email_id: email.id.clone(),
                fact: format!("value {} \"{canonical}\"", value_ref.key),
            });
        }
    }
}

/// Every mention fact the composed text names (declared prose
/// mentions plus the greeting/sign-off region rows the manifest
/// scan derives) must still be named in the converted text.
fn check_mention_facts(
    world: &World,
    email: &Email,
    composed: &str,
    converted: &str,
    failures: &mut Vec<DoorFailure>,
) {
    let Ok(rows) = body_mention_rows(world, email, composed) else {
        return;
    };
    for (entity_id, surface) in rows {
        let composed_named =
            text_names_entity(world, &normalized(composed), entity_id).unwrap_or(false);
        if !composed_named {
            continue;
        }
        let converted_named =
            text_names_entity(world, &normalized(converted), entity_id).unwrap_or(false);
        if !converted_named {
            failures.push(DoorFailure {
                email_id: email.id.clone(),
                fact: format!("mention of {entity_id} ({surface})"),
            });
        }
    }
}

/// Whether `needle` stays readable in `haystack` after the
/// normalization both sides share.
fn readable(haystack: &str, needle: &str) -> bool {
    bounded_hits(&normalized(haystack), &normalized(needle), true) > 0
}

/// The shared matching form: html2text draws receipt tables as
/// fixed-width columns with box-drawing separators, so a fact reads
/// "Montant: │1 240,50 EUR" on the converted side and
/// "Montant: 1 240,50 EUR" in the composed text. The strokes are pure
/// structure — drop them, then collapse every whitespace run to one
/// space so bounded token matching sees the same token string on both
/// sides.
fn normalized(text: &str) -> String {
    let without_strokes: String = text
        .chars()
        .filter(|ch| !('\u{2500}'..='\u{257F}').contains(ch))
        .collect();
    without_strokes
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
