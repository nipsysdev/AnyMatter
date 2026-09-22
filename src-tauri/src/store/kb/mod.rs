//! The KB projection engine: `entities`, `persons`,
//! `shared_mailboxes`, their aliases, and `person_sightings`,
//! recomputed from scratch from the mirror, contact-name facts, and
//! the authored correction ledger (`entity_events`) in one
//! caller-timed transaction. No model runs here — the seed is
//! existence by query, and the ledger is replayed as pure row moves.
//! Matters and action items live in their own modules under the same
//! laws.
//!
//! ALLOCATION LAW: canonical addresses (lowercased sender text) get
//! entity ids 1,2,3,… in ascending BINARY lexicographic order, and
//! the ledger replays on top of that allocation. Event ids are not
//! reserved during allocation: a merge or split only carries meaning
//! if the ids it names are re-created exactly where the event writer
//! saw them, which reproducing the pre-event allocation guarantees.
//! After the replay, an id retired by an event is absent from the
//! live set, and ids never migrate between addresses while the
//! address set only grows (mail arrives; it is not un-arrived). If
//! observations ever shrink below the set an event was written
//! against, a retired id could be re-claimed by a different address —
//! merge events that embed the loser's addresses in their payload
//! would close that gap and are the recommended writer shape.
//!
//! MATTER LAW: matters are LEDGER-DERIVED — a matter exists iff its
//! event history says so (a `matter_create`, or any filing event
//! naming it). Matter entity ids allocate ascending from
//! [`MATTER_ID_BAND_BASE`] in event order, never below the band and
//! never reused: retire events keep their create event in history, so
//! the allocation scan never re-offers a retired id. Persons occupy
//! 1..n; the band keeps the two allocations disjoint forever.
//! `matters.status` is the derived view of the authored
//! `matter_status_events` log. Action items are authored — they
//! survive rebuilds untouched, and their matter links stay valid
//! because matters re-materialize at identical band ids from the
//! identical ledger.
//!
//! ORG LAW: organizations are DERIVED, minted after ledger replay so
//! the bar closes against the corrected person book. A non-freemail
//! registrable domain mints an org entity exactly when ≥2 distinct
//! PERSON entities hold an address alias on it; org ids allocate
//! ascending from [`ORG_ID_BAND_BASE`] ordered by (date the bar was
//! first met, domain BINARY) — see `orgs` for the full law. The
//! org band sits above the matter band, so the three id spaces
//! (persons 1..n, matters, orgs) stay disjoint forever.
//! Employment `entity_links` are NOT minted here — that is the
//! authored-correction/extraction layer's job; the links table stays
//! empty until then.
//!
//! PROVENANCE LAW: an alias row points at the message or fact it
//! came from. Apple-mirrored messages carry no RFC message id, so
//! their alias rows land with `source_rfc_message_id` NULL and
//! provenance is date+address-derived (`created_at_unix_ms` from the
//! source message's date); imported messages always carry the rfc
//! id. Name aliases always carry `source_fact_id`; the one exception
//! is override events, whose provenance is the ledger event itself.
//!
//! SURVIVORSHIP: `persons.display_name` resolves as user word >
//! corroborated contact-name fact (layer-0 promotes facts only at
//! at-least-two distinct-message sightings) > most-recent header
//! sender_name > smallest bare address. `display_source` records the
//! tier; the bare-address tier records 'header' — the CHECK admits
//! no fourth value. Ties break to the later date, then the
//! lexicographically greater value.
//!
//! SIGHTINGS cover person entities only. Recipient roles are
//! best-effort: an address token in `recipients` maps to 'to' when
//! the to_names JSON carries it, else 'cc'; bcc is never
//! distinguished at seed time. Direction is 'out' for own addresses
//! (senders of sent mailboxes), else 'in'.
//!
//! PRIVACY: rebuild log lines carry counts only; addresses and
//! names stay in the store, never in logs or errors.

// The matter/action writer APIs are pinned by tests; the ask and
// overlay surfaces are their first production consumers.
#[allow(dead_code)]
pub(crate) mod actions;
#[allow(dead_code)]
pub(crate) mod facts;
#[allow(dead_code)]
pub(crate) mod matters;
pub(crate) mod orgs;
mod replay;
mod seed;

use rusqlite::{params, Connection, Transaction};

use crate::store::rebuild::{wipe_kb_in_txn, KB_DERIVATION_VERSION, META_KB_STAMP};

/// Bottom of the reserved matter-entity-id band: matter ids allocate
/// ascending from here while persons occupy 1..n, so the two PK
/// spaces never collide.
#[allow(dead_code)]
pub(crate) const MATTER_ID_BAND_BASE: i64 = 1 << 40;

/// Bottom of the reserved organization-entity-id band: org ids
/// allocate ascending from here, above the matter band, so persons,
/// matters, and orgs never share a PK.
pub(crate) const ORG_ID_BAND_BASE: i64 = 1 << 50;

/// Row counts of one rebuild — counts only, never message-derived text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KbCounts {
    pub(crate) persons: u64,
    pub(crate) shared_mailboxes: u64,
    pub(crate) orgs: u64,
    pub(crate) address_aliases: u64,
    pub(crate) name_aliases: u64,
    pub(crate) matters: u64,
    pub(crate) sightings: u64,
    pub(crate) events_replayed: u64,
}

/// Recompute the whole KB projection and stamp `derivation.kb` in
/// one transaction. Wipes every projection table first (the kb wipe
/// scope, AUTOINCREMENT sequences included, so rebuilds are
/// byte-identical); the correction ledger and action items are
/// authored and never touched.
pub(crate) fn rebuild_kb(conn: &Connection, now_ms: u64) -> rusqlite::Result<KbCounts> {
    let tx = conn.unchecked_transaction()?;
    let counts = rebuild_kb_in_txn(&tx, now_ms)?;
    tx.commit()?;
    eprintln!(
        "[anymatter:store] kb rebuild (persons={} shared_mailboxes={} orgs={} aliases={} matters={} sightings={} events={})",
        counts.persons,
        counts.shared_mailboxes,
        counts.orgs,
        counts.address_aliases + counts.name_aliases,
        counts.matters,
        counts.sightings,
        counts.events_replayed
    );
    Ok(counts)
}

fn rebuild_kb_in_txn(tx: &Transaction<'_>, now_ms: u64) -> rusqlite::Result<KbCounts> {
    wipe_kb_in_txn(tx)?;
    let mut counts = seed::rebuild_persons(tx, now_ms)?;
    counts.sightings = seed::record_sightings(tx)?;
    counts.events_replayed = replay::replay_events(tx, now_ms)?;
    counts.orgs = orgs::rebuild_orgs(tx, now_ms)?;
    counts.matters = matters::finalize_matters(tx)?;
    tx.execute(
        "INSERT INTO meta (k, v) VALUES (?1, ?2)
         ON CONFLICT(k) DO UPDATE SET v = excluded.v",
        params![META_KB_STAMP, KB_DERIVATION_VERSION.to_string()],
    )?;
    Ok(counts)
}

#[cfg(test)]
pub(crate) mod testkit {
    //! Shared fixtures for the kb module tree's tests: crafted mirror
    //! rows, ledger events, and deterministic table dumps.

    use rusqlite::types::Value as SqlValue;
    use rusqlite::{params, Connection, OptionalExtension};

    use crate::store::facts::{record_aggregate_facts, Fact, FactStatus};
    use crate::store::testutil::crafted;
    use crate::store::Store;

    use super::{rebuild_kb, KbCounts};

    const NOW: u64 = 5_000_000;

    pub(crate) struct Kb {
        pub(crate) store: Store,
        pub(crate) dir: std::path::PathBuf,
    }

    /// A crafted store with an inbox (mailbox 1) and a sent mailbox
    /// (mailbox 2), stamps reconciled, no messages yet.
    pub(crate) fn kbh(tag: &str) -> Kb {
        let (store, dir) = crafted(tag);
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
                     VALUES (2, 'imap://t/Sent', 'acct', 'Sent Messages', 'sent')",
                    [],
                )
                .unwrap();
            })
            .unwrap();
        Kb { store, dir }
    }

    pub(crate) fn rebuild(k: &Kb) -> KbCounts {
        k.store
            .with_conn(|conn| rebuild_kb(conn, NOW))
            .unwrap()
            .unwrap()
    }

    #[derive(Default)]
    pub(crate) struct Msg<'a> {
        pub(crate) rowid: i64,
        pub(crate) message_id: i64,
        pub(crate) sender: Option<&'a str>,
        pub(crate) sender_name: Option<&'a str>,
        pub(crate) subject: Option<&'a str>,
        pub(crate) recipients: Option<&'a str>,
        pub(crate) to_names: Option<&'a str>,
        pub(crate) date: i64,
        pub(crate) conversation: Option<i64>,
        pub(crate) sent: bool,
    }

    pub(crate) fn msg(conn: &Connection, m: Msg<'_>) {
        conn.execute(
            "INSERT INTO messages
                (mail_rowid, mailbox_id, message_id, sender, sender_name, subject, recipients,
                 to_names, date_sent, date_received, conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)",
            params![
                m.rowid,
                if m.sent { 2 } else { 1 },
                m.message_id,
                m.sender,
                m.sender_name,
                m.subject,
                m.recipients,
                m.to_names,
                m.date,
                m.conversation
            ],
        )
        .unwrap();
    }

    pub(crate) fn contact_fact(address: &str, name: &str) -> Fact {
        Fact {
            kind: "contact_name".to_string(),
            subject: address.to_string(),
            predicate: "display_name".to_string(),
            value: name.to_string(),
            status: FactStatus::AutoAccepted,
            evidence: vec![],
        }
    }

    pub(crate) fn land_contacts(conn: &Connection, facts: &[Fact]) {
        record_aggregate_facts(conn, "kb-test", 1, facts, 1_000).unwrap();
    }

    pub(crate) fn user_name(conn: &Connection, address: &str, name: &str) {
        conn.execute(
            "INSERT INTO facts
                (kind, subject, predicate, value, status, source, model_id,
                 extraction_version, evidence, created_at_unix_ms)
             VALUES ('contact_name', ?1, 'display_name', ?2, 'user_confirmed',
                     'user', NULL, 0, '[]', 2000)",
            params![address, name],
        )
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn event(
        conn: &Connection,
        kind: &str,
        winner: Option<i64>,
        loser: Option<i64>,
        matter: Option<i64>,
        conversation: Option<i64>,
        payload: &str,
    ) {
        event_with_source(
            conn,
            kind,
            winner,
            loser,
            matter,
            conversation,
            payload,
            "user",
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn event_with_source(
        conn: &Connection,
        kind: &str,
        winner: Option<i64>,
        loser: Option<i64>,
        matter: Option<i64>,
        conversation: Option<i64>,
        payload: &str,
        source: &str,
    ) {
        conn.execute(
            "INSERT INTO entity_events
                (at_unix_ms, kind, winner_entity_id, loser_entity_id,
                 matter_entity_id, conversation_id, payload, source)
             VALUES (3000, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![kind, winner, loser, matter, conversation, payload, source],
        )
        .unwrap();
    }

    pub(crate) fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    /// Every column of every row, deterministic cell formatting — the
    /// byte-compare probe for rebuild determinism.
    pub(crate) fn dump(conn: &Connection, table: &str, order: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let width = stmt.column_count();
        let rows = stmt.query_map([], |row| {
            let mut cells = Vec::with_capacity(width);
            for index in 0..width {
                cells.push(format!("{:?}", row.get::<_, SqlValue>(index)?));
            }
            Ok(cells.join("|"))
        });
        match rows {
            Ok(mapped) => mapped.collect::<Result<Vec<_>, _>>().unwrap(),
            Err(e) => panic!("dump {table}: {e}"),
        }
    }

    /// The person row carrying one address alias: id, display,
    /// source.
    pub(crate) fn person_display(conn: &Connection, address: &str) -> (i64, String, String) {
        conn.query_row(
            "SELECT p.entity_id, p.display_name, p.display_source
               FROM persons p
               JOIN entity_aliases a ON a.entity_id = p.entity_id
              WHERE a.kind = 'address' AND a.value = ?1",
            params![address],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    }

    pub(crate) fn entity_id_by_address(conn: &Connection, address: &str) -> i64 {
        conn.query_row(
            "SELECT entity_id FROM entity_aliases
              WHERE kind = 'address' AND value = ?1",
            params![address],
            |r| r.get(0),
        )
        .unwrap()
    }

    pub(crate) fn entity_type(conn: &Connection, entity_id: i64) -> String {
        conn.query_row(
            "SELECT type FROM entities WHERE entity_id = ?1",
            params![entity_id],
            |r| r.get(0),
        )
        .unwrap()
    }

    pub(crate) fn meta(conn: &Connection, key: &str) -> Option<String> {
        conn.query_row("SELECT v FROM meta WHERE k = ?1", [key], |r| r.get(0))
            .optional()
            .unwrap()
    }

    pub(crate) fn set_meta(conn: &Connection, key: &str, value: &str) {
        conn.execute(
            "INSERT INTO meta (k, v) VALUES (?1, ?2)
             ON CONFLICT(k) DO UPDATE SET v = excluded.v",
            params![key, value],
        )
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;
    use crate::import::import_mbox_bytes;
    use crate::import::testdata::three_message_mbox;
    use crate::store::rebuild::reconcile_derivation_versions;
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use crate::store::Store;
    use rusqlite::{params, Connection};

    /// A mixed fixture: crafted mirror rows (no rfc ids — the Apple
    /// shape), contact facts, a user word, a shared sender, a sent
    /// message for the own address, one merge event, and an import
    /// with rfc ids and band conversations.
    fn rich_fixture(k: &Kb) {
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        sender_name: Some("Alice Aster"),
                        recipients: Some("me@x.test"),
                        to_names: Some(r#"{"me@x.test":null}"#),
                        date: 100,
                        conversation: Some(7),
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("bob@x.test"),
                        sender_name: Some("Bob Brier"),
                        date: 200,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 12,
                        message_id: 1003,
                        sender: Some("noreply@news.x.test"),
                        date: 300,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 13,
                        message_id: 1004,
                        sender: Some("me@x.test"),
                        recipients: Some("alice@x.test"),
                        to_names: Some(r#"{"alice@x.test":"Alice Aster"}"#),
                        date: 400,
                        sent: true,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 14,
                        message_id: 1005,
                        sender: Some("alice@x.test"),
                        subject: Some("Wire instructions for the notary"),
                        date: 500,
                        conversation: Some(9),
                        ..Default::default()
                    },
                );
                land_contacts(
                    conn,
                    &[
                        contact_fact("alice@x.test", "Alice A. Aster"),
                        contact_fact("bob@x.test", "Bob Signed"),
                    ],
                );
                user_name(conn, "bob@x.test", "Robert Brier");
                event(conn, "merge", Some(4), Some(1), None, None, "{}");
            })
            .unwrap();
        import_mbox_bytes(&k.store, &three_message_mbox(), "kb-rich").unwrap();
    }

    /// The projection dump used by the byte-stability ratchet: every
    /// derived table plus the authored ledger surfaces.
    fn projection_dump(conn: &Connection) -> Vec<Vec<String>> {
        vec![
            dump(conn, "entities", "entity_id"),
            dump(conn, "persons", "entity_id"),
            dump(conn, "shared_mailboxes", "entity_id"),
            dump(conn, "organizations", "entity_id"),
            dump(conn, "matters", "entity_id"),
            dump(conn, "matter_members", "matter_entity_id, conversation_id"),
            dump(conn, "matter_status_events", "id"),
            dump(conn, "entity_aliases", "id"),
            dump(conn, "person_sightings", "entity_id, message_id, role"),
            dump(conn, "entity_events", "id"),
            dump(conn, "action_items", "id"),
        ]
    }

    /// Two from-scratch rebuilds over identical observations — persons,
    /// matters, filings, status flips, and a birth-matter action item
    /// included — produce byte-identical tables at identical ids.
    #[test]
    fn rebuild_twice_from_scratch_is_byte_identical() {
        use crate::store::kb::actions::{record_action_item, ActionItemIn};
        use crate::store::kb::matters::{create_matter, file_matter, set_matter_status, KbSource};

        let k = kbh("kb-determinism");
        rich_fixture(&k);
        rebuild(&k);

        // Authored writes on the projected store: a matter with a
        // filing and a status flip, plus a birth-matter action item.
        let (filed_matter, birth_matter) = k
            .store
            .with_conn(|conn| {
                let filed = create_matter(
                    conn,
                    "Estate transfer",
                    "Notary and bank",
                    3_500,
                    KbSource::User,
                )
                .unwrap();
                file_matter(conn, filed, 7, 3_600, KbSource::User).unwrap();
                set_matter_status(conn, filed, "paused", 3_700, KbSource::User).unwrap();
                let item = record_action_item(
                    conn,
                    ActionItemIn {
                        description: "Send notary letter",
                        assignee_address: "alice@x.test",
                        deadline_unix_ms: Some(9_000),
                        source_message_id: Some(1001),
                        source_conversation_id: Some(9),
                        source: KbSource::Model,
                    },
                    3_800,
                )
                .unwrap();
                let linked: i64 = conn
                    .query_row(
                        "SELECT matter_entity_id FROM action_items WHERE id = ?1",
                        params![item],
                        |r| r.get(0),
                    )
                    .unwrap();
                Ok::<_, rusqlite::Error>((filed, linked))
            })
            .unwrap()
            .unwrap();

        rebuild(&k);
        let first = k.store.with_conn(projection_dump);
        rebuild(&k);
        let second = k.store.with_conn(projection_dump);
        assert_eq!(first, second);

        k.store
            .with_conn(|conn| {
                assert_eq!(
                    count(conn, "matters"),
                    2,
                    "filed matter plus the birth matter"
                );
                let birth: (String, String) = conn
                    .query_row(
                        "SELECT name, status FROM matters WHERE entity_id = ?1",
                        params![birth_matter],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(
                    birth,
                    (
                        "Wire instructions for the notary".to_string(),
                        "active".to_string()
                    ),
                    "the birth-matter name came from the earliest subject"
                );
                assert_eq!(entity_type(conn, birth_matter), "matter");
                assert!(birth_matter > filed_matter, "band allocation ascends");
                assert!(filed_matter >= MATTER_ID_BAND_BASE);
                let item_still: (i64, String) = conn
                    .query_row(
                        "SELECT matter_entity_id, status FROM action_items ORDER BY id LIMIT 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(
                    item_still,
                    (birth_matter, "open".to_string()),
                    "the authored item keeps its band-id link across rebuilds"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Growing observations keep old entity ids in place and hand
    /// new addresses ids never used before.
    #[test]
    fn rebuild_after_new_mail_keeps_old_ids_and_gives_fresh_ones() {
        let k = kbh("kb-growing");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        let alice_before = k
            .store
            .with_conn(|conn| entity_id_by_address(conn, "alice@x.test"))
            .unwrap();

        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("zoe@x.test"),
                        date: 200,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);

        k.store
            .with_conn(|conn| {
                let alice_after = entity_id_by_address(conn, "alice@x.test");
                let zoe = entity_id_by_address(conn, "zoe@x.test");
                assert_eq!(alice_after, alice_before, "existing ids never move");
                assert_eq!(zoe, 2, "the new address takes the next fresh id");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Existence never depends on extraction: with zero fact rows the
    /// person still lands — and removing a message's facts cannot
    /// un-person it.
    #[test]
    fn person_exists_without_any_extraction_facts() {
        let k = kbh("kb-no-facts");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        sender_name: Some("Alice Aster"),
                        date: 100,
                        ..Default::default()
                    },
                );
                land_contacts(conn, &[contact_fact("alice@x.test", "Alice Aster")]);
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "facts"), 1);
                let (id, _, _) = person_display(conn, "alice@x.test");
                assert_eq!(entity_type(conn, id), "person");

                conn.execute("DELETE FROM facts", []).unwrap();
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "facts"), 0);
                let (_, display, _) = person_display(conn, "alice@x.test");
                assert_eq!(display, "Alice Aster", "header tier takes over");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The deterministic carve-out: noreply-style addresses seed as
    /// shared_mailbox entities with their own address column, no
    /// person row, and no sightings.
    #[test]
    fn automated_address_seeds_as_shared_mailbox() {
        let k = kbh("kb-shared");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("noreply@news.x.test"),
                        recipients: Some("me@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        let counts = rebuild(&k);
        k.store
            .with_conn(|conn| {
                let id: i64 = conn
                    .query_row(
                        "SELECT entity_id FROM shared_mailboxes WHERE address = 'noreply@news.x.test'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(entity_type(conn, id), "shared_mailbox");
                assert_eq!(count(conn, "persons"), 0);
                let alias_count: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entity_aliases WHERE entity_id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(alias_count, 1, "the address alias still lands");
                let sightings: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM person_sightings WHERE entity_id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(sightings, 0, "sightings are person entities only");
            })
            .unwrap();
        assert_eq!(counts.shared_mailboxes, 1);
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The explicit rebuild stamps the kb derivation version.
    #[test]
    fn rebuild_stamps_kb_derivation_version() {
        let k = kbh("kb-stamp");
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(meta(conn, "derivation.kb").as_deref(), Some("1"));
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(meta(conn, "derivation.kb").as_deref(), Some("1"));
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A stale kb stamp at open wipes the projection and rebuilds it
    /// immediately, recording the kb wipe scope.
    #[test]
    fn stale_kb_stamp_wipes_and_rebuilds_on_open() {
        let k = kbh("kb-stale-stamp");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                set_meta(conn, "derivation.kb", "0");
                reconcile_derivation_versions(conn, 6_000).unwrap();
                assert_eq!(meta(conn, "derivation.kb").as_deref(), Some("1"));
                assert_eq!(meta(conn, "wipe.last_scope").as_deref(), Some("kb"));
                assert!(count(conn, "entities") > 0, "the rebuild repopulated");
                person_display(conn, "alice@x.test");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// An empty projection over a non-empty mirror is unprojected,
    /// not authored emptiness: open heals it by rebuilding.
    #[test]
    fn empty_projection_with_mail_heals_on_open() {
        let k = kbh("kb-heal");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
                conn.execute("DELETE FROM entities", []).unwrap();
            })
            .unwrap();
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "entities"), 0);
                reconcile_derivation_versions(conn, 7_000).unwrap();
                assert!(count(conn, "entities") > 0);
                person_display(conn, "alice@x.test");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Sightings pin roles, directions, and conversation passthrough:
    /// sender→from, to_names membership→to, remaining
    /// recipient tokens→cc, own addresses→out, everything else→in;
    /// NULL conversations stay NULL.
    #[test]
    fn sightings_pin_roles_directions_and_conversation_passthrough() {
        let k = kbh("kb-sightings");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 50,
                        message_id: 500,
                        sender: Some("me@x.test"),
                        recipients: Some("alice@x.test"),
                        to_names: Some(r#"{"alice@x.test":null}"#),
                        date: 400,
                        sent: true,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 51,
                        message_id: 501,
                        sender: Some("alice@x.test"),
                        sender_name: Some("Alice Aster"),
                        recipients: Some("me@x.test dana@x.test"),
                        to_names: Some(r#"{"me@x.test":null}"#),
                        date: 500,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 52,
                        message_id: 502,
                        sender: Some("dana@x.test"),
                        date: 600,
                        conversation: Some(77),
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        let counts = rebuild(&k);
        k.store
            .with_conn(|conn| {
                let sighting = |entity: i64, message: i64, role: &str| {
                    conn.query_row(
                        "SELECT direction, conversation_id, date_unix
                           FROM person_sightings
                          WHERE entity_id = ?1 AND message_id = ?2 AND role = ?3",
                        params![entity, message, role],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, Option<i64>>(1)?,
                                r.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .unwrap()
                };
                let alice = entity_id_by_address(conn, "alice@x.test");
                let dana = entity_id_by_address(conn, "dana@x.test");
                let me = entity_id_by_address(conn, "me@x.test");
                assert_eq!(sighting(alice, 501, "from"), ("in".to_string(), None, 500));
                assert_eq!(
                    sighting(me, 501, "to"),
                    ("out".to_string(), None, 500),
                    "an own address reads to-mail as out"
                );
                assert_eq!(sighting(me, 500, "from"), ("out".to_string(), None, 400));
                assert_eq!(
                    sighting(dana, 501, "cc"),
                    ("in".to_string(), None, 500),
                    "recipients without a to_names key map to cc"
                );
                assert_eq!(
                    sighting(dana, 502, "from"),
                    ("in".to_string(), Some(77), 600)
                );
            })
            .unwrap();
        assert!(counts.sightings >= 5);
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Imported rows project like mirror rows: rfc provenance on the
    /// alias, negative message ids in sightings, and band
    /// conversation ids passing through untouched.
    #[test]
    fn import_rows_seed_with_rfc_provenance_and_negative_message_ids() {
        let k = kbh("kb-import");
        import_mbox_bytes(&k.store, &three_message_mbox(), "kb-import").unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let (entity, rfc): (i64, Option<String>) = conn
                    .query_row(
                        "SELECT entity_id, source_rfc_message_id FROM entity_aliases
                          WHERE kind = 'address' AND value = 'ann@example.test'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(rfc.as_deref(), Some("root@example.test"));
                assert_eq!(entity_type(conn, entity), "person");
                person_display(conn, "bob@example.test");
                assert_eq!(
                    count(conn, "shared_mailboxes"),
                    1,
                    "newsletter@example.test carves out"
                );
                let negative: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM person_sightings WHERE message_id < 0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(negative >= 2, "import sightings keyed by negative ids");
                let band: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM person_sightings
                          WHERE conversation_id >= ?1",
                        params![crate::store::schema::IMPORT_CONVERSATION_BAND_BASE],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert!(band >= 2, "band conversation ids pass through");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The survivorship rule table, one address per tier: user word
    /// beats a corroborated fact, the fact beats header names, header
    /// recency picks its winner (date, then lexicographic), and no
    /// names at all falls back to the bare address.
    #[test]
    fn survivorship_user_beats_signature_beats_header_beats_bare() {
        let k = kbh("kb-survivorship");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("u@x.test"),
                        sender_name: Some("Header Name"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("s@x.test"),
                        sender_name: Some("Header Name"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 12,
                        message_id: 1003,
                        sender: Some("h2@x.test"),
                        sender_name: Some("Zed Name"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 13,
                        message_id: 1004,
                        sender: Some("h2@x.test"),
                        sender_name: Some("Abe Name"),
                        date: 200,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 14,
                        message_id: 1005,
                        sender: Some("h2@x.test"),
                        sender_name: Some("Bee Name"),
                        date: 200,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 15,
                        message_id: 1006,
                        sender: Some("b2@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
                land_contacts(
                    conn,
                    &[
                        contact_fact("u@x.test", "Model Name"),
                        contact_fact("s@x.test", "Signed Name"),
                    ],
                );
                user_name(conn, "u@x.test", "User Name");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    person_display(conn, "u@x.test"),
                    (4, "User Name".to_string(), "user".to_string())
                );
                assert_eq!(
                    person_display(conn, "s@x.test"),
                    (3, "Signed Name".to_string(), "signature".to_string())
                );
                assert_eq!(
                    person_display(conn, "h2@x.test"),
                    (2, "Bee Name".to_string(), "header".to_string()),
                    "latest date wins, equal dates break lexicographically"
                );
                assert_eq!(
                    person_display(conn, "b2@x.test"),
                    (1, "b2@x.test".to_string(), "header".to_string())
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A user merge event folds two persons into the winner: one
    /// entity keeps both aliases and all sightings, the loser id
    /// disappears, and a later address never takes it.
    #[test]
    fn merge_event_folds_two_persons_and_retires_loser_id() {
        let k = kbh("kb-merge");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("audrey1@x.test"),
                        sender_name: Some("Audrey One"),
                        date: 100,
                        conversation: Some(5),
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("audrey2@x.test"),
                        sender_name: Some("Audrey Two"),
                        date: 200,
                        conversation: Some(5),
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                event(conn, "merge", Some(1), Some(2), None, None, "{}");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "persons"), 1);
                assert_eq!(
                    count(conn, "entities"),
                    1,
                    "the loser entity row is gone"
                );
                let winner_aliases: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entity_aliases WHERE entity_id = 1 AND kind = 'address'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(winner_aliases, 2);
                let winner_sightings: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM person_sightings WHERE entity_id = 1",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(winner_sightings, 2, "both messages' sightings moved");

                msg(conn, Msg {
                    rowid: 12,
                    message_id: 1003,
                    sender: Some("zed@x.test"),
                    date: 300,
                    ..Default::default()
                });
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let zed = entity_id_by_address(conn, "zed@x.test");
                assert_ne!(zed, 2, "the retired loser id is never reallocated");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Three addresses and two name variants become one person
    /// through chained merges, display resolved by the survivorship
    /// rule over the merged alias set.
    #[test]
    fn audrey_three_addresses_merge_to_one_person() {
        let k = kbh("kb-audrey");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("a.martin@x.test"),
                        sender_name: Some("Audrey M"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("audrey.home@x.test"),
                        date: 200,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 12,
                        message_id: 1003,
                        sender: Some("audrey@x.test"),
                        date: 300,
                        ..Default::default()
                    },
                );
                land_contacts(
                    conn,
                    &[
                        contact_fact("audrey@x.test", "Audrey Martin"),
                        contact_fact("audrey.home@x.test", "A. Home"),
                    ],
                );
                event(conn, "merge", Some(3), Some(1), None, None, "{}");
                event(conn, "merge", Some(3), Some(2), None, None, "{}");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "persons"), 1);
                assert_eq!(count(conn, "entities"), 1);
                let aliases: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entity_aliases WHERE kind = 'address'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(aliases, 3);
                let (id, display, source) = person_display(conn, "audrey@x.test");
                assert_eq!((id, source), (3, "signature".to_string()));
                assert_eq!(display, "Audrey Martin");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A split resurrects a retired id and moves the listed address
    /// aliases back to it.
    #[test]
    fn split_event_resurrects_old_id_and_moves_aliases() {
        let k = kbh("kb-split");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alpha@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("beta@x.test"),
                        date: 200,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                event(conn, "merge", Some(1), Some(2), None, None, "{}");
                event(
                    conn,
                    "split",
                    Some(1),
                    None,
                    None,
                    None,
                    r#"{"resurrect_entity_id":2,"addresses":["beta@x.test"]}"#,
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "persons"), 2);
                let non_org: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entities WHERE type != 'organization'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(non_org, 2, "the split entity and its winner, orgs aside");
                assert_eq!(entity_type(conn, 2), "person");
                assert_eq!(entity_id_by_address(conn, "beta@x.test"), 2);
                assert_eq!(entity_id_by_address(conn, "alpha@x.test"), 1);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// An unlink event drops the listed address alias; the person
    /// survives with recomputed display.
    #[test]
    fn unlink_event_drops_address_alias() {
        let k = kbh("kb-unlink");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("gamma@x.test"),
                        sender_name: Some("Gamma Ray"),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                event(
                    conn,
                    "unlink",
                    Some(1),
                    None,
                    None,
                    None,
                    r#"{"addresses":["gamma@x.test"]}"#,
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let aliases: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entity_aliases WHERE entity_id = 1",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(aliases, 0);
                let (display, _): (String, String) = conn
                    .query_row(
                        "SELECT display_name, display_source FROM persons WHERE entity_id = 1",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(display, "", "no addresses left to fall back to");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// An override event pins the display name as a user tier: a
    /// confidence-'user' name alias and display_source 'user'.
    #[test]
    fn override_event_sets_user_display_and_alias() {
        let k = kbh("kb-override");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("om@x.test"),
                        sender_name: Some("Old Name"),
                        date: 100,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                event(
                    conn,
                    "override",
                    Some(1),
                    None,
                    None,
                    None,
                    r#"{"display_name":"Omi"}"#,
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let (_, display, source) = person_display(conn, "om@x.test");
                assert_eq!((display.as_str(), source.as_str()), ("Omi", "user"));
                let (rule, confidence): (String, String) = conn
                    .query_row(
                        "SELECT rule, confidence FROM entity_aliases
                          WHERE kind = 'name' AND value = 'Omi'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(
                    (rule.as_str(), confidence.as_str()),
                    ("user_override", "user")
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Matter file/unfile replay onto matter_members with user
    /// provenance; unfile removes exactly the named member.
    #[test]
    fn matter_file_and_unfile_replay_onto_matter_members() {
        let k = kbh("kb-matter-members");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("who@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
                event(conn, "matter_file", None, None, Some(5), Some(42), "{}");
                event(conn, "matter_file", None, None, Some(5), Some(43), "{}");
                event(conn, "matter_unfile", None, None, Some(5), Some(43), "{}");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let rows: Vec<(i64, String)> = {
                    let mut stmt = conn
                        .prepare(
                            "SELECT conversation_id, provenance FROM matter_members
                              WHERE matter_entity_id = 5 ORDER BY conversation_id",
                        )
                        .unwrap();
                    let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
                    mapped.collect::<Result<Vec<_>, _>>().unwrap()
                };
                assert_eq!(rows, vec![(42, "user".to_string())]);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A retire event removes every projection row of its entity.
    #[test]
    fn retire_event_removes_every_projection_row_of_the_entity() {
        let k = kbh("kb-retire");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("rho@x.test"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("keep@x.test"),
                        date: 200,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                // Lexicographic allocation: keep@x.test precedes rho@x.test.
                event(conn, "retire", None, Some(2), None, None, "{}");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                for table in ["entities", "persons", "entity_aliases", "person_sightings"] {
                    let left: i64 = conn
                        .query_row(
                            &format!("SELECT COUNT(*) FROM {table} WHERE entity_id = 2"),
                            [],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert_eq!(left, 0, "{table} row for the retired entity is gone");
                }
                assert_eq!(count(conn, "persons"), 1, "the other person stays");
                assert_eq!(
                    count(conn, "entity_events"),
                    1,
                    "the ledger is authored and survives"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A pre-populated mirror projects on the first open: no stale
    /// gap between mail landing and the projection catching up.
    #[test]
    fn preexisting_mail_projects_on_first_open() {
        let dir = scratch("kb-first-open");
        let db = dir.join("anymatter.db");
        let writer = schema::open(&db).unwrap();
        writer
            .execute(
                "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
                 VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox')",
                [],
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender, date_sent)
                 VALUES (10, 1, 1001, 'alice@x.test', 100)",
                [],
            )
            .unwrap();
        drop(writer);

        let store = Store::new(db);
        store.ensure_open(2_000).unwrap();
        store
            .with_conn(|conn| {
                person_display(conn, "alice@x.test");
            })
            .unwrap();
        drop(store);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
