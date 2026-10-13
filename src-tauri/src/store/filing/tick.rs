//! The filing tick: claim ONE conversation per invocation through the
//! cold-start scheduler, run the single assign-or-create LLM call
//! OUTSIDE the store lock, then land the ledger writes, the
//! observations, and the bookkeeping in one transaction — the
//! `extraction_tick` claim / process / write shape at a
//! one-conversation cadence.
//!
//! CLAIM (one transaction, no LLM): load or initialize
//! `filing_anchor_ms` (once, at the first tick that sees mail = max
//! COALESCE(date_sent, date_received); never recomputed), scan the
//! claimable set (every conversation — mirrored, import-band, and
//! unthreaded singletons alike — with ≥1 unfiled body-ready message),
//! sniff each claimable member's class through `automated::load`
//! (any human member makes the conversation human), hand the cards to
//! `ordering::next_conversation`, and persist the mutated
//! `SchedulerState` in the same transaction.
//!
//! PERSISTENCE CHOICES: the scheduler's pick counter lives under
//! `filing_cursor` (the pattern position IS the cursor); the wait
//! counters — decision history a snapshot cannot re-derive — live
//! under `filing_wait_<conversation_id>` rows pruned to the claimable
//! set on every decision. All of it sits in `sync_state`, which a
//! mail rebuild wipes: after a wipe the anchor re-inits once and
//! aging restarts from zero, deterministically. The transport breaker
//! mirrors extraction exactly: `filing_retry_streak_conv` /
//! `filing_retry_streak_count`, 3 consecutive retryables on one
//! conversation stamp `terminal_failed` with fail_reason `transport`
//! for its claimable messages, and any decisive outcome resets the
//! streak. Defers budget by cause: a send-back while a settleable
//! member's extraction row is still undecided (its body ready, or
//! still pending while the first sync's insert batches drain) is
//! first-sync backlog — it never creates a window and refreshes an
//! existing one to now, while every other undecided send-back
//! (a gate wedge extraction can never settle, a vanished row, an
//! internal error) touches `filing_defer_since:{id}` — a window older
//! than
//! [`FILING_DEFER_BUDGET`] stamps `defer` terminal failures for the
//! claimable members (reported as `DeferTerminal`), and any decisive
//! outcome clears the key. A member whose body can never settle keeps
//! its conversation un-filable, so live mail arriving in that thread
//! ages toward the defer stamp from the last activity. Keys of conversations no longer in the
//! claimable set are pruned with the scheduler state, so a reused
//! conversation id never inherits a stale window as an instant stamp.
//!
//! SINGLETON KEY LAW: an unthreaded message (conversation_id NULL or
//! ≤ 0 — the mirror's shape; imports always carry band ids) is its
//! own conversation keyed `-ABS(message_id)`, negative so it can
//! never collide with real or import-band conversation ids; the kb
//! ledger stores that same key, so replay reproduces the membership.
//!
//! LEDGER: matters move only through the kb writer APIs
//! (`create_matter_tx` / `file_matter_tx`, `KbSource::Model`) — the
//! kb layer's suppression law (a user unfile beats a later model
//! file) is the enforcement point and is relied upon as-is. The
//! conversation still records a pipeline decision (message_filings
//! filed) when the kb layer suppresses the membership: the user's
//! word wins the ledger, the pipeline never re-asks. Observations go
//! through the write-verified `kb::facts` seam as
//! kind `entity_mention`, predicate = the observation kind
//! (name/org/address), subject = the starter's sender address
//! resolved through the alias book — a span or subject that fails
//! re-verification is dropped and counted, never fatal, and the
//! model's single-message mentions deliberately do NOT feed the
//! contact-name survivorship tiers.
//!
//! PRIVACY: this module's outcomes, logs, and errors are fixed codes
//! and counts only; the one storage-error log line adds the
//! conversation id and the storage error string — schema-level text,
//! never message-derived content. That error line's message-freedom
//! depends on `search()` in src/store/search.rs discarding the
//! first, content-bearing MATCH error and surfacing only the
//! safe-query failure. Sender, subject,
//! and matter names surface only in the pipeline status payload a
//! local driver pulls.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use super::automated::{is_automated, load as load_sniff};
use super::candidates::{self, ConversationSnapshot};
use super::llm::{
    assign_with_retry, CandidateMatter, ConversationSummary, FilingDecision, FilingLlm,
    FilingResult,
};
use super::ordering::{next_conversation, ConversationCard, SchedulerState};
use crate::store::facts::layer1::{LlmCallError, KIND_MESSAGE_META, PREDICATE_SENDER_CLASS};
use crate::store::facts::{EvidenceSpan, FactSource};
use crate::store::kb::facts::{record_verified_fact_tx, Polarity, VerifiedFactIn};
use crate::store::kb::matters::{create_matter_tx, file_matter_tx, KbSource};
use crate::store::schema::{FILING_ANCHOR_MS_KEY, FILING_CURSOR_KEY, FILING_VERSION};
use crate::store::sync::SyncError;
use crate::store::Store;

const WAIT_KEY_PREFIX: &str = "filing_wait_";
const RETRY_STREAK_CONV_KEY: &str = "filing_retry_streak_conv";
const RETRY_STREAK_COUNT_KEY: &str = "filing_retry_streak_count";
const DEFER_SINCE_KEY_PREFIX: &str = "filing_defer_since:";
/// Consecutive retryable LLM attempts on one conversation before the
/// tick gives up on it: the streak lands a `transport` terminal
/// failure for the conversation's claimable messages so a permanently
/// failing call cannot starve the rest of the mirror.
const FILING_MAX_RETRYABLE: i64 = 3;
/// Wall-clock budget per conversation for ticks that defer without
/// deciding: once the conversation's defer window ages past this, its
/// claimable members stamp `terminal_failed`/`defer` and the drain
/// moves on. Backlog defers — a settleable member's extraction row
/// still undecided — never create the window and refresh an existing
/// one to now, so the budget ages from the last sign of progress.
/// Ask-pause time
/// counts toward
/// the budget by design — the window is real time, not
/// pause-adjusted.
pub(crate) const FILING_DEFER_BUDGET: Duration = Duration::from_secs(5 * 60);
const MS_PER_DAY: i64 = 86_400_000;
/// The summary's To line carries at most this many addresses (the
/// prompt document enforces the same cap again).
const MAX_SUMMARY_TO: usize = 5;

/// What one tick did. `Retryable` wrote no decision — the
/// conversation stayed claimable, so the next tick re-claims it and
/// the streak counter climbs; at [`FILING_MAX_RETRYABLE`] consecutive
/// retryables the streak lands a `transport` terminal failure instead
/// (`TransportTerminal`), freeing the scheduler for the rest of the
/// mirror. A defer-budget stamp is decisive the same way and reports
/// `DeferTerminal` — decisive but transport-streak-neutral: consumers
/// reset their streak on it like any decisive outcome and never
/// increment toward a transport abort.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilingOutcome {
    Filed {
        conversation_id: i64,
        matter_id: i64,
        created: bool,
    },
    /// The gate declined a matter: machine mail with no stated tie to
    /// any candidate, or a human subject-less gesture. No matter was
    /// created or joined; the decision is final for this filing
    /// version (the rows land in state `tags_only`).
    TagsOnly {
        conversation_id: i64,
    },
    TerminalLength,
    TerminalParse,
    TransportTerminal,
    /// A defer-budget stamp: the conversation's claimable members
    /// landed `defer` terminal failures, so the outcome is decisive
    /// for every consumer — but unlike [`FilingOutcome::TransportTerminal`]
    /// it never counts toward a transport-streak abort.
    DeferTerminal,
    Retryable,
    Idle {
        /// The conversation this tick deferred, when the idle is a
        /// deferral; every other idle source carries none. The
        /// drain's stall heartbeat names it.
        deferred: Option<i64>,
    },
}

/// The conversation the claim picked: its scheduler key plus the
/// claimable member message ids (deduplicated — bookkeeping is keyed
/// on message_id).
struct ClaimedConversation {
    conversation_id: i64,
    message_ids: Vec<i64>,
}

/// Everything the LLM stage and the write stage need, fetched in one
/// lock hold with no model in flight.
struct PromptInputs {
    summary: ConversationSummary,
    candidates: Vec<CandidateMatter>,
    starter_message_id: i64,
    starter_date_ms: i64,
}

struct StarterRow {
    subject: Option<String>,
    sender: Option<String>,
    sender_name: Option<String>,
    to: Vec<String>,
    body_text: String,
    date_ms: i64,
}

/// One filing step. The LLM is injected and receives the assembled
/// request; `model_id` (the sidecar's loaded model) is stamped on the
/// observation facts. `yield_flag` mirrors `MlxServer::extraction_yield`:
/// background filing never competes with a user-facing ask. `Idle`
/// covers a closed store, a paused tick, a drained mirror, an empty
/// claim, and a deferral still inside its budget.
pub(crate) fn filing_tick(
    store: &Store,
    model_id: Option<&str>,
    llm: &mut FilingLlm<'_>,
    yield_flag: &dyn Fn() -> bool,
    now_unix_ms: u64,
) -> Result<FilingOutcome, SyncError> {
    filing_tick_with_budget(
        store,
        model_id,
        llm,
        yield_flag,
        now_unix_ms,
        FILING_DEFER_BUDGET,
    )
}

/// [`filing_tick`] with the defer budget injected — the seam drains
/// and tests use to run the budget at test speed; the public path
/// passes [`FILING_DEFER_BUDGET`].
pub(crate) fn filing_tick_with_budget(
    store: &Store,
    model_id: Option<&str>,
    llm: &mut FilingLlm<'_>,
    yield_flag: &dyn Fn() -> bool,
    now_unix_ms: u64,
    defer_budget: Duration,
) -> Result<FilingOutcome, SyncError> {
    if store.ensure_open(now_unix_ms).is_err() {
        return Ok(FilingOutcome::Idle { deferred: None });
    }
    if yield_flag() {
        return Ok(FilingOutcome::Idle { deferred: None });
    }
    let claimed = match store.with_conn(claim) {
        Some(Ok(Some(claimed))) => claimed,
        Some(Ok(None)) | None => return Ok(FilingOutcome::Idle { deferred: None }),
        Some(Err(e)) => return Err(e),
    };

    let inputs = match store.with_conn(|conn| build_prompt_inputs(conn, &claimed)) {
        Some(Ok(PromptOutcome::Ready(inputs))) => *inputs,
        Some(Ok(PromptOutcome::Defer(cause))) => {
            return handle_defer(store, &claimed, cause, defer_budget, now_unix_ms);
        }
        // A closed store never anchors: the same treatment as the
        // ensure_open and claim paths above.
        None => return Ok(FilingOutcome::Idle { deferred: None }),
        // An internal error must never read as a clean empty claim:
        // defer exactly as before, but leave the one-line trace.
        Some(Err(error)) => {
            eprintln!(
                "{}",
                prompt_input_error_line(claimed.conversation_id, &error)
            );
            return handle_defer(
                store,
                &claimed,
                DeferCause::Internal,
                defer_budget,
                now_unix_ms,
            );
        }
    };

    match assign_with_retry(&inputs.summary, &inputs.candidates, llm) {
        FilingResult::Fatal(LlmCallError::Retryable) => {
            handle_retryable(store, &claimed, now_unix_ms)
        }
        FilingResult::Fatal(LlmCallError::Terminal) => {
            // finish_reason=length, detected by the network adapter;
            // the truncated text never crosses the closure shape, so
            // only the fixed code is recorded.
            write_terminal(store, &claimed, "length", now_unix_ms)?;
            Ok(FilingOutcome::TerminalLength)
        }
        FilingResult::ParseTerminal { .. } => {
            // message_filings has no raw-output column by design (the
            // parse ladder already consumed its retry): the fixed
            // fail_reason is the whole audit row.
            write_terminal(store, &claimed, "parse", now_unix_ms)?;
            Ok(FilingOutcome::TerminalParse)
        }
        FilingResult::Decided(product) => write_filed(
            store,
            model_id,
            &claimed,
            &inputs,
            product.decision,
            product.dropped_observations,
            now_unix_ms,
        ),
    }
}

/// The readiness predicate every filing query shares: the bodies the
/// claim scan and the pending count can take. Ready-only on purpose —
/// only the backlog classifier widens, to [`BODY_SETTLEABLE_SQL`].
const BODY_READY_SQL: &str = "m.deleted = 0 AND m.body_state = 'ready'";

/// The backlog classifier's settleability predicate: the body states
/// body sync still owns — 'ready' once synced, 'pending' until sync
/// settles the row — so an undecided extraction row on either state
/// may settle any tick. Only 'unavailable', 'skipped_deleted', and
/// unknown values are non-settleable and age to the defer stamp.
const BODY_SETTLEABLE_SQL: &str = "m.deleted = 0 AND m.body_state IN ('ready', 'pending')";

/// The claim transaction: anchor init, claimable-set scan, scheduler
/// decision, scheduler-state persist — one commit, no LLM.
fn claim(conn: &Connection) -> Result<Option<ClaimedConversation>, SyncError> {
    let tx = conn.unchecked_transaction()?;
    let stored_anchor: Option<i64> = tx
        .query_row(
            "SELECT v FROM sync_state WHERE k = ?1",
            params![FILING_ANCHOR_MS_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let anchor_ms = match stored_anchor {
        Some(anchor) => anchor,
        None => {
            let Some(anchor) = max_message_date(&tx)? else {
                return Ok(None);
            };
            state_set(&tx, FILING_ANCHOR_MS_KEY, anchor)?;
            anchor
        }
    };

    let mut scan: HashMap<i64, (i64, BTreeSet<i64>)> = HashMap::new();
    {
        let sql = format!(
            "SELECT CASE WHEN m.conversation_id IS NULL OR m.conversation_id <= 0
                         THEN -ABS(m.message_id) ELSE m.conversation_id END AS conv,
                    m.message_id,
                    COALESCE(m.date_sent, m.date_received, 0)
               FROM messages m
              WHERE {BODY_READY_SQL} AND {}",
            unfiled_sql()
        );
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let conversation: i64 = row.get(0)?;
            let message_id: i64 = row.get(1)?;
            let date_ms: i64 = row.get(2)?;
            let entry = scan
                .entry(conversation)
                .or_insert((i64::MIN, BTreeSet::new()));
            entry.0 = entry.0.max(date_ms);
            entry.1.insert(message_id);
        }
    }

    let mut cards: Vec<ConversationCard> = Vec::with_capacity(scan.len());
    for (conversation_id, (newest_date_ms, message_ids)) in &scan {
        // Any human member makes the conversation human; an automated
        // verdict cannot short-circuit the scan, a human one can.
        // Scheduling lanes use this sniff-only flag for pickup order;
        // the gate's menu uses the broader fact-augmented signal —
        // lanes stay sniff-only so ordering never shifts when
        // extraction facts land.
        let mut human = false;
        for message_id in message_ids {
            let sniff = load_sniff(&tx, *message_id);
            if !is_automated(&sniff.headers()) {
                human = true;
                break;
            }
        }
        cards.push(ConversationCard {
            conversation_id: *conversation_id,
            newest_date_ms: *newest_date_ms,
            human,
            claimable: true,
        });
    }

    let mut state = load_scheduler_state(&tx)?;
    let picked = next_conversation(&cards, anchor_ms, &mut state);
    let claimable: BTreeSet<i64> = scan.keys().copied().collect();
    persist_scheduler_state(&tx, &state, &claimable)?;
    tx.commit()?;

    Ok(picked.and_then(|conversation_id| {
        scan.into_iter().find(|(id, _)| *id == conversation_id).map(
            |(conversation_id, (_, message_ids))| ClaimedConversation {
                conversation_id,
                message_ids: message_ids.into_iter().collect(),
            },
        )
    }))
}

/// The one predicate: a message is claimable when its body is ready
/// and no filing row has decided it (filed, tags_only, or
/// terminal_failed) at the current version. Older decisions and
/// absent rows claim; `pending` rows are undecided and claim too.
fn unfiled_sql() -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM message_filings mf
                      WHERE mf.message_id = m.message_id
                        AND ((mf.state IN ('filed','tags_only') AND mf.filing_version >= {FILING_VERSION})
                          OR (mf.state = 'terminal_failed'
                              AND mf.filing_version >= {FILING_VERSION})))"
    )
}

fn max_message_date(conn: &Connection) -> Result<Option<i64>, SyncError> {
    conn.query_row(
        "SELECT MAX(COALESCE(date_sent, date_received, 0)) FROM messages WHERE deleted = 0",
        [],
        |r| r.get(0),
    )
}

fn load_scheduler_state(conn: &Connection) -> Result<SchedulerState, SyncError> {
    let picks = state_get(conn, FILING_CURSOR_KEY)?;
    let mut waits = BTreeMap::new();
    let mut stmt = conn.prepare("SELECT k, v FROM sync_state WHERE k LIKE ?1")?;
    let pattern = format!("{WAIT_KEY_PREFIX}%");
    let mut rows = stmt.query(params![pattern])?;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let wait: i64 = row.get(1)?;
        if let Some(id) = key
            .strip_prefix(WAIT_KEY_PREFIX)
            .and_then(|suffix| suffix.parse::<i64>().ok())
        {
            waits.insert(id, wait.max(0) as u64);
        }
    }
    Ok(SchedulerState {
        picks: picks.max(0) as u64,
        waits,
    })
}

fn persist_scheduler_state(
    conn: &Connection,
    state: &SchedulerState,
    claimable: &BTreeSet<i64>,
) -> Result<(), SyncError> {
    state_set(conn, FILING_CURSOR_KEY, state.picks as i64)?;
    conn.execute(
        "DELETE FROM sync_state WHERE k LIKE ?1",
        params![format!("{WAIT_KEY_PREFIX}%")],
    )?;
    for (id, wait) in &state.waits {
        state_set(conn, &format!("{WAIT_KEY_PREFIX}{id}"), *wait as i64)?;
    }
    prune_defer_since_keys(conn, claimable)
}

/// Vanished conversations must not leave defer anchors behind: a
/// later conversation reusing the id would inherit the stale window
/// as an instant stamp.
fn prune_defer_since_keys(conn: &Connection, claimable: &BTreeSet<i64>) -> Result<(), SyncError> {
    let mut stale = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT k FROM sync_state WHERE k LIKE ?1")?;
        let mut rows = stmt.query(params![format!("{DEFER_SINCE_KEY_PREFIX}%")])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            let anchored = key
                .strip_prefix(DEFER_SINCE_KEY_PREFIX)
                .and_then(|suffix| suffix.parse::<i64>().ok());
            match anchored {
                Some(id) if claimable.contains(&id) => {}
                _ => stale.push(key),
            }
        }
    }
    for key in stale {
        conn.execute("DELETE FROM sync_state WHERE k = ?1", params![key])?;
    }
    Ok(())
}

/// Why one tick sends its claimed conversation back undecided. The
/// flavors budget differently: extraction backlog never creates the
/// defer window and refreshes an existing one, while a gate decline,
/// an internal error, and a vanished row age to the defer stamp.
enum DeferCause {
    /// A settleable member with no sender-class fact whose extraction
    /// row is still pending or absent — body sync / extraction may
    /// still claim and decide it, so the defer is never budgeted.
    Backlog,
    /// The gate declines because some member has no sender-class
    /// fact, an undecided extraction row, and a body that cannot
    /// settle ('unavailable', 'skipped_deleted', or unknown) — the
    /// row can never settle, so the defer budget bounds the wedge.
    Undecidable,
    /// The conversation snapshot or its starter row vanished.
    Vanished,
    /// A storage error on the inputs path.
    Internal,
}

/// What one prompt-inputs load produced: ready inputs, or a deferral
/// with its cause.
enum PromptOutcome {
    Ready(Box<PromptInputs>),
    Defer(DeferCause),
}

/// Build the LLM inputs for the claimed conversation. `Defer` covers
/// the undecided send-backs: a snapshot or starter row that vanished,
/// backlog — a settleable member whose extraction row is still
/// pending or absent — or the gate declining a member whose body can
/// never settle. A storage `Err` is internal-error
/// territory — the caller logs it once and defers the same way, so
/// an internal error never reads as a clean empty claim.
fn build_prompt_inputs(
    conn: &Connection,
    claimed: &ClaimedConversation,
) -> Result<PromptOutcome, SyncError> {
    let conversation_id = claimed.conversation_id;
    let snapshot = if conversation_id >= 0 {
        candidates::conversation_snapshot(conn, conversation_id)?
    } else {
        singleton_snapshot(conn, -conversation_id)?
    };
    let Some(snapshot) = snapshot else {
        return Ok(PromptOutcome::Defer(DeferCause::Vanished));
    };
    let Some(&starter_message_id) = snapshot.message_ids.first() else {
        return Ok(PromptOutcome::Defer(DeferCause::Vanished));
    };
    let Some(starter) = load_starter(conn, starter_message_id)? else {
        return Ok(PromptOutcome::Defer(DeferCause::Vanished));
    };
    let (count, first_date, last_date) = if conversation_id >= 0 {
        thread_stats(conn, conversation_id)?
    } else {
        (1, starter.date_ms, starter.date_ms)
    };
    let matter_candidates = candidates::candidates(conn, &snapshot)?;
    // The defer split: a member with no sender-class fact whose
    // extraction row is pending or absent and whose body is settleable
    // ('ready', or 'pending' while the first sync drains) is backlog —
    // body sync / extraction may settle it any tick, and a real first
    // sync must not age to terminal stamps. A row-less member with a
    // non-settleable body falls through to the gate: extraction can
    // never decide it, so the decline ages to the budgeted stamp.
    if conversation_has_pending_extraction(conn, &snapshot.message_ids) {
        return Ok(PromptOutcome::Defer(DeferCause::Backlog));
    }
    let Some(machine) = conversation_is_machine(conn, &snapshot.message_ids) else {
        return Ok(PromptOutcome::Defer(DeferCause::Undecidable));
    };
    Ok(PromptOutcome::Ready(Box::new(PromptInputs {
        summary: ConversationSummary {
            subject: starter.subject,
            from_address: starter.sender,
            from_name: starter.sender_name,
            to: starter.to,
            date: render_date(starter.date_ms),
            body_text: starter.body_text,
            thread_message_count: count.max(0) as u32,
            thread_first_date: render_date(first_date),
            thread_last_date: render_date(last_date),
            machine,
        },
        candidates: matter_candidates
            .into_iter()
            .map(|c| CandidateMatter {
                matter_id: c.matter_id,
                title: c.title,
                lineage: c.lineage,
                vector: c.vector,
                subjects: c.subjects,
                participants: c.participants,
            })
            .collect(),
        starter_message_id,
        starter_date_ms: starter.date_ms,
    })))
}

/// True when some member still owes extraction a decision it can
/// make: no sender-class fact, a pending or absent extraction row,
/// and a settleable body ([`BODY_SETTLEABLE_SQL`]). A member whose
/// body cannot settle is never extraction-claimable — its
/// undecided row is the [`DeferCause::Undecidable`] wedge, not
/// backlog.
fn conversation_has_pending_extraction(conn: &Connection, message_ids: &[i64]) -> bool {
    message_ids.iter().any(|message_id| {
        sender_class_fact(conn, *message_id).is_none()
            && !extraction_decided(conn, *message_id)
            && member_settleable(conn, *message_id)
    })
}

/// The settleability predicate over one member: whether body sync /
/// extraction still own the body. Widens [`BODY_READY_SQL`] to
/// 'pending' here only — the claim scan and [`filing_counts`] stay
/// ready-only.
fn member_settleable(conn: &Connection, message_id: i64) -> bool {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM messages m
          WHERE m.message_id = ?1 AND {BODY_SETTLEABLE_SQL})"
    );
    conn.query_row(&sql, params![message_id], |r| r.get::<_, bool>(0))
        .unwrap_or(false)
}

/// The exact stderr line for one storage error on the prompt-input
/// path: fixed code, the conversation's internal id, and the storage
/// error string — never message-derived text. Pure so tests can
/// assert the text without capturing stderr.
fn prompt_input_error_line(conversation_id: i64, error: &SyncError) -> String {
    format!(
        "[anymatter:filing] prompt inputs unavailable (code=filing-prompt-inputs conversation={conversation_id} error={error})"
    )
}

/// The unthreaded singleton's snapshot: one message, keyed by its own
/// id, with the same excerpt semantics as the threaded loader.
fn singleton_snapshot(
    conn: &Connection,
    message_id: i64,
) -> rusqlite::Result<Option<ConversationSnapshot>> {
    let row = conn
        .query_row(
            "SELECT subject, sender, substr(body_text, 1, 1000)
               FROM messages
              WHERE message_id = ?1 AND deleted = 0
              ORDER BY mail_rowid LIMIT 1",
            params![message_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    Ok(row.map(|(subject, sender, body)| ConversationSnapshot {
        conversation_id: -message_id,
        message_ids: vec![message_id],
        starter_subject: subject,
        starter_sender: sender,
        starter_body_excerpt: body.unwrap_or_default(),
    }))
}

fn load_starter(conn: &Connection, message_id: i64) -> rusqlite::Result<Option<StarterRow>> {
    let row = conn
        .query_row(
            "SELECT subject, sender, sender_name, to_names, recipients, body_text,
                    COALESCE(date_sent, date_received, 0)
               FROM messages
              WHERE message_id = ?1 AND deleted = 0
              ORDER BY mail_rowid LIMIT 1",
            params![message_id],
            |r| {
                let row = StarterRow {
                    subject: r.get(0)?,
                    sender: r.get(1)?,
                    sender_name: r.get(2)?,
                    to: Vec::new(),
                    body_text: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    date_ms: r.get(6)?,
                };
                Ok(row.with_to(
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()?;
    Ok(row)
}

impl StarterRow {
    /// To-addresses from to_names (envelope order), falling back to
    /// the recipients tokens — extraction's claimed-recipient rule at
    /// list width.
    fn with_to(mut self, to_names: Option<String>, recipients: Option<String>) -> Self {
        let names = to_names
            .and_then(|names| {
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&names).ok()
            })
            .map(|map| map.keys().cloned().collect::<Vec<String>>());
        self.to = match names {
            Some(names) if !names.is_empty() => names,
            _ => recipients
                .map(|r| r.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default(),
        };
        self.to.truncate(MAX_SUMMARY_TO);
        self
    }
}

fn thread_stats(conn: &Connection, conversation_id: i64) -> rusqlite::Result<(i64, i64, i64)> {
    conn.query_row(
        "SELECT COUNT(*),
                MIN(COALESCE(date_sent, date_received, 0)),
                MAX(COALESCE(date_sent, date_received, 0))
           FROM messages
          WHERE conversation_id = ?1 AND deleted = 0",
        params![conversation_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
}

/// The external half of the filing gate. A member's sender-class
/// fact, when present, decides it outright: a machine class
/// (business/system/newsletter) makes it a machine member, and a
/// person verdict overrides even an automated sniff — list-routed
/// human replies carry List-Id headers, and a named human writing
/// from a company address is still human mail. The caller splits the
/// defer cause before asking: backlog (a settleable member with no
/// fact whose extraction is still undecided) never reaches the gate,
/// so a `None` decline means the undecided member's body cannot
/// settle — extraction can never claim it, and the defer budget
/// bounds the wedge. Extraction decided with no fact resolves to the
/// sniff verdict — the fact is not coming.
fn conversation_is_machine(conn: &Connection, message_ids: &[i64]) -> Option<bool> {
    if message_ids.is_empty() {
        return Some(false);
    }
    for message_id in message_ids {
        if let Some(class) = sender_class_fact(conn, *message_id) {
            if !MACHINE_SENDER_CLASSES.contains(&class.as_str()) {
                return Some(false);
            }
            continue;
        }
        if !extraction_decided(conn, *message_id) {
            return None;
        }
        if is_automated(&load_sniff(conn, *message_id).headers()) {
            continue;
        }
        return Some(false);
    }
    Some(true)
}

/// Extraction reaches a terminal state for every message eventually;
/// 'pending' or an absent row means the sender-class fact may still
/// land, so the gate verdict is not yet knowable.
fn extraction_decided(conn: &Connection, message_id: i64) -> bool {
    conn.query_row(
        "SELECT state FROM message_extractions WHERE message_id = ?1",
        params![message_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some_and(|state| state != "pending")
}

const MACHINE_SENDER_CLASSES: [&str; 3] = ["business", "system", "newsletter"];

/// The newest live sender-class fact for one message, if any:
/// message-scoped facts carry the message id as their subject string,
/// and superseded rows are history, never the verdict.
fn sender_class_fact(conn: &Connection, message_id: i64) -> Option<String> {
    conn.query_row(
        "SELECT value FROM facts
          WHERE kind = ?1 AND subject = ?2 AND predicate = ?3 AND status != 'superseded'
          ORDER BY id DESC LIMIT 1",
        params![
            KIND_MESSAGE_META,
            message_id.to_string(),
            PREDICATE_SENDER_CLASS
        ],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

/// Land one decision: create the matter when the model chose create
/// (KbSource::Model, the LLM title), file the conversation ONCE,
/// write the surviving observations through the verified seam (failures drop
/// and count), stamp every claimable member filed, reset the streak.
/// A TagsOnly decision creates and joins nothing: observations still
/// land (a declined thank-you can still name a person), and the
/// members stamp state `tags_only` — decided, never re-claimed at
/// this filing version.
fn write_filed(
    store: &Store,
    model_id: Option<&str>,
    claimed: &ClaimedConversation,
    inputs: &PromptInputs,
    decision: FilingDecision,
    dropped_prefiltered: u32,
    now_unix_ms: u64,
) -> Result<FilingOutcome, SyncError> {
    let created = matches!(decision, FilingDecision::Create { .. });
    let (tags_only, via_override) = match &decision {
        FilingDecision::TagsOnly { via_override, .. } => (true, *via_override),
        _ => (false, false),
    };
    let observations = match &decision {
        FilingDecision::File { observations, .. }
        | FilingDecision::Create { observations, .. }
        | FilingDecision::TagsOnly { observations, .. } => observations,
    };
    let mut dropped = dropped_prefiltered;
    let mut landed: u32 = 0;
    let conversation_id = claimed.conversation_id;

    let decision_matter_id = match store.with_conn(|conn| -> Result<Option<i64>, SyncError> {
        let tx = conn.unchecked_transaction()?;
        let matter_id = match &decision {
            FilingDecision::Create { title, .. } => Some(create_matter_tx(
                &tx,
                title,
                "",
                now_unix_ms,
                KbSource::Model,
            )?),
            FilingDecision::File { matter_id, .. } => Some(*matter_id),
            FilingDecision::TagsOnly { .. } => None,
        };
        if let Some(matter_id) = matter_id {
            file_matter_tx(
                &tx,
                matter_id,
                conversation_id,
                now_unix_ms,
                KbSource::Model,
            )?;
        }
        for observation in observations {
            let input = VerifiedFactIn {
                subject_entity_id: None,
                subject_address: inputs.summary.from_address.as_deref(),
                kind: "entity_mention",
                predicate: &observation.kind,
                value: &observation.value,
                value_date: None,
                value_number: None,
                polarity: Polarity::Positive,
                verbatim_date: None,
                evidence: EvidenceSpan {
                    message_id: inputs.starter_message_id,
                    span: observation.evidence_span.clone(),
                },
                source: FactSource::Model,
                model_id,
            };
            match record_verified_fact_tx(&tx, &input, inputs.starter_date_ms, now_unix_ms) {
                Ok(_) => landed += 1,
                Err(_) => dropped += 1,
            }
        }
        for message_id in &claimed.message_ids {
            upsert_filing_row(
                &tx,
                *message_id,
                if tags_only { "tags_only" } else { "filed" },
                matter_id,
                // A fixed code distinguishing a gate suppression from
                // a model decline — the only non-null fail_reason a
                // decided tags_only row ever carries.
                if via_override {
                    Some("gate_create_override")
                } else {
                    None
                },
                now_unix_ms,
            )?;
        }
        reset_retry_streak(&tx)?;
        clear_defer_since(&tx, conversation_id)?;
        tx.commit()?;
        Ok(matter_id)
    }) {
        // The store closed mid-tick: the closure never ran, nothing
        // landed, and the conversation stays claimable.
        None => return Ok(FilingOutcome::Idle { deferred: None }),
        Some(result) => result?,
    };

    if let Some(matter_id) = decision_matter_id {
        eprintln!(
            "[anymatter:filing] filed conversation (messages={} created={} observations={} dropped={})",
            claimed.message_ids.len(),
            created as u8,
            landed,
            dropped
        );
        Ok(FilingOutcome::Filed {
            conversation_id,
            matter_id,
            created,
        })
    } else {
        eprintln!(
            "[anymatter:filing] conversation tags_only (messages={} observations={} dropped={})",
            claimed.message_ids.len(),
            landed,
            dropped
        );
        Ok(FilingOutcome::TagsOnly { conversation_id })
    }
}

fn write_terminal(
    store: &Store,
    claimed: &ClaimedConversation,
    fail_reason: &str,
    now_unix_ms: u64,
) -> Result<(), SyncError> {
    store
        .with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            for message_id in &claimed.message_ids {
                upsert_filing_row(
                    &tx,
                    *message_id,
                    "terminal_failed",
                    None,
                    Some(fail_reason),
                    now_unix_ms,
                )?;
            }
            reset_retry_streak(&tx)?;
            clear_defer_since(&tx, claimed.conversation_id)?;
            tx.commit()
        })
        .transpose()?;
    eprintln!(
        "[anymatter:filing] conversation terminal (reason={} messages={})",
        fail_reason,
        claimed.message_ids.len()
    );
    Ok(())
}

/// The transport circuit breaker, extraction's shape keyed on the
/// conversation: a retryable outcome writes no decision; the streak
/// climbs in sync_state, and once it reaches
/// [`FILING_MAX_RETRYABLE`] the same transaction stamps `transport`
/// terminal failures for the conversation's claimable messages. Any
/// decisive outcome resets the streak.
fn handle_retryable(
    store: &Store,
    claimed: &ClaimedConversation,
    now_unix_ms: u64,
) -> Result<FilingOutcome, SyncError> {
    let tripped = store
        .with_conn(|conn| -> Result<bool, SyncError> {
            let tx = conn.unchecked_transaction()?;
            let streak_conv = state_get(&tx, RETRY_STREAK_CONV_KEY)?;
            let count = if streak_conv == claimed.conversation_id {
                state_get(&tx, RETRY_STREAK_COUNT_KEY)? + 1
            } else {
                1
            };
            if count >= FILING_MAX_RETRYABLE {
                for message_id in &claimed.message_ids {
                    upsert_filing_row(
                        &tx,
                        *message_id,
                        "terminal_failed",
                        None,
                        Some("transport"),
                        now_unix_ms,
                    )?;
                }
                reset_retry_streak(&tx)?;
                clear_defer_since(&tx, claimed.conversation_id)?;
                tx.commit()?;
                Ok(true)
            } else {
                state_set(&tx, RETRY_STREAK_CONV_KEY, claimed.conversation_id)?;
                state_set(&tx, RETRY_STREAK_COUNT_KEY, count)?;
                tx.commit()?;
                Ok(false)
            }
        })
        .transpose()?;
    if tripped == Some(true) {
        eprintln!(
            "[anymatter:filing] conversation terminal (reason=transport messages={})",
            claimed.message_ids.len()
        );
        Ok(FilingOutcome::TransportTerminal)
    } else {
        Ok(FilingOutcome::Retryable)
    }
}

fn upsert_filing_row(
    conn: &Connection,
    message_id: i64,
    state: &str,
    matter_id: Option<i64>,
    fail_reason: Option<&str>,
    now_unix_ms: u64,
) -> Result<(), SyncError> {
    conn.execute(
        "INSERT INTO message_filings
             (message_id, state, filing_version, fail_reason, matter_id, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(message_id) DO UPDATE SET
           state = excluded.state,
           filing_version = excluded.filing_version,
           fail_reason = excluded.fail_reason,
           matter_id = excluded.matter_id,
           updated_ms = excluded.updated_ms",
        params![
            message_id,
            state,
            FILING_VERSION as i64,
            fail_reason,
            matter_id,
            now_unix_ms as i64
        ],
    )?;
    Ok(())
}

fn reset_retry_streak(conn: &Connection) -> Result<(), SyncError> {
    state_set(conn, RETRY_STREAK_CONV_KEY, 0)?;
    state_set(conn, RETRY_STREAK_COUNT_KEY, 0)
}

fn defer_since_key(conversation_id: i64) -> String {
    format!("{DEFER_SINCE_KEY_PREFIX}{conversation_id}")
}

/// Any decisive outcome on the conversation (filed, tags_only, or a
/// terminal stamp) ends its defer window; the next defer starts fresh.
fn clear_defer_since(conn: &Connection, conversation_id: i64) -> Result<(), SyncError> {
    conn.execute(
        "DELETE FROM sync_state WHERE k = ?1",
        params![defer_since_key(conversation_id)],
    )?;
    Ok(())
}

/// A backlog defer's only window touch: refresh an existing window to
/// now when present — progress on the conversation is evidence of
/// life, and the budget ages from the last activity — and never
/// create one (the UPDATE no-ops on a missing row).
fn refresh_defer_since(
    conn: &Connection,
    conversation_id: i64,
    now_ms: i64,
) -> Result<(), SyncError> {
    conn.execute(
        "UPDATE sync_state SET v = ?2 WHERE k = ?1",
        params![defer_since_key(conversation_id), now_ms],
    )?;
    Ok(())
}

/// The exact stderr line for a defer-budget stamp: fixed code, the
/// conversation's internal id, and the stamped message count — never
/// message-derived text. Pure so tests can assert the text without
/// capturing stderr.
fn defer_stamp_line(conversation_id: i64, messages: usize) -> String {
    format!("[anymatter:filing] conversation terminal (reason=defer conversation={conversation_id} messages={messages})")
}

/// The wall-clock defer budget, by cause: a backlog defer never
/// creates the window and refreshes an existing one to now — body /
/// extraction progress on the conversation is evidence of life, so
/// the budget ages from the last activity — and a real first sync
/// must not stamp nearly every conversation terminal. Any other
/// flavor touches `filing_defer_since:{id}` — absent writes the
/// window start, present compares age against the injected budget. An
/// aged window stamps `defer` terminal failures for the claimable
/// members, clears the key, and reports
/// [`FilingOutcome::DeferTerminal`]; a window still inside the budget
/// defers untouched (the anchor stays at the first defer). A store
/// that closed before the stamp transaction could run reports a
/// plain idle with no deferred conversation — nothing landed, and
/// there is no heartbeat id to phantom during shutdown.
fn handle_defer(
    store: &Store,
    claimed: &ClaimedConversation,
    cause: DeferCause,
    defer_budget: Duration,
    now_unix_ms: u64,
) -> Result<FilingOutcome, SyncError> {
    if matches!(cause, DeferCause::Backlog) {
        let refreshed = store
            .with_conn(|conn| {
                refresh_defer_since(conn, claimed.conversation_id, now_unix_ms as i64)
            })
            .transpose()?;
        return Ok(FilingOutcome::Idle {
            deferred: refreshed.map(|_| claimed.conversation_id),
        });
    }
    let now_ms = now_unix_ms as i64;
    let stamped = store
        .with_conn(|conn| -> Result<bool, SyncError> {
            let tx = conn.unchecked_transaction()?;
            let key = defer_since_key(claimed.conversation_id);
            match state_get_opt(&tx, &key)? {
                None => {
                    state_set(&tx, &key, now_ms)?;
                    tx.commit()?;
                    Ok(false)
                }
                Some(since) if now_ms.saturating_sub(since) >= defer_budget.as_millis() as i64 => {
                    for message_id in &claimed.message_ids {
                        upsert_filing_row(
                            &tx,
                            *message_id,
                            "terminal_failed",
                            None,
                            Some("defer"),
                            now_unix_ms,
                        )?;
                    }
                    clear_defer_since(&tx, claimed.conversation_id)?;
                    tx.commit()?;
                    Ok(true)
                }
                Some(_) => Ok(false),
            }
        })
        .transpose()?;
    match stamped {
        Some(true) => {
            eprintln!(
                "{}",
                defer_stamp_line(claimed.conversation_id, claimed.message_ids.len())
            );
            Ok(FilingOutcome::DeferTerminal)
        }
        Some(false) => Ok(FilingOutcome::Idle {
            deferred: Some(claimed.conversation_id),
        }),
        None => Ok(FilingOutcome::Idle { deferred: None }),
    }
}

/// `YYYY-MM-DD` from unix milliseconds (UTC) — display-only prompt
/// strings; the model never sees or resolves raw timestamps.
fn render_date(ms: i64) -> Option<String> {
    if ms <= 0 {
        return None;
    }
    let (year, month, day) = civil_from_days(ms.div_euclid(MS_PER_DAY));
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// Days from 1970-01-01 to the given civil date (proleptic
/// Gregorian) — Howard Hinnant's algorithm; production code needs
/// only the inverse direction, so it lives in the test module.
#[cfg(test)]
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month as i64 + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date of a days-from-epoch count (proleptic Gregorian) —
/// the inverse of the test module's days_from_civil.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let doy = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * doy + 2) / 153;
    let day = (doy - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn state_get_opt(conn: &Connection, key: &str) -> Result<Option<i64>, SyncError> {
    conn.query_row("SELECT v FROM sync_state WHERE k = ?1", [key], |r| r.get(0))
        .optional()
}

fn state_get(conn: &Connection, key: &str) -> Result<i64, SyncError> {
    Ok(state_get_opt(conn, key)?.unwrap_or(0))
}

/// Surfacing counts for drains and future progress slots: decided rows
/// straight from `message_filings` (GROUP BY state, the claim
/// predicate's current-version window), pending = the
/// live claimable set (body-ready messages no current-version filing
/// decision covers). Cheap SQL over existing state — nothing new is
/// accumulated.
pub(crate) struct FilingCounts {
    pub(crate) filed: u64,
    pub(crate) tags_only: u64,
    pub(crate) pending: u64,
    pub(crate) failed: u64,
}

pub(crate) fn filing_counts(store: &Store) -> Option<FilingCounts> {
    store
        .with_conn(|conn| -> Result<Option<FilingCounts>, SyncError> {
            let mut filed = 0u64;
            let mut tags_only = 0u64;
            let mut failed = 0u64;
            {
                let decided_sql = format!(
                    "SELECT state, COUNT(*) FROM message_filings
                      WHERE filing_version >= {FILING_VERSION} GROUP BY state"
                );
                let mut stmt = conn.prepare(&decided_sql)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    match row.get::<_, String>(0)?.as_str() {
                        "filed" => filed = row.get::<_, i64>(1)?.max(0) as u64,
                        "tags_only" => tags_only = row.get::<_, i64>(1)?.max(0) as u64,
                        "terminal_failed" => failed = row.get::<_, i64>(1)?.max(0) as u64,
                        _ => {}
                    }
                }
            }
            let pending_sql = format!(
                "SELECT COUNT(*) FROM messages m
                  WHERE {BODY_READY_SQL} AND {}",
                unfiled_sql()
            );
            let pending: i64 = conn.query_row(&pending_sql, [], |r| r.get(0))?;
            Ok(Some(FilingCounts {
                filed,
                tags_only,
                pending: pending.max(0) as u64,
                failed,
            }))
        })
        .and_then(|result| result.ok().flatten())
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
    use rusqlite::params;
    use rusqlite::types::Value as SqlValue;

    use crate::embeddings::{Embedder, FakeEmbedder};
    use crate::store::kb::matters::{create_matter, file_matter, unfile_matter, KbSource};
    use crate::store::kb::testkit::dump;
    use crate::store::kb::{rebuild_kb, MATTER_ID_BAND_BASE};
    use crate::store::schema::FILING_ANCHOR_MS_KEY;
    use crate::store::schema::IMPORT_CONVERSATION_BAND_BASE;
    use crate::store::testutil::crafted;
    use crate::store::vec::upsert_embeddings_for_message;

    use super::super::llm::FilingRequest;
    use super::*;

    const ANCHOR_DATE: i64 = 4_000;

    #[allow(clippy::too_many_arguments)]
    fn insert_msg(
        store: &Store,
        rowid: i64,
        message_id: i64,
        conversation: Option<i64>,
        subject: &str,
        sender: &str,
        body: &str,
        date_sent: i64,
    ) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                        (mail_rowid, mailbox_id, message_id, conversation_id, subject, sender,
                         recipients, body_text, body_state, body_version, date_sent, date_received)
                     VALUES (?1, 1, ?2, ?3, ?4, ?5, 'me@x.test', ?6, 'ready', 1, ?7, ?7)",
                    params![
                        rowid,
                        message_id,
                        conversation,
                        subject,
                        sender,
                        body,
                        date_sent
                    ],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn mark_filed(store: &Store, message_id: i64, matter_id: i64) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_filings
                        (message_id, state, filing_version, matter_id, updated_ms)
                     VALUES (?1, 'filed', 1, ?2, 1)",
                    params![message_id, matter_id],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn tick_with(store: &Store, llm: &mut FilingLlm<'_>) -> FilingOutcome {
        filing_tick(store, Some("test-model"), llm, &|| false, 5_000).unwrap()
    }

    fn none_payload() -> String {
        r#"{"action":"none","observations":[]}"#.to_string()
    }

    fn sniff_automated(store: &Store, message_id: i64) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_sniff_headers (message_id, auto_submitted, from_local)
                     VALUES (?1, 'auto-generated', 'statements')",
                    params![message_id],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn seed_sender_class(store: &Store, message_id: i64, class: &str) {
        seed_sender_class_row(store, message_id, class, "auto_accepted");
    }

    fn seed_sender_class_row(store: &Store, message_id: i64, class: &str, status: &str) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO facts (kind, subject, predicate, value, status, source,
                                        model_id, extraction_version, evidence, created_at_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'model',
                             'test-model', 1, '[]', 1)",
                    params![
                        KIND_MESSAGE_META,
                        message_id.to_string(),
                        PREDICATE_SENDER_CLASS,
                        class,
                        status
                    ],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn extraction_done(store: &Store, message_id: i64) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                         (message_id, state, extraction_version, created_at_unix_ms, updated_at_unix_ms)
                     VALUES (?1, 'extracted', 1, 1, 1)",
                    params![message_id],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn matter_rows(store: &Store) -> i64 {
        store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM matters", [], |r| r.get::<_, i64>(0))
            })
            .unwrap()
            .unwrap()
    }

    /// A sniff-automated conversation declines through the machine
    /// menu: no matter is created or joined, the rows land in
    /// tags_only, the decision is final at this filing version, and
    /// the counts surface the bucket.
    #[test]
    fn machine_none_decides_tags_only_and_never_reclaims() {
        let (store, dir) = crafted("tick-tags-only");
        conv(
            &store,
            9,
            "Meridian Bank bulletin",
            "statements@meridianbank.test",
            "issue nine contents",
            1_000,
        );
        sniff_automated(&store, 1_000);
        let mut system_prompt = String::new();
        let mut document = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                system_prompt = request.messages[0].1.clone();
                document = request.messages.last().unwrap().1.clone();
                Ok(none_payload())
            };
            tick_with(&store, &mut llm)
        };
        assert_eq!(outcome, FilingOutcome::TagsOnly { conversation_id: 9 });
        assert!(
            system_prompt.contains("machine-generated"),
            "sniffed machine mail gets the machine menu"
        );
        assert!(document.contains("None — reply with \"none\"."));
        assert_eq!(
            filing_row(&store, 1_000),
            ("tags_only".to_string(), None, None),
            "a model decline carries no fail reason"
        );
        assert_eq!(filing_counts(&store).unwrap().tags_only, 1);
        assert_eq!(matter_rows(&store), 0, "no matter was minted");
        assert_eq!(
            tick_with(&store, &mut |_| Ok(none_payload())),
            FilingOutcome::Idle { deferred: None },
            "a tags_only decision is decided, never re-claimed"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The external gate: a machine conversation that answers create
    /// anyway lands as tags_only, not as a minted matter and not as a
    /// parse failure.
    #[test]
    fn machine_create_answer_is_overridden_to_tags_only() {
        let (store, dir) = crafted("tick-tags-only-override");
        conv(
            &store,
            9,
            "Payment received",
            "statements@meridianbank.test",
            "receipt for the October statement",
            1_000,
        );
        sniff_automated(&store, 1_000);
        let outcome = {
            let mut llm = |_: &FilingRequest| Ok(create_payload("October statement"));
            tick_with(&store, &mut llm)
        };
        assert_eq!(outcome, FilingOutcome::TagsOnly { conversation_id: 9 });
        assert_eq!(
            filing_row(&store, 1_000),
            (
                "tags_only".to_string(),
                Some("gate_create_override".to_string()),
                None
            ),
            "the suppressed proposal leaves a fixed-code trace"
        );
        assert_eq!(matter_rows(&store), 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A business sender-class fact alone selects the machine menu —
    /// the shape sniff misses: a receipt from a human-looking address
    /// that extraction already classified.
    #[test]
    fn sender_class_fact_alone_selects_the_machine_menu() {
        let (store, dir) = crafted("tick-tags-only-fact");
        conv(
            &store,
            9,
            "Order confirmation: catering",
            "info@cafe.example",
            "this confirms receipt of your payment for the catering order",
            1_000,
        );
        seed_sender_class(&store, 1_000, "business");
        let mut system_prompt = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                system_prompt = request.messages[0].1.clone();
                Ok(none_payload())
            };
            tick_with(&store, &mut llm)
        };
        assert_eq!(outcome, FilingOutcome::TagsOnly { conversation_id: 9 });
        assert!(
            system_prompt.contains("machine-generated"),
            "a business sender-class fact routes to the machine menu"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Any human member keeps the full menu: the conversation files
    /// into a created matter even when one member sniffed automated.
    /// The human member's extraction is decided — an undecided one
    /// would defer instead.
    #[test]
    fn human_member_keeps_the_full_menu() {
        let (store, dir) = crafted("tick-human-mixed");
        conv(
            &store,
            7,
            "Studio booking",
            "manager@venue.test",
            "booking studio time for a test shoot",
            2_000,
        );
        conv(
            &store,
            7,
            "Re: Studio booking",
            "noreply@venue.test",
            "booking confirmed automatically",
            2_100,
        );
        sniff_automated(&store, 2_100);
        let mut system_prompt = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                system_prompt = request.messages[0].1.clone();
                Ok(create_payload("Test shoot studio booking"))
            };
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed {
            created, matter_id, ..
        } = outcome
        else {
            panic!("expected Filed");
        };
        assert!(created);
        assert!(
            system_prompt.contains("unit of work"),
            "a human member keeps the human menu"
        );
        for message_id in [2_000i64, 2_100] {
            assert_eq!(
                filing_row(&store, message_id),
                ("filed".to_string(), None, Some(matter_id))
            );
        }
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A person verdict overrides an automated sniff: list-routed
    /// human replies carry List-Id headers, and the fact is the
    /// classification layer's word, not a hint.
    #[test]
    fn person_fact_vetoes_sniff_automated() {
        let (store, dir) = crafted("tick-person-veto");
        conv(
            &store,
            7,
            "Re: Mailing list thread",
            "person@listserv.test",
            "a human reply routed through the list",
            1_000,
        );
        sniff_automated(&store, 1_000);
        seed_sender_class(&store, 1_000, "person");
        let mut system_prompt = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                system_prompt = request.messages[0].1.clone();
                Ok(create_payload("Mailing list thread"))
            };
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed { created, .. } = outcome else {
            panic!("expected Filed");
        };
        assert!(created, "a person veto keeps the create arm available");
        assert!(
            system_prompt.contains("unit of work"),
            "the human menu is served despite the sniff"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A member with no fact and undecided extraction defers the
    /// conversation in BOTH sniff directions as first-sync backlog:
    /// the fact may be moments away, and either mis-read is sticky.
    /// Nothing is decided, no rows land, the budget window is never
    /// anchored, and the next tick picks it up once extraction
    /// settles (decided extraction with no fact falls back to the
    /// sniff — human for a clean sniff, machine for an automated
    /// one).
    #[test]
    fn undecided_extraction_defers_the_conversation() {
        let (store, dir) = crafted("tick-defer");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        extraction_undecided(&store, 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| Ok(create_payload("Vendor invoice"))),
            FilingOutcome::Idle { deferred: Some(7) },
            "undecided extraction defers instead of leaning human"
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "a backlog defer never anchors the budget window"
        );
        let rows: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings WHERE message_id = 1000",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(rows, 0, "no decision row lands on a deferral");

        extraction_done(&store, 1_000);
        let outcome = {
            let mut llm = |_: &FilingRequest| Ok(create_payload("Vendor invoice"));
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed { created, .. } = outcome else {
            panic!("expected Filed after extraction settled");
        };
        assert!(
            created,
            "decided extraction with no fact falls back to the sniff verdict"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();

        // The machine direction defers too: a sniff-automated member
        // with undecided extraction must not take the machine menu,
        // because the arriving fact may be a person veto.
        let (store, dir) = crafted("tick-defer-machine");
        conv(
            &store,
            7,
            "Re: Mailing list thread",
            "person@listserv.test",
            "a human reply routed through the list",
            1_000,
        );
        sniff_automated(&store, 1_000);
        extraction_undecided(&store, 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| Ok(none_payload())),
            FilingOutcome::Idle { deferred: Some(7) },
            "the sniff-machine direction defers as well"
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "the machine direction is backlog too: no anchor"
        );
        seed_sender_class(&store, 1_000, "person");
        let mut system_prompt = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                system_prompt = request.messages[0].1.clone();
                Ok(create_payload("Mailing list thread"))
            };
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed { created, .. } = outcome else {
            panic!("expected Filed once the person fact landed");
        };
        assert!(created, "the person veto survives the deferral");
        assert!(system_prompt.contains("unit of work"));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The signal the drain's done-check reads: a deferred
    /// conversation keeps the claimable count nonzero, so a drain
    /// that idles with work left must keep waiting rather than
    /// declaring itself complete.
    #[test]
    fn deferred_conversation_stays_pending_in_counts() {
        let (store, dir) = crafted("tick-defer-counts");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        extraction_undecided(&store, 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| Ok(create_payload("Vendor invoice"))),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        let counts = filing_counts(&store).unwrap();
        assert_eq!(counts.pending, 1, "the deferral stays claimable");
        assert_eq!(counts.filed + counts.tags_only + counts.failed, 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A storage error on the prompt-input path (here: the FTS
    /// surface the candidates search relies on) must not read as a
    /// clean empty claim: the tick stays Idle with the same outcome
    /// shape as before — no panic, no model call, no decision rows,
    /// no terminal marks, nothing stamped — while the error surfaces
    /// through the log line.
    #[test]
    fn fts_search_error_defers_with_the_error_logged() {
        let (store, dir) = crafted("tick-fts-error");
        conv(
            &store,
            7,
            "Harborview loft lease",
            "landlord@harborview.test",
            "lease terms and deposit for the harborview loft",
            1_000,
        );
        store
            .with_conn(|conn| conn.execute("DROP TABLE messages_fts", []))
            .unwrap()
            .unwrap();

        let mut calls = 0;
        let outcome = {
            let mut llm = |_: &FilingRequest| {
                calls += 1;
                Ok(create_payload("Harborview lease"))
            };
            tick_with(&store, &mut llm)
        };
        assert_eq!(
            outcome,
            FilingOutcome::Idle { deferred: Some(7) },
            "an internal error defers instead of filing"
        );
        assert_eq!(calls, 0, "an internal error never reaches the model");

        let counts = filing_counts(&store).unwrap();
        assert_eq!(counts.pending, 1, "the conversation stays claimable");
        assert_eq!(
            counts.filed + counts.tags_only + counts.failed,
            0,
            "no decision row and no terminal mark landed"
        );
        assert!(
            state_value(&store, RETRY_STREAK_CONV_KEY).is_none(),
            "the error path stamps nothing in sync_state"
        );

        let error = store
            .with_conn(|conn| {
                let snapshot = candidates::conversation_snapshot(conn, 7).unwrap().unwrap();
                candidates::candidates(conn, &snapshot).unwrap_err()
            })
            .unwrap();
        let line = prompt_input_error_line(7, &error);
        assert!(
            line.starts_with("[anymatter:filing] prompt inputs unavailable"),
            "the fixed prefix and code identify the swallow site: {line}"
        );
        assert!(line.contains("code=filing-prompt-inputs"));
        assert!(line.contains("conversation=7"));
        assert!(line.contains(&error.to_string()));
        for literal in [
            "Harborview loft lease",
            "landlord@harborview.test",
            "lease terms and deposit for the harborview loft",
        ] {
            assert!(
                !line.contains(literal),
                "the rendered error line never carries message content: {line}"
            );
        }
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The log line is fixed shape: prefix and code, the internal
    /// conversation id (singleton keys are negative), and the error's
    /// own Display — nothing message-derived.
    #[test]
    fn prompt_input_error_line_carries_code_id_and_error() {
        let error = rusqlite::Error::InvalidColumnName("messages_fts".to_string());
        let line = prompt_input_error_line(-5_001, &error);
        assert!(
            line.starts_with("[anymatter:filing] prompt inputs unavailable"),
            "{line}"
        );
        assert!(line.contains("code=filing-prompt-inputs"));
        assert!(line.contains("conversation=-5001"));
        assert!(line.contains(&error.to_string()));
    }

    /// The budget trips: a conversation whose defer window ages past
    /// [`FILING_DEFER_BUDGET`] stamps its claimable members `defer`
    /// terminal failures, clears the defer-since key, and reports the
    /// decisive `DeferTerminal` so the drain moves on. The fixture is
    /// the internal-error flavor (FTS search broken) — a budgeted
    /// defer; backlog never ages.
    #[test]
    fn aged_defer_stamps_terminal_defer_and_frees_the_drain() {
        let (store, dir) = crafted("tick-defer-budget-trip");
        conv(
            &store,
            7,
            "Harborview loft lease",
            "landlord@harborview.test",
            "lease terms and deposit for the harborview loft",
            1_000,
        );
        store
            .with_conn(|conn| conn.execute("DROP TABLE messages_fts", []))
            .unwrap()
            .unwrap();
        plant_defer_since(&store, 7, 5_000 - 6 * 60 * 1_000);
        let outcome = tick_with(&store, &mut |_| {
            panic!("an aged defer must never reach the model")
        });
        assert_eq!(outcome, FilingOutcome::DeferTerminal);
        assert_eq!(
            filing_row(&store, 1_000),
            (
                "terminal_failed".to_string(),
                Some("defer".to_string()),
                None
            )
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "the stamp clears the defer-since key"
        );
        let counts = filing_counts(&store).unwrap();
        assert_eq!(
            counts.pending, 0,
            "the stamped members left the claimable set"
        );
        assert_eq!(counts.failed, 1);

        let line = defer_stamp_line(7, 1);
        assert!(
            line.starts_with("[anymatter:filing] conversation terminal"),
            "{line}"
        );
        assert!(line.contains("reason=defer"));
        assert!(line.contains("conversation=7"));
        assert!(line.contains("messages=1"));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A decisive outcome resets the defer window: the key clears
    /// when the conversation files — even a backlog-refreshed planted
    /// window, which the backlog defer moved to now without ever
    /// stamping — and a later budgeted defer anchors a fresh window
    /// at its own first defer instead of inheriting an aged one.
    #[test]
    fn decisive_outcome_resets_the_defer_window() {
        let (store, dir) = crafted("tick-defer-reset");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        extraction_undecided(&store, 1_000);
        plant_defer_since(&store, 7, 4_800);
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a backlog defer must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            Some(5_000),
            "the backlog defer refreshed the planted window to now"
        );
        extraction_done(&store, 1_000);
        assert!(matches!(
            tick_with(&store, &mut |_| Ok(create_payload("Vendor invoice"))),
            FilingOutcome::Filed { .. }
        ));
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "the decisive tick cleared the defer-since key"
        );

        conv(
            &store,
            8,
            "Second thread",
            "other@vendor.test",
            "another invoice",
            1_500,
        );
        store
            .with_conn(|conn| conn.execute("DROP TABLE messages_fts", []))
            .unwrap()
            .unwrap();
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a fresh budgeted defer must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(8) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(8)),
            Some(5_000),
            "the fresh window starts at its own first defer"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A backlog defer-then-decide never trips: the deferral writes
    /// no window at all, the decisive tick files normally, and no
    /// terminal row or leftover key is left behind.
    #[test]
    fn backlog_defer_then_decide_leaves_no_stamp() {
        let (store, dir) = crafted("tick-defer-healthy");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        extraction_undecided(&store, 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a backlog defer must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "the first backlog defer anchors nothing"
        );
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a backlog defer must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) },
            "the backlog defer repeats without aging anything"
        );
        assert_eq!(state_value(&store, &defer_since_key(7)), None);
        extraction_done(&store, 1_000);
        assert!(matches!(
            tick_with(&store, &mut |_| Ok(create_payload("Vendor invoice"))),
            FilingOutcome::Filed { .. }
        ));
        let terminals: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings WHERE state = 'terminal_failed'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(terminals, 0, "a healthy defer never lands a terminal row");
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "no leftover defer-since key"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// First-sync backlog is never budgeted: a member whose
    /// extraction row is still pending (not absent) is backlog, not
    /// undecidable — extraction and filing run as parallel loops in
    /// the GUI app, so even an aged planted window never stamps; the
    /// backlog defer refreshes it to now instead.
    #[test]
    fn pending_extraction_backlog_refreshes_the_window_never_stamps() {
        let (store, dir) = crafted("tick-defer-backlog-pending");
        insert_msg(
            &store,
            1_000,
            1_000,
            Some(7),
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                         (message_id, state, extraction_version, created_at_unix_ms, updated_at_unix_ms)
                      VALUES (1000, 'pending', 1, 1, 1)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let planted = 5_000 - 6 * 60 * 1_000;
        plant_defer_since(&store, 7, planted);
        assert_eq!(
            tick_with(&store, &mut |_| panic!("backlog defers before the model")),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            Some(5_000),
            "the backlog defer refreshed the aged window to now"
        );
        let counts = filing_counts(&store).unwrap();
        assert_eq!(counts.pending, 1, "the conversation stays claimable");
        assert_eq!(counts.failed, 0, "nothing stamped");
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A pending extraction row on a body-ready member is backlog —
    /// the first defer writes no window at all, so nothing can age.
    #[test]
    fn pending_extraction_row_with_ready_body_never_anchors() {
        let (store, dir) = crafted("tick-defer-backlog-no-anchor");
        insert_msg(
            &store,
            1_000,
            1_000,
            Some(7),
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_extractions
                         (message_id, state, extraction_version, created_at_unix_ms, updated_at_unix_ms)
                      VALUES (1000, 'pending', 1, 1, 1)",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            tick_with(&store, &mut |_| panic!("backlog defers before the model")),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "a body-ready undecided member is backlog: no anchor"
        );
        let counts = filing_counts(&store).unwrap();
        assert_eq!(counts.pending, 1, "nothing stamped");
        assert_eq!(counts.failed, 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The first-sync blocker regression: mirror INSERTs stamp
    /// 'pending' bodies and the body sync drains them in batches, so a
    /// live filing tick meets conversations whose undecided member's
    /// body is still pending next to a ready sibling. A pending body
    /// is settleable — body sync / extraction still own it — so the
    /// member is backlog: no window is created, and a planted window
    /// refreshes to now instead of aging to a stamp on the ready
    /// sibling.
    #[test]
    fn pending_body_sibling_is_backlog_and_never_stamps() {
        let (store, dir) = crafted("tick-defer-backlog-pending-body");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        insert_msg(
            &store,
            1_100,
            1_100,
            Some(7),
            "Second receipt",
            "billing@vendor.test",
            "another invoice",
            1_100,
        );
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'pending', body_text = NULL
                      WHERE message_id = 1100",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a pending-body backlog must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            None,
            "a pending-body member is settleable: no anchor"
        );
        plant_defer_since(&store, 7, 5_000 - 6 * 60 * 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "an aged backlog window must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            Some(5_000),
            "the backlog defer refreshed the planted window to now"
        );
        let terminals: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings WHERE state = 'terminal_failed'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(terminals, 0, "the ready sibling was never stamped");
        let counts = filing_counts(&store).unwrap();
        assert_eq!(counts.pending, 1, "the ready sibling stays claimable");
        assert_eq!(counts.failed, 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The widening is classification-only: a pending body alone never
    /// enters the claim scan and never counts as filing-pending — with
    /// no ready member the conversation is unclaimable and
    /// `filing_counts.pending` stays 0.
    #[test]
    fn pending_body_alone_never_claims_and_never_counts_pending() {
        let (store, dir) = crafted("tick-pending-body-not-claimable");
        insert_msg(
            &store,
            1_000,
            1_000,
            Some(7),
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'pending', body_text = NULL
                      WHERE message_id = 1000",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "nothing is claimable: the tick must be a clean idle"
            )),
            FilingOutcome::Idle { deferred: None },
            "a pending body alone leaves the conversation unclaimable"
        );
        let counts = filing_counts(&store).unwrap();
        assert_eq!(counts.pending, 0, "the pending count stays ready-only");
        assert_eq!(counts.failed, 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The Undecidable wedge is genuinely reachable and bounded: a
    /// member with no extraction row and an `unavailable` body can
    /// never be extraction-decided, so it falls through the gate —
    /// the first defer anchors the window, and an aged window stamps
    /// the claimable members `defer` while the unavailable one (never
    /// claimable) stays untouched.
    #[test]
    fn unavailable_body_member_without_extraction_row_anchors_then_stamps() {
        let (store, dir) = crafted("tick-defer-undecidable");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        seed_sender_class(&store, 1_000, "business");
        insert_msg(
            &store,
            1_100,
            1_100,
            Some(7),
            "Second receipt",
            "billing@vendor.test",
            "another invoice",
            1_100,
        );
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET body_state = 'unavailable', body_text = NULL
                      WHERE message_id = 1100",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a gate wedge must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            Some(5_000),
            "no planted window: the first defer anchors one"
        );
        plant_defer_since(&store, 7, 5_000 - 6 * 60 * 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "an aged defer must not reach the model"
            )),
            FilingOutcome::DeferTerminal
        );
        assert_eq!(
            filing_row(&store, 1_000),
            (
                "terminal_failed".to_string(),
                Some("defer".to_string()),
                None
            )
        );
        let unavailable_rows: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings WHERE message_id = 1100",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            unavailable_rows, 0,
            "the stamp covers only claimable (body-ready) members"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The Vanished cause budgets like every non-backlog flavor: a
    /// claimed id whose snapshot lookup comes back empty classifies
    /// Vanished, the first defer anchors, and an aged window stamps
    /// (nothing is claimable, so the stamp only clears the window).
    #[test]
    fn vanished_snapshot_defer_anchors_and_ages_to_the_stamp() {
        let (store, dir) = crafted("tick-defer-vanished-cause");
        let claimed = ClaimedConversation {
            conversation_id: 404,
            message_ids: Vec::new(),
        };
        let outcome = store
            .with_conn(|conn| build_prompt_inputs(conn, &claimed))
            .unwrap();
        assert!(matches!(
            outcome,
            Ok(PromptOutcome::Defer(DeferCause::Vanished))
        ));
        assert_eq!(
            handle_defer(
                &store,
                &claimed,
                DeferCause::Vanished,
                FILING_DEFER_BUDGET,
                5_000
            )
            .unwrap(),
            FilingOutcome::Idle {
                deferred: Some(404)
            }
        );
        assert_eq!(state_value(&store, &defer_since_key(404)), Some(5_000));
        plant_defer_since(&store, 404, 5_000 - 6 * 60 * 1_000);
        assert_eq!(
            handle_defer(
                &store,
                &claimed,
                DeferCause::Vanished,
                FILING_DEFER_BUDGET,
                5_000
            )
            .unwrap(),
            FilingOutcome::DeferTerminal
        );
        assert_eq!(
            state_value(&store, &defer_since_key(404)),
            None,
            "the stamp clears the defer-since key"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A closed store must not surface a backlog defer's conversation
    /// id: nothing landed, so there is no heartbeat id to name.
    #[test]
    fn backlog_defer_on_a_closed_store_names_no_conversation() {
        let dir = crate::store::testutil::scratch("tick-defer-backlog-closed");
        let store = Store::new(dir.join("anymatter.db"));
        let claimed = ClaimedConversation {
            conversation_id: 7,
            message_ids: Vec::new(),
        };
        assert_eq!(
            handle_defer(
                &store,
                &claimed,
                DeferCause::Backlog,
                FILING_DEFER_BUDGET,
                5_000
            )
            .unwrap(),
            FilingOutcome::Idle { deferred: None }
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Defer anchors of conversations no longer in the claimable set
    /// are pruned with the scheduler state: a later conversation
    /// reusing the id must not inherit a stale window as an instant
    /// stamp.
    #[test]
    fn vanished_conversation_defer_anchors_are_pruned() {
        let (store, dir) = crafted("tick-defer-prune");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        extraction_undecided(&store, 1_000);
        plant_defer_since(&store, 7, 4_800);
        plant_defer_since(&store, 99, 4_800);
        assert_eq!(
            tick_with(&store, &mut |_| panic!(
                "a backlog defer must not reach the model"
            )),
            FilingOutcome::Idle { deferred: Some(7) }
        );
        assert_eq!(
            state_value(&store, &defer_since_key(99)),
            None,
            "the vanished conversation's anchor was pruned"
        );
        assert_eq!(
            state_value(&store, &defer_since_key(7)),
            Some(5_000),
            "the claimable conversation keeps its window (refreshed to now)"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Stamped members are decided: the next tick finds nothing
    /// claimable, so the defer stamp cannot loop.
    #[test]
    fn stamped_defer_members_are_never_reclaimed() {
        let (store, dir) = crafted("tick-defer-stamped-skip");
        conv(
            &store,
            7,
            "Receipt-shaped thread",
            "billing@vendor.test",
            "an invoice for services rendered",
            1_000,
        );
        store
            .with_conn(|conn| conn.execute("DROP TABLE messages_fts", []))
            .unwrap()
            .unwrap();
        plant_defer_since(&store, 7, 5_000 - 6 * 60 * 1_000);
        assert_eq!(
            tick_with(&store, &mut |_| {
                panic!("an aged defer must never reach the model")
            }),
            FilingOutcome::DeferTerminal
        );
        assert_eq!(
            tick_with(&store, &mut |_| panic!("stamped rows are never re-claimed")),
            FilingOutcome::Idle { deferred: None }
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Superseded facts are history: the newest live row is the
    /// verdict, so a superseded business class loses to a newer
    /// person fact — and the reverse ordering gates machine.
    #[test]
    fn superseded_fact_loses_to_newest_live_row() {
        let (store, dir) = crafted("tick-superseded");
        conv(
            &store,
            7,
            "Re: Mailing list thread",
            "person@listserv.test",
            "a human reply routed through the list",
            1_000,
        );
        sniff_automated(&store, 1_000);
        seed_sender_class_row(&store, 1_000, "business", "superseded");
        seed_sender_class(&store, 1_000, "person");
        let outcome = {
            let mut llm = |_: &FilingRequest| Ok(create_payload("Mailing list thread"));
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed { created, .. } = outcome else {
            panic!("expected Filed");
        };
        assert!(created, "the superseded business fact does not gate");
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The gate's machine vocabulary is the classification layer's
    /// sender vocabulary minus person — a class added there without
    /// updating the gate silently leans human, so the tie is pinned.
    #[test]
    fn machine_classes_are_sender_classes_minus_person() {
        let mut expected: Vec<&str> = crate::store::facts::layer1::SENDER_CLASSES.to_vec();
        expected.retain(|class| *class != "person");
        assert_eq!(MACHINE_SENDER_CLASSES.len(), expected.len());
        for class in expected {
            assert!(MACHINE_SENDER_CLASSES.contains(&class));
        }
    }

    /// Observations survive a decline: a tags_only decision still
    /// lands its entity mentions through the verified seam while no
    /// matter exists.
    #[test]
    fn tags_only_decision_still_lands_observations() {
        let (store, dir) = crafted("tick-tags-observations");
        conv(
            &store,
            9,
            "Thanks for your help",
            "friend@freemail.test",
            "Just a quick note — Marie really appreciated your help last week.",
            1_000,
        );
        store
            .with_conn(|conn| rebuild_kb(conn, 3_000))
            .unwrap()
            .unwrap();
        let payload = r#"{"action":"none","observations":[{"kind":"name","value":"Marie","evidence_span":"Marie really appreciated"}]}"#;
        let outcome = {
            let mut llm = |_: &FilingRequest| Ok(payload.to_string());
            tick_with(&store, &mut llm)
        };
        assert_eq!(outcome, FilingOutcome::TagsOnly { conversation_id: 9 });
        let facts: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM facts WHERE kind = 'entity_mention'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(facts, 1, "the observation landed");
        assert_eq!(matter_rows(&store), 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn filing_row(store: &Store, message_id: i64) -> (String, Option<String>, Option<i64>) {
        store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT state, fail_reason, matter_id FROM message_filings
                      WHERE message_id = ?1",
                    [message_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn member_conversations(store: &Store, matter_id: i64) -> Vec<(i64, String)> {
        store
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT conversation_id, provenance FROM matter_members
                          WHERE matter_entity_id = ?1 ORDER BY conversation_id",
                    )
                    .unwrap();
                let mapped = stmt
                    .query_map(params![matter_id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap();
                mapped.collect::<Result<Vec<_>, _>>().unwrap()
            })
            .unwrap()
    }

    fn pair_events(store: &Store, matter_id: i64, conversation_id: i64) -> i64 {
        store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM entity_events
                      WHERE matter_entity_id = ?1 AND conversation_id = ?2
                        AND kind = 'matter_file'",
                    params![matter_id, conversation_id],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap()
    }

    fn state_value(store: &Store, key: &str) -> Option<i64> {
        store
            .with_conn(|conn| {
                conn.query_row("SELECT v FROM sync_state WHERE k = ?1", [key], |r| r.get(0))
                    .optional()
            })
            .unwrap()
            .unwrap()
    }

    fn plant_defer_since(store: &Store, conversation_id: i64, since_ms: i64) {
        store
            .with_conn(|conn| state_set(conn, &defer_since_key(conversation_id), since_ms))
            .unwrap()
            .unwrap();
    }

    fn picks_counter(store: &Store) -> i64 {
        state_value(store, FILING_CURSOR_KEY).unwrap_or(0)
    }

    fn file_payload(matter_id: i64) -> String {
        format!(r#"{{"action":"file","matter_id":{matter_id},"observations":[]}}"#)
    }

    fn create_payload(title: &str) -> String {
        format!(r#"{{"action":"create","title":"{title}","observations":[]}}"#)
    }

    /// The standard fixture conversation: body-ready with a decided
    /// extraction row, matching the real drain order (extraction
    /// settles before filing claims). Tests that need an undecided
    /// extraction delete the row afterwards.
    fn conv(store: &Store, id: i64, subject: &str, sender: &str, body: &str, date: i64) {
        insert_msg(store, date, date, Some(id), subject, sender, body, date);
        extraction_done(store, date);
    }

    fn extraction_undecided(store: &Store, message_id: i64) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "DELETE FROM message_extractions WHERE message_id = ?1",
                    params![message_id],
                )
            })
            .unwrap()
            .unwrap();
    }

    /// Claim → candidates → file through a lineage candidate: the
    /// prompt shows the lineage flag, the decision files EVERY unfiled
    /// member of the conversation to that matter in the same tick, one
    /// LLM call, one filing event.
    #[test]
    fn lineage_conversation_files_whole_thread_in_one_tick() {
        let (store, dir) = crafted("tick-lineage");
        conv(
            &store,
            7,
            "Harborview loft lease",
            "landlord@harborview.test",
            "lease terms and deposit for the harborview loft",
            1_000,
        );
        conv(
            &store,
            7,
            "Re: Harborview loft lease",
            "landlord@harborview.test",
            "deposit receipt harborview",
            1_100,
        );
        conv(
            &store,
            7,
            "Re: Harborview loft lease",
            "landlord@harborview.test",
            "thanks confirmed",
            1_200,
        );
        let matter = store
            .with_conn(|conn| {
                let m =
                    create_matter(conn, "Harborview lease", "", 10_000, KbSource::User).unwrap();
                file_matter(conn, m, 7, 10_050, KbSource::Model).unwrap();
                m
            })
            .unwrap();
        // The oldest member already carries a filing decision, so the
        // tick claims the two unfiled members with lineage.
        mark_filed(&store, 1_000, matter);

        let mut calls = 0;
        let mut document = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                calls += 1;
                document = request.messages.last().unwrap().1.clone();
                Ok(file_payload(matter))
            };
            tick_with(&store, &mut llm)
        };
        assert_eq!(
            outcome,
            FilingOutcome::Filed {
                conversation_id: 7,
                matter_id: matter,
                created: false
            }
        );
        assert_eq!(calls, 1, "one call per conversation");
        assert!(
            document.contains("lineage=yes"),
            "candidates feed the prompt"
        );
        assert!(document.contains("Messages in thread: 3"));
        assert!(
            document.contains("Thread dates:"),
            "thread summary is rendered"
        );
        for message_id in [1_100i64, 1_200] {
            assert_eq!(
                filing_row(&store, message_id),
                ("filed".to_string(), None, Some(matter)),
                "every unfiled member filed to the lineage matter"
            );
        }
        assert_eq!(
            member_conversations(&store, matter),
            vec![(7, "model".to_string())]
        );
        assert_eq!(
            pair_events(&store, matter, 7),
            2,
            "seed filing + one tick filing"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The vector candidate source is suggestion-only end to end: the
    /// similar neighbor's matter reaches the prompt marked
    /// vector=yes, and ONLY the model's decision files anything — a
    /// create decision files the created matter, never the
    /// vector-suggested one.
    #[test]
    fn vector_candidates_are_suggestions_and_never_auto_file() {
        let (store, dir) = crafted("tick-vector");
        conv(
            &store,
            7,
            "Cove tide tables",
            "harbormaster@zephyr.test",
            "spring tide tables cove",
            1_000,
        );
        conv(
            &store,
            8,
            "Moorhead deed",
            "notary@moorhead.test",
            "moorhead purchase deed completion",
            2_000,
        );
        let suggested = store
            .with_conn(|conn| {
                let matter =
                    create_matter(conn, "Quiet mooring", "", 12_000, KbSource::User).unwrap();
                file_matter(conn, matter, 8, 12_050, KbSource::Model).unwrap();

                let mut fake = FakeEmbedder::new();
                fake.make_similar(
                    "spring tide tables cove",
                    "moorhead purchase deed completion",
                );
                let near = fake
                    .embed_passages(&["spring tide tables cove"])
                    .unwrap()
                    .remove(0);
                let filed = fake
                    .embed_passages(&["moorhead purchase deed completion"])
                    .unwrap()
                    .remove(0);
                upsert_embeddings_for_message(conn, 1_000, 7, fake.model_hash(), 1, 5_000, &[near])
                    .unwrap();
                upsert_embeddings_for_message(
                    conn,
                    2_000,
                    8,
                    fake.model_hash(),
                    1,
                    5_000,
                    &[filed],
                )
                .unwrap();
                Ok::<_, rusqlite::Error>(matter)
            })
            .unwrap()
            .unwrap();
        mark_filed(&store, 2_000, suggested);

        let mut document = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                document = request.messages.last().unwrap().1.clone();
                Ok(create_payload("Fresh mooring question"))
            };
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed {
            matter_id: created,
            created: is_created,
            ..
        } = outcome
        else {
            panic!("expected Filed, got {outcome:?}");
        };
        assert!(is_created);
        assert!(
            document.contains(&format!("id={suggested} vector=yes")),
            "the vector-sourced matter reaches the prompt with its marker"
        );
        assert!(!document.contains("lineage=yes"));
        assert_eq!(
            filing_row(&store, 1_000),
            ("filed".to_string(), None, Some(created)),
            "the model's create decision files, not the vector suggestion"
        );
        assert_ne!(created, suggested);
        assert_eq!(
            member_conversations(&store, suggested),
            vec![(8, "model".to_string())],
            "the suggested matter never gains the conversation by itself"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The create path: no candidates renders the create hint, the
    /// model's title lands as a fresh band matter, and the
    /// conversation is its (only) member.
    #[test]
    fn create_path_mints_a_band_matter_with_the_model_title() {
        let (store, dir) = crafted("tick-create");
        conv(
            &store,
            8,
            "Chimney rebuild",
            "ops@acmeroof.test",
            "quote for the chimney rebuild",
            ANCHOR_DATE,
        );
        let mut document = String::new();
        let outcome = {
            let mut llm = |request: &FilingRequest| {
                document = request.messages.last().unwrap().1.clone();
                Ok(create_payload("Chimney rebuild"))
            };
            tick_with(&store, &mut llm)
        };
        let FilingOutcome::Filed {
            conversation_id,
            matter_id,
            created,
        } = outcome
        else {
            panic!("expected Filed, got {outcome:?}");
        };
        assert_eq!(conversation_id, 8);
        assert!(created);
        assert!(matter_id >= MATTER_ID_BAND_BASE);
        assert!(
            document.contains("None — reply with"),
            "empty candidate list hints create"
        );
        let (name, status): (String, String) = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT name, status FROM matters WHERE entity_id = ?1",
                    params![matter_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            (name.as_str(), status.as_str()),
            ("Chimney rebuild", "active")
        );
        assert_eq!(
            member_conversations(&store, matter_id),
            vec![(8, "model".to_string())]
        );
        assert_eq!(
            filing_row(&store, ANCHOR_DATE),
            ("filed".to_string(), None, Some(matter_id))
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Observations ride the write-verified seam: with the alias book
    /// seeded (a rebuild ran) the fact lands entity-stamped; without
    /// it the write refuses, the observation drops (counted), and the
    /// filing itself is unaffected.
    #[test]
    fn observations_land_verified_or_drop_never_fatal() {
        let with_book = {
            let (store, dir) = crafted("tick-obs-book");
            conv(
                &store,
                9,
                "Roof repair quote",
                "ops@acmeroof.example",
                "Hello,\n\nAcme Roofing quoted the repairs at 4,200 EUR.\nRegards",
                2_000,
            );
            store
                .with_conn(|conn| rebuild_kb(conn, 3_000))
                .unwrap()
                .unwrap();
            let payload = r#"{"action":"create","title":"Roof repair","observations":[{"kind":"org","value":"Acme Roofing","evidence_span":"Acme Roofing quoted the repairs"}]}"#.to_string();
            let outcome = tick_with(&store, &mut |_| Ok(payload.clone()));
            assert!(matches!(outcome, FilingOutcome::Filed { .. }));
            let (facts, entity): (i64, Option<i64>) = store
                .with_conn(|conn| {
                    conn.query_row(
                        "SELECT COUNT(*), MAX(entity_id) FROM facts WHERE kind = 'entity_mention'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                })
                .unwrap()
                .unwrap();
            drop(store);
            std::fs::remove_dir_all(&dir).unwrap();
            (facts, entity)
        };
        assert_eq!(with_book.0, 1, "one observation landed");
        let expected_entity = with_book.1.expect("entity-stamped through the alias book");

        let (store, dir) = crafted("tick-obs-nobook");
        conv(
            &store,
            9,
            "Roof repair quote",
            "ops@acmeroof.example",
            "Hello,\n\nAcme Roofing quoted the repairs at 4,200 EUR.\nRegards",
            2_000,
        );
        let payload = r#"{"action":"create","title":"Roof repair","observations":[{"kind":"org","value":"Acme Roofing","evidence_span":"Acme Roofing quoted the repairs"}]}"#.to_string();
        let outcome = tick_with(&store, &mut |_| Ok(payload.clone()));
        assert!(
            matches!(outcome, FilingOutcome::Filed { .. }),
            "a dropped observation is never fatal"
        );
        let facts: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM facts WHERE kind = 'entity_mention'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(facts, 0, "no alias book, no subject: the seam refused");
        let filed: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings WHERE state = 'filed'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(filed, 1);
        // The booked store's entity id is real: the same fixture with
        // the book resolves to the sender's person entity.
        assert!(expected_entity > 0 && expected_entity < MATTER_ID_BAND_BASE);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A retryable LLM failure writes nothing; the same conversation
    /// re-claims next tick and files normally, and the streak resets.
    #[test]
    fn retryable_writes_nothing_then_succeeds_on_the_next_tick() {
        let (store, dir) = crafted("tick-retryable");
        conv(
            &store,
            7,
            "A subject",
            "someone@example.test",
            "Body one.",
            1_000,
        );
        let outcome = tick_with(&store, &mut |_| Err(LlmCallError::Retryable));
        assert_eq!(outcome, FilingOutcome::Retryable);
        let rows: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM message_filings", [], |r| r.get(0))
            })
            .unwrap()
            .unwrap();
        assert_eq!(rows, 0);
        let events: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM entity_events", [], |r| r.get(0))
            })
            .unwrap()
            .unwrap();
        assert_eq!(events, 0, "no ledger writes on a retryable");
        assert_eq!(state_value(&store, "filing_retry_streak_count"), Some(1));

        let outcome = tick_with(&store, &mut |_| Ok(create_payload("Filed later")));
        assert!(matches!(
            outcome,
            FilingOutcome::Filed { created: true, .. }
        ));
        assert_eq!(state_value(&store, "filing_retry_streak_count"), Some(0));
        assert_eq!(state_value(&store, "filing_retry_streak_conv"), Some(0));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The transport breaker: two retryables leave the conversation
    /// claimable, the third stamps `transport` terminal failures for
    /// its claimable messages, and the conversation is never
    /// re-claimed.
    #[test]
    fn transport_streak_goes_terminal_then_skips() {
        let (store, dir) = crafted("tick-transport");
        conv(
            &store,
            7,
            "A subject",
            "someone@example.test",
            "Body one.",
            1_000,
        );
        conv(
            &store,
            7,
            "Re: A subject",
            "someone@example.test",
            "Body two.",
            1_100,
        );
        assert_eq!(
            tick_with(&store, &mut |_| Err(LlmCallError::Retryable)),
            FilingOutcome::Retryable
        );
        assert_eq!(
            tick_with(&store, &mut |_| Err(LlmCallError::Retryable)),
            FilingOutcome::Retryable
        );
        assert_eq!(
            tick_with(&store, &mut |_| Err(LlmCallError::Retryable)),
            FilingOutcome::TransportTerminal
        );
        for message_id in [1_000i64, 1_100] {
            assert_eq!(
                filing_row(&store, message_id),
                (
                    "terminal_failed".to_string(),
                    Some("transport".to_string()),
                    None
                )
            );
        }
        let outcome = tick_with(&store, &mut |_| {
            panic!("terminal rows are never re-claimed")
        });
        assert_eq!(outcome, FilingOutcome::Idle { deferred: None });
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Parse and length failures are terminal for the conversation's
    /// claimable messages with the fixed fail_reason codes.
    #[test]
    fn parse_and_length_failures_are_terminal_with_fixed_reasons() {
        let (store, dir) = crafted("tick-parse-length");
        conv(
            &store,
            7,
            "A subject",
            "someone@example.test",
            "Body one.",
            1_000,
        );
        assert_eq!(
            tick_with(&store, &mut |_| Err(LlmCallError::Terminal)),
            FilingOutcome::TerminalLength
        );
        assert_eq!(
            filing_row(&store, 1_000),
            (
                "terminal_failed".to_string(),
                Some("length".to_string()),
                None
            )
        );

        conv(
            &store,
            8,
            "Another",
            "someone@example.test",
            "Body two.",
            900,
        );
        // Both ladder attempts fail validation (unknown matter id).
        let outcome = tick_with(&store, &mut |_| {
            Ok(r#"{"action":"file","matter_id":999,"observations":[]}"#.to_string())
        });
        assert_eq!(outcome, FilingOutcome::TerminalParse);
        assert_eq!(
            filing_row(&store, 900),
            (
                "terminal_failed".to_string(),
                Some("parse".to_string()),
                None
            )
        );
        assert_eq!(
            tick_with(&store, &mut |_| Ok(create_payload("x"))),
            FilingOutcome::Idle { deferred: None }
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The yield flag pauses claiming before anything is touched: no
    /// anchor, no scheduler rows, no LLM call.
    #[test]
    fn yield_flag_pauses_claiming() {
        let (store, dir) = crafted("tick-yield");
        conv(
            &store,
            7,
            "A subject",
            "someone@example.test",
            "Body one.",
            1_000,
        );
        let outcome = filing_tick(
            &store,
            Some("test-model"),
            &mut |_| panic!("the model must not be called while yielding"),
            &|| true,
            5_000,
        )
        .unwrap();
        assert_eq!(outcome, FilingOutcome::Idle { deferred: None });
        assert_eq!(
            state_value(&store, FILING_ANCHOR_MS_KEY),
            None,
            "no anchor while paused"
        );
        assert_eq!(picks_counter(&store), 0);
        let outcome = tick_with(&store, &mut |_| Ok(create_payload("After pause")));
        assert!(matches!(outcome, FilingOutcome::Filed { .. }));
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The anchor initializes once at the first tick that sees mail
    /// and never moves again — newer arrivals land in the live lane
    /// instead.
    #[test]
    fn anchor_initializes_once_and_never_recomputes() {
        let (store, dir) = crafted("tick-anchor");
        conv(
            &store,
            7,
            "A subject",
            "someone@example.test",
            "Body one.",
            5_000,
        );
        tick_with(&store, &mut |_| Ok(create_payload("First")));
        assert_eq!(state_value(&store, FILING_ANCHOR_MS_KEY), Some(5_000));

        conv(
            &store,
            12,
            "Newer",
            "someone@example.test",
            "Body two.",
            9_000,
        );
        tick_with(&store, &mut |_| Ok(create_payload("Second")));
        assert_eq!(
            state_value(&store, FILING_ANCHOR_MS_KEY),
            Some(5_000),
            "the anchor is never recomputed"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Scheduler state persists across ticks: four humans file on the
    /// H slots, the fifth tick takes the A slot and aging (persisted
    /// wait counters) picks the longer-waiting bucket automated over
    /// a later-arriving live one.
    #[test]
    fn scheduler_state_persists_and_picks_h_h_h_h_a_across_ticks() {
        let (store, dir) = crafted("tick-hhhha");
        for (conversation, date) in [(1i64, 4_000), (2, 3_900), (3, 3_800), (4, 3_700)] {
            conv(
                &store,
                conversation,
                "Human thread",
                "someone@example.test",
                "Body.",
                date,
            );
        }
        conv(
            &store,
            11,
            "Newsletter",
            "noreply@news.test",
            "Digest.",
            1_500,
        );
        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(create_payload("m1")))),
            Some(1)
        );
        // A live-lane automated conversation arrives mid-drain; it
        // will have waited fewer decisions than the bucket one.
        conv(&store, 13, "Live bot", "noreply@alert.test", "Ping.", 4_200);
        assert_eq!(picks_counter(&store), 1);

        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(create_payload("m2")))),
            Some(2)
        );
        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(create_payload("m3")))),
            Some(3)
        );
        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(create_payload("m4")))),
            Some(4)
        );
        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(create_payload("m5")))),
            Some(11),
            "the A slot takes the longest-waiting automated, not the live newcomer"
        );
        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(create_payload("m6")))),
            Some(13)
        );
        assert_eq!(
            picks_counter(&store),
            6,
            "one counter per decision, persisted"
        );
        assert_eq!(
            tick_with(&store, &mut |_| Ok(create_payload("m7"))),
            FilingOutcome::Idle { deferred: None }
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Both origins plus the unthreaded singleton flow one path:
    /// mirrored rowids/ids, import-band conversations, and a NULL
    /// conversation filed under its negative singleton key.
    #[test]
    fn both_origins_and_unthreaded_singletons_file_identically() {
        let (store, dir) = crafted("tick-origins");
        let band = IMPORT_CONVERSATION_BAND_BASE + 5;
        insert_msg(
            &store,
            1,
            101,
            Some(7),
            "Mirrored thread",
            "a@mirror.test",
            "mirrored body",
            1_100,
        );
        insert_msg(
            &store,
            2,
            102,
            Some(7),
            "Re: Mirrored thread",
            "a@mirror.test",
            "mirrored reply",
            1_000,
        );
        insert_msg(
            &store,
            -1,
            -101,
            Some(band),
            "Imported thread",
            "b@import.test",
            "imported body",
            1_080,
        );
        insert_msg(
            &store,
            -2,
            -102,
            Some(band),
            "Re: Imported thread",
            "b@import.test",
            "imported reply",
            1_050,
        );
        insert_msg(
            &store,
            3,
            501,
            None,
            "Unthreaded note",
            "c@loose.test",
            "standalone body",
            900,
        );
        for message_id in [101i64, 102, -101, -102, 501] {
            extraction_done(&store, message_id);
        }

        let mut created = 0;
        let mut llm = move |_: &FilingRequest| {
            created += 1;
            Ok(create_payload(&format!("Matter {created}")))
        };
        assert_eq!(filed_conversation(tick_with(&store, &mut llm)), Some(7));
        assert_eq!(filed_conversation(tick_with(&store, &mut llm)), Some(band));
        assert_eq!(
            filed_conversation(tick_with(&store, &mut llm)),
            Some(-501),
            "the singleton files under its negative key"
        );
        assert_eq!(
            tick_with(&store, &mut llm),
            FilingOutcome::Idle { deferred: None }
        );

        let conversations: Vec<i64> = store
            .with_conn(|conn| {
                let mut stmt = conn
                    .prepare("SELECT DISTINCT conversation_id FROM matter_members ORDER BY 1")
                    .unwrap();
                let mapped = stmt.query_map([], |r| r.get(0)).unwrap();
                mapped.collect::<Result<Vec<_>, _>>().unwrap()
            })
            .unwrap();
        assert_eq!(conversations, vec![-501, 7, band]);
        let decided: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM message_filings WHERE state = 'filed'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(decided, 5, "every member of every origin filed");
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Counts mirror the claim predicate's version window: a stale
    /// filing row (an older version than the claim SQL honors) leaves
    /// its message pending, and a future-version row still counts as
    /// decided, exactly as the claim SQL treats it.
    #[test]
    fn filing_counts_follow_the_claim_version_window() {
        let (store, dir) = crafted("tick-counts");
        conv(
            &store,
            7,
            "A subject",
            "someone@example.test",
            "Body one.",
            1_000,
        );
        conv(
            &store,
            8,
            "Another",
            "someone@example.test",
            "Body two.",
            900,
        );
        conv(
            &store,
            9,
            "Third",
            "someone@example.test",
            "Body three.",
            800,
        );
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_filings (message_id, state, filing_version, updated_ms)
                     VALUES (1_000, 'filed', ?1, 1)",
                    params![FILING_VERSION as i64 - 1],
                )
            })
            .unwrap()
            .unwrap();
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO message_filings (message_id, state, filing_version, updated_ms)
                     VALUES (900, 'filed', ?1, 1)",
                    params![FILING_VERSION as i64 + 99],
                )
            })
            .unwrap()
            .unwrap();
        mark_filed(&store, 800, 5);
        let counts = filing_counts(&store).unwrap();
        assert_eq!(
            counts.filed, 2,
            "current-version and future-version rows count"
        );
        assert_eq!(counts.pending, 1, "the stale row's message stays claimable");
        assert_eq!(counts.failed, 0);
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The ledger law at the tick level: a user unfile suppresses the
    /// later model file (no member row) while the pipeline still
    /// records its decision — the conversation is never re-asked.
    #[test]
    fn user_unfile_suppresses_model_membership_but_decides_the_conversation() {
        let (store, dir) = crafted("tick-suppressed");
        conv(
            &store,
            7,
            "Harborview",
            "landlord@harborview.test",
            "lease terms",
            1_000,
        );
        conv(
            &store,
            7,
            "Re: Harborview",
            "landlord@harborview.test",
            "deposit",
            1_100,
        );
        let matter = store
            .with_conn(|conn| {
                let m =
                    create_matter(conn, "Harborview lease", "", 10_000, KbSource::User).unwrap();
                file_matter(conn, m, 7, 10_050, KbSource::User).unwrap();
                unfile_matter(conn, m, 7, 10_100, KbSource::User).unwrap();
                m
            })
            .unwrap();
        // Lineage still points at the matter (bookkeeping), so the
        // model is offered it and files it.
        mark_filed(&store, 1_000, matter);
        let outcome = tick_with(&store, &mut |_| Ok(file_payload(matter)));
        assert_eq!(
            outcome,
            FilingOutcome::Filed {
                conversation_id: 7,
                matter_id: matter,
                created: false
            }
        );
        assert_eq!(
            member_conversations(&store, matter),
            vec![],
            "user word wins the ledger"
        );
        assert_eq!(
            pair_events(&store, matter, 7),
            2,
            "the model attempt is logged for audit"
        );
        assert_eq!(
            filing_row(&store, 1_100),
            ("filed".to_string(), None, Some(matter)),
            "the pipeline decision stands: no re-ask"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Byte-dump of the fact columns the filing seam writes, cell
    /// formatting matching the kb testkit dump.
    fn filing_facts_dump(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT id, kind, subject, predicate, value, status, source, model_id,
                        message_id, entity_id, polarity, temporal_status, evidence
                   FROM facts ORDER BY id",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |row| {
                let mut cells = Vec::with_capacity(13);
                for index in 0..13 {
                    cells.push(format!("{:?}", row.get::<_, SqlValue>(index)?));
                }
                Ok(cells.join("|"))
            })
            .unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }

    /// The shared ledger-law drain: conversation 7 creates with the
    /// given payload (starter body carries the observation spans),
    /// conversation 8 files into the seeded matter, then the
    /// incremental snapshot — matters, membership, entities, and the
    /// seam-written facts — is byte-compared against a rebuild replay.
    /// Returns the post-drain snapshot for variant assertions.
    fn ledger_law_drain(
        tag: &str,
        alpha_body: &str,
        alpha_payload: &str,
    ) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
        let (store, dir) = crafted(tag);
        conv(&store, 7, "Alpha thread", "a@alpha.test", alpha_body, 2_000);
        conv(
            &store,
            7,
            "Re: Alpha thread",
            "a@alpha.test",
            "alpha reply",
            2_100,
        );
        conv(&store, 8, "Beta thread", "b@beta.test", "beta body", 1_000);
        conv(
            &store,
            8,
            "Re: Beta thread",
            "b@beta.test",
            "beta reply",
            1_100,
        );
        let seeded = store
            .with_conn(|conn| {
                let m = create_matter(conn, "Beta matter", "", 3_000, KbSource::User).unwrap();
                file_matter(conn, m, 8, 3_050, KbSource::Model).unwrap();
                Ok::<_, rusqlite::Error>(m)
            })
            .unwrap()
            .unwrap();
        // A real store always carries the kb projection before filing
        // runs; seed it so the entities dump covers persons too — and
        // the alias book resolves observation subjects.
        store
            .with_conn(|conn| rebuild_kb(conn, 3_100))
            .unwrap()
            .unwrap();
        mark_filed(&store, 1_000, seeded);

        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(alpha_payload.to_string()))),
            Some(7)
        );
        assert_eq!(
            filed_conversation(tick_with(&store, &mut |_| Ok(file_payload(seeded)))),
            Some(8)
        );
        assert_eq!(
            tick_with(&store, &mut |_| Ok(create_payload("x"))),
            FilingOutcome::Idle { deferred: None }
        );

        let snapshot = |store: &Store| {
            store
                .with_conn(|conn| {
                    Ok::<_, rusqlite::Error>((
                        dump(conn, "matters", "entity_id"),
                        dump(conn, "matter_members", "matter_entity_id, conversation_id"),
                        dump(conn, "entities", "entity_id"),
                        filing_facts_dump(conn),
                    ))
                })
                .unwrap()
                .unwrap()
        };
        let before = snapshot(&store);
        store
            .with_conn(|conn| rebuild_kb(conn, 6_000))
            .unwrap()
            .unwrap();
        let after = snapshot(&store);
        assert_eq!(
            before, after,
            "incremental writes == rebuild replay, byte for byte"
        );
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
        before
    }

    /// THE LEDGER LAW TEST: the matters projection the incremental
    /// tick writes is byte-identical to what a full rebuild replays
    /// from the same events.
    #[test]
    fn incremental_filings_match_rebuild_replay() {
        let before = ledger_law_drain(
            "tick-ledger-law",
            "alpha body",
            &create_payload("Alpha matter"),
        );
        assert!(before.0.len() >= 2, "seeded matter plus the created one");
    }

    /// The same law with observations riding the create path: two
    /// verifiable observations land through the seam, the unfindable
    /// span drops before the write, and the rebuild still replays the
    /// identical bytes.
    #[test]
    fn incremental_filings_with_observations_match_rebuild_replay() {
        let payload = r#"{"action":"create","title":"Alpha matter","observations":[
            {"kind":"org","value":"Alpha Works","evidence_span":"from Alpha Works"},
            {"kind":"name","value":"Ann Archer","evidence_span":"signed Ann Archer"},
            {"kind":"org","value":"Ghost Co","evidence_span":"appears nowhere in the body"}
        ]}"#;
        let before = ledger_law_drain(
            "tick-ledger-law-obs",
            "alpha body from Alpha Works signed Ann Archer",
            payload,
        );
        assert_eq!(before.3.len(), 2, "the two verifiable observations landed");
        assert!(
            before.3.iter().all(|row| !row.contains("Ghost Co")),
            "the unfindable span dropped before the write"
        );
        assert!(before.3.iter().any(|row| row.contains("Alpha Works")));
        assert!(before.3.iter().any(|row| row.contains("Ann Archer")));
    }

    /// Determinism: two identical crafted stores, drained with the
    /// same decision sequence, land identical matter ids and
    /// membership.
    #[test]
    fn identical_stores_drain_to_identical_matters() {
        fn fixture(tag: &str) -> (Vec<String>, Vec<String>) {
            let (store, dir) = crafted(tag);
            conv(
                &store,
                7,
                "Alpha thread",
                "a@alpha.test",
                "alpha body",
                2_000,
            );
            conv(&store, 8, "Beta thread", "b@beta.test", "beta body", 1_900);
            conv(
                &store,
                9,
                "Gamma thread",
                "c@gamma.test",
                "gamma body",
                1_800,
            );
            let mut created = 0;
            let mut llm = move |_: &FilingRequest| {
                created += 1;
                Ok(create_payload(&format!("Matter {created}")))
            };
            for _ in 0..3 {
                tick_with(&store, &mut llm);
            }
            let matters = store
                .with_conn(|conn| dump(conn, "matters", "entity_id"))
                .unwrap();
            let members = store
                .with_conn(|conn| dump(conn, "matter_members", "matter_entity_id, conversation_id"))
                .unwrap();
            drop(store);
            std::fs::remove_dir_all(&dir).unwrap();
            (matters, members)
        }
        let first = fixture("tick-determinism-a");
        let second = fixture("tick-determinism-b");
        assert_eq!(first.0, second.0, "identical matter ids and rows");
        assert_eq!(first.1, second.1, "identical membership");
    }

    #[test]
    fn civil_date_helpers_render_and_round_trip() {
        assert_eq!(render_date(0), None);
        assert_eq!(render_date(-5), None);
        let day = days_from_civil(2026, 9, 23) * MS_PER_DAY;
        assert_eq!(render_date(day), Some("2026-09-23".to_string()));
        assert_eq!(days_from_civil(2024, 1, 1), 19_723, "known epoch anchor");
        for (year, month, day) in [(2026, 9, 23), (2028, 2, 29), (1970, 1, 1), (1969, 12, 31)] {
            let days = days_from_civil(year, month, day);
            assert_eq!(civil_from_days(days), (year, month, day));
        }
    }

    fn filed_conversation(outcome: FilingOutcome) -> Option<i64> {
        match outcome {
            FilingOutcome::Filed {
                conversation_id, ..
            }
            | FilingOutcome::TagsOnly { conversation_id } => Some(conversation_id),
            _ => None,
        }
    }
}
