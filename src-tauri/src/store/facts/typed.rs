//! Typed-facts pass: one model call per body-ready message finds all four fact kinds; values are
//! CODE-typed (date grammar, amount parser) and land through record_verified_fact_tx — the
//! evidence gate and supersede scopes are never bypassed; unparseable values and evidence misses
//! count and store nothing (precision over recall).
//! Claiming: rotating cursor, per-message typed_facts_version stamp (bumps need no wipe); a
//! terminal model failure stamps too, so a poison message cannot re-claim forever; retryable
//! failures stamp nothing — a streak counter trips a transport terminal after
//! TYPED_MAX_RETRYABLE.
//! Subject = the sender through the alias book; senderless messages are unclaimable. PRIVACY:
//! codes and counts only.

use rusqlite::{params, Connection, OptionalExtension};

use super::amount::parse_amount;
use super::extraction::ExtractionLlm;
use super::layer1::{
    completion_to_llm_result_noted, request_messages, typed_facts_messages, typed_facts_with_retry,
    ExtractionInput, FinishNote, LlmCallError, LlmOk, TypedCandidate, TypedExtractionResult,
    TYPED_FACTS_MAX_TOKENS, TYPED_FACTS_TEMPERATURE, TYPED_KIND_AMOUNT, TYPED_KIND_DEADLINE,
    TYPED_KIND_PROMISE, TYPED_KIND_STATUS,
};
use crate::mlx::complete::complete_with_messages;
use crate::store::facts::{EvidenceSpan, FactSource};
use crate::store::kb::facts::{
    record_verified_fact_tx, typed_value_date, Polarity, VerifiedFactIn,
};
use crate::store::sync::SyncError;
use crate::store::Store;

pub(crate) const TYPED_FACTS_VERSION: u64 = 1;
const TYPED_CURSOR_KEY: &str = "typed_facts_cursor";
const TYPED_RETRY_STREAK_MSG_KEY: &str = "typed_facts_retry_streak_msg";
const TYPED_RETRY_STREAK_COUNT_KEY: &str = "typed_facts_retry_streak_count";
/// The extraction tick's circuit breaker at the typed pass's own keys.
const TYPED_MAX_RETRYABLE: i64 = 3;

/// What one typed tick did. `Stamped` covers a completed message —
/// candidates may be zero; refusals are per-candidate telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypedTickOutcome {
    Stamped,
    TerminalLength,
    TerminalParse,
    TransportTerminal,
    Retryable,
    Idle,
}

/// Counts-only typed-pass telemetry; `line()` output is fixed labels
/// and integers only (the PII rule).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TypedFactsTelemetry {
    pub(crate) candidates: u64,
    pub(crate) stored: u64,
    pub(crate) refused_parse: u64,
    pub(crate) refused_evidence: u64,
    pub(crate) typed_refused_value: u64,
    pub(crate) retries: u64,
    pub(crate) parse_strict: u64,
    pub(crate) parse_lenient: u64,
    pub(crate) parse_repaired: u64,
    pub(crate) terminal_parse: u64,
    pub(crate) terminal_length: u64,
    pub(crate) transport_terminal: u64,
    pub(crate) finish_absent: u64,
    pub(crate) finish_unrecognized: u64,
}

impl TypedFactsTelemetry {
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
            "typed facts: candidates={} stored={} refused=parse:{} evidence:{} typed_refused_value={} retries={} parse=strict:{} lenient:{} repaired:{} terminal=parse:{} length:{} transport_terminal={} finish=absent:{} unrecognized:{}",
            self.candidates,
            self.stored,
            self.refused_parse,
            self.refused_evidence,
            self.typed_refused_value,
            self.retries,
            self.parse_strict,
            self.parse_lenient,
            self.parse_repaired,
            self.terminal_parse,
            self.terminal_length,
            self.transport_terminal,
            self.finish_absent,
            self.finish_unrecognized
        )
    }
}

/// The message the tick claimed, fetched fully inside the claim
/// transaction so the LLM call runs with no store lock held.
struct ClaimedMessage {
    mail_rowid: i64,
    message_id: i64,
    sender: Option<String>,
    subject: Option<String>,
    body_text: String,
    date_unix_ms: i64,
}

/// One candidate fully typed: entity-scoped supersession keys on (subject entity, kind,
/// predicate), and the composed predicate carries both model labels, so a reply reusing them
/// supersedes the earlier fact.
/// A deadline also lands its verbatim date, so the supersede moves a real validity boundary, not
/// a NULL one; promise/status values are the whitespace-normalized `value_text`.
struct TypedPlan {
    kind: String,
    predicate: String,
    value: String,
    value_date: Option<String>,
    value_number: Option<String>,
    verbatim_date: Option<String>,
    span: String,
}

/// The message-scoped inputs every candidate of one tick shares: subject address, model
/// provenance, evidence anchor, message date, and the candidates.
struct TypedWriteInputs<'a> {
    sender: Option<&'a str>,
    model_id: Option<&'a str>,
    message_id: i64,
    date_unix_ms: i64,
    candidates: &'a [TypedCandidate],
}

/// The typed pass's network adapter; assemble the prompt from layer1's typed pieces (the
/// contract lives there, never in callers) and translate the outcome so finish anomalies stay
/// countable.
pub(crate) fn call_typed_facts_llm(
    agent: &ureq::Agent,
    base_url: &str,
    model: &str,
    input: &ExtractionInput,
    retry: Option<&str>,
) -> Result<LlmOk, LlmCallError> {
    let (system, fewshots, document, extra) = typed_facts_messages(input, retry);
    let messages = request_messages(system, fewshots, &document, extra.as_deref());
    completion_to_llm_result_noted(complete_with_messages(
        agent,
        base_url,
        model,
        &messages,
        TYPED_FACTS_MAX_TOKENS,
        TYPED_FACTS_TEMPERATURE,
        false,
    ))
}

/// One typed pass over the single claimed message. `Idle` covers a
/// closed store, a drained sweep, and an empty claim after rotation.
pub(crate) fn typed_facts_tick(
    store: &Store,
    model_id: Option<&str>,
    llm: &mut ExtractionLlm<'_>,
    telemetry: &mut TypedFactsTelemetry,
    now_unix_ms: u64,
) -> Result<TypedTickOutcome, SyncError> {
    if store.ensure_open(now_unix_ms).is_err() {
        return Ok(TypedTickOutcome::Idle);
    }
    let claimable = match store.with_conn(claimable_exists) {
        Some(result) => result?,
        None => return Ok(TypedTickOutcome::Idle),
    };
    if !claimable {
        return Ok(TypedTickOutcome::Idle);
    }
    let claimed = match store.with_conn(claim_one) {
        Some(Ok(Some(claimed))) => claimed,
        Some(Ok(None)) | None => return Ok(TypedTickOutcome::Idle),
        Some(Err(e)) => return Err(e),
    };

    let mail_rowid = claimed.mail_rowid;
    let message_id = claimed.message_id;
    let date_unix_ms = claimed.date_unix_ms;
    let input = ExtractionInput {
        message_id,
        sender: claimed.sender.clone(),
        recipients: None,
        subject: claimed.subject,
        body_text: claimed.body_text,
        attachment_count: 0,
    };
    match typed_facts_with_retry(&mut |retry| {
        llm(&input, retry).map(|ok| {
            telemetry.note_finish(ok.note);
            ok.content
        })
    }) {
        TypedExtractionResult::Fatal(LlmCallError::Retryable) => {
            handle_retryable(store, message_id, mail_rowid, telemetry)
        }
        TypedExtractionResult::Fatal(LlmCallError::Terminal) => {
            // finish_reason=length, detected by the network adapter; the truncated text is never
            // parser input.
            write_terminal(store, message_id, mail_rowid)?;
            telemetry.terminal_length += 1;
            Ok(TypedTickOutcome::TerminalLength)
        }
        TypedExtractionResult::ParseTerminal { .. } => {
            write_terminal(store, message_id, mail_rowid)?;
            telemetry.terminal_parse += 1;
            Ok(TypedTickOutcome::TerminalParse)
        }
        TypedExtractionResult::Extracted(product) => {
            match product.rung {
                crate::mlx::json::LadderRung::Strict => telemetry.parse_strict += 1,
                crate::mlx::json::LadderRung::Lenient => telemetry.parse_lenient += 1,
                crate::mlx::json::LadderRung::Repaired => telemetry.parse_repaired += 1,
            }
            if product.retried {
                telemetry.retries += 1;
            }
            write_typed(
                store,
                TypedWriteInputs {
                    sender: claimed.sender.as_deref(),
                    model_id,
                    message_id,
                    date_unix_ms,
                    candidates: &product.candidates,
                },
                mail_rowid,
                telemetry,
                now_unix_ms,
            )?;
            Ok(TypedTickOutcome::Stamped)
        }
    }
}

/// The transport circuit breaker at the typed pass's own sync_state keys: a retryable writes no
/// decision and the streak climbs; at TYPED_MAX_RETRYABLE the message stamps terminal and the
/// cursor frees the rest.
fn handle_retryable(
    store: &Store,
    message_id: i64,
    next_cursor: i64,
    telemetry: &mut TypedFactsTelemetry,
) -> Result<TypedTickOutcome, SyncError> {
    let tripped = store
        .with_conn(|conn| -> Result<bool, SyncError> {
            let tx = conn.unchecked_transaction()?;
            let streak_msg = state_get(&tx, TYPED_RETRY_STREAK_MSG_KEY)?;
            let count = if streak_msg == message_id {
                state_get(&tx, TYPED_RETRY_STREAK_COUNT_KEY)? + 1
            } else {
                1
            };
            if count >= TYPED_MAX_RETRYABLE {
                stamp_message(&tx, message_id)?;
                state_set(&tx, TYPED_CURSOR_KEY, next_cursor)?;
                reset_retry_streak(&tx)?;
                tx.commit()?;
                Ok(true)
            } else {
                state_set(&tx, TYPED_RETRY_STREAK_MSG_KEY, message_id)?;
                state_set(&tx, TYPED_RETRY_STREAK_COUNT_KEY, count)?;
                tx.commit()?;
                Ok(false)
            }
        })
        .transpose()?;
    if tripped == Some(true) {
        telemetry.transport_terminal += 1;
        Ok(TypedTickOutcome::TransportTerminal)
    } else {
        Ok(TypedTickOutcome::Retryable)
    }
}

fn reset_retry_streak(conn: &Connection) -> Result<(), SyncError> {
    state_set(conn, TYPED_RETRY_STREAK_MSG_KEY, 0)?;
    state_set(conn, TYPED_RETRY_STREAK_COUNT_KEY, 0)
}

/// The one predicate: body-ready below the stamp AND sender resolves through the alias book — an
/// unbooked sender is not yet work and spends no model call.
fn claimable_predicate() -> String {
    format!(
        "m.body_state = 'ready'
           AND (m.typed_facts_version IS NULL
                OR m.typed_facts_version < {TYPED_FACTS_VERSION})
           AND EXISTS (SELECT 1 FROM entity_aliases a
                        WHERE a.kind = 'address'
                          AND a.value = lower(m.sender))"
    )
}

fn claimable_exists(conn: &Connection) -> Result<bool, SyncError> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages m WHERE {})",
        claimable_predicate()
    );
    conn.query_row(&sql, [], |r| r.get(0))
}

/// Claim the single newest claimable row below the rotating cursor (0 starts above the max; an
/// empty claim rotates above it). The cursor is NOT advanced here — only the outcome writes do
/// that.
fn claim_one(conn: &Connection) -> Result<Option<ClaimedMessage>, SyncError> {
    let tx = conn.unchecked_transaction()?;
    let mut cursor = state_get(&tx, TYPED_CURSOR_KEY)?;
    if cursor == 0 {
        cursor = next_after_max(&tx)?;
    }
    let sql = format!(
        "SELECT m.mail_rowid, m.message_id, m.sender, m.subject, m.body_text,
                COALESCE(m.date_sent, m.date_received, 0)
           FROM messages m
          WHERE {} AND m.mail_rowid < ?1
          ORDER BY m.mail_rowid DESC
          LIMIT 1",
        claimable_predicate()
    );
    let claimed = {
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query_map(params![cursor], |row| {
            Ok(ClaimedMessage {
                mail_rowid: row.get(0)?,
                message_id: row.get(1)?,
                sender: row.get(2)?,
                subject: row.get(3)?,
                body_text: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                date_unix_ms: row.get(5)?,
            })
        })?;
        rows.next().transpose()?
    };
    if claimed.is_none() {
        let fresh = next_after_max(&tx)?;
        if fresh != cursor {
            state_set(&tx, TYPED_CURSOR_KEY, fresh)?;
        }
    }
    tx.commit()?;
    Ok(claimed)
}

fn next_after_max(conn: &Connection) -> Result<i64, SyncError> {
    conn.query_row(
        "SELECT IFNULL(MAX(mail_rowid), 0) + 1 FROM messages",
        [],
        |r| r.get(0),
    )
}

/// Kind-dispatch typing — code, never the model. A `None` is a parse refusal: the candidate's
/// value does not type out (yearless date, unparseable amount).
fn plan_candidate(candidate: &TypedCandidate) -> Option<TypedPlan> {
    let value_text = candidate.value_text.as_deref()?;
    let span = normalize_ws(candidate.span.as_deref()?);
    let predicate = format!(
        "{}.{}",
        candidate.subject.as_deref().unwrap_or_default(),
        candidate.predicate.as_deref().unwrap_or_default()
    );
    let plan = match candidate.kind.as_str() {
        TYPED_KIND_DEADLINE => {
            let date = typed_value_date(value_text)?;
            TypedPlan {
                value: normalize_ws(value_text),
                value_date: Some(date.clone()),
                value_number: None,
                verbatim_date: Some(value_text.trim().to_string()),
                kind: candidate.kind.clone(),
                predicate,
                span,
            }
        }
        TYPED_KIND_AMOUNT => {
            let parsed = parse_amount(value_text)?;
            let value = match parsed.currency {
                Some(code) => format!("{code} {}", parsed.number),
                None => parsed.number.clone(),
            };
            TypedPlan {
                value,
                value_date: None,
                value_number: Some(parsed.number),
                verbatim_date: None,
                kind: candidate.kind.clone(),
                predicate,
                span,
            }
        }
        TYPED_KIND_PROMISE => TypedPlan {
            value: normalize_ws(value_text),
            value_date: None,
            value_number: None,
            verbatim_date: None,
            kind: candidate.kind.clone(),
            predicate,
            span,
        },
        TYPED_KIND_STATUS => TypedPlan {
            value: normalize_ws(value_text),
            value_date: None,
            value_number: None,
            verbatim_date: None,
            kind: candidate.kind.clone(),
            predicate,
            span,
        },
        _ => return None,
    };
    Some(plan)
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The invented-value gate: the model's value phrase must occur in its own span —
/// whitespace-normalized on both sides, case-insensitive — with flanks that neither continue an
/// alphanumeric word nor slice into a larger numeral.
/// Digits joined through the numeral separators (thousands comma, decimal dot, straight and
/// typographic apostrophe) form one numeral run, so "840.00" refuses inside "$1,840.00" while
/// "980" never reads out of "4980" and a standalone token passes.
fn value_occurs_in_span(span: &str, value_text: &str) -> bool {
    let span = normalize_ws(span).to_lowercase();
    let value = normalize_ws(value_text).to_lowercase();
    if value.is_empty() {
        return false;
    }
    let mut from = 0usize;
    while let Some(rel) = span[from..].find(&value) {
        let start = from + rel;
        let end = start + value.len();
        let before = inside_numeral_run(span[..start].chars().rev());
        let after = inside_numeral_run(span[end..].chars());
        if !before && !after {
            return true;
        }
        from = start + span[start..].chars().next().unwrap().len_utf8();
    }
    false
}

fn numeral_separator(ch: char) -> bool {
    matches!(ch, ',' | '.' | '\'' | '\u{2019}')
}

/// An adjacent alphanumeric continues a word; separators are transparent, and a digit beyond
/// them means the match slices a larger numeral.
fn inside_numeral_run(flank: impl Iterator<Item = char>) -> bool {
    let mut skipped_separator = false;
    for ch in flank {
        if numeral_separator(ch) {
            skipped_separator = true;
        } else {
            return if skipped_separator {
                ch.is_ascii_digit()
            } else {
                ch.is_alphanumeric()
            };
        }
    }
    false
}

/// Land the candidates, the stamp, and the cursor advance in one transaction: a gate miss counts
/// as a value refusal, a typing miss as a parse refusal, a write refusal as the evidence gate —
/// all store nothing. The stamp covers every mailbox row of the message.
fn write_typed(
    store: &Store,
    inputs: TypedWriteInputs<'_>,
    next_cursor: i64,
    telemetry: &mut TypedFactsTelemetry,
    now_unix_ms: u64,
) -> Result<(), SyncError> {
    store
        .with_conn(|conn| -> Result<(), SyncError> {
            let tx = conn.unchecked_transaction()?;
            for candidate in inputs.candidates {
                telemetry.candidates += 1;
                let value_in_span =
                    match (candidate.span.as_deref(), candidate.value_text.as_deref()) {
                        (Some(span), Some(value)) => value_occurs_in_span(span, value),
                        _ => false,
                    };
                if !value_in_span {
                    telemetry.typed_refused_value += 1;
                    continue;
                }
                let Some(plan) = plan_candidate(candidate) else {
                    telemetry.refused_parse += 1;
                    continue;
                };
                let input = VerifiedFactIn {
                    subject_entity_id: None,
                    subject_address: inputs.sender,
                    kind: &plan.kind,
                    predicate: &plan.predicate,
                    value: &plan.value,
                    value_date: plan.value_date.as_deref(),
                    value_number: plan.value_number.as_deref(),
                    polarity: Polarity::Positive,
                    verbatim_date: plan.verbatim_date.as_deref(),
                    evidence: EvidenceSpan {
                        message_id: inputs.message_id,
                        span: plan.span,
                    },
                    source: FactSource::Model,
                    model_id: inputs.model_id,
                };
                match record_verified_fact_tx(&tx, &input, inputs.date_unix_ms, now_unix_ms) {
                    Ok(_) => telemetry.stored += 1,
                    Err(_) => telemetry.refused_evidence += 1,
                }
            }
            stamp_message(&tx, inputs.message_id)?;
            state_set(&tx, TYPED_CURSOR_KEY, next_cursor)?;
            reset_retry_streak(&tx)?;
            tx.commit()?;
            Ok(())
        })
        .transpose()?;
    Ok(())
}

/// The completion stamp covers every mailbox row of the message so the sweep never re-claims it.
fn stamp_message(conn: &Connection, message_id: i64) -> Result<(), SyncError> {
    conn.execute(
        "UPDATE messages SET typed_facts_version = ?1 WHERE message_id = ?2",
        params![TYPED_FACTS_VERSION as i64, message_id],
    )?;
    Ok(())
}

fn write_terminal(store: &Store, message_id: i64, next_cursor: i64) -> Result<(), SyncError> {
    store
        .with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            stamp_message(&tx, message_id)?;
            state_set(&tx, TYPED_CURSOR_KEY, next_cursor)?;
            reset_retry_streak(&tx)?;
            tx.commit()
        })
        .transpose()?;
    Ok(())
}

fn state_get(conn: &Connection, key: &str) -> Result<i64, SyncError> {
    let v: Option<i64> = conn
        .query_row("SELECT v FROM sync_state WHERE k = ?1", [key], |r| r.get(0))
        .optional()?;
    Ok(v.unwrap_or(0))
}

fn state_set(conn: &Connection, key: &str, value: i64) -> Result<(), SyncError> {
    conn.execute(
        "INSERT INTO sync_state (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::kb::rebuild_kb;
    use crate::store::testutil::{crafted, llm_ok, ready_row};

    const BODY: &str = "Hello,\n\nThe annual-report draft will be delivered by 8 May 2026. \
The outstanding balance is $1,840.00. We will send the final invoice next week.\n\nBest,";

    const DEADLINE: &str = r#"{"kind":"deadline","subject":"annual-report","predicate":"delivery-date","span":"The annual-report draft will be delivered by 8 May 2026.","value_text":"8 May 2026"}"#;
    const AMOUNT: &str = r#"{"kind":"amount","subject":"account","predicate":"balance","span":"The outstanding balance is $1,840.00.","value_text":"$1,840.00"}"#;
    const PROMISE: &str = r#"{"kind":"promise","subject":"annual-report","predicate":"delivery","span":"The annual-report draft will be delivered by 8 May 2026.","value_text":"8 May 2026"}"#;
    const DEADLINE_JSON: &str = "[{\"kind\":\"deadline\",\"subject\":\"annual-report\",\"predicate\":\"delivery-date\",\"span\":\"The annual-report draft will be delivered by 8 May 2026.\",\"value_text\":\"8 May 2026\"}]";

    /// A body-ready row whose sender the KB book holds, so the tick
    /// can claim it and land entity-scoped facts.
    fn booked_row(store: &Store, rowid: i64, message_id: i64, body: &str) {
        ready_row(store, rowid, message_id, body);
        store
            .with_conn(|conn| rebuild_kb(conn, 1_000))
            .unwrap()
            .unwrap();
    }

    fn tick_with(
        store: &Store,
        llm: &mut ExtractionLlm<'_>,
    ) -> (TypedTickOutcome, TypedFactsTelemetry) {
        let mut telemetry = TypedFactsTelemetry::default();
        let outcome =
            typed_facts_tick(store, Some("test-model"), llm, &mut telemetry, 5_000).unwrap();
        (outcome, telemetry)
    }

    fn stamped_version(store: &Store, message_id: i64) -> Option<i64> {
        store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT typed_facts_version FROM messages WHERE message_id = ?1",
                    [message_id],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn typed_fact_rows(
        store: &Store,
        kind: &str,
    ) -> Vec<(String, Option<String>, Option<String>, String)> {
        store
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT predicate, value_date, value_number, status
                       FROM facts
                      WHERE kind = ?1 AND subject = 'someone@example.test'
                      ORDER BY id",
                )?;
                let rows = stmt.query_map([kind], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .unwrap()
    }

    fn fact_count(store: &Store) -> i64 {
        store
            .with_conn(|conn| conn.query_row("SELECT COUNT(*) FROM facts", [], |r| r.get(0)))
            .unwrap()
            .unwrap()
    }

    fn cursor(store: &Store) -> i64 {
        store
            .with_conn(|conn| state_get(conn, TYPED_CURSOR_KEY))
            .unwrap()
            .unwrap()
    }

    fn set_cursor(store: &Store, value: i64) {
        store
            .with_conn(|conn| state_set(conn, TYPED_CURSOR_KEY, value))
            .unwrap()
            .unwrap();
    }

    #[test]
    fn deadline_and_amount_candidates_store_typed_and_stamp() {
        let (store, dir) = crafted("typed-happy");
        booked_row(&store, 1, 101, BODY);
        let json = format!("[{DEADLINE},{AMOUNT}]");
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(&json));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            (
                telemetry.candidates,
                telemetry.stored,
                telemetry.parse_strict
            ),
            (2, 2, 1)
        );
        assert_eq!(
            typed_fact_rows(&store, "deadline"),
            vec![(
                "annual-report.delivery-date".to_string(),
                Some("2026-05-08".to_string()),
                None,
                "auto_accepted".to_string()
            )]
        );
        assert_eq!(
            typed_fact_rows(&store, "amount"),
            vec![(
                "account.balance".to_string(),
                None,
                Some("1840.00".to_string()),
                "auto_accepted".to_string()
            )]
        );
        let amount_value: String = store
            .with_conn(|conn| {
                conn.query_row("SELECT value FROM facts WHERE kind = 'amount'", [], |r| {
                    r.get(0)
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            amount_value, "USD 1840.00",
            "the text value composes currency code plus canonical number"
        );
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );

        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Idle, "stamped never re-claims");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A promise carries a TEXT value only — no `value_date` typed even when the phrase itself
    /// parses as a date.
    #[test]
    fn promise_stores_text_value_only_and_never_types_a_date() {
        let (store, dir) = crafted("typed-promise");
        booked_row(&store, 1, 101, BODY);
        let json = format!("[{PROMISE}]");
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(&json));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!((telemetry.candidates, telemetry.stored), (1, 1));
        assert_eq!(telemetry.refused_parse, 0);
        let rows = typed_fact_rows(&store, "promise");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "annual-report.delivery");
        let stored: (String, Option<String>) = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT value, value_date FROM facts WHERE kind = 'promise'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            stored,
            ("8 May 2026".to_string(), None),
            "a parseable date phrase still never types a value_date on a promise"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An evidence miss is terminal for that candidate — no row — and
    /// the message still stamps, so the sweep never re-asks.
    #[test]
    fn evidence_miss_refuses_stores_nothing_and_stamps() {
        let (store, dir) = crafted("typed-evidence");
        booked_row(&store, 1, 101, BODY);
        const FABRICATED: &str = r#"[{"kind":"deadline","subject":"annual-report","predicate":"delivery-date","span":"Delivery happens on 9 May 2026 at noon.","value_text":"9 May 2026"}]"#;
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(FABRICATED));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            (
                telemetry.candidates,
                telemetry.stored,
                telemetry.refused_evidence
            ),
            (1, 0, 1)
        );
        assert_eq!(fact_count(&store), 0);
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A fabricated value under a REAL body span refuses at the invented-value gate — the
    /// evidence gate alone cannot catch it.
    #[test]
    fn fabricated_value_with_real_span_refuses() {
        let (store, dir) = crafted("typed-value-gate");
        booked_row(&store, 1, 101, BODY);
        const FABRICATED: &str = r#"[{"kind":"amount","subject":"account","predicate":"balance","span":"The outstanding balance is $1,840.00.","value_text":"$999,999.00"}]"#;
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(FABRICATED));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            (
                telemetry.candidates,
                telemetry.stored,
                telemetry.typed_refused_value,
                telemetry.refused_evidence
            ),
            (1, 0, 1, 0)
        );
        assert_eq!(fact_count(&store), 0);
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A value cut out of a larger numeral refuses even though the digits occur; a standalone
    /// token passes.
    #[test]
    fn value_embedded_in_a_larger_numeral_refuses() {
        let (store, dir) = crafted("typed-value-boundary");
        booked_row(&store, 1, 101, "Reference 4980 is now closed.");
        const EMBEDDED: &str = r#"[{"kind":"amount","subject":"reference","predicate":"number","span":"Reference 4980 is now closed.","value_text":"980"}]"#;
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(EMBEDDED));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            (
                telemetry.candidates,
                telemetry.stored,
                telemetry.typed_refused_value
            ),
            (1, 0, 1)
        );
        assert_eq!(fact_count(&store), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Standalone tokens pass, digits inside larger runs refuse, currency-marked values match at
    /// punctuation boundaries, and case folds.
    #[test]
    fn value_gate_boundaries() {
        assert!(value_occurs_in_span("the balance is 980 today", "980"));
        assert!(value_occurs_in_span(
            "The outstanding balance is $1,840.00.",
            "$1,840.00"
        ));
        assert!(!value_occurs_in_span("Reference 4980 is closed", "980"));
        assert!(!value_occurs_in_span("pay 9800 now", "980"));
        assert!(!value_occurs_in_span("the balance is 980", "1,840.00"));

        // A numeral-seam slice refuses; the full numeral passes.
        assert!(!value_occurs_in_span(
            "The outstanding balance is $1,840.00.",
            "840.00"
        ));
        assert!(!value_occurs_in_span(
            "The outstanding balance is $1,840.00.",
            "40.00"
        ));
        assert!(value_occurs_in_span(
            "The outstanding balance is $1,840.00.",
            "1,840.00"
        ));
        // The CHF apostrophe seam behaves the same, straight and
        // typographic.
        assert!(!value_occurs_in_span("CHF 2'300 total", "300"));
        assert!(value_occurs_in_span("CHF 2'300 total", "2'300"));
        assert!(!value_occurs_in_span("CHF 2\u{2019}300 total", "300"));
        assert!(value_occurs_in_span(
            "CHF 2\u{2019}300 total",
            "2\u{2019}300"
        ));

        // Currency signs and trailing sentence punctuation are not seams.
        assert!(value_occurs_in_span("we received €980 today", "980"));
        assert!(value_occurs_in_span(
            "the total is 1 250,50 € today",
            "1 250,50 €"
        ));
        assert!(value_occurs_in_span("the balance is 980.", "980."));

        // Letters fold: a case-flipped echo of the span passes.
        assert!(value_occurs_in_span(
            "date limite : 8 mai 2026",
            "8 Mai 2026"
        ));
        assert!(value_occurs_in_span(
            "date limite : 8 Mai 2026",
            "8 mai 2026"
        ));
    }

    /// Two same-key candidates inside ONE message: the last candidate wins and the earlier
    /// supersedes — the entity-scoped supersede keys on the inserted row, not the message; both
    /// rows are kept.
    #[test]
    fn same_message_candidates_supersede_last_wins() {
        let (store, dir) = crafted("typed-same-message");
        ready_row(
            &store,
            1,
            101,
            "The rent was due 10 May 2026. Correction: the rent is due 8 May 2026.",
        );
        store
            .with_conn(|conn| rebuild_kb(conn, 1_000))
            .unwrap()
            .unwrap();
        let json = r#"[{"kind":"deadline","subject":"rent","predicate":"due-date","span":"The rent was due 10 May 2026.","value_text":"10 May 2026"},{"kind":"deadline","subject":"rent","predicate":"due-date","span":"the rent is due 8 May 2026.","value_text":"8 May 2026"}]"#;
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(json));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!((telemetry.candidates, telemetry.stored), (2, 2));

        let rows: Vec<(Option<String>, String)> = store
            .with_conn(|conn| {
                let mut stmt = conn.prepare("SELECT value_date, status FROM facts ORDER BY id")?;
                let rows = stmt.query_map([], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
                })?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .unwrap();
        assert_eq!(rows.len(), 2, "both candidates are kept");
        assert_eq!(
            rows,
            vec![
                (Some("2026-05-10".to_string()), "superseded".to_string()),
                (Some("2026-05-08".to_string()), "auto_accepted".to_string()),
            ],
            "exactly one live row: the later-in-array candidate"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A yearless deadline value refuses at typing — nothing stored,
    /// the rest of the array still lands.
    #[test]
    fn unparseable_deadline_value_refuses_as_parse() {
        let (store, dir) = crafted("typed-parse-refusal");
        booked_row(&store, 1, 101, BODY);
        const YEARLESS: &str = r#"[{"kind":"deadline","subject":"invoice","predicate":"due-date","span":"Please settle it by Wednesday.","value_text":"Wednesday"},{"kind":"amount","subject":"account","predicate":"balance","span":"The outstanding balance is $1,840.00.","value_text":"$1,840.00"}]"#;
        let mut llm = move |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(YEARLESS));
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            (
                telemetry.candidates,
                telemetry.stored,
                telemetry.refused_parse
            ),
            (2, 1, 1)
        );
        assert!(typed_fact_rows(&store, "deadline").is_empty());
        assert_eq!(typed_fact_rows(&store, "amount").len(), 1);
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The stamp gates the claim; an empty claim rotates the cursor above the max.
    #[test]
    fn stamped_messages_never_reclaim_and_the_cursor_rotates() {
        let (store, dir) = crafted("typed-stamp-gate");
        booked_row(&store, 1, 101, BODY);
        booked_row(&store, 2, 102, "A second body.");
        let mut llm = |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(DEADLINE_JSON));
        // Claims walk newest-first, so message 102 settles first.
        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            stamped_version(&store, 102),
            Some(TYPED_FACTS_VERSION as i64)
        );
        assert_eq!(stamped_version(&store, 101), None);

        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );

        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(
            outcome,
            TypedTickOutcome::Idle,
            "stamped rows never re-claim"
        );
        assert_eq!(
            cursor(&store),
            1,
            "the cursor rests at the last claim's floor"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Supersession through the real tick path: the later reply moves the deadline, both rows
    /// stay, and the boundary moves to the new fact's valid_from.
    #[test]
    fn later_reply_supersedes_the_earlier_deadline() {
        let (store, dir) = crafted("typed-supersede");
        ready_row(
            &store,
            1,
            101,
            "The draft will be delivered by 30 April 2026.",
        );
        ready_row(&store, 2, 102, "Update: the draft moves to 8 May 2026.");
        store
            .with_conn(|conn| rebuild_kb(conn, 1_000))
            .unwrap()
            .unwrap();
        let earlier = r#"[{"kind":"deadline","subject":"draft","predicate":"delivery-date","span":"The draft will be delivered by 30 April 2026.","value_text":"30 April 2026"}]"#;
        let later = r#"[{"kind":"deadline","subject":"draft","predicate":"delivery-date","span":"the draft moves to 8 May 2026.","value_text":"8 May 2026"}]"#;

        // The earlier message settles first: pin the cursor below its
        // rowid (claims walk newest-first).
        set_cursor(&store, 2);
        let mut llm = |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(earlier));
        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );

        // The later reply: the cursor sits at 1, so the empty claim
        // rotates above the max and the next tick claims row 2.
        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Idle);
        let mut llm = |_: &ExtractionInput, _: Option<&str>| Ok(llm_ok(later));
        let (outcome, _) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);

        let summary: Vec<(Option<String>, Option<i64>, String)> = store
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT value_date, valid_to_unix_ms, status FROM facts ORDER BY id",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?;
                rows.collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
            .unwrap();
        assert_eq!(summary.len(), 2, "history is kept, never deleted");
        assert_eq!(
            summary,
            vec![
                (
                    Some("2026-04-30".to_string()),
                    Some(1_778_198_400_000),
                    "superseded".to_string()
                ),
                (
                    Some("2026-05-08".to_string()),
                    None,
                    "auto_accepted".to_string()
                ),
            ],
            "the earlier deadline retired with its boundary at the new fact's valid_from"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// One malformed reply then a valid one still succeeds with the retry counted.
    #[test]
    fn malformed_once_retries_and_permanent_garbage_is_terminal() {
        let (store, dir) = crafted("typed-ladder");
        booked_row(&store, 1, 101, BODY);
        booked_row(&store, 2, 102, BODY);
        // Claims walk newest-first, so message 102 settles first: one
        // malformed reply, then the valid array on the retry.
        let mut calls = 0;
        let mut llm = |_: &ExtractionInput, retry: Option<&str>| {
            calls += 1;
            if retry.is_none() {
                Ok(llm_ok("not json at all"))
            } else {
                Ok(llm_ok(DEADLINE_JSON))
            }
        };
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::Stamped);
        assert_eq!((telemetry.retries, telemetry.parse_strict), (1, 1));
        assert_eq!(calls, 2);
        assert_eq!(typed_fact_rows(&store, "deadline").len(), 1);
        assert_eq!(
            stamped_version(&store, 102),
            Some(TYPED_FACTS_VERSION as i64)
        );

        let mut calls = 0;
        let mut llm = |_: &ExtractionInput, _: Option<&str>| {
            calls += 1;
            Ok(llm_ok("still not json"))
        };
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TypedTickOutcome::TerminalParse);
        assert_eq!(telemetry.terminal_parse, 1);
        assert_eq!(calls, 2, "the ladder ran both attempts");
        assert_eq!(
            stamped_version(&store, 101),
            Some(TYPED_FACTS_VERSION as i64)
        );

        let (outcome, _) = tick_with(&store, &mut |_, _| {
            panic!("terminal rows are never re-claimed")
        });
        assert_eq!(outcome, TypedTickOutcome::Idle);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
