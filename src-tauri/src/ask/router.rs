//! Router stage of ask: the prompt and function-calling tool menu
//! that turn a user question into a lookup decision, plus defensive
//! parsing of the tool-call arguments. Only the question itself ever
//! enters the prompt — never mail content. The tool NAME selects the
//! action; the arguments STRING is raw model output and climbs the
//! strict→lenient→repair ladder with coercion for observed argument
//! quirks. Parse failures surface as `None`; raw model output is
//! never logged or embedded in error strings.

use serde::Deserialize;

use crate::ask::form::Lang;
use crate::mlx::complete::ToolSpec;
use crate::mlx::json::{lenient_value, strip_markdown_fences, strip_think_spans};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    None,
    Search,
    Counts,
    Senders,
    Facts,
}

/// Result ordering for search actions: relevance (bm25) by default,
/// or strict recency for superlative questions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Order {
    Recent,
}

/// Point-in-time selector for a fact lookup: the newest live value
/// (current) or the one before it, superseded rows included
/// (previous). A decision without a version means current, so
/// coercion only ever produces `Some(Previous)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FactVersion {
    Current,
    Previous,
}

/// Folder hint extracted from the question. Unknown values coerce to
/// Any — it is a soft scoping hint, not a hard enum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mailbox {
    #[default]
    Any,
    Inbox,
    Sent,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct RouterDecision {
    pub action: Action,
    #[serde(default)]
    pub terms: Vec<String>,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub mailbox: Mailbox,
    #[serde(default)]
    pub since_days: Option<u32>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub order: Option<Order>,
    #[serde(default)]
    pub conversation: bool,
    /// lookup_facts parameters: the fact kind the question asks
    /// about (deadline|amount|promise|status — unknown values drop),
    /// the who/what copied from the question, and the point in time
    /// (None = current). Consumed only by the facts arm; other
    /// actions strip them in coercion.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub version: Option<FactVersion>,
    /// The language the question itself is written in, for picking
    /// fixed answer sentences. Expected on every call: a usable
    /// decision without it gets one corrective retry, and a double
    /// omission proceeds in English. Unknown values drop the hint
    /// rather than fail the decision.
    #[serde(default)]
    pub lang: Option<Lang>,
}

impl Default for RouterDecision {
    fn default() -> Self {
        Self {
            action: Action::Search,
            terms: Vec::new(),
            sender: None,
            to: None,
            mailbox: Mailbox::Any,
            since_days: None,
            unread_only: false,
            order: None,
            conversation: false,
            kind: None,
            subject: None,
            version: None,
            lang: None,
        }
    }
}

pub(crate) fn router_prompt(question: &str) -> String {
    format!(
        "You convert a question about the user's email into a lookup decision. Always call exactly one of the tools — search_mail, count_mail, list_senders, lookup_facts, or answer_directly. Never answer the question in prose: a reply that calls no tool is a failure.

Choose the tool:
- search_mail finds specific messages. Questions about what needs a reply, attention, or follow-up ARE about the user's email — route them as search_mail with unread_only true. Questions asking who a named person is (\"who is Rollo Dupont?\", \"who's Marie?\") are also about the user's email — route them as search_mail with the person's name in sender and empty terms.
- count_mail answers questions about how many messages there are.
- list_senders answers who-sent questions: \"who emailed me\", \"who wrote to me\", \"list the people who sent me mail\" — call it WITHOUT terms for the plain list of people. Follow-ups narrowing by topic (\"which of them mentioned the contract?\", \"which senders wrote about X\") call it WITH the topic keywords in terms. It is for questions about the people who sent mail, never the messages themselves — when the question explicitly asks for an email or message itself (\"which email…\", \"find the message…\"), use search_mail.
- lookup_facts answers fact questions about a deadline, an amount of money, a promise, or a status: \"what is the deadline for X?\", \"how much does X cost?\", \"what did they promise?\", \"what is the status of X?\". It reads the stored fact layer, not the mail text. Call it with kind (deadline, amount, promise, or status) and subject (the who/what the question names, copied from the question). Add version \"previous\" when the question asks what the value was rather than what it is now — \"before the correction\", \"after the first change\", \"the earlier/prior/first stage\", and \"the stage just before\" all take version \"previous\". A question that merely mentions a date but asks for the mail itself (\"find the email with the deadline\") is search_mail.
- answer_directly is for questions that are not about the user's email at all: chat, greetings, capabilities, weather.

Parameter semantics (shared by search_mail and count_mail):
- terms: one to six search keywords taken from the question; empty for answer_directly and usually empty for count_mail.
- sender: the name or email address the mail is FROM, but only if the question names one; otherwise omit it. Use the bare name or address (\"Rollo\", \"info@zorbia.com\"), never a phrase like \"the zorbia address\".
- to: the name or email address the mail was sent TO — set this for questions about mail the user sent to someone. Same bare-name-or-address rule.
- mailbox: \"sent\" when the question is about mail the user sent, \"inbox\" when explicitly about the inbox, otherwise \"any\".
- since_days: an integer day window for an implied time range (\"this week\" is 7, \"this month\" is 30); omit it when no time range is implied.
- unread_only: true only for questions about unread mail.
- order: \"recent\" when the question asks for the last/most recent/latest mail; omit it otherwise. Only for search_mail.
- conversation: true when the question asks about a conversation or thread as a whole. Only for search_mail.
- lang: the language the question itself is written in — \"fr\" for French, \"en\" for English. Set it on every call, answer_directly included.
list_senders takes only three parameters: terms (the topic keywords when the question narrows the senders by topic), since_days (the day window), and lang.
lookup_facts takes only four parameters: kind (deadline, amount, promise, or status), subject (the who/what the question names, copied from the question), version (\"previous\" for the value before the latest one — \"before X\", \"after the Nth change\", the earlier stage — omit it for the current value), and lang.

Example:
Question: how many unread emails are from Alice this week?
count_mail with {{\"sender\": \"Alice\", \"since_days\": 7, \"unread_only\": true, \"lang\": \"en\"}}

Example:
Question: what did Sarah send me about the contract?
search_mail with {{\"terms\": [\"contract\"], \"sender\": \"Sarah\", \"lang\": \"en\"}}

Example:
Question: what did I send to Bob about the contract last month?
search_mail with {{\"terms\": [\"contract\"], \"to\": \"Bob\", \"mailbox\": \"sent\", \"since_days\": 30, \"lang\": \"en\"}}

Example:
Question: what was my most recent conversation with Bob about?
search_mail with {{\"sender\": \"Bob\", \"order\": \"recent\", \"conversation\": true, \"lang\": \"en\"}}

Example:
Question: who emailed me this week?
list_senders with {{\"since_days\": 7, \"lang\": \"en\"}}

Example:
Question: which of them mentioned the loft?
list_senders with {{\"terms\": [\"loft\"], \"lang\": \"en\"}}

Example:
Question: qui m'a écrit au sujet du loft ?
list_senders with {{\"terms\": [\"loft\"], \"lang\": \"fr\"}}

Example:
Question: who's been emailing me about the loft?
list_senders with {{\"terms\": [\"loft\"], \"lang\": \"en\"}}

Example:
Question: which email mentioned the loft?
search_mail with {{\"terms\": [\"loft\"], \"lang\": \"en\"}}

Example:
Question: what is the deadline for the Meridian invoice?
lookup_facts with {{\"kind\": \"deadline\", \"subject\": \"Meridian invoice\", \"lang\": \"en\"}}

Example:
Question: quel est le montant de la facture Meridian ?
lookup_facts with {{\"kind\": \"amount\", \"subject\": \"facture Meridian\", \"lang\": \"fr\"}}

Example:
Question: what was the Halcyon rebrand balance before the correction?
lookup_facts with {{\"kind\": \"amount\", \"subject\": \"halcyon rebrand balance\", \"version\": \"previous\", \"lang\": \"en\"}}

Example:
Question: what's the weather tomorrow?
answer_directly with {{\"lang\": \"en\"}}.

Example:
Question: who is Rollo Dupont?
search_mail with {{\"sender\": \"Rollo Dupont\", \"lang\": \"en\"}}

Question: {question}
Call exactly one tool now."
    )
}

/// The tools menu: one tool per action, so the action is the tool
/// NAME and an empty/no-tool reply is unambiguously a failure, never
/// a hidden \"none\". Parameter sets mirror the RouterDecision fields
/// each action's executor actually consumes, so coerce/sanitize/
/// normalize stay valid unchanged.
pub(crate) fn router_tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "search_mail",
            description: "Find specific messages in the user's mail: particular emails, conversations, mail from or to a named person, mail needing reply or attention.",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "terms": {
                        "type": "array", "items": { "type": "string" },
                        "description": "One to six search keywords taken from the question."
                    },
                    "sender": {
                        "type": "string",
                        "description": "Bare name or email address the mail is FROM, only when the question names one."
                    },
                    "to": {
                        "type": "string",
                        "description": "Bare name or email address the mail was sent TO, for questions about mail the user sent."
                    },
                    "mailbox": {
                        "type": "string", "enum": ["any", "inbox", "sent"],
                        "description": "Folder hint: sent for mail the user sent, inbox when explicit, any otherwise."
                    },
                    "since_days": {
                        "type": "integer",
                        "description": "Day window for an implied time range (this week = 7, this month = 30); omit when none."
                    },
                    "unread_only": {
                        "type": "boolean",
                        "description": "True only for questions about unread mail."
                    },
                    "order": {
                        "type": "string", "enum": ["recent"],
                        "description": "Use when the question asks for the last/most recent/latest mail."
                    },
                    "conversation": {
                        "type": "boolean",
                        "description": "True when the question asks about a conversation or thread as a whole."
                    },
                    "lang": {
                        "type": "string", "enum": ["en", "fr"],
                        "description": "Language of the question itself: en for English, fr for French. Must always be included, on every tool call."
                    }
                }
            }),
        },
        ToolSpec {
            name: "count_mail",
            description: "Answer questions about how many messages there are (totals, unread counts, per-person or per-topic counts).",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "terms": {
                        "type": "array", "items": { "type": "string" },
                        "description": "Keywords scoping the count (e.g. how many mention the contract); usually empty."
                    },
                    "sender": {
                        "type": "string",
                        "description": "Bare name or email address to count mail from."
                    },
                    "to": {
                        "type": "string",
                        "description": "Bare name or email address to count mail sent to."
                    },
                    "mailbox": {
                        "type": "string", "enum": ["any", "inbox", "sent"],
                        "description": "Folder hint: sent, inbox, or any."
                    },
                    "since_days": {
                        "type": "integer",
                        "description": "Day window for an implied time range; omit when none."
                    },
                    "unread_only": {
                        "type": "boolean",
                        "description": "True only when counting unread mail."
                    },
                    "lang": {
                        "type": "string", "enum": ["en", "fr"],
                        "description": "Language of the question itself: en for English, fr for French. Must always be included, on every tool call."
                    }
                }
            }),
        },
        ToolSpec {
            name: "list_senders",
            description: "List the people who sent the user mail (who emailed me, who wrote to me). With terms, narrow to the senders whose mail matches the keywords. For questions about people who sent mail; when the user explicitly asks for an email or message itself, use search_mail instead.",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "terms": {
                        "type": "array", "items": { "type": "string" },
                        "description": "One to six keywords narrowing which senders to list (which of them mentioned X); omit for the plain who-emailed-me list."
                    },
                    "since_days": {
                        "type": "integer",
                        "description": "Day window for an implied time range (this week = 7, this month = 30); omit when none."
                    },
                    "lang": {
                        "type": "string", "enum": ["en", "fr"],
                        "description": "Language of the question itself: en for English, fr for French. Must always be included, on every tool call."
                    }
                }
            }),
        },
        ToolSpec {
            name: "lookup_facts",
            description: "Answer fact questions about a deadline, an amount of money, a promise, or a status (what the deadline is, how much, what was promised, the current status) from the user's stored fact layer. Questions that merely mention a date but ask for the mail itself are search_mail.",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string", "enum": ["deadline", "amount", "promise", "status"],
                        "description": "The fact kind the question asks about: deadline, amount, promise, or status."
                    },
                    "subject": {
                        "type": "string",
                        "description": "The who/what the question names, copied from the question: a person, a topic, a project, an invoice."
                    },
                    "version": {
                        "type": "string", "enum": ["current", "previous"],
                        "description": "Which point in time: previous for the value before the latest one (before X, after the Nth change, the earlier stage); omit for the current value."
                    },
                    "lang": {
                        "type": "string", "enum": ["en", "fr"],
                        "description": "Language of the question itself: en for English, fr for French. Must always be included, on every tool call."
                    }
                }
            }),
        },
        ToolSpec {
            name: "answer_directly",
            description: "The question is not about the user's email: chat, greetings, capabilities questions, weather. The answer is produced without a mail lookup.",
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "lang": {
                        "type": "string", "enum": ["en", "fr"],
                        "description": "Language of the question itself: en for English, fr for French. Must always be included, on every tool call."
                    }
                }
            }),
        },
    ]
}

/// The action a tool name selects; unknown names are bad output
/// (corrective-retry path), not a decision.
pub(crate) fn tool_action(name: &str) -> Option<Action> {
    match name {
        "search_mail" => Some(Action::Search),
        "count_mail" => Some(Action::Counts),
        "list_senders" => Some(Action::Senders),
        "lookup_facts" => Some(Action::Facts),
        "answer_directly" => Some(Action::None),
        _ => None,
    }
}

/// The user turn sent back beside the failed assistant reply for the
/// one corrective retry. Fixed string: no question or model text.
/// Covers both failure shapes: a prose answer (no tool call at all)
/// and a call to an unknown or malformed tool.
pub(crate) fn corrective_instruction() -> &'static str {
    "That reply was not a valid call to one of the tools. You must always call exactly one of the tools — search_mail, count_mail, list_senders, lookup_facts, or answer_directly — and never answer in prose. Call the right tool for the question above now."
}

/// The corrective user turn for a usable tool call that omitted the
/// language tag: the retry must repeat the call with `lang` included.
pub(crate) fn missing_lang_instruction() -> &'static str {
    "That tool call omitted the lang parameter. You must always include the lang parameter in every tool call — \"fr\" when the question is written in French, \"en\" for English. Call the tool again for the question above with lang included now."
}

/// The tool-role message answering the failed assistant tool call in
/// the corrective retry (the OpenAI protocol shape): a fixed string
/// keyed to the echoed call id. Two classes: an unusable call gets
/// the invalid-tool string; a usable call that omitted only the
/// language tag gets the missing-lang string, because the call was
/// otherwise valid.
pub(crate) const INVALID_TOOL_REPLY: &str = "invalid tool or arguments";
pub(crate) const MISSING_LANG_TOOL_REPLY: &str = "tool call is missing the lang parameter";

/// Strict → lenient → repaired over the tool-call arguments STRING:
/// strict JSON, then think spans and fences stripped with the JSON
/// substring coerced field-by-field, then a repair pass that can
/// close truncated output. The action comes from the tool name, not
/// the arguments. `None` only when every rung fails. A strict parse
/// that coerces to nothing (a non-object top level, e.g. the object
/// double-wrapped in an array) falls through to the lenient rung,
/// whose substring extraction can still reach the object inside.
pub(crate) fn parse_tool_arguments(action: Action, raw: &str) -> Option<RouterDecision> {
    let trimmed = raw.trim();
    // No parameters is valid tool usage — every parameter on every
    // tool is optional. The bare "null" literal is the same
    // zero-parameter shape (a runtime stringifying a null arguments
    // object); anything else would burn the corrective retry on an
    // already-decided reply.
    if trimmed.is_empty() || trimmed == "null" {
        return Some(normalize(RouterDecision {
            action,
            ..Default::default()
        }));
    }
    let cleaned = strip_markdown_fences(&strip_think_spans(trimmed));
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&cleaned) {
        if let Some(decision) = coerce(&value, action).map(normalize) {
            return Some(decision);
        }
    }
    if let Some(value) = lenient_value(&cleaned) {
        return coerce(&value, action).map(normalize);
    }
    let repaired = jsonrepair_rs::jsonrepair(&cleaned).ok()?;
    let value: serde_json::Value = serde_json::from_str(&repaired).ok()?;
    coerce(&value, action).map(normalize)
}

/// Time words the router copies into terms alongside a since_days
/// window ("who emailed me this week") — the window already carries
/// the meaning, so they only AND the query down.
const TIME_TERMS: &[&str] = &[
    "week",
    "weeks",
    "month",
    "months",
    "day",
    "days",
    "today",
    "yesterday",
    "year",
    "years",
    "hour",
    "hours",
];

/// The fact kinds lookup_facts can look up. An unknown kind drops
/// the same way an unknown language drops — the decision proceeds
/// without it and the facts arm answers with the honest miss.
const FACT_KINDS: &[&str] = &["deadline", "amount", "promise", "status"];

/// Deterministic guards on router output, mirroring the fallback
/// keyword rules: structural recency/conversation words never leak
/// into terms (they AND an otherwise good match to zero), question
/// stopwords the router copies into terms are dropped the same way,
/// time words drop beside a window, and a recency ORDER supersedes a
/// time window — "the last email" must not become "recent emails",
/// which can exclude the newest-but-old message the question asks
/// about.
fn normalize(mut decision: RouterDecision) -> RouterDecision {
    let had_window = decision.since_days.is_some();
    let structural = |term: &str| {
        let lower = term.to_lowercase();
        RECENCY_TOKENS.contains(&lower.as_str()) || CONVERSATION_TOKENS.contains(&lower.as_str())
    };
    decision.terms.retain(|term| {
        let lower = term.to_lowercase();
        let bare_number = !term.is_empty() && term.chars().all(|c| c.is_ascii_digit());
        !structural(&lower)
            && !STOPWORDS.contains(&lower.as_str())
            && !(had_window && TIME_TERMS.contains(&lower.as_str()))
            // "last 2 weeks": beside a window the count word is noise,
            // and as an FTS token it erases messages that lack it.
            && !(had_window && bare_number)
    });
    if decision.order == Some(Order::Recent) {
        decision.since_days = None;
    }
    decision
}

/// Field-by-field extraction from a parsed arguments object. Local
/// models emit these argument quirks: arrays arriving as JSON-encoded
/// strings, booleans as strings including capital-T "True", and
/// singular/plural key drift ("term" for "terms"). Unknown values
/// degrade the same way the prompt-JSON path always did (soft hints
/// vanish, hard fields fail the decision). A list_senders call
/// carries only terms/since_days/lang in the schema; sender/to/
/// mailbox values the model attaches anyway are stripped here so the
/// decision (and the trace built from it) never claims parameters
/// the senders arm does not consume. A lookup_facts call carries
/// only kind/subject/version/lang; every mail parameter attached
/// anyway is stripped by the same rule.
fn coerce(value: &serde_json::Value, action: Action) -> Option<RouterDecision> {
    // Only object-shaped arguments carry parameters; a repaired bare
    // string or array is not a decision.
    if !value.is_object() {
        return None;
    }
    let terms = value
        .get("terms")
        .or_else(|| value.get("term"))
        .map(coerce_terms)
        .unwrap_or_default();
    let sender = value
        .get("sender")
        .and_then(|v| v.as_str())
        .and_then(clean_copied_text);
    let to = value
        .get("to")
        .and_then(|v| v.as_str())
        .and_then(clean_copied_text);
    let mailbox_raw = value
        .get("mailbox")
        .and_then(|v| v.as_str())
        .map(str::to_lowercase);
    let mailbox = match mailbox_raw.as_deref() {
        Some("inbox") => Mailbox::Inbox,
        Some("sent") => Mailbox::Sent,
        _ => Mailbox::Any,
    };
    let since_days = value.get("since_days").and_then(coerce_number);
    let unread_only = value
        .get("unread_only")
        .and_then(coerce_bool)
        .unwrap_or(false);
    let order_raw = value
        .get("order")
        .and_then(|v| v.as_str())
        .map(str::to_lowercase);
    let order = match order_raw.as_deref() {
        Some("recent") => Some(Order::Recent),
        _ => None,
    };
    let conversation = value
        .get("conversation")
        .and_then(coerce_bool)
        .unwrap_or(false);
    let kind = value
        .get("kind")
        .and_then(|v| v.as_str())
        .map(|text| text.trim().to_lowercase())
        .filter(|kind| FACT_KINDS.contains(&kind.as_str()));
    let subject = value
        .get("subject")
        .and_then(|v| v.as_str())
        .and_then(clean_copied_text);
    let version = value
        .get("version")
        .and_then(|v| v.as_str())
        .and_then(|text| match text.trim().to_ascii_lowercase().as_str() {
            "previous" => Some(FactVersion::Previous),
            _ => None,
        });
    let lang = value.get("lang").and_then(coerce_lang);
    let (sender, to, mailbox) = match action {
        Action::Senders | Action::Facts => (None, None, Mailbox::Any),
        _ => (sender, to, mailbox),
    };
    let (terms, since_days, unread_only, order, conversation) = match action {
        Action::Facts => (Vec::new(), None, false, None, false),
        // A thread path exists only for a search.
        Action::Search => (terms, since_days, unread_only, order, conversation),
        _ => (terms, since_days, unread_only, order, false),
    };
    let (kind, subject, version) = match action {
        Action::Facts => (kind, subject, version),
        _ => (None, None, None),
    };
    Some(RouterDecision {
        action,
        terms,
        sender,
        to,
        mailbox,
        since_days,
        unread_only,
        order,
        conversation,
        kind,
        subject,
        version,
        lang,
    })
}

fn coerce_terms(value: &serde_json::Value) -> Vec<String> {
    if let Some(items) = value.as_array() {
        return clean_terms(items.iter().filter_map(|item| item.as_str()));
    }
    let Some(text) = value.as_str() else {
        return Vec::new();
    };
    let trimmed = text.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        if let Ok(serde_json::Value::Array(items)) = serde_json::from_str(trimmed) {
            return clean_terms(items.iter().filter_map(|item| item.as_str()));
        }
    }
    clean_terms(std::iter::once(trimmed))
}

fn coerce_bool(value: &serde_json::Value) -> Option<bool> {
    value.as_bool().or_else(|| {
        value
            .as_str()
            .and_then(|text| match text.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            })
    })
}

/// Case-insensitive fold of the language hint: bare codes and full
/// language names both appear in model output. An unknown value is
/// None — the hint drops, never the decision.
fn coerce_lang(value: &serde_json::Value) -> Option<Lang> {
    let text = value.as_str()?;
    match text.trim().to_ascii_lowercase().as_str() {
        "en" | "english" => Some(Lang::En),
        "fr" | "french" | "français" | "francais" => Some(Lang::Fr),
        _ => None,
    }
}

fn coerce_number(value: &serde_json::Value) -> Option<u32> {
    let number = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|t| t.trim().parse::<f64>().ok()))?;
    // NaN passes every float comparison and saturates to 0 as u32 —
    // a zero-width window outside the 1..365 clamp contract. Infinite
    // values clamp normally (inf → 365, -inf → 1).
    if number.is_nan() {
        return None;
    }
    Some(clamp_since_days(number))
}

fn clean_terms<'a, I: IntoIterator<Item = &'a str>>(terms: I) -> Vec<String> {
    terms
        .into_iter()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .take(6)
        .map(|t| t.chars().take(64).collect())
        .collect()
}

fn clean_copied_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    // Live-router quirk: values sometimes arrive one layer over-quoted
    // ("\"name\""). A bare name or address never carries wrapping
    // quotes, so strip one layer before the contract checks.
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(trimmed);
    (!unquoted.is_empty() && unquoted.chars().count() <= 120).then(|| unquoted.to_string())
}

fn clamp_since_days(n: f64) -> u32 {
    if n <= 0.0 {
        1
    } else {
        n.round().clamp(1.0, 365.0) as u32
    }
}

const STOPWORDS: &[&str] = &[
    "the",
    "a",
    "an",
    "of",
    "from",
    "about",
    "any",
    "me",
    "my",
    "i",
    "is",
    "are",
    "was",
    "what",
    "when",
    "who",
    "how",
    "in",
    "on",
    "for",
    "to",
    "and",
    "or",
    "with",
    "last",
    "latest",
    "recent",
    "most",
    "this",
    "that",
    "do",
    "does",
    "did",
    "mail",
    "email",
    "conversation",
    "thread",
];

/// Recency words set order=recent and never leak into terms — "most
/// recent" is the emphatic form of "recent", so one token set covers
/// both.
const RECENCY_TOKENS: &[&str] = &["last", "latest", "recent"];
const CONVERSATION_TOKENS: &[&str] = &["conversation", "thread"];

/// Articles and fillers that can open a capitalized phrase after
/// "who is" without naming a person ("Who is The Sender of the
/// invoice?"). French determiners included for "qui est" questions.
const NAME_ARTICLES: &[&str] = &[
    "the", "a", "an", "my", "this", "that", "le", "la", "les", "un", "une",
];

/// The person a canonical who-is question asks about: "who is/who's
/// {Name}" or French "qui est {Name}". The name is the following 1-4
/// name-like capitalized words, ending at sentence punctuation, a
/// comma clause, a possessive, or any non-name word. `None` when the
/// question is not that shape: an article-opening phrase ("who is The
/// Sender…") names no person, and a name the 4-word cap truncated is
/// refused rather than answered partially.
pub(crate) fn who_is_named(question: &str) -> Option<String> {
    let tokens: Vec<&str> = question.split_whitespace().collect();
    let start = match tokens.as_slice() {
        [who, second, ..]
            if who.eq_ignore_ascii_case("who") && second.eq_ignore_ascii_case("is") =>
        {
            2
        }
        [who_s, ..] if who_s.replace('’', "'").to_lowercase() == "who's" => 1,
        [qui, est, ..] if qui.eq_ignore_ascii_case("qui") && est.eq_ignore_ascii_case("est") => 2,
        _ => return None,
    };
    let mut name: Vec<&str> = Vec::new();
    for token in &tokens[start..] {
        let stripped = token.trim_end_matches([',', '?', '!', ';', ':']);
        let terminator = stripped.len() < token.len();
        let possessive = stripped
            .strip_suffix("'s")
            .or_else(|| stripped.strip_suffix("’s"));
        let candidate = possessive.unwrap_or(stripped);
        if name.is_empty() && NAME_ARTICLES.contains(&candidate.to_lowercase().as_str()) {
            return None;
        }
        let name_like = !candidate.is_empty()
            && candidate
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '\'' | '’' | '.'));
        let capitalized = candidate.chars().next().is_some_and(char::is_uppercase);
        if !name_like || !capitalized {
            break;
        }
        if name.len() == 4 {
            // The cap, not the question, ended the name — refuse
            // rather than answer for a truncated person.
            return None;
        }
        name.push(candidate);
        if possessive.is_some() || terminator {
            break;
        }
    }
    let joined = name.join(" ");
    let joined = joined.trim_end_matches('.');
    (!joined.is_empty()).then(|| joined.to_string())
}

/// Deterministic guard on the who-is shape: whatever the router
/// decided, a question asking who a named person is must scope the
/// retrieval to that person, so an unknown name reaches the literal
/// refusal instead of an ungrounded answer. Fires only when the
/// router named neither contact; a filled sender/to is trusted.
/// Returns the decision and whether the guard rewrote it — the trace
/// must never attribute a rescued decision to the model alone. The
/// injected name passes the same `clean_copied_text` contract as
/// model-provided senders.
pub(crate) fn apply_who_is_backstop(
    question: &str,
    decision: RouterDecision,
) -> (RouterDecision, bool) {
    if decision.sender.is_some() || decision.to.is_some() {
        return (decision, false);
    }
    match who_is_named(question).and_then(|name| clean_copied_text(&name)) {
        Some(name) => (
            RouterDecision {
                action: Action::Search,
                sender: Some(name),
                terms: Vec::new(),
                ..decision
            },
            true,
        ),
        None => (decision, false),
    }
}

/// Deterministic repair for a conversation flag the model drops: the
/// router teaches `"conversation": true` for questions about a
/// conversation as a whole ("most recent conversation with X"), but
/// the model sometimes keeps the contact scope and omits the boolean.
/// When the question names a conversation and the decision is already
/// a contact-scoped search, the flag is the documented route for that
/// question shape, not model discretion. Only the singular word
/// "conversation" forces the flag: "conversations"/"conversational"
/// ask for breadth, and "thread" also appears in value-table and
/// count phrasings ("the final value of X in its thread") where a
/// forced flag would re-route the question away from its answer. A
/// decision carrying topic terms never forces, even with a recency
/// order: conversation retrieval discards terms entirely, so a
/// forced flag would answer the contact's newest conversation
/// whatever its topic, while the un-forced search path still honors
/// sender, terms and recency together.
pub(crate) fn apply_conversation_backstop(
    question: &str,
    decision: RouterDecision,
) -> (RouterDecision, bool) {
    let names_conversation = question
        .to_lowercase()
        .split_whitespace()
        .any(|token| token.trim_matches(|c: char| !c.is_alphanumeric()) == "conversation");
    let carries_terms = !decision.terms.is_empty();
    if decision.conversation
        || decision.action != Action::Search
        || (decision.sender.is_none() && decision.to.is_none())
        || !names_conversation
        || carries_terms
    {
        return (decision, false);
    }
    (
        RouterDecision {
            conversation: true,
            ..decision
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_name_selects_the_action() {
        assert_eq!(tool_action("search_mail"), Some(Action::Search));
        assert_eq!(tool_action("count_mail"), Some(Action::Counts));
        assert_eq!(tool_action("list_senders"), Some(Action::Senders));
        assert_eq!(tool_action("lookup_facts"), Some(Action::Facts));
        assert_eq!(tool_action("answer_directly"), Some(Action::None));
        assert_eq!(tool_action("searchmail"), None);
        assert_eq!(tool_action("delete_mail"), None);
        assert_eq!(tool_action(""), None);
    }

    #[test]
    fn strict_json_parses_to_decision() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["invoice","acme"],"sender":"billing@acme.com","mailbox":"any","since_days":30,"unread_only":true,"order":"recent","conversation":true}"#,
        )
        .unwrap();
        // since_days:30 is dropped: a recency order supersedes a window.
        assert_eq!(
            d,
            RouterDecision {
                action: Action::Search,
                terms: vec!["invoice".to_string(), "acme".to_string()],
                sender: Some("billing@acme.com".to_string()),
                to: None,
                mailbox: Mailbox::Any,
                since_days: None,
                unread_only: true,
                order: Some(Order::Recent),
                conversation: true,
                kind: None,
                subject: None,
                version: None,
                lang: None,
            }
        );
    }

    #[test]
    fn arguments_carry_the_tool_action_not_their_own() {
        // The tool name is the action; an action key inside arguments
        // (old-model habit) is ignored, never trusted.
        let d = parse_tool_arguments(
            Action::Counts,
            r#"{"action":"search","terms":[],"sender":null}"#,
        )
        .unwrap();
        assert_eq!(d.action, Action::Counts);
    }

    #[test]
    fn old_outputs_without_new_fields_parse_via_defaults() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["invoice"],"sender":null,"to":null,"unread_only":false}"#,
        )
        .unwrap();
        assert_eq!(d.order, None);
        assert!(!d.conversation);
    }

    #[test]
    fn unknown_order_value_coerces_to_none() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"Sure: {"terms":["x"],"order":"oldest","conversation":"yes"} bye"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["x".to_string()]);
        assert_eq!(d.order, None);
        assert!(!d.conversation);
    }

    #[test]
    fn to_and_mailbox_parse_and_coerce() {
        let d = parse_tool_arguments(
            Action::Search,
            "Sure! {\"terms\":[\"contract\"],\"to\":\"Bob\",\"mailbox\":\"sent\"} done",
        )
        .unwrap();
        assert_eq!(d.to.as_deref(), Some("Bob"));
        assert_eq!(d.mailbox, Mailbox::Sent);

        // Unknown mailbox values are a soft hint: coerce to Any.
        let d =
            parse_tool_arguments(Action::Search, r#"{"terms":["x"],"mailbox":"drafts"}"#).unwrap();
        assert_eq!(d.mailbox, Mailbox::Any);
    }

    #[test]
    fn json_fenced_with_language_tag_parses() {
        let raw = "```json\n{\"terms\":[]}\n```";
        let d = parse_tool_arguments(Action::Counts, raw).unwrap();
        assert_eq!(
            d,
            RouterDecision {
                action: Action::Counts,
                ..Default::default()
            }
        );
    }

    #[test]
    fn json_in_bare_fences_parses() {
        let raw = "```\n{}\n```";
        assert_eq!(
            parse_tool_arguments(Action::None, raw).unwrap().action,
            Action::None
        );
    }

    #[test]
    fn json_wrapped_in_prose_parses() {
        let raw = "Sure, here it is: {\"terms\":[\"report\"]} Hope that helps!";
        let d = parse_tool_arguments(Action::Search, raw).unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.terms, vec!["report".to_string()]);
    }

    #[test]
    fn non_object_arguments_are_none() {
        assert!(parse_tool_arguments(Action::Search, r#"["not","an","object"]"#).is_none());
        assert!(parse_tool_arguments(Action::Search, r#""just a string""#).is_none());
        assert!(parse_tool_arguments(Action::Search, "42").is_none());
    }

    #[test]
    fn array_wrapped_object_falls_through_to_the_lenient_rung() {
        // The object double-wrapped in an array parses strictly but
        // coerces to nothing; the lenient rung's substring extraction
        // reaches the object inside instead of refusing the decision.
        let d = parse_tool_arguments(
            Action::Search,
            r#"[{"terms":["contract"],"sender":"Sarah"}]"#,
        )
        .unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.terms, vec!["contract".to_string()]);
        assert_eq!(d.sender.as_deref(), Some("Sarah"));

        let d = parse_tool_arguments(Action::Search, r#"[{"terms":["x"]}]"#).unwrap();
        assert_eq!(d.terms, vec!["x".to_string()]);
    }

    #[test]
    fn mailbox_and_order_matching_is_case_insensitive() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["x"],"mailbox":"Sent","order":"RECENT"}"#,
        )
        .unwrap();
        assert_eq!(d.mailbox, Mailbox::Sent);
        assert_eq!(d.order, Some(Order::Recent));

        let d = parse_tool_arguments(Action::Counts, r#"{"mailbox":"INBOX"}"#).unwrap();
        assert_eq!(d.mailbox, Mailbox::Inbox);
    }

    #[test]
    fn lang_parses_codes_and_language_names_case_insensitively() {
        for raw in [
            r#"{"lang":"fr"}"#,
            r#"{"lang":"FR"}"#,
            r#"{"lang":"French"}"#,
        ] {
            let d = parse_tool_arguments(Action::Search, raw).unwrap();
            assert_eq!(d.lang, Some(Lang::Fr), "raw: {raw}");
        }
        let d = parse_tool_arguments(Action::None, r#"{"lang":"EN"}"#).unwrap();
        assert_eq!(d.lang, Some(Lang::En));
    }

    #[test]
    fn lang_absent_is_none_and_unknown_values_never_break_the_decision() {
        let d = parse_tool_arguments(Action::Search, r#"{"terms":["contract"],"sender":"Sarah"}"#)
            .unwrap();
        assert_eq!(d.lang, None);

        // An unknown language drops the hint; the rest of the decision
        // still parses through the ladder.
        let d = parse_tool_arguments(
            Action::Counts,
            r#"{"lang":"de","since_days":7,"unread_only":true}"#,
        )
        .unwrap();
        assert_eq!(d.lang, None);
        assert_eq!(d.since_days, Some(7));
        assert!(d.unread_only);

        // Same tolerance on the lenient rung.
        let d = parse_tool_arguments(
            Action::Search,
            r#"Sure: {"lang":"German","terms":["x"]} bye"#,
        )
        .unwrap();
        assert_eq!(d.lang, None);
        assert_eq!(d.terms, vec!["x".to_string()]);
    }

    #[test]
    fn empty_arguments_are_valid_no_parameter_calls() {
        for (action, raw) in [
            (Action::None, ""),
            (Action::None, "   \n  "),
            (Action::Counts, ""),
            (Action::Search, "{}"),
        ] {
            let d = parse_tool_arguments(action, raw).unwrap();
            assert_eq!(d.action, action);
            assert_eq!(d.terms, Vec::<String>::new());
            assert_eq!(d.sender, None);
        }
    }

    #[test]
    fn garbage_arguments_are_none() {
        assert!(parse_tool_arguments(Action::Search, "no json anywhere").is_none());
    }

    #[test]
    fn optional_fields_default() {
        let d = parse_tool_arguments(Action::Counts, "{}").unwrap();
        assert_eq!(
            d,
            RouterDecision {
                action: Action::Counts,
                ..Default::default()
            }
        );
    }

    #[test]
    fn non_string_terms_are_dropped() {
        let raw = r#"{"terms":["keep",42,null,"also"]}"#;
        let d = parse_tool_arguments(Action::Search, raw).unwrap();
        assert_eq!(d.terms, vec!["keep".to_string(), "also".to_string()]);
    }

    #[test]
    fn terms_as_json_encoded_string_parses() {
        // Live-router quirk: the array arrives as a string CONTAINING
        // JSON, not as a JSON array.
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":"[\"Acme Corp\", \"invoice\"]"}"#,
        )
        .unwrap();
        assert_eq!(
            d.terms,
            vec!["Acme Corp".to_string(), "invoice".to_string()]
        );
    }

    #[test]
    fn singular_terms_key_and_bare_string_parse() {
        let d = parse_tool_arguments(Action::Search, r#"{"term":"invoice"}"#).unwrap();
        assert_eq!(d.terms, vec!["invoice".to_string()]);
        let d = parse_tool_arguments(Action::Search, r#"{"terms":"invoice"}"#).unwrap();
        assert_eq!(d.terms, vec!["invoice".to_string()]);
    }

    #[test]
    fn booleans_as_strings_including_capital_true() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"unread_only":"True","conversation":"FALSE"}"#,
        )
        .unwrap();
        assert!(d.unread_only);
        assert!(!d.conversation);
        let d = parse_tool_arguments(Action::Counts, r#"{"unread_only":"true"}"#).unwrap();
        assert!(d.unread_only);
    }

    #[test]
    fn unrecognized_boolean_strings_stay_false() {
        let d = parse_tool_arguments(Action::Search, r#"{"unread_only":"maybe"}"#).unwrap();
        assert!(!d.unread_only);
    }

    #[test]
    fn since_days_as_string_parses() {
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":"30"}"#).unwrap();
        assert_eq!(d.since_days, Some(30));
    }

    #[test]
    fn since_days_above_365_clamps() {
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":400}"#).unwrap();
        assert_eq!(d.since_days, Some(365));
    }

    #[test]
    fn nan_since_days_is_none_and_string_edges_clamp() {
        // "NaN" parses as f64 then slips past every comparison; as u32
        // it saturates to 0 — a zero-width window the clamp contract
        // forbids. Refused instead.
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":"NaN"}"#).unwrap();
        assert_eq!(d.since_days, None);
        // Negative strings clamp up to the 1-day floor.
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":"-3"}"#).unwrap();
        assert_eq!(d.since_days, Some(1));
        // An overflowing string literal parses to +inf and clamps down.
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":"1e999"}"#).unwrap();
        assert_eq!(d.since_days, Some(365));
        // Fractional strings round half away from zero, like numbers.
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":"30.5"}"#).unwrap();
        assert_eq!(d.since_days, Some(31));
    }

    #[test]
    fn null_literal_arguments_are_valid_no_parameter_calls() {
        // The arguments string "null" (trimmed) is a runtime's
        // stringified null arguments object: same as absent, a valid
        // zero-parameter call — not a retry-worthy failure.
        for (action, raw) in [
            (Action::None, "null"),
            (Action::None, " null "),
            (Action::Search, "null"),
        ] {
            let d = parse_tool_arguments(action, raw).unwrap();
            assert_eq!(d.action, action);
            assert_eq!(d.terms, Vec::<String>::new());
            assert_eq!(d.sender, None);
        }
    }

    /// The sender-list action coerces through the same field ladder:
    /// terms-as-string, string since_days clamping, and the bare
    /// no-parameters call (the plain listing).
    #[test]
    fn sender_list_arguments_coerce_like_the_other_tools() {
        let d = parse_tool_arguments(
            Action::Senders,
            r#"{"terms":"loft","since_days":"400","lang":"fr"}"#,
        )
        .unwrap();
        assert_eq!(d.action, Action::Senders);
        assert_eq!(d.terms, vec!["loft".to_string()]);
        assert_eq!(d.since_days, Some(365));
        assert_eq!(d.lang, Some(Lang::Fr));

        let d = parse_tool_arguments(Action::Senders, r#"{"lang":"en"}"#).unwrap();
        assert_eq!(d.terms, Vec::<String>::new());
        assert_eq!(d.since_days, None);

        let d = parse_tool_arguments(Action::Senders, "").unwrap();
        assert_eq!(d.action, Action::Senders);
        assert_eq!(d.terms, Vec::<String>::new());
    }

    /// The senders arm consumes only terms/since_days/lang; a call
    /// that also carries sender/to/mailbox keeps its action but drops
    /// the unconsumed parameters, so the decision and its trace never
    /// claim scoping the sender list never applied.
    #[test]
    fn sender_list_arguments_strip_sender_to_and_mailbox() {
        let d = parse_tool_arguments(
            Action::Senders,
            r#"{"terms":["loft"],"sender":"Bob","to":"Alice","mailbox":"sent","lang":"en"}"#,
        )
        .unwrap();
        assert_eq!(d.action, Action::Senders);
        assert_eq!(d.terms, vec!["loft".to_string()]);
        assert_eq!(d.sender, None);
        assert_eq!(d.to, None);
        assert_eq!(d.mailbox, Mailbox::Any);

        // The strip is Senders-only: the same fields survive on the
        // search action.
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["loft"],"sender":"Bob","to":"Alice","mailbox":"sent"}"#,
        )
        .unwrap();
        assert_eq!(d.sender.as_deref(), Some("Bob"));
        assert_eq!(d.to.as_deref(), Some("Alice"));
        assert_eq!(d.mailbox, Mailbox::Sent);
    }

    /// The facts arm coerces through the same field ladder: kind
    /// lowercased against the four-kind whitelist, subject through
    /// the copied-text cleaner, and version "previous" — while
    /// "current", absent, and unknown versions all land as None
    /// (None means current).
    #[test]
    fn facts_arguments_coerce_kind_subject_and_version() {
        let d = parse_tool_arguments(
            Action::Facts,
            r#"{"kind":"Deadline","subject":"the Meridian invoice","version":"previous","lang":"fr"}"#,
        )
        .unwrap();
        assert_eq!(d.action, Action::Facts);
        assert_eq!(d.kind.as_deref(), Some("deadline"));
        assert_eq!(d.subject.as_deref(), Some("the Meridian invoice"));
        assert_eq!(d.version, Some(FactVersion::Previous));
        assert_eq!(d.lang, Some(Lang::Fr));

        // "current" is the default, so it lands as None like an
        // absent or unknown version.
        let d = parse_tool_arguments(
            Action::Facts,
            r#"{"kind":"status","subject":"X","version":"current"}"#,
        )
        .unwrap();
        assert_eq!(d.version, None);
        let d = parse_tool_arguments(
            Action::Facts,
            r#"{"kind":"amount","subject":"X","version":"oldest"}"#,
        )
        .unwrap();
        assert_eq!(d.version, None);

        // An unknown kind drops the way an unknown language drops;
        // the rest of the decision still parses.
        let d = parse_tool_arguments(Action::Facts, r#"{"kind":"vibe","subject":"X"}"#).unwrap();
        assert_eq!(d.kind, None);
        assert_eq!(d.subject.as_deref(), Some("X"));

        // A no-parameter call is valid usage: every lookup parameter
        // is optional, the facts arm answers what it can.
        let d = parse_tool_arguments(Action::Facts, "").unwrap();
        assert_eq!(d.kind, None);
        assert_eq!(d.subject, None);
        assert_eq!(d.version, None);
    }

    /// The facts arm consumes only kind/subject/version/lang; mail
    /// parameters the model attaches anyway are stripped like the
    /// senders arm strips sender/to/mailbox, so the decision (and
    /// the trace built from it) never claims scoping the facts
    /// lookup does not apply.
    #[test]
    fn facts_arguments_strip_mail_parameters() {
        let d = parse_tool_arguments(
            Action::Facts,
            r#"{"kind":"amount","subject":"invoice","terms":["invoice"],"sender":"Bob","to":"Alice","mailbox":"sent","since_days":30,"unread_only":true,"order":"recent","conversation":true,"lang":"en"}"#,
        )
        .unwrap();
        assert_eq!(d.action, Action::Facts);
        assert_eq!(d.kind.as_deref(), Some("amount"));
        assert!(d.terms.is_empty());
        assert_eq!(d.sender, None);
        assert_eq!(d.to, None);
        assert_eq!(d.mailbox, Mailbox::Any);
        assert_eq!(d.since_days, None);
        assert!(!d.unread_only);
        assert_eq!(d.order, None);
        assert!(!d.conversation);

        // The strip is Facts-only: the same fields drop on the
        // search action, which consumes none of them.
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"kind":"amount","subject":"invoice","terms":["invoice"],"sender":"Bob"}"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["invoice".to_string()]);
        assert_eq!(d.sender.as_deref(), Some("Bob"));
        assert_eq!(d.kind, None);
        assert_eq!(d.subject, None);
        assert_eq!(d.version, None);
    }

    #[test]
    fn double_encoded_terms_string_degrades_to_one_sanitized_term() {
        // One layer deeper than the array-as-string quirk: the ladder
        // does not chase a second unwrap, so the value lands as a
        // single trimmed, 64-char-capped term. Acceptable degrade,
        // pinned here.
        let d =
            parse_tool_arguments(Action::Search, r#"{"terms":"\"[\\\"invoice\\\"]\""}"#).unwrap();
        assert_eq!(d.terms, vec!["\"[\\\"invoice\\\"]\"".to_string()]);
    }

    #[test]
    fn yes_no_boolean_strings_stay_false() {
        // Only true/1 and false/0 (any case) coerce; "yes"/"no" are
        // unrecognized and degrade to false rather than guessing.
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"unread_only":"yes","conversation":"no"}"#,
        )
        .unwrap();
        assert!(!d.unread_only);
        assert!(!d.conversation);
    }

    #[test]
    fn fractional_since_days_rounds_instead_of_collapsing() {
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":7.5}"#).unwrap();
        assert_eq!(d.since_days, Some(8));
        let d = parse_tool_arguments(Action::Counts, r#"{"since_days":0.4}"#).unwrap();
        assert_eq!(d.since_days, Some(1));
    }

    #[test]
    fn truncated_json_repairs_or_degrades() {
        // Repairable cut: the rung closes the string, array, and
        // object, so the decision survives (callers mark the source
        // truncated via finish_reason).
        let d = parse_tool_arguments(Action::Search, "{\"terms\": [\"invo").unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.terms, vec!["invo".to_string()]);
        // Unrepairable into a decision: garbage that never becomes an
        // object.
        assert!(parse_tool_arguments(Action::Search, "not json at all").is_none());
    }

    #[test]
    fn think_prefixed_json_parses() {
        let raw =
            "<think>the user wants mail from Jean</think>\n{\"sender\":\"Jean Perron\",\"terms\":[]}";
        let d = parse_tool_arguments(Action::Search, raw).unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.sender.as_deref(), Some("Jean Perron"));
    }

    #[test]
    fn unterminated_think_span_is_none() {
        // Everything after an unclosed <think> is chain-of-thought,
        // never a decision — degrade rather than trust it.
        assert!(parse_tool_arguments(Action::Search, "<think>maybe {\"terms\":[]}").is_none());
    }

    #[test]
    fn long_terms_are_truncated_to_64_chars() {
        let long = "x".repeat(80);
        let raw = format!(r#"{{"terms":["{long}"]}}"#);
        let d = parse_tool_arguments(Action::Search, &raw).unwrap();
        assert_eq!(d.terms, vec!["x".repeat(64)]);
    }

    #[test]
    fn oversized_sender_becomes_none() {
        let long = "s".repeat(121);
        let raw = format!(r#"{{"sender":"{long}"}}"#);
        let d = parse_tool_arguments(Action::Search, &raw).unwrap();
        assert_eq!(d.sender, None);
    }

    #[test]
    fn over_quoted_sender_and_to_lose_one_quote_layer() {
        let d = parse_tool_arguments(Action::Search, r#"{"sender":"\"example\"","to":"\"Bob\""}"#)
            .unwrap();
        assert_eq!(d.sender.as_deref(), Some("example"));
        assert_eq!(d.to.as_deref(), Some("Bob"));
        // A quote in the middle is content, not wrapping — untouched.
        let d = parse_tool_arguments(Action::Search, r#"{"sender":"the \"odd\" one"}"#).unwrap();
        assert_eq!(d.sender.as_deref(), Some("the \"odd\" one"));
    }

    #[test]
    fn router_prompt_places_question_and_final_instruction() {
        let p = router_prompt("what did Bob send me");
        assert!(p.contains("You convert a question about the user's email into a lookup decision."));
        assert!(p.contains("Always call exactly one of the tools"));
        assert!(p.contains("Never answer the question in prose"));
        assert!(p.contains("what did Bob send me"));
        assert!(p.ends_with("Call exactly one tool now."));
        assert_eq!(p.matches("Question:").count(), 15);
    }

    #[test]
    fn router_prompt_teaches_the_sender_list_tool() {
        let p = router_prompt("who emailed me");
        assert!(p.contains("list_senders answers who-sent questions"));
        assert!(p.contains("call it WITHOUT terms for the plain list of people"));
        assert!(p.contains("call it WITH the topic keywords in terms"));
        assert!(p.contains(
            "It is for questions about the people who sent mail, never the messages themselves"
        ));
        assert!(p.contains("Question: who emailed me this week?\nlist_senders with {\"since_days\": 7, \"lang\": \"en\"}"));
        assert!(p.contains("Question: which of them mentioned the loft?\nlist_senders with {\"terms\": [\"loft\"], \"lang\": \"en\"}"));
    }

    /// The facts tool's prompt teaching: the bullet's
    /// fact-questions boundary, the mail-vs-facts boundary (a date
    /// mention asking for mail stays search_mail), the version=previous
    /// boundary line (what a value WAS — before/after/earlier-stage
    /// phrasings), the four parameters, and the three examples —
    /// English, French, and the version=previous shape on the
    /// corpus-dominant subject (matter name plus the key word).
    #[test]
    fn router_prompt_teaches_the_facts_tool() {
        let p = router_prompt("what is the deadline for the Meridian invoice?");
        assert!(p.contains("lookup_facts answers fact questions"));
        assert!(p.contains(
            "fact questions about a deadline, an amount of money, a promise, or a status"
        ));
        assert!(p.contains(
            "Add version \"previous\" when the question asks what the value was rather than what it is now"
        ));
        assert!(p.contains(
            "\"before the correction\", \"after the first change\", \"the earlier/prior/first stage\", and \"the stage just before\" all take version \"previous\""
        ));
        assert!(p.contains(
            "A question that merely mentions a date but asks for the mail itself (\"find the email with the deadline\") is search_mail."
        ));
        assert!(p.contains(
            "lookup_facts takes only four parameters: kind (deadline, amount, promise, or status), subject (the who/what the question names, copied from the question), version (\"previous\" for the value before the latest one — \"before X\", \"after the Nth change\", the earlier stage — omit it for the current value), and lang."
        ));
        assert!(p.contains(
            "Question: what is the deadline for the Meridian invoice?\nlookup_facts with {\"kind\": \"deadline\", \"subject\": \"Meridian invoice\", \"lang\": \"en\"}"
        ));
        assert!(p.contains(
            "Question: quel est le montant de la facture Meridian ?\nlookup_facts with {\"kind\": \"amount\", \"subject\": \"facture Meridian\", \"lang\": \"fr\"}"
        ));
        assert!(p.contains(
            "Question: what was the Halcyon rebrand balance before the correction?\nlookup_facts with {\"kind\": \"amount\", \"subject\": \"halcyon rebrand balance\", \"version\": \"previous\", \"lang\": \"en\"}"
        ));
        // The menu description carries the same boundary.
        let facts = router_tools()
            .into_iter()
            .find(|tool| tool.name == "lookup_facts")
            .unwrap();
        assert!(
            facts.description.contains(
                "Questions that merely mention a date but ask for the mail itself are search_mail"
            ),
            "lookup_facts description lost the mail boundary: {}",
            facts.description
        );
    }

    /// The parameter block claims sharing only where sharing is real:
    /// the header names search_mail and count_mail alone, and
    /// list_senders gets its own line stating exactly its three
    /// parameters — the prompt must not teach parameters the senders
    /// tool does not accept.
    #[test]
    fn router_prompt_shares_parameter_semantics_across_only_search_and_count() {
        let p = router_prompt("who emailed me");
        assert!(p.contains("Parameter semantics (shared by search_mail and count_mail):"));
        assert!(!p.contains("shared by search_mail, count_mail, and list_senders"));
        assert!(p.contains(
            "list_senders takes only three parameters: terms (the topic keywords when the question narrows the senders by topic), since_days (the day window), and lang."
        ));
    }

    /// Narrowed sender-list examples in both languages: the French
    /// person+topic shape and the English person+topic shape without
    /// "of them" both land on list_senders with the topic keyword in
    /// terms.
    #[test]
    fn router_prompt_carries_both_narrowed_sender_list_languages() {
        let p = router_prompt("who emailed me");
        assert!(p
            .contains("Question: qui m'a écrit au sujet du loft ?\nlist_senders with {\"terms\": [\"loft\"], \"lang\": \"fr\"}"));
        assert!(p.contains(
            "Question: who's been emailing me about the loft?\nlist_senders with {\"terms\": [\"loft\"], \"lang\": \"en\"}"
        ));
    }

    /// The people-vs-messages boundary on the explicit-email side: a
    /// question asking for an email or message itself belongs to
    /// search_mail even when it carries topic keywords — pinned as
    /// the bullet rule, a minimal-pair example against the
    /// "which of them" list_senders shape, and the menu
    /// description's redirect.
    #[test]
    fn router_prompt_sends_explicit_email_asks_to_search_mail() {
        let p = router_prompt("which email opened the Halcyon rebrand work?");
        assert!(p.contains(
            "It is for questions about the people who sent mail, never the messages themselves — when the question explicitly asks for an email or message itself (\"which email…\", \"find the message…\"), use search_mail."
        ));
        // The minimal pair: one word apart, opposite tools.
        assert!(p.contains(
            "Question: which of them mentioned the loft?\nlist_senders with {\"terms\": [\"loft\"], \"lang\": \"en\"}"
        ));
        assert!(p.contains(
            "Question: which email mentioned the loft?\nsearch_mail with {\"terms\": [\"loft\"], \"lang\": \"en\"}"
        ));
        let list_senders = router_tools()
            .into_iter()
            .find(|tool| tool.name == "list_senders")
            .unwrap();
        assert!(
            list_senders.description.contains(
                "when the user explicitly asks for an email or message itself, use search_mail instead"
            ),
            "list_senders description lost the explicit-email redirect: {}",
            list_senders.description
        );
    }

    #[test]
    fn router_menu_lists_exactly_the_five_tools() {
        let tools = router_tools();
        let names: Vec<&str> = tools.iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            vec![
                "search_mail",
                "count_mail",
                "list_senders",
                "lookup_facts",
                "answer_directly"
            ]
        );
        for tool in &tools {
            assert!(!tool.description.is_empty());
            assert_eq!(tool.parameters["type"], "object");
        }
        let props = |name: &str| {
            tools.iter().find(|t| t.name == name).unwrap().parameters["properties"]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            props("search_mail"),
            vec![
                "terms",
                "sender",
                "to",
                "mailbox",
                "since_days",
                "unread_only",
                "order",
                "conversation",
                "lang"
            ]
        );
        assert_eq!(
            props("count_mail"),
            vec![
                "terms",
                "sender",
                "to",
                "mailbox",
                "since_days",
                "unread_only",
                "lang"
            ]
        );
        assert_eq!(props("list_senders"), vec!["terms", "since_days", "lang"]);
        assert_eq!(
            props("lookup_facts"),
            vec!["kind", "subject", "version", "lang"]
        );
        assert_eq!(props("answer_directly"), vec!["lang"]);
        for tool in &tools {
            let lang = &tool.parameters["properties"]["lang"];
            assert_eq!(lang["type"], "string");
            assert_eq!(lang["enum"], serde_json::json!(["en", "fr"]));
        }
        let kind = &tools
            .iter()
            .find(|t| t.name == "lookup_facts")
            .unwrap()
            .parameters["properties"]["kind"];
        assert_eq!(
            kind["enum"],
            serde_json::json!(["deadline", "amount", "promise", "status"])
        );
        let version = &tools
            .iter()
            .find(|t| t.name == "lookup_facts")
            .unwrap()
            .parameters["properties"]["version"];
        assert_eq!(version["enum"], serde_json::json!(["current", "previous"]));
    }

    /// The schema-level lever for the mandatory language tag: every
    /// tool's lang description must carry the always-included wording,
    /// so a menu edit cannot quietly drop the requirement the retry
    /// ladder depends on.
    #[test]
    fn lang_parameter_description_pins_mandatory_inclusion() {
        for tool in router_tools() {
            let description = tool.parameters["properties"]["lang"]["description"]
                .as_str()
                .unwrap();
            assert!(
                description.contains("Must always be included, on every tool call"),
                "{}: lang description lost the mandatory wording: {description}",
                tool.name
            );
        }
    }

    #[test]
    fn corrective_instruction_covers_prose_and_malformed_calls() {
        let instruction = corrective_instruction();
        assert!(instruction.contains("was not a valid call to one of the tools"));
        assert!(instruction.contains("exactly one of the tools"));
        assert!(instruction.contains("lookup_facts"));
        assert!(instruction.contains("never answer in prose"));
        assert_eq!(INVALID_TOOL_REPLY, "invalid tool or arguments");
    }

    #[test]
    fn missing_lang_instruction_names_the_parameter() {
        let instruction = missing_lang_instruction();
        assert!(instruction.contains("omitted the lang parameter"));
        assert!(instruction.contains("include the lang parameter"));
        assert!(instruction.contains("\"fr\""));
        assert!(instruction.contains("\"en\""));
        assert_eq!(
            MISSING_LANG_TOOL_REPLY, "tool call is missing the lang parameter",
            "the missing-lang retry's tool-role echo names its own class, not invalid-arguments"
        );
    }

    #[test]
    fn structural_words_never_leak_into_router_terms() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["conversation","zorbia","latest"],"order":"recent"}"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["zorbia".to_string()]);
        assert_eq!(d.order, Some(Order::Recent));
    }

    #[test]
    fn recency_order_supersedes_a_time_window() {
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":[],"sender":"zorbia","since_days":7,"order":"recent"}"#,
        )
        .unwrap();
        assert_eq!(d.since_days, None);
        // Without the order, an explicit window survives.
        let d = parse_tool_arguments(Action::Counts, r#"{"terms":[],"since_days":7}"#).unwrap();
        assert_eq!(d.since_days, Some(7));
    }

    #[test]
    fn question_stopwords_and_windowed_time_words_drop_from_terms() {
        // "who emailed me this week": the window carries the time
        // meaning; "this" is a stopword; neither ANDs the query.
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["this","week"],"since_days":7}"#,
        )
        .unwrap();
        assert_eq!(d.terms, Vec::<String>::new());
        assert_eq!(d.since_days, Some(7));

        // Real keywords survive, window or not.
        let d = parse_tool_arguments(
            Action::Search,
            r#"{"terms":["acme","invoice","week"],"since_days":30}"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["acme".to_string(), "invoice".to_string()]);

        // A time word with NO window may be a genuine keyword.
        let d = parse_tool_arguments(Action::Search, r#"{"terms":["weekly","digest"]}"#).unwrap();
        assert_eq!(d.terms, vec!["weekly".to_string(), "digest".to_string()]);
    }

    #[test]
    fn count_words_drop_beside_a_window_but_digits_survive_without_one() {
        // "last 2 weeks": the "2" is a count word, not a keyword — as
        // an FTS token it silently erases messages lacking a literal
        // digit in their text.
        let d = parse_tool_arguments(Action::Search, r#"{"terms":["2","weeks"],"since_days":14}"#)
            .unwrap();
        assert_eq!(d.terms, Vec::<String>::new());

        // "September 2026" has no window: both are real keywords.
        let d = parse_tool_arguments(Action::Search, r#"{"terms":["september","2026"]}"#).unwrap();
        assert_eq!(d.terms, vec!["september".to_string(), "2026".to_string()]);
    }

    #[test]
    fn who_is_named_extracts_the_person() {
        assert_eq!(
            who_is_named("Who is Jean Perron, mentioned in the newsletter?"),
            Some("Jean Perron".to_string())
        );
        assert_eq!(
            who_is_named("Who is Sarah Chen? Give their full name."),
            Some("Sarah Chen".to_string())
        );
        assert_eq!(who_is_named("who's Marie?").as_deref(), Some("Marie"));
        assert_eq!(who_is_named("who’s Marie?").as_deref(), Some("Marie"));
        assert_eq!(
            who_is_named("Qui est Amélie Lavoie ? Donnez son nom.").as_deref(),
            Some("Amélie Lavoie")
        );
        assert_eq!(
            who_is_named("who is Jean-Pierre O'Brien?").as_deref(),
            Some("Jean-Pierre O'Brien")
        );
    }

    #[test]
    fn who_is_matches_case_insensitive_openers() {
        assert_eq!(
            who_is_named("Who Is Sarah Chen?").as_deref(),
            Some("Sarah Chen")
        );
        assert_eq!(
            who_is_named("WHO IS SARAH CHEN?").as_deref(),
            Some("SARAH CHEN")
        );
        assert_eq!(who_is_named("QUI EST Amélie?").as_deref(), Some("Amélie"));
    }

    #[test]
    fn who_is_article_openings_name_no_person() {
        assert_eq!(who_is_named("Who is The Sender of the invoice?"), None);
        assert_eq!(who_is_named("Who is the sender of the invoice?"), None);
        assert_eq!(who_is_named("Who is My Boss?"), None);
        assert_eq!(who_is_named("Who is This Person?"), None);
        assert_eq!(who_is_named("Qui est le ministre ?"), None);
    }

    #[test]
    fn who_is_keeps_interior_title_dots() {
        assert_eq!(
            who_is_named("Who is Dr. Smith?").as_deref(),
            Some("Dr. Smith")
        );
        assert_eq!(
            who_is_named("Who is Dr. Anna Weiss.").as_deref(),
            Some("Dr. Anna Weiss")
        );
    }

    #[test]
    fn who_is_possessive_extends_then_ends_the_name() {
        assert_eq!(
            who_is_named("Who is Sarah Chen's employer?").as_deref(),
            Some("Sarah Chen")
        );
        assert_eq!(
            who_is_named("Who is Sarah's boss?").as_deref(),
            Some("Sarah")
        );
        assert_eq!(
            who_is_named("Who is Dr. Smith's assistant?").as_deref(),
            Some("Dr. Smith")
        );
    }

    #[test]
    fn who_is_cap_truncated_names_are_refused() {
        // Five name-like capitalized words: the 4-word cap ended the
        // name, so no partial person is extracted.
        assert_eq!(
            who_is_named("Who is Maria Concepcion Alonso De La Cruz?"),
            None
        );
        // A punctuation-terminated 4-word name is complete, not
        // truncated.
        assert_eq!(
            who_is_named("Who is Maria Concepcion Alonso De?").as_deref(),
            Some("Maria Concepcion Alonso De")
        );
    }

    #[test]
    fn who_is_named_rejects_non_person_shapes() {
        assert_eq!(who_is_named("who is the sender of the invoice?"), None);
        assert_eq!(who_is_named("who are you?"), None);
        assert_eq!(who_is_named("what is a matter?"), None);
        assert_eq!(who_is_named("who emailed me this week?"), None);
        assert_eq!(who_is_named("show mail from alice"), None);
    }

    #[test]
    fn who_is_backstop_injects_sender_when_router_omitted_it() {
        let (decision, backstop) = apply_who_is_backstop(
            "Who is Jean Perron, mentioned in the newsletter?",
            RouterDecision {
                action: Action::None,
                ..Default::default()
            },
        );
        assert_eq!(decision.action, Action::Search);
        assert_eq!(decision.sender.as_deref(), Some("Jean Perron"));
        assert!(decision.terms.is_empty());
        assert!(backstop);
    }

    #[test]
    fn who_is_backstop_trusts_router_named_contacts() {
        let (decision, backstop) = apply_who_is_backstop(
            "Who is Sarah Chen?",
            RouterDecision {
                sender: Some("Sarah".to_string()),
                ..Default::default()
            },
        );
        assert_eq!(decision.sender.as_deref(), Some("Sarah"));
        assert!(!backstop);
        let (decision, backstop) = apply_who_is_backstop(
            "Who is Sarah Chen?",
            RouterDecision {
                to: Some("sarah@x.test".to_string()),
                ..Default::default()
            },
        );
        assert_eq!(decision.to.as_deref(), Some("sarah@x.test"));
        assert!(!backstop);
    }

    #[test]
    fn conversation_backstop_sets_the_flag_the_model_dropped() {
        let base = || RouterDecision {
            sender: Some("bob@example.com".to_string()),
            order: Some(Order::Recent),
            ..Default::default()
        };
        let (decision, backstop) =
            apply_conversation_backstop("most recent conversation with bob@example.com", base());
        assert!(backstop);
        assert!(decision.conversation);
        let (decision, backstop) = apply_conversation_backstop(
            "most recent conversation with bob@example.com",
            RouterDecision {
                conversation: true,
                ..base()
            },
        );
        assert!(!backstop);
        assert!(decision.conversation);
    }

    #[test]
    fn conversation_backstop_leaves_other_shapes_model_decided() {
        let (decision, backstop) = apply_conversation_backstop(
            "what is the final value of wire_cutoff in its thread?",
            RouterDecision {
                terms: vec!["wire_cutoff".to_string()],
                ..Default::default()
            },
        );
        assert!(!backstop);
        assert!(!decision.conversation);
        let (decision, backstop) = apply_conversation_backstop(
            "how many threads does the Fondation Riviere annual report span?",
            RouterDecision {
                action: Action::Counts,
                sender: Some("Fondation Riviere".to_string()),
                ..Default::default()
            },
        );
        assert!(!backstop);
        assert!(!decision.conversation);
        let (decision, backstop) = apply_conversation_backstop(
            "what did I send to bob@example.com?",
            RouterDecision {
                to: Some("bob@example.com".to_string()),
                ..Default::default()
            },
        );
        assert!(!backstop);
        assert!(!decision.conversation);
    }

    /// Plural and derived forms ask for breadth: forcing the singular
    /// newest-conversation retrieval would discard the breadth and the
    /// topic terms.
    #[test]
    fn conversation_backstop_skips_plural_forms() {
        for question in [
            "show me all conversations with bob@example.com about the invoice",
            "the conversational tone with bob@example.com, what was it like?",
        ] {
            let (decision, backstop) = apply_conversation_backstop(
                question,
                RouterDecision {
                    sender: Some("bob@example.com".to_string()),
                    terms: vec!["invoice".to_string()],
                    ..Default::default()
                },
            );
            assert!(!backstop, "{question} must stay model-decided");
            assert!(!decision.conversation, "{question} must not force the flag");
        }
        // Punctuation around the singular token still names one.
        let (decision, backstop) = apply_conversation_backstop(
            "most recent conversation, with bob@example.com:",
            RouterDecision {
                sender: Some("bob@example.com".to_string()),
                order: Some(Order::Recent),
                ..Default::default()
            },
        );
        assert!(backstop);
        assert!(decision.conversation);
    }

    /// Conversation retrieval discards terms entirely, so any
    /// decision carrying topic terms stays un-forced — even with a
    /// recency order, where the un-forced search path honors sender,
    /// terms and recency together and answers better than the
    /// contact's newest conversation regardless of topic. The
    /// no-terms battery shape stays forced.
    #[test]
    fn conversation_backstop_skips_terms_even_with_a_recency_order() {
        let (decision, backstop) = apply_conversation_backstop(
            "the conversation with bob@example.com about the invoice",
            RouterDecision {
                sender: Some("bob@example.com".to_string()),
                terms: vec!["invoice".to_string()],
                ..Default::default()
            },
        );
        assert!(!backstop);
        assert!(!decision.conversation);
        let (decision, backstop) = apply_conversation_backstop(
            "most recent conversation with bob@example.com about the invoice",
            RouterDecision {
                sender: Some("bob@example.com".to_string()),
                terms: vec!["invoice".to_string()],
                order: Some(Order::Recent),
                ..Default::default()
            },
        );
        assert!(!backstop);
        assert!(!decision.conversation);
        let (decision, backstop) = apply_conversation_backstop(
            "most recent conversation with bob@example.com",
            RouterDecision {
                sender: Some("bob@example.com".to_string()),
                order: Some(Order::Recent),
                ..Default::default()
            },
        );
        assert!(backstop);
        assert!(decision.conversation);
    }

    /// The livecheck battery's literal question shape, on the corpus
    /// fixture contact: singular "most recent conversation with" must
    /// stay forced or the corpus conversation checks re-route.
    #[test]
    fn conversation_backstop_keeps_the_battery_question_forced() {
        let question = "most recent conversation with marc.tremblay@halcyoncafe.example";
        let (decision, backstop) = apply_conversation_backstop(
            question,
            RouterDecision {
                sender: Some("marc.tremblay@halcyoncafe.example".to_string()),
                order: Some(Order::Recent),
                ..Default::default()
            },
        );
        assert!(backstop);
        assert!(decision.conversation);
        // Even when the model also drops the order: no terms means
        // nothing for conversation retrieval to discard, so the
        // singular shape still forces.
        let (decision, backstop) = apply_conversation_backstop(
            question,
            RouterDecision {
                sender: Some("marc.tremblay@halcyoncafe.example".to_string()),
                ..Default::default()
            },
        );
        assert!(backstop);
        assert!(decision.conversation);
    }

    /// The who-is backstop outranks the facts action: a "who is X?"
    /// question must still land on the person-scoped search (and its
    /// refusal path) even when the router picked lookup_facts — the
    /// facts whitelist leaves no sender, so the guard fires.
    #[test]
    fn who_is_backstop_keeps_who_is_questions_on_search_over_facts() {
        let d = parse_tool_arguments(
            Action::Facts,
            r#"{"kind":"status","subject":"Jean Perron","lang":"en"}"#,
        )
        .unwrap();
        assert_eq!(d.sender, None);
        let (decision, backstop) = apply_who_is_backstop("Who is Jean Perron?", d);
        assert_eq!(decision.action, Action::Search);
        assert_eq!(decision.sender.as_deref(), Some("Jean Perron"));
        assert!(backstop);
    }

    #[test]
    fn who_is_backstop_leaves_non_who_is_questions_alone() {
        let (decision, backstop) = apply_who_is_backstop(
            "what did Sarah send about the contract?",
            RouterDecision::default(),
        );
        assert_eq!(decision.sender, None);
        assert_eq!(decision.action, Action::Search);
        assert!(!backstop);
    }

    #[test]
    fn who_is_backstop_gates_the_injected_name_through_clean_copied_text() {
        // A name over the sender length limit is not injected: the
        // decision keeps the router's shape instead of carrying an
        // unclean sender.
        let long_name = "Z".repeat(121);
        let (decision, backstop) = apply_who_is_backstop(
            &format!("Who is {long_name} Smith?"),
            RouterDecision {
                action: Action::None,
                ..Default::default()
            },
        );
        assert_eq!(decision.sender, None);
        assert_eq!(decision.action, Action::None);
        assert!(!backstop);
    }
}
