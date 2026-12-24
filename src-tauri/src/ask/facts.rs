//! The fact-layer lookup for ask: the router picks the kind and the
//! who/what; this module resolves that subject deterministically at
//! the finest matched grain — who, then conversation, then matter
//! — and picks the newest servable fact row of the kind at that
//! grain. Plain fns on `&Connection`, mirroring the executor style.
//!
//! GRAIN ORDER: who (people and organizations — the person book's
//! display names and name aliases beside the organization book's
//! display names), then conversation (subject FTS), then matter
//! (name match). A grain stands down on ambiguity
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
use unicode_normalization::UnicodeNormalization;

use crate::ask::router::FactVersion;
use crate::store::facts::layer1::TYPED_KINDS;

/// Statuses that speak with the user's own word. The Current servable
/// set and the precedence CASE in `pick` both build from this list, so
/// a status added here is a user word in both places — editing the set
/// alone would silently rank the new status as a model row.
const USER_WORD_STATUSES: &[&str] = &["user_confirmed", "user_override"];
/// The model-row class Current serves below the user words.
const MODEL_STATUSES: &[&str] = &["auto_accepted"];

/// The only status a Previous answer may serve: superseded rows ARE
/// the retired history, reachable solely as the previous value.
const PREVIOUS_STATUSES: &str = "'superseded'";

fn sql_status_list(statuses: &[&str]) -> String {
    statuses
        .iter()
        .map(|status| format!("'{status}'"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Which grain produced the answer. On a miss the field is inert
/// (the last grain tried).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grain {
    /// The who grain: a person or an organization entity resolved
    /// the subject.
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
    /// The matched grain also holds a `user_rejected` row of the kind
    /// newer than the served one. Rejections never serve, but the
    /// answer's note says a newer value was dismissed.
    pub(crate) newer_rejected: bool,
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
            newer_rejected: false,
        });
    }
    let hit = |grain,
               scope_sql: &'static str,
               scope_value: i64,
               picked: PickedRow|
     -> rusqlite::Result<FactsLookup> {
        let newer_rejected = newer_rejected_at(conn, kind, scope_sql, scope_value, &picked)?;
        Ok(FactsLookup {
            found: Some(resolved(conn, kind, picked)?),
            grain,
            newer_rejected,
        })
    };
    let miss = |grain| FactsLookup {
        found: None,
        grain,
        newer_rejected: false,
    };
    if let Some(entity_id) = who_entity(conn, subject)? {
        match pick(conn, kind, "f.entity_id = ?2", entity_id, version)? {
            Some(picked) => return hit(Grain::Person, "f.entity_id = ?2", entity_id, picked),
            None if version == FactVersion::Previous => return Ok(miss(Grain::Person)),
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
            Some(picked) => {
                return hit(
                    Grain::Conversation,
                    "f.conversation_id = ?2",
                    conversation_id,
                    picked,
                )
            }
            None if version == FactVersion::Previous => return Ok(miss(Grain::Conversation)),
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
            Some(picked) => {
                return hit(
                    Grain::Matter,
                    "f.id IN (SELECT fact_id FROM fact_matters WHERE matter_entity_id = ?2)",
                    matter_id,
                    picked,
                )
            }
            None if version == FactVersion::Previous => return Ok(miss(Grain::Matter)),
            None => {}
        }
    }
    Ok(miss(Grain::Matter))
}

/// One fact row as picked: the typed values and the conversation
/// stamp the source line resolves from. The id and validity start are
/// the ordering key the rejected-newer check compares against.
struct PickedRow {
    id: i64,
    value_date: Option<String>,
    value_number: Option<String>,
    value: String,
    valid_from_unix_ms: Option<i64>,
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
    let (statuses, precedence) = match version {
        FactVersion::Current => {
            let mut current = USER_WORD_STATUSES.to_vec();
            current.extend_from_slice(MODEL_STATUSES);
            (
                sql_status_list(&current),
                format!(
                    "CASE WHEN f.status IN ({}) THEN 0 ELSE 1 END, ",
                    sql_status_list(USER_WORD_STATUSES)
                ),
            )
        }
        FactVersion::Previous => (PREVIOUS_STATUSES.to_string(), String::new()),
    };
    let sql = format!(
        "SELECT f.id, f.value_date, f.value_number, f.value, f.valid_from_unix_ms,
                f.conversation_id
           FROM facts f
          WHERE f.kind = ?1
            AND f.status IN ({statuses})
            AND {scope_sql}
          ORDER BY {precedence}f.valid_from_unix_ms DESC NULLS LAST, f.id DESC
          LIMIT 1"
    );
    conn.query_row(&sql, params![kind, scope_value], |row| {
        Ok(PickedRow {
            id: row.get(0)?,
            value_date: row.get(1)?,
            value_number: row.get(2)?,
            value: row.get(3)?,
            valid_from_unix_ms: row.get(4)?,
            conversation_id: row.get(5)?,
        })
    })
    .optional()
}

/// Whether the grain scope holds a `user_rejected` row of the kind
/// newer than the picked one — newer by the same ordering the pick
/// used (validity start, then id; NULL validity start is oldest).
/// Rejections never serve, but the note tells the truth about them.
fn newer_rejected_at(
    conn: &Connection,
    kind: &str,
    scope_sql: &str,
    scope_value: i64,
    picked: &PickedRow,
) -> rusqlite::Result<bool> {
    let sql = format!(
        "SELECT 1 FROM facts f
          WHERE f.kind = ?1
            AND f.status = 'user_rejected'
            AND {scope_sql}
            AND (
                  (f.valid_from_unix_ms IS NOT NULL
                   AND (?4 IS NULL OR f.valid_from_unix_ms > ?4))
               OR (f.valid_from_unix_ms IS NOT NULL AND f.valid_from_unix_ms = ?4
                   AND f.id > ?3)
               OR (f.valid_from_unix_ms IS NULL AND ?4 IS NULL AND f.id > ?3)
                )
          LIMIT 1"
    );
    conn.query_row(
        &sql,
        params![kind, scope_value, picked.id, picked.valid_from_unix_ms],
        |_| Ok(()),
    )
    .optional()
    .map(|found| found.is_some())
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

/// WHO grain: the subject resolves to exactly one person or
/// organization entity — accent/case-folded name exact, then prefix,
/// over the person display names and name aliases plus the
/// organization display names (both books are bounded, so the fold
/// runs in Rust: SQLite's lower() is ASCII-only and the app is
/// bilingual) — then the FTS fallback. Organizations mint without
/// alias rows, so their name is the organizations row's display_name
/// alone. More than one equally-ranked distinct entity — a person
/// and an organization sharing the name included — is a no-match at
/// this grain.
fn who_entity(conn: &Connection, subject: &str) -> rusqlite::Result<Option<i64>> {
    let needle = fold(subject);
    let mut stmt = conn.prepare(
        "SELECT p.entity_id, p.display_name FROM persons p
          JOIN entities e ON e.entity_id = p.entity_id AND e.type = 'person'
         UNION ALL
         SELECT a.entity_id, a.value FROM entity_aliases a
          JOIN entities e ON e.entity_id = a.entity_id AND e.type = 'person'
          WHERE a.kind = 'name'
         UNION ALL
         SELECT o.entity_id, o.display_name FROM organizations o
          JOIN entities e ON e.entity_id = o.entity_id AND e.type = 'organization'",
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
            // Distinct entities share the name — the grain stands
            // down rather than guess between people or organizations.
            _ => return Ok(None),
        }
    }
    who_entity_by_fts(conn, subject)
}

/// Unicode-aware fold for both sides of a name comparison: SQLite's
/// lower() is ASCII-only and the app is bilingual. NFD-decompose,
/// lowercase, then drop the combining marks ("Éco" → "éco" → "eco") —
/// lowercasing before the strip also catches marks that only appear
/// after a case change (Turkish İ). An unaccented query matches an
/// accented name and case never matters.
fn fold(value: &str) -> String {
    value
        .nfd()
        .collect::<String>()
        .to_lowercase()
        .chars()
        .filter(|c| !is_combining_mark(*c))
        .collect()
}

/// Combining marks worth stripping after NFD decomposition: the
/// app's Latin-script accents (French diacritics included) all land
/// in these Unicode combining blocks.
fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
}

/// How many FTS rows the fallback examines before it stops trusting
/// the top rank: rows beyond the window may tie it, so a window that
/// ran out mid-tie is ambiguity, not a winner.
const FTS_FALLBACK_WINDOW: i64 = 32;

/// The FTS fallback: the subject phrase over the sender columns, top
/// row's sender resolved through the alias book. Only persons hold
/// address aliases, so this rung never lands on an organization —
/// an org the book knows only by name is for the exact/prefix rungs
/// to find. Ties across distinct entities refuse. A tie is ambiguity
/// only when it is unobservable —
/// a top-rank group fully observed (a lower rank appeared, or the
/// result set ended inside the window) whose every resolved row maps
/// to the same entity answers; only a window that ran out while the
/// tail still ties leaves the group unknown, and only rows whose
/// sender actually resolved to an entity count as tie evidence.
fn who_entity_by_fts(conn: &Connection, subject: &str) -> rusqlite::Result<Option<i64>> {
    let phrase = format!(
        "{{sender sender_name}} : \"{}\"",
        subject.replace('"', "\"\"")
    );
    let sql = format!(
        "SELECT m.sender, messages_fts.rank
                  FROM messages_fts
                  JOIN messages m ON m.mail_rowid = messages_fts.rowid
                 WHERE messages_fts MATCH ?1 AND m.deleted = 0
                 ORDER BY messages_fts.rank, m.mail_rowid
                 LIMIT {FTS_FALLBACK_WINDOW}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![phrase], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, f64>(1)?))
    })?;
    let mut top_entity: Option<i64> = None;
    let mut top_rank: Option<f64> = None;
    let mut resolved_at_top = 0usize;
    let mut seen = 0usize;
    let mut saw_lower_rank = false;
    for row in rows {
        seen += 1;
        let (sender, rank) = row?;
        if let Some(top) = top_rank {
            if rank != top {
                saw_lower_rank = true;
                break;
            }
        }
        top_rank = Some(rank);
        let entity = sender
            .as_deref()
            .map(str::to_ascii_lowercase)
            .and_then(|address| entity_by_address(conn, &address).ok().flatten());
        // A NULL or unresolved sender is not tie evidence.
        let Some(entity) = entity else { continue };
        match top_entity {
            None => top_entity = Some(entity),
            Some(previous) if previous != entity => return Ok(None),
            _ => {}
        }
        resolved_at_top += 1;
    }
    let exhausted_mid_tie = seen == FTS_FALLBACK_WINDOW as usize && !saw_lower_rank;
    if exhausted_mid_tie && resolved_at_top > 1 {
        return Ok(None);
    }
    Ok(top_entity)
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

/// MATTER grain: a ladder of exact → prefix → contains →
/// name-inside-needle over the matter names, every rung
/// accent/case-folded in Rust (SQLite's lower() is ASCII-only and the
/// app is bilingual; matters is a small table). One match wins the
/// rung; several matches at exact or prefix stand down; contains and
/// the inside rung win only a single match — several refuse rather
/// than guess. The inside rung matches the corpus shape where the
/// question names the matter PLUS the key word ("halcyon rebrand
/// balance" for the Halcyon rebrand matter, "le fascia" for a matter
/// named fascia): the folded matter name appears inside the folded
/// needle.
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
        [one] => return Ok(Some(*one)),
        [] => {}
        _ => return Ok(None),
    }
    let inside: Vec<i64> = names
        .iter()
        // An empty or single-character folded name would sit inside
        // almost any subject — too weak to anchor an answer on.
        .filter(|(_, name)| name.chars().count() > 1 && needle.contains(name.as_str()))
        .map(|(entity_id, _)| *entity_id)
        .collect();
    match inside.as_slice() {
        [one] => Ok(Some(*one)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::fixture;
    use crate::store::schema;
    use crate::store::test_support::sync_with;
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

    /// An organization the way the mint writes it: an entity row plus
    /// an organizations row whose display_name is the org's only name
    /// — orgs carry no alias rows.
    fn seed_org(conn: &Connection, name: &str, domain: &str) -> i64 {
        conn.execute(
            "INSERT INTO entities (type, created_at_unix_ms, updated_at_unix_ms)
             VALUES ('organization', 1000, 1000)",
            [],
        )
        .unwrap();
        let entity_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO organizations (entity_id, display_name, domain)
             VALUES (?1, ?2, ?3)",
            params![entity_id, name, domain],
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

    /// The who grain is not person-only: an org entity + amount fact
    /// resolves through the organizations display_name, exact and
    /// prefixed, with the same case folding — the live "what do I
    /// still owe Ledgerly?" case.
    #[test]
    fn org_grain_hit_by_exact_name_and_prefix() {
        let h = synced("ask-facts-org");
        let entity = seed_org(&h.conn, "Ledgerly", "ledgerly.example");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "amount",
                subject: "billing@ledgerly.example",
                predicate: "invoice.balance",
                value: "USD 2,400.00",
                status: "auto_accepted",
                entity_id: Some(entity),
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                value_number: Some("2400.00"),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "amount", "Ledgerly", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert_eq!(hit.found.unwrap().value_number.as_deref(), Some("2400.00"));

        // The bare first label rides the prefix rule to the same row.
        let hit = lookup_facts(&h.conn, "amount", "ledge", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert!(hit.found.is_some());

        // Case never matters: the fold is the same law as persons.
        let hit = lookup_facts(&h.conn, "amount", "LEDGERLY", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert!(hit.found.is_some());
        drop_h(h);
    }

    /// A person and an organization sharing the subject's name are
    /// two distinct anchors of the same rank: the who grain stands
    /// down rather than guess which one the question meant.
    #[test]
    fn org_and_person_sharing_a_name_refuse() {
        let h = synced("ask-facts-org-ambiguous");
        let org = seed_org(&h.conn, "Ledgerly", "ledgerly.example");
        let person = seed_person(&h.conn, "Ledgerly", "leda@example.test");
        for entity in [org, person] {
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
        }
        let hit = lookup_facts(&h.conn, "amount", "Ledgerly", FactVersion::Current).unwrap();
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

    /// A user-rejected row NEWER than the accepted one never serves
    /// (the store law), but the answer flags it: the note will say a
    /// newer value was dismissed. A grain without a rejection stays
    /// unflagged.
    #[test]
    fn newer_rejected_row_flags_the_served_answer() {
        let h = synced("ask-facts-rejected-newer");
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(entity),
                status: "user_rejected",
                value: "dismissed word",
                valid_from_unix_ms: Some(3_000),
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
        assert!(hit.newer_rejected);

        // A second person without any rejection: served, unflagged.
        let other = seed_person(&h.conn, "Noa Sender", "c@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(other),
                status: "auto_accepted",
                value: "clean",
                valid_from_unix_ms: Some(2_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "status", "Noa", FactVersion::Current).unwrap();
        assert_eq!(hit.found.unwrap().value, "clean");
        assert!(!hit.newer_rejected);
        drop_h(h);
    }

    /// The fold is accent-aware: an UNACCENTED query matches an
    /// accented person name and an accented matter name, the way a
    /// French asker drops diacritics.
    #[test]
    fn unaccented_queries_match_accented_names() {
        let h = synced("ask-facts-accents");
        let entity = seed_person(&h.conn, "Amélie Lavoie", "amelie@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "November 15",
                value_date: Some("2026-11-15"),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        seed_matter(&h.conn, "Éco Projet", 2);
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                status: "auto_accepted",
                value: "on track",
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "deadline", "amelie lavoie", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert_eq!(hit.found.unwrap().value_date.as_deref(), Some("2026-11-15"));

        let hit = lookup_facts(&h.conn, "status", "eco projet", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        assert_eq!(hit.found.unwrap().value, "on track");
        drop_h(h);
    }

    /// A message whose FTS-indexed columns (subject, summary, sender,
    /// sender_name, recipients, body_text) are identical across every
    /// call, so any two of these rows tie at the same bm25 rank; only
    /// the sender address, rowid, and conversation differ. The FTS
    /// fallback's tie law is exercised through these.
    fn seed_tied_message(conn: &Connection, message_id: i64, sender: &str, conversation_id: i64) {
        conn.execute(
            "INSERT INTO messages (mailbox_id, message_id, sender, sender_name, subject,
                date_sent, date_received, read, flagged, deleted, conversation_id, body_text)
             VALUES (1, ?1, ?2, 'Casey Field', 'Site survey', 1740001000, 1740001000,
                 0, 0, 0, ?3, 'the site survey is scheduled for monday')",
            params![message_id, sender, conversation_id],
        )
        .unwrap();
    }

    /// Two equal-ranked rows from the SAME sender: the tie is fully
    /// observed (the result set ends inside the window) and every
    /// resolved row maps to one entity, so it answers — a same-entity
    /// tie is not ambiguity.
    #[test]
    fn fts_fallback_ties_resolve_when_the_result_set_is_fully_observed() {
        let h = synced("ask-facts-fts-tie-same");
        let entity = seed_address_only(&h.conn, "casey@one.example");
        seed_tied_message(&h.conn, 3001, "casey@one.example", 50);
        seed_tied_message(&h.conn, 3002, "casey@one.example", 51);
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "promise",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "monday",
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(&h.conn, "promise", "Casey Field", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Person);
        assert_eq!(hit.found.unwrap().value, "monday");
        drop_h(h);
    }

    /// Thirty-three equal-ranked matches across two distinct senders,
    /// one past the window: the first two resolved rows already
    /// disagree on the entity, so the fallback refuses rather than
    /// guess which sender the question named.
    #[test]
    fn fts_fallback_ties_across_distinct_entities_refuse() {
        let h = synced("ask-facts-fts-tie-distinct");
        let one = seed_address_only(&h.conn, "casey@one.example");
        let two = seed_address_only(&h.conn, "casey@two.example");
        // The first-inserted row carries the lowest rowid, so its
        // sender leads the equal-ranked result and would be the
        // answer if the tie were ignored.
        seed_tied_message(&h.conn, 3001, "casey@one.example", 50);
        for i in 0..32 {
            seed_tied_message(&h.conn, 3002 + i, "casey@two.example", 51 + i);
        }
        for entity in [one, two] {
            insert_fact(
                &h.conn,
                &FactSeed {
                    kind: "promise",
                    entity_id: Some(entity),
                    status: "auto_accepted",
                    value: "on file",
                    valid_from_unix_ms: Some(1_000),
                    ..Default::default()
                },
            );
        }
        let hit = lookup_facts(&h.conn, "promise", "Casey Field", FactVersion::Current).unwrap();
        assert_eq!(hit.found, None);
        drop_h(h);
    }

    /// The matter ladder's inside rung: the question names the matter
    /// PLUS the key word ("halcyon rebrand balance"), or a French
    /// article rides in front ("le fascia") — the folded matter name
    /// inside the folded needle resolves when it is the only match.
    #[test]
    fn matter_name_inside_the_needle_resolves() {
        let h = synced("ask-facts-matter-inside");
        seed_matter(&h.conn, "Halcyon rebrand", 2);
        seed_matter(&h.conn, "fascia", 3);
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "on hold",
                conversation_id: Some(2),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "status",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "fascia ok",
                conversation_id: Some(3),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        let hit = lookup_facts(
            &h.conn,
            "status",
            "halcyon rebrand balance",
            FactVersion::Current,
        )
        .unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        assert_eq!(hit.found.unwrap().value, "on hold");

        let hit = lookup_facts(&h.conn, "status", "le fascia", FactVersion::Current).unwrap();
        assert_eq!(hit.grain, Grain::Matter);
        assert_eq!(hit.found.unwrap().value, "fascia ok");
        drop_h(h);
    }

    /// Two matter names both appear inside the needle: the inside
    /// rung refuses rather than guess, and the lookup misses.
    #[test]
    fn two_matters_inside_the_needle_refuse() {
        let h = synced("ask-facts-matter-inside-ambiguous");
        seed_matter(&h.conn, "fascia", 3);
        seed_matter(&h.conn, "rebrand", 4);
        let entity = seed_person(&h.conn, "Rollo Dupont", "b@example.test");
        for conversation_id in [3, 4] {
            insert_fact(
                &h.conn,
                &FactSeed {
                    kind: "status",
                    entity_id: Some(entity),
                    status: "auto_accepted",
                    value: "on file",
                    conversation_id: Some(conversation_id),
                    valid_from_unix_ms: Some(1_000),
                    ..Default::default()
                },
            );
        }
        let hit = lookup_facts(
            &h.conn,
            "status",
            "fascia rebrand balance",
            FactVersion::Current,
        )
        .unwrap();
        assert_eq!(hit.found, None);
        drop_h(h);
    }

    /// The Previous stop also holds at the weakest anchor: a person
    /// the book knows by address only, resolved through the FTS
    /// fallback, stops the search with an honest miss instead of
    /// letting the conversation grain answer for it.
    #[test]
    fn previous_stops_at_an_fts_resolved_person_anchor() {
        let h = synced("ask-facts-previous-fts-stop");
        let entity = seed_address_only(&h.conn, "b@example.test");
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                entity_id: Some(entity),
                status: "auto_accepted",
                value: "November 15",
                value_date: Some("2026-11-15"),
                valid_from_unix_ms: Some(1_000),
                ..Default::default()
            },
        );
        // The history lives in the conversation only — the entity
        // grain holds no superseded row.
        insert_fact(
            &h.conn,
            &FactSeed {
                kind: "deadline",
                status: "superseded",
                conversation_id: Some(2),
                value: "January 10",
                value_date: Some("2026-01-10"),
                valid_from_unix_ms: Some(500),
                ..Default::default()
            },
        );
        // Control: the address-only anchor still resolves Current.
        let current =
            lookup_facts(&h.conn, "deadline", "Rollo Dupont", FactVersion::Current).unwrap();
        assert_eq!(current.grain, Grain::Person);
        assert_eq!(current.found.unwrap().value, "November 15");
        // And the same anchor stops Previous at itself.
        let stopped =
            lookup_facts(&h.conn, "deadline", "Rollo Dupont", FactVersion::Previous).unwrap();
        assert_eq!(stopped.grain, Grain::Person);
        assert_eq!(stopped.found, None);
        drop_h(h);
    }
}
