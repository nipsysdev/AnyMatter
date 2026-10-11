//! Ledger-derived matters: the `matters` and `matter_members`
//! projection plus the writer APIs that append its events. A matter
//! exists iff its event history says so — [`create_matter`] appends a
//! `matter_create` event and materializes the same rows replay would
//! build, so every rebuild re-derives identical rows from the ledger.
//! The id and filing laws live in the `super` module docblock.
//!
//! FILING LAW: file/unfile events apply in id order with user
//! authority winning — a user unfile of (matter, conversation)
//! suppresses any later model file of the pair until a user file
//! follows, and a model unfile never removes a user-filed member.
//! The replay walks the law with an in-memory suppression set; the
//! immediate write path derives the same state from the ledger before
//! appending, so both produce identical rows.
//!
//! STATUS PIN LAW: a user-source status event pins the matter's
//! status until the next user-source status event. Model status
//! events still log for audit but never override a user pin — the
//! same precedence the filing law gives user unfiles. Replay derives
//! the pin from the log in [`finalize_matters`]; the immediate write
//! path checks the pin before touching the column.

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::Value;

use crate::store::kb::{MATTER_ID_BAND_BASE, ORG_ID_BAND_BASE};

/// Who authored a ledger write; SQL stores the lowercase form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KbSource {
    User,
    Model,
}

impl KbSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Model => "model",
        }
    }
}

/// The next free band id: one past the largest matter id the ledger
/// or the live projection already names, bounded above by the org
/// band so organization ids never push matter allocation. Retire
/// events keep their create event in history, so the scan never
/// re-offers a retired id. Allocation refuses at the band boundary
/// rather than leaking into the org band.
fn next_matter_entity_id(tx: &Transaction<'_>) -> rusqlite::Result<i64> {
    let largest: Option<i64> = tx.query_row(
        "SELECT MAX(id) FROM (
           SELECT matter_entity_id AS id FROM entity_events
             WHERE matter_entity_id >= ?1 AND matter_entity_id < ?2
            UNION ALL
            SELECT entity_id AS id FROM entities WHERE entity_id >= ?1 AND entity_id < ?2
          )",
        params![MATTER_ID_BAND_BASE, ORG_ID_BAND_BASE],
        |r| r.get(0),
    )?;
    let next = largest.map_or(MATTER_ID_BAND_BASE, |id| id + 1);
    if next >= ORG_ID_BAND_BASE {
        return Err(rusqlite::Error::InvalidParameterName(
            "matter entity id space exhausted".to_string(),
        ));
    }
    Ok(next)
}

fn append_event(
    tx: &Transaction<'_>,
    kind: &str,
    matter: i64,
    conversation: Option<i64>,
    payload: &str,
    source: KbSource,
    now_ms: u64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO entity_events
            (at_unix_ms, kind, matter_entity_id, conversation_id, payload, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            now_ms as i64,
            kind,
            matter,
            conversation,
            payload,
            source.as_str()
        ],
    )?;
    Ok(())
}

fn payload_json(payload: &str) -> Option<Value> {
    serde_json::from_str(payload).ok()
}

/// Land the entity and matters rows for one matter id, keeping any
/// row an earlier event in this replay already created (first
/// creation wins its stamps); a create payload refreshes the details.
/// Stamps come from the driving event, never wall time.
fn materialize_matter(
    tx: &Transaction<'_>,
    matter: i64,
    name: &str,
    summary: &str,
    at_unix_ms: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
         VALUES (?1, 'matter', ?2, ?2)
         ON CONFLICT(entity_id) DO NOTHING",
        params![matter, at_unix_ms],
    )?;
    tx.execute(
        "INSERT INTO matters (entity_id, name, summary, status)
         VALUES (?1, ?2, ?3, 'active')
         ON CONFLICT(entity_id) DO UPDATE SET
           name = excluded.name,
           summary = excluded.summary",
        params![matter, name, summary],
    )?;
    Ok(())
}

/// Materialize a matter a filing event references without any
/// `matter_create` in history: empty details, active status — replay
/// of pre-matter_create histories stays possible.
fn lazily_materialize_matter(
    tx: &Transaction<'_>,
    matter: i64,
    at_unix_ms: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
         VALUES (?1, 'matter', ?2, ?2)
         ON CONFLICT(entity_id) DO NOTHING",
        params![matter, at_unix_ms],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO matters (entity_id, name, summary, status)
         VALUES (?1, '', '', 'active')",
        params![matter],
    )?;
    Ok(())
}

fn upsert_member(
    tx: &Transaction<'_>,
    matter: i64,
    conversation: i64,
    source: KbSource,
    at_unix_ms: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO matter_members
            (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(matter_entity_id, conversation_id)
           DO UPDATE SET provenance = ?3",
        params![matter, conversation, source.as_str(), at_unix_ms],
    )?;
    Ok(())
}

/// The filing state of (matter, conversation) implied by the ledger:
/// the last file/unfile event for the pair decides what a new event
/// may change. The replay walks the same law event by event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairState {
    None,
    UserFiled,
    ModelFiled,
    Suppressed,
}

fn pair_state(tx: &Transaction<'_>, matter: i64, conversation: i64) -> rusqlite::Result<PairState> {
    let last: Option<(String, String)> = tx
        .query_row(
            "SELECT kind, source FROM entity_events
              WHERE matter_entity_id = ?1 AND conversation_id = ?2
                AND kind IN ('matter_file','matter_unfile')
              ORDER BY id DESC LIMIT 1",
            params![matter, conversation],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(
        match last
            .as_ref()
            .map(|(kind, source)| (kind.as_str(), source.as_str()))
        {
            Some(("matter_file", "user")) => PairState::UserFiled,
            Some(("matter_file", "model")) => PairState::ModelFiled,
            Some(("matter_unfile", "user")) => PairState::Suppressed,
            _ => PairState::None,
        },
    )
}

fn ensure_matter(tx: &Transaction<'_>, matter_id: i64) -> rusqlite::Result<()> {
    let present: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM matters WHERE entity_id = ?1)",
        params![matter_id],
        |r| r.get(0),
    )?;
    if present {
        Ok(())
    } else {
        Err(rusqlite::Error::InvalidParameterName(
            "matter not found".to_string(),
        ))
    }
}

/// Append a `matter_create` event at the next band id and materialize
/// its rows; no members. The event is the matter's survival: rebuilds
/// re-create it at the identical id from the identical ledger.
pub(crate) fn create_matter(
    conn: &Connection,
    name: &str,
    summary: &str,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<i64> {
    let tx = conn.unchecked_transaction()?;
    let matter = create_matter_tx(&tx, name, summary, now_ms, source)?;
    tx.commit()?;
    Ok(matter)
}

pub(crate) fn create_matter_tx(
    tx: &Transaction<'_>,
    name: &str,
    summary: &str,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<i64> {
    let matter = next_matter_entity_id(tx)?;
    let payload = serde_json::json!({ "name": name, "summary": summary }).to_string();
    append_event(tx, "matter_create", matter, None, &payload, source, now_ms)?;
    materialize_matter(tx, matter, name, summary, now_ms as i64)?;
    Ok(matter)
}

/// Rename through a `matter_update` event; replay applies the same
/// last-write-wins name the immediate write lands.
pub(crate) fn rename_matter(
    conn: &Connection,
    matter_id: i64,
    name: &str,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    ensure_matter(&tx, matter_id)?;
    let payload = serde_json::json!({ "name": name }).to_string();
    append_event(
        &tx,
        "matter_update",
        matter_id,
        None,
        &payload,
        source,
        now_ms,
    )?;
    tx.execute(
        "UPDATE matters SET name = ?2 WHERE entity_id = ?1",
        params![matter_id, name],
    )?;
    tx.commit()
}

/// A matter's display name by entity id — the status payload's
/// current-matter lookup. Absent for an unknown id.
pub(crate) fn matter_name(conn: &Connection, matter_id: i64) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT name FROM matters WHERE entity_id = ?1",
        params![matter_id],
        |r| r.get(0),
    )
    .optional()
}

/// Set the current status: a `matter_update` event for the ledger plus
/// an authored `matter_status_events` row — the status column is the
/// derived view of that log, so rebuilds reproduce the same value.
/// The status pin law applies immediately: a model write after a user
/// status event logs for audit but leaves the pinned column alone.
pub(crate) fn set_matter_status(
    conn: &Connection,
    matter_id: i64,
    status: &str,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    if !matches!(status, "active" | "paused" | "closed") {
        return Err(rusqlite::Error::InvalidParameterName(
            "matter status must be active, paused, or closed".to_string(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    ensure_matter(&tx, matter_id)?;
    let from: String = tx.query_row(
        "SELECT status FROM matters WHERE entity_id = ?1",
        params![matter_id],
        |r| r.get(0),
    )?;
    let user_pin: Option<String> = tx
        .query_row(
            "SELECT to_status FROM matter_status_events
              WHERE matter_entity_id = ?1 AND source = 'user'
              ORDER BY id DESC LIMIT 1",
            params![matter_id],
            |r| r.get(0),
        )
        .optional()?;
    let pinned = source == KbSource::Model && user_pin.is_some();
    let payload = serde_json::json!({ "status": status }).to_string();
    append_event(
        &tx,
        "matter_update",
        matter_id,
        None,
        &payload,
        source,
        now_ms,
    )?;
    tx.execute(
        "INSERT INTO matter_status_events
            (matter_entity_id, from_status, to_status, at_unix_ms, source)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![matter_id, from, status, now_ms as i64, source.as_str()],
    )?;
    if !pinned {
        tx.execute(
            "UPDATE matters SET status = ?2 WHERE entity_id = ?1",
            params![matter_id, status],
        )?;
    }
    tx.commit()
}

/// File a conversation under a matter. The row move honors the filing
/// law immediately: a model file after a user unfile leaves the pair
/// unfiled, and no model write downgrades a user-filed member.
pub(crate) fn file_matter(
    conn: &Connection,
    matter_id: i64,
    conversation_id: i64,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    file_matter_tx(&tx, matter_id, conversation_id, now_ms, source)?;
    tx.commit()
}

pub(crate) fn file_matter_tx(
    tx: &Transaction<'_>,
    matter_id: i64,
    conversation_id: i64,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    let state = pair_state(tx, matter_id, conversation_id)?;
    append_event(
        tx,
        "matter_file",
        matter_id,
        Some(conversation_id),
        "{}",
        source,
        now_ms,
    )?;
    match (source, state) {
        (KbSource::Model, PairState::Suppressed) => Ok(()),
        (KbSource::Model, PairState::UserFiled) => Ok(()),
        _ => {
            lazily_materialize_matter(tx, matter_id, now_ms as i64)?;
            upsert_member(tx, matter_id, conversation_id, source, now_ms as i64)
        }
    }
}

/// Unfile a conversation: a user unfile removes any member row, a
/// model unfile only ever removes its own provenance.
pub(crate) fn unfile_matter(
    conn: &Connection,
    matter_id: i64,
    conversation_id: i64,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    append_event(
        &tx,
        "matter_unfile",
        matter_id,
        Some(conversation_id),
        "{}",
        source,
        now_ms,
    )?;
    if source == KbSource::Model {
        tx.execute(
            "DELETE FROM matter_members
              WHERE matter_entity_id = ?1 AND conversation_id = ?2
                AND provenance = 'model'",
            params![matter_id, conversation_id],
        )?;
    } else {
        tx.execute(
            "DELETE FROM matter_members
              WHERE matter_entity_id = ?1 AND conversation_id = ?2",
            params![matter_id, conversation_id],
        )?;
    }
    tx.commit()
}

/// The matter's member conversations — exact, ascending, stable
/// across rebuilds.
pub(crate) fn matter_member_conversations(
    conn: &Connection,
    matter_id: i64,
) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT conversation_id FROM matter_members
          WHERE matter_entity_id = ?1 ORDER BY conversation_id",
    )?;
    let rows = stmt.query_map(params![matter_id], |r| r.get(0))?;
    rows.collect()
}

// ---- replay arms, dispatched from replay.rs ----

/// One membership event bound for the filing-law state machine.
pub(super) struct MembershipEvent {
    pub(super) matter: i64,
    pub(super) conversation: i64,
    pub(super) at_unix_ms: i64,
    pub(super) source: String,
    pub(super) file: bool,
}

/// Apply one filing event under the filing law; `suppressed` carries
/// the user-unfiled pairs across the replay.
pub(super) fn apply_membership(
    tx: &Transaction<'_>,
    ev: &MembershipEvent,
    suppressed: &mut HashSet<(i64, i64)>,
) -> rusqlite::Result<()> {
    let pair = (ev.matter, ev.conversation);
    let user = ev.source == "user";
    if ev.file {
        if user {
            suppressed.remove(&pair);
            lazily_materialize_matter(tx, ev.matter, ev.at_unix_ms)?;
            upsert_member(
                tx,
                ev.matter,
                ev.conversation,
                KbSource::User,
                ev.at_unix_ms,
            )
        } else if suppressed.contains(&pair) {
            Ok(())
        } else {
            lazily_materialize_matter(tx, ev.matter, ev.at_unix_ms)?;
            tx.execute(
                "INSERT INTO matter_members
                    (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
                 VALUES (?1, ?2, 'model', ?3)
                 ON CONFLICT(matter_entity_id, conversation_id)
                   DO UPDATE SET provenance =
                     CASE WHEN matter_members.provenance = 'user' THEN 'user' ELSE 'model' END",
                params![ev.matter, ev.conversation, ev.at_unix_ms],
            )?;
            Ok(())
        }
    } else if user {
        suppressed.insert(pair);
        tx.execute(
            "DELETE FROM matter_members
              WHERE matter_entity_id = ?1 AND conversation_id = ?2",
            params![ev.matter, ev.conversation],
        )?;
        Ok(())
    } else {
        tx.execute(
            "DELETE FROM matter_members
              WHERE matter_entity_id = ?1 AND conversation_id = ?2
                AND provenance = 'model'",
            params![ev.matter, ev.conversation],
        )?;
        Ok(())
    }
}

/// Replay a `matter_create`: (re)create the entity and matters rows
/// with the payload's name/summary at the event's matter id.
pub(super) fn apply_matter_create(
    tx: &Transaction<'_>,
    matter: Option<i64>,
    payload: &str,
    at_unix_ms: i64,
) -> rusqlite::Result<()> {
    let Some(matter) = matter else {
        return Ok(());
    };
    let Some(payload) = payload_json(payload) else {
        return Ok(());
    };
    let name = payload.get("name").and_then(Value::as_str).unwrap_or("");
    let summary = payload.get("summary").and_then(Value::as_str).unwrap_or("");
    materialize_matter(tx, matter, name, summary, at_unix_ms)
}

/// Replay a `matter_update`: set name/summary from the payload; a
/// matter retired earlier in the replay simply has no row to change.
pub(super) fn apply_matter_update(
    tx: &Transaction<'_>,
    matter: Option<i64>,
    payload: &str,
) -> rusqlite::Result<()> {
    let Some(matter) = matter else {
        return Ok(());
    };
    let Some(payload) = payload_json(payload) else {
        return Ok(());
    };
    let name = payload.get("name").and_then(Value::as_str);
    let summary = payload.get("summary").and_then(Value::as_str);
    match (name, summary) {
        (Some(name), Some(summary)) => tx.execute(
            "UPDATE matters SET name = ?2, summary = ?3 WHERE entity_id = ?1",
            params![matter, name, summary],
        )?,
        (Some(name), None) => tx.execute(
            "UPDATE matters SET name = ?2 WHERE entity_id = ?1",
            params![matter, name],
        )?,
        (None, Some(summary)) => tx.execute(
            "UPDATE matters SET summary = ?2 WHERE entity_id = ?1",
            params![matter, summary],
        )?,
        (None, None) => 0,
    };
    Ok(())
}

/// After replay, derive each live matter's status and name from the
/// authored ledger. Status honors the pin law: the last user-source
/// status event wins outright; without one, the last event of any
/// source decides (else 'active'). Name re-reads the last
/// create/update payload so rows a filing event lazily materialized
/// pick theirs up. Returns the live matter count.
pub(super) fn finalize_matters(tx: &Transaction<'_>) -> rusqlite::Result<u64> {
    tx.execute(
        "UPDATE matters SET status = COALESCE((
            SELECT e.to_status FROM matter_status_events e
             WHERE e.matter_entity_id = matters.entity_id AND e.source = 'user'
             ORDER BY e.id DESC LIMIT 1
         ), COALESCE((
            SELECT e.to_status FROM matter_status_events e
             WHERE e.matter_entity_id = matters.entity_id
             ORDER BY e.id DESC LIMIT 1
         ), 'active'))",
        [],
    )?;
    tx.execute(
        "UPDATE matters SET name = COALESCE((
            SELECT json_extract(e.payload, '$.name') FROM entity_events e
             WHERE e.matter_entity_id = matters.entity_id
               AND e.kind IN ('matter_create','matter_update')
               AND json_extract(e.payload, '$.name') IS NOT NULL
             ORDER BY e.id DESC LIMIT 1
         ), name)",
        [],
    )?;
    let live: i64 = tx.query_row("SELECT COUNT(*) FROM matters", [], |r| r.get(0))?;
    Ok(live as u64)
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use crate::store::kb::matters::{
        create_matter, file_matter, matter_member_conversations, rename_matter, set_matter_status,
        unfile_matter, KbSource,
    };
    use crate::store::kb::testkit::{
        count, entity_type, event, event_with_source, kbh, msg, rebuild, Msg,
    };
    use crate::store::kb::{MATTER_ID_BAND_BASE, ORG_ID_BAND_BASE};

    fn matter_row(conn: &rusqlite::Connection, id: i64) -> (String, String, String) {
        conn.query_row(
            "SELECT name, summary, status FROM matters WHERE entity_id = ?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    }

    fn member_rows(conn: &rusqlite::Connection, id: i64) -> Vec<(i64, String)> {
        let mut stmt = conn
            .prepare(
                "SELECT conversation_id, provenance FROM matter_members
                  WHERE matter_entity_id = ?1 ORDER BY conversation_id",
            )
            .unwrap();
        let mapped = stmt
            .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        mapped.collect::<Result<Vec<_>, _>>().unwrap()
    }

    /// Band ids allocate ascending in creation order, materialize
    /// immediately, and re-materialize at identical ids after a
    /// rebuild — including allocation continuing past a wipe.
    #[test]
    fn create_matter_allocates_ascending_band_ids_and_survives_rebuild() {
        let k = kbh("matters-band");
        let alpha = k
            .store
            .with_conn(|conn| {
                create_matter(
                    conn,
                    "Estate transfer",
                    "Notary and bank",
                    4_000,
                    KbSource::User,
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(alpha, MATTER_ID_BAND_BASE);
        let beta = k
            .store
            .with_conn(|conn| create_matter(conn, "Visa renewal", "", 4_100, KbSource::Model))
            .unwrap()
            .unwrap();
        assert_eq!(beta, MATTER_ID_BAND_BASE + 1);

        k.store
            .with_conn(|conn| {
                assert_eq!(entity_type(conn, alpha), "matter");
                assert_eq!(
                    matter_row(conn, alpha),
                    (
                        "Estate transfer".to_string(),
                        "Notary and bank".to_string(),
                        "active".to_string()
                    )
                );
                assert_eq!(
                    matter_row(conn, beta),
                    (
                        "Visa renewal".to_string(),
                        String::new(),
                        "active".to_string()
                    )
                );
                assert_eq!(count(conn, "matter_members"), 0, "no members yet");
            })
            .unwrap();

        rebuild(&k);
        let gamma = k
            .store
            .with_conn(|conn| create_matter(conn, "Third", "", 4_200, KbSource::User))
            .unwrap()
            .unwrap();
        assert_eq!(
            gamma,
            MATTER_ID_BAND_BASE + 2,
            "allocation continues from the ledger past a wipe"
        );
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Matter allocation refuses at the org band: a live matter id
    /// one below ORG_ID_BAND_BASE makes the next allocation error
    /// with the fixed string instead of leaking into the org band.
    #[test]
    fn create_matter_refuses_at_the_org_band() {
        let k = kbh("matters-org-band-guard");
        k.store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
                      VALUES (?1, 'matter', 1, 1)",
                    params![ORG_ID_BAND_BASE - 1],
                )
                .unwrap();
                let fixed = |result: rusqlite::Result<i64>| match result {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                assert_eq!(
                    fixed(create_matter(
                        conn,
                        "One too many",
                        "",
                        4_000,
                        KbSource::User
                    )),
                    "matter entity id space exhausted"
                );
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Rename and status changes are ledger writes: the derived
    /// columns replay to the same values, the status log chains
    /// from-status to to-status, the pin law holds a user status
    /// against a later model write on both paths, and unknown ids or
    /// statuses error with fixed strings.
    #[test]
    fn rename_and_status_flow_replay_from_ledger() {
        let k = kbh("matters-rename-status");
        let matter = k
            .store
            .with_conn(|conn| create_matter(conn, "Old name", "", 4_000, KbSource::User))
            .unwrap()
            .unwrap();
        k.store
            .with_conn(|conn| {
                rename_matter(conn, matter, "New name", 4_100, KbSource::User).unwrap();
                set_matter_status(conn, matter, "paused", 4_200, KbSource::User).unwrap();
                set_matter_status(conn, matter, "closed", 4_300, KbSource::Model).unwrap();
                assert_eq!(
                    matter_row(conn, matter).2,
                    "paused",
                    "the model write logs but cannot override the user pin"
                );
            })
            .unwrap();

        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    matter_row(conn, matter),
                    ("New name".to_string(), String::new(), "paused".to_string()),
                    "replay derives the pinned status, not the logged model attempt"
                );
                let log: Vec<(Option<String>, String, String)> = {
                    let mut stmt = conn
                        .prepare(
                            "SELECT from_status, to_status, source FROM matter_status_events
                              WHERE matter_entity_id = ?1 ORDER BY id",
                        )
                        .unwrap();
                    let mapped = stmt
                        .query_map(params![matter], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .unwrap();
                    mapped.collect::<Result<Vec<_>, _>>().unwrap()
                };
                assert_eq!(
                    log,
                    vec![
                        (
                            Some("active".to_string()),
                            "paused".to_string(),
                            "user".to_string()
                        ),
                        (
                            Some("paused".to_string()),
                            "closed".to_string(),
                            "model".to_string()
                        ),
                    ],
                    "the transition log chains from prior status and keeps the model attempt"
                );

                let fresh = create_matter(conn, "Untouched", "", 4_400, KbSource::User).unwrap();
                assert_eq!(matter_row(conn, fresh).2, "active", "born active");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    matter_row(conn, matter).2,
                    "paused",
                    "derived status survives another rebuild"
                );
                let fixed = |result: rusqlite::Result<()>| match result {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                assert_eq!(
                    fixed(set_matter_status(
                        conn,
                        matter,
                        "dormant",
                        4_500,
                        KbSource::User
                    )),
                    "matter status must be active, paused, or closed"
                );
                assert_eq!(
                    fixed(rename_matter(conn, 1, "X", 4_500, KbSource::User)),
                    "matter not found"
                );
                assert_eq!(
                    fixed(set_matter_status(conn, 1, "paused", 4_500, KbSource::User)),
                    "matter not found"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The pin law end to end: a user close survives model reopen
    /// attempts on the immediate write path and through rebuild, and
    /// the next user status event re-pins freely — including a status
    /// row appended straight to the log, which is all rebuild sees.
    #[test]
    fn user_status_pin_blocks_model_reopen_on_both_paths() {
        let k = kbh("matters-user-pin");
        let matter = k
            .store
            .with_conn(|conn| create_matter(conn, "Estate", "", 4_000, KbSource::User))
            .unwrap()
            .unwrap();
        k.store
            .with_conn(|conn| {
                set_matter_status(conn, matter, "closed", 4_100, KbSource::User).unwrap();
                set_matter_status(conn, matter, "active", 4_200, KbSource::Model).unwrap();
                assert_eq!(
                    matter_row(conn, matter).2,
                    "closed",
                    "immediate path: the model reopen does not land"
                );
            })
            .unwrap();

        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    matter_row(conn, matter).2,
                    "closed",
                    "replay path: the pin survives the rebuild"
                );
                // A log row appended behind the writer's back obeys
                // the same law — finalize reads only the log.
                conn.execute(
                    "INSERT INTO matter_status_events
                        (matter_entity_id, from_status, to_status, at_unix_ms, source)
                      VALUES (?1, 'closed', 'active', 4_300, 'model')",
                    params![matter],
                )
                .unwrap();
            })
            .unwrap();

        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(matter_row(conn, matter).2, "closed");
                set_matter_status(conn, matter, "active", 4_400, KbSource::User).unwrap();
                assert_eq!(
                    matter_row(conn, matter).2,
                    "active",
                    "the next user status event re-pins freely"
                );
            })
            .unwrap();

        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    matter_row(conn, matter).2,
                    "active",
                    "the user reopen replays through"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The counting contract: member conversations read exact and
    /// ordered, unfile removes exactly the named conversation, and
    /// the set is stable across rebuilds.
    #[test]
    fn member_conversations_counting_contract() {
        let k = kbh("matters-counting");
        k.store
            .with_conn(|conn| {
                for (rowid, conversation) in [(10, 10), (11, 11), (12, 12)] {
                    msg(
                        conn,
                        Msg {
                            rowid,
                            message_id: rowid * 10,
                            sender: Some("who@x.test"),
                            conversation: Some(conversation),
                            date: 100,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();
        rebuild(&k);
        let matter = k
            .store
            .with_conn(|conn| create_matter(conn, "Mixed", "", 4_000, KbSource::User))
            .unwrap()
            .unwrap();
        k.store
            .with_conn(|conn| {
                file_matter(conn, matter, 12, 4_100, KbSource::User).unwrap();
                file_matter(conn, matter, 10, 4_150, KbSource::User).unwrap();
                assert_eq!(
                    matter_member_conversations(conn, matter).unwrap(),
                    vec![10, 12],
                    "exact and ordered regardless of filing order"
                );
                unfile_matter(conn, matter, 10, 4_200, KbSource::User).unwrap();
                assert_eq!(matter_member_conversations(conn, matter).unwrap(), vec![12]);
            })
            .unwrap();

        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    matter_member_conversations(conn, matter).unwrap(),
                    vec![12],
                    "stable across rebuilds"
                );
                assert_eq!(
                    matter_member_conversations(conn, MATTER_ID_BAND_BASE + 99).unwrap(),
                    Vec::<i64>::new(),
                    "unknown matter reads empty"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The filing law as replay applies it: a user unfile suppresses
    /// a later model file of the pair until a user file follows, and
    /// a model unfile never removes a user-filed member.
    #[test]
    fn user_unfile_beats_later_model_file_in_replay() {
        let k = kbh("matters-user-wins-replay");
        let matter = MATTER_ID_BAND_BASE + 5;
        k.store
            .with_conn(|conn| {
                event(
                    conn,
                    "matter_file",
                    None,
                    None,
                    Some(matter),
                    Some(10),
                    "{}",
                );
                event_with_source(
                    conn,
                    "matter_unfile",
                    None,
                    None,
                    Some(matter),
                    Some(10),
                    "{}",
                    "user",
                );
                event_with_source(
                    conn,
                    "matter_file",
                    None,
                    None,
                    Some(matter),
                    Some(10),
                    "{}",
                    "model",
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    member_rows(conn, matter),
                    vec![],
                    "the later model file is suppressed"
                );
            })
            .unwrap();

        k.store
            .with_conn(|conn| {
                event(
                    conn,
                    "matter_file",
                    None,
                    None,
                    Some(matter),
                    Some(10),
                    "{}",
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    member_rows(conn, matter),
                    vec![(10, "user".to_string())],
                    "a user file ends the suppression"
                );
                event_with_source(
                    conn,
                    "matter_unfile",
                    None,
                    None,
                    Some(matter),
                    Some(10),
                    "{}",
                    "model",
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    member_rows(conn, matter),
                    vec![(10, "user".to_string())],
                    "a model unfile never removes a user-filed member"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The filing law on the immediate write path: an API model file
    /// after a user unfile leaves the pair unfiled, matching what
    /// replay later derives from the same events.
    #[test]
    fn api_model_file_after_user_unfile_stays_suppressed() {
        let k = kbh("matters-user-wins-api");
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let matter = create_matter(conn, "Law", "", 4_000, KbSource::User).unwrap();
                file_matter(conn, matter, 10, 4_100, KbSource::User).unwrap();
                unfile_matter(conn, matter, 10, 4_200, KbSource::User).unwrap();
                file_matter(conn, matter, 10, 4_300, KbSource::Model).unwrap();
                assert_eq!(
                    matter_member_conversations(conn, matter).unwrap(),
                    Vec::<i64>::new(),
                    "suppressed immediately, not only after a rebuild"
                );
                Ok::<_, rusqlite::Error>(matter)
            })
            .unwrap()
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let rows: Vec<i64> = conn
                    .prepare("SELECT conversation_id FROM matter_members")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert_eq!(rows, Vec::<i64>::new(), "replay derives the same absence");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Persons and matters share the entities PK space; the band
    /// keeps the two allocations disjoint.
    #[test]
    fn matter_ids_never_collide_with_person_ids() {
        let k = kbh("matters-disjoint");
        k.store
            .with_conn(|conn| {
                for (rowid, sender) in [(10, "alice@x.test"), (11, "zoe@x.test")] {
                    msg(
                        conn,
                        Msg {
                            rowid,
                            message_id: rowid * 10,
                            sender: Some(sender),
                            date: 100,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let (max_person, min_matter): (i64, i64) = {
                    let matter = create_matter(conn, "Banded", "", 4_000, KbSource::User).unwrap();
                    let max_person = conn
                        .query_row(
                            "SELECT MAX(entity_id) FROM entities WHERE type = 'person'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    (max_person, matter)
                };
                assert!(max_person < MATTER_ID_BAND_BASE);
                assert!(min_matter >= MATTER_ID_BAND_BASE);
                assert!(max_person < min_matter, "bands disjoint forever");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Histories written before matter_create existed still replay: a
    /// filing event lazily materializes its matter, and a later
    /// create payload fills the name.
    #[test]
    fn legacy_filing_events_lazily_materialize_matters() {
        let k = kbh("matters-lazy");
        k.store
            .with_conn(|conn| {
                event(conn, "matter_file", None, None, Some(5), Some(42), "{}");
                event(
                    conn,
                    "matter_create",
                    None,
                    None,
                    Some(5),
                    None,
                    r#"{"name":"Named later","summary":""}"#,
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(entity_type(conn, 5), "matter");
                assert_eq!(matter_row(conn, 5).0, "Named later");
                assert_eq!(member_rows(conn, 5), vec![(42, "user".to_string())]);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }
}
