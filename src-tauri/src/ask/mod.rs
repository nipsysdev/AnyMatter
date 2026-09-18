//! Grounded Q&A over the local mail store: a router LLM call turns
//! the question into a lookup decision, Rust executes it against the
//! mirror, and a responder LLM answers from the retrieved messages.
//! Deterministic short-circuits — empty retrieval and counts
//! questions — skip the responder entirely. PII rule: the question,
//! prompts, and retrieved content stay in process and reach only the
//! local model — never logs, error strings, or events.

pub(crate) mod context;
#[cfg(test)]
mod emission_rate;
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
};
use crate::ask::router::{
    apply_who_is_backstop, fallback_decision, parse_router_output, router_prompt, Action, Mailbox,
    RouterDecision,
};
use crate::mlx::complete::CompletionOutcome;
use crate::store::search::SearchHit;

/// How many hits ground an answer — matches the card's record cap.
const HIT_LIMIT: u32 = 8;

/// Listing questions are sender-diverse: every slot is a DIFFERENT
/// sender, so the cap counts senders, not messages — and a window can
/// hold dozens of distinct automated senders between its human mail.
const LISTING_HIT_LIMIT: u32 = 16;
pub(crate) const ROUTER_MAX_TOKENS: u32 = 96;
/// Router decode is ~96 tokens plus prefill; anything beyond this is
/// a wedged sidecar, not a slow one — fall back to keyword search
/// instead of freezing the chat panel.
pub(crate) const ROUTER_READ_TIMEOUT: Duration = Duration::from_secs(12);
pub(crate) const RESPONDER_MAX_TOKENS: u32 = 512;
pub(crate) const MAX_QUESTION_CHARS: usize = 1000;
const NO_MATCH_REPLY: &str = "I couldn't find any matching mail.";
const ERR_LOCAL_MODEL: &str = "ask requires the local model";
const ERR_EMPTY_QUESTION: &str = "empty question";
const ERR_STORE_INACTIVE: &str = "store inactive";
const ERR_SEARCH_FAILED: &str = "search failed";

/// The fixed error strings grounded_ask may return, byte-pinned by
/// tests and matched on by callers; any other error is transport
/// text.
pub(crate) const GROUNDED_ASK_FIXED_ERRORS: [&str; 4] = [
    ERR_LOCAL_MODEL,
    ERR_EMPTY_QUESTION,
    ERR_STORE_INACTIVE,
    ERR_SEARCH_FAILED,
];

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

    tauri::async_runtime::spawn_blocking(move || {
        let server = app.try_state::<crate::mlx::MlxServer>();
        let _user_ask = server.as_ref().map(|s| s.yield_guard());
        let mut emit = |ev: AskEvent| {
            let _ = on_event.send(ev);
        };
        let mut responder = StreamResponder {
            base_url: base.clone(),
            model: model.clone(),
        };
        let store = app.state::<crate::store::Store>();
        let mut trace = None;
        let result = grounded_ask(
            &store,
            &base,
            &model,
            &question,
            &mut responder,
            &mut emit,
            &mut trace,
        );
        if let Some(trace) = &trace {
            // PII rule: shape fields only — never the question, terms,
            // or contact names. hits=- when no search ran (counts and
            // none actions): absence must not log as a zero.
            let hits = match trace.hit_count {
                Some(count) => count.to_string(),
                None => "-".to_string(),
            };
            eprintln!(
                "[anymatter:ask] router action={} provenance={} degraded={} hits={}",
                trace.action, trace.provenance, trace.degraded, hits
            );
        }
        if let Ok(text) = &result {
            emit(AskEvent::Done { text: text.clone() });
        }
        result
    })
    .await
    .map_err(|e| format!("stream task failed: {e}"))?
}

/// Every ask after readiness: the loopback gate, question truncation
/// and empty check, store check, router and retrieval wiring, and the
/// ask_once call — the wiring shared by the app command and the
/// headless CLI. Fixed error strings callers may match on are
/// [`GROUNDED_ASK_FIXED_ERRORS`]; any other error is transport text.
pub(crate) fn grounded_ask(
    store: &crate::store::Store,
    base_url: &str,
    model: &str,
    question: &str,
    responder: &mut dyn Responder,
    emit: &mut dyn FnMut(AskEvent),
    trace: &mut Option<RouterTrace>,
) -> Result<String, String> {
    if !is_loopback_base_url(base_url) {
        // Retrieved mail may only reach a loopback model — an
        // external base URL (dev override) must never receive a
        // grounding card.
        return Err(ERR_LOCAL_MODEL.to_string());
    }
    let question: String = question.chars().take(MAX_QUESTION_CHARS).collect();
    if question.trim().is_empty() {
        return Err(ERR_EMPTY_QUESTION.to_string());
    }
    if store.with_conn(|_| ()).is_none() {
        return Err(ERR_STORE_INACTIVE.to_string());
    }
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default();

    let mut router = || {
        crate::mlx::complete::complete_outcome(
            base_url,
            model,
            &router_prompt(&question),
            ROUTER_MAX_TOKENS,
            ROUTER_READ_TIMEOUT,
            0.0,
        )
    };
    let mut exec = |decision: &RouterDecision| -> Result<Retrieval, String> {
        store
            .with_conn(|conn| execute(conn, decision, now_unix))
            .ok_or_else(|| ERR_STORE_INACTIVE.to_string())?
            .map_err(|_| ERR_SEARCH_FAILED.to_string())
    };
    ask_once(&question, &mut exec, &mut router, responder, emit, trace)
}

/// Loopback-only base URLs: http scheme, host exactly `127.0.0.1`,
/// `localhost`, or `::1` (bracketed or bare), any port. A suffix or
/// subdomain lookalike (`127.0.0.1.evil.com`) is a different host and
/// rejected; https is rejected.
pub(crate) fn is_loopback_base_url(base_url: &str) -> bool {
    let Some(authority) = base_url
        .strip_prefix("http://")
        .and_then(|rest| rest.split('/').next())
    else {
        return false;
    };
    if let Some(bracketed) = authority.strip_prefix('[') {
        return bracketed
            .split_once(']')
            .is_some_and(|(host, _)| host == "::1");
    }
    let host = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    match host.rsplit_once(':') {
        // host:port with a colon-free host — an unbracketed IPv6
        // literal (two or more colons) falls through as the whole
        // host, since real host:port IPv6 is always bracketed.
        Some((named, port)) if !named.is_empty() && !port.is_empty() && !named.contains(':') => {
            matches!(named, "127.0.0.1" | "localhost")
        }
        _ => matches!(host, "127.0.0.1" | "localhost" | "::1"),
    }
}

/// Streams the responder call over the shared mlx SSE path. A trait
/// (not a closure) because closures taking `&mut dyn FnMut` arguments
/// cannot coerce to the higher-ranked trait object ask_once needs.
pub(crate) trait Responder {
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

pub(crate) enum Retrieval {
    Hits {
        hits: Vec<SearchHit>,
        total_matched: usize,
        own_addresses: Vec<String>,
        directory: identity::Directory,
        ambiguity: Option<String>,
        order: context::CardOrder,
    },
    Counts(executor::CountsSummary),
}

/// Decision provenance: parsed model output, or the keyword fallback
/// the flow degrades to on router error or unparseable output.
pub(crate) const ROUTE_MODEL: &str = "model";
pub(crate) const ROUTE_FALLBACK: &str = "fallback-degraded";

/// The decision trace for one ask: what the router decided, where the
/// decision came from, and what retrieval found. Travels in the
/// headless envelope; the GUI logs only its non-PII shape fields
/// (never question text, terms, or contact names).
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
    pub(crate) provenance: &'static str,
    /// The deterministic who-is guard rewrote the decision: the
    /// shape is the guard's, not the model's.
    pub(crate) backstop: bool,
    /// The decision should not be fully trusted: it came from the
    /// fallback or from output the model truncated mid-decision.
    pub(crate) degraded: bool,
    pub(crate) hit_count: Option<usize>,
}

fn action_label(action: Action) -> &'static str {
    match action {
        Action::None => "none",
        Action::Search => "search",
        Action::Counts => "counts",
    }
}

fn mailbox_label(mailbox: Mailbox) -> &'static str {
    match mailbox {
        Mailbox::Any => "any",
        Mailbox::Inbox => "inbox",
        Mailbox::Sent => "sent",
    }
}

fn order_label(order: crate::ask::router::Order) -> &'static str {
    match order {
        crate::ask::router::Order::Recent => "recent",
    }
}

/// Which card shape the retrieval produced: conversations are
/// chronological, listings sender-diverse, recency-ordered searches
/// newest-first, everything else relevance-ordered.
fn card_order(decision: &RouterDecision, listing: bool, thread_shaped: bool) -> context::CardOrder {
    if thread_shaped {
        context::CardOrder::Conversation
    } else if listing {
        context::CardOrder::Listing
    } else if decision.order == Some(crate::ask::router::Order::Recent) {
        context::CardOrder::Newest
    } else {
        context::CardOrder::Relevance
    }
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

/// "Mail I sent" from anyone but the user is a router field mix-up:
/// sent mail is FROM the user, TO the contact. When the sent mailbox
/// is scoped and the named sender is not one of the user's own
/// addresses, the contact belongs on the recipient side.
fn swap_misfiled_sent_sender(
    scopes: &mut executor::ContactScopes,
    mailbox: crate::ask::router::Mailbox,
    own_addresses: &[String],
) {
    let sender_is_own = scopes.senders.iter().any(|sender| {
        own_addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(sender))
    });
    if mailbox == crate::ask::router::Mailbox::Sent
        && !scopes.senders.is_empty()
        && scopes.recipients.is_empty()
        && !sender_is_own
    {
        scopes.recipients = std::mem::take(&mut scopes.senders);
    }
}

/// When the router fills BOTH fields, it often names the user as the
/// sender — and sender columns hold addresses, so a persona name (or
/// a redundant own address) ANDs the query to zero beside an already
/// named recipient. A recipient-side own filter is also redundant:
/// "to me" is the mailbox's business. Standalone, an own sender scope
/// stays — it means "from my alt address".
fn drop_redundant_own_scopes(
    scopes: &mut executor::ContactScopes,
    directory: &identity::Directory,
    own_addresses: &[String],
) {
    if scopes.recipients.is_empty() {
        return;
    }
    let is_own = |value: &str| {
        own_addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(value))
            || directory.own().iter().any(|(address, name)| {
                address.eq_ignore_ascii_case(value) || name.eq_ignore_ascii_case(value)
            })
    };
    scopes.senders.retain(|sender| !is_own(sender));
    scopes.recipients.retain(|recipient| !is_own(recipient));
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

fn listing_or_default(decision: &RouterDecision, scopes: &executor::ContactScopes) -> u32 {
    if executor::is_listing_decision(decision, scopes) {
        LISTING_HIT_LIMIT
    } else {
        HIT_LIMIT
    }
}

/// Contact-scoped search with a degradation ladder for router noise:
/// incidental terms ("forgot", "reply", "content") drop when the
/// result is empty AND some real filter remains to make the retry
/// meaningful — a contact scope, a mailbox hint, an unread filter, or
/// a time window. A bare keyword search that finds nothing keeps its
/// honest "no match". Lower rungs: a FABRICATED address — the router
/// doubling a bare name into a domain ("zorbia@zorbia.com", local
/// part equals the domain label) — relaxes to that name.
fn search_with_term_fallback(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    scopes: &executor::ContactScopes,
    now_unix: i64,
) -> Result<(executor::SearchOutcome, bool), rusqlite::Error> {
    // The flag reports whether the hits came from the sender-diverse
    // listing path — the card header must describe the retrieval that
    // actually ran, and the term-drop retry turns a scoped query into
    // a listing mid-ladder.
    let limit_for = |d: &RouterDecision| listing_or_default(d, scopes);
    let outcome = executor::search_decision(conn, decision, scopes, now_unix, limit_for(decision))?;
    if !outcome.hits.is_empty() {
        return Ok((outcome, executor::is_listing_decision(decision, scopes)));
    }
    let has_contact = !(scopes.senders.is_empty() && scopes.recipients.is_empty());
    let meaningful_retry = has_contact
        || decision.mailbox != crate::ask::router::Mailbox::Any
        || decision.unread_only
        || decision.since_days.is_some();
    if decision.terms.is_empty() || !meaningful_retry {
        return Ok((outcome, executor::is_listing_decision(decision, scopes)));
    }
    let relaxed = RouterDecision {
        terms: Vec::new(),
        ..decision.clone()
    };
    let listing = executor::is_listing_decision(&relaxed, scopes);
    let outcome = executor::search_decision(conn, &relaxed, scopes, now_unix, limit_for(&relaxed))?;
    if !outcome.hits.is_empty() {
        return Ok((outcome, listing));
    }
    let loosened = defabricated_scopes(scopes);
    if loosened.senders != scopes.senders || loosened.recipients != scopes.recipients {
        return executor::search_decision(conn, &relaxed, &loosened, now_unix, limit_for(&relaxed))
            .map(|outcome| (outcome, listing));
    }
    Ok((outcome, listing))
}
/// "name@name.tld" is the router inventing an address from a bare
/// name; the name itself is what the question used.
fn defabricated_scopes(scopes: &executor::ContactScopes) -> executor::ContactScopes {
    fn defabricate(values: &[String]) -> Vec<String> {
        values
            .iter()
            .map(|value| match value.split_once('@') {
                Some((local, domain))
                    if !local.is_empty()
                        && local
                            .eq_ignore_ascii_case(domain.split('.').next().unwrap_or_default()) =>
                {
                    local.to_string()
                }
                _ => value.clone(),
            })
            .collect()
    }
    executor::ContactScopes {
        senders: defabricate(&scopes.senders),
        recipients: defabricate(&scopes.recipients),
    }
}

/// Conversation retrieval with a router-rescue ladder: a lost contact
/// is mined from the decision's terms (a term naming a known person —
/// or any name-like word — scopes the thread via involvement
/// matching), and a mined thread that comes back empty falls through
/// to the ordinary term search, so topic-shaped questions never
/// regress.
fn conversation_retrieval(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    directory: &identity::Directory,
    scopes: &executor::ContactScopes,
    now_unix: i64,
) -> Result<(executor::SearchOutcome, bool), rusqlite::Error> {
    let mut conv_scopes = executor::ContactScopes {
        senders: scopes.senders.clone(),
        recipients: scopes.recipients.clone(),
    };
    if conv_scopes.senders.is_empty() && conv_scopes.recipients.is_empty() {
        for term in &decision.terms {
            let mined = directory.scope_for(Some(term));
            if !mined.is_empty() {
                conv_scopes.senders = mined;
                break;
            }
        }
    }
    if !conv_scopes.senders.is_empty() || !conv_scopes.recipients.is_empty() {
        let hits = executor::conversation_hits(conn, &conv_scopes)?;
        if !hits.is_empty() {
            // A conversation is the whole retrieval — its hit list is
            // the match count, not a truncation of a wider set.
            let total = hits.len();
            return Ok((
                executor::SearchOutcome {
                    hits,
                    total_matched: total,
                },
                true,
            ));
        }
    }
    search_with_term_fallback(conn, decision, scopes, now_unix)
}

pub(crate) fn execute(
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
            let own = executor::own_addresses(conn)?;
            let mut scopes = scopes_for(&directory, decision);
            swap_misfiled_sent_sender(&mut scopes, decision.mailbox, &own);
            drop_redundant_own_scopes(&mut scopes, &directory, &own);
            let ambiguity = ambiguity_note(&directory, decision);
            let (outcome, card) = if decision.conversation {
                let (outcome, thread_shaped) =
                    conversation_retrieval(conn, decision, &directory, &scopes, now_unix)?;
                (outcome, card_order(decision, false, thread_shaped))
            } else {
                let (outcome, listing) =
                    search_with_term_fallback(conn, decision, &scopes, now_unix)?;
                (outcome, card_order(decision, listing, false))
            };
            Ok(Retrieval::Hits {
                hits: outcome.hits,
                total_matched: outcome.total_matched,
                own_addresses: own,
                directory,
                ambiguity,
                order: card,
            })
        }
        // ask_once answers "none" questions without retrieving.
        Action::None => Ok(Retrieval::Hits {
            hits: Vec::new(),
            total_matched: 0,
            own_addresses: Vec::new(),
            directory: identity::Directory::from_rows(Vec::new(), Vec::new()),
            ambiguity: None,
            order: context::CardOrder::Relevance,
        }),
    }
}

/// The full ask flow with every effect injected: store access, both
/// LLM calls, and event emission. Router errors and unparseable
/// router output fall back to plain keyword search — bounded control
/// flow, one decision step — and the fallback is recorded in the
/// trace, never silent. A router reply that stopped at the token
/// limit is truncated: repair may still close its JSON, but the trace
/// keeps the degraded flag.
pub(crate) fn ask_once(
    question: &str,
    exec: &mut dyn FnMut(&RouterDecision) -> Result<Retrieval, String>,
    router: &mut dyn FnMut() -> Result<CompletionOutcome, String>,
    responder: &mut dyn Responder,
    emit: &mut dyn FnMut(AskEvent),
    trace: &mut Option<RouterTrace>,
) -> Result<String, String> {
    emit(AskEvent::Status {
        phase: AskPhase::SearchingMail,
    });
    let reply = router().ok();
    let truncated = reply
        .as_ref()
        .and_then(|reply| reply.finish_reason.as_deref())
        == Some("length");
    let (decision, provenance) = match reply
        .as_ref()
        .and_then(|reply| parse_router_output(&reply.content))
    {
        Some(decision) => (decision, ROUTE_MODEL),
        None => (fallback_decision(question), ROUTE_FALLBACK),
    };
    let (decision, backstop) = apply_who_is_backstop(question, decision);
    *trace = Some(RouterTrace {
        action: action_label(decision.action),
        sender: decision.sender.clone(),
        to: decision.to.clone(),
        mailbox: mailbox_label(decision.mailbox),
        order: decision.order.map(order_label),
        since_days: decision.since_days,
        terms: decision.terms.clone(),
        unread_only: decision.unread_only,
        conversation: decision.conversation,
        provenance,
        backstop,
        degraded: provenance == ROUTE_FALLBACK || truncated,
        hit_count: None,
    });
    if decision.action == Action::None {
        emit(AskEvent::Status {
            phase: AskPhase::Generating,
        });
        let messages = plain_messages(question);
        return stream_answer(&messages.system, &messages.user, responder, emit);
    }
    let retrieval = exec(&decision)?;
    if let (Some(trace), Retrieval::Hits { total_matched, .. }) = (trace.as_mut(), &retrieval) {
        trace.hit_count = Some(*total_matched);
    }
    match retrieval {
        Retrieval::Counts(c) => Ok(counts_sentence(
            c.total,
            c.unread,
            decision.sender.as_deref(),
            decision.to.as_deref(),
            decision.since_days,
            decision.unread_only,
        )),
        // A question about a person that retrieved nothing is answered
        // by code — the literal refusal, no model call to confabulate.
        Retrieval::Hits { hits, .. } if hits.is_empty() => Ok(match person_named(&decision) {
            Some(name) => person_refusal(name),
            None => NO_MATCH_REPLY.to_string(),
        }),
        Retrieval::Hits {
            hits,
            total_matched,
            own_addresses,
            directory,
            ambiguity,
            order,
        } => {
            emit(AskEvent::Status {
                phase: AskPhase::Generating,
            });
            let identity = CardIdentity::new(&directory, &own_addresses);
            let card = context_card(&hits, total_matched, order, &identity);
            let person = person_named(&decision);
            let messages =
                answer_messages(question, &card, &identity, ambiguity.as_deref(), person);
            stream_answer(&messages.system, &messages.user, responder, emit)
        }
    }
}

/// The person a question is about, if it names one — the router's
/// sender takes precedence over to. Reference words ("me", "us",
/// "you") name no one: the router sometimes files them as a sender.
fn person_named(decision: &RouterDecision) -> Option<&str> {
    let reference_words = [
        "me", "myself", "my", "mine", "us", "our", "ours", "you", "your", "yourself", "i", "we",
    ];
    [decision.sender.as_deref(), decision.to.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|name| !name.is_empty() && !reference_words.contains(&name.to_lowercase().as_str()))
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

    fn reply(content: &str) -> CompletionOutcome {
        CompletionOutcome {
            content: content.to_string(),
            finish_reason: None,
        }
    }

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
                Ok(reply(
                    r#"{"action":"counts","sender":null,"since_days":7,"unread_only":true}"#,
                ))
            },
            &mut responder,
            &mut emit,
            &mut None,
        )
        .unwrap();
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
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
                    total_matched: 5,
                    own_addresses: vec!["me@x.test".to_string()],
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || {
                Ok(reply(
                    r#"{"action":"search","terms":["contract"],"sender":"sarah"}"#,
                ))
            },
            &mut responder,
            &mut emit,
            &mut None,
        )
        .unwrap();
        assert_eq!(result, "Two messages");
        assert!(responder.system.starts_with("You are AnyMatter"));
        assert!(responder
            .system
            .contains("reply exactly: \"I don't have any messages with sarah.\""));
        assert!(responder.user.starts_with("<<<RETRIEVED_MAIL_START\n"));
        assert!(responder.user.contains("(2 of 5 matches"));
        assert!(responder
            .user
            .contains("[1] sarah@x.test → You | 2025-02-19 | Contract"));
        assert!(responder
            .user
            .contains("[2] You → sarah@x.test | 2025-02-19 | Re: Contract"));
        assert!(responder
            .user
            .contains("The user's own mail addresses include me@x.test"));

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
                    total_matched: 0,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || Ok(reply(r#"{"action":"search","terms":["ninjas"]}"#)),
            &mut responder,
            &mut emit,
            &mut None,
        )
        .unwrap();
        assert_eq!(result, "I couldn't find any matching mail.");
        assert!(!responder.called);
        assert_eq!(
            events,
            vec![AskEvent::Status {
                phase: AskPhase::SearchingMail
            }]
        );
    }

    #[test]
    fn person_named_skips_reference_words() {
        // The router filed the literal word "me" as sender: the person
        // the question is about is Rollo, and the refusal sentence must
        // never read "I don't have any messages with me."
        let decision = RouterDecision {
            sender: Some("me".to_string()),
            to: Some("Rollo".to_string()),
            ..Default::default()
        };
        assert_eq!(person_named(&decision), Some("Rollo"));

        let decision = RouterDecision {
            sender: Some("ME".to_string()),
            ..Default::default()
        };
        assert_eq!(person_named(&decision), None);
    }

    #[test]
    fn incidental_terms_drop_beside_real_filters_but_not_alone() {
        let (conn, dir, fix) = synced_store("ask-term-ladder");
        // "emails I forgot to reply to": the router put structural
        // words into terms and set unread_only. The terms AND to zero,
        // but the unread filter alone is a meaningful retry.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["forgot".to_string(), "reply".to_string()],
            unread_only: true,
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        let mut ids: Vec<&str> = hits.iter().map(|h| h.message_id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, vec!["1001", "1003"]);

        // A bare keyword search with no filters that finds nothing
        // keeps its honest empty result.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["xyzzy".to_string()],
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(hits.is_empty());
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn misfiled_sent_sender_moves_to_recipients() {
        let contact = vec!["info@zorbia.example".to_string()];
        let own = vec!["me@x.test".to_string()];

        // The router filed the contact as sender inside the sent
        // mailbox: the contact moves to the recipient side.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert!(scopes.senders.is_empty());
        assert_eq!(scopes.recipients, contact);

        // The user's own address as sender is legitimate ("what did I
        // send from my alt address") and stays.
        let mut scopes = executor::ContactScopes {
            senders: vec!["me@x.test".to_string()],
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert_eq!(scopes.senders, vec!["me@x.test".to_string()]);

        // Outside the sent mailbox, a contact as sender is "mail from
        // them" and is untouched.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Any, &own);
        assert_eq!(scopes.senders, contact);

        // An explicit recipient already names the contact: no swap.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: vec!["other@x.test".to_string()],
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert_eq!(scopes.senders, contact);
    }

    /// A synced store with a named contact, for execute() integration.
    fn synced_store(
        tag: &str,
    ) -> (
        rusqlite::Connection,
        std::path::PathBuf,
        crate::ingest::fixture::Fixture,
    ) {
        let dir = crate::store::testutil::scratch(tag);
        let conn = crate::store::schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = crate::ingest::fixture::build();
        crate::store::sync::sync_with(&conn, &fix.db, 100, 100).unwrap();
        crate::store::facts::record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[crate::store::facts::Fact {
                kind: "contact_name".to_string(),
                subject: "b@example.test".to_string(),
                predicate: "display_name".to_string(),
                value: "Rollo Dupont".to_string(),
                status: crate::store::facts::FactStatus::AutoAccepted,
                evidence: vec![],
            }],
            1_000,
        )
        .unwrap();
        (conn, dir, fix)
    }

    #[test]
    fn conversation_mines_a_lost_contact_from_terms() {
        let (conn, dir, fix) = synced_store("ask-conv-mine");
        // The router dropped sender/to and left only the name term.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["Rollo".to_string()],
            order: Some(crate::ask::router::Order::Recent),
            conversation: true,
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        let ids: Vec<&str> = hits.iter().map(|h| h.message_id.as_str()).collect();
        assert_eq!(ids, vec!["1003"], "thread of the mined contact");
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn conversation_with_a_topic_term_falls_through_to_search() {
        let (conn, dir, fix) = synced_store("ask-conv-topic");
        // No contact anywhere: the mined "quarterly" involvement finds
        // no thread, and the ladder lands on ordinary term search.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["quarterly".to_string()],
            conversation: true,
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(
            !hits.is_empty(),
            "term search fallback keeps topic questions working"
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fabricated_addresses_relax_to_the_bare_name() {
        let (conn, dir, fix) = synced_store("ask-defab");
        // The router doubled the name into a domain; the term ladder
        // alone cannot rescue it, the defabrication rung can.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["content".to_string()],
            to: Some("example@example.com".to_string()),
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(
            !hits.is_empty(),
            "the defabricated local part matches the fixture addresses"
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn redundant_own_scopes_drop_only_beside_a_recipient() {
        let own = vec!["me@x.test".to_string()];
        let directory = crate::ask::identity::Directory::from_rows(
            Vec::new(),
            vec![("me@x.test".to_string(), "Lex Person".to_string())],
        );

        // Router filled both fields: the user as sender (by persona
        // name) AND the contact as recipient — the own side drops.
        let mut scopes = executor::ContactScopes {
            senders: vec!["Lex Person".to_string()],
            recipients: vec!["info@zorbia.example".to_string()],
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert!(scopes.senders.is_empty());
        assert_eq!(scopes.recipients, vec!["info@zorbia.example".to_string()]);

        // An own recipient ("did zorbia write to me") drops too.
        let mut scopes = executor::ContactScopes {
            senders: vec!["info@zorbia.example".to_string()],
            recipients: vec!["me@x.test".to_string()],
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert_eq!(scopes.senders, vec!["info@zorbia.example".to_string()]);
        assert!(scopes.recipients.is_empty());

        // Standalone, an own sender scope stays ("from my alt
        // address") — with no recipient, nothing drops.
        let mut scopes = executor::ContactScopes {
            senders: vec!["Lex Person".to_string()],
            recipients: Vec::new(),
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert_eq!(scopes.senders, vec!["Lex Person".to_string()]);
    }

    #[test]
    fn unknown_person_with_zero_hits_gets_deterministic_refusal() {
        let mut responder = unused_responder();
        let result = ask_once(
            "who is Zorblax?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || {
                Ok(reply(
                    r#"{"action":"search","terms":[],"sender":"Zorblax"}"#,
                ))
            },
            &mut responder,
            &mut |_| {},
            &mut None,
        )
        .unwrap();
        // The literal refusal sentence, straight from code — the
        // model is never asked, so it cannot confabulate.
        assert_eq!(result, "I don't have any messages with Zorblax.");
        assert!(!responder.called);
    }

    #[test]
    fn who_is_trap_routes_to_the_person_refusal() {
        // The router files a who-is question as a "none" decision
        // naming nobody; the backstop rescopes it to the named
        // person, and zero hits then produce the literal refusal
        // instead of an ungrounded responder answer.
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let result = ask_once(
            "Who is Jean Perron, mentioned in the newsletter?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || Ok(reply(r#"{"action":"none"}"#)),
            &mut responder,
            &mut |_| {},
            &mut trace,
        )
        .unwrap();
        assert_eq!(result, "I don't have any messages with Jean Perron.");
        assert!(!responder.called);
        let decision = captured_decision.unwrap();
        assert_eq!(decision.action, Action::Search);
        assert_eq!(decision.sender.as_deref(), Some("Jean Perron"));
        let trace = trace.unwrap();
        assert_eq!(trace.action, "search");
        assert_eq!(trace.sender.as_deref(), Some("Jean Perron"));
        assert_eq!(trace.provenance, ROUTE_MODEL);
        assert!(trace.backstop);
        assert!(!trace.degraded);
        assert_eq!(trace.hit_count, Some(0));
    }

    #[test]
    fn who_is_with_mail_stays_grounded() {
        // The named person HAS mail: the same who-is routing must
        // ground the responder on their messages, not refuse.
        let mut responder = FakeResponder {
            reply: "Sarah Chen sent the onboarding notes.",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let result = ask_once(
            "Who is Sarah Chen?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("sarah@x.test"),
                        1_740_000_000,
                        "Onboarding",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || Ok(reply(r#"{"action":"none"}"#)),
            &mut responder,
            &mut |_| {},
            &mut None,
        )
        .unwrap();
        assert_eq!(result, "Sarah Chen sent the onboarding notes.");
        assert!(responder.called);
        assert!(responder.user.contains("Onboarding"));
    }

    /// A who-is about an organization known only by its sender display
    /// name: the sender scope reaches sender_name, retrieval finds the
    /// mail, and the responder grounds on it instead of refusing.
    #[test]
    fn who_is_org_known_only_by_sender_name_stays_grounded() {
        let (conn, dir, fix) = synced_store("ask-whois-org-name");
        {
            let writer = rusqlite::Connection::open(&fix.db).unwrap();
            writer
                .execute(
                    "INSERT INTO subjects (subject) VALUES ('Brand asset delivery')",
                    [],
                )
                .unwrap();
            let subject: i64 = writer
                .query_row(
                    "SELECT ROWID FROM subjects WHERE subject = 'Brand asset delivery'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            writer
                .execute(
                    "INSERT INTO addresses (address, comment)
                     VALUES ('info@northlightstudio.example', 'Northlight Studio')",
                    [],
                )
                .unwrap();
            let sender: i64 = writer
                .query_row(
                    "SELECT ROWID FROM addresses WHERE address = 'info@northlightstudio.example'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            writer
                .execute(
                    "INSERT INTO messages
                       (message_id, global_message_id, sender, subject, summary,
                        date_sent, date_received, mailbox, flags, read, flagged, deleted, size)
                     VALUES (3001, 3001, ?1, ?2, NULL, 1740001200, 1740001300, 1, 0, 0, 0, 0, 512)",
                    rusqlite::params![sender, subject],
                )
                .unwrap();
        }
        crate::store::sync::sync_with(&conn, &fix.db, 100, 100).unwrap();

        let mut responder = FakeResponder {
            reply: "Northlight Studio sent the brand assets.",
            deltas: &[],
            called: false,
            system: String::new(),
            user: String::new(),
        };
        let result = ask_once(
            "Who is Northlight Studio?",
            &mut |decision: &RouterDecision| {
                execute(&conn, decision, 1_740_086_900).map_err(|e| e.to_string())
            },
            &mut || {
                Ok(reply(
                    r#"{"action":"search","terms":[],"sender":"Northlight Studio"}"#,
                ))
            },
            &mut responder,
            &mut |_| {},
            &mut None,
        )
        .unwrap();
        assert_eq!(result, "Northlight Studio sent the brand assets.");
        assert!(responder.called);
        assert!(responder.user.contains("Brand asset delivery"));
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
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
                    total_matched: 0,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || Ok(reply(r#"{"action":"none"}"#)),
            &mut responder,
            &mut |_| {},
            &mut None,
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
        let mut trace = None;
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
                    total_matched: 1,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || Ok(reply("Sure! Here's the JSON you asked for: hope it helps!")),
            &mut responder,
            &mut |_| {},
            &mut trace,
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
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_FALLBACK);
        assert!(trace.degraded);
        assert_eq!(trace.hit_count, Some(1));
    }

    #[test]
    fn router_error_falls_back_to_keywords() {
        let mut trace = None;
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
                    total_matched: 1,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || Err("completion request failed".to_string()),
            &mut responder,
            &mut |_| {},
            &mut trace,
        )
        .unwrap();
        assert_eq!(result, "fallback answer");
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_FALLBACK);
        assert!(trace.degraded);
    }

    #[test]
    fn truncated_router_reply_degrades_even_when_repaired() {
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let result = ask_once(
            "what did sarah send about the contract?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    own_addresses: Vec::new(),
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    ambiguity: None,
                    order: context::CardOrder::Relevance,
                })
            },
            &mut || {
                Ok(CompletionOutcome {
                    content: r#"{"action":"search","terms":["contract"],"sender":"sarah""#
                        .to_string(),
                    finish_reason: Some("length".to_string()),
                })
            },
            &mut responder,
            &mut |_| {},
            &mut trace,
        )
        .unwrap();
        assert_eq!(result, "I don't have any messages with sarah.");
        // The repair rung closed the JSON, so the decision is the
        // model's — but the trace records the truncated source.
        let decision = captured_decision.unwrap();
        assert_eq!(decision.sender.as_deref(), Some("sarah"));
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_MODEL);
        assert!(trace.degraded);
        assert_eq!(trace.hit_count, Some(0));
    }

    #[test]
    fn exec_error_propagates_without_responder() {
        let mut responder = unused_responder();
        let err = ask_once(
            "anything?",
            &mut |_| Err("store inactive".to_string()),
            &mut || Ok(reply(r#"{"action":"search","terms":["anything"]}"#)),
            &mut responder,
            &mut |_| {},
            &mut None,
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
        assert_eq!(
            serde_json::to_string(&AskEvent::Status {
                phase: AskPhase::Generating
            })
            .unwrap(),
            r#"{"event":"status","data":{"phase":"generating"}}"#
        );
        // Done is the only authoritative final reply — pin it hardest.
        assert_eq!(
            serde_json::to_string(&AskEvent::Done {
                text: "full answer".to_string()
            })
            .unwrap(),
            r#"{"event":"done","data":{"text":"full answer"}}"#
        );
    }

    #[test]
    fn loopback_gate_accepts_exactly_the_local_hosts() {
        assert!(is_loopback_base_url("http://127.0.0.1:8080"));
        assert!(is_loopback_base_url("http://127.0.0.1"));
        assert!(is_loopback_base_url("http://localhost:9"));
        assert!(is_loopback_base_url("http://localhost"));
        assert!(is_loopback_base_url("http://[::1]:1234"));
        assert!(is_loopback_base_url("http://[::1]"));
        assert!(is_loopback_base_url("http://::1"));
        assert!(is_loopback_base_url("http://127.0.0.1:8080/v1"));
    }

    #[test]
    fn loopback_gate_rejects_lookalikes_and_https() {
        // A prefix match would accept the evil suffix host.
        assert!(!is_loopback_base_url("http://127.0.0.1.evil.com"));
        assert!(!is_loopback_base_url("http://localhost.evil.com"));
        assert!(!is_loopback_base_url("http://192.168.1.4:8080"));
        assert!(!is_loopback_base_url("http://0.0.0.0:1"));
        assert!(!is_loopback_base_url("http://[::2]:1"));
        assert!(!is_loopback_base_url("https://127.0.0.1:8080"));
        assert!(!is_loopback_base_url("localhost:8080"));
    }
}
