//! Router stage of ask: the prompt that turns a user question into a
//! small JSON lookup decision, defensive parsing of the model's reply,
//! and a no-LLM fallback. Only the question itself ever enters the
//! prompt — never mail content. Parse failures surface as `None`;
//! raw model output is never logged or embedded in error strings.

use serde::Deserialize;

use crate::mlx::json::{lenient_value, strip_markdown_fences, strip_think_spans};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    None,
    Search,
    Counts,
}

/// Result ordering for search actions: relevance (bm25) by default,
/// or strict recency for superlative questions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Order {
    Recent,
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
        }
    }
}

pub(crate) fn router_prompt(question: &str) -> String {
    format!(
        "You convert a question about the user's email into a JSON lookup decision.

Reply with a single JSON object of exactly this shape:
{{\"action\": \"search\", \"terms\": [], \"sender\": null, \"to\": null, \"mailbox\": \"any\", \"since_days\": null, \"unread_only\": false, \"order\": null, \"conversation\": false}}

Field semantics:
- action: \"search\" to find specific messages, \"counts\" for questions about how many messages there are, \"none\" when the question is not about the user's email. Questions about what needs a reply, attention, or follow-up ARE about the user's email — route them as \"search\" with \"unread_only\": true, never as \"none\". Questions asking who a named person is (\"who is Rollo Dupont?\", \"who's Marie?\") are also about the user's email — route them as \"search\" with the person's name in \"sender\" and empty \"terms\", never as \"none\".
- terms: one to six search keywords taken from the question; empty for \"counts\" or \"none\".
- sender: the name or email address the mail is FROM, but only if the question names one; otherwise null. Use the bare name or address (\"Rollo\", \"info@zorbia.com\"), never a phrase like \"the zorbia address\".
- to: the name or email address the mail was sent TO — set this for questions about mail the user sent to someone; otherwise null. Same bare-name-or-address rule.
- mailbox: \"sent\" when the question is about mail the user sent, \"inbox\" when explicitly about the inbox, otherwise \"any\".
- since_days: an integer day window for an implied time range (\"this week\" is 7, \"this month\" is 30); null when no time range is implied.
- unread_only: true only for questions about unread mail; otherwise false.
- order: \"recent\" when the question asks for the last/most recent/latest mail; null otherwise.
- conversation: true when the question asks about a conversation or thread as a whole; false otherwise.

Example:
Question: how many unread emails are from Alice this week?
{{\"action\": \"counts\", \"terms\": [], \"sender\": \"Alice\", \"to\": null, \"mailbox\": \"any\", \"since_days\": 7, \"unread_only\": true, \"order\": null, \"conversation\": false}}

Example:
Question: what did Sarah send me about the contract?
{{\"action\": \"search\", \"terms\": [\"contract\"], \"sender\": \"Sarah\", \"to\": null, \"mailbox\": \"any\", \"since_days\": null, \"unread_only\": false, \"order\": null, \"conversation\": false}}

Example:
Question: what did I send to Bob about the contract last month?
{{\"action\": \"search\", \"terms\": [\"contract\"], \"sender\": null, \"to\": \"Bob\", \"mailbox\": \"sent\", \"since_days\": 30, \"unread_only\": false, \"order\": null, \"conversation\": false}}

Example:
Question: what was my most recent conversation with Bob about?
{{\"action\": \"search\", \"terms\": [], \"sender\": \"Bob\", \"to\": null, \"mailbox\": \"any\", \"since_days\": null, \"unread_only\": false, \"order\": \"recent\", \"conversation\": true}}

Example:
Question: what's the weather tomorrow?
{{\"action\": \"none\", \"terms\": [], \"sender\": null, \"to\": null, \"mailbox\": \"any\", \"since_days\": null, \"unread_only\": false, \"order\": null, \"conversation\": false}}

Example:
Question: who is Rollo Dupont?
{{\"action\": \"search\", \"terms\": [], \"sender\": \"Rollo Dupont\", \"to\": null, \"mailbox\": \"any\", \"since_days\": null, \"unread_only\": false, \"order\": null, \"conversation\": false}}

Question: {question}
Respond with only the JSON object, no other text."
    )
}

/// Strict → lenient → repaired: strict serde, then think spans and
/// fences stripped with the JSON substring coerced field-by-field,
/// then a repair pass that can close truncated output. `None` only
/// when every rung fails.
pub(crate) fn parse_router_output(raw: &str) -> Option<RouterDecision> {
    let cleaned = strip_markdown_fences(&strip_think_spans(raw.trim()));
    if let Ok(decision) = serde_json::from_str::<RouterDecision>(&cleaned) {
        return Some(normalize(sanitize(decision)));
    }
    if let Some(value) = lenient_value(&cleaned) {
        return coerce(&value).map(normalize);
    }
    let repaired = jsonrepair_rs::jsonrepair(&cleaned).ok()?;
    let value: serde_json::Value = serde_json::from_str(&repaired).ok()?;
    coerce(&value).map(normalize)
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

fn sanitize(decision: RouterDecision) -> RouterDecision {
    RouterDecision {
        action: decision.action,
        terms: clean_terms(decision.terms.iter().map(String::as_str)),
        sender: decision.sender.as_deref().and_then(clean_sender),
        to: decision.to.as_deref().and_then(clean_sender),
        mailbox: decision.mailbox,
        since_days: decision.since_days.map(|d| clamp_since_days(d as f64)),
        unread_only: decision.unread_only,
        order: decision.order,
        conversation: decision.conversation,
    }
}

fn coerce(value: &serde_json::Value) -> Option<RouterDecision> {
    let action = match value.get("action")?.as_str()? {
        "none" => Action::None,
        "search" => Action::Search,
        "counts" => Action::Counts,
        _ => return None,
    };
    let terms = value
        .get("terms")
        .and_then(|v| v.as_array())
        .map(|items| clean_terms(items.iter().filter_map(|item| item.as_str())))
        .unwrap_or_default();
    let sender = value
        .get("sender")
        .and_then(|v| v.as_str())
        .and_then(clean_sender);
    let to = value
        .get("to")
        .and_then(|v| v.as_str())
        .and_then(clean_sender);
    let mailbox = match value.get("mailbox").and_then(|v| v.as_str()) {
        Some("inbox") => Mailbox::Inbox,
        Some("sent") => Mailbox::Sent,
        _ => Mailbox::Any,
    };
    let since_days = value
        .get("since_days")
        .and_then(|v| v.as_f64())
        .map(clamp_since_days);
    let unread_only = value
        .get("unread_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let order = match value.get("order").and_then(|v| v.as_str()) {
        Some("recent") => Some(Order::Recent),
        _ => None,
    };
    let conversation = value
        .get("conversation")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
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
    })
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

fn clean_sender(sender: &str) -> Option<String> {
    let trimmed = sender.trim();
    (!trimmed.is_empty() && trimmed.chars().count() <= 120).then(|| trimmed.to_string())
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

pub(crate) fn fallback_decision(question: &str) -> RouterDecision {
    let tokens: Vec<String> = question.split_whitespace().map(str::to_string).collect();
    let terms = tokens
        .iter()
        .filter(|token| {
            !STOPWORDS.contains(&token.to_lowercase().as_str())
                && token
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '@' | '.' | '-' | '_'))
        })
        .take(6)
        .map(String::to_string)
        .collect();
    let lower: Vec<String> = tokens.iter().map(|t| t.to_lowercase()).collect();
    let recency = lower.iter().any(|t| RECENCY_TOKENS.contains(&t.as_str()));
    let conversation = lower
        .iter()
        .any(|t| CONVERSATION_TOKENS.contains(&t.as_str()));
    RouterDecision {
        action: Action::Search,
        terms,
        order: recency.then_some(Order::Recent),
        conversation,
        ..Default::default()
    }
}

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
/// injected name passes the same `clean_sender` contract as
/// model-provided senders.
pub(crate) fn apply_who_is_backstop(
    question: &str,
    decision: RouterDecision,
) -> (RouterDecision, bool) {
    if decision.sender.is_some() || decision.to.is_some() {
        return (decision, false);
    }
    match who_is_named(question).and_then(|name| clean_sender(&name)) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_json_parses_to_decision() {
        let d = parse_router_output(
            r#"{"action":"search","terms":["invoice","acme"],"sender":"billing@acme.com","to":null,"mailbox":"any","since_days":30,"unread_only":true,"order":"recent","conversation":true}"#,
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
            }
        );
    }

    #[test]
    fn old_outputs_without_new_fields_parse_via_defaults() {
        let d = parse_router_output(
            r#"{"action":"search","terms":["invoice"],"sender":null,"to":null,"mailbox":"any","since_days":null,"unread_only":false}"#,
        )
        .unwrap();
        assert_eq!(d.order, None);
        assert!(!d.conversation);
    }

    #[test]
    fn unknown_order_value_coerces_to_none() {
        let d = parse_router_output(
            r#"Sure: {"action":"search","terms":["x"],"order":"oldest","conversation":"yes"} bye"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["x".to_string()]);
        assert_eq!(d.order, None);
        assert!(!d.conversation);
    }

    #[test]
    fn to_and_mailbox_parse_and_coerce() {
        let d = parse_router_output(
            "Sure! {\"action\":\"search\",\"terms\":[\"contract\"],\"to\":\"Bob\",\"mailbox\":\"sent\"} done",
        )
        .unwrap();
        assert_eq!(d.to.as_deref(), Some("Bob"));
        assert_eq!(d.mailbox, Mailbox::Sent);

        // Unknown mailbox values are a soft hint: coerce to Any.
        let d =
            parse_router_output(r#"{"action":"search","terms":["x"],"mailbox":"drafts"}"#).unwrap();
        assert_eq!(d.mailbox, Mailbox::Any);
    }

    #[test]
    fn json_fenced_with_language_tag_parses() {
        let raw = "```json\n{\"action\":\"counts\"}\n```";
        let d = parse_router_output(raw).unwrap();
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
        let raw = "```\n{\"action\":\"none\"}\n```";
        assert_eq!(parse_router_output(raw).unwrap().action, Action::None);
    }

    #[test]
    fn json_wrapped_in_prose_parses() {
        let raw =
            "Sure, here it is: {\"action\":\"search\",\"terms\":[\"report\"]} Hope that helps!";
        let d = parse_router_output(raw).unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.terms, vec!["report".to_string()]);
    }

    #[test]
    fn unknown_action_is_none() {
        assert!(parse_router_output(r#"{"action":"delete"}"#).is_none());
    }

    #[test]
    fn missing_action_is_none() {
        assert!(parse_router_output(r#"{"terms":["x"]}"#).is_none());
    }

    #[test]
    fn optional_fields_default() {
        let d = parse_router_output(r#"{"action":"counts"}"#).unwrap();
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
        let raw = r#"{"action":"search","terms":["keep",42,null,"also"]}"#;
        let d = parse_router_output(raw).unwrap();
        assert_eq!(d.terms, vec!["keep".to_string(), "also".to_string()]);
    }

    #[test]
    fn since_days_above_365_clamps() {
        let d = parse_router_output(r#"{"action":"counts","since_days":400}"#).unwrap();
        assert_eq!(d.since_days, Some(365));
    }

    #[test]
    fn fractional_since_days_rounds_instead_of_collapsing() {
        let d = parse_router_output(r#"{"action":"counts","since_days":7.5}"#).unwrap();
        assert_eq!(d.since_days, Some(8));
        let d = parse_router_output(r#"{"action":"counts","since_days":0.4}"#).unwrap();
        assert_eq!(d.since_days, Some(1));
    }

    #[test]
    fn truncated_json_repairs_or_degrades() {
        // Repairable cut: the rung closes the string, array, and
        // object, so the decision survives (callers mark the source
        // truncated via finish_reason).
        let d = parse_router_output("{\"action\": \"search\", \"terms\": [\"invo").unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.terms, vec!["invo".to_string()]);
        // Unrepairable into a decision: the repaired object parses but
        // its action is garbage.
        assert!(parse_router_output(r#"{"action":"sea"#).is_none());
    }

    #[test]
    fn think_prefixed_json_parses() {
        let raw = "<think>the user wants mail from Jean</think>\n{\"action\":\"search\",\"sender\":\"Jean Perron\",\"terms\":[]}";
        let d = parse_router_output(raw).unwrap();
        assert_eq!(d.action, Action::Search);
        assert_eq!(d.sender.as_deref(), Some("Jean Perron"));
    }

    #[test]
    fn unterminated_think_span_is_none() {
        // Everything after an unclosed <think> is chain-of-thought,
        // never a decision — degrade rather than trust it.
        assert!(parse_router_output("<think>maybe {\"action\":\"none\"}").is_none());
    }

    #[test]
    fn empty_output_is_none() {
        assert!(parse_router_output("").is_none());
        assert!(parse_router_output("   \n  ").is_none());
    }

    #[test]
    fn long_terms_are_truncated_to_64_chars() {
        let long = "x".repeat(80);
        let raw = format!(r#"{{"action":"search","terms":["{long}"]}}"#);
        let d = parse_router_output(&raw).unwrap();
        assert_eq!(d.terms, vec!["x".repeat(64)]);
    }

    #[test]
    fn oversized_sender_becomes_none() {
        let long = "s".repeat(121);
        let raw = format!(r#"{{"action":"search","sender":"{long}"}}"#);
        let d = parse_router_output(&raw).unwrap();
        assert_eq!(d.sender, None);
    }

    #[test]
    fn router_prompt_places_question_and_final_instruction() {
        let p = router_prompt("what did Bob send me");
        assert!(p.contains(
            "You convert a question about the user's email into a JSON lookup decision."
        ));
        assert!(p.contains("what did Bob send me"));
        assert!(p.ends_with("Respond with only the JSON object, no other text."));
        assert_eq!(p.matches("Question:").count(), 7);
    }

    #[test]
    fn fallback_extracts_terms_and_drops_stopwords() {
        let d = fallback_decision("mail from alice about the q3 invoice");
        assert_eq!(
            d,
            RouterDecision {
                action: Action::Search,
                terms: vec!["alice".to_string(), "q3".to_string(), "invoice".to_string()],
                ..Default::default()
            }
        );
    }

    #[test]
    fn fallback_caps_terms_at_six() {
        let d = fallback_decision("t1 t2 t3 t4 t5 t6 t7 t8");
        assert_eq!(
            d.terms,
            vec!["t1", "t2", "t3", "t4", "t5", "t6"]
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn fallback_keeps_address_like_tokens_and_drops_punctuated_ones() {
        let d = fallback_decision("from alice@example.com (urgent)");
        assert_eq!(d.terms, vec!["alice@example.com".to_string()]);
    }

    #[test]
    fn fallback_recency_keywords_set_order_recent() {
        for question in [
            "what was my last email to bob",
            "show me the latest invoice",
            "most recent message from alice",
        ] {
            let d = fallback_decision(question);
            assert_eq!(d.order, Some(Order::Recent), "{question}");
        }
        // Recency words are structural: they never leak into terms
        // (and "email" was always a stopword).
        let d = fallback_decision("what was my last email to bob");
        assert_eq!(d.terms, vec!["bob".to_string()]);
    }

    #[test]
    fn fallback_conversation_keywords_set_conversation_flag() {
        let d = fallback_decision("most recent conversation with zorbia");
        assert!(d.conversation);
        assert_eq!(d.order, Some(Order::Recent));
        assert_eq!(d.terms, vec!["zorbia".to_string()]);
        let d = fallback_decision("show the thread about the house");
        assert!(d.conversation);
        assert!(!d.order.is_some());
    }

    #[test]
    fn fallback_without_keywords_leaves_order_and_conversation_unset() {
        let d = fallback_decision("mail from alice about the q3 invoice");
        assert_eq!(d.order, None);
        assert!(!d.conversation);
    }

    #[test]
    fn structural_words_never_leak_into_router_terms() {
        let d = parse_router_output(
            r#"{"action":"search","terms":["conversation","zorbia","latest"],"order":"recent"}"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["zorbia".to_string()]);
        assert_eq!(d.order, Some(Order::Recent));
    }

    #[test]
    fn recency_order_supersedes_a_time_window() {
        let d = parse_router_output(
            r#"{"action":"search","terms":[],"sender":"zorbia","since_days":7,"order":"recent"}"#,
        )
        .unwrap();
        assert_eq!(d.since_days, None);
        // Without the order, an explicit window survives.
        let d =
            parse_router_output(r#"{"action":"counts","terms":[],"sender":null,"since_days":7}"#)
                .unwrap();
        assert_eq!(d.since_days, Some(7));
    }

    #[test]
    fn question_stopwords_and_windowed_time_words_drop_from_terms() {
        // "who emailed me this week": the window carries the time
        // meaning; "this" is a stopword; neither ANDs the query.
        let d =
            parse_router_output(r#"{"action":"search","terms":["this","week"],"since_days":7}"#)
                .unwrap();
        assert_eq!(d.terms, Vec::<String>::new());
        assert_eq!(d.since_days, Some(7));

        // Real keywords survive, window or not.
        let d = parse_router_output(
            r#"{"action":"search","terms":["acme","invoice","week"],"since_days":30}"#,
        )
        .unwrap();
        assert_eq!(d.terms, vec!["acme".to_string(), "invoice".to_string()]);

        // A time word with NO window may be a genuine keyword.
        let d = parse_router_output(r#"{"action":"search","terms":["weekly","digest"]}"#).unwrap();
        assert_eq!(d.terms, vec!["weekly".to_string(), "digest".to_string()]);
    }

    #[test]
    fn count_words_drop_beside_a_window_but_digits_survive_without_one() {
        // "last 2 weeks": the "2" is a count word, not a keyword — as
        // an FTS token it silently erases messages lacking a literal
        // digit in their text.
        let d = parse_router_output(r#"{"action":"search","terms":["2","weeks"],"since_days":14}"#)
            .unwrap();
        assert_eq!(d.terms, Vec::<String>::new());

        // "September 2026" has no window: both are real keywords.
        let d = parse_router_output(r#"{"action":"search","terms":["september","2026"]}"#).unwrap();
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
        assert_eq!(decision.sender, None);
        assert_eq!(decision.to.as_deref(), Some("sarah@x.test"));
        assert!(!backstop);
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
    fn who_is_backstop_gates_the_injected_name_through_clean_sender() {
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
