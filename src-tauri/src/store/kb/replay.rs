//! Ledger replay: the authored `entity_events` applied in id order
//! on top of the seed as pure row moves — merge, split, unlink,
//! override, matter_create/matter_update, matter_file/matter_unfile,
//! retire. Every arm is idempotent under re-replay and tolerant of
//! ids the current projection no longer allocates (rows simply do
//! not exist to move). Payload shapes are this module's writer
//! contract:
//!
//! - merge: winner_entity_id + loser_entity_id (columns only)
//! - split: winner_entity_id + payload `resurrect_entity_id`,
//!   `addresses` (moving back to the resurrected entity),
//!   `conversations` (sightings moving with them), optional `type`
//!   defaulting to 'person'
//! - unlink: winner_entity_id + payload `alias_ids` and/or
//!   `addresses` scoped to that entity
//! - override: winner_entity_id + payload `display_name`
//! - matter_create: matter_entity_id + payload `name`, `summary`
//! - matter_update: matter_entity_id + payload `name` and/or
//!   `summary` (`status` rides along for audit; the column derives
//!   from matter_status_events)
//! - matter_file / matter_unfile: matter_entity_id + conversation_id
//! - retire: loser_entity_id

use std::collections::{HashMap, HashSet};

use rusqlite::{params, params_from_iter, Transaction};
use serde_json::Value;

use super::matters::{self, MembershipEvent};
use super::seed::{contact_fact_tiers, recompute_person_display, NameTiers};

struct Event {
    at_unix_ms: i64,
    kind: String,
    winner: Option<i64>,
    loser: Option<i64>,
    matter: Option<i64>,
    conversation: Option<i64>,
    payload: String,
    source: String,
}

fn fetch_events(tx: &Transaction<'_>) -> rusqlite::Result<Vec<Event>> {
    let mut stmt = tx.prepare(
        "SELECT at_unix_ms, kind, winner_entity_id, loser_entity_id,
                matter_entity_id, conversation_id, payload, source
           FROM entity_events
          ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(Event {
            at_unix_ms: row.get(0)?,
            kind: row.get(1)?,
            winner: row.get(2)?,
            loser: row.get(3)?,
            matter: row.get(4)?,
            conversation: row.get(5)?,
            payload: row.get(6)?,
            source: row.get(7)?,
        })
    })?;
    rows.collect()
}

/// Replay every event in id order. Contact-name facts cannot change
/// mid-replay, so the display tiers load once and serve every
/// recompute; the suppression set carries the filing law's user
/// unfiles across membership events.
pub(super) fn replay_events(tx: &Transaction<'_>, now_ms: u64) -> rusqlite::Result<u64> {
    let events = fetch_events(tx)?;
    let tiers = contact_fact_tiers(tx)?;
    let mut suppressed: HashSet<(i64, i64)> = HashSet::new();
    for event in &events {
        let membership = |file: bool| -> Option<MembershipEvent> {
            Some(MembershipEvent {
                matter: event.matter?,
                conversation: event.conversation?,
                at_unix_ms: event.at_unix_ms,
                now_ms,
                source: event.source.clone(),
                file,
            })
        };
        match event.kind.as_str() {
            "merge" => apply_merge(tx, &tiers, event.winner, event.loser, now_ms)?,
            "split" => apply_split(
                tx,
                &tiers,
                event.winner,
                &event.payload,
                event.at_unix_ms,
                now_ms,
            )?,
            "unlink" => apply_unlink(tx, &tiers, event.winner, &event.payload, now_ms)?,
            "override" => {
                apply_override(tx, event.winner, &event.payload, event.at_unix_ms, now_ms)?
            }
            "matter_create" => matters::apply_matter_create(
                tx,
                event.matter,
                &event.payload,
                event.at_unix_ms,
                now_ms,
            )?,
            "matter_update" => matters::apply_matter_update(tx, event.matter, &event.payload)?,
            "matter_file" => {
                if let Some(ev) = membership(true) {
                    matters::apply_membership(tx, &ev, &mut suppressed)?;
                }
            }
            "matter_unfile" => {
                if let Some(ev) = membership(false) {
                    matters::apply_membership(tx, &ev, &mut suppressed)?;
                }
            }
            "retire" => apply_retire(tx, event.loser)?,
            other => {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "unknown entity event kind: {other}"
                )))
            }
        }
    }
    Ok(events.len() as u64)
}

fn payload_json(payload: &str) -> Option<Value> {
    serde_json::from_str(payload).ok()
}

/// Move every projection row of `loser` to `winner`, deduplicating
/// through the UNIQUE/PK keys, then remove the loser entirely — its
/// id leaves the live set and is never re-created by later rebuilds.
fn apply_merge(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    winner: Option<i64>,
    loser: Option<i64>,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let (Some(winner), Some(loser)) = (winner, loser) else {
        return Ok(());
    };
    if winner == loser {
        return Ok(());
    }
    for sql in [
        "UPDATE OR IGNORE entity_aliases SET entity_id = ?1 WHERE entity_id = ?2",
        "UPDATE OR IGNORE person_sightings SET entity_id = ?1 WHERE entity_id = ?2",
        "UPDATE OR IGNORE matter_members SET matter_entity_id = ?1 WHERE matter_entity_id = ?2",
    ] {
        tx.execute(sql, params![winner, loser])?;
    }
    for sql in [
        "DELETE FROM entity_aliases WHERE entity_id = ?1",
        "DELETE FROM person_sightings WHERE entity_id = ?1",
        "DELETE FROM matter_members WHERE matter_entity_id = ?1",
    ] {
        tx.execute(sql, params![loser])?;
    }
    delete_entity_rows(tx, loser)?;
    recompute_person_display(tx, tiers, winner, now_ms)
}

/// Remove an entity's own rows everywhere; the ledger and action
/// items referencing it are authored data and stay.
fn delete_entity_rows(tx: &Transaction<'_>, entity_id: i64) -> rusqlite::Result<()> {
    for sql in [
        "DELETE FROM persons WHERE entity_id = ?1",
        "DELETE FROM shared_mailboxes WHERE entity_id = ?1",
        "DELETE FROM organizations WHERE entity_id = ?1",
        "DELETE FROM matters WHERE entity_id = ?1",
        "DELETE FROM entities WHERE entity_id = ?1",
    ] {
        tx.execute(sql, params![entity_id])?;
    }
    Ok(())
}

/// Re-create a retired entity at its exact old id and move the
/// listed address aliases and conversation sightings back to it.
fn apply_split(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    winner: Option<i64>,
    payload: &str,
    at_unix_ms: i64,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let Some(winner) = winner else {
        return Ok(());
    };
    let Some(payload) = payload_json(payload) else {
        return Ok(());
    };
    let Some(resurrect) = payload.get("resurrect_entity_id").and_then(Value::as_i64) else {
        return Ok(());
    };
    let kind = payload
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| ["person", "shared_mailbox", "organization", "matter"].contains(kind))
        .unwrap_or("person");
    tx.execute(
        "INSERT OR IGNORE INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
         VALUES (?1, ?2, ?3, ?4)",
        params![resurrect, kind, at_unix_ms, now_ms as i64],
    )?;
    let landed: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM entities WHERE entity_id = ?1)",
        params![resurrect],
        |r| r.get(0),
    )?;
    if !landed {
        return Ok(());
    }

    let addresses: Vec<&str> = payload
        .get("addresses")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    for address in &addresses {
        tx.execute(
            "UPDATE OR IGNORE entity_aliases SET entity_id = ?1
              WHERE entity_id = ?2 AND kind = 'address' AND lower(value) = lower(?3)",
            params![resurrect, winner, address],
        )?;
        tx.execute(
            "DELETE FROM entity_aliases
              WHERE entity_id = ?1 AND kind = 'address' AND lower(value) = lower(?2)",
            params![winner, address],
        )?;
    }

    let conversations: Vec<i64> = payload
        .get("conversations")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    if !conversations.is_empty() {
        let placeholders = vec!["?"; conversations.len()].join(",");
        let values = [Some(resurrect), Some(winner)]
            .into_iter()
            .flatten()
            .chain(conversations.iter().copied());
        tx.execute(
            &format!(
                "UPDATE OR IGNORE person_sightings SET entity_id = ?1
                  WHERE entity_id = ?2 AND conversation_id IN ({placeholders})"
            ),
            params_from_iter(values.clone()),
        )?;
        tx.execute(
            &format!(
                "DELETE FROM person_sightings
                  WHERE entity_id = ?1 AND conversation_id IN ({placeholders})"
            ),
            params_from_iter([winner].into_iter().chain(conversations.iter().copied())),
        )?;
    }

    match kind {
        "person" => {
            tx.execute(
                "INSERT OR IGNORE INTO persons (entity_id, display_name, display_source)
                 VALUES (?1, '', 'header')",
                params![resurrect],
            )?;
            recompute_person_display(tx, tiers, resurrect, now_ms)?;
        }
        "shared_mailbox" => {
            if let Some(first) = addresses.first() {
                tx.execute(
                    "INSERT OR IGNORE INTO shared_mailboxes (entity_id, address)
                     VALUES (?1, lower(?2))",
                    params![resurrect, first],
                )?;
            }
        }
        _ => {}
    }
    recompute_person_display(tx, tiers, winner, now_ms)
}

/// Drop the alias rows the payload names (by id, or by address value
/// scoped to the event's entity), then recompute the display.
fn apply_unlink(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    winner: Option<i64>,
    payload: &str,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let Some(winner) = winner else {
        return Ok(());
    };
    let Some(payload) = payload_json(payload) else {
        return Ok(());
    };
    let alias_ids: Vec<i64> = payload
        .get("alias_ids")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    if !alias_ids.is_empty() {
        let placeholders = vec!["?"; alias_ids.len()].join(",");
        tx.execute(
            &format!("DELETE FROM entity_aliases WHERE entity_id = ?1 AND id IN ({placeholders})"),
            params_from_iter([winner].into_iter().chain(alias_ids.iter().copied())),
        )?;
    }
    let addresses: Vec<&str> = payload
        .get("addresses")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    for address in addresses {
        tx.execute(
            "DELETE FROM entity_aliases
              WHERE entity_id = ?1 AND kind = 'address' AND lower(value) = lower(?2)",
            params![winner, address],
        )?;
    }
    recompute_person_display(tx, tiers, winner, now_ms)
}

/// Pin the display name as the user tier: a confidence-'user' name
/// alias (provenance is the ledger event itself) plus the persons
/// row set to display_source 'user'.
fn apply_override(
    tx: &Transaction<'_>,
    winner: Option<i64>,
    payload: &str,
    at_unix_ms: i64,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let Some(winner) = winner else {
        return Ok(());
    };
    let Some(display) = payload_json(payload).and_then(|payload| {
        payload
            .get("display_name")
            .and_then(Value::as_str)
            .map(str::to_string)
    }) else {
        return Ok(());
    };
    tx.execute(
        "INSERT OR IGNORE INTO entity_aliases
            (entity_id, kind, value, source_rfc_message_id, source_fact_id,
             rule, confidence, created_at_unix_ms)
         VALUES (?1, 'name', ?2, NULL, NULL, 'user_override', 'user', ?3)",
        params![winner, display, at_unix_ms],
    )?;
    tx.execute(
        "INSERT INTO persons (entity_id, display_name, display_source)
         VALUES (?1, ?2, 'user')
         ON CONFLICT(entity_id) DO UPDATE SET
           display_name = excluded.display_name,
           display_source = 'user'",
        params![winner, display],
    )?;
    tx.execute(
        "UPDATE entities SET updated_at_unix_ms = ?2 WHERE entity_id = ?1",
        params![winner, now_ms as i64],
    )?;
    Ok(())
}

/// Remove every projection row of the retired entity; the ledger
/// keeps the event, so the id never returns to the live set.
fn apply_retire(tx: &Transaction<'_>, loser: Option<i64>) -> rusqlite::Result<()> {
    let Some(loser) = loser else {
        return Ok(());
    };
    for sql in [
        "DELETE FROM entity_aliases WHERE entity_id = ?1",
        "DELETE FROM person_sightings WHERE entity_id = ?1",
        "DELETE FROM matter_members WHERE matter_entity_id = ?1",
    ] {
        tx.execute(sql, params![loser])?;
    }
    delete_entity_rows(tx, loser)
}
