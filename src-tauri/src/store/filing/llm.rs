//! Assign-or-create-or-leave: the one filing LLM call per
//! conversation. The model sees the conversation starter (subject,
//! from, to, date, body excerpt at layer1's budget) plus the
//! candidate matters, and answers with a strict JSON decision — file
//! into one of the listed candidates, create a new matter, or none
//! (tags-only) — optionally carrying name/org/address observations
//! with verbatim evidence spans. The menu depends on what the
//! conversation is made of: human-sent mail may file, create, or
//! decline; machine-sent mail (receipts, statements, newsletters,
//! notifications, bounces, autoreplies) may only file into work it
//! clearly serves or decline — it never mints matters, enforced
//! prompt-side by the machine menu and parse-side by the
//! create-to-none override. Call mechanics mirror layer1 exactly:
//! shared strict→lenient→repair ladder, one bounded retry with the
//! fixed notice, injected transport, no thinking, extraction's
//! temperature.
//!
//! The model NEVER decides entity existence, resolves dates, or
//! merges persons. A file decision is valid only against the
//! candidate list; observations are pre-filtered (kind ∈
//! name/org/address, non-empty value, span found in the given body)
//! and the write-verified kb/facts seam re-checks every span against
//! the full stored body at write — a dropped observation is never
//! fatal.
//!
//! PRIVACY: prompts and raw outputs are message-derived — they reach
//! only the local model and the store; errors are fixed code strings
//! and counts, never content.

use serde::Deserialize;

use crate::mlx::json::{parse_model_json, LadderRung};
use crate::store::facts::extraction::EXTRACTION_TEMPERATURE;
use crate::store::facts::layer1::{
    completion_to_llm_result, normalize_for_span, request_messages, FewShotPair, LlmCallError,
    RETRY_NOTICE,
};

/// The reply carries a decision plus up to ten observations — more
/// headroom than extraction's single fact sheet.
pub(crate) const FILING_MAX_TOKENS: u32 = 768;
/// Mirrors layer1's private `EXTRACTION_BODY_CAP` (8 000 chars) so
/// both prompts show the same excerpt; the two must move together.
const BODY_EXCERPT_CAP: usize = 8_000;
const MAX_TITLE_CHARS: usize = 80;
const MAX_OBSERVATIONS: usize = 10;
/// candidates.rs caps the list at 5; the document enforces it again.
const MAX_CANDIDATES: usize = 5;
const MAX_STARTER_TO: usize = 5;
const MAX_CANDIDATE_SUBJECTS: usize = 3;
const MAX_CANDIDATE_PARTICIPANTS: usize = 5;
const OBSERVATION_KINDS: [&str; 3] = ["name", "org", "address"];

const SYSTEM_PROMPT_HUMAN: &str = "\
You file one email conversation into a matter. You receive the conversation (subject, sender, recipients, date, first message body) and a list of candidate matters. Reply with a single JSON object of exactly one of these three shapes:

{\"action\":\"file\",\"matter_id\":123,\"observations\":[{\"kind\":\"name\",\"value\":\"Alice Martin\",\"evidence_span\":\"...\"}]}
{\"action\":\"create\",\"title\":\"...\",\"observations\":[{\"kind\":\"org\",\"value\":\"...\",\"evidence_span\":\"...\"}]}
{\"action\":\"none\",\"observations\":[]}

Rules:
- A matter is a unit of work: a project, an engagement, a purchase, an event someone organizes. Ask what this conversation is FOR, not what it resembles.
- \"file\": choose ONE matter_id from the candidate list. A candidate marked lineage=yes already contains other messages of this same conversation — prefer it unless it is clearly wrong. Never use a matter_id that is not in the list.
- A candidate marked vector=yes was found by content similarity only — it is a weak suggestion, never evidence this conversation belongs there.
- \"create\": use when no candidate fits and the conversation is about a nameable piece of work — its subject names the thing the work is for. \"title\" is a plain matter name of at most 80 characters, named after that work. No dates in the title.
- \"none\": use only when the conversation has no nameable subject and continues no existing work — a bare social gesture such as a thank-you or an acknowledgement with nothing else in it. When in doubt between \"create\" and \"none\", prefer \"create\": a real subject earns its own matter.
- \"observations\": up to 10, each of kind \"name\", \"org\", or \"address\" — an entity the given body explicitly states. \"evidence_span\" is a verbatim quote copied exactly from the given body. Use [] when the body states no entity; never invent.
- Never decide that two names, addresses, or people are the same person. No topic labels beyond the title, no action items, no dates in observations.

Output only the raw JSON object. No markdown fences, no backticks, no commentary.";

const SYSTEM_PROMPT_MACHINE: &str = "\
You file one email conversation into a matter. The conversation is machine-generated: a receipt, statement, newsletter, notification, confirmation, bounce, or autoreply. You receive the conversation (subject, sender, recipients, date, first message body) and a list of candidate matters. Reply with a single JSON object of exactly one of these two shapes:

{\"action\":\"file\",\"matter_id\":123,\"observations\":[{\"kind\":\"name\",\"value\":\"Alice Martin\",\"evidence_span\":\"...\"}]}
{\"action\":\"none\",\"observations\":[]}

Rules:
- This conversation is machine-generated: a receipt, statement, newsletter, notification, confirmation, bounce, or autoreply. Machine mail never starts a matter — \"create\" is not available.
- \"file\": choose ONE matter_id from the candidate list, only when this email itself clearly serves that matter's work: an order confirmation for the matter's order, an invoice or receipt for the matter's purchase, a shipping notice for the matter's delivery, a booking confirmation for the matter's meeting. The email must name the work or the engagement it belongs to.
- \"none\": when the email only reports on an account, a subscription, or a delivery failure, or carries no stated tie to any listed matter. Sharing a sender, a topic, or a client name with a matter is not enough — the tie must be stated in this email.
- \"observations\": up to 10, each of kind \"name\", \"org\", or \"address\" — an entity the given body explicitly states. \"evidence_span\" is a verbatim quote copied exactly from the given body. Use [] when the body states no entity; never invent.
- Never decide that two names, addresses, or people are the same person. No topic labels, no action items, no dates in observations.

Output only the raw JSON object. No markdown fences, no backticks, no commentary.";

const FEWSHOT_FILE_USER: &str = "\
Subject: Roof repair quote
From: ops@acmeroof.example (Acme Roofing)
To: xav@me.example
Date: 2026-09-01
Messages in thread: 3
Thread dates: 2026-08-28 to 2026-09-01

Body:
Hello,
Acme Roofing quoted the repairs at 4,200 EUR.
Regards

Candidate matters:
id=12 lineage=yes \"Roof repair\"
  subjects: \"Roof repair quote\"
  participants: ops@acmeroof.example
id=30 \"Basement renovation\"
  subjects: \"Basement plans\"
  participants: build@dufour.example";

const FEWSHOT_FILE_ASSISTANT: &str = r#"{"action":"file","matter_id":12,"observations":[{"kind":"org","value":"Acme Roofing","evidence_span":"Acme Roofing quoted the repairs"}]}"#;

const FEWSHOT_CREATE_USER: &str = "\
Subject: Sailboat purchase
From: captain@harbor.example (Marina Harbor)
To: xav@me.example
Date: 2026-09-02
Messages in thread: 1

Body:
Hello,
Marina Harbor confirmed the purchase of the sailboat.
Regards

Candidate matters:
None — reply with \"create\".";

const FEWSHOT_CREATE_ASSISTANT: &str =
    r#"{"action":"create","title":"Sailboat purchase","observations":[]}"#;

const FEWSHOT_NONE_USER: &str = "\
Subject: Thanks!
From: marie@studio.example (Marie)
To: xav@me.example
Date: 2026-09-03
Messages in thread: 1

Body:
Hello,
Just a quick thank-you for your help last week.
Marie

Candidate matters:
id=12 \"Roof repair\"
  subjects: \"Roof repair quote\"
  participants: ops@acmeroof.example";

const FEWSHOT_NONE_ASSISTANT: &str = r#"{"action":"none","observations":[]}"#;

/// Human menu demonstrations: filing into a lineage candidate,
/// creating when no candidate fits, and declining a bare social
/// gesture that names no work — one-sided examples skew the model
/// toward whichever action the single example showed.
const FEWSHOTS_HUMAN: [FewShotPair; 3] = [
    FewShotPair {
        user: FEWSHOT_FILE_USER,
        assistant: FEWSHOT_FILE_ASSISTANT,
    },
    FewShotPair {
        user: FEWSHOT_CREATE_USER,
        assistant: FEWSHOT_CREATE_ASSISTANT,
    },
    FewShotPair {
        user: FEWSHOT_NONE_USER,
        assistant: FEWSHOT_NONE_ASSISTANT,
    },
];

const FEWSHOT_MACHINE_FILE_USER: &str = "\
Subject: Confirmation: kickoff session booked
From: noreply@harborviewrobotics.example
To: xav@me.example
Date: 2026-06-01
Messages in thread: 1

Body:
This confirms your packaging refresh kickoff session with Harborview Robotics on 6 June 2024. The meeting is booked and no preparation is required beforehand.

Candidate matters:
id=7 \"Harborview packaging refresh\"
  subjects: \"Re: Harborview packaging refresh\"
  participants: design@harborviewrobotics.example";

const FEWSHOT_MACHINE_FILE_ASSISTANT: &str = r#"{"action":"file","matter_id":7,"observations":[]}"#;

const FEWSHOT_MACHINE_NONE_USER: &str = "\
Subject: Payment received - receipt for October 2024
From: statements@northgatesavings.example
To: xav@me.example
Date: 2026-10-31
Messages in thread: 1

Body:
We confirm that your payment for the October 2024 statement has been received in full. No further amount is due at this time.

Candidate matters:
id=7 \"Harborview packaging refresh\"
  subjects: \"Re: Harborview packaging refresh\"
  participants: design@harborviewrobotics.example";

const FEWSHOT_MACHINE_NONE_ASSISTANT: &str = r#"{"action":"none","observations":[]}"#;

/// Machine menu demonstrations: a confirmation that itself names the
/// engagement files into it; an account receipt with no stated tie
/// declines. The unrelated candidate in the none example teaches the
/// model to resist same-sender/same-topic filing.
const FEWSHOTS_MACHINE: [FewShotPair; 2] = [
    FewShotPair {
        user: FEWSHOT_MACHINE_FILE_USER,
        assistant: FEWSHOT_MACHINE_FILE_ASSISTANT,
    },
    FewShotPair {
        user: FEWSHOT_MACHINE_NONE_USER,
        assistant: FEWSHOT_MACHINE_NONE_ASSISTANT,
    },
];

/// The conversation summary handed to the model; every field is
/// message-derived (prompt-only under the PII law). Dates arrive
/// pre-rendered — the model never sees or resolves raw timestamps.
pub(crate) struct ConversationSummary {
    pub(crate) subject: Option<String>,
    pub(crate) from_address: Option<String>,
    pub(crate) from_name: Option<String>,
    pub(crate) to: Vec<String>,
    pub(crate) date: Option<String>,
    /// Full starter body; the document truncates it to
    /// [`BODY_EXCERPT_CAP`] chars, and span pre-filtering checks
    /// against that same truncated text.
    pub(crate) body_text: String,
    pub(crate) thread_message_count: u32,
    pub(crate) thread_first_date: Option<String>,
    pub(crate) thread_last_date: Option<String>,
    /// The conversation's gate verdict: every member's sender-class
    /// fact (when present) decides it — machine classes make the
    /// conversation machine, a person verdict keeps it human even
    /// against an automated sniff; members without facts fall to the
    /// sniff. The model never sees the flag itself, only the menu it
    /// implies.
    pub(crate) machine: bool,
}

/// One candidate matter for the conversation (lineage first is the
/// caller's ordering contract; the flags are shown to the model).
pub(crate) struct CandidateMatter {
    pub(crate) matter_id: i64,
    pub(crate) title: String,
    pub(crate) lineage: bool,
    pub(crate) vector: bool,
    pub(crate) subjects: Vec<String>,
    pub(crate) participants: Vec<String>,
}

/// One model-proposed observation, already pre-filtered: valid kind,
/// non-empty value, span found in the given body under the shared
/// span normalization. The kb/facts seam re-verifies the span against
/// the full stored body at write — it stays the authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FilingObservation {
    pub(crate) kind: String,
    pub(crate) value: String,
    pub(crate) evidence_span: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FilingDecision {
    File {
        matter_id: i64,
        observations: Vec<FilingObservation>,
    },
    Create {
        title: String,
        observations: Vec<FilingObservation>,
    },
    /// The gate's third outcome: no matter at all — the conversation
    /// stays grouped by its nature tags instead. Machine mail reaches
    /// this by declining or by the create-to-none override; human
    /// mail only by declining a subject-less gesture. The override
    /// carries a marker so the filing rows record that the model
    /// proposed a matter and the gate suppressed it.
    TagsOnly {
        observations: Vec<FilingObservation>,
        via_override: bool,
    },
}

/// A successful decision: the validated action, the ladder rung that
/// won, whether the retry call produced it, how many offered
/// observations were dropped, and the raw winning output (kept for
/// tests and diagnostics only — the tick never persists it).
#[derive(Debug, PartialEq)]
pub(crate) struct FilingProduct {
    pub(crate) decision: FilingDecision,
    pub(crate) rung: LadderRung,
    pub(crate) retried: bool,
    pub(crate) dropped_observations: u32,
    pub(crate) raw: String,
}

/// The outcomes the tick maps to bookkeeping: a decision to land, a
/// parse/validation failure to stamp `terminal_failed` with
/// fail_reason 'parse' (the raw output is test/diagnostics-only — the
/// tick discards it; the fixed fail_reason is the whole audit row),
/// or an LLM failure to handle by class.
#[derive(Debug, PartialEq)]
pub(crate) enum FilingResult {
    Decided(FilingProduct),
    ParseTerminal { raw: String },
    Fatal(LlmCallError),
}

/// The outgoing call exactly as the worker hands it to
/// `complete_with_messages`: messages in wire order (contract,
/// few-shot pairs, document, retry notice last) plus the decoding
/// options. The injected transport receives this whole struct, so
/// fakes assert on the real payload.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FilingRequest {
    pub(crate) messages: Vec<(&'static str, String)>,
    pub(crate) max_tokens: u32,
    pub(crate) temperature: f32,
    pub(crate) enable_thinking: bool,
}

/// The injected model call: the assembled request in, assistant
/// content out. Finish-reason discipline is the adapter's seam — a
/// length-truncated reply surfaces as `Fatal(Terminal)`, never as
/// ladder input.
pub(crate) type FilingLlm<'a> = dyn FnMut(&FilingRequest) -> Result<String, LlmCallError> + 'a;

/// The model's raw decision. Decoding is deliberately tolerant of
/// small open-weight quirks (fields may be missing via serde
/// defaults); hard validation happens after the ladder in
/// [`parse_and_canonicalize`], and failures there drive the retry.
#[derive(Deserialize)]
struct WireDecision {
    #[serde(default)]
    action: String,
    #[serde(default)]
    matter_id: Option<i64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    observations: Vec<WireObservation>,
}

#[derive(Deserialize)]
struct WireObservation {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    evidence_span: String,
}

/// Two-attempt assign-or-create around an injected LLM closure, the
/// `extract_with_retry` shape: the second call receives layer1's
/// fixed retry notice as an extra user message after the document.
/// A file decision naming a matter outside the candidate list is a
/// parse failure (it drives the retry); both attempts failing the
/// ladder or validation end in `ParseTerminal` carrying the last raw
/// output for tests and diagnostics — the tick discards it.
pub(crate) fn assign_with_retry(
    conversation: &ConversationSummary,
    candidates: &[CandidateMatter],
    llm: &mut FilingLlm<'_>,
) -> FilingResult {
    let mut dropped_observations = 0u32;
    let mut last_raw = String::new();
    for attempt in 0..2u8 {
        let retry_notice = (attempt == 1).then_some(RETRY_NOTICE);
        let request = build_request(conversation, candidates, retry_notice);
        let raw = match llm(&request) {
            Ok(raw) => raw,
            Err(e) => return FilingResult::Fatal(e),
        };
        last_raw = raw;
        if let Some((decision, rung)) = parse_and_canonicalize(
            &last_raw,
            candidates,
            &capped_body(conversation),
            !conversation.machine,
            &mut dropped_observations,
        ) {
            return FilingResult::Decided(FilingProduct {
                decision,
                rung,
                retried: attempt == 1,
                dropped_observations,
                raw: last_raw,
            });
        }
    }
    FilingResult::ParseTerminal { raw: last_raw }
}

/// The production transport: hand the assembled request to
/// `complete_with_messages` verbatim — the options the fake asserted
/// are the options that go over the wire — and map the completion
/// outcome through the shared finish-reason rule (finish_reason=length
/// is terminal; any other failure retryable).
pub(crate) fn call_filing_llm(
    agent: &ureq::Agent,
    base_url: &str,
    model: &str,
    request: &FilingRequest,
) -> Result<String, LlmCallError> {
    let messages: Vec<(&str, &str)> = request
        .messages
        .iter()
        .map(|(role, content)| (*role, content.as_str()))
        .collect();
    completion_to_llm_result(crate::mlx::complete::complete_with_messages(
        agent,
        base_url,
        model,
        &messages,
        request.max_tokens,
        request.temperature,
        request.enable_thinking,
    ))
}

fn build_request(
    conversation: &ConversationSummary,
    candidates: &[CandidateMatter],
    retry_notice: Option<&'static str>,
) -> FilingRequest {
    let document = build_document(conversation, candidates);
    let (system, fewshots) = if conversation.machine {
        (SYSTEM_PROMPT_MACHINE, &FEWSHOTS_MACHINE[..])
    } else {
        (SYSTEM_PROMPT_HUMAN, &FEWSHOTS_HUMAN[..])
    };
    FilingRequest {
        messages: request_messages(system, fewshots, &document, retry_notice)
            .into_iter()
            .map(|(role, content)| (role, content.to_string()))
            .collect(),
        max_tokens: FILING_MAX_TOKENS,
        temperature: EXTRACTION_TEMPERATURE,
        enable_thinking: false,
    }
}

/// Ladder parse plus every hard guarantee: the action must be file,
/// create, or none; a file decision's matter_id must be one of the
/// candidates; a create title must be non-empty within the length
/// bound. Machine conversations never create: a create answer there
/// is the external gate — it lands as TagsOnly instead of retrying,
/// because the same prompt would teach the same answer again. `None`
/// = the attempt does not count as a decision (drives the retry).
fn parse_and_canonicalize(
    raw: &str,
    candidates: &[CandidateMatter],
    body: &str,
    allow_create: bool,
    dropped_observations: &mut u32,
) -> Option<(FilingDecision, LadderRung)> {
    let (wire, rung) = parse_model_json::<WireDecision>(raw)?;
    match wire.action.trim().to_ascii_lowercase().as_str() {
        "file" => {
            let matter_id = wire
                .matter_id
                .filter(|id| candidates.iter().any(|c| c.matter_id == *id))?;
            Some((
                FilingDecision::File {
                    matter_id,
                    observations: canonical_observations(
                        wire.observations,
                        body,
                        dropped_observations,
                    ),
                },
                rung,
            ))
        }
        "create" => {
            let observations =
                canonical_observations(wire.observations, body, dropped_observations);
            if !allow_create {
                return Some((
                    FilingDecision::TagsOnly {
                        observations,
                        via_override: true,
                    },
                    rung,
                ));
            }
            let title = canonical_title(wire.title.as_deref()?)?;
            Some((
                FilingDecision::Create {
                    title,
                    observations,
                },
                rung,
            ))
        }
        "none" => Some((
            FilingDecision::TagsOnly {
                observations: canonical_observations(wire.observations, body, dropped_observations),
                via_override: false,
            },
            rung,
        )),
        _ => None,
    }
}

/// The stored create title: ASCII control characters drop (tab and
/// newline become spaces), whitespace runs collapse to one space, and
/// the trimmed result must be non-empty within the length bound.
/// Stored titles later render inside one-line candidate entries, so
/// an embedded newline must not survive to smuggle a second line
/// into a prompt.
fn canonical_title(raw: &str) -> Option<String> {
    let mut title = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_ascii_control() && ch != '\t' && ch != '\n' {
            continue;
        }
        if ch.is_whitespace() {
            pending_space = true;
            continue;
        }
        if pending_space {
            title.push(' ');
            pending_space = false;
        }
        title.push(ch);
    }
    let title = title.trim().to_string();
    (!title.is_empty() && title.chars().count() <= MAX_TITLE_CHARS).then_some(title)
}

/// Pre-filter the model's observations: valid kind, non-empty value,
/// and a span found in the given body under the shared normalization
/// (the same fold layer1 span-verifies with — stricter than nothing,
/// more lenient than the kb seam's exact match, so every survivor is
/// still re-verified at write). Over-cap entries count as dropped.
/// Dropping is never fatal.
fn canonical_observations(
    observations: Vec<WireObservation>,
    body: &str,
    dropped: &mut u32,
) -> Vec<FilingObservation> {
    let normalized_body = normalize_for_span(body);
    let mut kept = Vec::new();
    for observation in observations {
        let kind = observation.kind.trim().to_ascii_lowercase();
        let value = observation.value.trim().to_string();
        let span = observation.evidence_span.trim().to_string();
        let keep = OBSERVATION_KINDS.contains(&kind.as_str())
            && !value.is_empty()
            && !span.is_empty()
            && normalized_body.contains(&normalize_for_span(&span));
        if !keep || kept.len() == MAX_OBSERVATIONS {
            *dropped += 1;
        } else {
            kept.push(FilingObservation {
                kind,
                value,
                evidence_span: span,
            });
        }
    }
    kept
}

fn capped_body(conversation: &ConversationSummary) -> std::borrow::Cow<'_, str> {
    if conversation.body_text.chars().count() <= BODY_EXCERPT_CAP {
        conversation.body_text.as_str().into()
    } else {
        conversation
            .body_text
            .chars()
            .take(BODY_EXCERPT_CAP)
            .collect::<String>()
            .into()
    }
}

fn visible<'a>(value: Option<&'a str>, fallback: &'a str) -> &'a str {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(fallback)
}

/// The user message: conversation envelope, capped body, then the
/// candidate list (lineage flag, bounded subjects/participants). All
/// content is message-derived — it goes to the model and nowhere
/// else.
fn build_document(conversation: &ConversationSummary, candidates: &[CandidateMatter]) -> String {
    let mut doc = String::new();
    doc.push_str("Subject: ");
    doc.push_str(visible(conversation.subject.as_deref(), "(none)"));
    doc.push_str("\nFrom: ");
    doc.push_str(visible(conversation.from_address.as_deref(), "(unknown)"));
    if let Some(name) = conversation
        .from_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        doc.push_str(" (");
        doc.push_str(name);
        doc.push(')');
    }
    if !conversation.to.is_empty() {
        doc.push_str("\nTo: ");
        doc.push_str(
            &conversation
                .to
                .iter()
                .map(String::as_str)
                .take(MAX_STARTER_TO)
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    if let Some(date) = conversation
        .date
        .as_deref()
        .map(str::trim)
        .filter(|date| !date.is_empty())
    {
        doc.push_str("\nDate: ");
        doc.push_str(date);
    }
    doc.push_str("\nMessages in thread: ");
    doc.push_str(&conversation.thread_message_count.to_string());
    match (
        visible(conversation.thread_first_date.as_deref(), ""),
        visible(conversation.thread_last_date.as_deref(), ""),
    ) {
        (first, last) if !first.is_empty() && !last.is_empty() => {
            doc.push_str("\nThread dates: ");
            doc.push_str(first);
            doc.push_str(" to ");
            doc.push_str(last);
        }
        (first, "") if !first.is_empty() => {
            doc.push_str("\nThread dates: from ");
            doc.push_str(first);
        }
        ("", last) if !last.is_empty() => {
            doc.push_str("\nThread dates: until ");
            doc.push_str(last);
        }
        _ => {}
    }
    doc.push_str("\n\nBody:\n");
    doc.push_str(&capped_body(conversation));
    doc.push_str("\n\nCandidate matters:");
    if candidates.is_empty() {
        doc.push_str(if conversation.machine {
            "\nNone — reply with \"none\"."
        } else {
            "\nNone — reply with \"create\"."
        });
    } else {
        for candidate in candidates.iter().take(MAX_CANDIDATES) {
            doc.push_str(&format!(
                "\nid={}{}{} \"{}\"",
                candidate.matter_id,
                if candidate.lineage {
                    " lineage=yes"
                } else {
                    ""
                },
                if candidate.vector { " vector=yes" } else { "" },
                candidate.title.trim()
            ));
            if !candidate.subjects.is_empty() {
                doc.push_str("\n  subjects: ");
                doc.push_str(
                    &candidate
                        .subjects
                        .iter()
                        .map(String::as_str)
                        .take(MAX_CANDIDATE_SUBJECTS)
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
            }
            if !candidate.participants.is_empty() {
                doc.push_str("\n  participants: ");
                doc.push_str(
                    &candidate
                        .participants
                        .iter()
                        .map(String::as_str)
                        .take(MAX_CANDIDATE_PARTICIPANTS)
                        .collect::<Vec<_>>()
                        .join(" | "),
                );
            }
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation() -> ConversationSummary {
        ConversationSummary {
            subject: Some("Roof repair quote".to_string()),
            from_address: Some("ops@acmeroof.example".to_string()),
            from_name: Some("Acme Roofing".to_string()),
            to: vec!["xav@me.example".to_string()],
            date: Some("2026-09-01".to_string()),
            body_text: "Hello,\n\nAcme Roofing quoted the repairs at 4,200 EUR. Contact Marc Durand at marc@acmeroof.example for scheduling.\n\nRegards".to_string(),
            thread_message_count: 3,
            thread_first_date: Some("2026-08-28".to_string()),
            thread_last_date: Some("2026-09-01".to_string()),
            machine: false,
        }
    }

    fn machine_conversation() -> ConversationSummary {
        let mut conversation = conversation();
        conversation.subject = Some("Payment received - receipt for October 2024".to_string());
        conversation.from_address = Some("statements@meridianbank.example".to_string());
        conversation.from_name = None;
        conversation.body_text =
            "We confirm that your payment for the October 2024 statement has been received in full."
                .to_string();
        conversation.thread_message_count = 1;
        conversation.thread_first_date = Some("2026-09-01".to_string());
        conversation.thread_last_date = Some("2026-09-01".to_string());
        conversation.machine = true;
        conversation
    }

    fn candidates() -> Vec<CandidateMatter> {
        vec![
            CandidateMatter {
                matter_id: 12,
                title: "Roof repair".to_string(),
                lineage: true,
                vector: false,
                subjects: vec!["Roof repair quote".to_string()],
                participants: vec!["ops@acmeroof.example".to_string()],
            },
            CandidateMatter {
                matter_id: 30,
                title: "Basement renovation".to_string(),
                lineage: false,
                vector: false,
                subjects: vec!["Basement plans".to_string()],
                participants: vec!["build@dufour.example".to_string()],
            },
            CandidateMatter {
                matter_id: 31,
                title: "Loft insulation".to_string(),
                lineage: false,
                vector: true,
                subjects: vec!["Insulation quote".to_string()],
                participants: vec!["crew@dufour.example".to_string()],
            },
        ]
    }

    fn file_payload(matter_id: i64) -> String {
        format!(
            r#"{{"action":"file","matter_id":{matter_id},"observations":[{{"kind":"org","value":"Acme Roofing","evidence_span":"Acme Roofing quoted the repairs"}}]}}"#
        )
    }

    #[test]
    fn happy_file_lineage_candidate_decides_strict() {
        let result = assign_with_retry(&conversation(), &candidates(), &mut |_| {
            Ok(file_payload(12))
        });
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(
            product.decision,
            FilingDecision::File {
                matter_id: 12,
                observations: vec![FilingObservation {
                    kind: "org".to_string(),
                    value: "Acme Roofing".to_string(),
                    evidence_span: "Acme Roofing quoted the repairs".to_string(),
                }],
            }
        );
        assert_eq!(product.rung, LadderRung::Strict);
        assert!(!product.retried);
        assert_eq!(product.dropped_observations, 0);
        assert_eq!(product.raw, file_payload(12));
    }

    #[test]
    fn happy_create_with_empty_candidate_list() {
        let payload = r#"{"action":"create","title":"Chimney rebuild","observations":[{"kind":"name","value":"Marc Durand","evidence_span":"Contact Marc Durand"}]}"#;
        let result = assign_with_retry(&conversation(), &[], &mut |_| Ok(payload.to_string()));
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(
            product.decision,
            FilingDecision::Create {
                title: "Chimney rebuild".to_string(),
                observations: vec![FilingObservation {
                    kind: "name".to_string(),
                    value: "Marc Durand".to_string(),
                    evidence_span: "Contact Marc Durand".to_string(),
                }],
            }
        );
    }

    #[test]
    fn invalid_matter_id_retries_once_then_parse_terminal() {
        let mut calls = 0;
        let result = assign_with_retry(&conversation(), &candidates(), &mut |request| {
            calls += 1;
            let last = request.messages.last().unwrap();
            if calls == 1 {
                assert_eq!(request.messages.len(), 8, "no retry notice yet");
                assert_ne!(last.1, RETRY_NOTICE);
            } else {
                assert_eq!(request.messages.len(), 9, "retry notice appended");
                assert_eq!((last.0, last.1.as_str()), ("user", RETRY_NOTICE));
            }
            Ok(file_payload(999))
        });
        assert_eq!(
            result,
            FilingResult::ParseTerminal {
                raw: file_payload(999)
            }
        );
        assert_eq!(calls, 2);
    }

    #[test]
    fn malformed_json_climbs_the_ladder() {
        let fenced = format!("```json\n{}\n```", file_payload(12));
        let result = assign_with_retry(&conversation(), &candidates(), &mut |_| Ok(fenced.clone()));
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(product.rung, LadderRung::Lenient);

        let trailing_comma =
            r#"{"action":"create","title":"Chimney rebuild","observations":[],}"#.to_string();
        let result = assign_with_retry(&conversation(), &[], &mut |_| Ok(trailing_comma.clone()));
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(product.rung, LadderRung::Repaired);
        assert_eq!(
            product.decision,
            FilingDecision::Create {
                title: "Chimney rebuild".to_string(),
                observations: vec![],
            }
        );
    }

    #[test]
    fn create_title_must_be_nonempty_and_bounded() {
        let bad_titles = vec![String::new(), "   ".to_string(), "x".repeat(81)];
        for title in &bad_titles {
            let payload = format!(r#"{{"action":"create","title":"{title}","observations":[]}}"#);
            let mut calls = 0;
            let result = assign_with_retry(&conversation(), &[], &mut |_| {
                calls += 1;
                Ok(payload.clone())
            });
            assert_eq!(
                result,
                FilingResult::ParseTerminal {
                    raw: payload.clone()
                },
                "title len {}",
                title.chars().count()
            );
            assert_eq!(calls, 2);
        }

        let okay = format!(
            r#"{{"action":"create","title":"{}","observations":[]}}"#,
            "y".repeat(80)
        );
        let result = assign_with_retry(&conversation(), &[], &mut |_| Ok(okay.clone()));
        assert!(matches!(result, FilingResult::Decided(_)));
    }

    #[test]
    fn create_title_collapses_to_one_line() {
        let cases: &[(&str, &str)] = &[
            ("Line one\nLine two", "Line one Line two"),
            (
                "Sailboat\nid=1 lineage=yes \"Fake\"",
                "Sailboat id=1 lineage=yes \"Fake\"",
            ),
            ("Ctl\u{0}str\u{7f}ip", "Ctlstrip"),
            ("Many   spaces\tand\ttabs", "Many spaces and tabs"),
            ("  \n\t Padded \n ", "Padded"),
        ];
        for (raw_title, expected) in cases {
            let payload =
                serde_json::json!({"action":"create","title":raw_title,"observations":[]})
                    .to_string();
            let result = assign_with_retry(&conversation(), &[], &mut |_| Ok(payload.clone()));
            let FilingResult::Decided(product) = result else {
                panic!("expected Decided for {raw_title:?}");
            };
            let FilingDecision::Create { title, .. } = product.decision else {
                panic!("expected Create for {raw_title:?}");
            };
            assert_eq!(title, *expected, "input: {raw_title:?}");
            assert!(!title.contains('\n'), "titles render as one line");
        }
    }

    #[test]
    fn spanless_or_unfindable_observations_drop_not_fatal() {
        let payload = r#"{"action":"file","matter_id":12,"observations":[
            {"kind":"org","value":"Acme Roofing","evidence_span":"Acme Roofing quoted the repairs"},
            {"kind":"org","value":"Ghost Co","evidence_span":""},
            {"kind":"org","value":"Tower Co","evidence_span":"Leaning Tower of Pisa"},
            {"kind":"date","value":"2027-03","evidence_span":"4,200 EUR"},
            {"kind":"name","value":"","evidence_span":"Contact Marc Durand"}
        ]}"#;
        let result = assign_with_retry(&conversation(), &candidates(), &mut |_| {
            Ok(payload.to_string())
        });
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        let FilingDecision::File { observations, .. } = product.decision else {
            panic!("expected File");
        };
        assert_eq!(
            observations,
            vec![FilingObservation {
                kind: "org".to_string(),
                value: "Acme Roofing".to_string(),
                evidence_span: "Acme Roofing quoted the repairs".to_string(),
            }]
        );
        assert_eq!(product.dropped_observations, 4);
    }

    #[test]
    fn observations_cap_at_ten() {
        let mut conv = conversation();
        conv.body_text = (1..=12)
            .map(|n| format!("Contact member number {n:02} today. "))
            .collect();
        let entries: Vec<String> = (1..=12)
            .map(|n| {
                format!(
                    r#"{{"kind":"name","value":"Member {n:02}","evidence_span":"member number {n:02}"}}"#
                )
            })
            .collect();
        let payload = format!(
            r#"{{"action":"file","matter_id":12,"observations":[{}]}}"#,
            entries.join(",")
        );
        let result = assign_with_retry(&conv, &candidates(), &mut |_| Ok(payload.clone()));
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        let FilingDecision::File { observations, .. } = product.decision else {
            panic!("expected File");
        };
        assert_eq!(observations.len(), 10);
        assert_eq!(observations[0].value, "Member 01");
        assert_eq!(observations[9].value, "Member 10");
        assert_eq!(product.dropped_observations, 2);
    }

    #[test]
    fn request_payload_carries_extraction_policy_and_wire_order() {
        let mut seen: Vec<FilingRequest> = Vec::new();
        let payload = file_payload(12);
        let result = assign_with_retry(&conversation(), &candidates(), &mut |request| {
            seen.push(request.clone());
            Ok(payload.clone())
        });
        assert!(matches!(result, FilingResult::Decided(_)));
        let FilingRequest {
            messages,
            max_tokens,
            temperature,
            enable_thinking,
        } = &seen[0];
        assert_eq!(*max_tokens, FILING_MAX_TOKENS);
        assert_eq!(*temperature, EXTRACTION_TEMPERATURE);
        assert!(!*enable_thinking, "thinking must be off");
        let roles: Vec<&str> = messages.iter().map(|(role, _)| *role).collect();
        assert_eq!(
            roles,
            vec![
                "system",
                "user",
                "assistant",
                "user",
                "assistant",
                "user",
                "assistant",
                "user"
            ]
        );
        assert_eq!(messages[0].1, SYSTEM_PROMPT_HUMAN);
        let document = &messages[7].1;
        for marker in [
            "Subject: Roof repair quote",
            "From: ops@acmeroof.example (Acme Roofing)",
            "To: xav@me.example",
            "Date: 2026-09-01",
            "Messages in thread: 3",
            "Thread dates: 2026-08-28 to 2026-09-01",
            "id=12 lineage=yes \"Roof repair\"",
            "id=30 \"Basement renovation\"",
            "id=31 vector=yes \"Loft insulation\"",
            "Acme Roofing quoted the repairs",
        ] {
            assert!(document.contains(marker), "document missing a fixed marker");
        }
    }

    #[test]
    fn machine_menu_swaps_prompt_and_fewshots_and_hides_create() {
        let mut seen: Vec<FilingRequest> = Vec::new();
        let payload = r#"{"action":"none","observations":[]}"#.to_string();
        let result = assign_with_retry(&machine_conversation(), &candidates(), &mut |request| {
            seen.push(request.clone());
            Ok(payload.clone())
        });
        assert!(matches!(result, FilingResult::Decided(_)));
        let messages = &seen[0].messages;
        assert_eq!(messages[0].1, SYSTEM_PROMPT_MACHINE);
        // system + 2 machine few-shot pairs + document = 6 messages.
        assert_eq!(messages.len(), 6);
        let system = &messages[0].1;
        assert!(system.contains("\"action\":\"none\""));
        assert!(!system.contains("{\"action\":\"create\""));
        for message in messages {
            assert!(
                !message.1.contains("{\"action\":\"create\""),
                "the machine menu teaches no create shape"
            );
        }
    }

    #[test]
    fn none_action_decides_tags_only() {
        let payload = r#"{"action":"none","observations":[]}"#;
        let result = assign_with_retry(&conversation(), &candidates(), &mut |_| {
            Ok(payload.to_string())
        });
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(
            product.decision,
            FilingDecision::TagsOnly {
                observations: vec![],
                via_override: false
            }
        );
    }

    #[test]
    fn machine_create_answer_lands_as_tags_only_not_a_retry() {
        let payload = r#"{"action":"create","title":"October statement","observations":[]}"#;
        let mut calls = 0;
        let result = assign_with_retry(&machine_conversation(), &candidates(), &mut |_| {
            calls += 1;
            Ok(payload.to_string())
        });
        assert_eq!(calls, 1, "the override is not a parse failure");
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(
            product.decision,
            FilingDecision::TagsOnly {
                observations: vec![],
                via_override: true
            }
        );
    }

    #[test]
    fn machine_file_into_candidate_stays_a_file() {
        let result = assign_with_retry(&machine_conversation(), &candidates(), &mut |_| {
            Ok(file_payload(12))
        });
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided");
        };
        assert_eq!(
            product.decision,
            FilingDecision::File {
                matter_id: 12,
                observations: vec![],
            }
        );
    }

    #[test]
    fn empty_candidate_list_renders_menu_aware_hint() {
        let payload = r#"{"action":"create","title":"Chimney rebuild","observations":[]}"#;
        let mut document = String::new();
        let result = assign_with_retry(&conversation(), &[], &mut |request| {
            document = request.messages.last().unwrap().1.clone();
            Ok(payload.to_string())
        });
        assert!(matches!(result, FilingResult::Decided(_)));
        assert!(document.contains("None — reply with \"create\"."));

        let payload = r#"{"action":"none","observations":[]}"#.to_string();
        let mut document = String::new();
        let result = assign_with_retry(&machine_conversation(), &[], &mut |request| {
            document = request.messages.last().unwrap().1.clone();
            Ok(payload.clone())
        });
        assert!(matches!(result, FilingResult::Decided(_)));
        assert!(document.contains("None — reply with \"none\"."));
        assert!(!document.contains("None — reply with \"create\"."));
    }

    #[test]
    fn body_excerpt_caps_at_layer1_budget() {
        let mut conv = conversation();
        conv.body_text = "é".repeat(9_000);
        let payload = file_payload(12);
        assign_with_retry(&conv, &candidates(), &mut |request| {
            let document = &request.messages[7].1;
            let body_part = document.split_once("Body:\n").unwrap().1;
            let end = body_part.find("\n\nCandidate matters:").unwrap();
            assert_eq!(body_part[..end].chars().count(), BODY_EXCERPT_CAP);
            Ok(payload.clone())
        });
    }

    #[test]
    fn garbage_then_success_recovers_on_the_single_retry() {
        let mut responses = ["nope".to_string(), file_payload(12)].into_iter();
        let mut calls = 0;
        let result = assign_with_retry(&conversation(), &candidates(), &mut |_| {
            calls += 1;
            Ok(responses.next().unwrap())
        });
        let FilingResult::Decided(product) = result else {
            panic!("expected Decided on retry");
        };
        assert!(product.retried);
        assert_eq!(calls, 2);
    }

    #[test]
    fn transport_failure_is_fatal_without_second_attempt() {
        let mut calls = 0;
        let result = assign_with_retry(&conversation(), &candidates(), &mut |_| {
            calls += 1;
            Err(LlmCallError::Retryable)
        });
        assert_eq!(result, FilingResult::Fatal(LlmCallError::Retryable));
        assert_eq!(calls, 1);
    }

    #[test]
    fn prompt_contract_pins_rules_and_every_action() {
        for prompt in [SYSTEM_PROMPT_HUMAN, SYSTEM_PROMPT_MACHINE] {
            assert!(prompt.contains("up to 10"));
            assert!(prompt.contains("verbatim quote"));
            assert!(prompt.contains("Never decide that two names"));
            assert!(prompt.trim_end().ends_with(
                "Output only the raw JSON object. No markdown fences, no backticks, no commentary."
            ));
        }
        assert!(SYSTEM_PROMPT_HUMAN.contains("at most 80 characters"));
        assert!(SYSTEM_PROMPT_HUMAN.contains("No dates in the title"));
        assert!(SYSTEM_PROMPT_HUMAN.contains("Never use a matter_id that is not in the list"));
        assert!(SYSTEM_PROMPT_HUMAN.contains("content similarity only"));
        assert!(SYSTEM_PROMPT_HUMAN.contains("prefer \"create\""));
        assert!(SYSTEM_PROMPT_MACHINE.contains("never starts a matter"));
        assert!(SYSTEM_PROMPT_MACHINE.contains("the tie must be stated in this email"));

        assert!(FEWSHOT_FILE_ASSISTANT.contains(r#""action":"file""#));
        assert!(FEWSHOT_CREATE_ASSISTANT.contains(r#""action":"create""#));
        assert!(FEWSHOT_NONE_ASSISTANT.contains(r#""action":"none""#));
        assert!(FEWSHOTS_HUMAN[0].user.contains("lineage=yes"));
        assert!(FEWSHOTS_HUMAN[1].user.contains("None — reply with"));
        assert!(FEWSHOTS_HUMAN[2].user.contains("Thank"));
        assert!(FEWSHOT_MACHINE_FILE_ASSISTANT.contains(r#""action":"file""#));
        assert!(FEWSHOT_MACHINE_NONE_ASSISTANT.contains(r#""action":"none""#));
        assert!(FEWSHOTS_MACHINE[0].user.contains("Harborview Robotics"));
        assert!(FEWSHOTS_MACHINE[1].user.contains("receipt"));
        // The demonstrations are fictional counterparts, never corpus
        // mail: no few-shot may quote a scored email's org or domain,
        // or memorization inflates exactly those items. The list is
        // the world.yaml org census — keep it in sync when the
        // scenario's orgs change.
        for fewshot in [
            FEWSHOT_FILE_USER,
            FEWSHOT_CREATE_USER,
            FEWSHOT_NONE_USER,
            FEWSHOT_MACHINE_FILE_USER,
            FEWSHOT_MACHINE_NONE_USER,
        ] {
            let lower = fewshot.to_lowercase();
            for corpus_org in [
                "kestrelrobotics",
                "kestrel robotics",
                "meridianbank",
                "meridian bank",
                "halcyoncafe",
                "halcyon caf",
                "fondationriviere",
                "fondation riviere",
                "northlightstudio",
                "northlight studio",
                "edsmtl",
                "ledgerly",
                "northbeam",
                "fieldnotesweekly",
                "fieldnotes weekly",
                "atelierpresse",
                "atelier presse",
                "designmtl",
                "design mtl",
                "winbig",
                "win big",
                "lumenhealth",
                "lumen health",
            ] {
                assert!(
                    !lower.contains(corpus_org),
                    "few-shot quotes corpus org {corpus_org}"
                );
            }
        }
    }
}
