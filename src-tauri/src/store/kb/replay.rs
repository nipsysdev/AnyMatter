//! Ledger replay: the authored `entity_events` applied in id order
//! on top of the seed as pure row moves — merge, split, unlink,
//! override, retype, matter_create/matter_update,
//! matter_file/matter_unfile, retire. Every arm is idempotent under
//! re-replay and tolerant of ids the current projection no longer
//! allocates (rows simply do not exist to move). Replay is
//! clock-free: row timestamps come from the driving event's
//! `at_unix_ms`, never wall time. Payload shapes are this module's
//! writer contract:
//!
//! - merge: winner_entity_id + loser_entity_id (columns only);
//!   aliases, sightings, members, and open action items follow the
//!   winner
//! - split: winner_entity_id + payload `resurrect_entity_id`,
//!   `addresses` (moving back to the resurrected entity),
//!   optional `type` defaulting to 'person'. Name aliases follow
//!   their provenance address; conversation sighting moves derive
//!   from the moved addresses' message footprint with an explicit
//!   payload `conversations` list as override. A split drops
//!   pre-split `user_override` pins on BOTH resulting entities —
//!   display recomputes, and the user can re-pin either side
//! - unlink: winner_entity_id + payload `alias_ids` and/or
//!   `addresses` scoped to that entity
//! - override: winner_entity_id + payload `display_name`
//! - retype: winner_entity_id + payload `new_type`
//!   ('person'|'shared_mailbox') — the type swap plus detail-row
//!   moves; aliases and sightings survive either direction, and a
//!   shared mailbox retyped to a person mints the sightings its
//!   address never got at seed time. The organization direction is
//!   refused at write time (organizations come from the domain mint,
//!   steered by org_pin) and replays as a no-op: events are
//!   immutable, but the mint owns org rows
//! - org_pin: payload `domain`, `action` ('suppress'|'promote'),
//!   optional `name` — no row moves here; the org mint consumes the
//!   last pin per domain after replay
//! - matter_create: matter_entity_id + payload `name`, `summary`
//! - matter_update: matter_entity_id + payload `name` and/or
//!   `summary` (`status` rides along for audit; the column derives
//!   from matter_status_events)
//! - matter_file / matter_unfile: matter_entity_id + conversation_id
//! - retire: loser_entity_id; the writer refuses while OPEN action
//!   items reference the entity (complete or dismiss them first) —
//!   authored to-dos never dangle — while replay stays permissive
//!   for historical ledgers

use std::collections::{HashMap, HashSet};

use rusqlite::{params, params_from_iter, Connection, Transaction};
use serde_json::Value;

use super::matters::{self, KbSource, MembershipEvent};
use super::seed::{
    contact_fact_tiers, entity_addresses, newest_header_names, recompute_person_display,
    write_sightings, HeaderNames, NameTiers,
};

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

/// Replay every event in id order. Contact-name facts and message
/// rows cannot change mid-replay, so the display tiers and header
/// names load once and serve every recompute; the suppression set
/// carries the filing law's user unfiles across membership events.
pub(super) fn replay_events(tx: &Transaction<'_>) -> rusqlite::Result<u64> {
    let events = fetch_events(tx)?;
    let tiers = contact_fact_tiers(tx)?;
    let headers = newest_header_names(tx)?;
    let mut suppressed: HashSet<(i64, i64)> = HashSet::new();
    for event in &events {
        let membership = |file: bool| -> Option<MembershipEvent> {
            Some(MembershipEvent {
                matter: event.matter?,
                conversation: event.conversation?,
                at_unix_ms: event.at_unix_ms,
                source: event.source.clone(),
                file,
            })
        };
        match event.kind.as_str() {
            "merge" => apply_merge(
                tx,
                &tiers,
                &headers,
                event.winner,
                event.loser,
                event.at_unix_ms,
            )?,
            "split" => apply_split(
                tx,
                &tiers,
                &headers,
                event.winner,
                &event.payload,
                event.at_unix_ms,
            )?,
            "unlink" => apply_unlink(
                tx,
                &tiers,
                &headers,
                event.winner,
                &event.payload,
                event.at_unix_ms,
            )?,
            "override" => apply_override(tx, event.winner, &event.payload, event.at_unix_ms)?,
            "retype" => apply_retype(
                tx,
                &tiers,
                &headers,
                event.winner,
                &event.payload,
                event.at_unix_ms,
            )?,
            // No row moves: the org mint reads the pins after replay.
            "org_pin" => {}
            "matter_create" => {
                matters::apply_matter_create(tx, event.matter, &event.payload, event.at_unix_ms)?
            }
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
/// Authored action items follow their assignee so no to-do dangles
/// off a retired id; their matter links are never re-pointed —
/// matters do not merge, and retire is guarded, so a link always
/// names a live matter.
fn apply_merge(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    headers: &HeaderNames,
    winner: Option<i64>,
    loser: Option<i64>,
    at_ms: i64,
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
        "UPDATE action_items SET assignee_entity_id = ?1 WHERE assignee_entity_id = ?2",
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
    recompute_person_display(tx, tiers, headers, winner, at_ms)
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

/// Conversations whose live messages mention any of the addresses:
/// the derived sighting-move set for a split — one pass over the
/// message store, tokenizing recipients exactly as sightings do.
fn conversations_touching(tx: &Transaction<'_>, addresses: &[&str]) -> rusqlite::Result<Vec<i64>> {
    let moved: HashSet<String> = addresses
        .iter()
        .map(|address| address.to_ascii_lowercase())
        .collect();
    let mut stmt =
        tx.prepare("SELECT sender, recipients, conversation_id FROM messages WHERE deleted = 0")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    })?;
    let mut conversations: HashSet<i64> = HashSet::new();
    for row in rows {
        let (sender, recipients, conversation_id) = row?;
        let touched = sender
            .as_deref()
            .is_some_and(|address| moved.contains(&address.to_ascii_lowercase()))
            || recipients.as_deref().is_some_and(|tokens| {
                tokens
                    .split_whitespace()
                    .any(|token| moved.contains(&token.to_ascii_lowercase()))
            });
        if touched {
            if let Some(conversation) = conversation_id {
                conversations.insert(conversation);
            }
        }
    }
    let mut ordered: Vec<i64> = conversations.into_iter().collect();
    ordered.sort_unstable();
    Ok(ordered)
}

/// Re-create a retired entity at its exact old id and move the
/// listed address aliases back to it. Name aliases follow their
/// provenance address, conversation sighting moves derive from the
/// moved addresses' message footprint (an explicit payload list
/// overrides), and pre-split `user_override` pins drop on both
/// entities — see the module docblock.
fn apply_split(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    headers: &HeaderNames,
    winner: Option<i64>,
    payload: &str,
    at_unix_ms: i64,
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
         VALUES (?1, ?2, ?3, ?3)",
        params![resurrect, kind, at_unix_ms],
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
        // Name aliases whose contact fact belongs to the moved
        // address move with it, so future name resolution attributes
        // them to the split person rather than the winner.
        tx.execute(
            "UPDATE OR IGNORE entity_aliases SET entity_id = ?1
              WHERE entity_id = ?2 AND kind = 'name' AND source_fact_id IN
                (SELECT id FROM facts
                  WHERE kind = 'contact_name' AND lower(subject) = lower(?3))",
            params![resurrect, winner, address],
        )?;
        tx.execute(
            "DELETE FROM entity_aliases
               WHERE entity_id = ?1 AND kind = 'name' AND source_fact_id IN
                (SELECT id FROM facts
                  WHERE kind = 'contact_name' AND lower(subject) = lower(?2))",
            params![winner, address],
        )?;
    }

    let mut conversations: Vec<i64> = payload
        .get("conversations")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    if conversations.is_empty() {
        conversations = conversations_touching(tx, &addresses)?;
    }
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

    // A pin set before the split spoke for the merged person; neither
    // resulting entity inherits it. Display recomputes on both sides.
    tx.execute(
        "DELETE FROM entity_aliases WHERE rule = 'user_override' AND entity_id IN (?1, ?2)",
        params![winner, resurrect],
    )?;

    match kind {
        "person" => {
            tx.execute(
                "INSERT OR IGNORE INTO persons (entity_id, display_name, display_source)
                 VALUES (?1, '', 'header')",
                params![resurrect],
            )?;
            recompute_person_display(tx, tiers, headers, resurrect, at_unix_ms)?;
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
    recompute_person_display(tx, tiers, headers, winner, at_unix_ms)
}

/// Drop the alias rows the payload names (by id, or by address value
/// scoped to the event's entity), then recompute the display.
fn apply_unlink(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    headers: &HeaderNames,
    winner: Option<i64>,
    payload: &str,
    at_ms: i64,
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
    recompute_person_display(tx, tiers, headers, winner, at_ms)
}

/// Pin the display name as the user tier: a confidence-'user' name
/// alias (provenance is the ledger event itself) plus the persons
/// row set to display_source 'user'.
fn apply_override(
    tx: &Transaction<'_>,
    winner: Option<i64>,
    payload: &str,
    at_unix_ms: i64,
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
        params![winner, at_unix_ms],
    )?;
    Ok(())
}

/// Retype an entity through a `retype` event and apply the same row
/// moves replay builds, so the immediate write and the next rebuild
/// land identical rows. Only person↔shared_mailbox moves exist: the
/// organization direction is refused because organizations come from
/// the domain mint (steered by org_pin), and an org row retyped into
/// existence would collide with the org the mint later creates on
/// the same domain.
#[allow(dead_code)]
pub(crate) fn retype_entity(
    conn: &Connection,
    entity_id: i64,
    new_type: &str,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    if new_type == "organization" {
        return Err(rusqlite::Error::InvalidParameterName(
            "organizations come from the domain mint, not retype".to_string(),
        ));
    }
    if !matches!(new_type, "person" | "shared_mailbox") {
        return Err(rusqlite::Error::InvalidParameterName(
            "entity type must be person or shared_mailbox".to_string(),
        ));
    }
    let tx = conn.unchecked_transaction()?;
    let live: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM entities WHERE entity_id = ?1)",
        params![entity_id],
        |r| r.get(0),
    )?;
    if !live {
        return Err(rusqlite::Error::InvalidParameterName(
            "entity not found".to_string(),
        ));
    }
    let payload = serde_json::json!({ "new_type": new_type }).to_string();
    tx.execute(
        "INSERT INTO entity_events (at_unix_ms, kind, winner_entity_id, payload, source)
         VALUES (?1, 'retype', ?2, ?3, ?4)",
        params![now_ms as i64, entity_id, payload, source.as_str()],
    )?;
    let tiers = contact_fact_tiers(&tx)?;
    let headers = newest_header_names(&tx)?;
    apply_retype(
        &tx,
        &tiers,
        &headers,
        Some(entity_id),
        &payload,
        now_ms as i64,
    )?;
    tx.commit()
}

/// Retire an entity through a `retire` ledger event and apply the
/// same row deletions replay builds. Refuses while OPEN action items
/// reference the entity as assignee or matter — complete or dismiss
/// them first; authored to-dos must never dangle. The guard runs
/// before any write, so a refusal leaves the store untouched.
#[allow(dead_code)]
pub(crate) fn retire_entity(
    conn: &Connection,
    entity_id: i64,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    let live: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM entities WHERE entity_id = ?1)",
        params![entity_id],
        |r| r.get(0),
    )?;
    if !live {
        return Err(rusqlite::Error::InvalidParameterName(
            "entity not found".to_string(),
        ));
    }
    let open_items: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM action_items
           WHERE status = 'open'
             AND (assignee_entity_id = ?1 OR matter_entity_id = ?1))",
        params![entity_id],
        |r| r.get(0),
    )?;
    if open_items {
        return Err(rusqlite::Error::InvalidParameterName(
            "open action items reference this entity".to_string(),
        ));
    }
    tx.execute(
        "INSERT INTO entity_events (at_unix_ms, kind, loser_entity_id, payload, source)
         VALUES (?1, 'retire', ?2, '{}', ?3)",
        params![now_ms as i64, entity_id, source.as_str()],
    )?;
    apply_retire(&tx, Some(entity_id))?;
    tx.commit()
}

/// Swap an entity's type and rebuild its detail rows. Aliases and
/// sightings survive either direction; person↔shared_mailbox moves
/// the canonical address (the smallest address alias), and a shared
/// mailbox becoming a person mints the sightings its addresses never
/// got at seed time — the human behind the address keeps their
/// history. A historical payload naming 'organization' is a no-op:
/// events are immutable, but the mint owns org rows.
fn apply_retype(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    headers: &HeaderNames,
    winner: Option<i64>,
    payload: &str,
    at_ms: i64,
) -> rusqlite::Result<()> {
    let Some(entity) = winner else {
        return Ok(());
    };
    let Some(new_type) = payload_json(payload)
        .and_then(|payload| {
            payload
                .get("new_type")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|kind| matches!(kind.as_str(), "person" | "shared_mailbox"))
    else {
        return Ok(());
    };
    let live: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM entities WHERE entity_id = ?1)",
        params![entity],
        |r| r.get(0),
    )?;
    if !live {
        return Ok(());
    }
    tx.execute(
        "UPDATE entities SET type = ?2, updated_at_unix_ms = ?3 WHERE entity_id = ?1",
        params![entity, new_type, at_ms],
    )?;
    for sql in [
        "DELETE FROM persons WHERE entity_id = ?1",
        "DELETE FROM shared_mailboxes WHERE entity_id = ?1",
        "DELETE FROM organizations WHERE entity_id = ?1",
    ] {
        tx.execute(sql, params![entity])?;
    }
    let addresses = entity_addresses(tx, entity)?;
    match new_type.as_str() {
        "person" => {
            tx.execute(
                "INSERT INTO persons (entity_id, display_name, display_source)
                 VALUES (?1, '', 'header')",
                params![entity],
            )?;
            let persons_by_address: HashMap<String, Vec<i64>> = addresses
                .iter()
                .map(|address| (address.clone(), vec![entity]))
                .collect();
            write_sightings(tx, &persons_by_address)?;
            recompute_person_display(tx, tiers, headers, entity, at_ms)?;
        }
        "shared_mailbox" => {
            if let Some(canonical) = addresses.first() {
                tx.execute(
                    "INSERT INTO shared_mailboxes (entity_id, address) VALUES (?1, ?2)",
                    params![entity, canonical],
                )?;
            }
        }
        _ => {}
    }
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
