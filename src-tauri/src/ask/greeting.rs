//! The Ask panel's empty-state greeting: 2-3 example asks built from
//! the user's real top contacts, plus one privacy line. Read-only.
//! Names reach the UI (in-process) and never logs. Error strings are
//! fixed on purpose.

use rusqlite::Connection;
use serde::Serialize;
use tauri::Manager;

use crate::ask::identity::Directory;

pub(crate) const PRIVACY_LINE: &str =
    "AnyMatter runs fully on this Mac — your mail never leaves it.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Greeting {
    pub examples: Vec<String>,
    pub privacy_line: String,
}

fn generic_examples() -> Vec<String> {
    vec![
        "Who emailed me this week?".to_string(),
        "How many unread emails do I have?".to_string(),
        "What did I send recently?".to_string(),
    ]
}

/// Conversation partners for the example asks: addresses the user
/// has actually SENT mail to, by sent-to volume. A "conversation
/// with" someone implies the user writes back to them. Inbound-only
/// volume (newsletters, service mail) never qualifies, however loud
/// it is. Own addresses and unnamed contacts don't either.
fn top_conversation_partners(
    conn: &Connection,
    directory: &Directory,
    count: usize,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT m.recipients FROM messages m
          JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
          WHERE mb.kind = 'sent' AND m.deleted = 0
            AND m.recipients IS NOT NULL AND m.recipients != ''",
    )?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut sent_to: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for recipients in rows {
        for address in recipients?.split_whitespace() {
            *sent_to.entry(address.to_string()).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = sent_to.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut names: Vec<String> = Vec::new();
    for (address, _) in ranked {
        let Some(name) = directory.display_name(&address) else {
            continue;
        };
        if directory
            .own()
            .iter()
            .any(|(own, _)| own.eq_ignore_ascii_case(&address))
        {
            continue;
        }
        // A partner sharing the user's own name reads as "a
        // conversation with yourself" — skip for the examples.
        if directory.is_own_name(name) {
            continue;
        }
        if !names.iter().any(|known| known == name) {
            names.push(name.to_string());
        }
        if names.len() >= count {
            break;
        }
    }
    Ok(names)
}

pub(crate) fn greeting(conn: &Connection) -> rusqlite::Result<Greeting> {
    let directory = Directory::load(conn)?;
    let top = top_conversation_partners(conn, &directory, 2)?;
    let mut examples: Vec<String> = Vec::new();
    match top.as_slice() {
        [first, second, ..] => {
            examples.push(format!("What's my latest conversation with {first} about?"));
            examples.push(format!("What did {second} send me this week?"));
        }
        [only] => {
            examples.push(format!("What's my latest conversation with {only} about?"));
        }
        _ => return Ok(base_greeting(generic_examples())),
    }
    examples.push("Who emailed me this week?".to_string());
    Ok(base_greeting(examples))
}

fn base_greeting(examples: Vec<String>) -> Greeting {
    Greeting {
        examples,
        privacy_line: PRIVACY_LINE.to_string(),
    }
}

/// A store that was never opened still greets — with generic examples
/// instead of contact names.
#[tauri::command]
pub async fn ask_greeting(app: tauri::AppHandle) -> Result<Greeting, String> {
    let store = app.state::<crate::store::Store>();
    let loaded = store.with_conn(greeting);
    match loaded {
        Some(Ok(greeting)) => Ok(greeting),
        Some(Err(_)) => Ok(base_greeting(generic_examples())),
        None => Ok(base_greeting(generic_examples())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::fixture;
    use crate::store::facts::record_aggregate_facts;
    use crate::store::facts::Fact;
    use crate::store::facts::FactStatus;
    use crate::store::schema;
    use crate::store::test_support::sync_with;
    use crate::store::testutil::scratch;

    fn contact_name_fact(address: &str, name: &str) -> Fact {
        Fact {
            kind: "contact_name".to_string(),
            subject: address.to_string(),
            predicate: "display_name".to_string(),
            value: name.to_string(),
            status: FactStatus::AutoAccepted,
            evidence: vec![],
        }
    }

    /// A message in the sent mailbox addressed TO `address` — the
    /// signal that the user actually converses with them.
    fn insert_sent_to(fix_db: &std::path::Path, message_id: i64, address: &str) {
        let writer = Connection::open(fix_db).unwrap();
        writer
            .execute(
                "INSERT OR IGNORE INTO addresses (address, comment) VALUES (?1, '')",
                [address],
            )
            .unwrap();
        let rowid: i64 = writer
            .query_row(
                "SELECT ROWID FROM addresses WHERE address = ?1",
                [address],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO messages
                   (message_id, global_message_id, sender, subject, summary,
                    date_sent, date_received, mailbox, flags, read, flagged, deleted, size)
                 VALUES (?1, ?1, 1, 1, NULL, 1740001200, 1740001300, 2, 0, 0, 0, 0, 512)",
                [message_id],
            )
            .unwrap();
        let message_rowid: i64 = writer
            .query_row(
                "SELECT ROWID FROM messages WHERE message_id = ?1",
                [message_id],
                |r| r.get(0),
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO recipients (message, address, type, position)
                 VALUES (?1, ?2, 0, 0)",
                rusqlite::params![message_rowid, rowid],
            )
            .unwrap();
        drop(writer);
    }

    #[test]
    fn greeting_prefers_people_the_user_writes_to_over_loud_machines() {
        let dir = scratch("ask-greeting");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        // The user writes to a@ (fixture 1003) and zz@.
        // A machine sender is LOUD in the contacts table but never
        // written to.
        insert_sent_to(&fix.db, 2005, "zz@example.test");
        insert_sent_to(&fix.db, 2006, "a@example.test");
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        conn.execute(
            "INSERT INTO contacts (address, first_seen, last_seen, message_count)
             VALUES ('service@intl.paypal.example', 0, 0, 9999)
             ON CONFLICT(address) DO UPDATE SET message_count = excluded.message_count",
            [],
        )
        .unwrap();
        record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[
                contact_name_fact("a@example.test", "Alice Ard"),
                contact_name_fact("zz@example.test", "Zed Zed"),
                contact_name_fact("service@intl.paypal.example", "PayPal"),
            ],
            1_000,
        )
        .unwrap();

        let greeting = greeting(&conn).unwrap();
        assert_eq!(
            greeting.examples,
            vec![
                "What's my latest conversation with Alice Ard about?".to_string(),
                "What did Zed Zed send me this week?".to_string(),
                "Who emailed me this week?".to_string(),
            ]
        );
        assert_eq!(greeting.privacy_line, PRIVACY_LINE);
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn greeting_without_named_contacts_falls_back_to_generic() {
        let dir = scratch("ask-greeting-generic");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();

        let greeting = greeting(&conn).unwrap();
        assert_eq!(greeting.examples, generic_examples());
        assert_eq!(greeting.privacy_line, PRIVACY_LINE);
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_named_partner_yields_two_examples() {
        let dir = scratch("ask-greeting-one");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        // b@ becomes a sent-to partner; a@ is sent-to as well but has
        // no name fact, so only Bob Bee qualifies.
        insert_sent_to(&fix.db, 2007, "b@example.test");
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[contact_name_fact("b@example.test", "Bob Bee")],
            1_000,
        )
        .unwrap();

        let greeting = greeting(&conn).unwrap();
        assert_eq!(
            greeting.examples,
            vec![
                "What's my latest conversation with Bob Bee about?".to_string(),
                "Who emailed me this week?".to_string(),
            ]
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn greeting_skips_partners_sharing_the_users_own_name() {
        let dir = scratch("ask-greeting-own-name");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        // The top partner happens to carry the user's own first name.
        insert_sent_to(&fix.db, 2008, "cousin@x.test");
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[
                contact_name_fact("cousin@x.test", "Alex"),
                contact_name_fact("b@example.test", "Bob Bee"),
                own_identity_fact("me@x.test", "Alex Salinas"),
            ],
            1_000,
        )
        .unwrap();
        insert_sent_to(&fix.db, 2009, "b@example.test");
        sync_with(&conn, &fix.db, 100, 100).unwrap();

        let greeting = greeting(&conn).unwrap();
        // "Conversation with Alex" would read as talking to yourself;
        // the next-named partner takes the chip instead.
        assert_eq!(
            greeting.examples,
            vec![
                "What's my latest conversation with Bob Bee about?".to_string(),
                "Who emailed me this week?".to_string(),
            ]
        );
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn own_identity_fact(address: &str, name: &str) -> Fact {
        Fact {
            kind: "own_identity".to_string(),
            subject: address.to_string(),
            predicate: "display_name".to_string(),
            value: name.to_string(),
            status: FactStatus::AutoAccepted,
            evidence: vec![],
        }
    }

    #[test]
    fn greeting_serializes_camel_case_for_the_wire() {
        let g = base_greeting(vec!["q".to_string()]);
        let value = serde_json::to_value(&g).unwrap();
        assert!(value["examples"].is_array());
        assert!(value["privacyLine"].is_string());
    }
}
