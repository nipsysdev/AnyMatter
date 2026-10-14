//! Layer-1 extraction tick: claim ONE body-ready message per
//! invocation through a rotating mail_rowid cursor, run the LLM
//! extraction OUTSIDE the store lock, then land the facts and the
//! cursor advance in a single transaction — the body_sync claim /
//! process / write shape at a one-message cadence, so a 2s worker
//! interval spreads local-model requests instead of bursting them.
//!
//! Decisions are keyed on `message_id` in `message_extractions`: a row
//! decided at the current [`EXTRACTION_VERSION`] (extracted or
//! terminal_failed) is done; older versions and missing rows are
//! claimable again. Duplicate mailbox rows of an already-decided
//! message_id are excluded by the same predicate — the scan just skips
//! them.
//!
//! Layer 0 (deterministic miners, no model) rides this tick on a slow
//! cadence. `layer0::run` is a full-mirror scan by design; running it
//! every [`LAYER0_INTERVAL_TICKS`] invocations keeps that cost rare
//! while the counter surviving in `sync_state` keeps the cadence
//! honest across restarts.
//!
//! PRIVACY: outcomes, telemetry, and errors are fixed codes and counts
//! only — never message text, names, addresses, or model raw output.

use std::sync::LazyLock;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use super::lang::MultiKit;
use super::layer0;
use super::layer1::{
    completion_to_llm_result_noted, extract_with_retry, extraction_messages, facts_for,
    request_messages, ExtractionInput, ExtractionResult, ExtractionTelemetry, LlmCallError, LlmOk,
    EXTRACTION_VERSION,
};
use super::{mark_extraction_terminal, record_model_facts_tx, Fact};
use crate::jobs::JobPhase;
use crate::mlx::json::LadderRung;
use crate::store::ledger::{self, ClassificationKind, ClassificationSource};
use crate::store::sync::SyncError;
use crate::store::Store;

pub(crate) const EXTRACTION_CURSOR_KEY: &str = "extraction_cursor";
const LAYER0_TICK_KEY: &str = "extraction_layer0_tick";
const RETRY_STREAK_MSG_KEY: &str = "extraction_retry_streak_msg";
const RETRY_STREAK_COUNT_KEY: &str = "extraction_retry_streak_count";
/// One message per tick: at the worker's 2s interval this paces the
/// local model to roughly one request every other second.
const EXTRACTION_TICK_BATCH: usize = 1;
/// Consecutive retryable LLM attempts on one message before the tick
/// gives up on it: the streak lands a `transport` terminal failure so
/// a permanently failing call cannot starve every other message.
const EXTRACTION_MAX_RETRYABLE: i64 = 3;
pub(crate) const EXTRACTION_MAX_TOKENS: u32 = 512;
pub(crate) const EXTRACTION_TEMPERATURE: f32 = 0.0;
/// A local model under concurrent load can take long per generation;
/// the worker builds its ureq agent with this as the read timeout
/// (complete_with_messages takes timeouts from the agent).
pub(crate) const EXTRACTION_READ_TIMEOUT: Duration = Duration::from_secs(120);
/// ~5 minutes of ticks at the worker's 2s interval.
pub(crate) const LAYER0_INTERVAL_TICKS: i64 = 150;

/// What one tick did. `Retryable` wrote no decision — the cursor
/// stayed put, so the next tick re-claims the same message and the
/// streak counter climbs; at [`EXTRACTION_MAX_RETRYABLE`] consecutive
/// retryables the streak lands a `transport` terminal failure instead
/// (`TransportTerminal`), freeing the cursor for the rest of the
/// mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TickOutcome {
    Extracted,
    TerminalLength,
    TerminalParse,
    TransportTerminal,
    Retryable,
    Idle,
}

/// What a tick hands upward about the work in flight: the claimed
/// message at claim time (before the model call runs) and the fact
/// rows exactly as written. Both methods are no-ops by default, so
/// callers without a status surface pass `&mut ()`; the tick's own
/// outcomes and telemetry stay counts-only regardless of the sink.
pub(crate) trait TickEvents {
    fn claimed(&mut self, _input: &ExtractionInput) {}
    fn written(&mut self, _facts: &[Fact]) {}
}

impl TickEvents for () {}

/// The injected model call: the claimed message plus layer1's fixed
/// retry notice in, assistant content and finish-reason note out.
pub(crate) type ExtractionLlm<'a> =
    dyn FnMut(&ExtractionInput, Option<&str>) -> Result<LlmOk, LlmCallError> + 'a;

/// The message the tick claimed, fetched fully inside the claim
/// transaction so the LLM call runs with no store lock held.
struct ClaimedMessage {
    mail_rowid: i64,
    message_id: i64,
    sender: Option<String>,
    recipient: Option<String>,
    subject: Option<String>,
    body_text: String,
}

/// Fallback only: the recipients column concatenates To and Cc in
/// unspecified order, so its first token is a guess — used just when
/// to_names is unavailable.
fn first_recipient(recipients: Option<&str>) -> Option<String> {
    recipients?.split_whitespace().next().map(str::to_string)
}

/// The first To-address: to_names is a JSON object keyed by the
/// message's To recipients in envelope order (object keys keep
/// insertion order), so its first key is the person a greeting would
/// name. Only when to_names is null, empty, or unparseable does the
/// recipients-token guess apply.
fn first_to_address(to_names: Option<&str>, recipients: Option<&str>) -> Option<String> {
    to_names
        .and_then(|names| {
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(names)
                .ok()
                .and_then(|map| map.keys().next().cloned())
        })
        .or_else(|| first_recipient(recipients))
}

/// One extraction step. The LLM is injected and receives the message
/// plus layer1's fixed retry notice; `model_id` (the sidecar's loaded
/// model) is stamped on the extraction bookkeeping. `Idle` covers a
/// closed store, a drained mirror, and an empty claim after rotation.
pub(crate) fn extraction_tick<S: TickEvents>(
    store: &Store,
    model_id: Option<&str>,
    llm: &mut ExtractionLlm<'_>,
    telemetry: &mut ExtractionTelemetry,
    now_unix_ms: u64,
    events: &mut S,
) -> Result<TickOutcome, SyncError> {
    if store.ensure_open(now_unix_ms).is_err() {
        return Ok(TickOutcome::Idle);
    }
    let claimable = match store.with_conn(|conn| tick_prelude(conn, now_unix_ms)) {
        Some(result) => result?,
        None => return Ok(TickOutcome::Idle),
    };
    // Nothing claimable: skip the scan and leave the cursor stale on
    // purpose — the empty-claim rotation inside claim_one self-corrects
    // it within a tick of new work appearing.
    if !claimable {
        return Ok(TickOutcome::Idle);
    }
    let claimed = match store.with_conn(claim_one) {
        Some(Ok(Some(claimed))) => claimed,
        Some(Ok(None)) | None => return Ok(TickOutcome::Idle),
        Some(Err(e)) => return Err(e),
    };

    let mail_rowid = claimed.mail_rowid;
    let message_id = claimed.message_id;
    let input = ExtractionInput {
        message_id,
        sender: claimed.sender.clone(),
        recipients: claimed.recipient.clone(),
        subject: claimed.subject,
        body_text: claimed.body_text,
        attachment_count: 0,
    };
    events.claimed(&input);
    match extract_with_retry(&input, &mut |retry| {
        llm(&input, retry).map(|ok| {
            telemetry.note_finish(ok.note);
            ok.content
        })
    }) {
        ExtractionResult::Fatal(LlmCallError::Retryable) => {
            handle_retryable(store, message_id, mail_rowid, now_unix_ms, telemetry)
        }
        ExtractionResult::Fatal(LlmCallError::Terminal) => {
            // finish_reason=length, detected by the network adapter.
            // The truncated text cannot cross layer1's closure shape,
            // so the audit row records the code only.
            write_terminal(store, message_id, "length", None, mail_rowid, now_unix_ms)?;
            telemetry.terminal_length += 1;
            Ok(TickOutcome::TerminalLength)
        }
        ExtractionResult::ParseTerminal { raw } => {
            write_terminal(
                store,
                message_id,
                "parse",
                Some(&raw),
                mail_rowid,
                now_unix_ms,
            )?;
            telemetry.terminal_parse += 1;
            Ok(TickOutcome::TerminalParse)
        }
        ExtractionResult::Extracted(product) => {
            let facts = facts_for(message_id, claimed.sender.as_deref(), &product.output);
            write_extracted(
                store,
                message_id,
                model_id,
                &product.raw,
                &facts,
                product.output.message_type.as_deref(),
                product.output.gesture.as_deref(),
                mail_rowid,
                now_unix_ms,
            )?;
            events.written(&facts);
            telemetry.extracted += 1;
            match product.rung {
                LadderRung::Strict => telemetry.parse_strict += 1,
                LadderRung::Lenient => telemetry.parse_lenient += 1,
                LadderRung::Repaired => telemetry.parse_repaired += 1,
            }
            if product.retried {
                telemetry.retries += 1;
            }
            telemetry.fabrication_attempts += product.fabrication_attempts as u64;
            telemetry.sender_class_aliases += product.sender_class_aliases as u64;
            Ok(TickOutcome::Extracted)
        }
    }
}

/// The transport circuit breaker. A retryable outcome writes no
/// decision; instead the per-message streak counter climbs in
/// sync_state, and once it reaches [`EXTRACTION_MAX_RETRYABLE`] the
/// same transaction stamps a `transport` terminal failure plus the
/// cursor advance — the write_terminal shape. Any decisive outcome
/// (extracted, terminal) resets the streak, in its own transaction.
fn handle_retryable(
    store: &Store,
    message_id: i64,
    next_cursor: i64,
    now_unix_ms: u64,
    telemetry: &mut ExtractionTelemetry,
) -> Result<TickOutcome, SyncError> {
    let tripped = store
        .with_conn(|conn| -> Result<bool, SyncError> {
            let tx = conn.unchecked_transaction()?;
            let streak_msg = state_get(&tx, RETRY_STREAK_MSG_KEY)?;
            let count = if streak_msg == message_id {
                state_get(&tx, RETRY_STREAK_COUNT_KEY)? + 1
            } else {
                1
            };
            if count >= EXTRACTION_MAX_RETRYABLE {
                mark_extraction_terminal(
                    &tx,
                    message_id,
                    EXTRACTION_VERSION,
                    "transport",
                    None,
                    now_unix_ms,
                )?;
                state_set(&tx, EXTRACTION_CURSOR_KEY, next_cursor)?;
                reset_retry_streak(&tx)?;
                tx.commit()?;
                Ok(true)
            } else {
                state_set(&tx, RETRY_STREAK_MSG_KEY, message_id)?;
                state_set(&tx, RETRY_STREAK_COUNT_KEY, count)?;
                tx.commit()?;
                Ok(false)
            }
        })
        .transpose()?;
    if tripped == Some(true) {
        telemetry.transport_terminal += 1;
        Ok(TickOutcome::TransportTerminal)
    } else {
        Ok(TickOutcome::Retryable)
    }
}

fn reset_retry_streak(conn: &Connection) -> Result<(), SyncError> {
    state_set(conn, RETRY_STREAK_MSG_KEY, 0)?;
    state_set(conn, RETRY_STREAK_COUNT_KEY, 0)
}

/// The language judgments layer 0 mines under: the built-in FR/EN
/// composite kit, fixed for this build.
static BUILTIN_LANGUAGE_KIT: LazyLock<MultiKit> = LazyLock::new(MultiKit::fr_en);

/// Layer-0 cadence plus the cheap claimable-exists probe — both inside
/// one connection hold. Returns whether any message is claimable.
fn tick_prelude(conn: &Connection, now_unix_ms: u64) -> Result<bool, SyncError> {
    let ticks = bump_state_counter(conn, LAYER0_TICK_KEY)?;
    if layer0_due(ticks, LAYER0_INTERVAL_TICKS) {
        let counts = layer0::run(conn, &*BUILTIN_LANGUAGE_KIT, now_unix_ms)?;
        eprintln!(
            "[anymatter:store] layer0 facts (addresses={} contacts={} identity={})",
            counts.addresses_examined, counts.contact_facts, counts.own_identity_facts
        );
    }
    claimable_exists(conn)
}

/// The network adapter for layer-1 extraction: assemble the prompt
/// from layer1's own pieces (the prompt contract lives there, never
/// in callers) and translate the completion outcome through layer1's
/// noted mapping so finish anomalies stay countable.
pub(crate) fn call_extraction_llm(
    agent: &ureq::Agent,
    base_url: &str,
    model: &str,
    input: &ExtractionInput,
    retry: Option<&str>,
) -> Result<LlmOk, LlmCallError> {
    let (system, fewshots, document, extra) = extraction_messages(input, retry);
    let messages = request_messages(system, fewshots, &document, extra.as_deref());
    completion_to_llm_result_noted(crate::mlx::complete::complete_with_messages(
        agent,
        base_url,
        model,
        &messages,
        EXTRACTION_MAX_TOKENS,
        EXTRACTION_TEMPERATURE,
        false,
    ))
}

fn bump_state_counter(conn: &Connection, key: &str) -> Result<i64, SyncError> {
    let next = state_get(conn, key)? + 1;
    state_set(conn, key, next)?;
    Ok(next)
}

// clippy's suggested is_multiple_of is absent from this toolchain's
// std, so the plain remap stays.
#[allow(clippy::manual_is_multiple_of)]
fn layer0_due(ticks: i64, interval: i64) -> bool {
    interval > 0 && ticks > 0 && ticks % interval == 0
}

/// One layer-0 pass outside the tick cadence, over the built-in
/// language kit — for drains whose corpus never reaches the cadence
/// interval. None means the pass failed (closed store or SQL error);
/// callers log a fixed code.
pub(crate) fn layer0_pass(store: &Store, now_unix_ms: u64) -> Option<layer0::Layer0Counts> {
    store
        .with_conn(|conn| layer0::run(conn, &*BUILTIN_LANGUAGE_KIT, now_unix_ms))
        .and_then(|result| result.ok())
}

/// The one predicate: a message is claimable when its body is ready
/// and no extraction row has decided it (extracted or terminal_failed)
/// at the current version. Older decisions and absent rows claim;
/// `pending`-state extraction rows are undecided and claim too.
fn claimable_sql() -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM message_extractions me
                      WHERE me.message_id = m.message_id
                        AND ((me.state = 'extracted'
                              AND me.extraction_version >= {EXTRACTION_VERSION})
                          OR (me.state = 'terminal_failed'
                              AND me.extraction_version >= {EXTRACTION_VERSION})))"
    )
}

fn claimable_exists(conn: &Connection) -> Result<bool, SyncError> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages m
                        WHERE m.body_state = 'ready' AND {})",
        claimable_sql()
    );
    conn.query_row(&sql, [], |r| r.get(0))
}

/// Count of body-ready messages the claim predicate would take —
/// the drain's live remaining denominator. None when the store is
/// closed (nothing honest to report).
pub(crate) fn extraction_claimable_count(store: &Store) -> Option<u64> {
    store
        .with_conn(|conn| {
            let sql = format!(
                "SELECT COUNT(*) FROM messages m
                  WHERE m.body_state = 'ready' AND {}",
                claimable_sql()
            );
            conn.query_row(&sql, [], |r| r.get::<_, i64>(0))
        })
        .and_then(|r| r.ok())
        .map(|n| n.max(0) as u64)
}

/// Claim the single newest row below the rotating cursor. Cursor
/// semantics copied from body_sync: 0 means start above the max; an
/// empty claim rotates above the max (rowids are never reused, so
/// only newly arrived rows remain). The cursor is NOT advanced here —
/// only the outcome writes do that, atomically with their decision.
fn claim_one(conn: &Connection) -> Result<Option<ClaimedMessage>, SyncError> {
    let tx = conn.unchecked_transaction()?;
    let mut cursor = state_get(&tx, EXTRACTION_CURSOR_KEY)?;
    if cursor == 0 {
        cursor = next_after_max(&tx)?;
    }
    let sql = format!(
        "SELECT m.mail_rowid, m.message_id, m.sender, m.recipients, m.to_names, m.subject, m.body_text
           FROM messages m
          WHERE m.body_state = 'ready' AND {} AND m.mail_rowid < ?1
          ORDER BY m.mail_rowid DESC
          LIMIT ?2",
        claimable_sql()
    );
    let claimed = {
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query_map(params![cursor, EXTRACTION_TICK_BATCH as i64], |row| {
            Ok(ClaimedMessage {
                mail_rowid: row.get(0)?,
                message_id: row.get(1)?,
                sender: row.get(2)?,
                recipient: first_to_address(
                    row.get::<_, Option<String>>(4)?.as_deref(),
                    row.get::<_, Option<String>>(3)?.as_deref(),
                ),
                subject: row.get(5)?,
                body_text: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
            })
        })?;
        rows.next().transpose()?
    };
    if claimed.is_none() {
        let fresh = next_after_max(&tx)?;
        if fresh != cursor {
            state_set(&tx, EXTRACTION_CURSOR_KEY, fresh)?;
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

/// Land the model's classification words, the facts, and the cursor
/// advance. The ledger API owns its transactions (history + pointer
/// atomically per write), so the classification words land ahead of
/// the facts transaction: a crash in between leaves the message
/// claimable and the next extraction overwrites the model-sourced
/// pointer — model-after-model is a legal displacement. The
/// classification ledger is the single source of truth for type and
/// gesture — no facts rows are minted for them. The type write
/// always lands a pointer (the coverage law: the validated model
/// type, else the personal catch-all); the gesture write additionally
/// requires the model's EXPLICIT personal verdict to agree with the
/// post-decision effective type pointer, and a personal verdict that
/// claims no gesture retires a stale model-sourced gesture pointer.
#[allow(clippy::too_many_arguments)]
fn write_extracted(
    store: &Store,
    message_id: i64,
    model_id: Option<&str>,
    raw: &str,
    facts: &[Fact],
    message_type: Option<&str>,
    gesture: Option<&str>,
    next_cursor: i64,
    now_unix_ms: u64,
) -> Result<(), SyncError> {
    store
        .with_conn(|conn| {
            write_model_classification(
                conn,
                message_id,
                ClassificationKind::Type,
                message_type.unwrap_or("personal"),
                model_id,
                now_unix_ms,
            )?;
            let effective_type_is_personal = message_type == Some("personal")
                && ledger::effective_classification(conn, message_id, ClassificationKind::Type)?
                    .is_some_and(|current| current.category == "personal");
            if effective_type_is_personal {
                match gesture {
                    Some(word) => write_model_classification(
                        conn,
                        message_id,
                        ClassificationKind::Gesture,
                        word,
                        model_id,
                        now_unix_ms,
                    )?,
                    None => retire_model_gesture_pointer(conn, message_id)?,
                }
            }
            let tx = conn.unchecked_transaction()?;
            record_model_facts_tx(
                &tx,
                message_id,
                Some(message_id),
                EXTRACTION_VERSION,
                model_id,
                Some(raw),
                facts,
                now_unix_ms,
            )?;
            state_set(&tx, EXTRACTION_CURSOR_KEY, next_cursor)?;
            reset_retry_streak(&tx)?;
            tx.commit()
        })
        .transpose()?;
    Ok(())
}

/// The model's classification word lands only when the kind's pointer
/// is absent or already model-sourced: a user or rules pointer is
/// certainty the model must neither displace nor spam into history,
/// so the skip is total — no history row either.
fn write_model_classification(
    conn: &Connection,
    message_id: i64,
    kind: ClassificationKind,
    category: &str,
    model_id: Option<&str>,
    now_unix_ms: u64,
) -> Result<(), SyncError> {
    match ledger::effective_classification(conn, message_id, kind)? {
        Some(current) if current.source != "model" => {}
        _ => {
            let prompt_version = format!("layer1-v{EXTRACTION_VERSION}");
            ledger::set_classification(
                conn,
                message_id,
                kind,
                category,
                ClassificationSource::Model,
                model_id,
                Some(&prompt_version),
                None,
                now_unix_ms,
            )?;
        }
    }
    Ok(())
}

/// The no-claim half of the gesture lifecycle: a model gesture
/// pointer survives only while the effective type is personal AND the
/// latest extraction claimed one, so a personal re-extraction that
/// claims no gesture deletes the stale model-sourced pointer. User
/// and rules pointers are spared; history stays append-only.
fn retire_model_gesture_pointer(conn: &Connection, message_id: i64) -> Result<(), SyncError> {
    conn.execute(
        "DELETE FROM classification_current
          WHERE message_id = ?1 AND kind = 'gesture' AND source = 'model'",
        params![message_id],
    )?;
    Ok(())
}

fn write_terminal(
    store: &Store,
    message_id: i64,
    fail_reason: &str,
    raw_output: Option<&str>,
    next_cursor: i64,
    now_unix_ms: u64,
) -> Result<(), SyncError> {
    store
        .with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            mark_extraction_terminal(
                &tx,
                message_id,
                EXTRACTION_VERSION,
                fail_reason,
                raw_output,
                now_unix_ms,
            )?;
            state_set(&tx, EXTRACTION_CURSOR_KEY, next_cursor)?;
            reset_retry_streak(&tx)?;
            tx.commit()
        })
        .transpose()?;
    Ok(())
}

/// Extraction-backfill slot decision from SQL (the honest cumulative
/// source): total is body-ready messages deduplicated on message_id,
/// processed is decided extractions (any version — state-based
/// honesty) scoped to those same messages. Running while work remains,
/// an idempotent Done when equal, None for an empty mirror so the slot
/// stays Idle instead of flashing Done 0/0.
pub(crate) fn extraction_progress(store: &Store) -> Option<(JobPhase, u64, u64)> {
    store.with_conn(progress).and_then(|r| r.ok().flatten())
}

fn progress(conn: &Connection) -> Result<Option<(JobPhase, u64, u64)>, SyncError> {
    let total: i64 = conn.query_row(
        "SELECT COUNT(DISTINCT message_id) FROM messages WHERE body_state = 'ready'",
        [],
        |r| r.get(0),
    )?;
    if total == 0 {
        return Ok(None);
    }
    let processed: i64 = conn.query_row(
        "SELECT COUNT(*) FROM message_extractions me
          WHERE me.state IN ('extracted','terminal_failed')
            AND me.message_id IN
                (SELECT message_id FROM messages WHERE body_state = 'ready')",
        [],
        |r| r.get(0),
    )?;
    let (total, processed) = (total as u64, processed as u64);
    if processed < total {
        Ok(Some((JobPhase::Running, processed, total)))
    } else {
        Ok(Some((JobPhase::Done, total, total)))
    }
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
    use crate::store::facts::layer1::FinishNote;
    use crate::store::facts::live_facts;
    use crate::store::testutil::{crafted, llm_ok, ready_row};
    use rusqlite::params;
    use std::sync::{Arc, Mutex};

    const GOOD_JSON: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null}"#;

    fn ready_row_with_recipients(
        store: &Store,
        rowid: i64,
        message_id: i64,
        body: &str,
        recipients: &str,
        to_names: Option<&str>,
    ) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, sender, recipients, to_names,
                        subject, body_text, body_state, body_version)
                     VALUES (?1, 1, ?2, 'someone@example.test', ?3, ?4, 'A subject',
                        ?5, 'ready', 1)",
                    params![rowid, message_id, recipients, to_names, body],
                )
            })
            .unwrap()
            .unwrap();
    }

    /// A body-ready row whose subject is exactly the argument.
    fn ready_row_with_subject(
        store: &Store,
        rowid: i64,
        message_id: i64,
        body: &str,
        subject: Option<&str>,
    ) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, sender, subject,
                        body_text, body_state, body_version)
                     VALUES (?1, 1, ?2, 'someone@example.test', ?3, ?4, 'ready', 1)",
                    params![rowid, message_id, subject, body],
                )
            })
            .unwrap()
            .unwrap();
    }

    /// Make an already-decided message claimable again by rewinding
    /// its decision row's version and the rotation cursor (which the
    /// first extraction advanced past this row) — the same re-claim
    /// path a version bump takes in production.
    fn rewind_decision(store: &Store, message_id: i64) {
        store
            .with_conn(|conn| -> Result<(), SyncError> {
                conn.execute(
                    "UPDATE message_extractions SET extraction_version = 0
                      WHERE message_id = ?1",
                    [message_id],
                )?;
                state_set(conn, EXTRACTION_CURSOR_KEY, 0)
            })
            .unwrap()
            .unwrap();
    }

    fn decide(store: &Store, message_id: i64, state: &str, version: i64) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                       (message_id, state, extraction_version, created_at_unix_ms,
                        updated_at_unix_ms)
                     VALUES (?1, ?2, ?3, 1, 1)",
                    params![message_id, state, version],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn tick_with(store: &Store, llm: &mut ExtractionLlm<'_>) -> (TickOutcome, ExtractionTelemetry) {
        let mut telemetry = ExtractionTelemetry::default();
        let outcome = extraction_tick(
            store,
            Some("test-model"),
            llm,
            &mut telemetry,
            5_000,
            &mut (),
        )
        .unwrap();
        (outcome, telemetry)
    }

    /// Tick-events recorder: claimed fires with the claimed message
    /// before the model call, written fires only after the facts land.
    struct EventLog(Arc<Mutex<Vec<String>>>);

    impl TickEvents for EventLog {
        fn claimed(&mut self, input: &ExtractionInput) {
            self.0.lock().unwrap().push(format!(
                "claimed {}/{}",
                input.sender.as_deref().unwrap_or(""),
                input.subject.as_deref().unwrap_or("")
            ));
        }

        fn written(&mut self, facts: &[Fact]) {
            self.0
                .lock()
                .unwrap()
                .push(format!("written {}", facts.len()));
        }
    }

    #[test]
    fn tick_events_fire_at_claim_and_after_the_write() {
        let (store, dir) = crafted("tick-events");
        ready_row_with_subject(&store, 1, 101, "Hello,\n\nOne.", Some("Subject A"));
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut events = EventLog(log.clone());
        let llm_log = log.clone();
        let mut llm = |_: &ExtractionInput, _: Option<&str>| -> Result<LlmOk, LlmCallError> {
            llm_log.lock().unwrap().push("llm".to_string());
            Ok(llm_ok(GOOD_JSON))
        };
        let mut telemetry = ExtractionTelemetry::default();
        let outcome = extraction_tick(
            &store,
            Some("test-model"),
            &mut llm,
            &mut telemetry,
            5_000,
            &mut events,
        )
        .unwrap();
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "claimed someone@example.test/Subject A".to_string(),
                "llm".to_string(),
                "written 2".to_string(),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// state, version, fail_reason, raw_output of a message's
    /// extraction row.
    fn extraction_row(
        store: &Store,
        message_id: i64,
    ) -> (String, i64, Option<String>, Option<String>) {
        store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT state, extraction_version, fail_reason, raw_output
                       FROM message_extractions WHERE message_id = ?1",
                    [message_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn decided_count(store: &Store) -> i64 {
        store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM message_extractions", [], |r| r.get(0))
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
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT v FROM sync_state WHERE k = ?1",
                    [EXTRACTION_CURSOR_KEY],
                    |r| r.get(0),
                )
                .optional()
            })
            .unwrap()
            .unwrap()
            .unwrap_or(0)
    }

    fn progress_of(store: &Store) -> Option<(JobPhase, u64, u64)> {
        store.with_conn(progress).and_then(|r| r.ok().flatten())
    }

    fn good_llm(_: &ExtractionInput, _: Option<&str>) -> Result<LlmOk, LlmCallError> {
        Ok(llm_ok(GOOD_JSON))
    }

    /// Absent and unrecognized finish_reasons never fail a message on
    /// their own: the parse ladder still judges the content, and the
    /// anomaly lands in its own telemetry counter.
    #[test]
    fn absent_and_unrecognized_finish_reasons_still_extract_and_count() {
        let (store, _dir) = crafted("finish-anomaly-counting");
        ready_row(&store, 1, 101, "Hello,\n\nA plain body.");
        ready_row(&store, 2, 102, "Hello,\n\nAnother body.");

        let noted = |note| {
            move |_: &ExtractionInput, _: Option<&str>| {
                Ok(LlmOk {
                    content: GOOD_JSON.to_string(),
                    note,
                })
            }
        };

        let (outcome, telemetry) = tick_with(&store, &mut noted(FinishNote::Absent));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(telemetry.finish_absent, 1);
        assert_eq!(telemetry.finish_unrecognized, 0);

        let (outcome, telemetry) = tick_with(&store, &mut noted(FinishNote::Unrecognized));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(telemetry.finish_unrecognized, 1);
        assert_eq!(telemetry.finish_absent, 0);
        assert_eq!(telemetry.extracted, 1);
    }

    /// The finish-note counters are per LLM call: a first attempt
    /// with an absent label and unparseable content still counts its
    /// anomaly after the retry repairs the parse.
    #[test]
    fn finish_note_counts_per_llm_call_across_the_retry_ladder() {
        let (store, _dir) = crafted("finish-note-retry");
        ready_row(&store, 1, 101, "Hello,\n\nA plain body.");
        let mut llm = |_: &ExtractionInput, retry: Option<&str>| {
            if retry.is_none() {
                Ok(LlmOk {
                    content: "not json at all".to_string(),
                    note: FinishNote::Absent,
                })
            } else {
                Ok(llm_ok(GOOD_JSON))
            }
        };
        let (outcome, telemetry) = tick_with(&store, &mut llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(telemetry.extracted, 1);
        assert_eq!(telemetry.retries, 1);
        assert_eq!(telemetry.finish_absent, 1);
        assert_eq!(telemetry.finish_unrecognized, 0);
    }

    #[test]
    fn two_ready_messages_extract_across_ticks_then_idle() {
        let (store, dir) = crafted("extract-happy");
        ready_row(&store, 1, 101, "Hello,\n\nA plain body.");
        ready_row(&store, 2, 102, "Hello,\n\nAnother body.");
        assert_eq!(progress_of(&store), Some((JobPhase::Running, 0, 2)));

        let (outcome, telemetry) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(telemetry.extracted, 1);
        assert_eq!(telemetry.parse_strict, 1);
        assert_eq!(progress_of(&store), Some((JobPhase::Running, 1, 2)));

        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(progress_of(&store), Some((JobPhase::Done, 2, 2)));

        for message_id in [101, 102] {
            let (state, version, _, raw) = extraction_row(&store, message_id);
            assert_eq!(
                (state.as_str(), version),
                ("extracted", EXTRACTION_VERSION as i64)
            );
            assert_eq!(raw.as_deref(), Some(GOOD_JSON));
        }
        let model: Option<String> = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT model FROM message_extractions WHERE message_id = 101",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(model.as_deref(), Some("test-model"));
        assert!(
            fact_count(&store) >= 4,
            "meta facts for both messages landed"
        );
        assert_eq!(cursor(&store), 1, "advanced to the lowest processed rowid");

        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Idle);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn retryable_writes_nothing_and_retries_the_same_message() {
        let (store, dir) = crafted("extract-retryable");
        ready_row(&store, 1, 101, "Body one.");
        let (outcome, telemetry) = tick_with(&store, &mut |_, _| Err(LlmCallError::Retryable));
        assert_eq!(outcome, TickOutcome::Retryable);
        assert_eq!(telemetry.extracted, 0);
        assert_eq!(decided_count(&store), 0);
        assert_eq!(cursor(&store), 0, "no decision, no cursor move");

        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        let (state, ..) = extraction_row(&store, 101);
        assert_eq!(state, "extracted");
        assert_eq!(cursor(&store), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The transport circuit breaker: two retryables leave the message
    /// claimable, the third stamps a `transport` terminal failure and
    /// advances the cursor, and the message is never re-claimed.
    #[test]
    fn persistent_retryable_goes_transport_terminal_after_three() {
        let (store, dir) = crafted("extract-transport-terminal");
        ready_row(&store, 1, 101, "Body one.");
        let (outcome, telemetry) = tick_with(&store, &mut |_, _| Err(LlmCallError::Retryable));
        assert_eq!(outcome, TickOutcome::Retryable);
        assert_eq!(telemetry.transport_terminal, 0);
        assert_eq!(decided_count(&store), 0);
        assert_eq!(cursor(&store), 0);

        let (outcome, telemetry) = tick_with(&store, &mut |_, _| Err(LlmCallError::Retryable));
        assert_eq!(outcome, TickOutcome::Retryable);
        assert_eq!(telemetry.transport_terminal, 0);
        assert_eq!(decided_count(&store), 0);

        let (outcome, telemetry) = tick_with(&store, &mut |_, _| Err(LlmCallError::Retryable));
        assert_eq!(outcome, TickOutcome::TransportTerminal);
        assert_eq!(telemetry.transport_terminal, 1);
        let (state, version, fail_reason, raw) = extraction_row(&store, 101);
        assert_eq!(
            (state.as_str(), version, fail_reason.as_deref()),
            (
                "terminal_failed",
                EXTRACTION_VERSION as i64,
                Some("transport")
            )
        );
        assert_eq!(raw, None);
        assert_eq!(cursor(&store), 1, "the terminal write moved the cursor");

        let (outcome, _) = tick_with(&store, &mut |_, _| {
            panic!("transport-terminal rows are never re-claimed")
        });
        assert_eq!(outcome, TickOutcome::Idle);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A decisive outcome on any message resets the streak: message A
    /// retryable once, then a different message B extracts — A stays
    /// claimable and later extracts with no terminal in between.
    #[test]
    fn decisive_outcome_on_another_message_resets_the_retry_streak() {
        let (store, dir) = crafted("extract-streak-reset");
        ready_row(&store, 1, 102, "Older body.");
        ready_row(&store, 2, 101, "Newer body.");
        let (outcome, _) = tick_with(&store, &mut |_, _| Err(LlmCallError::Retryable));
        assert_eq!(outcome, TickOutcome::Retryable);

        // The claim walks newest-first, so hand-pick B by moving the
        // cursor below A's rowid.
        store
            .with_conn(|conn| state_set(conn, EXTRACTION_CURSOR_KEY, 2))
            .unwrap()
            .unwrap();
        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        let (state, ..) = extraction_row(&store, 102);
        assert_eq!(state, "extracted");
        let streak = store
            .with_conn(|conn| -> Result<(i64, i64), SyncError> {
                Ok((
                    state_get(conn, RETRY_STREAK_MSG_KEY)?,
                    state_get(conn, RETRY_STREAK_COUNT_KEY)?,
                ))
            })
            .unwrap()
            .unwrap();
        assert_eq!(streak, (0, 0), "B's decisive outcome reset the streak");

        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Idle, "empty claim rotates the cursor");
        let (outcome, telemetry) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(telemetry.transport_terminal, 0);
        let (state, _, fail_reason, _) = extraction_row(&store, 101);
        assert_eq!(
            (state.as_str(), fail_reason),
            ("extracted", None),
            "A survived the interrupted streak — no terminal"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The claimed To-address comes from to_names (envelope order);
    /// the recipients token is only the fallback when to_names is
    /// null, empty, or unparseable.
    #[test]
    fn claim_uses_first_to_address_over_recipients_concat() {
        let (store, dir) = crafted("extract-to-names");
        ready_row_with_recipients(
            &store,
            1,
            101,
            "Unparseable.",
            "a@x.example b@x.example",
            Some("{not json"),
        );
        ready_row_with_recipients(
            &store,
            2,
            102,
            "No to names.",
            "a@x.example b@x.example",
            None,
        );
        ready_row_with_recipients(
            &store,
            3,
            103,
            "Real To.",
            "a@x.example b@x.example",
            Some(r#"{"c@x.example":null}"#),
        );
        // Insertion order beats alphabetical order: without
        // serde_json's preserve_order this would surface zeta@ first.
        ready_row_with_recipients(
            &store,
            4,
            104,
            "Ordering pin.",
            "a@x.example b@x.example",
            Some(r#"{"zeta@x.example":null,"alpha@x.example":null}"#),
        );
        let mut seen: Vec<Option<String>> = Vec::new();
        let mut llm = |input: &ExtractionInput, _: Option<&str>| {
            seen.push(input.recipients.clone());
            Ok(llm_ok(GOOD_JSON))
        };
        for _ in 0..4 {
            tick_with(&store, &mut llm);
        }
        assert_eq!(
            seen.iter().map(|r| r.as_deref()).collect::<Vec<_>>(),
            vec![
                Some("zeta@x.example"),
                Some("c@x.example"),
                Some("a@x.example"),
                Some("a@x.example")
            ],
            "claims walk newest-first: to_names keys in envelope order, then token fallbacks"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn persistent_garbage_is_parse_terminal_with_raw() {
        let (store, dir) = crafted("extract-parse-terminal");
        ready_row(&store, 1, 101, "Body one.");
        let mut calls = 0;
        let (outcome, telemetry) = tick_with(&store, &mut |_, retry| {
            calls += 1;
            assert_eq!(retry.is_some(), calls == 2);
            Ok(llm_ok("not json at all"))
        });
        assert_eq!(outcome, TickOutcome::TerminalParse);
        assert_eq!(telemetry.terminal_parse, 1);
        let (state, version, fail_reason, raw) = extraction_row(&store, 101);
        assert_eq!(
            (state.as_str(), version, fail_reason.as_deref()),
            ("terminal_failed", EXTRACTION_VERSION as i64, Some("parse"))
        );
        assert_eq!(raw.as_deref(), Some("not json at all"));
        assert_eq!(cursor(&store), 1);

        let (outcome, _) = tick_with(&store, &mut |_, _| {
            panic!("terminal rows are never re-claimed")
        });
        assert_eq!(outcome, TickOutcome::Idle);
        assert_eq!(calls, 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn fatal_terminal_maps_to_length_without_raw() {
        let (store, dir) = crafted("extract-length-terminal");
        ready_row(&store, 1, 101, "Body one.");
        let (outcome, telemetry) = tick_with(&store, &mut |_, _| Err(LlmCallError::Terminal));
        assert_eq!(outcome, TickOutcome::TerminalLength);
        assert_eq!(telemetry.terminal_length, 1);
        let (state, _, fail_reason, raw) = extraction_row(&store, 101);
        assert_eq!(
            (state.as_str(), fail_reason.as_deref()),
            ("terminal_failed", Some("length"))
        );
        assert_eq!(raw, None);
        assert_eq!(cursor(&store), 1);

        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Idle);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn duplicate_message_id_rows_extract_once() {
        let (store, dir) = crafted("extract-duplicate");
        ready_row(&store, 1, 101, "Shared body.");
        ready_row(&store, 2, 101, "Shared body.");
        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(decided_count(&store), 1);

        let (outcome, _) = tick_with(&store, &mut |_, _| {
            panic!("the twin row must never be claimed")
        });
        assert_eq!(outcome, TickOutcome::Idle);
        assert_eq!(
            progress_of(&store),
            Some((JobPhase::Done, 1, 1)),
            "total dedups on message_id"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn older_version_decisions_are_claimable_again() {
        let (store, dir) = crafted("extract-reversion");
        ready_row(&store, 1, 101, "Body one.");
        decide(&store, 101, "extracted", 0);
        assert_eq!(
            progress_of(&store),
            Some((JobPhase::Done, 1, 1)),
            "a decision at any version counts as processed"
        );
        let (outcome, _) = tick_with(&store, &mut good_llm);
        assert_eq!(outcome, TickOutcome::Extracted);
        let (_, version, ..) = extraction_row(&store, 101);
        assert_eq!(version, EXTRACTION_VERSION as i64);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The claim predicate, row by row: no decision claims; decisions
    /// older than this build claim (either state); decisions at the
    /// current version never claim; pending bodies never claim. Claims
    /// walk newest-first.
    #[test]
    fn claim_predicate_table() {
        let (store, dir) = crafted("extract-predicate");
        ready_row(&store, 1, 101, "Undecided.");
        ready_row(&store, 2, 102, "Old extracted.");
        ready_row(&store, 3, 103, "Old terminal.");
        ready_row(&store, 4, 104, "Current extracted.");
        ready_row(&store, 5, 105, "Current terminal.");
        ready_row(&store, 6, 106, "Pending body.");
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'pending', body_text = NULL
                      WHERE mail_rowid = 6",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        decide(&store, 102, "extracted", 0);
        decide(&store, 103, "terminal_failed", 0);
        decide(&store, 104, "extracted", EXTRACTION_VERSION as i64);
        decide(&store, 105, "terminal_failed", EXTRACTION_VERSION as i64);

        let mut seen: Vec<i64> = Vec::new();
        let mut llm = |input: &ExtractionInput, _: Option<&str>| {
            seen.push(input.message_id);
            Ok(llm_ok(GOOD_JSON))
        };
        for _ in 0..3 {
            tick_with(&store, &mut llm);
        }
        assert_eq!(
            seen,
            vec![103, 102, 101],
            "newest first; current-version decisions and pending bodies never claim"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn layer0_due_gates_on_interval_multiples() {
        assert!(layer0_due(150, 150));
        assert!(layer0_due(300, 150));
        assert!(!layer0_due(0, 150));
        assert!(!layer0_due(1, 150));
        assert!(!layer0_due(149, 150));
    }

    /// When the cadence counter lands on the interval, layer0 runs
    /// inside the tick even with nothing left to extract.
    #[test]
    fn layer0_runs_when_due_and_lands_facts() {
        let (store, dir) = crafted("extract-layer0");
        // Two sightings of one sender name: layer0 promotes contact
        // names only across distinct messages.
        ready_row(&store, 1, 101, "Hello,\n\nA body.");
        ready_row(&store, 2, 102, "Hello,\n\nAnother body.");
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET sender_name = 'Marie Curie'
                      WHERE message_id IN (101, 102)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        tick_with(&store, &mut good_llm);
        tick_with(&store, &mut good_llm);
        assert_eq!(
            progress_of(&store),
            Some((JobPhase::Done, 2, 2)),
            "nothing left to extract"
        );

        store
            .with_conn(|conn| state_set(conn, LAYER0_TICK_KEY, LAYER0_INTERVAL_TICKS - 1))
            .unwrap()
            .unwrap();
        let (outcome, _) = tick_with(&store, &mut |_, _| {
            panic!("no message should be claimed on an idle tick")
        });
        assert_eq!(outcome, TickOutcome::Idle);
        let counter = store
            .with_conn(|conn| state_get(conn, LAYER0_TICK_KEY))
            .unwrap()
            .unwrap();
        assert_eq!(counter, LAYER0_INTERVAL_TICKS);
        let contacts = store
            .with_conn(|conn| live_facts(conn, "contact_name", "someone@example.test"))
            .unwrap()
            .unwrap();
        assert!(
            !contacts.is_empty(),
            "layer0 landed a display-name fact on its cadence"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn extraction_progress_math_including_empty() {
        let (store, dir) = crafted("extract-progress");
        assert_eq!(progress_of(&store), None, "empty mirror stays Idle");
        ready_row(&store, 1, 101, "One.");
        assert_eq!(progress_of(&store), Some((JobPhase::Running, 0, 1)));
        // A decision for a message that is not body-ready never counts
        // against the ready-message domain.
        decide(&store, 999, "extracted", EXTRACTION_VERSION as i64);
        assert_eq!(
            progress_of(&store),
            Some((JobPhase::Running, 0, 1)),
            "processed stays scoped to body-ready messages"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The drain's live denominator: claimable counts ready messages
    /// with no current-version decision, and drops each one as the
    /// tick settles it.
    #[test]
    fn claimable_count_tracks_ready_undecided_messages() {
        let (store, dir) = crafted("extract-claimable-count");
        assert_eq!(extraction_claimable_count(&store), Some(0));
        ready_row(&store, 1, 101, "One.");
        ready_row(&store, 2, 102, "Two.");
        ready_row(&store, 3, 103, "Three.");
        assert_eq!(extraction_claimable_count(&store), Some(3));
        // An older-version decision stays claimable; a current-version
        // terminal decision does not.
        decide(&store, 101, "extracted", EXTRACTION_VERSION as i64 - 1);
        assert_eq!(extraction_claimable_count(&store), Some(3));
        decide(&store, 102, "terminal_failed", EXTRACTION_VERSION as i64);
        assert_eq!(extraction_claimable_count(&store), Some(2));
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(GOOD_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(extraction_claimable_count(&store), Some(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- classification ledger writes from the extraction path ----

    const TYPED_JSON: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"personal","gesture":"thank-you"}"#;
    const TYPED_NO_GESTURE_JSON: &str = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"personal"}"#;

    fn current_of(
        store: &Store,
        message_id: i64,
        kind: ClassificationKind,
    ) -> Option<(String, String)> {
        store
            .with_conn(|conn| ledger::effective_classification(conn, message_id, kind))
            .unwrap()
            .unwrap()
            .map(|current| (current.category, current.source))
    }

    fn history_of(
        store: &Store,
        message_id: i64,
        kind: ClassificationKind,
    ) -> Vec<ledger::ClassificationRecord> {
        store
            .with_conn(|conn| ledger::history(conn, message_id, kind))
            .unwrap()
            .unwrap()
    }

    fn prestamp(
        store: &Store,
        kind: ClassificationKind,
        category: &str,
        source: ClassificationSource,
    ) {
        store
            .with_conn(|conn| {
                ledger::set_classification(
                    conn, 101, kind, category, source, None, None, None, 1_000,
                )
            })
            .unwrap()
            .unwrap();
    }

    #[test]
    fn model_type_and_gesture_writes_land_in_the_ledger() {
        let (store, dir) = crafted("extract-classify-model");
        ready_row(&store, 1, 101, "Thanks so much for your help!");
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string()))
        );
        let expected_prompt_version = format!("layer1-v{EXTRACTION_VERSION}");
        for kind in [ClassificationKind::Type, ClassificationKind::Gesture] {
            let rows = history_of(&store, 101, kind);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].source, "model");
            assert_eq!(rows[0].model_id.as_deref(), Some("test-model"));
            assert_eq!(
                rows[0].prompt_version.as_deref(),
                Some(expected_prompt_version.as_str())
            );
            assert_eq!(rows[0].confidence, None);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rules_type_pointer_skips_the_model_write_entirely() {
        let (store, dir) = crafted("extract-classify-rules");
        ready_row(&store, 1, 101, "Thanks so much for your help!");
        prestamp(
            &store,
            ClassificationKind::Type,
            "newsletter",
            ClassificationSource::Rules,
        );
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("newsletter".to_string(), "rules".to_string())),
            "pointer unchanged"
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Type).len(),
            1,
            "the skipped model write appended no history row"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_type_pointer_skips_the_model_write_entirely() {
        let (store, dir) = crafted("extract-classify-user");
        ready_row(&store, 1, 101, "Thanks so much for your help!");
        prestamp(
            &store,
            ClassificationKind::Type,
            "personal",
            ClassificationSource::User,
        );
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "user".to_string())),
            "pointer unchanged even when the model agrees"
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Type).len(),
            1,
            "the skipped model write appended no history row"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A gesture rides only a type pointer that reads personal: a
    /// rules-held verdict must never carry a model gesture, even when
    /// the model's own verdict was personal.
    #[test]
    fn gesture_blocked_when_effective_type_is_not_personal() {
        let (store, dir) = crafted("extract-classify-gesture-gate");
        ready_row_with_subject(&store, 1, 101, "Thanks so much for your help!", None);
        prestamp(
            &store,
            ClassificationKind::Type,
            "newsletter",
            ClassificationSource::Rules,
        );
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("newsletter".to_string(), "rules".to_string()))
        );
        assert_eq!(current_of(&store, 101, ClassificationKind::Gesture), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The coverage law: a model output with no type still lands
    /// exactly one type pointer — personal, model-sourced — and no
    /// gesture.
    #[test]
    fn missing_type_defaults_to_personal_pointer() {
        let (store, dir) = crafted("extract-classify-default");
        ready_row(&store, 1, 101, "Thanks so much!");
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(GOOD_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(current_of(&store, 101, ClassificationKind::Gesture), None);
        let rows = history_of(&store, 101, ClassificationKind::Type);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].category, "personal");
        assert_eq!(rows[0].source, "model");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The default-value branch of the same precedence path: no type
    /// in the model output and a rules pointer already holding the
    /// message — the personal catch-all write is skipped entirely.
    #[test]
    fn missing_type_default_skips_write_under_rules_pointer() {
        let (store, dir) = crafted("extract-classify-default-rules");
        ready_row(&store, 1, 101, "Thanks so much!");
        prestamp(
            &store,
            ClassificationKind::Type,
            "mailing-list",
            ClassificationSource::Rules,
        );
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(GOOD_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("mailing-list".to_string(), "rules".to_string())),
            "pointer unchanged"
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Type).len(),
            1,
            "the skipped default write appended no history row"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A non-personal model type never writes a gesture — with a
    /// rules mailing-list pointer already in place, the type stays
    /// rules and the gesture never lands.
    #[test]
    fn non_personal_model_type_never_writes_gesture() {
        let (store, dir) = crafted("extract-classify-nonpersonal");
        ready_row_with_subject(&store, 1, 101, "Digest body words.", None);
        prestamp(
            &store,
            ClassificationKind::Type,
            "mailing-list",
            ClassificationSource::Rules,
        );
        let typed = r#"{"language":"en","sender_class":"newsletter","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"mailing-list","gesture":"thank-you"}"#;
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(typed)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("mailing-list".to_string(), "rules".to_string()))
        );
        assert_eq!(current_of(&store, 101, ClassificationKind::Gesture), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The owner's canonical gesture case: a thread reply whose
    /// subject names real matter but whose body adds nothing but the
    /// gesture — type personal and the gesture both land.
    #[test]
    fn gesture_written_when_subject_present() {
        let (store, dir) = crafted("extract-classify-gesture-subject");
        ready_row_with_subject(&store, 1, 101, "Merci !", Some("RE: contrat de location"));
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string()))
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Gesture).len(),
            1,
            "the gesture write landed exactly one history row"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gesture_lands_when_subject_absent() {
        let (store, dir) = crafted("extract-classify-gesture-nosubject");
        ready_row_with_subject(&store, 1, 101, "Thanks so much for your help!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string()))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A personal verdict with no gesture word in the model output
    /// lands the type pointer and nothing on the gesture axis.
    #[test]
    fn personal_without_gesture_writes_no_gesture_pointer() {
        let (store, dir) = crafted("extract-classify-gesture-none");
        ready_row(&store, 1, 101, "Thanks so much for your help!");
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_NO_GESTURE_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(current_of(&store, 101, ClassificationKind::Gesture), None);
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Gesture).len(),
            0
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A type revision out of the personal band retires the old
    /// model-sourced gesture pointer; the append-only history keeps
    /// every row.
    #[test]
    fn type_revision_clears_stale_model_gesture_pointer() {
        let (store, dir) = crafted("extract-classify-gesture-stale-clear");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string()))
        );

        rewind_decision(&store, 101);
        let newsletter = r#"{"language":"en","sender_class":"newsletter","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"newsletter"}"#;
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(newsletter)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("newsletter".to_string(), "model".to_string())),
            "the type pointer moved with the revised verdict"
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            None,
            "the stale model gesture pointer is gone"
        );
        let rows = history_of(&store, 101, ClassificationKind::Gesture);
        assert_eq!(rows.len(), 1, "gesture history rows stay append-only");
        assert_eq!(rows[0].category, "thank-you");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The stale-clear never touches a user-sourced gesture pointer.
    #[test]
    fn type_revision_spares_user_sourced_gesture_pointer() {
        let (store, dir) = crafted("extract-classify-gesture-stale-user");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        prestamp(
            &store,
            ClassificationKind::Gesture,
            "well-wishes",
            ClassificationSource::User,
        );

        rewind_decision(&store, 101);
        let newsletter = r#"{"language":"en","sender_class":"newsletter","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"newsletter"}"#;
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(newsletter)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("newsletter".to_string(), "model".to_string()))
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("well-wishes".to_string(), "user".to_string())),
            "a user gesture survives the non-personal revision"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A user-corrected type pointer stands against a later model
    /// re-extraction: the model write is skipped entirely, so the
    /// primitive's gesture clear never fires and the user's personal
    /// verdict keeps its gesture. The same primitive DOES clear a
    /// model gesture when the user later lands a non-personal type,
    /// and a user-sourced gesture survives that clear.
    #[test]
    fn user_type_correction_skips_the_model_write_and_owns_the_gesture_clear() {
        let (store, dir) = crafted("extract-classify-user-type-stands");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string()))
        );

        prestamp(
            &store,
            ClassificationKind::Type,
            "personal",
            ClassificationSource::User,
        );
        rewind_decision(&store, 101);
        let newsletter = r#"{"language":"en","sender_class":"newsletter","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"newsletter"}"#;
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(newsletter)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "user".to_string())),
            "the user pointer is undisplaced"
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Type).len(),
            2,
            "the skipped model write appended no history row"
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string())),
            "no gesture clear fires — the user's correction stands"
        );

        prestamp(
            &store,
            ClassificationKind::Type,
            "receipt",
            ClassificationSource::User,
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            None,
            "the primitive's clear retires the stale model gesture"
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Gesture).len(),
            1,
            "gesture history stays append-only through the clear"
        );

        prestamp(
            &store,
            ClassificationKind::Gesture,
            "well-wishes",
            ClassificationSource::User,
        );
        prestamp(
            &store,
            ClassificationKind::Type,
            "newsletter",
            ClassificationSource::User,
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("well-wishes".to_string(), "user".to_string())),
            "a user gesture survives the primitive's clear"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Personal across re-extraction: a new gesture word displaces the
    /// old pointer and both rows land in history.
    #[test]
    fn personal_re_extraction_updates_gesture_pointer_normally() {
        let (store, dir) = crafted("extract-classify-gesture-refresh");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        rewind_decision(&store, 101);
        let congrats = r#"{"language":"en","sender_class":"person","salutation_name":null,"signature_name":null,"topics":null,"transaction_kind":null,"type":"personal","gesture":"congratulations"}"#;
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(congrats)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("congratulations".to_string(), "model".to_string()))
        );
        let rows = history_of(&store, 101, ClassificationKind::Gesture);
        assert_eq!(
            rows.iter()
                .map(|row| row.category.as_str())
                .collect::<Vec<_>>(),
            vec!["thank-you", "congratulations"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The no-claim half of the lifecycle: a personal re-extraction
    /// that claims no gesture deletes the stale model-sourced pointer
    /// while history stays append-only.
    #[test]
    fn personal_re_extraction_without_gesture_clears_stale_model_gesture() {
        let (store, dir) = crafted("extract-classify-gesture-null-clear");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string()))
        );

        rewind_decision(&store, 101);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_NO_GESTURE_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Type),
            Some(("personal".to_string(), "model".to_string()))
        );
        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            None,
            "the personal+no-gesture re-extraction retired the stale model pointer"
        );
        let rows = history_of(&store, 101, ClassificationKind::Gesture);
        assert_eq!(rows.len(), 1, "gesture history rows stay append-only");
        assert_eq!(rows[0].category, "thank-you");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The no-claim clear never touches a user-sourced gesture
    /// pointer.
    #[test]
    fn personal_re_extraction_without_gesture_spares_user_gesture() {
        let (store, dir) = crafted("extract-classify-gesture-null-user");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        prestamp(
            &store,
            ClassificationKind::Gesture,
            "well-wishes",
            ClassificationSource::User,
        );

        rewind_decision(&store, 101);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_NO_GESTURE_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("well-wishes".to_string(), "user".to_string())),
            "a user gesture survives the personal no-claim re-extraction"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Round trip through the clear: after a no-gesture re-extraction
    /// removed the pointer, a later thank-you extraction writes it
    /// fresh.
    #[test]
    fn gesture_pointer_written_fresh_after_null_re_extraction() {
        let (store, dir) = crafted("extract-classify-gesture-fresh");
        ready_row_with_subject(&store, 1, 101, "Thanks so much!", None);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_NO_GESTURE_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);
        assert_eq!(current_of(&store, 101, ClassificationKind::Gesture), None);

        rewind_decision(&store, 101);
        let (outcome, _) = tick_with(&store, &mut |_, _| Ok(llm_ok(TYPED_JSON)));
        assert_eq!(outcome, TickOutcome::Extracted);

        assert_eq!(
            current_of(&store, 101, ClassificationKind::Gesture),
            Some(("thank-you".to_string(), "model".to_string())),
            "the pointer is written fresh"
        );
        assert_eq!(
            history_of(&store, 101, ClassificationKind::Gesture).len(),
            1
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
