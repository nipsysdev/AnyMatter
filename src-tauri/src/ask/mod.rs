//! Grounded Q&A over the local mail store: a router LLM call turns
//! the question into a lookup decision, Rust executes it against the
//! mirror, and a responder LLM answers from the retrieved messages.
//! Deterministic short-circuits — empty retrieval and counts
//! questions — skip the responder entirely. PII rule: the question,
//! prompts, and retrieved content stay in process and reach only the
//! local model — never logs, error strings, or events.

pub(crate) mod context;
pub(crate) mod executor;
pub(crate) mod greeting;
pub(crate) mod identity;
#[cfg(test)]
mod livecheck;
pub(crate) mod router;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::Manager;

use crate::ask::context::{
    answer_messages, context_card, counts_sentence, person_refusal, plain_messages, CardIdentity,
    CardOrder,
};
use crate::ask::router::{
    fallback_decision, parse_router_output, router_prompt, Action, RouterDecision,
};
use crate::store::search::SearchHit;

/// How many hits ground an answer — matches the card's record cap.
const HIT_LIMIT: u32 = 8;
const ROUTER_MAX_TOKENS: u32 = 96;
const ROUTER_READ_TIMEOUT: Duration = Duration::from_secs(20);
const RESPONDER_MAX_TOKENS: u32 = 512;
const MAX_QUESTION_CHARS: usize = 1000;
const NO_MATCH_REPLY: &str = "No matching mail in your local mirror.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AskPhase {
    SearchingMail,
    Generating,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AskEvent {
    Status { phase: AskPhase },
    Delta { text: String },
    Done { text: String },
}

/// Grounded chat over the mirror. Router failures degrade to keyword
/// search, never error; only readiness and store state fail hard.
#[tauri::command]
pub async fn ask(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::mlx::MlxServer>,
    question: String,
    on_event: tauri::ipc::Channel<AskEvent>,
) -> Result<String, String> {
    if !state.is_ready() {
        return Err("MLX server is not ready".into());
    }
    let base = state
        .base_url()
        .ok_or_else(|| "MLX server has no base URL".to_string())?;
    let model = state.model().ok_or_else(|| "no model loaded".to_string())?;
    let question: String = question.chars().take(MAX_QUESTION_CHARS).collect();
    if question.trim().is_empty() {
        return Err("empty question".into());
    }
    if app
        .state::<crate::store::Store>()
        .with_conn(|_| ())
        .is_none()
    {
        return Err("store inactive".to_string());
    }
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();

    let router_base = base.clone();
    let router_model = model.clone();
    let router_question = question.clone();
    let mut router = move || {
        crate::mlx::complete::complete(
            &router_base,
            &router_model,
            &router_prompt(&router_question),
            ROUTER_MAX_TOKENS,
            ROUTER_READ_TIMEOUT,
        )
    };

    let mut responder = StreamResponder {
        base_url: base,
        model,
    };

    tauri::async_runtime::spawn_blocking(move || {
        let server = app.try_state::<crate::mlx::MlxServer>();
        let _user_ask = server.as_ref().map(|s| s.yield_guard());
        let mut emit = |ev: AskEvent| {
            let _ = on_event.send(ev);
        };
        let mut exec = |decision: &RouterDecision| -> Result<Retrieval, String> {
            let store = app.state::<crate::store::Store>();
            store
                .with_conn(|conn| execute(conn, decision, now_unix))
                .ok_or_else(|| "store inactive".to_string())?
                .map_err(|_| "search failed".to_string())
        };
        let result = ask_once(&question, &mut exec, &mut router, &mut responder, &mut emit);
        if let Ok(text) = &result {
            emit(AskEvent::Done { text: text.clone() });
        }
        result
    })
    .await
    .map_err(|e| format!("stream task failed: {e}"))?
}

/// Streams the responder call over the shared mlx SSE path. A trait
/// (not a closure) because closures taking `&mut dyn FnMut` arguments
/// cannot coerce to the higher-ranked trait object ask_once needs.
trait Responder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String>;
}

struct StreamResponder {
    base_url: String,
    model: String,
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
        crate::mlx::stream_completion(&self.base_url, body, on_delta)
    }
}

enum Retrieval {
    Hits {
        hits: Vec<SearchHit>,
        own_addresses: Vec<String>,
        directory: identity::Directory,
        ambiguity: Option<String>,
    },
    Counts(executor::CountsSummary),
}

/// Resolve the router's named sender/to against the directory into
/// address scopes (raw values pass through when unresolved).
fn scopes_for(
    directory: &identity::Directory,
    decision: &RouterDecision,
) -> executor::ContactScopes {
    executor::ContactScopes {
        senders: directory.scope_for(decision.sender.as_deref()),
        recipients: directory.scope_for(decision.to.as_deref()),
    }
}

/// The card note for a name that resolved to several contacts — the
/// model must know the records may involve any of them.
fn ambiguity_note(directory: &identity::Directory, decision: &RouterDecision) -> Option<String> {
    let mut notes: Vec<String> = Vec::new();
    for value in [decision.sender.as_deref(), decision.to.as_deref()]
        .into_iter()
        .flatten()
    {
        if let identity::Resolution::Ambiguous { addresses } = directory.resolve(value) {
            notes.push(format!(
                "The name \"{value}\" matches several contacts: {}.",
                addresses.join(", ")
            ));
        }
    }
    (!notes.is_empty()).then(|| notes.join("\n"))
}

fn execute(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    now_unix: i64,
) -> Result<Retrieval, rusqlite::Error> {
    match decision.action {
        Action::Counts => {
            let directory = identity::Directory::load(conn)?;
            let scopes = scopes_for(&directory, decision);
            Ok(Retrieval::Counts(executor::counts(
                conn, decision, &scopes, now_unix,
            )?))
        }
        Action::Search => {
            let directory = identity::Directory::load(conn)?;
            let scopes = scopes_for(&directory, decision);
            let ambiguity = ambiguity_note(&directory, decision);
            let has_contact = !scopes.senders.is_empty() || !scopes.recipients.is_empty();
            let hits = if decision.conversation && has_contact {
                executor::conversation_hits(conn, &scopes)?
            } else {
                executor::search_decision(conn, decision, &scopes, now_unix, HIT_LIMIT)?
            };
            Ok(Retrieval::Hits {
                hits,
                own_addresses: executor::own_addresses(conn)?,
                directory,
                ambiguity,
            })
        }
        // ask_once answers "none" questions without retrieving.
        Action::None => Ok(Retrieval::Hits {
            hits: Vec::new(),
            own_addresses: Vec::new(),
            directory: identity::Directory::from_rows(Vec::new(), Vec::new()),
            ambiguity: None,
        }),
    }
}

/// The full ask flow with every effect injected: store access, both
/// LLM calls, and event emission. Router errors and unparseable
/// router output fall back to plain keyword search — bounded control
/// flow, one decision step.
fn ask_once(
    question: &str,
    exec: &mut dyn FnMut(&RouterDecision) -> Result<Retrieval, String>,
    router: &mut dyn FnMut() -> Result<String, String>,
    responder: &mut dyn Responder,
    emit: &mut dyn FnMut(AskEvent),
) -> Result<String, String> {
    emit(AskEvent::Status {
        phase: AskPhase::SearchingMail,
    });
    let decision = router()
        .ok()
        .and_then(|raw| parse_router_output(&raw))
        .unwrap_or_else(|| fallback_decision(question));
    if decision.action == Action::None {
        emit(AskEvent::Status {
            phase: AskPhase::Generating,
        });
        let messages = plain_messages(question);
        return stream_answer(&messages.system, &messages.user, responder, emit);
    }
    match exec(&decision)? {
        Retrieval::Counts(c) => Ok(counts_sentence(
            c.total,
            c.unread,
            decision.sender.as_deref(),
            decision.to.as_deref(),
            decision.since_days,
        )),
        // A question about a person that retrieved nothing is answered
        // by code — the literal refusal, no model call to confabulate.
        Retrieval::Hits { hits, .. } if hits.is_empty() => Ok(match person_named(&decision) {
            Some(name) => person_refusal(name),
            None => NO_MATCH_REPLY.to_string(),
        }),
        Retrieval::Hits {
            hits,
            own_addresses,
            directory,
            ambiguity,
        } => {
            emit(AskEvent::Status {
                phase: AskPhase::Generating,
            });
            let order = if decision.conversation {
                CardOrder::Conversation
            } else if decision.order == Some(crate::ask::router::Order::Recent) {
                CardOrder::Newest
            } else {
                CardOrder::Relevance
            };
            let identity = CardIdentity::new(&directory, &own_addresses);
            let card = context_card(&hits, hits.len(), order, &identity);
            let person = person_named(&decision);
            let messages =
                answer_messages(question, &card, &identity, ambiguity.as_deref(), person);
            stream_answer(&messages.system, &messages.user, responder, emit)
        }
    }
}

/// The person a question is about, if it names one — the router's
/// sender takes precedence over to.
fn person_named(decision: &RouterDecision) -> Option<&str> {
    decision
        .sender
        .as_deref()
        .or(decision.to.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn stream_answer(
    system: &str,
    user: &str,
    responder: &mut dyn Responder,
    emit: &mut dyn FnMut(AskEvent),
) -> Result<String, String> {
    let mut forward = |text: &str| {
        emit(AskEvent::Delta {
            text: text.to_string(),
        })
    };
    responder.respond(system, user, &mut forward)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(
        id: &str,
        sender: Option<&str>,
        date: i64,
        subject: &str,
        recipients: Option<&str>,
        sent: bool,
    ) -> SearchHit {
        SearchHit {
            message_id: id.to_string(),
            mail_rowid: format!("r{id}"),
            subject: Some(subject.to_string()),
            sender: sender.map(str::to_string),
            summary: None,
            recipients: recipients.map(str::to_string),
            date_received: Some(date),
            sent,
            rank: -1.0,
            snippet: format!("snippet-{id}"),
            body_excerpt: None,
        }
    }

    struct FakeResponder {
        reply: &'static str,
        deltas: &'static [&'static str],
        called: bool,
        system: String,
        user: String,
    }

    fn unused_responder() -> FakeResponder {
        FakeResponder {
            reply: "",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        }
    }

    impl Responder for FakeResponder {
        fn respond(
            &mut self,
            system: &str,
            user: &str,
            on_delta: &mut dyn FnMut(&str),
        ) -> Result<String, String> {
            self.called = true;
            self.system = system.to_string();
            self.user = user.to_string();
            for delta in self.deltas {
                on_delta(delta);
            }
            Ok(self.reply.to_string())
        }
    }

    #[test]
    fn counts_question_answers_without_responder() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let result = ask_once(
            "how many unread this week?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut || {
                Ok(
                    r#"{"action":"counts","sender":null,"since_days":7,"unread_only":true}"#
                        .to_string(),
                )
            },
            &mut responder,
            &mut emit,
        )
        .unwrap();
        assert_eq!(
            result,
            "12 unread of 40 messages in your local mirror. (last 7 days)"
        );
        assert!(!responder.called);
        assert_eq!(
            events,
            vec![AskEvent::Status {
                phase: AskPhase::SearchingMail
            }]
        );
    }

    #[test]
    fn grounded_search_streams_cited_answer() {
        let mut responder = FakeResponder {
            reply: "Two messages",
            deltas: &["Two ", "messages"],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let result = ask_once(
            "what did sarah send about the contract?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: vec![
                        hit(
                            "1",
                            Some("sarah@x.test"),
                            1_740_000_000,
                            "Contract",
                            None,
                            false,
                        ),
                        hit(
                            "2",
                            Some("me@x.test"),
                            1_740_008_600,
                            "Re: Contract",
                            Some("sarah@x.test"),
                            true,
                        ),
                    ],
                    own_addresses: vec!["me@x.test".to_string()],
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                })
            },
            &mut || Ok(r#"{"action":"search","terms":["contract"],"sender":"sarah"}"#.to_string()),
            &mut responder,
            &mut emit,
        )
        .unwrap();
        assert_eq!(result, "Two messages");
        assert!(responder.system.starts_with("You are AnyMatter"));
        assert!(responder
            .system
            .contains("reply exactly: \"I don't have any messages with sarah.\""));
        assert!(responder.user.starts_with("<<<RETRIEVED_MAIL_START\n"));
        assert!(responder
            .user
            .contains("[1] sarah@x.test → You | 2025-02-19 | Contract"));
        assert!(responder
            .user
            .contains("[2] You → sarah@x.test | 2025-02-19 | Re: Contract"));
        assert!(responder
            .user
            .contains("The user's own mail addresses are me@x.test"));

        assert!(responder.user.contains("RETRIEVED_MAIL_END>>>"));
        assert!(responder
            .user
            .ends_with("what did sarah send about the contract?"));
        assert_eq!(
            events,
            vec![
                AskEvent::Status {
                    phase: AskPhase::SearchingMail
                },
                AskEvent::Status {
                    phase: AskPhase::Generating
                },
                AskEvent::Delta {
                    text: "Two ".to_string()
                },
                AskEvent::Delta {
                    text: "messages".to_string()
                },
            ]
        );
    }

    #[test]
    fn empty_retrieval_returns_canned_reply_without_responder() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let result = ask_once(
            "anything about ninjas?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                })
            },
            &mut || Ok(r#"{"action":"search","terms":["ninjas"]}"#.to_string()),
            &mut responder,
            &mut emit,
        )
        .unwrap();
        assert_eq!(result, "No matching mail in your local mirror.");
        assert!(!responder.called);
        assert_eq!(
            events,
            vec![AskEvent::Status {
                phase: AskPhase::SearchingMail
            }]
        );
    }

    #[test]
    fn unknown_person_with_zero_hits_gets_deterministic_refusal() {
        let mut responder = unused_responder();
        let result = ask_once(
            "who is Zorblax?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                })
            },
            &mut || Ok(r#"{"action":"search","terms":[],"sender":"Zorblax"}"#.to_string()),
            &mut responder,
            &mut |_| {},
        )
        .unwrap();
        // The literal refusal sentence, straight from code — the
        // model is never asked, so it cannot confabulate.
        assert_eq!(result, "I don't have any messages with Zorblax.");
        assert!(!responder.called);
    }

    #[test]
    fn none_action_skips_retrieval_entirely() {
        let mut exec_called = false;
        let mut responder = FakeResponder {
            reply: "I am your local mail assistant.",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let result = ask_once(
            "who are you?",
            &mut |_| {
                exec_called = true;
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                })
            },
            &mut || Ok(r#"{"action":"none"}"#.to_string()),
            &mut responder,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result, "I am your local mail assistant.");
        assert!(!exec_called);
        assert!(responder.system.starts_with("You are AnyMatter"));
        assert!(responder.system.contains("never deny it"));
        assert!(!responder.user.contains("RETRIEVED_MAIL"));
        assert_eq!(responder.user, "who are you?");
    }

    #[test]
    fn unparseable_router_output_falls_back_to_keywords() {
        let mut captured_decision = None;
        let mut responder = FakeResponder {
            reply: "answer",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let result = ask_once(
            "quarterly numbers overview",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("b@x.test"),
                        1_740_000_000,
                        "Quarterly report",
                        None,
                        false,
                    )],
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                })
            },
            &mut || Ok("Sure! Here's the JSON you asked for: hope it helps!".to_string()),
            &mut responder,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result, "answer");
        let decision = captured_decision.unwrap();
        assert_eq!(
            decision.terms,
            vec![
                "quarterly".to_string(),
                "numbers".to_string(),
                "overview".to_string()
            ]
        );
        assert_eq!(decision.action, Action::Search);
    }

    #[test]
    fn router_error_falls_back_to_keywords() {
        let mut responder = FakeResponder {
            reply: "fallback answer",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        None,
                        1_740_000_000,
                        "Quarterly report",
                        None,
                        false,
                    )],
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                })
            },
            &mut || Err("completion request failed".to_string()),
            &mut responder,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(result, "fallback answer");
    }

    #[test]
    fn exec_error_propagates_without_responder() {
        let mut responder = unused_responder();
        let err = ask_once(
            "anything?",
            &mut |_| Err("store inactive".to_string()),
            &mut || Ok(r#"{"action":"search","terms":["anything"]}"#.to_string()),
            &mut responder,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(err, "store inactive");
        assert!(!responder.called);
    }

    #[test]
    fn ask_event_serializes_to_the_frozen_wire_shape() {
        assert_eq!(
            serde_json::to_string(&AskEvent::Status {
                phase: AskPhase::SearchingMail
            })
            .unwrap(),
            r#"{"event":"status","data":{"phase":"searching_mail"}}"#
        );
        assert_eq!(
            serde_json::to_string(&AskEvent::Delta {
                text: "hi".to_string()
            })
            .unwrap(),
            r#"{"event":"delta","data":{"text":"hi"}}"#
        );
    }
}
