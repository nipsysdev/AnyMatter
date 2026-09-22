//! Action items: authored rows linking an assignee person to the
//! matter covering the message's conversation. Rows never recompute;
//! their matter link stays valid across rebuilds because matters
//! re-materialize at identical band ids from the identical ledger.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::matters::{create_matter_tx, file_matter_tx, KbSource};

/// Longest birth-matter name minted from a conversation subject.
const NAME_CAP_CHARS: usize = 80;

/// One incoming action item. The assignee must already be a person in
/// the book (the deterministic-seed law: no address is ever minted by
/// an action), and the conversation link decides the matter.
pub(crate) struct ActionItemIn<'a> {
    pub(crate) description: &'a str,
    pub(crate) assignee_address: &'a str,
    pub(crate) deadline_unix_ms: Option<i64>,
    pub(crate) source_message_id: Option<i64>,
    pub(crate) source_conversation_id: Option<i64>,
    pub(crate) source: KbSource,
}

/// Record an action item in one transaction: resolve the assignee,
/// find the matter whose members contain the conversation — minting
/// the deterministic birth-matter when none does — and land the row
/// with status 'open'. Authored: rebuilds never touch it.
pub(crate) fn record_action_item(
    conn: &Connection,
    input: ActionItemIn<'_>,
    now_ms: u64,
) -> rusqlite::Result<i64> {
    let tx = conn.unchecked_transaction()?;
    let id = record_action_item_tx(&tx, &input, now_ms)?;
    tx.commit()?;
    Ok(id)
}

pub(crate) fn record_action_item_tx(
    tx: &Transaction<'_>,
    input: &ActionItemIn<'_>,
    now_ms: u64,
) -> rusqlite::Result<i64> {
    let assignee = assignee_entity(tx, input.assignee_address)?;
    let matter = match covering_matter(tx, input.source_conversation_id)? {
        Some(matter) => matter,
        None => mint_birth_matter(tx, input, now_ms)?,
    };
    tx.execute(
        "INSERT INTO action_items
            (assignee_entity_id, matter_entity_id, description, deadline_unix_ms,
             status, source, source_message_id, created_at_unix_ms, updated_at_unix_ms)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?7, ?7)",
        params![
            assignee,
            matter,
            input.description,
            input.deadline_unix_ms,
            input.source.as_str(),
            input.source_message_id,
            now_ms as i64
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

/// The assignee's person entity by address alias; an address outside
/// the book is an error, never a minted person.
fn assignee_entity(tx: &Transaction<'_>, address: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT a.entity_id FROM entity_aliases a
           JOIN entities e ON e.entity_id = a.entity_id
          WHERE a.kind = 'address' AND a.value = lower(?1) AND e.type = 'person'
          ORDER BY a.entity_id LIMIT 1",
        params![address],
        |r| r.get(0),
    )
    .optional()?
    .ok_or_else(|| {
        rusqlite::Error::InvalidParameterName("assignee address is not in the book".to_string())
    })
}

/// The first matter covering the conversation — deterministic under
/// multiple memberships by the smallest matter id.
fn covering_matter(
    tx: &Transaction<'_>,
    conversation: Option<i64>,
) -> rusqlite::Result<Option<i64>> {
    let Some(conversation) = conversation else {
        return Ok(None);
    };
    tx.query_row(
        "SELECT matter_entity_id FROM matter_members
          WHERE conversation_id = ?1
          ORDER BY matter_entity_id LIMIT 1",
        params![conversation],
        |r| r.get(0),
    )
    .optional()
}

/// Mint the birth-matter for an unfiled conversation: created with a
/// name derived deterministically from the conversation's earliest
/// message subject, the conversation filed under it.
fn mint_birth_matter(
    tx: &Transaction<'_>,
    input: &ActionItemIn<'_>,
    now_ms: u64,
) -> rusqlite::Result<i64> {
    let Some(conversation) = input.source_conversation_id else {
        return Err(rusqlite::Error::InvalidParameterName(
            "action item has no conversation to file under a matter".to_string(),
        ));
    };
    let name = birth_matter_name(tx, conversation)?;
    let matter = create_matter_tx(tx, &name, "", now_ms, input.source)?;
    file_matter_tx(tx, matter, conversation, now_ms, input.source)?;
    Ok(matter)
}

/// The conversation's earliest message subject, trimmed and capped;
/// conversations without a usable subject fall back to the fixed
/// id-carrying form.
fn birth_matter_name(tx: &Transaction<'_>, conversation: i64) -> rusqlite::Result<String> {
    let subject: Option<String> = tx
        .query_row(
            "SELECT subject FROM messages
              WHERE deleted = 0 AND conversation_id = ?1
              ORDER BY COALESCE(date_sent, date_received, 0), mail_rowid
              LIMIT 1",
            params![conversation],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let trimmed = subject.unwrap_or_default().trim().to_string();
    Ok(if trimmed.is_empty() {
        format!("Conversation {conversation}")
    } else {
        trimmed.chars().take(NAME_CAP_CHARS).collect()
    })
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use crate::store::kb::actions::{record_action_item, ActionItemIn};
    use crate::store::kb::matters::{create_matter, file_matter, KbSource};
    use crate::store::kb::testkit::{count, entity_id_by_address, kbh, msg, rebuild, Msg};
    use crate::store::kb::MATTER_ID_BAND_BASE;

    fn item<'a>(assignee: &'a str, conversation: Option<i64>) -> ActionItemIn<'a> {
        ActionItemIn {
            description: "Send the notary letter",
            assignee_address: assignee,
            deadline_unix_ms: Some(9_000),
            source_message_id: Some(1001),
            source_conversation_id: conversation,
            source: KbSource::Model,
        }
    }

    /// The item lands with status open, the assignee's real entity
    /// id, and the existing covering matter — no new matter is
    /// minted for a conversation already filed.
    #[test]
    fn action_item_links_the_covering_matter() {
        let k = kbh("actions-covering");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        subject: Some("Ledger question"),
                        conversation: Some(30),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        let matter = k
            .store
            .with_conn(|conn| {
                let matter = create_matter(conn, "Existing", "", 4_000, KbSource::User).unwrap();
                file_matter(conn, matter, 30, 4_100, KbSource::User).unwrap();
                matter
            })
            .unwrap();
        let id = k
            .store
            .with_conn(|conn| record_action_item(conn, item("alice@x.test", Some(30)), 4_200))
            .unwrap()
            .unwrap();

        k.store
            .with_conn(|conn| {
                let alice = entity_id_by_address(conn, "alice@x.test");
                let row: (i64, i64, String, Option<i64>, String) = conn
                    .query_row(
                        "SELECT assignee_entity_id, matter_entity_id, status,
                                deadline_unix_ms, source
                           FROM action_items WHERE id = ?1",
                        params![id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .unwrap();
                assert_eq!(row.0, alice, "assignee resolved through the alias");
                assert_eq!(row.1, matter, "the covering matter is reused");
                assert_eq!(row.2, "open");
                assert_eq!(row.3, Some(9_000));
                assert_eq!(row.4, "model");
                assert_eq!(count(conn, "matters"), 1, "no birth matter minted");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// An unfiled conversation mints the birth-matter: deterministic
    /// name from the earliest subject, the conversation filed, the
    /// item linked — and one rebuild later the same matter id, the
    /// same name, and the untouched authored item remain.
    #[test]
    fn birth_matter_mints_deterministically_and_survives_rebuild() {
        let k = kbh("actions-birth");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        subject: Some("Re: later message"),
                        conversation: Some(9),
                        date: 200,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("bob@x.test"),
                        subject: Some("Notary appointment confirmed"),
                        conversation: Some(9),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);

        let id = k
            .store
            .with_conn(|conn| record_action_item(conn, item("alice@x.test", Some(9)), 4_000))
            .unwrap()
            .unwrap();
        let born = k
            .store
            .with_conn(|conn| {
                let matter: i64 = conn
                    .query_row(
                        "SELECT matter_entity_id FROM action_items WHERE id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(matter >= MATTER_ID_BAND_BASE);
                let name: String = conn
                    .query_row(
                        "SELECT name FROM matters WHERE entity_id = ?1",
                        params![matter],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    name, "Notary appointment confirmed",
                    "the earliest message's subject names the matter"
                );
                let filed: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM matter_members
                          WHERE matter_entity_id = ?1 AND conversation_id = 9",
                        params![matter],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(filed, 1, "the conversation is filed under it");
                Ok::<_, rusqlite::Error>(matter)
            })
            .unwrap()
            .unwrap();

        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let (matter, status): (i64, String) = conn
                    .query_row(
                        "SELECT matter_entity_id, status FROM action_items WHERE id = ?1",
                        params![id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!((matter, status.as_str()), (born, "open"));
                let name: String = conn
                    .query_row(
                        "SELECT name FROM matters WHERE entity_id = ?1",
                        params![born],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(name, "Notary appointment confirmed");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The name law's edges: no usable subject falls back to the
    /// fixed id-carrying form, and long subjects cap at the sane
    /// length.
    #[test]
    fn birth_matter_name_falls_back_and_caps() {
        let k = kbh("actions-name");
        let long_subject = "x".repeat(120);
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        conversation: Some(21),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("bob@x.test"),
                        subject: Some(&long_subject),
                        conversation: Some(22),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                record_action_item(conn, item("alice@x.test", Some(21)), 4_000).unwrap();
                record_action_item(conn, item("alice@x.test", Some(22)), 4_100).unwrap();
                let names: Vec<String> = {
                    let mut stmt = conn
                        .prepare("SELECT name FROM matters ORDER BY entity_id")
                        .unwrap();
                    let mapped = stmt.query_map([], |r| r.get(0)).unwrap();
                    mapped.collect::<Result<Vec<_>, _>>().unwrap()
                };
                assert_eq!(names[0], "Conversation 21", "no subject: fixed fallback");
                assert_eq!(
                    names[1].chars().count(),
                    80,
                    "long subjects cap at 80 chars"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// An assignee outside the book errors with the fixed string and
    /// writes nothing; an item with no conversation and no covering
    /// matter errors the same way.
    #[test]
    fn unknown_assignee_errors_without_writing() {
        let k = kbh("actions-unknown");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        conversation: Some(30),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let fixed = |result: rusqlite::Result<i64>| match result {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                assert_eq!(
                    fixed(record_action_item(
                        conn,
                        item("nobody@x.test", Some(30)),
                        4_000
                    )),
                    "assignee address is not in the book"
                );
                assert_eq!(
                    fixed(record_action_item(conn, item("alice@x.test", None), 4_000)),
                    "action item has no conversation to file under a matter"
                );
                assert_eq!(count(conn, "action_items"), 0);
                assert_eq!(count(conn, "matters"), 0);
                assert_eq!(count(conn, "entity_events"), 0, "nothing appended");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }
}
