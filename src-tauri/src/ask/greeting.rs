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
    use crate::import::{import_mbox_bytes, MailboxKind};
    use crate::store::facts::record_aggregate_facts;
    use crate::store::facts::Fact;
    use crate::store::facts::FactStatus;
    use crate::store::testutil::scratch;
    use crate::store::Store;

    /// A store whose only mail is a sent-message batch addressed to
    /// `tos` — the import-written shape the greeting reads.
    fn sent_store(tag: &str, tos: &[&str]) -> (Store, std::path::PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        if tos.is_empty() {
            return (store, dir);
        }
        let mut mbox = Vec::new();
        for (n, to) in tos.iter().enumerate() {
            let hour = 10 + n;
            mbox.extend_from_slice(
                format!(
                    "From me@x.test Thu Feb 20 {hour}:04:05 2025\n\
                     From: me@x.test\n\
                     To: {to}\n\
                     Subject: note {n}\n\
                     Date: Thu, 20 Feb 2025 {hour}:04:05 +0000\n\
                     Message-ID: <sent-{n}@x.test>\n\
                     \n\
                     Note body {n}.\n"
                )
                .as_bytes(),
            );
        }
        import_mbox_bytes(&store, &mbox, "sent", MailboxKind::Sent).unwrap();
        (store, dir)
    }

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

    #[test]
    fn greeting_prefers_people_the_user_writes_to_over_loud_machines() {
        let (store, dir) = sent_store("ask-greeting", &["zz@example.test", "a@example.test"]);
        store
            .with_conn(|conn| {
                // A machine sender is LOUD in the contacts table but
                // never written to.
                conn.execute(
                    "INSERT INTO contacts (address, first_seen, last_seen, message_count)
                     VALUES ('service@intl.paypal.example', 0, 0, 9999)
                     ON CONFLICT(address) DO UPDATE SET message_count = excluded.message_count",
                    [],
                )
                .unwrap();
                record_aggregate_facts(
                    conn,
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
                let greeting = greeting(conn).unwrap();
                assert_eq!(
                    greeting.examples,
                    vec![
                        "What's my latest conversation with Alice Ard about?".to_string(),
                        "What did Zed Zed send me this week?".to_string(),
                        "Who emailed me this week?".to_string(),
                    ]
                );
                assert_eq!(greeting.privacy_line, PRIVACY_LINE);
            })
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn greeting_without_named_contacts_falls_back_to_generic() {
        let (store, dir) = sent_store("ask-greeting-generic", &[]);
        store
            .with_conn(|conn| {
                let greeting = greeting(conn).unwrap();
                assert_eq!(greeting.examples, generic_examples());
                assert_eq!(greeting.privacy_line, PRIVACY_LINE);
            })
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_named_partner_yields_two_examples() {
        let (store, dir) = sent_store("ask-greeting-one", &["b@example.test"]);
        store
            .with_conn(|conn| {
                // b@ is the only sent-to partner with a name fact.
                record_aggregate_facts(
                    conn,
                    "test/layer0",
                    1,
                    &[contact_name_fact("b@example.test", "Bob Bee")],
                    1_000,
                )
                .unwrap();
                let greeting = greeting(conn).unwrap();
                assert_eq!(
                    greeting.examples,
                    vec![
                        "What's my latest conversation with Bob Bee about?".to_string(),
                        "Who emailed me this week?".to_string(),
                    ]
                );
            })
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn greeting_skips_partners_sharing_the_users_own_name() {
        let (store, dir) = sent_store(
            "ask-greeting-own-name",
            &["cousin@x.test", "b@example.test"],
        );
        store
            .with_conn(|conn| {
                // The top partner carries the user's own first name;
                // "a conversation with Alex" reads as talking to
                // yourself, so the next-named partner takes the chip.
                record_aggregate_facts(
                    conn,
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
                let greeting = greeting(conn).unwrap();
                assert_eq!(
                    greeting.examples,
                    vec![
                        "What's my latest conversation with Bob Bee about?".to_string(),
                        "Who emailed me this week?".to_string(),
                    ]
                );
            })
            .unwrap();
        drop(store);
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
