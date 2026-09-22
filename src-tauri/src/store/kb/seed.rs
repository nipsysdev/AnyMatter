//! Deterministic seed of the person/shared-mailbox projection:
//! existence by query over the mirror (no model, no facts), aliases
//! with the strongest available provenance, display names through
//! the survivorship tiers, and person sightings for every live
//! message. The laws live in the `super` module docblock.

use std::collections::{HashMap, HashSet};

use rusqlite::{params, params_from_iter, Transaction};

use crate::ask::executor::own_addresses;
use crate::ask::identity::automated_sender;
use crate::store::facts::{effective_facts_by_kind, FactOutcome, FactStatus};

use super::KbCounts;

/// Canonical addresses observed as senders of live messages, in
/// ascending BINARY lexicographic order — the allocation order.
fn observed_addresses(tx: &Transaction<'_>) -> rusqlite::Result<Vec<String>> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT lower(sender) FROM messages
          WHERE deleted = 0 AND sender IS NOT NULL AND sender != ''
          ORDER BY 1",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// Earliest live message from one canonical address: the alias row's
/// provenance anchor and first-seen date.
fn first_message(tx: &Transaction<'_>, address: &str) -> rusqlite::Result<(Option<String>, i64)> {
    tx.query_row(
        "SELECT rfc_message_id, COALESCE(date_sent, date_received, 0)
           FROM messages
          WHERE deleted = 0 AND lower(sender) = ?1
          ORDER BY COALESCE(date_sent, date_received, 0), mail_rowid
          LIMIT 1",
        params![address],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// The fact-backed display tiers per canonical address: the newest
/// user word, else the newest live model row (layer-0 promotes model
/// rows only at at-least-two distinct-message sightings).
pub(super) struct NameTiers {
    user: Option<FactOutcome>,
    signature: Option<FactOutcome>,
}

fn user_word(fact: &FactOutcome) -> bool {
    matches!(
        fact.status,
        FactStatus::UserConfirmed | FactStatus::UserOverride
    )
}

/// Later fact wins; equal landing times break lexicographically to
/// the greater value — deterministic for identical observations.
fn newer_fact(candidate: &FactOutcome, kept: &FactOutcome) -> bool {
    candidate.created_at_unix_ms > kept.created_at_unix_ms
        || (candidate.created_at_unix_ms == kept.created_at_unix_ms && candidate.value > kept.value)
}

fn fact_confidence(fact: &FactOutcome) -> &'static str {
    if user_word(fact) {
        "user"
    } else if fact.status == FactStatus::AutoAccepted {
        "strong"
    } else {
        "suggested"
    }
}

pub(super) fn contact_fact_tiers(
    tx: &Transaction<'_>,
) -> rusqlite::Result<HashMap<String, NameTiers>> {
    let mut tiers: HashMap<String, NameTiers> = HashMap::new();
    for fact in effective_facts_by_kind(tx, "contact_name")? {
        if fact.predicate != "display_name" {
            continue;
        }
        let entry = tiers
            .entry(fact.subject.to_ascii_lowercase())
            .or_insert_with(|| NameTiers {
                user: None,
                signature: None,
            });
        let slot = if user_word(&fact) {
            &mut entry.user
        } else {
            &mut entry.signature
        };
        if slot.as_ref().is_none_or(|kept| newer_fact(&fact, kept)) {
            *slot = Some(fact);
        }
    }
    Ok(tiers)
}

/// The most recent header display name across the addresses: the
/// variant with the latest sighting date wins, equal dates break
/// lexicographically to the greater name.
fn newest_header_name(
    tx: &Transaction<'_>,
    addresses: &[String],
) -> rusqlite::Result<Option<String>> {
    if addresses.is_empty() {
        return Ok(None);
    }
    let placeholders = vec!["?"; addresses.len()].join(",");
    let sql = format!(
        "SELECT m.sender_name, MAX(COALESCE(m.date_sent, m.date_received, 0))
           FROM messages m
          WHERE m.deleted = 0
            AND m.sender_name IS NOT NULL AND m.sender_name != ''
            AND lower(m.sender) IN ({placeholders})
          GROUP BY m.sender_name"
    );
    let mut stmt = tx.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(addresses.iter()), |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut best: Option<(String, i64)> = None;
    for row in rows {
        let (name, date) = row?;
        if best.as_ref().is_none_or(|(kept, kept_date)| {
            date > *kept_date || (date == *kept_date && name > *kept)
        }) {
            best = Some((name, date));
        }
    }
    Ok(best.map(|(name, _)| name))
}

/// The survivorship rule over one entity's canonical addresses:
/// user word > corroborated fact name > most-recent header name >
/// smallest bare address. Returns the display value and its tier.
pub(super) fn survivorship(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    addresses: &[String],
) -> rusqlite::Result<(String, &'static str)> {
    let mut best_user: Option<&FactOutcome> = None;
    let mut best_signature: Option<&FactOutcome> = None;
    for address in addresses {
        let Some(tier) = tiers.get(address) else {
            continue;
        };
        for (best, fact) in [
            (&mut best_user, tier.user.as_ref()),
            (&mut best_signature, tier.signature.as_ref()),
        ] {
            let Some(fact) = fact else { continue };
            if best.is_none_or(|kept: &FactOutcome| newer_fact(fact, kept)) {
                *best = Some(fact);
            }
        }
    }
    if let Some(fact) = best_user {
        return Ok((fact.value.clone(), "user"));
    }
    if let Some(fact) = best_signature {
        return Ok((fact.value.clone(), "signature"));
    }
    if let Some(name) = newest_header_name(tx, addresses)? {
        return Ok((name, "header"));
    }
    let bare = addresses.iter().min().map(String::as_str).unwrap_or("");
    Ok((bare.to_string(), "header"))
}

/// Recompute one entity's display columns from its current address
/// aliases; a no-op for entities without a persons row.
pub(super) fn recompute_person_display(
    tx: &Transaction<'_>,
    tiers: &HashMap<String, NameTiers>,
    entity_id: i64,
    now_ms: u64,
) -> rusqlite::Result<()> {
    let is_person: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM persons WHERE entity_id = ?1)",
        params![entity_id],
        |r| r.get(0),
    )?;
    if !is_person {
        return Ok(());
    }
    let addresses = entity_addresses(tx, entity_id)?;
    let (display, source) = survivorship(tx, tiers, &addresses)?;
    tx.execute(
        "UPDATE persons SET display_name = ?2, display_source = ?3 WHERE entity_id = ?1",
        params![entity_id, display, source],
    )?;
    tx.execute(
        "UPDATE entities SET updated_at_unix_ms = ?2 WHERE entity_id = ?1",
        params![entity_id, now_ms as i64],
    )?;
    Ok(())
}

/// An entity's canonical address aliases, ascending — the first is
/// the bare-address fallback.
pub(super) fn entity_addresses(
    tx: &Transaction<'_>,
    entity_id: i64,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = tx.prepare(
        "SELECT value FROM entity_aliases
          WHERE entity_id = ?1 AND kind = 'address'
          ORDER BY value",
    )?;
    let rows = stmt.query_map(params![entity_id], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// Seed entities, type-detail rows, aliases, and display names for
/// every observed sender address; the caller's transaction makes the
/// whole pass atomic with the sightings and replay that follow.
pub(super) fn rebuild_persons(tx: &Transaction<'_>, now_ms: u64) -> rusqlite::Result<KbCounts> {
    let addresses = observed_addresses(tx)?;
    let tiers = contact_fact_tiers(tx)?;
    let mut counts = KbCounts::default();

    {
        let mut insert_entity = tx.prepare(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        let mut insert_person = tx.prepare(
            "INSERT INTO persons (entity_id, display_name, display_source)
             VALUES (?1, ?2, ?3)",
        )?;
        let mut insert_shared =
            tx.prepare("INSERT INTO shared_mailboxes (entity_id, address) VALUES (?1, ?2)")?;
        let mut insert_address_alias = tx.prepare(
            "INSERT INTO entity_aliases
                (entity_id, kind, value, source_rfc_message_id, source_fact_id,
                 rule, confidence, created_at_unix_ms)
             VALUES (?1, 'address', ?2, ?3, NULL, 'header', 'exact', ?4)",
        )?;
        let mut insert_name_alias = tx.prepare(
            "INSERT OR IGNORE INTO entity_aliases
                (entity_id, kind, value, source_rfc_message_id, source_fact_id,
                 rule, confidence, created_at_unix_ms)
             VALUES (?1, 'name', ?2, NULL, ?3, 'contact_fact', ?4, ?5)",
        )?;

        for (index, address) in addresses.iter().enumerate() {
            let entity_id = index as i64 + 1;
            let (rfc, first_seen) = first_message(tx, address)?;
            let first_seen_ms = first_seen * 1000;
            let automated = automated_sender(address);
            let kind = if automated {
                "shared_mailbox"
            } else {
                "person"
            };
            insert_entity.execute(params![entity_id, kind, first_seen_ms, now_ms as i64])?;
            insert_address_alias.execute(params![entity_id, address, rfc, first_seen_ms])?;
            counts.address_aliases += 1;
            if automated {
                insert_shared.execute(params![entity_id, address])?;
                counts.shared_mailboxes += 1;
                continue;
            }
            let (display, source) = survivorship(tx, &tiers, std::slice::from_ref(address))?;
            insert_person.execute(params![entity_id, display, source])?;
            counts.persons += 1;
            let tier_facts = tiers
                .get(address)
                .into_iter()
                .flat_map(|tier| [tier.user.as_ref(), tier.signature.as_ref()])
                .flatten();
            for fact in tier_facts {
                counts.name_aliases += insert_name_alias.execute(params![
                    entity_id,
                    fact.value,
                    fact.id,
                    fact_confidence(fact),
                    fact.created_at_unix_ms
                ])? as u64;
            }
        }
    }
    Ok(counts)
}

/// One sighting row per (person entity, message, role): senders map
/// to 'from', recipient tokens to 'to' (to_names membership) or
/// 'cc', direction follows the own-address set, conversation ids and
/// dates pass through from the message.
pub(super) fn record_sightings(tx: &Transaction<'_>) -> rusqlite::Result<u64> {
    let own: HashSet<String> = own_addresses(tx)?
        .iter()
        .map(|address| address.to_ascii_lowercase())
        .collect();

    let mut persons_by_address: HashMap<String, Vec<i64>> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT lower(a.value), a.entity_id
               FROM entity_aliases a
               JOIN entities e ON e.entity_id = a.entity_id
              WHERE a.kind = 'address' AND e.type = 'person'",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (address, entity_id) = row?;
            persons_by_address
                .entry(address)
                .or_default()
                .push(entity_id);
        }
    }

    let mut written = 0u64;
    {
        let mut insert = tx.prepare(
            "INSERT OR IGNORE INTO person_sightings
                (entity_id, message_id, direction, role, conversation_id, date_unix)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        let mut stmt = tx.prepare(
            "SELECT message_id, sender, recipients, to_names, conversation_id,
                    COALESCE(date_sent, date_received, 0)
               FROM messages
              WHERE deleted = 0
              ORDER BY message_id, mail_rowid",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (message_id, sender, recipients, to_names, conversation_id, date_unix) = row?;
            let to_keys: HashSet<String> = to_names
                .as_deref()
                .and_then(|json| {
                    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json).ok()
                })
                .map(|map| map.keys().map(|key| key.to_ascii_lowercase()).collect())
                .unwrap_or_default();

            let mut record = |address: &str, role: &str| -> rusqlite::Result<()> {
                let Some(entities) = persons_by_address.get(address) else {
                    return Ok(());
                };
                let direction = if own.contains(address) { "out" } else { "in" };
                for entity_id in entities {
                    written += insert.execute(params![
                        entity_id,
                        message_id,
                        direction,
                        role,
                        conversation_id,
                        date_unix
                    ])? as u64;
                }
                Ok(())
            };

            if let Some(sender) = sender.as_deref() {
                record(&sender.to_ascii_lowercase(), "from")?;
            }
            if let Some(recipients) = recipients.as_deref() {
                let mut seen: HashSet<&str> = HashSet::new();
                for token in recipients.split_whitespace() {
                    if !seen.insert(token) {
                        continue;
                    }
                    let address = token.to_ascii_lowercase();
                    let role = if to_keys.contains(&address) {
                        "to"
                    } else {
                        "cc"
                    };
                    record(&address, role)?;
                }
            }
        }
    }
    Ok(written)
}
