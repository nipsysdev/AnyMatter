use crate::ask::executor;
use crate::ask::facts::FactsLookup;
use crate::ask::identity;
use crate::ask::router::{
    corrective_instruction, missing_lang_instruction, parse_tool_arguments, router_prompt,
    router_tools, tool_action, RouterDecision,
};
use crate::ask::senders;
use crate::ask::{RESPONDER_MAX_TOKENS, ROUTER_MAX_TOKENS, ROUTER_READ_TIMEOUT};
use crate::mlx::complete::{complete_outcome_with_tools, CompletionOutcome};
use crate::store::search::SearchHit;
use serde::Serialize;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// A trait (not a closure) because closures taking `&mut dyn FnMut` arguments cannot coerce to
/// the higher-ranked trait object ask_once needs.
pub(crate) trait Responder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String>;
}

pub(crate) struct StreamResponder {
    pub(crate) base_url: String,
    pub(crate) model: String,
    /// Cancellation flag checked between stream lines: a stopped ask
    /// drops the stream instead of reading the generation out.
    pub(crate) abort: Option<Arc<AtomicBool>>,
}

impl Responder for StreamResponder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "max_tokens": RESPONDER_MAX_TOKENS,
            "stream": true,
        });
        crate::mlx::stream_completion(&self.base_url, body, on_delta, self.abort.as_deref())
    }
}

pub(crate) enum Retrieval {
    Hits {
        hits: Vec<SearchHit>,
        total_matched: usize,
        directory: identity::Directory,
        order: HitOrder,
    },
    Counts(executor::CountsSummary),
    Senders(senders::rollup::SenderRollup),
    Facts(FactsLookup),
}

/// Which retrieval shape produced the hits — row capping depends on it: a conversation keeps its
/// newest tail, a listing goes wider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HitOrder {
    Newest,
    Conversation,
    Listing,
}

/// Where the executed decision came from: the model's first tool call, the corrective retry's,
/// or the two honest terminals.
pub(crate) const ROUTE_MODEL: &str = "model";
pub(crate) const ROUTE_RETRIED: &str = "retried";
pub(crate) const ROUTE_UNAVAILABLE: &str = "unavailable";
pub(crate) const ROUTE_UNDECIDED: &str = "undecided";

/// The router LLM call with the corrective-retry seam: `None` is the first shot; `Some((failed,
/// instruction))` sends the failed assistant reply back for one correction. Injected so tests
/// can script outcomes.
pub(crate) trait Router {
    fn call(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String>;
}

/// Prompt + function-calling menu, `enable_thinking: false`, and deliberately no tool_choice —
/// no local runtime honors it. Forcing is structural: menu + one corrective retry + honest
/// failure.
pub(crate) struct ToolsRouter<'a> {
    pub(crate) base_url: &'a str,
    pub(crate) model: &'a str,
}

impl Router for ToolsRouter<'_> {
    fn call(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String> {
        let mut messages = vec![serde_json::json!({ "role": "user", "content": prompt })];
        if let Some((failed, instruction)) = corrective_for {
            // Protocol-correct echo of the failed turn: a prose reply echoes as plain assistant content; a tool
            // attempt echoes as the assistant turn carrying its tool_calls, followed by a tool-role message
            // keyed to the call id — the OpenAI conversation shape a tool call obligates. The tool-role string
            // matches the instruction class: a call valid minus the language tag is told exactly that.
            let tool_reply = if instruction == missing_lang_instruction() {
                crate::ask::router::MISSING_LANG_TOOL_REPLY
            } else {
                crate::ask::router::INVALID_TOOL_REPLY
            };
            match &failed.tool_calls {
                Some(call) => {
                    messages.push(serde_json::json!({
                        "role": "assistant", "content": failed.content,
                        "tool_calls": [ { "id": "c0", "type": "function",
                            "function": { "name": call.name, "arguments": call.arguments } } ]
                    }));
                    messages.push(serde_json::json!({
                        "role": "tool", "tool_call_id": "c0",
                        "content": tool_reply
                    }));
                }
                None => {
                    messages.push(
                        serde_json::json!({ "role": "assistant", "content": failed.content }),
                    );
                }
            }
            messages.push(serde_json::json!({
                "role": "user", "content": instruction
            }));
        }
        complete_outcome_with_tools(
            self.base_url,
            self.model,
            serde_json::Value::Array(messages),
            ROUTER_MAX_TOKENS,
            ROUTER_READ_TIMEOUT,
            0.0,
            &router_tools(),
        )
    }
}

/// The routed outcome for one question: a decision with its provenance, or one of the two honest terminals.
pub(crate) enum RouteOutcome {
    Decided {
        decision: RouterDecision,
        provenance: &'static str,
        degraded: bool,
    },
    Unavailable,
    Undecided,
}

/// The tool NAME selects the action; the arguments STRING climbs the parse ladder. `None` is bad
/// output: unknown tool, unsalvageable arguments, or no tool call at all.
pub(crate) fn decide(outcome: &CompletionOutcome) -> Option<RouterDecision> {
    let call = outcome.tool_calls.as_ref()?;
    let action = tool_action(&call.name)?;
    parse_tool_arguments(action, &call.arguments)
}

/// One router call plus at most one corrective retry: a transport failure never retries — Unavailable; no
/// usable tool call gets exactly one retry, then Undecided; a usable decision missing its language tag gets the
/// same single retry. That retry can only improve it: a retry failing at transport or returning unusable
/// proceeds with the FIRST decision in English — a missing tag never discards an otherwise-good answer.
pub(crate) fn route_question(question: &str, router: &mut dyn Router) -> RouteOutcome {
    let prompt = router_prompt(question);
    let truncated =
        |outcome: &CompletionOutcome| outcome.finish_reason.as_deref() == Some("length");
    let first = match router.call(&prompt, None) {
        Ok(outcome) => outcome,
        Err(_) => return RouteOutcome::Unavailable,
    };
    match decide(&first) {
        Some(decision) if decision.lang.is_some() => RouteOutcome::Decided {
            decision,
            provenance: ROUTE_MODEL,
            degraded: truncated(&first),
        },
        usable => {
            // A usable decision missing its language tag is correctable like an unusable reply;
            // `usable` doubles as the floor: Some means a first decision exists to fall back to.
            let missing_lang = usable.is_some();
            let instruction = if missing_lang {
                missing_lang_instruction()
            } else {
                corrective_instruction()
            };
            let retry = match router.call(&prompt, Some((&first, instruction))) {
                Ok(outcome) => outcome,
                Err(_) => return retry_floor(usable, truncated(&first), true),
            };
            match (usable, decide(&retry)) {
                (_, Some(decision)) => RouteOutcome::Decided {
                    decision,
                    provenance: ROUTE_RETRIED,
                    degraded: truncated(&retry),
                },
                (first_decision, None) => retry_floor(first_decision, truncated(&first), false),
            }
        }
    }
}

/// Where a failed retry lands: the missing-lang class proceeds with its first decision (the
/// English default happens at the caller); the unusable-call class has no first decision, so its
/// honest terminals stand — Undecided for a bad retry, Unavailable for a transport failure.
fn retry_floor(
    usable: Option<RouterDecision>,
    degraded: bool,
    transport_failed: bool,
) -> RouteOutcome {
    match usable {
        Some(decision) => RouteOutcome::Decided {
            decision,
            provenance: ROUTE_RETRIED,
            degraded,
        },
        None if transport_failed => RouteOutcome::Unavailable,
        None => RouteOutcome::Undecided,
    }
}

/// The decision trace for one ask; travels in the headless envelope. The GUI logs only its
/// non-PII shape fields — never question text, terms, or contact names.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct RouterTrace {
    pub(crate) action: &'static str,
    pub(crate) sender: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) mailbox: &'static str,
    pub(crate) order: Option<&'static str>,
    pub(crate) since_days: Option<u32>,
    pub(crate) terms: Vec<String>,
    pub(crate) unread_only: bool,
    pub(crate) conversation: bool,
    /// model | retried | unavailable | undecided — where the outcome came from.
    pub(crate) provenance: &'static str,
    /// The deterministic who-is guard rewrote the decision: the shape is the guard's, not the model's.
    pub(crate) backstop: bool,
    /// The decision should not be fully trusted: its source reply was truncated mid-decision, or
    /// no decision exists at all.
    pub(crate) degraded: bool,
    pub(crate) hit_count: Option<usize>,
    /// Narrowed sender-list verification counts: rows picked, rows verified into the answer,
    /// verdicts filtered out; None on every other path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) picked: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verified: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) filtered: Option<u32>,
}

/// Trace for the two unrouted terminals: no decision fields exist,
/// so the action slot carries the terminal name.
pub(crate) fn unrouted_trace(action: &'static str, provenance: &'static str) -> RouterTrace {
    RouterTrace {
        action,
        sender: None,
        to: None,
        mailbox: "any",
        order: None,
        since_days: None,
        terms: Vec::new(),
        unread_only: false,
        conversation: false,
        provenance,
        backstop: false,
        degraded: true,
        hit_count: None,
        picked: None,
        verified: None,
        filtered: None,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask::test_support::{tool_reply, FakeRouter};

    #[test]
    fn empty_tool_calls_reply_retries_instead_of_unavailable() {
        // A recognizable assistant reply with no usable channel (null content, empty tool_calls)
        // is responded-but-useless: the corrective retry fires, never the unavailability
        // terminal.
        let mut router = FakeRouter::new(vec![
            Ok(CompletionOutcome {
                content: String::new(),
                finish_reason: Some("tool_calls".to_string()),
                tool_calls: None,
            }),
            Ok(tool_reply("count_mail", r#"{"since_days":7}"#)),
        ]);
        let outcome = route_question("how many this week?", &mut router);
        match outcome {
            RouteOutcome::Decided { provenance, .. } => assert_eq!(provenance, ROUTE_RETRIED),
            RouteOutcome::Unavailable => panic!("empty tool_calls must not read as unavailable"),
            RouteOutcome::Undecided => panic!("expected the retry to decide"),
        }
        assert_eq!(router.calls, 2);
    }
}
