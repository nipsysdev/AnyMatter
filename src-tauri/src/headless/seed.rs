//! Ground-truth sender-class seeding for corpus stores: one
//! `message_meta`/`sender_class` fact per message, resolved from the
//! manifest's rfc Message-IDs through `messages.rfc_message_id` and
//! landed through the same aggregate-facts store path the deterministic
//! layers use. Canonical precedence therefore treats seeds exactly like
//! any other model row: landing them AFTER the pipeline drain makes
//! them the newest fact per key, so they override the model's opinions
//! for deterministic grading and sender classification. The seed layer
//! owns its own model_id, so a re-seed retires only its own prior rows
//! (idempotent) and never displaces message-extraction output.

use serde::Serialize;

use crate::store::facts::layer1::EXTRACTION_VERSION;
use crate::store::facts::layer1::{KIND_MESSAGE_META, PREDICATE_SENDER_CLASS, SENDER_CLASSES};
use crate::store::facts::{record_aggregate_facts, Fact, FactStatus};
use crate::store::{now_unix_ms, Store};

/// The seed layer's model_id — deliberately not a SwiftLM model name,
/// so the layer-scoped supersede can never touch extraction rows and
/// labels consumers can tell seeded ground truth from model output.
pub const SEED_MODEL_ID: &str = "builtin/eval-seed-v1";

/// One seed input: the corpus Message-ID (angle-bracket-stripped, the
/// same form LabelsDoc carries) and the app's sender-class vocabulary
/// value to pin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderClassSeed {
    pub rfc_message_id: String,
    pub sender_class: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SeedDoc {
    pub schema_version: u32,
    /// Facts landed, one per matching row: a mid filed under several
    /// import-origin rows lands several facts, so this can exceed the
    /// seed count.
    pub resolved: u64,
    /// Unresolved mids — seeds that matched no row.
    pub unknown: u64,
    /// Unresolved Message-IDs, reported verbatim — unknown ids are a
    /// harness mismatch to surface, not a fatal error.
    pub unknown_mids: Vec<String>,
}

/// Validate the vocabulary, resolve every mid to the app's internal
/// (negative, import-allocated) message ids — every import-origin row
/// carrying the mid, duplicates included; non-import rows never
/// resolve, so a colliding other-origin row cannot pin eval ground
/// truth — and land one fact per resolved message in a single
/// transaction. Unknown mids are counted and reported; only a total
/// failure (nothing resolved, an invalid class, an inactive store, or
/// a write error) is an error.
pub fn seed_sender_facts(
    store: &Store,
    seeds: &[SenderClassSeed],
) -> Result<SeedDoc, &'static str> {
    if seeds.is_empty() {
        return Err("empty seed list");
    }
    for seed in seeds {
        if !SENDER_CLASSES.contains(&seed.sender_class.as_str()) {
            return Err("unknown sender class");
        }
    }
    if store.ensure_open(now_unix_ms()).is_err() {
        return Err("store inactive");
    }
    let outcome = store.with_conn(|conn| {
        let mut facts = Vec::with_capacity(seeds.len());
        let mut unknown_mids = Vec::new();
        {
            let mut resolve = conn
                .prepare(
                    "SELECT message_id FROM messages
                      WHERE rfc_message_id = ?1
                        AND mailbox_id IN (SELECT mail_rowid FROM mailboxes WHERE origin = 'import')",
                )
                .map_err(|_| ())?;
            for seed in seeds {
                let matched: Vec<i64> = resolve
                    .query_map([&seed.rfc_message_id], |row| row.get::<_, i64>(0))
                    .map_err(|_| ())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| ())?;
                if matched.is_empty() {
                    unknown_mids.push(seed.rfc_message_id.clone());
                    continue;
                }
                for message_id in matched {
                    facts.push(Fact {
                        kind: KIND_MESSAGE_META.to_string(),
                        subject: message_id.to_string(),
                        predicate: PREDICATE_SENDER_CLASS.to_string(),
                        value: seed.sender_class.clone(),
                        status: FactStatus::AutoAccepted,
                        evidence: Vec::new(),
                    });
                }
            }
        }
        if facts.is_empty() {
            return Ok(None);
        }
        record_aggregate_facts(
            conn,
            SEED_MODEL_ID,
            EXTRACTION_VERSION,
            &facts,
            now_unix_ms(),
        )
        .map_err(|_| ())?;
        Ok(Some(SeedDoc {
            schema_version: 1,
            resolved: facts.len() as u64,
            unknown: unknown_mids.len() as u64,
            unknown_mids,
        }))
    });
    match outcome {
        Some(Ok(Some(doc))) => Ok(doc),
        Some(Ok(None)) => Err("no messages resolved"),
        Some(Err(())) => Err("seed write failed"),
        None => Err("store inactive"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::testdata::two_message_mbox;
    use crate::import::{import_mbox_bytes, MailboxKind};
    use crate::store::facts::{effective_facts_by_kind, record_model_facts};
    use crate::store::testutil::scratch;

    fn seeded_store(tag: &str) -> (Store, std::path::PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        import_mbox_bytes(&store, &two_message_mbox(), tag, MailboxKind::Archive).unwrap();
        (store, dir)
    }

    fn seed(mid: &str, class: &str) -> SenderClassSeed {
        SenderClassSeed {
            rfc_message_id: mid.to_string(),
            sender_class: class.to_string(),
        }
    }

    fn effective_sender_classes(store: &Store) -> Vec<(String, String)> {
        store
            .with_conn(|conn| -> Result<Vec<(String, String)>, rusqlite::Error> {
                Ok(effective_facts_by_kind(conn, "message_meta")?
                    .into_iter()
                    .filter(|fact| fact.predicate == PREDICATE_SENDER_CLASS)
                    .map(|fact| (fact.subject, fact.value))
                    .collect::<Vec<_>>())
            })
            .unwrap()
            .unwrap()
    }

    #[test]
    fn resolves_mids_and_writes_one_fact_per_message() {
        let (store, dir) = seeded_store("seed-writes");
        let doc = seed_sender_facts(
            &store,
            &[
                seed("root@example.test", "person"),
                seed("reply@example.test", "newsletter"),
            ],
        )
        .unwrap();
        assert_eq!(doc.schema_version, 1);
        assert_eq!(doc.resolved, 2);
        assert_eq!(doc.unknown, 0);
        assert!(doc.unknown_mids.is_empty());

        let (root_id, reply_id) = store
            .with_conn(|conn| {
                let root = conn
                    .query_row(
                        "SELECT message_id FROM messages WHERE rfc_message_id = 'root@example.test'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap();
                let reply = conn
                    .query_row(
                        "SELECT message_id FROM messages WHERE rfc_message_id = 'reply@example.test'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap();
                Ok::<_, rusqlite::Error>((root, reply))
            })
            .unwrap()
            .unwrap();
        let mut effective = effective_sender_classes(&store);
        effective.sort();
        assert_eq!(
            effective,
            vec![
                (root_id.to_string(), "person".to_string()),
                (reply_id.to_string(), "newsletter".to_string()),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_mids_are_reported_not_fatal() {
        let (store, dir) = seeded_store("seed-unknown");
        let doc = seed_sender_facts(
            &store,
            &[
                seed("root@example.test", "person"),
                seed("ghost@example.test", "system"),
            ],
        )
        .unwrap();
        assert_eq!(doc.resolved, 1);
        assert_eq!(doc.unknown, 1);
        assert_eq!(doc.unknown_mids, vec!["ghost@example.test".to_string()]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Seeds land AFTER the pipeline drain in the harness flow, so the
    /// canonical newest-wins view must prefer them over extraction
    /// output for the same key.
    #[test]
    fn seed_after_extraction_wins_the_effective_view() {
        let (store, dir) = seeded_store("seed-precedence");
        let root_id = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT message_id FROM messages WHERE rfc_message_id = 'root@example.test'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
            })
            .unwrap();
        store
            .with_conn(|conn| {
                record_model_facts(
                    conn,
                    root_id,
                    Some(root_id),
                    1,
                    Some("fake-model"),
                    None,
                    &[Fact {
                        kind: KIND_MESSAGE_META.to_string(),
                        subject: root_id.to_string(),
                        predicate: PREDICATE_SENDER_CLASS.to_string(),
                        value: "business".to_string(),
                        status: FactStatus::Candidate,
                        evidence: Vec::new(),
                    }],
                    1_000,
                )
                .unwrap();
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            effective_sender_classes(&store),
            vec![(root_id.to_string(), "business".to_string())]
        );

        seed_sender_facts(&store, &[seed("root@example.test", "person")]).unwrap();
        assert_eq!(
            effective_sender_classes(&store),
            vec![(root_id.to_string(), "person".to_string())],
            "the seed is the newest live model row and wins"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The layer-scoped supersede makes re-seeding idempotent: prior
    /// seed rows retire, extraction rows stay, one live seed row per key.
    #[test]
    fn reseeding_retires_only_prior_seed_rows() {
        let (store, dir) = seeded_store("seed-idempotent");
        let root_id = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT message_id FROM messages WHERE rfc_message_id = 'root@example.test'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
            })
            .unwrap();
        seed_sender_facts(&store, &[seed("root@example.test", "person")]).unwrap();
        seed_sender_facts(&store, &[seed("root@example.test", "system")]).unwrap();
        assert_eq!(
            effective_sender_classes(&store),
            vec![(root_id.to_string(), "system".to_string())]
        );
        let seed_rows: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM facts WHERE model_id = ?1 AND status != 'superseded'",
                    [SEED_MODEL_ID],
                    |r| r.get(0),
                )
                .unwrap()
            })
            .unwrap();
        assert_eq!(seed_rows, 1, "the first seed row retired as audit");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_inputs_are_fixed_errors() {
        let (store, dir) = seeded_store("seed-errors");
        let no_seeds: [SenderClassSeed; 0] = [];
        assert_eq!(seed_sender_facts(&store, &no_seeds), Err("empty seed list"));
        assert_eq!(
            seed_sender_facts(&store, &[seed("root@example.test", "robot")]),
            Err("unknown sender class")
        );
        assert_eq!(
            seed_sender_facts(&store, &[seed("ghost@example.test", "person")]),
            Err("no messages resolved")
        );
        let unopened = Store::new(dir.join("no-such-dir").join("anymatter.db"));
        assert_eq!(
            seed_sender_facts(&unopened, &[seed("root@example.test", "person")]),
            Err("store inactive")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A mixed store must never pin eval ground truth onto real mail:
    /// a non-import row sharing the mid does not resolve, and the
    /// fact lands on the import row only.
    #[test]
    fn seeds_resolve_only_import_origin_rows() {
        let (store, dir) = seeded_store("seed-origin-guard");
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO mailboxes
                       (mail_rowid, url, account_uuid, path, kind, origin)
                     VALUES (700, 'seed-test://inbox', 'acct', 'INBOX', 'inbox', 'external')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, sender, rfc_message_id)
                     VALUES (10_000, 700, 10_000, 'x@example.test', 'root@example.test')",
                    [],
                )?;
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        let doc = seed_sender_facts(&store, &[seed("root@example.test", "person")]).unwrap();
        assert_eq!(doc.resolved, 1);
        assert_eq!(doc.unknown, 0);
        let import_root_id: String = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT m.message_id FROM messages m
                      WHERE m.rfc_message_id = 'root@example.test'
                        AND m.mailbox_id IN
                            (SELECT mail_rowid FROM mailboxes WHERE origin = 'import')",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map(|id| id.to_string())
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            effective_sender_classes(&store),
            vec![(import_root_id, "person".to_string())],
            "the seed lands on the import row, never the non-import row"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Duplicate mids seed EVERY matching row: a silent LIMIT-1 would
    /// leave the second copy ungraded.
    #[test]
    fn duplicate_mids_seed_every_matching_row() {
        let (store, dir) = seeded_store("seed-duplicate-mids");
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                       (mail_rowid, mailbox_id, message_id, sender, rfc_message_id)
                     VALUES (
                       -900,
                       (SELECT mail_rowid FROM mailboxes WHERE origin = 'import' LIMIT 1),
                       -900,
                       'x@example.test',
                       'root@example.test'
                     )",
                    [],
                )?;
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        let doc = seed_sender_facts(&store, &[seed("root@example.test", "person")]).unwrap();
        assert_eq!(doc.resolved, 2);
        assert_eq!(doc.unknown, 0);
        let effective = effective_sender_classes(&store);
        assert_eq!(effective.len(), 2);
        assert!(effective.iter().all(|(_, class)| class == "person"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
