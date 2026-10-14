//! Layer 1 model extraction: one SwiftLM call per message turning the
//! body into a small JSON fact sheet, parsed through the shared
//! strict→lenient→repair ladder with one bounded retry, span-verified
//! against the body (quoted names must occur in the message — a name
//! the body never states is a fabrication and is dropped), and mapped
//! to `Fact` rows for `record_model_facts`. The LLM is injected as a
//! closure, so unit tests run fakes and no network touches this
//! module; the worker wires `complete_with_messages` in and owns
//! finish-reason discipline.
//!
//! PRIVACY: prompts and raw outputs are message-derived — they reach
//! only the local model and the store; errors and telemetry are fixed
//! code strings and counts, never content.

use std::fmt;

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use crate::mlx::json::{parse_model_json, strip_markdown_fences, strip_think_spans, LadderRung};
use crate::store::facts::{EvidenceSpan, Fact, FactStatus};
use crate::store::ledger::{GESTURE_CATEGORIES, TYPE_CATEGORIES};

pub(crate) const EXTRACTION_VERSION: u64 = 4;

const EXTRACTION_BODY_CAP: usize = 8_000;
const MAX_QUOTED_NAME_WORDS: usize = 10;
const MAX_TOPICS: usize = 3;

pub(crate) const KIND_MESSAGE_META: &str = "message_meta";
const KIND_TOPIC: &str = "topic";
const KIND_TRANSACTION: &str = "transaction";
const KIND_SALUTATION_NAME: &str = "salutation_name";
const KIND_SIGNATURE_NAME: &str = "signature_name";
const PREDICATE_MENTION: &str = "mention";
pub(crate) const PREDICATE_SENDER_CLASS: &str = "sender_class";

pub(crate) const SENDER_CLASSES: [&str; 4] = ["person", "business", "system", "newsletter"];

/// Near-menu sender_class answers the model really emits for machine
/// senders, each mapping onto one legal class. Exact strings only —
/// a value with no menu slot and no alias still fails the menu check.
const SENDER_CLASS_ALIASES: [(&str, &str); 2] =
    [("mailing-list", "system"), ("auto-reply", "system")];

const SYSTEM_PROMPT: &str = "\
You extract structured facts from one email message. Reply with a single JSON object of exactly this shape:

{\"language\": \"en\", \"sender_class\": \"person\", \"salutation_name\": null, \"signature_name\": null, \"topics\": null, \"transaction_kind\": null, \"type\": \"personal\", \"gesture\": null}

Field semantics:
- language: the ISO 639-1 two-letter code of the language the message body is written in (\"en\", \"fr\", ...). Always answer this field; an empty string is never valid.
- sender_class: the kind of sender — one of \"person\", \"business\", \"system\", \"newsletter\". A named individual writing their own mail is \"person\" even from a company address; \"business\" is corporate machine-sent mail (receipts, notifications, no-reply senders). Always answer this field; an empty string is never valid.
- salutation_name: the personal name of the person the greeting addresses (the To: recipient) — given name and/or family name, quoted verbatim from the greeting line, at most 10 consecutive words, WITHOUT courtesy titles (\"Ms Besty\" → \"Besty\"). This includes a company greeting its recipient by their account name (\"Bonjour Alex Salinas,\" → \"Alex Salinas\"). The greeting word itself is not a name (\"Bonjour,\" alone → null). The value must read as a person's name, never a description or collective phrase (\"les jeunes mariés\", \"Chère cliente\", \"Hello everyone\" → null). When the greeting DOES name a person, extract that name decisively; abstain only when it names no one. null = the greeting names no specific person; never invent.
- signature_name: the personal name of the human who wrote and signs the message (the From: sender) — given name and/or family name, quoted verbatim from the sign-off, at most 10 consecutive words, WITHOUT courtesy titles or roles (\"Ms. Besty (manager)\" → \"Besty\"). A name that appears only in the greeting line or in an account/identification line is NOT a signature. Teams, brands, companies, agencies, mascots, and sign-off phrases are NOT personal names (\"L'équipe Malt\", \"ChopValue Team\", \"DEPT Agency\", \"Duo the Owl\", \"Bonne route\" → null). When a signature block lists several people, use the one whose name stands nearest the closing phrase. When a human signs with their personal name, extract it decisively; null = no human personal name signs the message; never invent.
- topics: up to three short free-form labels for what the message is about; null = the message does not explicitly state it; never invent. The Subject line may seed topics when the body itself states none (a thread reply's subject names what the thread is about).
- transaction_kind: the transaction this very message records — one of \"purchase\", \"bill\", \"booking\", \"shipping\", \"reservation\", \"subscription\", \"none\". Only a completed transaction (receipt, invoice, booking confirmation, delivery, refund) counts; marketing, promotion, or pre-order announcements are \"none\". An invoice or a payment reminder IS a \"bill\" — answer it decisively. null = uncertain; prefer null over guessing.
- type: the kind of message — one of \"newsletter\", \"verification-code\", \"receipt\", \"auto-reply\", \"bounce\", \"notification\", \"mailing-list\", \"calendar\", \"personal\". newsletter = a bulk publication sent to many recipients; verification-code = a login/verification code message; receipt = records a completed transaction (order, shipping, invoice, statement); auto-reply = an automatic human-facing reply (vacation notice, acknowledgement bot); bounce = a delivery failure report; notification = another machine-generated notice (alert, social notification, service message); mailing-list = a message from a group discussion list; calendar = a meeting invite or scheduling message; personal = a human writing to a human — the catch-all when nothing machine-shaped applies. Always answer this field; when nothing machine-shaped applies, answer \"personal\".
- gesture: null OR one of \"thank-you\", \"congratulations\", \"well-wishes\" — answer only when type is \"personal\" AND the message is gesture-only content: a short reply that adds nothing but the gesture — pure thanks, congratulations, or good-wishes; no substance, no question, no task, nothing to act on. The Subject line does NOT matter: a \"RE: ...\" thread reply whose body is only \"Merci !\" is a thank-you gesture; it still gets type \"personal\" and still belongs to its matter thread. A message that also carries substance is NOT a gesture. An attachment (document, photo, file) counts as substance — a message carrying one is never a bare gesture. When unsure, null. null is the default.

Extract only what is explicitly stated in the message; when a field is not explicitly stated, answer null. Never use empty strings.

Output only the raw JSON object. No markdown fences, no backticks, no commentary.";

const FEWSHOT_PERSON_USER: &str = "\
From: marie@dupont.example
Subject: Lunch next week?

Hello Marie,

It was great seeing you at the conference. Are you free for lunch next Thursday?

Best regards,
Ms. Marie Dupont (Community Manager)
Sent by The Rust Team";

const FEWSHOT_PERSON_ASSISTANT: &str = r#"{"language":"en","sender_class":"person","salutation_name":"Marie","signature_name":"Marie Dupont","topics":["lunch","conference"],"transaction_kind":null,"type":"personal","gesture":null}"#;

const FEWSHOT_NEWSLETTER_USER: &str = "\
From: team@rust-community.example
Subject: Results of the 2026 community survey

Hello everyone,

Here are the results of our annual community survey. Thank you to the 9 000 developers who responded this year.

Best regards,
The Rust Team";

const FEWSHOT_NEWSLETTER_ASSISTANT: &str = r#"{"language":"en","sender_class":"newsletter","salutation_name":null,"signature_name":null,"topics":["survey","rust community"],"transaction_kind":null,"type":"newsletter","gesture":null}"#;

const FEWSHOT_GESTURE_USER: &str = "\
From: lea@martin.example
Subject: RE: Contrat de location — signature

Merci !

Bien cordialement,
Léa Martin";

const FEWSHOT_GESTURE_ASSISTANT: &str = r#"{"language":"fr","sender_class":"person","salutation_name":null,"signature_name":"Léa Martin","topics":["contrat de location"],"transaction_kind":null,"type":"personal","gesture":"thank-you"}"#;

const FEWSHOT_GESTURE_SUBSTANCE_USER: &str = "\
From: lea@martin.example
Subject: RE: Contrat de location — signature

Merci ! Est-ce que tu peux renvoyer la version corrigée avant vendredi ?

Bien cordialement,
Léa Martin";

const FEWSHOT_GESTURE_SUBSTANCE_ASSISTANT: &str = r#"{"language":"fr","sender_class":"person","salutation_name":null,"signature_name":"Léa Martin","topics":["contrat de location"],"transaction_kind":null,"type":"personal","gesture":null}"#;

/// Four demonstrations on purpose: a personal mail teaching positive
/// extraction (title stripped, team line ignored), a newsletter
/// teaching abstention on both sides, a thread reply teaching the
/// gesture (gesture-only content under a substantive subject, its
/// topic seeded from that subject), and its counterweight — thanks
/// plus a real ask is substance, not a gesture. One-sided examples
/// skew the model toward whatever the single example showed.
const FEWSHOTS: [FewShotPair; 4] = [
    FewShotPair {
        user: FEWSHOT_PERSON_USER,
        assistant: FEWSHOT_PERSON_ASSISTANT,
    },
    FewShotPair {
        user: FEWSHOT_NEWSLETTER_USER,
        assistant: FEWSHOT_NEWSLETTER_ASSISTANT,
    },
    FewShotPair {
        user: FEWSHOT_GESTURE_USER,
        assistant: FEWSHOT_GESTURE_ASSISTANT,
    },
    FewShotPair {
        user: FEWSHOT_GESTURE_SUBSTANCE_USER,
        assistant: FEWSHOT_GESTURE_SUBSTANCE_ASSISTANT,
    },
];

/// Appended as an extra user message on the retry call. Fixed text —
/// never message-derived.
pub(crate) const RETRY_NOTICE: &str = "The previous reply was not a valid JSON object matching the schema. Reply again with only the raw JSON object. No markdown fences, no backticks, no commentary.";

/// The message handed to the model: sender address line, the first
/// recipient address (the person greeted, when anyone is), subject
/// line, an attachment-count line when the message carries
/// attachments, then the body capped to `EXTRACTION_BODY_CAP` chars
/// (truncation is char-boundary safe).
pub(crate) struct ExtractionInput {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) message_id: i64,
    pub(crate) sender: Option<String>,
    pub(crate) recipients: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) body_text: String,
    /// Substance signal for the gesture rule — the attachment COUNT
    /// only, never names (PII law: attachment names are
    /// message-derived). The mirror records no attachment signal
    /// today, so the claim path passes 0.
    pub(crate) attachment_count: u32,
}

/// The model's fact sheet. Decoding is deliberately tolerant of small
/// open-weight quirks: fields may be missing (`serde(default)`),
/// `topics` may arrive as one bare string instead of an array, and a
/// literal "null"/"none" string in a nullable slot is an escape
/// artifact, not a value. `language`/`sender_class` stay required —
/// empty strings fail validation and drive the retry path. `type` and
/// `gesture` are validated against their closed menus in
/// canonicalization: an off-menu or missing answer drops to None
/// without failing the rest of the output.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct ExtractionOutput {
    #[serde(default)]
    pub(crate) language: String,
    #[serde(default)]
    pub(crate) sender_class: String,
    #[serde(default, deserialize_with = "deserialize_nullable_text")]
    pub(crate) salutation_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_text")]
    pub(crate) signature_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_topics")]
    pub(crate) topics: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) transaction_kind: Option<String>,
    #[serde(rename = "type", default)]
    pub(crate) message_type: Option<String>,
    #[serde(default)]
    pub(crate) gesture: Option<String>,
}

/// String-or-null with the "null"/"none" escape artifact mapped to
/// absence.
fn deserialize_nullable_text<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(d)?;
    Ok(raw
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !matches!(s.to_lowercase().as_str(), "null" | "none" | "n/a")))
}

/// The model sometimes answers a single bare string where the schema
/// wants an array of topic labels — accept both shapes.
fn deserialize_topics<'de, D>(d: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(d)?;
    Ok(match value {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim().to_string();
            (!trimmed.is_empty()
                && !matches!(trimmed.to_lowercase().as_str(), "null" | "none" | "n/a"))
            .then(|| vec![trimmed])
        }
        Some(serde_json::Value::Array(items)) => Some(
            items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
        ),
        Some(_) => None,
    })
}

/// Fixed-code LLM failure classes; `Display` is a fixed string, never
/// message-derived text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LlmCallError {
    Retryable,
    Terminal,
}

impl fmt::Display for LlmCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Retryable => "llm call retryable",
            Self::Terminal => "llm call terminal",
        })
    }
}

/// A successful extraction: canonicalized output, the ladder rung that
/// won, whether the retry call produced it, how many fabricated name
/// fields were dropped, how many sender_class aliases were applied,
/// and the raw winning output (store-only).
#[derive(Debug, PartialEq)]
pub(crate) struct ExtractionProduct {
    pub(crate) output: ExtractionOutput,
    pub(crate) rung: LadderRung,
    pub(crate) retried: bool,
    pub(crate) fabrication_attempts: u32,
    pub(crate) sender_class_aliases: u32,
    pub(crate) raw: String,
}

/// The outcomes a worker maps to bookkeeping: a product to land, a
/// parse/schema failure to stamp `terminal_failed` with fail_reason
/// 'parse' (raw preserved for audit), or an LLM failure to handle by
/// class (retryable writes nothing — the message stays claimable).
#[derive(Debug, PartialEq)]
pub(crate) enum ExtractionResult {
    Extracted(Box<ExtractionProduct>),
    ParseTerminal { raw: String },
    Fatal(LlmCallError),
}

pub(crate) struct FewShotPair {
    pub(crate) user: &'static str,
    pub(crate) assistant: &'static str,
}

/// The prompt pieces for one message. `retry_error` (fixed text only,
/// e.g. [`RETRY_NOTICE`]) becomes the extra message of the retry
/// variant; `None` builds the first-attempt variant.
pub(crate) fn extraction_messages(
    input: &ExtractionInput,
    retry_error: Option<&str>,
) -> (&'static str, &'static [FewShotPair], String, Option<String>) {
    (
        SYSTEM_PROMPT,
        &FEWSHOTS,
        document(input),
        retry_error.map(str::to_string),
    )
}

/// Assemble the wire-ordered message list: contract, few-shot pairs,
/// then the document LAST (and the retry error, when present, after
/// it) so the model's next token is the JSON reply.
pub(crate) fn request_messages<'a>(
    system: &'a str,
    fewshots: &'a [FewShotPair],
    document: &'a str,
    retry_error: Option<&'a str>,
) -> Vec<(&'static str, &'a str)> {
    let mut messages = vec![("system", system)];
    for pair in fewshots {
        messages.push(("user", pair.user));
        messages.push(("assistant", pair.assistant));
    }
    messages.push(("user", document));
    if let Some(notice) = retry_error {
        messages.push(("user", notice));
    }
    messages
}

fn document(input: &ExtractionInput) -> String {
    let mut doc = String::new();
    doc.push_str("From: ");
    doc.push_str(input.sender.as_deref().unwrap_or("(unknown)"));
    if let Some(to) = input.recipients.as_deref() {
        doc.push_str("\nTo: ");
        doc.push_str(to);
    }
    doc.push_str("\nSubject: ");
    doc.push_str(input.subject.as_deref().unwrap_or("(none)"));
    if input.attachment_count > 0 {
        doc.push_str("\nAttachments: ");
        doc.push_str(&input.attachment_count.to_string());
    }
    doc.push_str("\n\n");
    doc.extend(input.body_text.chars().take(EXTRACTION_BODY_CAP));
    doc
}

/// Two-attempt extraction around an injected LLM closure. The closure
/// receives the retry notice (fixed text) on the second call — the
/// worker sends it as an extra user message after the document — and
/// returns assistant content only. Finish-reason discipline is the
/// caller's seam: a length-truncated reply must surface from the
/// closure as `Fatal(LlmCallError::Terminal)`, never as ladder input.
/// Both attempts failing the ladder (or the sender_class validation)
/// end in `ParseTerminal` carrying the last raw output for the audit
/// store.
pub(crate) fn extract_with_retry(
    input: &ExtractionInput,
    llm: &mut dyn FnMut(Option<&str>) -> Result<String, LlmCallError>,
) -> ExtractionResult {
    let mut counts = CanonicalizeCounts::default();
    let mut last_raw = String::new();
    for attempt in 0..2u8 {
        let retry_notice = (attempt == 1).then_some(RETRY_NOTICE);
        let raw = match llm(retry_notice) {
            Ok(raw) => raw,
            Err(e) => return ExtractionResult::Fatal(e),
        };
        last_raw = raw;
        if let Some((output, rung)) = parse_and_canonicalize(&last_raw, input, &mut counts) {
            return ExtractionResult::Extracted(Box::new(ExtractionProduct {
                output,
                rung,
                retried: attempt == 1,
                fabrication_attempts: counts.fabrication_attempts,
                sender_class_aliases: counts.sender_class_aliases,
                raw: last_raw,
            }));
        }
    }
    ExtractionResult::ParseTerminal { raw: last_raw }
}

/// Canonicalization counters summed across both attempts.
#[derive(Default)]
struct CanonicalizeCounts {
    fabrication_attempts: u32,
    sender_class_aliases: u32,
}

/// Ladder parse plus every hard guarantee: a sender_class value is
/// first mapped through [`SENDER_CLASS_ALIASES`] (each application
/// counted), and anything still outside the four classes makes the
/// whole output schema-invalid (drives the retry → terminal path),
/// scalar fields are trimmed, topics clamped,
/// `type`/`gesture` filtered to their closed menus (off-menu answers
/// drop to None — the rest of the output still lands), and quoted
/// names span-verified against the body. `None` = the attempt does
/// not count as an extraction.
fn parse_and_canonicalize(
    raw: &str,
    input: &ExtractionInput,
    counts: &mut CanonicalizeCounts,
) -> Option<(ExtractionOutput, LadderRung)> {
    let (mut output, rung) = parse_model_json::<ExtractionOutput>(raw)?;
    output.sender_class = output.sender_class.trim().to_lowercase();
    if let Some((_, to)) = SENDER_CLASS_ALIASES
        .iter()
        .find(|(from, _)| output.sender_class.as_str() == *from)
    {
        output.sender_class = to.to_string();
        counts.sender_class_aliases += 1;
    }
    if !SENDER_CLASSES.contains(&output.sender_class.as_str()) {
        return None;
    }
    if output.language.trim().is_empty() {
        return None;
    }
    output.language = output.language.trim().to_lowercase();
    output.transaction_kind = output
        .transaction_kind
        .map(|kind| kind.trim().to_string())
        .filter(|kind| !kind.is_empty());
    output.message_type = output
        .message_type
        .map(|t| t.trim().to_string())
        .filter(|t| TYPE_CATEGORIES.contains(&t.as_str()));
    output.gesture = output
        .gesture
        .map(|g| g.trim().to_string())
        .filter(|g| GESTURE_CATEGORIES.contains(&g.as_str()))
        .filter(|_| output.message_type.as_deref() == Some("personal"));
    output.topics = output
        .topics
        .map(|topics| {
            topics
                .into_iter()
                .map(|topic| topic.trim().to_string())
                .filter(|topic| !topic.is_empty())
                .take(MAX_TOPICS)
                .collect::<Vec<_>>()
        })
        .filter(|topics| !topics.is_empty());
    verify_quoted_name(
        &mut output.salutation_name,
        &greeting_region(&input.body_text),
        &mut counts.fabrication_attempts,
    );
    verify_quoted_name(
        &mut output.signature_name,
        &signoff_region(&input.body_text),
        &mut counts.fabrication_attempts,
    );
    Some((output, rung))
}

/// Classification of a successful completion's finish_reason:
/// "stop" is the expected label; an absent or unrecognized label is
/// an anomaly to count, never a failure on its own — the parse
/// ladder judges the content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinishNote {
    Stop,
    Absent,
    Unrecognized,
}

/// A successful extraction completion: the content the ladder parses
/// plus the finish-reason classification for telemetry.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LlmOk {
    pub(crate) content: String,
    pub(crate) note: FinishNote,
}

impl std::fmt::Debug for LlmOk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Content is message-derived model output; debug-print only
        // its length so assertion failures stay PII-safe in logs.
        f.debug_struct("LlmOk")
            .field("content_len", &self.content.len())
            .field("note", &self.note)
            .finish()
    }
}

/// Map a non-streaming completion outcome for callers that do not
/// count finish anomalies (filing): delegates to
/// [`completion_to_llm_result_noted`] and drops the note.
pub(crate) fn completion_to_llm_result(
    outcome: Result<crate::mlx::complete::CompletionOutcome, String>,
) -> Result<String, LlmCallError> {
    completion_to_llm_result_noted(outcome).map(|ok| ok.content)
}

/// Map a non-streaming completion outcome into the ladder's LLM-call
/// result: a length-truncated reply is terminal (truncated text is
/// never parser input), any other failure is retryable. A successful
/// reply keeps its finish-reason classification — absent and
/// unrecognized labels still parse, but the caller counts them,
/// because local model servers are known to mislabel completions.
pub(crate) fn completion_to_llm_result_noted(
    outcome: Result<crate::mlx::complete::CompletionOutcome, String>,
) -> Result<LlmOk, LlmCallError> {
    match outcome {
        Ok(outcome) => match outcome.finish_reason.as_deref() {
            Some("length") => Err(LlmCallError::Terminal),
            Some("stop") => Ok(LlmOk {
                content: outcome.content,
                note: FinishNote::Stop,
            }),
            None => Ok(LlmOk {
                content: outcome.content,
                note: FinishNote::Absent,
            }),
            Some(_) => Ok(LlmOk {
                content: outcome.content,
                note: FinishNote::Unrecognized,
            }),
        },
        Err(_) => Err(LlmCallError::Retryable),
    }
}

/// A quoted-name field survives only when it is a short span of the
/// body itself, checked under a French-aware normalization (NFC, case
/// fold, typographic apostrophes to ASCII, whitespace collapsed) so
/// accent, case, and apostrophe variants of the body text all match. A
/// name over ten words, or absent from the body, is a fabrication:
/// nulled and counted. An empty name is plain absence — nulled without
/// counting.
/// Enforce the contract's own words: a salutation name is quoted from
/// the greeting region (first non-empty body lines), a signature name
/// from the sign-off region (trailing non-quoted lines). A span found
/// elsewhere in the message — an account line, the other party's
/// name, a few-shot leak — is fabrication, not evidence.
fn verify_quoted_name(field: &mut Option<String>, region: &str, fabrication_attempts: &mut u32) {
    if let Some(name) = field.take() {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let fabricated = name.split_whitespace().count() > MAX_QUOTED_NAME_WORDS
            || !normalize_for_span(region).contains(&normalize_for_span(name));
        if fabricated {
            *fabrication_attempts += 1;
        } else {
            *field = Some(name.to_string());
        }
    }
}

/// A line that carries visible text: after dropping zero-width /
/// combining / invisible glyphs and punctuation, at least one
/// character remains. Tracking-pixel walls and stray HTML tags are
/// not content — greetings hide below them.
fn contentful(line: &str) -> bool {
    line.chars().any(|c| c.is_alphanumeric())
}

/// The greeting region: the first few visible-content body lines
/// (marketing wrappers can stack several before the real greeting).
fn greeting_region(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .filter(|l| contentful(l))
        .take(8)
        .collect::<Vec<_>>()
        .join("\n")
}

/// The sign-off region: the trailing visible-content, non-quoted
/// lines, in original order (wide enough for a corporate block).
fn signoff_region(body: &str) -> String {
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| contentful(l) && !l.starts_with('>'))
        .collect();
    let start = lines.len().saturating_sub(14);
    lines[start..].join("\n")
}

/// NFC + casefold + typographic-apostrophe + accent-fold + whitespace
/// collapse. Names are the same name with or without diacritics
/// ("Mecrin" ≡ "Mécrin"), so matching — both span verification and
/// grading — folds accents away.
pub(crate) fn normalize_for_span(text: &str) -> String {
    let nfc = text.nfc().collect::<String>();
    let folded: String = nfc
        .nfd()
        .filter(|c| !is_diacritic(*c))
        .collect::<String>()
        .replace('’', "'");
    folded
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_diacritic(c: char) -> bool {
    // combining diacritical marks + spacing modifiers that decompose
    // off letters; the NFC-then-NFD roundtrip leaves base letters
    // intact, so dropping combining marks is enough.
    matches!(c as u32, 0x0300..=0x036F) || matches!(c as u32, 0x1AB0..=0x1AFF)
}

fn candidate_fact(
    kind: &str,
    subject: &str,
    predicate: &str,
    value: &str,
    evidence: Vec<EvidenceSpan>,
) -> Fact {
    Fact {
        kind: kind.to_string(),
        subject: subject.to_string(),
        predicate: predicate.to_string(),
        value: value.to_string(),
        status: FactStatus::Candidate,
        evidence,
    }
}

/// Map a canonicalized output to the facts the store expects:
/// message-scoped meta/topic/transaction facts keyed on the message
/// id, and mention-scoped name facts keyed on the sender address with
/// the quote itself as evidence.
pub(crate) fn facts_for(
    message_id: i64,
    sender: Option<&str>,
    out: &ExtractionOutput,
) -> Vec<Fact> {
    let message_subject = message_id.to_string();
    let mut facts = vec![
        candidate_fact(
            KIND_MESSAGE_META,
            &message_subject,
            "language",
            &out.language,
            Vec::new(),
        ),
        candidate_fact(
            KIND_MESSAGE_META,
            &message_subject,
            PREDICATE_SENDER_CLASS,
            &out.sender_class,
            Vec::new(),
        ),
    ];
    if let Some(kind) = out.transaction_kind.as_deref() {
        facts.push(candidate_fact(
            KIND_TRANSACTION,
            &message_subject,
            "kind",
            kind,
            Vec::new(),
        ));
    }
    for topic in out.topics.iter().flatten() {
        facts.push(candidate_fact(
            KIND_TOPIC,
            &message_subject,
            "topic",
            topic,
            Vec::new(),
        ));
    }
    if let Some(sender) = sender {
        for (kind, name) in [
            (KIND_SALUTATION_NAME, &out.salutation_name),
            (KIND_SIGNATURE_NAME, &out.signature_name),
        ] {
            if let Some(name) = name {
                facts.push(candidate_fact(
                    kind,
                    sender,
                    PREDICATE_MENTION,
                    name,
                    vec![EvidenceSpan {
                        message_id,
                        span: name.clone(),
                    }],
                ));
            }
        }
    }
    facts
}

/// Counts-only extraction telemetry; `line()` output is safe for logs
/// under the PII rule (fixed labels and integers, nothing
/// message-derived).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExtractionTelemetry {
    pub(crate) extracted: u64,
    pub(crate) parse_strict: u64,
    pub(crate) parse_lenient: u64,
    pub(crate) parse_repaired: u64,
    pub(crate) retries: u64,
    pub(crate) fabrication_attempts: u64,
    pub(crate) sender_class_aliases: u64,
    pub(crate) terminal_parse: u64,
    pub(crate) terminal_length: u64,
    pub(crate) transport_terminal: u64,
    pub(crate) finish_absent: u64,
    pub(crate) finish_unrecognized: u64,
}

impl ExtractionTelemetry {
    /// Count one successful completion's finish-reason anomaly.
    pub(crate) fn note_finish(&mut self, note: FinishNote) {
        match note {
            FinishNote::Stop => {}
            FinishNote::Absent => self.finish_absent += 1,
            FinishNote::Unrecognized => self.finish_unrecognized += 1,
        }
    }

    pub(crate) fn line(&self) -> String {
        format!(
            "extraction: extracted={} parse=strict:{} lenient:{} repaired:{} retries={} fabrication_attempts={} sender_class_aliases={} terminal=parse:{} length:{} transport_terminal={} finish=absent:{} unrecognized:{}",
            self.extracted,
            self.parse_strict,
            self.parse_lenient,
            self.parse_repaired,
            self.retries,
            self.fabrication_attempts,
            self.sender_class_aliases,
            self.terminal_parse,
            self.terminal_length,
            self.transport_terminal,
            self.finish_absent,
            self.finish_unrecognized
        )
    }
}

// ---- typed facts (story: typed facts at ingest) ----

pub(crate) const TYPED_KIND_DEADLINE: &str = "deadline";
pub(crate) const TYPED_KIND_AMOUNT: &str = "amount";
pub(crate) const TYPED_KIND_PROMISE: &str = "promise";
pub(crate) const TYPED_KIND_STATUS: &str = "status";
pub(crate) const TYPED_KINDS: [&str; 4] = [
    TYPED_KIND_DEADLINE,
    TYPED_KIND_AMOUNT,
    TYPED_KIND_PROMISE,
    TYPED_KIND_STATUS,
];

/// The typed pass's own generation budget: one array of four-field
/// candidates runs longer than layer1's single object.
pub(crate) const TYPED_FACTS_MAX_TOKENS: u32 = 768;
pub(crate) const TYPED_FACTS_TEMPERATURE: f32 = 0.0;

const TYPED_SPAN_CAP: usize = 500;
const TYPED_VALUE_TEXT_CAP: usize = 200;

const TYPED_SYSTEM_PROMPT: &str = "\
You extract typed facts from one email message. Reply with a single JSON array (possibly empty) of objects of exactly this shape:

[{\"kind\": \"deadline\", \"subject\": \"statement\", \"predicate\": \"balance\", \"span\": \"Your April statement shows a remaining balance of $1,840.00.\", \"value_text\": \"$1,840.00\"}]

Field semantics:
- kind: one of \"deadline\", \"amount\", \"promise\", \"status\". deadline = the message states WHEN something is due or will happen, as a full date with its year. amount = a money figure the message states (balance, price, invoice total, refund). promise = a clause where the writer or another party commits to doing something. status = a clause stating the current state of a thing or effort (approved, shipped, delayed, resolved).
- subject: a short stable label naming WHAT the fact is about — 1 to 3 words, lowercase letters, digits and hyphens only (\"statement\", \"annual-report\", \"rent\"). Use the same label for the same thing throughout a thread.
- predicate: a short stable label naming WHICH aspect of the subject the fact carries — same charset (\"due-date\", \"balance\", \"delivery\"). Keep it consistent across a thread: the same aspect keeps the same label.
- span: a verbatim substring copied word for word from the message body — the clause that states the fact, including its punctuation. Never paraphrase, never assemble from pieces.
- value_text: the exact value phrase inside the span. For a deadline: the raw date exactly as written (\"8 May 2026\", \"10 avril 2025\"). For an amount: the raw figure with its currency exactly as written (\"$1,840.00\", \"1 250,50 €\"). For a promise: the COMPLETE promise clause — the full sentence clause that makes the commitment, word for word, never abbreviated words. For a status: the short status phrase that names the state (\"design approved\", \"invoice paid\").

Rules:
- Extract only what the message explicitly states; never invent. When nothing qualifies, reply [].
- A deadline's date must include its year — skip yearless dates (\"by Friday\", \"next week\", \"avant vendredi\").
- The span must appear in the body exactly as you copy it; anything else is refused.
- Prefer the message's own new statements over text quoted from earlier mail in the thread.

Output only the raw JSON array. No markdown fences, no backticks, no commentary.";

const TYPED_FEWSHOT_BANK_USER: &str = "\
From: billing@meridianbank.example
Subject: Your April statement is ready

Hello Alex,

Your April statement shows a remaining balance of $1,840.00. Please settle it by 8 May 2026 to avoid late fees.

Meridian Bank Billing";

const TYPED_FEWSHOT_BANK_ASSISTANT: &str = r#"[{"kind":"deadline","subject":"statement","predicate":"due-date","span":"Please settle it by 8 May 2026 to avoid late fees.","value_text":"8 May 2026"},{"kind":"amount","subject":"statement","predicate":"balance","span":"Your April statement shows a remaining balance of $1,840.00.","value_text":"$1,840.00"}]"#;

const TYPED_FEWSHOT_PROMISE_USER: &str = "\
From: lea@martin.example
Subject: RE: Contrat de location — signature

Bonjour,

Le brouillon du rapport annuel sera livré avant le 8 mai 2026, comme convenu.

Cordialement,
Léa Martin";

const TYPED_FEWSHOT_PROMISE_ASSISTANT: &str = r#"[{"kind":"promise","subject":"rapport-annuel","predicate":"livraison","span":"Le brouillon du rapport annuel sera livré avant le 8 mai 2026, comme convenu.","value_text":"Le brouillon du rapport annuel sera livré avant le 8 mai 2026"}]"#;

const TYPED_FEWSHOT_STATUS_USER: &str = "\
From: paul@studio.example
Subject: RE: Enseigne — installation

Bonjour,

Petite nouvelle : l'installation de l'enseigne est terminée et la boutique est rouverte.

Paul";

const TYPED_FEWSHOT_STATUS_ASSISTANT: &str = r#"[{"kind":"status","subject":"enseigne","predicate":"installation","span":"l'installation de l'enseigne est terminée et la boutique est rouverte","value_text":"boutique rouverte"}]"#;

const TYPED_FEWSHOT_ABSTAIN_USER: &str = "\
From: sam@corp.example
Subject: Quick question

Hey,

Can we sync sometime next week about the budget? No rush — Wednesday or Thursday would work.

Sam";

const TYPED_FEWSHOT_ABSTAIN_ASSISTANT: &str = "[]";

const TYPED_FEWSHOTS: [FewShotPair; 4] = [
    FewShotPair {
        user: TYPED_FEWSHOT_BANK_USER,
        assistant: TYPED_FEWSHOT_BANK_ASSISTANT,
    },
    FewShotPair {
        user: TYPED_FEWSHOT_PROMISE_USER,
        assistant: TYPED_FEWSHOT_PROMISE_ASSISTANT,
    },
    FewShotPair {
        user: TYPED_FEWSHOT_STATUS_USER,
        assistant: TYPED_FEWSHOT_STATUS_ASSISTANT,
    },
    FewShotPair {
        user: TYPED_FEWSHOT_ABSTAIN_USER,
        assistant: TYPED_FEWSHOT_ABSTAIN_ASSISTANT,
    },
];

/// Appended as an extra user message on the retry call. Fixed text —
/// never message-derived.
pub(crate) const TYPED_RETRY_NOTICE: &str = "The previous reply was not a valid JSON array matching the schema. Reply again with only the raw JSON array. No markdown fences, no backticks, no commentary.";

/// One candidate the model found: what it is, what it is about, and
/// where in the body it says so. `span` must verify against the body
/// (the write-time evidence gate); `value_text` is typed by code, not
/// the model.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct TypedCandidate {
    #[serde(default)]
    pub(crate) kind: String,
    #[serde(default, deserialize_with = "deserialize_nullable_text")]
    pub(crate) subject: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_text")]
    pub(crate) predicate: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_text")]
    pub(crate) span: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_text")]
    pub(crate) value_text: Option<String>,
}

/// A successful typed pass over one message.
#[derive(Debug, PartialEq)]
pub(crate) struct TypedProduct {
    pub(crate) candidates: Vec<TypedCandidate>,
    pub(crate) rung: LadderRung,
    pub(crate) retried: bool,
}

/// The typed pass's outcomes, mapped like [`ExtractionResult`].
#[derive(Debug, PartialEq)]
pub(crate) enum TypedExtractionResult {
    Extracted(TypedProduct),
    ParseTerminal { raw: String },
    Fatal(LlmCallError),
}

/// The prompt pieces for one typed pass. `retry_error` (fixed text
/// only, e.g. [`TYPED_RETRY_NOTICE`]) becomes the extra message of the
/// retry variant; `None` builds the first-attempt variant.
pub(crate) fn typed_facts_messages(
    input: &ExtractionInput,
    retry_error: Option<&str>,
) -> (&'static str, &'static [FewShotPair], String, Option<String>) {
    (
        TYPED_SYSTEM_PROMPT,
        &TYPED_FEWSHOTS,
        typed_document(input),
        retry_error.map(str::to_string),
    )
}

/// The typed document carries only what the pass reads: sender,
/// subject, body. No greeting/signature instructions — the model
/// finds clauses, not names.
fn typed_document(input: &ExtractionInput) -> String {
    let mut doc = String::new();
    doc.push_str("From: ");
    doc.push_str(input.sender.as_deref().unwrap_or("(unknown)"));
    doc.push_str("\nSubject: ");
    doc.push_str(input.subject.as_deref().unwrap_or("(none)"));
    doc.push_str("\n\n");
    doc.extend(input.body_text.chars().take(EXTRACTION_BODY_CAP));
    doc
}

/// Two-attempt typed extraction around an injected LLM closure,
/// mirroring [`extract_with_retry`]: the closure receives the typed
/// retry notice on the second call; both attempts failing the ladder
/// end in `ParseTerminal` carrying the last raw output for telemetry.
/// Unlike layer-1, no span-verified canonicalization runs here — the
/// evidence gate lives at write time, and kind-dispatch typing is the
/// tick's.
pub(crate) fn typed_facts_with_retry(
    llm: &mut dyn FnMut(Option<&str>) -> Result<String, LlmCallError>,
) -> TypedExtractionResult {
    let mut last_raw = String::new();
    for attempt in 0..2u8 {
        let retry_notice = (attempt == 1).then_some(TYPED_RETRY_NOTICE);
        let raw = match llm(retry_notice) {
            Ok(raw) => raw,
            Err(e) => return TypedExtractionResult::Fatal(e),
        };
        last_raw = raw;
        if let Some((candidates, rung)) = parse_typed_candidates(&last_raw) {
            return TypedExtractionResult::Extracted(TypedProduct {
                candidates: canonicalize_typed_candidates(candidates),
                rung,
                retried: attempt == 1,
            });
        }
    }
    TypedExtractionResult::ParseTerminal { raw: last_raw }
}

/// The ladder over a JSON-array reply. The lenient rung brackets the
/// `[`..`]` substring — layer1's brace extraction is object-shaped
/// and never sees an array root.
fn parse_typed_candidates(raw: &str) -> Option<(Vec<TypedCandidate>, LadderRung)> {
    if let Ok(candidates) = serde_json::from_str::<Vec<TypedCandidate>>(raw.trim()) {
        return Some((candidates, LadderRung::Strict));
    }
    let cleaned = strip_markdown_fences(&strip_think_spans(raw.trim()));
    if let Some(start) = cleaned.find('[') {
        if let Some(end) = cleaned.rfind(']') {
            if end > start {
                if let Ok(candidates) =
                    serde_json::from_str::<Vec<TypedCandidate>>(&cleaned[start..=end])
                {
                    return Some((candidates, LadderRung::Lenient));
                }
            }
        }
    }
    let repaired = jsonrepair_rs::jsonrepair(&cleaned).ok()?;
    let value: serde_json::Value = serde_json::from_str(&repaired).ok()?;
    let candidates = serde_json::from_value::<Vec<TypedCandidate>>(value).ok()?;
    Some((candidates, LadderRung::Repaired))
}

/// Lowercase kebab: any non-alphanumeric run folds to one hyphen, so
/// "Annual Report" and "annual_report" land on the same stable label
/// and supersession keys match across messages.
fn normalize_typed_label(raw: &str) -> String {
    let mut label = String::new();
    let mut in_hyphen = true;
    for c in raw.chars().flat_map(|c| c.to_lowercase()) {
        if c.is_ascii_alphanumeric() {
            label.push(c);
            in_hyphen = false;
        } else if !in_hyphen {
            label.push('-');
            in_hyphen = true;
        }
    }
    while label.ends_with('-') {
        label.pop();
    }
    label
}

/// Closed-menu kinds and sane field shapes; an entry that fails any
/// check drops without failing the rest of the array.
fn canonicalize_typed_candidates(candidates: Vec<TypedCandidate>) -> Vec<TypedCandidate> {
    candidates
        .into_iter()
        .filter_map(|mut candidate| {
            candidate.kind = candidate.kind.trim().to_lowercase();
            if !TYPED_KINDS.contains(&candidate.kind.as_str()) {
                return None;
            }
            let subject = normalize_typed_label(candidate.subject.take()?.as_str());
            let predicate = normalize_typed_label(candidate.predicate.take()?.as_str());
            if subject.is_empty() || predicate.is_empty() {
                return None;
            }
            let span = candidate.span.take()?;
            let value_text = candidate.value_text.take()?;
            let (span, value_text) = (span.trim(), value_text.trim());
            if span.is_empty()
                || span.chars().count() > TYPED_SPAN_CAP
                || value_text.is_empty()
                || value_text.chars().count() > TYPED_VALUE_TEXT_CAP
            {
                return None;
            }
            candidate.subject = Some(subject);
            candidate.predicate = Some(predicate);
            candidate.span = Some(span.to_string());
            candidate.value_text = Some(value_text.to_string());
            Some(candidate)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn input(body: &str) -> ExtractionInput {
        ExtractionInput {
            message_id: 1001,
            sender: Some("rollo@corp.example".to_string()),
            recipients: Some("marie@corp.example".to_string()),
            subject: Some("Le dossier".to_string()),
            body_text: body.to_string(),
            attachment_count: 0,
        }
    }

    const CLEAN_EN: &str = r#"{"language":"en","sender_class":"business","salutation_name":"Marie","signature_name":"Rollo Dupont","topics":["invoice","acme"],"transaction_kind":"bill","type":"receipt","gesture":"thank-you"}"#;

    fn body_with_names() -> String {
        "Hello Marie,\n\nPlease find the invoice attached.\n\nCordialement,\nRollo Dupont"
            .to_string()
    }

    // ---- ladder rungs through extract_with_retry ----

    #[test]
    fn clean_json_extracts_strict() {
        let result =
            extract_with_retry(
                &input(&body_with_names()),
                &mut |_| Ok(CLEAN_EN.to_string()),
            );
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.rung, LadderRung::Strict);
        assert!(!product.retried);
        assert_eq!(product.fabrication_attempts, 0);
        assert_eq!(product.output.language, "en");
        assert_eq!(product.output.sender_class, "business");
        assert_eq!(product.output.salutation_name.as_deref(), Some("Marie"));
        assert_eq!(
            product.output.signature_name.as_deref(),
            Some("Rollo Dupont")
        );
        assert_eq!(
            product.output.topics,
            Some(vec!["invoice".to_string(), "acme".to_string()])
        );
        assert_eq!(product.output.transaction_kind.as_deref(), Some("bill"));
        assert_eq!(
            product.output.message_type.as_deref(),
            Some("receipt"),
            "on-menu type survives canonicalization"
        );
        assert_eq!(
            product.output.gesture, None,
            "gesture dropped: the validated type is not personal"
        );
        assert_eq!(product.raw, CLEAN_EN);
    }

    #[test]
    fn fenced_json_extracts_lenient() {
        let raw = format!("```json\n{CLEAN_EN}\n```");
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| Ok(raw.clone()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.rung, LadderRung::Lenient);
    }

    #[test]
    fn think_span_plus_fence_extracts_lenient() {
        let raw = format!("<think>the schema asks for JSON</think>\n```json\n{CLEAN_EN}\n```");
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| Ok(raw.clone()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.rung, LadderRung::Lenient);
    }

    #[test]
    fn trailing_comma_extracts_repaired() {
        let raw = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,}"#.to_string();
        let body = "Bonjour,\n\nLe dossier.\n\nBien à vous";
        let result = extract_with_retry(&input(body), &mut |_| Ok(raw.clone()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.rung, LadderRung::Repaired);
        assert_eq!(product.output.sender_class, "person");
    }

    // ---- retry and terminal paths ----

    #[test]
    fn garbage_then_success_extracts_with_retried() {
        let mut sequence = ["nope".to_string(), CLEAN_EN.to_string()].into_iter();
        let mut calls = 0;
        let result = extract_with_retry(&input(&body_with_names()), &mut |retry| {
            calls += 1;
            if calls == 1 {
                assert_eq!(retry, None);
            } else {
                assert_eq!(retry, Some(RETRY_NOTICE));
            }
            Ok(sequence.next().unwrap())
        });
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted on retry");
        };
        assert!(product.retried);
        assert_eq!(product.rung, LadderRung::Strict);
        assert_eq!(calls, 2);
    }

    #[test]
    fn persistent_garbage_is_parse_terminal_with_raw() {
        let raw = "still not json at all";
        let mut calls = 0;
        let result = extract_with_retry(&input(&body_with_names()), &mut |retry| {
            calls += 1;
            assert_eq!(retry.is_some(), calls == 2);
            Ok(raw.to_string())
        });
        assert_eq!(
            result,
            ExtractionResult::ParseTerminal {
                raw: raw.to_string()
            }
        );
        assert_eq!(calls, 2);
    }

    #[test]
    fn sender_class_garbage_retries_then_terminal() {
        let garbage_class = r#"{"language":"en","sender_class":"robot","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;
        let mut calls = 0;
        let result = extract_with_retry(&input(&body_with_names()), &mut |retry| {
            calls += 1;
            assert_eq!(retry.is_some(), calls == 2);
            Ok(garbage_class.to_string())
        });
        assert_eq!(
            result,
            ExtractionResult::ParseTerminal {
                raw: garbage_class.to_string()
            },
            "schema-invalid sender_class drives the retry -> terminal path"
        );
        assert_eq!(calls, 2);
    }

    #[test]
    fn llm_error_is_fatal_verbatim() {
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| {
            Err(LlmCallError::Retryable)
        });
        assert!(matches!(
            result,
            ExtractionResult::Fatal(LlmCallError::Retryable)
        ));
        assert_eq!(LlmCallError::Terminal.to_string(), "llm call terminal");
    }

    #[test]
    fn completion_to_llm_result_maps_length_terminal_and_errors_retryable() {
        use crate::mlx::complete::CompletionOutcome;
        let ok = CompletionOutcome {
            content: "payload".to_string(),
            finish_reason: Some("stop".to_string()),
            tool_calls: None,
        };
        let truncated = CompletionOutcome {
            content: "payl".to_string(),
            finish_reason: Some("length".to_string()),
            tool_calls: None,
        };
        assert_eq!(completion_to_llm_result(Ok(ok)), Ok("payload".to_string()));
        assert_eq!(
            completion_to_llm_result(Ok(truncated)),
            Err(LlmCallError::Terminal)
        );
        assert_eq!(
            completion_to_llm_result(Err("completion failed".to_string())),
            Err(LlmCallError::Retryable)
        );
    }

    #[test]
    fn completion_to_llm_result_noted_classifies_finish_reasons() {
        use crate::mlx::complete::CompletionOutcome;
        let completion = |reason: Option<&str>| CompletionOutcome {
            content: "payload".to_string(),
            finish_reason: reason.map(str::to_string),
            tool_calls: None,
        };
        assert_eq!(
            completion_to_llm_result_noted(Ok(completion(Some("stop")))),
            Ok(LlmOk {
                content: "payload".to_string(),
                note: FinishNote::Stop
            })
        );
        assert_eq!(
            completion_to_llm_result_noted(Ok(completion(None))),
            Ok(LlmOk {
                content: "payload".to_string(),
                note: FinishNote::Absent
            })
        );
        assert_eq!(
            completion_to_llm_result_noted(Ok(completion(Some("content_filter")))),
            Ok(LlmOk {
                content: "payload".to_string(),
                note: FinishNote::Unrecognized
            })
        );
        // Casing variants, an empty label, and tool labels have no
        // special case on the extraction path — all unrecognized.
        for odd in ["Stop", "STOP", "", "tool_calls"] {
            assert_eq!(
                completion_to_llm_result_noted(Ok(completion(Some(odd)))),
                Ok(LlmOk {
                    content: "payload".to_string(),
                    note: FinishNote::Unrecognized
                })
            );
        }
        assert_eq!(
            completion_to_llm_result_noted(Ok(completion(Some("length")))),
            Err(LlmCallError::Terminal)
        );
        assert_eq!(
            completion_to_llm_result_noted(Err("completion failed".to_string())),
            Err(LlmCallError::Retryable)
        );
    }

    // ---- span verification ----

    #[test]
    fn name_variant_with_accents_case_and_apostrophe_passes() {
        let body = "Bonjour ÉLODIE L’HERMITE,\n\nVoici le devis demandé.\n\nCordialement,\nÉlodie L'Hermite";
        let raw = r#"{"language":"fr","sender_class":"person","salutation_name":"élodie l'hermite","signature_name":"ÉLODIE L’HERMITE","topics":null,"transaction_kind":"reservation"}"#;
        let result = extract_with_retry(&input(body), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(
            product.output.salutation_name.as_deref(),
            Some("élodie l'hermite")
        );
        assert_eq!(
            product.output.signature_name.as_deref(),
            Some("ÉLODIE L’HERMITE")
        );
        assert_eq!(product.fabrication_attempts, 0);
    }

    #[test]
    fn absent_name_is_nulled_and_counted() {
        let raw = r#"{"language":"en","sender_class":"person","salutation_name":"Genghis Khan","signature_name":null,"topics":null,"transaction_kind":null}"#;
        let result = extract_with_retry(&input("Bonjour,\n\nNo names here."), &mut |_| {
            Ok(raw.to_string())
        });
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.salutation_name, None);
        assert_eq!(product.fabrication_attempts, 1);
    }

    /// A name the signer split across two signature lines reads
    /// forward in the sign-off region, so a verbatim "Marie Dupont"
    /// quote span-verifies instead of failing as a fabrication.
    #[test]
    fn signature_split_across_two_lines_verifies_in_order() {
        let body = "Bonjour,\n\nVoici le dossier.\n\nCordialement,\nMarie\nDupont";
        let raw = r#"{"language":"fr","sender_class":"person","salutation_name":null,"signature_name":"Marie Dupont","topics":null,"transaction_kind":null}"#;
        let result = extract_with_retry(&input(body), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(
            product.output.signature_name.as_deref(),
            Some("Marie Dupont")
        );
        assert_eq!(product.fabrication_attempts, 0);
    }

    #[test]
    fn over_ten_word_name_is_nulled() {
        let name = "one two three four five six seven eight nine ten eleven";
        let body = format!("Hello {name},\n\nlong greeting");
        let raw = format!(
            r#"{{"language":"en","sender_class":"person","salutation_name":"{name}","signature_name":null,"topics":null,"transaction_kind":null}}"#
        );
        let result = extract_with_retry(&input(&body), &mut |_| Ok(raw.clone()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.salutation_name, None);
        assert_eq!(product.fabrication_attempts, 1);
    }

    #[test]
    fn empty_name_is_nulled_without_counting() {
        let raw = r#"{"language":"en","sender_class":"person","salutation_name":"   ","signature_name":"","topics":null,"transaction_kind":null}"#;
        let result = extract_with_retry(&input("Hello,\n\nBody."), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.salutation_name, None);
        assert_eq!(product.output.signature_name, None);
        assert_eq!(product.fabrication_attempts, 0);
    }

    // ---- canonicalization ----

    #[test]
    fn topics_clamp_and_empties_drop_all_empty_becomes_none() {
        let raw = r#"{"language":"EN","sender_class":"newsletter","salutation_name":null,"signature_name":null,"topics":["  ","invoice","","shipping","booking","extra","another"],"transaction_kind":"  bill "}"#;
        let body = "Hello,\n\nNewsletter body.";
        let result = extract_with_retry(&input(body), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.language, "en");
        assert_eq!(
            product.output.topics,
            Some(vec![
                "invoice".to_string(),
                "shipping".to_string(),
                "booking".to_string()
            ])
        );
        assert_eq!(product.output.transaction_kind.as_deref(), Some("bill"));

        let all_empty = r#"{"language":"fr","sender_class":"person","salutation_name":null,"signature_name":null,"topics":[""," "],"transaction_kind":""}"#;
        let result = extract_with_retry(&input("Bonjour."), &mut |_| Ok(all_empty.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.topics, None);
        assert_eq!(product.output.transaction_kind, None);
    }

    // ---- type + gesture validation ----

    #[test]
    fn personal_gesture_survives_validation() {
        let raw = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"personal","gesture":"thank-you"}"#;
        let body = "Hello,\n\nThanks so much for your help!\n\nBest,\nMarie";
        let result = extract_with_retry(&input(body), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.message_type.as_deref(), Some("personal"));
        assert_eq!(product.output.gesture.as_deref(), Some("thank-you"));
    }

    /// An off-menu type is a dropped field, never a schema failure:
    /// the output lands on the first attempt with every other fact
    /// intact and no retry fired.
    #[test]
    fn off_menu_type_drops_without_retry_and_rest_still_lands() {
        let raw = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":["invoice"],"transaction_kind":null,"type":"sports","gesture":"congratulations"}"#;
        let mut calls = 0;
        let result = extract_with_retry(&input("Hello,\n\nBody."), &mut |retry| {
            calls += 1;
            assert_eq!(retry, None);
            Ok(raw.to_string())
        });
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(calls, 1, "type alone never drives the retry path");
        assert_eq!(product.output.language, "en");
        assert_eq!(product.output.sender_class, "person");
        assert_eq!(
            product.output.topics,
            Some(vec!["invoice".to_string()]),
            "topics still land"
        );
        assert_eq!(product.output.message_type, None);
        assert_eq!(
            product.output.gesture, None,
            "no validated personal type, so no gesture may ride along"
        );
    }

    #[test]
    fn gesture_defaults_to_none_and_off_menu_drops() {
        let missing = r#"{"language":"fr","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"personal"}"#;
        let result = extract_with_retry(&input("Bonjour,\n\nMerci !"), &mut |_| {
            Ok(missing.to_string())
        });
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.message_type.as_deref(), Some("personal"));
        assert_eq!(product.output.gesture, None, "absent gesture is None");

        let off_menu = r#"{"language":"fr","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"personal","gesture":"high-five"}"#;
        let result = extract_with_retry(&input("Bonjour,\n\nMerci !"), &mut |_| {
            Ok(off_menu.to_string())
        });
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.gesture, None, "off-menu gesture is None");
    }

    #[test]
    fn fewshot_assistant_strings_decode_through_extraction_output() {
        let person: ExtractionOutput = serde_json::from_str(FEWSHOT_PERSON_ASSISTANT).unwrap();
        assert_eq!(person.message_type.as_deref(), Some("personal"));
        assert_eq!(person.gesture, None, "substantive lunch mail is no gesture");
        let newsletter: ExtractionOutput =
            serde_json::from_str(FEWSHOT_NEWSLETTER_ASSISTANT).unwrap();
        assert_eq!(newsletter.message_type.as_deref(), Some("newsletter"));
        assert_eq!(newsletter.gesture, None);
        let gesture: ExtractionOutput = serde_json::from_str(FEWSHOT_GESTURE_ASSISTANT).unwrap();
        assert_eq!(gesture.message_type.as_deref(), Some("personal"));
        assert_eq!(gesture.gesture.as_deref(), Some("thank-you"));
        assert_eq!(
            gesture.topics,
            Some(vec!["contrat de location".to_string()]),
            "the gesture fewshot seeds its topic from the RE: subject"
        );
        assert_eq!(
            gesture.salutation_name, None,
            "\"Merci !\" names no greeted person"
        );
        assert_eq!(gesture.signature_name.as_deref(), Some("Léa Martin"));
        assert_eq!(gesture.language, "fr");
    }

    /// The gesture fewshot validates end to end: fed back through the
    /// real canonicalization path over its own body, the gesture
    /// survives (personal type), the subject-seeded topic lands, and
    /// the sign-off name span-verifies.
    #[test]
    fn gesture_fewshot_validates_through_canonicalization() {
        let input = ExtractionInput {
            message_id: 1002,
            sender: Some("lea@martin.example".to_string()),
            recipients: None,
            subject: Some("RE: Contrat de location — signature".to_string()),
            body_text: "Merci !\n\nBien cordialement,\nLéa Martin".to_string(),
            attachment_count: 0,
        };
        let result = extract_with_retry(&input, &mut |_| Ok(FEWSHOT_GESTURE_ASSISTANT.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.message_type.as_deref(), Some("personal"));
        assert_eq!(product.output.gesture.as_deref(), Some("thank-you"));
        assert_eq!(
            product.output.topics,
            Some(vec!["contrat de location".to_string()])
        );
        assert_eq!(product.output.salutation_name, None);
        assert_eq!(product.output.signature_name.as_deref(), Some("Léa Martin"));
        assert_eq!(product.fabrication_attempts, 0);
    }

    // ---- facts mapping ----

    #[test]
    fn facts_for_maps_every_kind_with_evidence_on_mentions() {
        let raw = CLEAN_EN;
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        let facts = facts_for(1001, Some("rollo@corp.example"), &product.output);
        assert_eq!(facts.len(), 7);
        assert_eq!(facts[0].kind, "message_meta");
        assert_eq!(facts[0].subject, "1001");
        assert_eq!(facts[0].predicate, "language");
        assert_eq!(facts[0].value, "en");
        assert!(facts[0].evidence.is_empty());
        assert_eq!(facts[1].predicate, "sender_class");
        assert_eq!(facts[1].value, "business");
        let topics: Vec<&Fact> = facts.iter().filter(|f| f.kind == "topic").collect();
        assert_eq!(
            topics.iter().map(|f| f.value.as_str()).collect::<Vec<_>>(),
            vec!["invoice", "acme"]
        );
        assert!(topics
            .iter()
            .all(|f| f.predicate == "topic" && f.subject == "1001"));
        let transaction = facts.iter().find(|f| f.kind == "transaction").unwrap();
        assert_eq!(
            (transaction.predicate.as_str(), transaction.value.as_str()),
            ("kind", "bill")
        );
        for (kind, expected_name) in [
            ("salutation_name", "Marie"),
            ("signature_name", "Rollo Dupont"),
        ] {
            let mention = facts.iter().find(|f| f.kind == kind).unwrap();
            assert_eq!(mention.subject, "rollo@corp.example");
            assert_eq!(mention.predicate, "mention");
            assert_eq!(mention.value, expected_name);
            assert_eq!(
                mention.evidence,
                vec![EvidenceSpan {
                    message_id: 1001,
                    span: expected_name.to_string()
                }]
            );
        }
        assert!(facts.iter().all(|f| f.status == FactStatus::Candidate));
    }

    #[test]
    fn mention_facts_skip_without_sender_or_name() {
        let out = ExtractionOutput {
            language: "en".to_string(),
            sender_class: "person".to_string(),
            salutation_name: Some("Marie".to_string()),
            signature_name: None,
            topics: None,
            transaction_kind: None,
            message_type: None,
            gesture: None,
        };
        assert_eq!(
            facts_for(1, None, &out).len(),
            2,
            "no sender -> no mentions"
        );
        assert_eq!(
            facts_for(1, Some("a@b.example"), &out).len(),
            3,
            "signature null -> only the salutation mention"
        );
    }

    // ---- prompt contract ----

    #[test]
    fn fewshots_demonstrate_extraction_abstention_and_gesture() {
        let person = &FEWSHOTS[0].assistant;
        let newsletter = &FEWSHOTS[1].assistant;
        let gesture = &FEWSHOTS[2].assistant;
        assert!(
            person.contains("\"salutation_name\":\"Marie\"")
                && person.contains("\"signature_name\":\"Marie Dupont\""),
            "the personal-mail example extracts real names"
        );
        assert!(
            newsletter.contains("\"salutation_name\":null")
                && newsletter.contains("\"signature_name\":null"),
            "the newsletter example demonstrates abstention"
        );
        assert!(
            gesture.contains("\"type\":\"personal\"")
                && gesture.contains("\"gesture\":\"thank-you\""),
            "the thread-reply example teaches the gesture case"
        );
        assert!(
            gesture.contains(r#""topics":["contrat de location"]"#),
            "the thread-reply example files into its matter via the subject-seeded topic"
        );
        assert!(FEWSHOTS[2]
            .user
            .contains("Subject: RE: Contrat de location — signature"));
        assert!(SYSTEM_PROMPT.contains("never invent"));
        assert!(
            SYSTEM_PROMPT.contains("The Subject line does NOT matter"),
            "the gesture criterion teaches subject irrelevance"
        );
        assert!(
            SYSTEM_PROMPT
                .contains("The Subject line may seed topics when the body itself states none"),
            "the topics criterion teaches subject seeding"
        );
        assert!(
            SYSTEM_PROMPT.contains("An attachment (document, photo, file) counts as substance"),
            "the gesture criterion teaches attachment substance"
        );
        assert!(SYSTEM_PROMPT.trim_end().ends_with(
            "Output only the raw JSON object. No markdown fences, no backticks, no commentary."
        ));
        for field in [
            "salutation_name",
            "signature_name",
            "topics",
            "transaction_kind",
        ] {
            assert!(SYSTEM_PROMPT.contains(field), "{field} contract missing");
        }
        for field in ["\"type\"", "\"gesture\""] {
            assert!(
                SYSTEM_PROMPT.contains(field),
                "{field} shape or contract missing"
            );
        }
    }

    #[test]
    fn retry_variant_appends_fixed_error_and_document_stays_last_before_it() {
        let inp = input("Bonjour Marie,\n\nCorps du message.");
        let (system, fewshots, doc, extra) = extraction_messages(&inp, None);
        assert!(extra.is_none());
        let first = request_messages(system, fewshots, &doc, None);
        assert_eq!(
            first.iter().map(|(role, _)| *role).collect::<Vec<_>>(),
            vec![
                "system",
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant",
                "user"
            ]
        );
        assert_eq!(first[9].1, doc.as_str(), "document is the last message");

        let (system, fewshots, doc, extra) = extraction_messages(&inp, Some(RETRY_NOTICE));
        let retry = request_messages(system, fewshots, &doc, extra.as_deref());
        assert_eq!(retry.len(), 11);
        assert_eq!(retry[10].0, "user");
        assert_eq!(retry[10].1, RETRY_NOTICE);
        assert!(doc.starts_with(
            "From: rollo@corp.example\nTo: marie@corp.example\nSubject: Le dossier\n\nBonjour Marie"
        ));
        assert_eq!(system, SYSTEM_PROMPT);
        assert_eq!(fewshots.len(), FEWSHOTS.len());
        for (got, want) in fewshots.iter().zip(FEWSHOTS.iter()) {
            assert_eq!(got.user, want.user);
            assert_eq!(got.assistant, want.assistant);
        }
    }

    #[test]
    fn document_caps_body_at_8000_chars() {
        let long_body = "é".repeat(9_000);
        let inp = input(&long_body);
        let (_, _, doc, _) = extraction_messages(&inp, None);
        let body_part = doc.split_once("\n\n").unwrap().1;
        assert_eq!(body_part.chars().count(), 8_000);
    }

    /// The attachment-count line renders only when attachments
    /// exist (count only, never names): a constant "Attachments: 0"
    /// is a factual lie on attachment-bearing mail and anchors the
    /// model toward "attachments never exist", so the prompt's
    /// attachment-substance rule could never fire once real counts
    /// arrive.
    #[test]
    fn document_renders_attachment_count_line_only_with_attachments() {
        let mut with_attachments = input("Bonjour.");
        with_attachments.attachment_count = 2;
        let (_, _, doc, _) = extraction_messages(&with_attachments, None);
        assert!(doc.contains("\nAttachments: 2\n\nBonjour."));

        let (_, _, doc, _) = extraction_messages(&input("Bonjour."), None);
        assert!(!doc.contains("Attachments"));
    }

    // ---- telemetry ----

    #[test]
    fn telemetry_line_renders_counts_only() {
        let t = ExtractionTelemetry {
            extracted: 12,
            parse_strict: 8,
            parse_lenient: 3,
            parse_repaired: 1,
            retries: 4,
            fabrication_attempts: 2,
            sender_class_aliases: 5,
            terminal_parse: 1,
            terminal_length: 1,
            transport_terminal: 2,
            finish_absent: 1,
            finish_unrecognized: 3,
        };
        let line = t.line();
        assert_eq!(
            line,
            "extraction: extracted=12 parse=strict:8 lenient:3 repaired:1 retries=4 fabrication_attempts=2 sender_class_aliases=5 terminal=parse:1 length:1 transport_terminal=2 finish=absent:1 unrecognized:3"
        );
    }

    // ---- sender_class vocabulary ----

    /// The captured real-model replies frozen in
    /// layer1-fixtures/extraction-off-vocabulary-replies.json: valid
    /// JSON, full key set, dead only on sender_class vocabulary
    /// ("mailing-list" / "auto-reply" against the four-class menu).
    /// Each must extract, with the sender_class landed on "system"
    /// and the `type` field kept verbatim (its own closed menu
    /// already carries those values).
    #[test]
    fn captured_off_vocabulary_replies_extract_with_system_class() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/store/facts/layer1-fixtures/extraction-off-vocabulary-replies.json");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for row in doc["rows"].as_array().unwrap() {
            let raw_output = row["raw_output"].as_str().unwrap();
            let result = extract_with_retry(&input(&body_with_names()), &mut |_| {
                Ok(raw_output.to_string())
            });
            let ExtractionResult::Extracted(product) = result else {
                panic!(
                    "expected Extracted for captured reply {}",
                    row["message_id"]
                );
            };
            assert_eq!(
                product.output.sender_class, "system",
                "off-menu machine sender lands on the machine class"
            );
            assert_eq!(
                product.output.message_type.as_deref(),
                row["sender_class"].as_str(),
                "type keeps its own legal menu value"
            );
            assert_eq!(product.sender_class_aliases, 1);
            assert!(!product.retried, "the first reply is already valid");
        }
    }

    /// Case and surrounding whitespace fold to the language
    /// precedent before validation, so " Mailing-List " hits the
    /// alias table like its lowercase twin.
    #[test]
    fn sender_class_trim_and_case_folds_before_aliasing() {
        let raw = r#"{"language":"en","sender_class":"  Mailing-List  ","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"mailing-list"}"#;
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.sender_class, "system");
        assert_eq!(product.sender_class_aliases, 1);
        assert!(!product.retried);
    }

    /// The menu keeps meaning: an in-vocabulary value passes through
    /// untouched — aliasing never rewrites a legal answer.
    #[test]
    fn in_vocabulary_sender_class_passes_through_unaliased() {
        let raw = r#"{"language":"en","sender_class":"system","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"notification"}"#;
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| Ok(raw.to_string()));
        let ExtractionResult::Extracted(product) = result else {
            panic!("expected Extracted");
        };
        assert_eq!(product.output.sender_class, "system");
        assert_eq!(product.output.message_type.as_deref(), Some("notification"));
        assert!(!product.retried);
    }

    /// The menu keeps meaning: a value with no alias and no menu slot
    /// still rejects through retry -> terminal.
    #[test]
    fn unmappable_sender_class_still_rejects() {
        let raw = r#"{"language":"en","sender_class":"banana","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;
        let mut calls = 0;
        let result = extract_with_retry(&input(&body_with_names()), &mut |_| {
            calls += 1;
            Ok(raw.to_string())
        });
        assert_eq!(
            result,
            ExtractionResult::ParseTerminal {
                raw: raw.to_string()
            },
            "unmappable sender_class drives the retry -> terminal path"
        );
        assert_eq!(calls, 2);
    }
}
