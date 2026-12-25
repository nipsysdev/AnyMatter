//! The fact-layer lookup for ask: the router picks the kind and the
//! who/what. This module resolves that subject deterministically at
//! the finest matched grain (who, then conversation, then matter),
//! and picks the newest servable fact row of the kind at that grain.
//! Plain fns on `&Connection`, mirroring the executor style.
//!
//! GRAIN ORDER: who (people and organizations: the person book's
//! display names and name aliases beside the organization book's
//! display names), then conversation (subject FTS), then matter
//! (name match). A grain stands down on ambiguity. Two
//! equally-ranked distinct anchors never guess. Nothing found at any
//! grain is an honest miss.
//!
//! POINT-IN-TIME LAW: Current answers come from the live statuses
//! only. User-word rows (`user_confirmed`, `user_override`) rank
//! above model rows (`auto_accepted`). The store's precedence law
//! (store/facts: user words outrank model rows) already decided that
//! ordering, and this module must not invent a second one. Within a
//! rank class the newest validity start wins
//! (`valid_from_unix_ms DESC NULLS LAST, id DESC`). Superseded rows
//! are retired history. They never answer Current and are reachable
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
/// newer than the picked one. Newer by the same ordering the pick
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
/// organization entity, then the FTS fallback. The ladder is
/// accent/case-folded name exact, then prefix, over the person
/// display names and name aliases plus the organization display
/// names. Both books are bounded, so the fold runs in Rust:
/// SQLite's lower() is ASCII-only and the app is bilingual.
/// Organizations mint without alias rows, so their name is the
/// organizations row's display_name alone. More than one
/// equally-ranked distinct entity (a person and an organization
/// sharing the name included) is a no-match at this grain.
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
/// lowercase, then drop the combining marks ("Éco" → "éco" → "eco").
/// Lowercasing before the strip also catches marks that only appear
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
/// accent/case-folded in Rust (SQLite's lower() is ASCII-only, the
/// app is bilingual, matters is a small table). One match wins the
/// rung. Several matches at exact or prefix stand down. Contains and
/// the inside rung win only a single match; several refuse rather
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
