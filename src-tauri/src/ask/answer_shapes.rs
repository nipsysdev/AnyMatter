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
            if lookup.newer_rejected_fact.is_some() {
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
#[path = "answer_shapes_tests.rs"]
mod tests;
