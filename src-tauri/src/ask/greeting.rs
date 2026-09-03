//! The Ask panel's empty-state greeting: 2-3 example asks built from
//! the user's real top contacts, plus one privacy line. Read-only;
//! names reach the UI (in-process) and never logs — error strings are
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

/// Top correspondents by message volume whose display name the
/// directory knows — the examples render names, so unnamed contacts
/// are skipped. Own addresses never become examples.
fn top_named_contacts(
    conn: &Connection,
    directory: &Directory,
    count: usize,
) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT address FROM contacts ORDER BY message_count DESC, address LIMIT 50")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut names: Vec<String> = Vec::new();
    for address in rows {
        let address = address?;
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
    let top = top_named_contacts(conn, &directory, 2)?;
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
    use crate::store::sync::sync_with;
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
    fn greeting_builds_examples_from_top_named_contacts() {
        let dir = scratch("ask-greeting");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        // Volume: a@ (2 contacts rows via recipients/senders)… seed
        // explicit volumes so the ordering is deterministic.
        for (address, count) in [
            ("a@example.test", 9),
            ("b@example.test", 5),
            ("c@example.test", 1),
        ] {
            conn.execute(
                "INSERT INTO contacts (address, first_seen, last_seen, message_count)
                 VALUES (?1, 0, 0, ?2)
                 ON CONFLICT(address) DO UPDATE SET message_count = excluded.message_count",
                rusqlite::params![address, count],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO contacts (address, first_seen, last_seen, message_count)
             VALUES ('me@x.test', 0, 0, 99)",
            [],
        )
        .unwrap();
        record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[
                contact_name_fact("a@example.test", "Alice Ard"),
                contact_name_fact("b@example.test", "Bob Bee"),
                contact_name_fact("me@x.test", "Me Myself"),
                own_identity_fact("me@x.test", "Xav"),
            ],
            1_000,
        )
        .unwrap();

        let greeting = greeting(&conn).unwrap();
        assert_eq!(
            greeting.examples,
            vec![
                "What's my latest conversation with Alice Ard about?".to_string(),
                "What did Bob Bee send me this week?".to_string(),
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
    fn one_named_contact_yields_two_examples() {
        let dir = scratch("ask-greeting-one");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        conn.execute(
            "INSERT INTO contacts (address, first_seen, last_seen, message_count)
             VALUES ('b@example.test', 0, 0, 7)
             ON CONFLICT(address) DO UPDATE SET message_count = excluded.message_count",
            [],
        )
        .unwrap();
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
    fn greeting_serializes_camel_case_for_the_wire() {
        let g = base_greeting(vec!["q".to_string()]);
        let value = serde_json::to_value(&g).unwrap();
        assert!(value["examples"].is_array());
        assert!(value["privacyLine"].is_string());
    }
}
