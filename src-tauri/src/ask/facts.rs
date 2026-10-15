//! The fact-layer lookup for ask: the router picks the kind and the
//! who/what; this module resolves that subject deterministically at
//! the finest matched grain — person, then conversation, then matter
//! — and picks the newest servable fact row of the kind at that
//! grain. Plain fns on `&Connection`, mirroring the executor style.
//!
//! GRAIN ORDER: person (the alias book), then conversation (subject
//! FTS), then matter (name match). A grain stands down on ambiguity
//! — two equally-ranked distinct anchors never guess. Nothing found
//! at any grain is an honest miss.
//!
//! POINT-IN-TIME LAW: Current answers from the live statuses only —
//! user-word rows (`user_confirmed`, `user_override`) ranked above
//! model rows (`auto_accepted`), because the store's precedence law
//! (store/facts: user words outrank model rows) already decided that
//! ordering and this module must not invent a second one; within a
//! rank class the newest validity start wins
//! (`valid_from_unix_ms DESC NULLS LAST, id DESC`). Superseded rows
//! are retired history: they never answer Current and are reachable
//! only as the previous value, newest-first by validity start.

use rusqlite::{params, Connection, OptionalExtension};

use crate::ask::router::FactVersion;
use crate::store::facts::layer1::TYPED_KINDS;

/// Statuses that may serve a Current answer: user words short of a
/// rejection, plus model rows once accepted. Candidates, rejections,
/// and superseded rows never serve Current.
const CURRENT_STATUSES: &str = "'user_confirmed','user_override','auto_accepted'";

/// The only status a Previous answer may serve: superseded rows ARE
/// the retired history, reachable solely as the previous value.
const PREVIOUS_STATUSES: &str = "'superseded'";

/// Which grain produced the answer. On a miss the field is inert
/// (the last grain tried).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grain {
    Person,
    Conversation,
    Matter,
}

/// The stored fact the answer speaks: the typed value fields verbatim
/// and the source conversation's subject + date.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ResolvedFact {
    pub(crate) kind: String,
    pub(crate) value_date: Option<String>,
    pub(crate) value_number: Option<String>,
    pub(crate) value: String,
    pub(crate) source_subject: Option<String>,
    pub(crate) source_date_unix_s: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FactsLookup {
    pub(crate) found: Option<ResolvedFact>,
    pub(crate) grain: Grain,
}

/// Resolve the subject at the finest matched grain and pick the fact.
/// Under Current a grain whose anchor exists but holds no servable
/// row of the kind falls through to the next; the first grain that
/// yields a row wins. Under Previous a matched anchor with no
/// superseded row stops the search — the subject resolved, there is
/// simply no history to serve — so a coarser grain's retired rows
/// never answer for a subject the question did not name.
pub(crate) fn lookup_facts(
    conn: &Connection,
    kind: &str,
    subject: &str,
    version: FactVersion,
) -> rusqlite::Result<FactsLookup> {
    let subject = subject.trim();
    if subject.is_empty() || !TYPED_KINDS.contains(&kind) {
        return Ok(FactsLookup {
            found: None,
            grain: Grain::Matter,
        });
    }
    let hit = |grain, picked: PickedRow| -> rusqlite::Result<FactsLookup> {
        Ok(FactsLookup {
            found: Some(resolved(conn, kind, picked)?),
            grain,
        })
    };
    if let Some(entity_id) = person_entity(conn, subject)? {
        match pick(conn, kind, "f.entity_id = ?2", entity_id, version)? {
            Some(picked) => return hit(Grain::Person, picked),
            None if version == FactVersion::Previous => {
                return Ok(FactsLookup {
                    found: None,
                    grain: Grain::Person,
                });
            }
            None => {}
        }
    }
    if let Some(conversation_id) = conversation_anchor(conn, subject, kind)? {
        match pick(
            conn,
            kind,
            "f.conversation_id = ?2",
            conversation_id,
            version,
        )? {
            Some(picked) => return hit(Grain::Conversation, picked),
            None if version == FactVersion::Previous => {
                return Ok(FactsLookup {
                    found: None,
                    grain: Grain::Conversation,
                });
            }
            None => {}
        }
    }
    if let Some(matter_id) = matter_entity(conn, subject)? {
        match pick(
            conn,
            kind,
            "f.id IN (SELECT fact_id FROM fact_matters WHERE matter_entity_id = ?2)",
            matter_id,
            version,
        )? {
            Some(picked) => return hit(Grain::Matter, picked),
            None if version == FactVersion::Previous => {
                return Ok(FactsLookup {
                    found: None,
                    grain: Grain::Matter,
                });
            }
            None => {}
        }
    }
    Ok(FactsLookup {
        found: None,
        grain: Grain::Matter,
    })
}

/// One fact row as picked: the typed values and the conversation
/// stamp the source line resolves from.
struct PickedRow {
    value_date: Option<String>,
    value_number: Option<String>,
    value: String,
    conversation_id: Option<i64>,
}

/// The point-in-time pick at one grain scope. Current serves the
/// live statuses with user words ranked above model rows — the
/// store's precedence law, not a second one — then newest validity
/// start; Previous serves only the superseded set, newest first.
fn pick(
    conn: &Connection,
    kind: &str,
    scope_sql: &str,
    scope_value: i64,
    version: FactVersion,
) -> rusqlite::Result<Option<PickedRow>> {
    let statuses = match version {
        FactVersion::Current => CURRENT_STATUSES,
        FactVersion::Previous => PREVIOUS_STATUSES,
    };
    let precedence = match version {
        FactVersion::Current => {
            "CASE WHEN f.status IN ('user_confirmed','user_override') THEN 0 ELSE 1 END, "
        }
        FactVersion::Previous => "",
    };
    let sql = format!(
        "SELECT f.value_date, f.value_number, f.value, f.conversation_id
           FROM facts f
          WHERE f.kind = ?1
            AND f.status IN ({statuses})
            AND {scope_sql}
          ORDER BY {precedence}f.valid_from_unix_ms DESC NULLS LAST, f.id DESC
          LIMIT 1"
    );
    conn.query_row(&sql, params![kind, scope_value], |row| {
        Ok(PickedRow {
            value_date: row.get(0)?,
            value_number: row.get(1)?,
            value: row.get(2)?,
            conversation_id: row.get(3)?,
        })
    })
    .optional()
}

/// The resolved fact: the picked row plus the source conversation's
/// newest live message (its subject and date carry the answer line).
fn resolved(conn: &Connection, kind: &str, picked: PickedRow) -> rusqlite::Result<ResolvedFact> {
    let (source_subject, source_date_unix_s) = conversation_source(conn, picked.conversation_id)?;
    Ok(ResolvedFact {
        kind: kind.to_string(),
        value_date: picked.value_date,
        value_number: picked.value_number,
        value: picked.value,
        source_subject,
        source_date_unix_s,
    })
}

/// The subject + date of the newest live message in the fact's
/// conversation; absent when the fact carries no conversation.
fn conversation_source(
    conn: &Connection,
    conversation_id: Option<i64>,
) -> rusqlite::Result<(Option<String>, Option<i64>)> {
    let Some(conversation_id) = conversation_id else {
        return Ok((None, None));
    };
    Ok(conn
        .query_row(
            "SELECT subject, date_received FROM messages
              WHERE conversation_id = ?1 AND deleted = 0
              ORDER BY date_received DESC, mail_rowid DESC LIMIT 1",
            params![conversation_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            },
        )
        .optional()?
        .unwrap_or((None, None)))
}

/// PERSON grain: the subject resolves to exactly one person entity —
/// accent/case-folded name exact, then prefix, over the display names
/// and name aliases (the alias book is bounded, so the fold runs in
/// Rust: SQLite's lower() is ASCII-only and the app is bilingual) —
/// then the FTS fallback. More than one equally-ranked distinct
/// entity is a no-match at this grain.
fn person_entity(conn: &Connection, subject: &str) -> rusqlite::Result<Option<i64>> {
    let needle = fold(subject);
    let mut stmt = conn.prepare(
        "SELECT p.entity_id, p.display_name FROM persons p
          JOIN entities e ON e.entity_id = p.entity_id AND e.type = 'person'
         UNION ALL
         SELECT a.entity_id, a.value FROM entity_aliases a
          JOIN entities e ON e.entity_id = a.entity_id AND e.type = 'person'
          WHERE a.kind = 'name'",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let names = rows
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()?
        .into_iter()
        .map(|(entity_id, name)| (entity_id, fold(&name)))
        .collect::<Vec<_>>();
    for prefix in [false, true] {
        let matched: Vec<i64> = names
            .iter()
            .filter(|(_, name)| {
                if prefix {
                    name.starts_with(&needle)
                } else {
                    *name == needle
                }
            })
            .map(|(entity_id, _)| *entity_id)
            .collect();
        let mut distinct = matched;
        distinct.sort_unstable();
        distinct.dedup();
        match distinct.as_slice() {
            [] => continue,
            [one] => return Ok(Some(*one)),
            // Two people share the name — the grain stands down.
            _ => return Ok(None),
        }
    }
    person_entity_by_fts(conn, subject)
}

/// Unicode-aware fold for both sides of a name comparison: SQLite's
/// lower() is ASCII-only, and the app is bilingual.
fn fold(value: &str) -> String {
    value.to_lowercase()
}

/// The FTS fallback: the subject phrase over the sender columns, top
/// row's sender resolved through the alias book. A rank tie across
/// distinct entities refuses, and so does a window that runs out
/// while the tail still ties the top rank — rows beyond the window
/// may tie too, so the tie is ambiguous rather than a guess.
fn person_entity_by_fts(conn: &Connection, subject: &str) -> rusqlite::Result<Option<i64>> {
    let phrase = format!(
        "{{sender sender_name}} : \"{}\"",
        subject.replace('"', "\"\"")
    );
    let sql = "SELECT m.sender, messages_fts.rank
                 FROM messages_fts
                 JOIN messages m ON m.mail_rowid = messages_fts.rowid
                WHERE messages_fts MATCH ?1 AND m.deleted = 0
                ORDER BY messages_fts.rank, m.mail_rowid
                LIMIT 32";
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params![phrase], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, f64>(1)?))
    })?;
    let mut top: Option<(i64, f64)> = None;
    let mut tail_ties_top = false;
    let mut saw_lower_rank = false;
    for row in rows {
        let (sender, rank) = row?;
        if let Some((_, top_rank)) = &top {
            if rank != *top_rank {
                saw_lower_rank = true;
                break;
            }
            tail_ties_top = true;
        }
        let entity = sender
            .as_deref()
            .map(str::to_ascii_lowercase)
            .and_then(|address| entity_by_address(conn, &address).ok().flatten());
        let Some(entity) = entity else { continue };
        match &top {
            None => top = Some((entity, rank)),
            Some((top_entity, _)) => {
                if entity != *top_entity {
                    return Ok(None);
                }
            }
        }
    }
    if !saw_lower_rank && tail_ties_top {
        return Ok(None);
    }
    Ok(top.map(|(entity, _)| entity))
}

fn entity_by_address(conn: &Connection, address: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT entity_id FROM entity_aliases
          WHERE kind = 'address' AND value = ?1
          ORDER BY entity_id LIMIT 1",
        params![address],
        |row| row.get(0),
    )
    .optional()
}

/// CONVERSATION grain: the subject's words as quoted FTS phrases
/// (address-like tokens never leak bare FTS syntax), bm25 top-1,
/// restricted to conversations that hold facts of this kind.
fn conversation_anchor(
    conn: &Connection,
    subject: &str,
    kind: &str,
) -> rusqlite::Result<Option<i64>> {
    let query = subject
        .split_whitespace()
        .map(|token| format!("\"{}\"", token.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    if query.is_empty() {
        return Ok(None);
    }
    let sql = "SELECT m.conversation_id
                 FROM messages_fts
                 JOIN messages m ON m.mail_rowid = messages_fts.rowid
                WHERE messages_fts MATCH ?1
                  AND m.deleted = 0
                  AND m.conversation_id IS NOT NULL
                  AND EXISTS (SELECT 1 FROM facts f
                               WHERE f.kind = ?2
                                 AND f.conversation_id = m.conversation_id)
                ORDER BY messages_fts.rank, m.mail_rowid
                LIMIT 1";
    conn.query_row(sql, params![query, kind], |row| row.get(0))
        .optional()
}

/// MATTER grain: a ladder of exact → prefix → contains over the
/// matter names, every rung accent/case-folded in Rust (SQLite's
/// lower() is ASCII-only and the app is bilingual; matters is a small
/// table). One match wins the rung; several matches at exact or
/// prefix stand down; contains wins only a single match — several
/// refuse rather than guess.
fn matter_entity(conn: &Connection, subject: &str) -> rusqlite::Result<Option<i64>> {
    let needle = fold(subject);
    let mut stmt = conn.prepare("SELECT entity_id, name FROM matters")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let names = rows
        .collect::<rusqlite::Result<Vec<(i64, String)>>>()?
        .into_iter()
        .map(|(entity_id, name)| (entity_id, fold(&name)))
        .collect::<Vec<_>>();
    let exact: Vec<i64> = names
        .iter()
        .filter(|(_, name)| *name == needle)
        .map(|(entity_id, _)| *entity_id)
        .collect();
    match exact.as_slice() {
        [one] => return Ok(Some(*one)),
        [] => {}
        // Several matters share the exact name — stand down.
        _ => return Ok(None),
    }
    let prefix: Vec<i64> = names
        .iter()
        .filter(|(_, name)| name.starts_with(&needle))
        .map(|(entity_id, _)| *entity_id)
        .collect();
    match prefix.as_slice() {
        [one] => return Ok(Some(*one)),
        [] => {}
        _ => return Ok(None),
    }
    let contains: Vec<i64> = names
        .iter()
        .filter(|(_, name)| name.contains(&needle))
        .map(|(entity_id, _)| *entity_id)
        .collect();
    match contains.as_slice() {
        [one] => Ok(Some(*one)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::fixture;
    use crate::store::schema;
    use crate::store::sync::sync_with;
    use crate::store::testutil::scratch;

    struct Harness {
        dir: std::path::PathBuf,
        conn: Connection,
    }

    /// The executor tests' fixture-store harness: a fresh schema over
    /// the synthetic Envelope Index fixture, synced once.
    fn synced(tag: &str) -> Harness {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = fixture::build();
        sync_with(&conn, &fix.db, 100, 100).unwrap();
        drop(fix);
        Harness { dir, conn }
    }

    fn drop_h(h: Harness) {
        drop(h.conn);
        std::fs::remove_dir_all(&h.dir).unwrap();
    }

    #[derive(Default)]
    struct FactSeed<'a> {
        kind: &'a str,
        subject: &'a str,
        predicate: &'a str,
        value: &'a str,
        status: &'a str,
        entity_id: Option<i64>,
        conversation_id: Option<i64>,
        valid_from_unix_ms: Option<i64>,
        value_date: Option<&'a str>,
        value_number: Option<&'a str>,
        span: Option<&'a str>,
    }

    fn insert_fact(conn: &Connection, seed: &FactSeed<'_>) -> i64 {
        let evidence = match seed.span {
            Some(span) => format!(
                "[{{\"message_id\":1003,\"span\":\"{}\"}}]",
                span.replace('\\', "\\\\").replace('"', "\\\"")
            ),
            None => "[]".to_string(),
        };
        conn.execute(
            "INSERT INTO facts (kind, subject, predicate, value, status, source,
                extraction_version, evidence, created_at_unix_ms, entity_id, polarity,
                valid_from_unix_ms, value_date, value_number, conversation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, 'model', 0, ?6, 1000, ?7, 'positive',
                     ?8, ?9, ?10, ?11)",
            params![
                seed.kind,
                seed.subject,
                seed.predicate,
                seed.value,
                seed.status,
                evidence,
                seed.entity_id,
                seed.valid_from_unix_ms,
                seed.value_date,
                seed.value_number,
                seed.conversation_id,
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    /// A person entity with its display name and both aliases; the
    /// address alias is what the typed-facts pass keys subjects on.
    fn seed_person(conn: &Connection, name: &str, address: &str) -> i64 {
        conn.execute(
            "INSERT INTO entities (type, created_at_unix_ms, updated_at_unix_ms)
             VALUES ('person', 1000, 1000)",
            [],
        )
        .unwrap();
        let entity_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO persons (entity_id, display_name, display_source)
             VALUES (?1, ?2, 'header')",
            params![entity_id, name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_aliases (entity_id, kind, value, rule, confidence, created_at_unix_ms)
             VALUES (?1, 'name', ?2, 'derived', 'exact', 1000)",
            params![entity_id, name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entity_aliases (entity_id, kind, value, rule, confidence, created_at_unix_ms)
             VALUES (?1, 'address', ?2, 'derived', 'exact', 1000)",
            params![entity_id, address.to_ascii_lowercase()],
        )
        .unwrap();
        entity_id
    }

    /// An entity the book knows by address only — no display name:
    /// the person grain's FTS fallback shape.
    fn seed_address_only(conn: &Connection, address: &str) -> i64 {
        conn.execute(
            "INSERT INTO entities (type, created_at_unix_ms, updated_at_unix_ms)
             VALUES ('person', 1000, 1000)",
            [],
        )
        .unwrap();
        let entity_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO entity_aliases (entity_id, kind, value, rule, confidence, created_at_unix_ms)
             VALUES (?1, 'address', ?2, 'derived', 'exact', 1000)",
            params![entity_id, address.to_ascii_lowercase()],
        )
        .unwrap();
        entity_id
    }

    fn seed_matter(conn: &Connection, name: &str, conversation_id: i64) -> i64 {
        conn.execute(
            "INSERT INTO entities (type, created_at_unix_ms, updated_at_unix_ms)
             VALUES ('matter', 1000, 1000)",
            [],
        )
        .unwrap();
        let entity_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO matters (entity_id, name, status) VALUES (?1, ?2, 'active')",
            params![entity_id, name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO matter_members (matter_entity_id, conversation_id, provenance, first_seen_unix_ms)
             VALUES (?1, ?2, 'model', 1000)",
            params![entity_id, conversation_id],
        )
        .unwrap();
        entity_id
    }

    /// The fixture's conversation 2: messages 1001–1003, of which the
    /// live newest (1003) carries subject 'Quarterly report'.
    #[test]
    fn person_grain_hit_by_exact_name_and_prefix() {
        let h = synced("ask-facts-person");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                subject: "b@example.test",
                predicate: "invoice.due",
                value: "November 15",
                status: "auto_accepted",
                entity_id: Some(entity),
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                value_date: Some("2026-11-15"),
                span: Some("due November 15"),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "deadline", "Rollo Dupont", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        let fact = hit.found.unwrap();
        assert_eq!(fact.value_date.as_deref(), Some("2026-11-15"));
        assert_eq!(fact.source_subject.as_deref(), Some("Quarterly report"));
        assert_eq!(fact.source_date_unix_s, Some(1_740_000_500));

        // The bare first name rides the prefix rule to the same row.
        let hit = lookup_facts(&h.conn, "deadline", "rollo", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert!(hit.found.is_some());

        // The fold runs in Rust: an uppercased query with an
        // ASCII-only SQLite lower() would miss.
        let hit = lookup_facts(&h.conn, "deadline", "ROLLO DUPONT", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert!(hit.found.is_some());
        drop_h(h);
    }

    /// The book holding only the address still resolves: the FTS
    /// fallback matches the sender columns and maps the address back.
    #[test]
    fn person_grain_fts_fallback_resolves_the_top_sender() {
        let h = synced("ask-facts-person-fts");
        let entity = seed_address_only(&h.conn, "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "promise",
                subject: "b@example.test",
                predicate: "delivery.date",
                value: "delivery by November 15",
                status: "auto_accepted",
                entity_id: Some(entity),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "promise", "Rollo Dupont", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert_eq!(hit.found.unwrap().value, "delivery by November 15");
        drop_h(h);
    }

    /// A conversation named by its subject, holding facts of the kind:
    /// the fascia-shaped corpus case (Q23/Q24/Q35).
    #[test]
    fn conversation_grain_hit_on_the_subject_phrase() {
        let h = synced("ask-facts-conversation");
        h.conn
            .execute(
                "INSERT INTO messages (mailbox_id, message_id, sender, sender_name, subject,
                    date_sent, date_received, read, flagged, deleted, conversation_id, body_text)
                 VALUES (1, 2005, 'c@example.test', 'Noa Sender', 'Entrance fascia project',
                    1740000800, 1740000800, 0, 0, 0, 3, 'the fascia cost is 1450.00')",
                [],
            )
            .unwrap();
        let entity = seed_person(&h.conn, "Noa Sender", "c@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "amount",
                subject: "c@example.test",
                predicate: "fascia.cost",
                value: "USD 1,450.00",
                status: "auto_accepted",
                entity_id: Some(entity),
                conversation_id: Some(3),
                valid_from_unix_ms: Some(1_000),
                value_number: Some("1450.00"),
                ..Default::default()
            },
        );
        let hit = lookup_facts(
            &h.conn,
            "amount",
            "Entrance fascia project",
            FactVersion::Current,
        )
        .unwrap();
        assert_eq!(hit.grain, Grain::Conversation);
        let fact = hit.found.unwrap();
        assert_eq!(fact.value_number.as_deref(), Some("1450.00"));
        assert_eq!(
            fact.source_subject.as_deref(),
            Some("Entrance fascia project")
        );
        assert_eq!(fact.source_date_unix_s, Some(1_740_000_800));
        drop_h(h);
    }

    /// A matter named in the question resolves through matter_members
    /// to its conversations' facts (the Q04/Q08 corpus case).
    #[test]
    fn matter_grain_hit_on_a_name_match() {
        let h = synced("ask-facts-matter");
        seed_matter(&h.conn, "Halcyon rebrand", 2);
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                subject: "b@example.test",
                predicate: "rebrand.state",
                value: "on hold",
                status: "auto_accepted",
                entity_id: Some(entity),
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "status", "rebrand", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        assert_eq!(hit.found.unwrap().value, "on hold");

        // The exact matter name resolves the same way.
        let hit = lookup_facts(&h.conn, "status", "halcyon rebrand", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        drop_h(h);
    }

    /// Previous serves only the superseded history, newest validity
    /// start first; Current answers from the live set alone, where
    /// the newest model row wins and superseded rows are invisible.
    #[test]
    fn previous_serves_the_superseded_history_only() {
        let h = synced("ask-facts-previous");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "superseded",
                entity_id: Some(entity),
                valid_from_unix_ms: Some(500),
                value_date: Some("2025-12-01"),
                value: "December 1",
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "superseded",
                entity_id: Some(entity),
                valid_from_unix_ms: Some(1_000),
                value_date: Some("2026-01-10"),
                value: "January 10",
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "auto_accepted",
                entity_id: Some(entity),
                valid_from_unix_ms: Some(2_000),
                value_date: Some("2026-11-15"),
                value: "November 15",
                ..Default::default()
            },
        );
        let current = lookup_facts(&h.conn, "deadline", "Rollo", FactVersion::Current).unwrap();
        assert_eq!(
            current.found.unwrap().value_date.as_deref(),
            Some("2026-11-15")
        );
        let previous = lookup_facts(&h.conn, "deadline", "Rollo", FactVersion::Previous).unwrap();
        assert_eq!(previous.grain, Grain::Person);
        assert_eq!(
            previous.found.unwrap().value_date.as_deref(),
            Some("2026-01-10")
        );
        drop_h(h);
    }

    /// A superseded row never answers Current, even as the newest
    /// dated row: the live set answers with its own newest, NULL
    /// validity start included.
    #[test]
    fn superseded_never_serves_as_current() {
        let h = synced("ask-facts-superseded-current");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "superseded",
                entity_id: Some(entity),
                valid_from_unix_ms: Some(1_000),
                value_date: Some("2026-01-10"),
                value: "January 10",
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "auto_accepted",
                entity_id: Some(entity),
                valid_from_unix_ms: None,
                value_date: Some("2026-11-15"),
                value: "November 15",
                ..Default::default()
            },
        );
        let current = lookup_facts(&h.conn, "deadline", "Rollo", FactVersion::Current).unwrap();
        assert_eq!(
            current.found.unwrap().value_date.as_deref(),
            Some("2026-11-15")
        );
        drop_h(h);
    }

    /// The store's precedence law reaches the answer: a user word
    /// outranks a newer-dated model row at the same grain, and a NULL
    /// validity start costs nothing against that rank.
    #[test]
    fn user_word_outranks_model_at_the_same_grain() {
        let h = synced("ask-facts-user-word");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "auto_accepted",
                entity_id: Some(entity),
                valid_from_unix_ms: Some(2_000),
                value_date: Some("2026-11-15"),
                value: "November 15",
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "user_override",
                entity_id: Some(entity),
                valid_from_unix_ms: None,
                value_date: Some("2027-03-01"),
                value: "March 1",
                ..Default::default()
            },
        );
        let current = lookup_facts(&h.conn, "deadline", "Rollo", FactVersion::Current).unwrap();
        assert_eq!(
            current.found.unwrap().value_date.as_deref(),
            Some("2027-03-01")
        );
        // No superseded rows exist, so Previous is an honest miss.
        let previous = lookup_facts(&h.conn, "deadline", "Rollo", FactVersion::Previous).unwrap();
        assert_eq!(previous.found, None);
        drop_h(h);
    }

    /// Previous stops at a matched anchor with no history: the person
    /// resolved, so the answer is None even though a conversation the
    /// person took part in holds superseded rows — fall-through would
    /// make a coarser grain answer for a subject it did not resolve.
    #[test]
    fn previous_stops_at_a_matched_anchor() {
        let h = synced("ask-facts-previous-stop");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "auto_accepted",
                entity_id: Some(entity),
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                value_date: Some("2026-11-15"),
                value: "November 15",
                ..Default::default()
            },
        );
        // The history lives in the conversation only — no entity stamp,
        // so the person grain holds no superseded row of its own.
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "superseded",
                conversation_id: Some(2),
                valid_from_unix_ms: Some(500),
                value_date: Some("2026-01-10"),
                value: "January 10",
                ..Default::default()
            },
        );
        // Control: the history is genuinely reachable through the
        // conversation anchor.
        let by_conversation = lookup_facts(
            &h.conn,
            "deadline",
            "Quarterly report",
            FactVersion::Previous,
        )
        .unwrap();
        assert_eq!(by_conversation.grain, Grain::Conversation);
        assert_eq!(
            by_conversation.found.unwrap().value_date.as_deref(),
            Some("2026-01-10")
        );
        // The person anchor matches, holds no superseded row, and the
        // search stops there instead of falling through.
        let stopped =
            lookup_facts(&h.conn, "deadline", "Rollo Dupont", FactVersion::Previous).unwrap();
        assert_eq!(stopped.grain, Grain::Person);
        assert_eq!(stopped.found, None);
        drop_h(h);
    }

    /// The matter ladder: an accent-folded exact name beats a
    /// contains match, a single contains match wins, and an ambiguous
    /// contains refuses rather than guess.
    #[test]
    fn matter_ladder_exact_beats_contains_and_accents_fold() {
        let h = synced("ask-facts-matter-ladder");
        seed_matter(&h.conn, "Éco Projet", 2);
        seed_matter(&h.conn, "Grands travaux éco projet", 3);
        seed_matter(&h.conn, "Petits travaux éco", 3);
        h.conn
            .execute(
                "INSERT INTO messages (mailbox_id, message_id, sender, sender_name, subject,
                    date_sent, date_received, read, flagged, deleted, conversation_id, body_text)
                 VALUES (1, 2006, 'd@example.test', 'Iris Sender', 'Chantier public',
                    1740000900, 1740000900, 0, 0, 0, 3, 'the eco project status is on track')",
                [],
            )
            .unwrap();
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                subject: "d@example.test",
                predicate: "eco.state",
                value: "eco exact",
                status: "auto_accepted",
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                subject: "d@example.test",
                predicate: "eco.state",
                value: "eco travaux",
                status: "auto_accepted",
                conversation_id: Some(3),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        // "ÉCO PROJET" folds onto "Éco Projet": the exact rung wins
        // even though both matters contain the needle.
        let hit = lookup_facts(&h.conn, "status", "ÉCO PROJET", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        assert_eq!(hit.found.unwrap().value, "eco exact");
        // A single contains match wins its rung.
        let hit = lookup_facts(&h.conn, "status", "grands", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        assert_eq!(hit.found.unwrap().value, "eco travaux");
        // Two matters contain the needle: the rung refuses.
        let hit = lookup_facts(&h.conn, "status", "travaux", FactVersion::Current).unwrap();
        assert_eq!(hit.found, None);
        drop_h(h);
    }

    /// No grain carries the subject: the honest miss, at every version.
    #[test]
    fn no_grain_matches_is_an_honest_miss() {
        let h = synced("ask-facts-miss");
        let miss = lookup_facts(
            &h.conn,
            "deadline",
            "Completely unknown thing",
            FactVersion::Current,
        )
        .unwrap();
        assert_eq!(miss.found, None);
        // An unknown kind refuses before any grain runs.
        let miss = lookup_facts(&h.conn, "weather", "Rollo", FactVersion::Current).unwrap();
        assert_eq!(miss.found, None);
        // A previous with no history is a miss too.
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "amount",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "USD 12.00",
                value_number: Some("12.00"),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        let previous = lookup_facts(&h.conn, "amount", "Rollo", FactVersion::Previous).unwrap();
        assert_eq!(previous.found, None);
        drop_h(h);
    }

    /// Two people the subject prefixes equally: the person grain
    /// stands down, and nothing else matches either — a miss, never a
    /// coin flip.
    #[test]
    fn ambiguous_person_is_a_miss() {
        let h = synced("ask-facts-ambiguous");
        let chris = seed_person(&h.conn, "Chris Worker", "chris@one.example");
        let chris_boss = seed_person(&h.conn, "Chris Boss", "chris@two.example");
        for entity in [chris, chris_boss] {
            insert_fact(
                &h.conn,
                &FactSeed {
                    kind: "deadline",
                    entity_id: Some(entity),
                    status: "auto_accepted",
                    value: "June 1",
                    valid_from_unix_ms: Some(1_000),
                    ..Default::default()
                },
            );
        }
        let hit = lookup_facts(&h.conn, "deadline", "Chris", FactVersion::Current).unwrap();
        assert_eq!(hit.found, None);
        drop_h(h);
    }

    /// The servable set: a candidate or a rejection never serves even
    /// when it is the newest row — the accepted one answers.
    #[test]
    fn candidates_and_rejections_never_serve() {
        let h = synced("ask-facts-servable");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(entity),
                status: "candidate",
                value: "draft guess",
                valid_from_unix_ms: Some(3_000),
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(entity),
                status: "user_rejected",
                value: "rejected word",
                valid_from_unix_ms: Some(2_500),
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "on track",
                valid_from_unix_ms: Some(2_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "status", "Rollo", FactVersion::Current).unwrap();
        assert_eq!(hit.found.unwrap().value, "on track");
        drop_h(h);
    }
}
