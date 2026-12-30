use crate::ask::context::plain_messages;
use crate::ask::executor;
use crate::ask::facts;
use crate::ask::facts::ResolvedFact;

use crate::ask::fixed;
use crate::ask::form::{
    AnswerForm, CountBreakdown, FormRow, FormValue, Lang, NoteLine, Outcome, RowKind,
};
use crate::ask::identity;
use crate::ask::oneliner;
use crate::ask::picker;
use crate::ask::router::{
    apply_conversation_backstop, apply_who_is_backstop, Action, FactVersion, RouterDecision,
};
use crate::ask::router_call::{
    route_question, unrouted_trace, HitOrder, Responder, Retrieval, RouteOutcome, Router,
    RouterTrace, ROUTE_UNAVAILABLE, ROUTE_UNDECIDED,
};
use crate::ask::search::{
    action_label, conversation_retrieval, drop_redundant_own_scopes, hit_order, mailbox_label,
    order_label, scopes_for, search_with_term_fallback, swap_misfiled_sent_sender,
};
use crate::ask::sender_list;
use crate::ask::senders;
use crate::ask::{AskEvent, AskPhase, HIT_LIMIT, LISTING_HIT_LIMIT};
use crate::store::facts::layer1::{TYPED_KIND_AMOUNT, TYPED_KIND_DEADLINE};
use crate::store::search::SearchHit;
use chrono::NaiveDate;

pub(crate) fn execute(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    now_unix: i64,
    query_vector: Option<&[f32]>,
) -> Result<Retrieval, rusqlite::Error> {
    match decision.action {
        Action::Counts => {
            let directory = identity::Directory::load(conn)?;
            let scopes = scopes_for(&directory, decision);
            Ok(Retrieval::Counts(executor::counts(
                conn, decision, &scopes, now_unix,
            )?))
        }
        Action::Senders => {
            let window_days = decision
                .since_days
                .unwrap_or(senders::rollup::DEFAULT_WINDOW_DAYS);
            Ok(Retrieval::Senders(senders::rollup::sender_rollup(
                conn,
                now_unix,
                window_days,
            )?))
        }
        Action::Facts => {
            let kind = decision.kind.as_deref().unwrap_or_default();
            let subject = decision.subject.as_deref().unwrap_or_default();
            let version = decision.version.unwrap_or(FactVersion::Current);
            Ok(Retrieval::Facts(facts::lookup_facts(
                conn, kind, subject, version,
            )?))
        }
        Action::Search => {
            let directory = identity::Directory::load(conn)?;
            let own = executor::own_addresses(conn)?;
            let mut scopes = scopes_for(&directory, decision);
            swap_misfiled_sent_sender(&mut scopes, decision.mailbox, &own);
            drop_redundant_own_scopes(&mut scopes, &directory, &own);
            let (outcome, order) = if decision.conversation {
                let (outcome, thread_shaped) = conversation_retrieval(
                    conn,
                    decision,
                    &directory,
                    &scopes,
                    now_unix,
                    query_vector,
                )?;
                (outcome, hit_order(false, thread_shaped))
            } else {
                let (outcome, listing) =
                    search_with_term_fallback(conn, decision, &scopes, now_unix, query_vector)?;
                (outcome, hit_order(listing, false))
            };
            Ok(Retrieval::Hits {
                hits: outcome.hits,
                total_matched: outcome.total_matched,
                directory,
                order,
            })
        }
        // ask_once answers "none" questions without retrieving.
        Action::None => Ok(Retrieval::Hits {
            hits: Vec::new(),
            total_matched: 0,
            directory: identity::Directory::from_rows(Vec::new(), Vec::new()),
            order: HitOrder::Newest,
        }),
    }
}

/// The full ask flow with every effect injected: store access, the router LLM call, the sender-list
/// selection/one-liner seams, the one remaining responder call, and event emission. Search, counts, and plain
/// sender-list decisions answer as typed forms rendered by code — no narration call; only the tool-less
/// answer_directly path and the narrowed sender-list verification produce model calls. Routing is honest: a
/// transport failure answers with the unavailability message, never retried; no usable tool call gets ONE
/// corrective retry, then the couldn't-decide message; a missing language tag gets the same single retry, and a
/// failed retry proceeds with the FIRST decision in English.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_once(
    question: &str,
    exec: &mut dyn FnMut(&RouterDecision) -> Result<Retrieval, String>,
    router: &mut dyn Router,
    responder: &mut dyn Responder,
    selector: &mut dyn picker::SectionSelector,
    oneliner: &mut dyn oneliner::OneLinerSelector,
    emit: &mut dyn FnMut(AskEvent),
    trace: &mut Option<RouterTrace>,
    form: &mut Option<AnswerForm>,
) -> Result<String, String> {
    // The routed language arrives only with a decision; until then the standing sentence is English.
    emit(AskEvent::Status {
        phase: AskPhase::SearchingMail,
        text: Some(fixed::phase_searching(Lang::En)),
    });
    let (decision, provenance, degraded) = match route_question(question, router) {
        RouteOutcome::Decided {
            decision,
            provenance,
            degraded,
        } => (decision, provenance, degraded),
        RouteOutcome::Unavailable => {
            *trace = Some(unrouted_trace("unavailable", ROUTE_UNAVAILABLE));
            deliver_form(bare_form(Outcome::Unavailable, Lang::En), emit, form);
            return Ok(fixed::unavailable(Lang::En));
        }
        RouteOutcome::Undecided => {
            *trace = Some(unrouted_trace("undecided", ROUTE_UNDECIDED));
            deliver_form(bare_form(Outcome::Undecided, Lang::En), emit, form);
            return Ok(fixed::undecided(Lang::En));
        }
    };
    let (decision, backstop) = apply_who_is_backstop(question, decision);
    let (decision, conversation_backstop) = apply_conversation_backstop(question, decision);
    let lang = decision.lang.unwrap_or(Lang::En);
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
        backstop: backstop || conversation_backstop,
        degraded,
        hit_count: None,
        picked: None,
        verified: None,
        filtered: None,
    });
    if decision.action == Action::None {
        emit(AskEvent::Status {
            phase: AskPhase::Generating,
            text: Some(fixed::phase_generating(lang)),
        });
        let messages = plain_messages(question);
        let answer = stream_answer(&messages.system, &messages.user, responder, emit)?;
        let mut direct = bare_form(Outcome::Answered, lang);
        direct.tool = Some("answer_directly".to_string());
        direct.plain_text = Some(answer.clone());
        deliver_form(direct, emit, form);
        return Ok(answer);
    }
    let retrieval = exec(&decision)?;
    if let (Some(trace), Retrieval::Hits { total_matched, .. }) = (trace.as_mut(), &retrieval) {
        trace.hit_count = Some(*total_matched);
    }
    if let (Some(trace), Retrieval::Senders(rollup)) = (trace.as_mut(), &retrieval) {
        trace.hit_count = Some(rollup.people.len());
    }
    match retrieval {
        Retrieval::Counts(c) => {
            let breakdown = CountBreakdown {
                total: c.total.max(0) as u64,
                unread: c.unread.max(0) as u64,
                sender: decision.sender.clone(),
                to: decision.to.clone(),
                since_days: decision.since_days,
                unread_only: decision.unread_only,
                mailbox: Some(mailbox_label(decision.mailbox).to_string()),
            };
            let answer = fixed::counts_sentence(
                lang,
                breakdown.total,
                breakdown.unread,
                decision.sender.as_deref(),
                decision.to.as_deref(),
                decision.since_days,
                decision.unread_only,
                Some(mailbox_label(decision.mailbox)),
            );
            let mut counted = bare_form(Outcome::Answered, lang);
            counted.tool = Some("count_mail".to_string());
            counted.counts = Some(breakdown);
            deliver_form(counted, emit, form);
            Ok(answer)
        }
        Retrieval::Facts(lookup) => {
            let Some(fact) = lookup.found else {
                let mut empty = bare_form(Outcome::NoMatch, lang);
                empty.tool = Some("lookup_facts".to_string());
                deliver_form(empty, emit, form);
                return Ok(fixed::no_match(lang));
            };
            let value_line = match fact.kind.as_str() {
                TYPED_KIND_DEADLINE => fact.value_date.as_deref().unwrap_or(&fact.value),
                _ => fact.value.as_str(),
            };
            let answer = match decision.version {
                Some(FactVersion::Previous) => fixed::facts_previous_sentence(lang, value_line),
                Some(FactVersion::Current) | None => fixed::facts_sentence(lang, value_line),
            };
            let mut answered = bare_form(Outcome::Answered, lang);
            answered.tool = Some("lookup_facts".to_string());
            answered.value = Some(facts_form_value(&fact));
            let mut note = match decision.version {
                Some(FactVersion::Previous) => fixed::facts_previous_note(
                    lang,
                    &fact.kind,
                    fact.source_subject.as_deref(),
                    fact.source_date_unix_s,
                ),
                Some(FactVersion::Current) | None => fixed::facts_note(
                    lang,
                    &fact.kind,
                    fact.source_subject.as_deref(),
                    fact.source_date_unix_s,
                ),
            };
            // The serve stays — rejections never serve — but the note
            // tells the truth about the newer dismissed value.
            if lookup.newer_rejected {
                note.push_str(" — ");
                note.push_str(fixed::rejected_newer_note(lang));
            }
            answered.notes = vec![NoteLine {
                row_index: 0,
                text: note,
            }];
            deliver_form(answered, emit, form);
            Ok(answer)
        }
        Retrieval::Senders(rollup) => Ok(sender_list_outcome(
            rollup,
            &decision.terms,
            lang,
            decision
                .since_days
                .unwrap_or(senders::rollup::DEFAULT_WINDOW_DAYS),
            selector,
            oneliner,
            emit,
            form,
            trace,
        )),
        // A question about a person that retrieved nothing is answered
        // by code — the literal refusal, no model call to confabulate.
        Retrieval::Hits { hits, .. } if hits.is_empty() => {
            let answer = match person_named(&decision) {
                Some(name) => fixed::person_refusal(lang, name),
                None => fixed::no_match(lang),
            };
            let mut empty = bare_form(Outcome::NoMatch, lang);
            empty.tool = Some("search_mail".to_string());
            deliver_form(empty, emit, form);
            Ok(answer)
        }
        Retrieval::Hits {
            hits,
            directory,
            order,
            ..
        } => {
            let rows = form_rows(&hits, order, &directory);
            let answer = fixed::search_rows(lang, &rows);
            let mut found = bare_form(Outcome::Answered, lang);
            found.tool = Some("search_mail".to_string());
            found.rows = rows;
            deliver_form(found, emit, form);
            Ok(answer)
        }
    }
}

/// The typed slot a resolved fact fills, straight from stored values: a deadline's ISO date, an
/// amount's parsed canonical number, promise/status as the stored text. A missing or
/// off-contract typed value degrades to the sanitized stored text — a hit never ships an empty
/// value, and a date slot never carries a string the envelope contract would refuse.
fn facts_form_value(fact: &ResolvedFact) -> FormValue {
    match fact.kind.as_str() {
        TYPED_KIND_DEADLINE => match fact.value_date.as_deref() {
            Some(date) if NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() => {
                FormValue::date(date)
            }
            _ => FormValue::text(&fixed::sanitize_line(&fact.value)),
        },
        TYPED_KIND_AMOUNT => fact
            .value_number
            .as_deref()
            .and_then(|number| number.parse::<f64>().ok())
            .map(FormValue::number)
            .unwrap_or_else(|| FormValue::text(&fixed::sanitize_line(&fact.value))),
        _ => FormValue::text(&fixed::sanitize_line(&fact.value)),
    }
}

/// A form with no payload: the terminal and refusal shape shared by
/// every outcome that carries neither rows, counts, nor prose.
pub(crate) fn bare_form(outcome: Outcome, lang: Lang) -> AnswerForm {
    AnswerForm {
        outcome,
        lang,
        tool: None,
        rows: Vec::new(),
        counts: None,
        plain_text: None,
        notes: Vec::new(),
        dropped_rows: 0,
        value: None,
    }
}

/// Deliver the sender-list answer for a decided `list_senders` call: without terms the answer is deterministic
/// — a people-count lead, every person row, the automated-mail sentence, zero model calls; with terms the
/// picker selects and the one-liner verifies. The two honest picker terminals answer with their fixed sentences
/// and never fake rows; `window_days` is the window actually used.
#[allow(clippy::too_many_arguments)]
fn sender_list_outcome(
    rollup: senders::rollup::SenderRollup,
    terms: &[String],
    lang: Lang,
    window_days: u32,
    selector: &mut dyn picker::SectionSelector,
    oneliner: &mut dyn oneliner::OneLinerSelector,
    emit: &mut dyn FnMut(AskEvent),
    form: &mut Option<AnswerForm>,
    trace: &mut Option<RouterTrace>,
) -> String {
    if terms.is_empty() {
        let rows = sender_list::person_rows(&rollup);
        let automated = fixed::automated_counts_line(lang, &rollup.automated);
        if rows.is_empty() {
            // Zero people is the no-match sentence shape: a people-count lead would promise rows
            // that never come.
            let mut answer = fixed::sender_no_match(lang);
            let mut plain = None;
            if let Some(automated) = automated.as_deref() {
                answer.push('\n');
                answer.push_str(automated);
                plain = Some(answer.clone());
            }
            let mut no_people = bare_form(
                if automated.is_some() {
                    Outcome::Answered
                } else {
                    Outcome::NoMatch
                },
                lang,
            );
            no_people.tool = Some("list_senders".to_string());
            no_people.plain_text = plain;
            deliver_form(no_people, emit, form);
            return answer;
        }
        let lead = fixed::people_count_lead(lang, rows.len() as u64, window_days);
        let bridge = fixed::sender_list_bridge(lang, &rows, &[], automated.as_deref());
        let answer = format!("{lead}\n{bridge}");
        let mut answered = bare_form(Outcome::Answered, lang);
        answered.tool = Some("list_senders".to_string());
        answered.rows = rows;
        // The GUI replaces the bridge text with the form, so the
        // lead sentence rides plain_text to stay visible there.
        let mut plain = lead;
        if let Some(automated) = automated.as_deref() {
            plain.push('\n');
            plain.push_str(automated);
        }
        answered.plain_text = Some(plain);
        deliver_form(answered, emit, form);
        return answer;
    }
    let criterion = terms
        .iter()
        .map(|term| fixed::sanitize_line(term))
        .collect::<Vec<_>>()
        .join(" ");
    match sender_list::narrowed(&rollup, &criterion, lang, selector, oneliner) {
        sender_list::Narrowed::Unavailable => {
            let mut unavailable = bare_form(Outcome::Unavailable, lang);
            unavailable.tool = Some("list_senders".to_string());
            deliver_form(unavailable, emit, form);
            fixed::unavailable(lang)
        }
        sender_list::Narrowed::Unusable => {
            let mut undecided = bare_form(Outcome::Undecided, lang);
            undecided.tool = Some("list_senders".to_string());
            deliver_form(undecided, emit, form);
            fixed::undecided(lang)
        }
        sender_list::Narrowed::NoMatch {
            dropped_rows,
            picked,
            filtered,
        } => {
            record_sender_verification(trace, picked, 0, filtered);
            let mut empty = bare_form(Outcome::NoMatch, lang);
            empty.tool = Some("list_senders".to_string());
            empty.dropped_rows = dropped_rows;
            let mut answer = fixed::narrowed_sender_no_match(lang);
            if dropped_rows > 0 {
                answer.push('\n');
                answer.push_str(&fixed::dropped_entries_note(lang, dropped_rows));
            }
            deliver_form(empty, emit, form);
            answer
        }
        sender_list::Narrowed::Answer {
            rows,
            notes,
            dropped_rows,
            picked,
            filtered,
        } => {
            record_sender_verification(trace, picked, rows.len() as u32, filtered);
            let mut answer = fixed::sender_list_bridge(lang, &rows, &notes, None);
            answer.push('\n');
            answer.push_str(&fixed::sender_window_note(lang, window_days));
            if dropped_rows > 0 {
                answer.push('\n');
                answer.push_str(&fixed::dropped_entries_note(lang, dropped_rows));
            }
            if filtered > 0 {
                answer.push('\n');
                answer.push_str(&fixed::filtered_picks_note(lang, filtered));
            }
            let mut answered = bare_form(Outcome::Answered, lang);
            answered.tool = Some("list_senders".to_string());
            answered.rows = rows;
            answered.notes = notes;
            answered.dropped_rows = dropped_rows;
            // The GUI replaces the bridge text with the form, so the window line rides
            // plain_text to stay visible there.
            let mut plain = fixed::sender_window_note(lang, window_days);
            if filtered > 0 {
                plain.push('\n');
                plain.push_str(&fixed::filtered_picks_note(lang, filtered));
            }
            answered.plain_text = Some(plain);
            deliver_form(answered, emit, form);
            answer
        }
    }
}

/// Stamp the narrowed path's verification counts onto the trace; every other path leaves them absent.
fn record_sender_verification(
    trace: &mut Option<RouterTrace>,
    picked: u32,
    verified: u32,
    filtered: u32,
) {
    if let Some(trace) = trace.as_mut() {
        trace.picked = Some(picked);
        trace.verified = Some(verified);
        trace.filtered = Some(filtered);
    }
}

/// Hand the finished form to both consumers: the event channel (GUI) and the envelope slot
/// (headless). An invalid typed value never crosses this boundary — it would serialize a NaN/inf
/// payload as JSON null. Current producers cannot build one, but the contract is enforced here
/// rather than trusted; the kind is named for diagnosis, the payload never is.
pub(crate) fn deliver_form(
    form: AnswerForm,
    emit: &mut dyn FnMut(AskEvent),
    out: &mut Option<AnswerForm>,
) {
    let mut form = form;
    if form.value.as_ref().is_some_and(|value| !value.is_valid()) {
        eprintln!(
            "ask: answer form carried an invalid typed value (kind {:?}); dropped",
            form.value.as_ref().map(|value| value.kind)
        );
        form.value = None;
    }
    emit(AskEvent::Form { form: form.clone() });
    *out = Some(form);
}

pub(crate) fn outcome_label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Answered => "answered",
        Outcome::NoTool => "no_tool",
        Outcome::NoMatch => "no_match",
        Outcome::Undecided => "undecided",
        Outcome::Unavailable => "unavailable",
    }
}

/// Hits as form rows under the retrieval shape's cap: a conversation keeps its newest tail
/// (still presented oldest-first). Row text fields are sanitized here so every consumer inherits
/// clean one-line values.
fn form_rows(hits: &[SearchHit], order: HitOrder, directory: &identity::Directory) -> Vec<FormRow> {
    let max = match order {
        HitOrder::Listing => LISTING_HIT_LIMIT as usize,
        _ => HIT_LIMIT as usize,
    };
    let selected: Vec<&SearchHit> = match order {
        HitOrder::Conversation if hits.len() > max => hits.iter().skip(hits.len() - max).collect(),
        _ => hits.iter().take(max).collect(),
    };
    selected
        .into_iter()
        .map(|hit| FormRow {
            kind: RowKind::Message,
            subject: hit.subject.as_deref().map(fixed::sanitize_line),
            sender_display: Some(fixed::sanitize_line(&sender_display(hit, directory))),
            sender_address: hit.sender.as_deref().map(fixed::sanitize_line),
            date_unix_s: hit.date_received,
            message_count: None,
            group: None,
        })
        .collect()
}

/// Who sent a hit, for display: the directory's fact-extracted name first, the stored
/// sender_name second, the bare address last.
fn sender_display(hit: &SearchHit, directory: &identity::Directory) -> String {
    if let Some(name) = hit
        .sender
        .as_deref()
        .and_then(|address| directory.display_name(address))
    {
        return name.to_string();
    }
    hit.sender_display
        .clone()
        .or_else(|| hit.sender.clone())
        .unwrap_or_default()
}

/// The router's sender takes precedence over to; reference words ("me", "us", "you") name no one.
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
    use crate::ask::facts::FactsLookup;
    use crate::ask::form;
    use crate::ask::router::{missing_lang_instruction, router_prompt};
    use crate::ask::router_call::{ROUTE_MODEL, ROUTE_RETRIED};
    use crate::ask::test_support::{tool_reply, unused_responder, FakeResponder, FakeRouter};
    use crate::ask::ERR_ASK_CANCELLED;
    use crate::mlx::complete::CompletionOutcome;

    fn reply(content: &str) -> CompletionOutcome {
        CompletionOutcome {
            content: content.to_string(),
            finish_reason: None,
            tool_calls: None,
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
            sender_display: None,
        }
    }

    fn searching_event() -> AskEvent {
        AskEvent::Status {
            phase: AskPhase::SearchingMail,
            text: Some("Looking through what I know…".to_string()),
        }
    }

    fn generating_event() -> AskEvent {
        AskEvent::Status {
            phase: AskPhase::Generating,
            text: Some("Generating…".to_string()),
        }
    }

    /// Scripted seam fake for the picker: pops one reply per call; an empty script errors
    /// shape-only, so a test that never narrows fails loudly if the seam fires.
    struct FakeSectionSelector {
        replies: Vec<Result<CompletionOutcome, String>>,
        calls: usize,
        prompts: Vec<String>,
    }

    impl FakeSectionSelector {
        fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
            Self {
                replies,
                calls: 0,
                prompts: Vec::new(),
            }
        }
    }

    impl picker::SectionSelector for FakeSectionSelector {
        fn select(
            &mut self,
            prompt: &str,
            corrective_for: Option<(&CompletionOutcome, &'static str)>,
        ) -> Result<CompletionOutcome, String> {
            self.calls += 1;
            self.prompts.push(prompt.to_string());
            if self.replies.is_empty() {
                return Err(format!(
                    "no scripted selection replies left: call #{} corrective={}",
                    self.calls,
                    corrective_for.is_some()
                ));
            }
            self.replies.remove(0)
        }
    }

    /// Scripted seam fake for the one-liner: pops one reply per call,
    /// recording every digest it was asked to verify.
    struct FakeOneLinerSelector {
        replies: Vec<Result<CompletionOutcome, String>>,
        calls: usize,
        digests: Vec<String>,
    }

    impl FakeOneLinerSelector {
        fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
            Self {
                replies,
                calls: 0,
                digests: Vec::new(),
            }
        }
    }

    impl oneliner::OneLinerSelector for FakeOneLinerSelector {
        fn describe(
            &mut self,
            _system: &str,
            user: &str,
            _corrective_for: Option<(&CompletionOutcome, &'static str)>,
        ) -> Result<CompletionOutcome, String> {
            self.calls += 1;
            self.digests.push(user.to_string());
            if self.replies.is_empty() {
                return Err(format!(
                    "no scripted one-liner replies left: call #{}",
                    self.calls
                ));
            }
            self.replies.remove(0)
        }
    }

    #[test]
    fn counts_question_answers_without_responder() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "how many unread this week?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true,"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        assert!(!responder.called);
        assert_eq!(
            form,
            Some(AnswerForm {
                outcome: Outcome::Answered,
                lang: Lang::En,
                tool: Some("count_mail".to_string()),
                rows: Vec::new(),
                counts: Some(CountBreakdown {
                    total: 40,
                    unread: 12,
                    sender: None,
                    to: None,
                    since_days: Some(7),
                    unread_only: true,
                    mailbox: Some("any".to_string()),
                }),
                plain_text: None,
                notes: Vec::new(),
                dropped_rows: 0,
                value: None,
            })
        );
        assert_eq!(
            events,
            vec![
                searching_event(),
                AskEvent::Form {
                    form: form.clone().unwrap()
                }
            ]
        );
    }

    /// The counts form carries the raw scope the count ran under —
    /// the renderer restates the scope, not just the numbers.
    #[test]
    fn counts_form_carries_scope_fields() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "how many unread from Alice this month?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "count_mail",
                r#"{"sender":"Alice","since_days":30,"unread_only":true,"mailbox":"inbox","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("count_mail"));
        let counts = form.counts.unwrap();
        assert_eq!(counts.sender.as_deref(), Some("Alice"));
        assert_eq!(counts.to, None);
        assert_eq!(counts.since_days, Some(30));
        assert!(counts.unread_only);
        assert_eq!(counts.mailbox.as_deref(), Some("inbox"));
        assert_eq!(
            result,
            "From Alice: 12 unread of 40 messages in your inbox. (last 30 days)"
        );
    }

    /// The facts answer fills the typed slot by code and never calls the responder: the value is stored data.
    #[test]
    fn facts_question_fills_the_value_without_responder() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the deadline for the fascia project?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "deadline".to_string(),
                        value_date: Some("2026-11-15".to_string()),
                        value_number: None,
                        value: "November 15".to_string(),
                        source_subject: Some("Entrance fascia project".to_string()),
                        source_date_unix_s: Some(1_740_000_000),
                    }),
                    grain: facts::Grain::Conversation,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"deadline","subject":"fascia project","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "From the fact layer: 2026-11-15.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("lookup_facts"));
        assert_eq!(form.value, Some(FormValue::date("2026-11-15")));
        assert_eq!(form.rows, Vec::new());
        assert_eq!(form.notes.len(), 1);
        assert_eq!(
            form.notes[0].text,
            "Deadline — Entrance fascia project (2025-02-19)"
        );
    }

    /// An amount fills the number slot from the parsed canonical
    /// decimal; the sentence line stays the stored value text.
    #[test]
    fn facts_amount_fills_a_number_value() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "combien coûte la façade ?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "amount".to_string(),
                        value_date: None,
                        value_number: Some("1450.00".to_string()),
                        value: "USD 1,450.00".to_string(),
                        source_subject: None,
                        source_date_unix_s: None,
                    }),
                    grain: facts::Grain::Matter,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"amount","subject":"la façade","lang":"fr"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "D'après la couche de faits : USD 1,450.00.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.value, Some(FormValue::number(1450.0)));
        assert_eq!(form.notes[0].text, "Montant");
    }

    /// A lookup miss is the plain no-match sentence over a bare form
    /// — no responder call, no mail-search fallback.
    #[test]
    fn facts_miss_answers_the_no_match_sentence_without_responder() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the status of the roof?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: None,
                    grain: facts::Grain::Matter,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"status","subject":"the roof","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "I don't have anything on that.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.tool.as_deref(), Some("lookup_facts"));
        assert_eq!(form.value, None);
        assert_eq!(form.notes, Vec::new());
    }

    /// A deadline whose stored value_date is not an ISO date never ships in the typed date slot:
    /// the slot falls back to the sanitized stored text.
    #[test]
    fn facts_deadline_non_iso_date_falls_back_to_sanitized_text() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the deadline?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "deadline".to_string(),
                        value_date: Some("Nov 15".to_string()),
                        value_number: None,
                        value: "due\nNovember 15".to_string(),
                        source_subject: None,
                        source_date_unix_s: None,
                    }),
                    grain: facts::Grain::Person,
                    newer_rejected: false,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"deadline","subject":"x","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "From the fact layer: Nov 15.");
        let form = form.unwrap();
        assert_eq!(form.value, Some(FormValue::text("due November 15")));
    }

    /// A newer user-rejected row never changes the served value, but the note says a newer value was dismissed.
    #[test]
    fn newer_rejection_annotates_the_fact_note() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what is the status?",
            &mut |_| {
                Ok(Retrieval::Facts(FactsLookup {
                    found: Some(ResolvedFact {
                        kind: "status".to_string(),
                        value_date: None,
                        value_number: None,
                        value: "on track".to_string(),
                        source_subject: Some("Quarterly report".to_string()),
                        source_date_unix_s: Some(1_740_000_500),
                    }),
                    grain: facts::Grain::Person,
                    newer_rejected: true,
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "lookup_facts",
                r#"{"kind":"status","subject":"x","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "From the fact layer: on track.");
        let form = form.unwrap();
        assert_eq!(form.value, Some(FormValue::text("on track")));
        assert_eq!(form.notes.len(), 1);
        assert_eq!(
            form.notes[0].text,
            "Status — Quarterly report (2025-02-19) — a newer value on file was dismissed as wrong"
        );
    }

    /// A usable decision missing its language tag gets the same one corrective retry, under an
    /// instruction naming the missing parameter; the retried call's language is the one that
    /// renders.
    #[test]
    fn langless_decision_gets_one_corrective_retry_and_uses_the_retried_lang() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let mut router = FakeRouter::new(vec![
            Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true}"#,
            )),
            Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true,"lang":"fr"}"#,
            )),
        ]);
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(router.calls, 2, "exactly one corrective retry");
        assert_eq!(router.corrective_instructions.len(), 1);
        assert_eq!(
            router.corrective_instructions[0],
            crate::ask::router::missing_lang_instruction()
        );
        assert_eq!(form.unwrap().lang, Lang::Fr);
        assert_eq!(
            result,
            "12 non lus sur 40 messages dans votre messagerie indexée. (7 derniers jours)"
        );
        assert_eq!(trace.unwrap().provenance, ROUTE_RETRIED);
    }

    /// Language missing on BOTH attempts is not an undecided: the decision is otherwise usable,
    /// so the honest degradation is the English default.
    #[test]
    fn langless_decision_on_a_french_question_renders_english() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![
                Ok(tool_reply(
                    "count_mail",
                    r#"{"since_days":7,"unread_only":true}"#,
                )),
                Ok(tool_reply(
                    "count_mail",
                    r#"{"since_days":7,"unread_only":true}"#,
                )),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(form.as_ref().unwrap().outcome, Outcome::Answered);
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert_eq!(trace.action, "counts");
    }

    /// The first-decision floor: a missing-lang retry that returns an UNUSABLE call proceeds
    /// with the first decision in English.
    #[test]
    fn missing_lang_retry_returning_unusable_proceeds_with_the_first_decision() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let mut router = FakeRouter::new(vec![
            Ok(tool_reply(
                "count_mail",
                r#"{"since_days":7,"unread_only":true}"#,
            )),
            Ok(reply("no tool this time, sorry")),
        ]);
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(router.calls, 2, "the retry ran");
        assert_eq!(
            router.corrective_instructions[0],
            missing_lang_instruction()
        );
        assert_eq!(form.as_ref().unwrap().outcome, Outcome::Answered);
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert_eq!(trace.action, "counts");
    }

    /// The floor also covers a missing-lang retry that dies at the transport: the first decision
    /// answers in English, never the unavailability terminal.
    #[test]
    fn missing_lang_retry_transport_error_proceeds_with_the_first_decision() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "Combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Counts(executor::CountsSummary {
                    total: 40,
                    unread: 12,
                }))
            },
            &mut FakeRouter::new(vec![
                Ok(tool_reply(
                    "count_mail",
                    r#"{"since_days":7,"unread_only":true}"#,
                )),
                Err("completion request failed".to_string()),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(form.as_ref().unwrap().outcome, Outcome::Answered);
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            result,
            "12 unread of 40 messages in your indexed mail. (last 7 days)"
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert_eq!(trace.action, "counts");
    }

    /// The floor belongs to the missing-lang class alone: an UNUSABLE
    /// first reply whose retry is also unusable stays Undecided.
    #[test]
    fn unusable_first_reply_with_unusable_retry_stays_undecided() {
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![
                Ok(tool_reply("delete_mail", r#"{"everything":true}"#)),
                Ok(tool_reply("purge_mail", r#"{"everything":true}"#)),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        assert_eq!(form.unwrap().outcome, Outcome::Undecided);
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_UNDECIDED);
    }

    #[test]
    fn grounded_search_answers_with_typed_form_rows() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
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
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["contract"],"sender":"sarah","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
        )
        .unwrap();
        // No narration: the answer is the bridge rendering of the
        // typed rows, sender display falling back to bare addresses.
        assert_eq!(
            result,
            "sarah@x.test — Contract (2025-02-19)\nme@x.test — Re: Contract (2025-02-19)"
        );
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert_eq!(
            form.rows,
            vec![
                FormRow {
                    kind: RowKind::Message,
                    subject: Some("Contract".to_string()),
                    sender_display: Some("sarah@x.test".to_string()),
                    sender_address: Some("sarah@x.test".to_string()),
                    date_unix_s: Some(1_740_000_000),
                    message_count: None,
                    group: None,
                },
                FormRow {
                    kind: RowKind::Message,
                    subject: Some("Re: Contract".to_string()),
                    sender_display: Some("me@x.test".to_string()),
                    sender_address: Some("me@x.test".to_string()),
                    date_unix_s: Some(1_740_008_600),
                    message_count: None,
                    group: None,
                },
            ]
        );
        assert_eq!(form.counts, None);
        assert_eq!(form.plain_text, None);
        assert_eq!(
            events,
            vec![searching_event(), AskEvent::Form { form: form.clone() }]
        );
    }

    /// The listing cap is sixteen sender-diverse slots, not the eight of a scoped search.
    #[test]
    fn listing_rows_cap_at_sixteen() {
        let hits: Vec<SearchHit> = (0..20)
            .map(|i| {
                hit(
                    &format!("L{i}"),
                    Some(&format!("s{i}@x.test")),
                    1_740_000_000 + i,
                    "Listing",
                    None,
                    false,
                )
            })
            .collect();
        let rows = form_rows(
            &hits,
            HitOrder::Listing,
            &crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
        );
        assert_eq!(rows.len(), 16, "the listing cap is LISTING_HIT_LIMIT");
        assert_eq!(
            rows.first().and_then(|r| r.sender_address.as_deref()),
            Some("s0@x.test"),
            "the first sixteen slots are kept in order"
        );
    }

    /// A conversation over the cap keeps its newest tail — the LAST eight hits, still presented oldest-first.
    #[test]
    fn conversation_rows_keep_the_newest_tail_chronological() {
        let hits: Vec<SearchHit> = (0..20)
            .map(|i| {
                hit(
                    &format!("C{i}"),
                    Some("peer@x.test"),
                    1_740_000_000 + i,
                    &format!("Turn {i}"),
                    None,
                    false,
                )
            })
            .collect();
        let rows = form_rows(
            &hits,
            HitOrder::Conversation,
            &crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
        );
        assert_eq!(rows.len(), 8, "a conversation caps at HIT_LIMIT");
        let subjects: Vec<String> = rows.iter().filter_map(|r| r.subject.clone()).collect();
        assert_eq!(
            subjects,
            (12..20).map(|i| format!("Turn {i}")).collect::<Vec<_>>(),
            "the newest tail is kept, oldest-first"
        );
    }

    /// Row text is sanitized at construction: newlines and control characters folded, so no
    /// later consumer can inherit a forged second line.
    #[test]
    fn form_rows_sanitize_row_text_at_construction() {
        let mut hostile = hit(
            "1",
            Some("a@x.test\nX-Mailer: evil"),
            1_740_000_000,
            "line one\nline two\ttabbed",
            None,
            false,
        );
        hostile.sender_display = Some("Display\nName".to_string());
        let rows = form_rows(
            &[hostile],
            HitOrder::Newest,
            &crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
        );
        assert_eq!(rows[0].subject.as_deref(), Some("line one line two tabbed"));
        assert_eq!(rows[0].sender_display.as_deref(), Some("Display Name"));
        assert_eq!(
            rows[0].sender_address.as_deref(),
            Some("a@x.test X-Mailer: evil")
        );
    }

    /// The unrouted surfaces are English regardless of question accents: no decision exists to
    /// carry a language.
    #[test]
    fn french_question_gets_english_pre_route_status_and_terminals() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Err("completion request failed".to_string())]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        assert_eq!(form.unwrap().lang, Lang::En);
        assert_eq!(
            events.first(),
            Some(&AskEvent::Status {
                phase: AskPhase::SearchingMail,
                text: Some(fixed::phase_searching(Lang::En))
            })
        );

        let mut form = None;
        let result = ask_once(
            "combien de messages ai-je reçus ?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![
                Ok(reply("je préfère répondre directement.")),
                Ok(reply("toujours pas d'outil.")),
            ]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        assert_eq!(form.unwrap().lang, Lang::En);
    }

    /// Row sender display prefers the directory's fact-extracted name,
    /// then the message's stored sender_name, then the bare address.
    #[test]
    fn search_rows_carry_sender_display_with_directory_precedence() {
        let directory = crate::ask::identity::Directory::from_rows(
            vec![("b@example.test".to_string(), "Rollo Dupont".to_string())],
            Vec::new(),
        );
        let mut with_column = hit(
            "1",
            Some("b@example.test"),
            1_740_000_000,
            "Quarterly",
            None,
            false,
        );
        with_column.sender_display = Some("Mirror Column Name".to_string());
        let mut unknown_with_column = hit(
            "2",
            Some("org@example.test"),
            1_740_000_000,
            "Receipt",
            None,
            false,
        );
        unknown_with_column.sender_display = Some("Northlight Studio".to_string());
        let bare = hit(
            "3",
            Some("who@example.test"),
            1_740_000_000,
            "Hello",
            None,
            false,
        );
        let rows = form_rows(
            &[with_column, unknown_with_column, bare],
            HitOrder::Newest,
            &directory,
        );
        let displays: Vec<&str> = rows
            .iter()
            .map(|row| row.sender_display.as_deref().unwrap())
            .collect();
        assert_eq!(
            displays,
            vec!["Rollo Dupont", "Northlight Studio", "who@example.test"]
        );
    }

    /// A cancellation surfaced by the stream loop propagates out of ask_once as the fixed
    /// cancelled error, unchanged and formless.
    struct CancelledResponder;
    impl Responder for CancelledResponder {
        fn respond(
            &mut self,
            _system: &str,
            _user: &str,
            _on_delta: &mut dyn FnMut(&str),
        ) -> Result<String, String> {
            Err(ERR_ASK_CANCELLED.to_string())
        }
    }

    #[test]
    fn a_mid_stream_cancellation_propagates_unchanged_and_formless() {
        let mut form = None;
        let result = ask_once(
            "tell me a joke",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut CancelledResponder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        );
        assert_eq!(result.unwrap_err(), ERR_ASK_CANCELLED);
        assert!(form.is_none());
    }

    #[test]
    fn empty_retrieval_returns_canned_reply_without_responder() {
        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "anything about ninjas?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["ninjas"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "I don't have anything on that.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert!(form.rows.is_empty());
        assert_eq!(
            events,
            vec![searching_event(), AskEvent::Form { form: form.clone() }]
        );
    }

    #[test]
    fn person_named_skips_reference_words() {
        // The router filed the literal word "me" as sender: the person the question is about is
        // Rollo, and the refusal must never read as talking to the user.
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

    /// An import-written store with the user's own sent address and
    /// the Rollo Dupont contact fact, for execute() integration.
    fn imported_store(tag: &str) -> (rusqlite::Connection, std::path::PathBuf) {
        let dir = crate::store::testutil::scratch(tag);
        let db = dir.join("anymatter.db");
        {
            let store = crate::store::Store::new(db.clone());
            store.ensure_open(1_000).unwrap();
            let sent = b"From b@example.test Wed Feb 19 23:05:00 2025\n\
                 From: b@example.test\n\
                 To: me@x.test, rollo@example.test\n\
                 Subject: sent note\n\
                 Date: Wed, 19 Feb 2025 23:05:00 +0000\n\
                 Message-ID: <sent-note@x.test>\n\
                 \n\
                 Sent body words.\n";
            crate::import::import_mbox_bytes(
                &store,
                sent,
                "Sent",
                crate::import::MailboxKind::Sent,
            )
            .unwrap();
            let inbox = b"From a@example.test Wed Feb 19 21:25:00 2025\n\
                 From: a@example.test\n\
                 To: me@x.test\n\
                 Subject: inbox note\n\
                 Date: Wed, 19 Feb 2025 21:25:00 +0000\n\
                 Message-ID: <inbox-note@x.test>\n\
                 \n\
                 Inbox body words.\n";
            crate::import::import_mbox_bytes(
                &store,
                inbox,
                "Inbox",
                crate::import::MailboxKind::Archive,
            )
            .unwrap();
        }
        let conn = crate::store::schema::open(&db).unwrap();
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
        (conn, dir)
    }

    /// imported_store plus an archive message whose sender is known
    /// only by its display name — the org-sender shape.
    fn org_store(tag: &str) -> (rusqlite::Connection, std::path::PathBuf) {
        let dir = crate::store::testutil::scratch(tag);
        let db = dir.join("anymatter.db");
        {
            let store = crate::store::Store::new(db.clone());
            store.ensure_open(1_000).unwrap();
            let sent = b"From b@example.test Wed Feb 19 23:05:00 2025\n\
                 From: b@example.test\n\
                 To: me@x.test\n\
                 Subject: sent note\n\
                 Date: Wed, 19 Feb 2025 23:05:00 +0000\n\
                 Message-ID: <sent-note@x.test>\n\
                 \n\
                 Sent body words.\n";
            crate::import::import_mbox_bytes(
                &store,
                sent,
                "Sent",
                crate::import::MailboxKind::Sent,
            )
            .unwrap();
            let org = b"From info@northlightstudio.example Wed Feb 19 23:20:00 2025\n\
                 From: Northlight Studio <info@northlightstudio.example>\n\
                 To: me@x.test\n\
                 Subject: Brand asset delivery\n\
                 Date: Wed, 19 Feb 2025 23:20:00 +0000\n\
                 Message-ID: <brand-asset@northlightstudio.example>\n\
                 \n\
                 Brand body words.\n";
            crate::import::import_mbox_bytes(
                &store,
                org,
                "Northlight",
                crate::import::MailboxKind::Archive,
            )
            .unwrap();
        }
        let conn = crate::store::schema::open(&db).unwrap();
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
        (conn, dir)
    }

    #[test]
    fn fabricated_addresses_relax_to_the_bare_name() {
        let (conn, dir) = imported_store("ask-defab");
        // The router doubled the name into a domain; the term ladder
        // alone cannot rescue it, the defabrication rung can.
        let decision = RouterDecision {
            action: Action::Search,
            terms: vec!["content".to_string()],
            to: Some("example@example.com".to_string()),
            ..Default::default()
        };
        let retrieval = execute(&conn, &decision, 1_740_086_900, None).unwrap();
        let Retrieval::Hits { hits, .. } = retrieval else {
            panic!("expected hits");
        };
        assert!(
            !hits.is_empty(),
            "the defabricated local part matches the imported recipient"
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_person_with_zero_hits_gets_deterministic_refusal() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who is Zorblax?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Zorblax","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        // The literal refusal sentence, straight from code — the
        // model is never asked, so it cannot confabulate.
        assert_eq!(result, "I don't have any messages with Zorblax.");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.lang, Lang::En);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert!(form.rows.is_empty());
    }

    /// The same refusal in French: the router's lang hint picks the fixed sentence's language.
    #[test]
    fn zero_hits_person_refusal_renders_in_the_questions_language() {
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "qui est Zorblax ?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Zorblax","lang":"fr"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "Je n'ai aucun message avec Zorblax.");
        assert_eq!(form.unwrap().lang, Lang::Fr);
    }

    #[test]
    fn who_is_trap_routes_to_the_person_refusal() {
        // A who-is question filed as a "none" decision naming nobody: the backstop rescopes to
        // the named person, and zero hits produce the literal refusal instead of an ungrounded
        // answer.
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "Who is Jean Perron, mentioned in the newsletter?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "I don't have any messages with Jean Perron.");
        assert!(!responder.called);
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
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
    fn who_is_with_mail_answers_from_rows() {
        // The named person HAS mail: the same who-is routing answers
        // from their messages' typed rows, not the refusal.
        let mut responder = unused_responder();
        let mut form = None;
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
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "sarah@x.test — Onboarding (2025-02-19)");
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.rows.len(), 1);
        assert_eq!(form.rows[0].subject.as_deref(), Some("Onboarding"));
    }

    /// A who-is about an organization known only by its sender display name: the sender scope
    /// reaches sender_name and the row's display carries the stored name.
    #[test]
    fn who_is_org_known_only_by_sender_name_answers_from_rows() {
        let (conn, dir) = org_store("ask-whois-org-name");
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "Who is Northlight Studio?",
            &mut |decision: &RouterDecision| {
                execute(&conn, decision, 1_740_086_900, None).map_err(|e| e.to_string())
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"sender":"Northlight Studio","lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.rows.len(), 1);
        // The directory has no fact for this address, so the row's
        // display falls to the row's stored sender_name.
        assert_eq!(
            form.rows[0].sender_display.as_deref(),
            Some("Northlight Studio")
        );
        assert_eq!(
            form.rows[0].subject.as_deref(),
            Some("Brand asset delivery")
        );
        assert!(result.contains("Northlight Studio — Brand asset delivery"));
        assert!(!responder.called);
        drop(conn);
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
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut form = None;
        let result = ask_once(
            "who are you?",
            &mut |_| {
                exec_called = true;
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply("answer_directly", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "I am your local mail assistant.");
        assert!(!exec_called);
        assert!(responder.system.starts_with("You are AnyMatter"));
        assert!(responder.system.contains("never deny it"));
        assert!(!responder.user.contains("RETRIEVED_MAIL"));
        assert_eq!(responder.user, "who are you?");
        // The direct answer rides the form as plain text.
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("answer_directly"));
        assert_eq!(
            form.plain_text.as_deref(),
            Some("I am your local mail assistant.")
        );
        assert!(form.rows.is_empty());
        assert_eq!(form.counts, None);
        assert_eq!(
            events,
            vec![
                searching_event(),
                generating_event(),
                AskEvent::Form { form }
            ]
        );
    }

    #[test]
    fn prose_reply_gets_one_corrective_retry_then_decides() {
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(reply("Sure! I would rather just answer in prose.")),
            Ok(tool_reply("search_mail", r#"{"terms":["quarterly"]}"#)),
        ]);
        let mut form = None;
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
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "b@x.test — Quarterly report (2025-02-19)");
        assert!(!responder.called);
        assert_eq!(form.unwrap().outcome, Outcome::Answered);
        assert_eq!(router.calls, 2, "exactly one corrective retry");
        assert_eq!(router.retry_prompts.len(), 1);
        // The retry reuses the original question prompt verbatim.
        assert_eq!(
            router.retry_prompts[0],
            router_prompt("quarterly numbers overview")
        );
        let decision = captured_decision.unwrap();
        assert_eq!(decision.terms, vec!["quarterly".to_string()]);
        assert_eq!(decision.action, Action::Search);
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
        assert!(!trace.degraded);
        assert_eq!(trace.hit_count, Some(1));
    }

    #[test]
    fn double_failure_answers_undecided_after_exactly_one_retry() {
        let mut trace = None;
        let mut exec_called = false;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(reply("I can answer that without any tools!")),
            Ok(reply("Still prefer chatting, sorry.")),
        ]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                exec_called = true;
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        assert_eq!(form, Some(bare_form(Outcome::Undecided, Lang::En)));
        assert_eq!(router.calls, 2);
        assert!(!exec_called, "no retrieval runs without a decision");
        assert!(!responder.called);
        let trace = trace.unwrap();
        assert_eq!(trace.action, "undecided");
        assert_eq!(trace.provenance, ROUTE_UNDECIDED);
        assert!(trace.degraded);
        assert_eq!(trace.hit_count, None);
    }

    #[test]
    fn transport_error_answers_unavailable_without_retry() {
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![Err("completion request failed".to_string())]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        assert_eq!(form, Some(bare_form(Outcome::Unavailable, Lang::En)));
        assert_eq!(router.calls, 1, "transport failures never retry");
        assert!(!responder.called);
        let trace = trace.unwrap();
        assert_eq!(trace.action, "unavailable");
        assert_eq!(trace.provenance, ROUTE_UNAVAILABLE);
        assert!(trace.degraded);
    }

    #[test]
    fn transport_error_on_the_retry_is_unavailable() {
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(reply("prose instead of a tool call")),
            Err("completion request failed".to_string()),
        ]);
        let mut form = None;
        let result = ask_once(
            "quarterly numbers",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        assert_eq!(form.unwrap().outcome, Outcome::Unavailable);
        assert_eq!(router.calls, 2);
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_UNAVAILABLE);
    }

    #[test]
    fn unknown_tool_name_is_bad_output_and_retries() {
        let mut trace = None;
        let mut responder = unused_responder();
        let mut router = FakeRouter::new(vec![
            Ok(tool_reply("delete_mail", r#"{"everything":true}"#)),
            Ok(tool_reply("search_mail", r#"{"terms":["x"]}"#)),
        ]);
        let mut form = None;
        let result = ask_once(
            "anything about x?",
            &mut |_| {
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut router,
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "I don't have anything on that.");
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        assert_eq!(router.calls, 2);
        assert_eq!(
            router.corrective_argument_prefixes,
            vec![r#"{"everything":true}"#.to_string()]
        );
        let trace = trace.unwrap();
        assert_eq!(trace.provenance, ROUTE_RETRIED);
    }

    #[test]
    fn truncated_router_reply_degrades_even_when_repaired() {
        let mut captured_decision = None;
        let mut trace = None;
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "what did sarah send about the contract?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: Vec::new(),
                    total_matched: 0,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(CompletionOutcome {
                content: String::new(),
                finish_reason: Some("length".to_string()),
                tool_calls: Some(crate::mlx::complete::ToolCall {
                    name: "search_mail".to_string(),
                    arguments: r#"{"lang":"en","terms":["contract"],"sender":"sarah""#.to_string(),
                }),
            })]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "I don't have any messages with sarah.");
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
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
    fn exec_error_propagates_without_responder_or_form() {
        let mut responder = unused_responder();
        let mut form = None;
        let err = ask_once(
            "anything?",
            &mut |_| Err("store inactive".to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["anything"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap_err();
        assert_eq!(err, "store inactive");
        assert!(!responder.called);
        assert_eq!(form, None, "a failed ask produced no outcome form");
    }

    // ---- list_senders ----

    fn sender_row(
        address: &str,
        display: &str,
        count: u32,
        subject: &str,
        date: i64,
    ) -> senders::rollup::SenderRow {
        senders::rollup::SenderRow {
            address: address.to_string(),
            display: display.to_string(),
            message_count: count,
            latest_subject: subject.to_string(),
            latest_date_unix: date,
            group: 0,
        }
    }

    /// The plain who-emailed-me question answers deterministically: person rows matching the SQL
    /// ground truth (uncapped past twenty), automated senders compressed into the fixed
    /// sentence, no model seam fires.
    #[test]
    fn plain_sender_list_answers_from_the_rollup_without_model_calls() {
        let (conn, dir) = imported_store("ask-senders-plain");
        let now = 1_740_086_900i64;
        for i in 0..25i64 {
            conn.execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, sender_name, subject,
                    date_sent, date_received, read, flagged, deleted)
                 VALUES ((SELECT mail_rowid FROM mailboxes WHERE kind != 'sent' LIMIT 1),
                         ?1, ?2, ?3, 'note', ?4, ?4, 0, 0, 0)",
                rusqlite::params![
                    20_000 + i,
                    format!("p{i}@humans.example"),
                    format!("Person {i}"),
                    now - 10 - i
                ],
            )
            .unwrap();
        }
        for i in 0..3i64 {
            conn.execute(
                "INSERT INTO messages
                   (mailbox_id, message_id, sender, subject,
                    date_sent, date_received, read, flagged, deleted)
                 VALUES ((SELECT mail_rowid FROM mailboxes WHERE kind != 'sent' LIMIT 1),
                         ?1, 'noreply@machines.example', 'digest', ?2, ?2, 0, 0, 0)",
                rusqlite::params![21_000 + i, now - 5 - i],
            )
            .unwrap();
        }

        let mut responder = unused_responder();
        let mut events = Vec::new();
        let mut emit = |ev: AskEvent| events.push(ev);
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "who emailed me?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply("list_senders", r#"{"lang":"en"}"#))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut emit,
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert!(
            !responder.called,
            "the plain path never calls the responder"
        );
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert_eq!(form.dropped_rows, 0);
        assert!(form.notes.is_empty());

        // SQL ground truth: every distinct live in-window sender
        // except the own address, exactly the rollup's people.
        let cutoff = now - i64::from(senders::rollup::DEFAULT_WINDOW_DAYS) * 86_400;
        let mut expected: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT m.sender FROM messages m
                       JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
                      WHERE m.deleted = 0
                        AND m.sender IS NOT NULL AND m.sender != ''
                        AND COALESCE(m.date_received, 0) >= ?
                        AND mb.kind != 'sent'",
                )
                .unwrap();
            let rows = stmt
                .query_map(rusqlite::params![cutoff], |r| r.get::<_, String>(0))
                .unwrap();
            rows.collect::<rusqlite::Result<_>>().unwrap()
        };
        // Ground truth is the raw sender set minus the own address and the
        // address-heuristic-automated senders, which the rollup compresses into counted labels.
        expected.retain(|s| {
            !s.eq_ignore_ascii_case("b@example.test") && !identity::automated_sender(s)
        });
        expected.sort();
        assert!(expected.len() > 20, "the seeds make an uncapped set");
        let mut addresses: Vec<String> = form
            .rows
            .iter()
            .map(|row| row.sender_address.clone().unwrap())
            .collect();
        addresses.sort();
        assert_eq!(addresses, expected);

        assert!(form.rows.iter().all(|row| row.kind == RowKind::Person));
        let first = form
            .rows
            .iter()
            .find(|row| row.sender_address.as_deref() == Some("p0@humans.example"))
            .unwrap();
        assert_eq!(first.sender_display.as_deref(), Some("Person 0"));
        assert_eq!(first.subject.as_deref(), Some("note"));
        assert_eq!(first.message_count, Some(1));
        assert_eq!(first.date_unix_s, Some(now - 10));
        // The lead sentence rides plain_text so the GUI's form surface states the people count and window.
        let automated_line = "Plus automated mail: noreply@machines.example \u{d7}3.";
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                format!(
                    "{}\n{automated_line}",
                    fixed::people_count_lead(Lang::En, expected.len() as u64, 14)
                )
                .as_str()
            )
        );
        assert_eq!(
            result,
            format!(
                "{}\n{}",
                fixed::people_count_lead(Lang::En, expected.len() as u64, 14),
                fixed::sender_list_bridge(Lang::En, &form.rows, &[], Some(automated_line))
            )
        );
        assert!(result.starts_with(&format!(
            "In the last 14 days, {} people have written to you:",
            expected.len()
        )));
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.hit_count, Some(expected.len()));
        assert_eq!(trace.since_days, None);
        assert!(trace.terms.is_empty());
        assert_eq!(trace.picked, None, "the plain path runs no verification");

        // The same store answers in French: the lead and the
        // automated sentence render in the question's language.
        let mut form = None;
        let result = ask_once(
            "qui m'a \u{e9}crit ?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply("list_senders", r#"{"lang":"fr"}"#))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.lang, Lang::Fr);
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                format!(
                    "{}\nPlus de messages automatiques : noreply@machines.example \u{d7}3.",
                    fixed::people_count_lead(Lang::Fr, expected.len() as u64, 14)
                )
                .as_str()
            )
        );
        assert!(result.starts_with(&format!(
            "Ces 14 derniers jours, {} personnes vous ont écrit :",
            expected.len()
        )));
        assert!(
            result.ends_with("Plus de messages automatiques : noreply@machines.example \u{d7}3.")
        );

        // An explicit since_days from the question states its own window in the lead, not the 14-day default.
        let mut form = None;
        let result = ask_once(
            "who emailed me this week?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":7,"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        let form = form.unwrap();
        assert!(result.starts_with(&format!(
            "In the last 7 days, {} people have written to you:",
            form.rows.len()
        )));

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn plain_sender_list_over_an_empty_window_answers_no_match() {
        let (conn, dir) = imported_store("ask-senders-empty");
        let now = 1_740_086_900i64;
        // The store's only archive-less mail is the sent batch, which
        // the rollup skips: any window sees no people.
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who emailed me today?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":1,"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert!(!responder.called);
        assert_eq!(result, "No one has written to you in this window.");
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());
        assert_eq!(form.plain_text, None);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Automated mail only: the no-people answer is the no-match sentence, never a "0 people
    /// have written to you:" lead; the automated line still ships.
    #[test]
    fn plain_sender_list_automated_only_answers_the_no_match_sentence() {
        let (conn, dir) = imported_store("ask-senders-automated-only");
        let now = 1_740_086_900i64;
        conn.execute(
            "INSERT INTO messages
               (mailbox_id, message_id, sender, subject, date_sent, date_received,
                read, flagged, deleted)
             VALUES ((SELECT mail_rowid FROM mailboxes WHERE kind != 'sent' LIMIT 1),
                     21_100, 'noreply@machines.example', 'digest', ?1, ?1, 0, 0, 0)",
            [now - 60],
        )
        .unwrap();
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "who emailed me today?",
            &mut |d| execute(&conn, d, now, None).map_err(|e| e.to_string()),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"since_days":1,"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert!(!responder.called);
        assert_eq!(
            result,
            "No one has written to you in this window.\n\
             Plus automated mail: noreply@machines.example \u{d7}1."
        );
        assert!(!result.contains("0 people"), "no zero-count lead");
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert!(form.rows.is_empty());
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                "No one has written to you in this window.\n\
                 Plus automated mail: noreply@machines.example \u{d7}1."
            )
        );
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn selection_reply(content: &str) -> Result<CompletionOutcome, String> {
        Ok(reply(content))
    }

    fn judged(content: &'static str) -> Result<CompletionOutcome, String> {
        Ok(reply(content))
    }

    /// The people-vs-messages boundary, search direction: an explicit email ask dispatches
    /// through search_mail even though it carries topic keywords — the pinned dispatch for the
    /// tool choice the taught router must make.
    #[test]
    fn explicit_email_question_dispatches_to_search_not_the_sender_list() {
        let mut captured_decision = None;
        let mut responder = unused_responder();
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which email opened the Halcyon rebrand work?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("a@x.test"),
                        1_740_000_000,
                        "Halcyon rebrand kickoff",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["Halcyon","rebrand"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        let decision = captured_decision.unwrap();
        assert_eq!(decision.action, Action::Search);
        assert_eq!(
            decision.terms,
            vec!["Halcyon".to_string(), "rebrand".to_string()]
        );
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert_eq!(form.rows.len(), 1);
        assert_eq!(
            form.rows[0].subject.as_deref(),
            Some("Halcyon rebrand kickoff")
        );
        let trace = trace.unwrap();
        assert_eq!(trace.action, "search");
        assert_eq!(result, "a@x.test — Halcyon rebrand kickoff (2025-02-19)");
    }

    /// The French explicit-message shape dispatches through search_mail the same way, with the
    /// question's language carried onto the form.
    #[test]
    fn french_explicit_message_question_dispatches_to_search() {
        let mut captured_decision = None;
        let mut responder = unused_responder();
        let mut form = None;
        let result = ask_once(
            "quel message a ouvert le chantier de la refonte Halcyon ?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Hits {
                    hits: vec![hit(
                        "1",
                        Some("a@x.test"),
                        1_740_000_000,
                        "Refonte Halcyon",
                        None,
                        false,
                    )],
                    total_matched: 1,
                    directory: crate::ask::identity::Directory::from_rows(Vec::new(), Vec::new()),
                    order: HitOrder::Newest,
                })
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "search_mail",
                r#"{"terms":["Halcyon","refonte"],"lang":"fr"}"#,
            ))]),
            &mut responder,
            &mut FakeSectionSelector::new(Vec::new()),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(captured_decision.unwrap().action, Action::Search);
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.lang, Lang::Fr);
        assert_eq!(form.tool.as_deref(), Some("search_mail"));
        assert!(result.contains("Refonte Halcyon"));
    }

    /// The narrowing follow-up keeps the list_senders dispatch — the taught boundary must not
    /// steal genuine who-sent questions from the sender list.
    #[test]
    fn people_narrowing_question_keeps_the_sender_list_dispatch() {
        let mut captured_decision = None;
        let mut selector = FakeSectionSelector::new(vec![selection_reply("1")]);
        let mut oneliner = FakeOneLinerSelector::new(vec![judged(
            r#"{"relevant": true, "line": "writes about the loft"}"#,
        )]);
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |decision: &RouterDecision| {
                captured_decision = Some(decision.clone());
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: vec![sender_row(
                        "a@x.test",
                        "Ann Alpha",
                        2,
                        "Loft plans",
                        1_740_000_000,
                    )],
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut selector,
            &mut oneliner,
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        let decision = captured_decision.unwrap();
        assert_eq!(decision.action, Action::Senders);
        assert_eq!(decision.terms, vec!["loft".to_string()]);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert_eq!(form.rows.len(), 1);
        assert_eq!(form.rows[0].kind, RowKind::Person);
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.picked, Some(1));
        assert_eq!(trace.verified, Some(1));
        assert_eq!(trace.filtered, Some(0));
        assert!(
            result.contains("Ann Alpha"),
            "the bridge renders the verified person: {result}"
        );
    }

    /// The picker picks rows, the one-liner verifies each, and only verified rows survive with
    /// their lines as notes.
    #[test]
    fn narrowed_sender_list_keeps_verified_rows_with_notes() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 3, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "", 1_740_000_100),
                sender_row("c@x.test", "Cleo Gamma", 2, "Loft storage", 1_740_000_200),
                sender_row("d@x.test", "Dee Delta", 1, "unrelated", 1_740_000_300),
            ],
            automated: Vec::new(),
        };
        let mut responder = unused_responder();
        let mut selector = FakeSectionSelector::new(vec![selection_reply("2, 4")]);
        let mut oneliner = FakeOneLinerSelector::new(vec![
            judged(r#"{"relevant": true, "line": "writes about the loft"}"#),
            judged(r#"{"relevant": true, "line": ""}"#),
        ]);
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut responder,
            &mut selector,
            &mut oneliner,
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert!(!responder.called);
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert_eq!(form.dropped_rows, 0);
        assert_eq!(
            form.rows
                .iter()
                .map(|row| row.sender_address.as_deref().unwrap())
                .collect::<Vec<_>>(),
            vec!["b@x.test", "d@x.test"],
            "the picker's rows 2 and 4 are people[1] and people[3]"
        );
        assert_eq!(
            form.notes,
            vec![form::NoteLine {
                row_index: 0,
                text: "writes about the loft".to_string(),
            }]
        );
        assert_eq!(
            result,
            "Bob Beta \u{2014} (no subject) (2025-02-19)\n  writes about the loft\nDee Delta \u{2014} unrelated (2025-02-19)\nPeople who wrote to you in the last 14 days."
        );
        // The picker saw the digest lines under the joined criterion.
        assert!(selector.prompts[0].contains("matches this criterion: loft"));
        assert!(selector.prompts[0].contains(&sender_list::digest_line(&rollup.people[0])));
        // The one-liner verified exactly the picked rows' digests.
        assert_eq!(oneliner.calls, 2);
        assert!(oneliner.digests[0].contains("Criterion: loft"));
        assert!(oneliner.digests[0].contains("Bob Beta <b@x.test>"));
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.terms, vec!["loft".to_string()]);
        assert_eq!(
            trace.hit_count,
            Some(4),
            "hit_count is the pre-picking people count"
        );
        assert_eq!(trace.picked, Some(2));
        assert_eq!(trace.verified, Some(2));
        assert_eq!(trace.filtered, Some(0));
    }

    /// Irrelevant verdicts filter rows out of the answer and into the filtered count: not in
    /// rows, not in dropped_rows, but counted on the trace.
    #[test]
    fn narrowed_sender_list_filters_irrelevant_rows_and_counts_them() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 1, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "Loft storage", 1_740_000_100),
            ],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which senders mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1, 2")]),
            &mut FakeOneLinerSelector::new(vec![
                judged(r#"{"relevant": false, "line": ""}"#),
                judged(r#"{"relevant": true, "line": "writes about the loft"}"#),
            ]),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(
            form.rows
                .iter()
                .map(|row| row.sender_address.as_deref().unwrap())
                .collect::<Vec<_>>(),
            vec!["b@x.test"]
        );
        assert_eq!(form.dropped_rows, 0, "irrelevant rows are not drop counts");
        assert_eq!(form.notes.len(), 1);
        assert_eq!(form.notes[0].row_index, 0);
        assert_eq!(
            form.plain_text.as_deref(),
            Some(
                "People who wrote to you in the last 14 days.\n1 off-topic row was filtered from the picks."
            ),
            "the window and filtered sentences ride the form's plain-text slot"
        );
        assert_eq!(
            result,
            "Bob Beta \u{2014} Loft storage (2025-02-19)\n  writes about the loft\nPeople who wrote to you in the last 14 days.\n1 off-topic row was filtered from the picks."
        );
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(2));
        assert_eq!(trace.verified, Some(1));
        assert_eq!(trace.filtered, Some(1));
    }

    /// A digit-bearing line keeps its row but loses the note (the fence); invented or duplicate
    /// pick numbers count into dropped_rows.
    #[test]
    fn narrowed_sender_list_fences_lines_and_counts_dropped_picks() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 1, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "Loft storage", 1_740_000_100),
            ],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1, 45, 1")]),
            &mut FakeOneLinerSelector::new(vec![judged(
                r#"{"relevant": true, "line": "shipped on Sep 18"}"#,
            )]),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Answered);
        assert_eq!(form.dropped_rows, 2, "one invented number, one duplicate");
        assert!(form.notes.is_empty(), "the digit fence dropped the line");
        assert_eq!(form.rows.len(), 1);
        assert_eq!(
            form.plain_text.as_deref(),
            Some("People who wrote to you in the last 14 days."),
            "the window line rides plain_text even with nothing filtered"
        );
        assert_eq!(
            result,
            "Ann Alpha \u{2014} Loft plans (2025-02-19)\nPeople who wrote to you in the last 14 days.\n2 invalid entries in the model's reply were discarded."
        );
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(1));
        assert_eq!(trace.verified, Some(1));
        assert_eq!(trace.filtered, Some(0));
    }

    /// A NONE selection answers the honest empty outcome with the picker's drop count carried on the form.
    #[test]
    fn narrowed_sender_list_with_a_none_selection_answers_no_match() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![sender_row(
                "a@x.test",
                "Ann Alpha",
                1,
                "note",
                1_740_000_000,
            )],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("NONE")]),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "None of the people who wrote to you match that.");
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::NoMatch);
        assert_eq!(form.dropped_rows, 0);
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(0));
        assert_eq!(trace.verified, Some(0));
        assert_eq!(trace.filtered, Some(0));
    }

    /// Every picked row judged irrelevant is still the honest empty answer, never a fabricated row.
    #[test]
    fn narrowed_sender_list_with_all_irrelevant_answers_no_match() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![sender_row(
                "a@x.test",
                "Ann Alpha",
                1,
                "note",
                1_740_000_000,
            )],
            automated: Vec::new(),
        };
        let mut trace = None;
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1")]),
            &mut FakeOneLinerSelector::new(vec![judged(r#"{"relevant": false, "line": ""}"#)]),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, "None of the people who wrote to you match that.");
        assert_eq!(form.unwrap().outcome, Outcome::NoMatch);
        let trace = trace.unwrap();
        assert_eq!(trace.picked, Some(1));
        assert_eq!(trace.verified, Some(0));
        assert_eq!(trace.filtered, Some(1));
    }

    /// A one-liner transport failure on ANY picked row abandons the whole run: verified and
    /// unverified rows never mix in one answer.
    #[test]
    fn narrowed_sender_list_one_liner_transport_failure_is_unavailable() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![
                sender_row("a@x.test", "Ann Alpha", 1, "Loft plans", 1_740_000_000),
                sender_row("b@x.test", "Bob Beta", 1, "Loft storage", 1_740_000_100),
            ],
            automated: Vec::new(),
        };
        let mut oneliner = FakeOneLinerSelector::new(vec![
            Err("completion request failed".to_string()),
            judged(r#"{"relevant": true, "line": "writes about the loft"}"#),
        ]);
        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: rollup.people.clone(),
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1, 2")]),
            &mut oneliner,
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Unavailable);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());
        assert_eq!(
            oneliner.calls, 1,
            "the second picked row is never verified after the failure"
        );
    }

    /// A list_senders decision that carries sender/to/mailbox never lands them in the trace: the
    /// senders arm ignores those parameters, and the trace must not claim scoping it never
    /// applied.
    #[test]
    fn sender_list_trace_omits_parameters_the_senders_arm_ignores() {
        let mut trace = None;
        let mut form = None;
        let _ = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: vec![sender_row(
                        "a@x.test",
                        "Ann Alpha",
                        1,
                        "Loft plans",
                        1_740_000_000,
                    )],
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"sender":"Bob","to":"Alice","mailbox":"sent","lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![selection_reply("1")]),
            &mut FakeOneLinerSelector::new(vec![judged(
                r#"{"relevant": true, "line": "writes about the loft"}"#,
            )]),
            &mut |_| {},
            &mut trace,
            &mut form,
        )
        .unwrap();
        let trace = trace.unwrap();
        assert_eq!(trace.action, "senders");
        assert_eq!(trace.sender, None);
        assert_eq!(trace.to, None);
        assert_eq!(trace.mailbox, "any");
        assert_eq!(trace.terms, vec!["loft".to_string()]);
    }

    /// Every term is sanitized before it joins the picker criterion: a newline-laden term cannot
    /// break the selection prompt's line structure.
    #[test]
    fn narrowed_criterion_sanitizes_each_term() {
        let mut selector = FakeSectionSelector::new(vec![selection_reply("1")]);
        let mut form = None;
        let _ = ask_once(
            "which of them mentioned the loft?",
            &mut |_| {
                Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                    people: vec![sender_row(
                        "a@x.test",
                        "Ann Alpha",
                        1,
                        "Loft plans",
                        1_740_000_000,
                    )],
                    automated: Vec::new(),
                }))
            },
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                "{\"terms\":[\"lo\\nft\"],\"lang\":\"en\"}",
            ))]),
            &mut unused_responder(),
            &mut selector,
            &mut FakeOneLinerSelector::new(vec![judged(
                r#"{"relevant": true, "line": "writes about the loft"}"#,
            )]),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert!(
            selector.prompts[0].contains("matches this criterion: lo ft"),
            "the newline folds to a space inside the criterion"
        );
        assert!(!selector.prompts[0].contains("lo\nft"));
    }

    /// The picker's two honest terminals answer with their fixed sentences — transport failure
    /// is unavailability, an unparseable-after-retry reply is the couldn't-decide wording —
    /// never fake rows.
    #[test]
    fn narrowed_sender_list_honest_terminals() {
        let rollup = senders::rollup::SenderRollup {
            people: vec![sender_row(
                "a@x.test",
                "Ann Alpha",
                1,
                "note",
                1_740_000_000,
            )],
            automated: Vec::new(),
        };
        let exec = || {
            Ok(Retrieval::Senders(senders::rollup::SenderRollup {
                people: rollup.people.clone(),
                automated: Vec::new(),
            }))
        };

        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| exec(),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![Err("completion request failed".to_string())]),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::unavailable(Lang::En));
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Unavailable);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());

        let mut form = None;
        let result = ask_once(
            "which of them mentioned the loft?",
            &mut |_| exec(),
            &mut FakeRouter::new(vec![Ok(tool_reply(
                "list_senders",
                r#"{"terms":["loft"],"lang":"en"}"#,
            ))]),
            &mut unused_responder(),
            &mut FakeSectionSelector::new(vec![
                selection_reply("nope"),
                selection_reply("still nope"),
            ]),
            &mut FakeOneLinerSelector::new(Vec::new()),
            &mut |_| {},
            &mut None,
            &mut form,
        )
        .unwrap();
        assert_eq!(result, fixed::undecided(Lang::En));
        let form = form.unwrap();
        assert_eq!(form.outcome, Outcome::Undecided);
        assert_eq!(form.tool.as_deref(), Some("list_senders"));
        assert!(form.rows.is_empty());
    }

    /// The emit boundary refuses an invalid typed value on both consumers; a valid value passes untouched.
    #[test]
    fn deliver_form_drops_an_invalid_typed_value() {
        use form::{FormValue, ValueKind};

        let invalid = FormValue {
            kind: ValueKind::Number,
            date: None,
            number: Some(f64::NAN),
            text: None,
        };
        let mut form = bare_form(Outcome::Answered, Lang::En);
        form.value = Some(invalid);
        let mut emitted: Vec<AskEvent> = Vec::new();
        let mut out = None;
        deliver_form(form, &mut |event| emitted.push(event), &mut out);
        for event in &emitted {
            if let AskEvent::Form { form } = event {
                assert_eq!(form.value, None);
            }
        }
        assert_eq!(out.unwrap().value, None);

        let mut form = bare_form(Outcome::Answered, Lang::En);
        form.value = Some(FormValue::date("2026-03-02"));
        let mut emitted: Vec<AskEvent> = Vec::new();
        let mut out = None;
        deliver_form(form, &mut |event| emitted.push(event), &mut out);
        for event in &emitted {
            if let AskEvent::Form { form } = event {
                assert!(form.value.as_ref().is_some_and(FormValue::is_valid));
            }
        }
        assert_eq!(out.unwrap().value, Some(FormValue::date("2026-03-02")));
    }
}
