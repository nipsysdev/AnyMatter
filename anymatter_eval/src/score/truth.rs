//! Truth-side reader: loads the scoring IR's ground truth (`model::Truth`)
//! from a frozen `manifest_eval.db`. Read-only; mirrors `expected`
//! conventions (read-only open, meta lookups, file-byte SHA-256).

use crate::expected::{expected_rfc_message_id_bare, manifest_sha256};
use crate::score::model::{
    self, FactGold, Flags, MentionSurfaces, TruthEmail, TruthEntity, TruthFactGold, TruthMatter,
    TruthQuery, TruthThread, TypedGold,
};
use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum TruthError {
    #[error("sqlite: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("manifest meta is missing '{0}'")]
    MissingMeta(&'static str),
    #[error(
        "the manifest has no email_mentions table — it predates surface-tagged gold mentions \
         and must be re-rendered (anymatter_eval render); alias pins are not a fallback, and \
         run records made against a pre-surface manifest must be re-run, not re-scored"
    )]
    MissingMentionsTable,
    #[error("email_mentions row carries unknown surface '{0}'")]
    UnknownSurface(String),
    #[error("email_mentions row names entity '{0}' absent from the entities table")]
    UnknownMentionEntity(String),
    #[error("entity_aliases row names entity '{0}' absent from the entities table")]
    UnknownAliasEntity(String),
    #[error("email_mentions row names email '{0}' absent from the emails table")]
    UnknownMentionEmail(String),
    #[error("matter_emails row names matter '{0}' absent from the matters table")]
    UnknownMatterLink(String),
    #[error(
        "fact_gold row {email_id}/{key}@{position}: value '{value}' does not type as {kind} \
         — the manifest's gold annotation is malformed and must be re-rendered"
    )]
    BadGoldValue {
        email_id: String,
        key: String,
        position: usize,
        kind: String,
        value: String,
    },
    #[error(
        "fact_gold row {email_id}/{key}: its email carries no corpus body in the mbox siblings — \
         the evidence audit would pass vacuously, so the manifest cannot be graded as-is"
    )]
    MissingGoldBody { email_id: String, key: String },
    #[error("parsing {path}: {detail}")]
    MboxParse { path: PathBuf, detail: String },
    #[error("hashing the manifest file: {0}")]
    Hash(#[from] crate::expected::ExpectedError),
}

/// Load the manifest's ground truth, filling every `Truth` field. The
/// RFC Message-ID join key is recomputed bare per email (same rule as
/// `expected::expected_rfc_message_id_bare`).
///
/// Two reconstruction choices, because the manifest persists less than
/// the world:
///
/// *Threads*: the manifest has no threads table — threads are rebuilt by
/// grouping `emails.thread_id`, members ordered by `date_utc` (RFC 3339
/// with a fixed offset, so byte order is chronological) then id. Kind is
/// derived: a one-email group is `singleton`; larger groups are reported
/// as `chain`, the canonical multi-email kind, because chain/fork/broken
/// are indistinguishable from the manifest alone and no scorer
/// special-cases them (see `model::TruthThread`).
///
/// *Mentions*: gold mentions come from the manifest's
/// `email_mentions` rows (one per email × entity × surface), grouped
/// per surface. A manifest without that table predates surface-tagged
/// gold and is refused outright — reconstructing mentions from
/// `entity_aliases` pins would silently resurrect a different, wrong
/// key.
pub fn load_truth(manifest_path: &Path) -> Result<model::Truth, TruthError> {
    let conn = Connection::open_with_flags(manifest_path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let scenario_id = meta_value(&conn, "scenario_id")?;
    let world_hash = meta_value(&conn, "world_hash")?;
    let rows = email_rows(&conn)?;
    let emails = truth_emails(&rows, &scenario_id)?;
    let threads = truth_threads(&rows);
    let matters = truth_matters(&conn)?;
    let entities = truth_entities(&conn)?;
    let queries = truth_queries(&conn)?;
    let fact_gold = truth_fact_gold(&conn, manifest_path, &emails)?;
    check_mention_emails(&emails, &entities)?;

    Ok(model::Truth {
        scenario_id,
        world_hash,
        manifest_sha256: manifest_sha256(manifest_path)?,
        emails,
        threads,
        matters,
        entities,
        queries,
        fact_gold,
    })
}

/// A mention row naming an email the manifest does not declare mints
/// a gold pair no prediction can ever cover, permanently deflating
/// recall — refuse it.
fn check_mention_emails(
    emails: &[model::TruthEmail],
    entities: &[TruthEntity],
) -> Result<(), TruthError> {
    let known: HashSet<&str> = emails.iter().map(|email| email.id.as_str()).collect();
    let mut stray: Option<&str> = None;
    for entity in entities {
        for surface in [
            &entity.mentioned_in.prose,
            &entity.mentioned_in.greeting,
            &entity.mentioned_in.sign_off,
            &entity.mentioned_in.header,
        ] {
            if let Some(id) = surface.iter().find(|id| !known.contains(id.as_str())) {
                match stray {
                    Some(current) if current <= id.as_str() => {}
                    _ => stray = Some(id),
                }
            }
        }
    }
    match stray {
        Some(id) => Err(TruthError::UnknownMentionEmail(id.to_string())),
        None => Ok(()),
    }
}

struct EmailRow {
    id: String,
    class: String,
    is_mailing_list: i64,
    is_otp: i64,
    spam: i64,
    thread_id: String,
    from_addr: String,
    date_utc: String,
    sender_is_person: bool,
}

fn meta_value(conn: &Connection, key: &'static str) -> Result<String, TruthError> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .map_err(|_| TruthError::MissingMeta(key))
}

fn email_rows(conn: &Connection) -> Result<Vec<EmailRow>, TruthError> {
    let mut stmt = conn.prepare(
        "SELECT e.id, e.class, e.is_mailing_list, e.is_otp, e.spam_flag, e.thread_id,
                e.from_addr, e.date_utc,
                EXISTS(SELECT 1 FROM entity_aliases a
                        JOIN entities en ON en.canonical_id = a.entity_id
                       WHERE a.alias = e.from_addr AND en.type = 'person')
           FROM emails e
          ORDER BY e.id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(EmailRow {
            id: row.get(0)?,
            class: row.get(1)?,
            is_mailing_list: row.get(2)?,
            is_otp: row.get(3)?,
            spam: row.get(4)?,
            thread_id: row.get(5)?,
            from_addr: row.get(6)?,
            date_utc: row.get(7)?,
            sender_is_person: row.get::<_, i64>(8)? != 0,
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(TruthError::from)
}

fn truth_emails(rows: &[EmailRow], scenario_id: &str) -> Result<Vec<TruthEmail>, TruthError> {
    rows.iter()
        .map(|row| {
            Ok(TruthEmail {
                rfc_message_id: expected_rfc_message_id_bare(
                    &row.id,
                    scenario_id,
                    &row.from_addr,
                    row.sender_is_person,
                    row.is_mailing_list != 0,
                    &row.date_utc,
                )?,
                id: row.id.clone(),
                class: row.class.clone(),
                flags: Flags {
                    is_mailing_list: row.is_mailing_list != 0,
                    is_otp: row.is_otp != 0,
                    spam: row.spam != 0,
                },
                thread_id: row.thread_id.clone(),
            })
        })
        .collect()
}

fn truth_threads(rows: &[EmailRow]) -> Vec<TruthThread> {
    let mut grouped: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for row in rows {
        grouped
            .entry(row.thread_id.as_str())
            .or_default()
            .push((row.date_utc.as_str(), row.id.as_str()));
    }
    grouped
        .into_iter()
        .map(|(id, mut members)| {
            members.sort_unstable();
            let emails: Vec<String> = members
                .into_iter()
                .map(|(_, email_id)| email_id.to_owned())
                .collect();
            TruthThread {
                id: id.to_owned(),
                kind: derived_thread_kind(emails.len()).to_owned(),
                emails,
            }
        })
        .collect()
}

/// The manifest cannot distinguish the multi-email kinds; see
/// `load_truth` for the full rationale.
fn derived_thread_kind(email_count: usize) -> &'static str {
    if email_count == 1 {
        "singleton"
    } else {
        "chain"
    }
}

fn truth_matters(conn: &Connection) -> Result<Vec<TruthMatter>, TruthError> {
    let mut id_stmt = conn.prepare("SELECT id FROM matters ORDER BY id")?;
    let matter_ids = id_stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut link_stmt = conn.prepare("SELECT matter_id, email_id FROM matter_emails")?;
    let mut links: HashMap<String, HashSet<String>> = HashMap::new();
    let link_rows = link_stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for (matter_id, email_id) in link_rows.collect::<Result<Vec<_>, _>>()? {
        links.entry(matter_id).or_default().insert(email_id);
    }
    let matters = matter_ids
        .into_iter()
        .map(|id| TruthMatter {
            emails: links.remove(&id).unwrap_or_default(),
            id,
        })
        .collect();
    // Link rows naming a matter the manifest does not declare would
    // silently shrink truth — refuse, like every other foreign-key
    // shaped mismatch in this loader.
    if let Some(stray) = links.keys().min() {
        return Err(TruthError::UnknownMatterLink(stray.clone()));
    }
    Ok(matters)
}

fn truth_entities(conn: &Connection) -> Result<Vec<TruthEntity>, TruthError> {
    let mut alias_stmt = conn.prepare("SELECT entity_id, alias FROM entity_aliases ORDER BY id")?;
    let mut aliases: HashMap<String, Vec<String>> = HashMap::new();
    let alias_rows = alias_stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for (entity_id, alias) in alias_rows.collect::<Result<Vec<_>, _>>()? {
        let alias_list = aliases.entry(entity_id).or_default();
        if !alias_list.contains(&alias) {
            alias_list.push(alias);
        }
    }

    let mut mentions = truth_mentions(conn)?;

    let mut trap_stmt = conn.prepare("SELECT DISTINCT entity_id FROM traps")?;
    let trap_ids: HashSet<String> = trap_stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;

    let mut entity_stmt =
        conn.prepare("SELECT canonical_id, name, type FROM entities ORDER BY canonical_id")?;
    let entity_rows = entity_stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let entities: Vec<TruthEntity> = entity_rows
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(canonical_id, name, entity_type)| {
            let aliases = aliases.remove(&canonical_id).unwrap_or_default();
            let mentioned_in = mentions.remove(&canonical_id).unwrap_or_default();
            TruthEntity {
                trap: trap_ids.contains(&canonical_id),
                canonical_id,
                entity_type,
                name,
                aliases,
                mentioned_in,
            }
        })
        .collect();
    // Mention rows naming an entity the manifest does not declare
    // would silently shrink gold — refuse instead, like every other
    // foreign-key-shaped mismatch in this loader. The smallest stray
    // id is reported so the error is reproducible.
    if let Some(stray) = mentions.keys().min() {
        return Err(TruthError::UnknownMentionEntity(stray.clone()));
    }
    if let Some(stray) = aliases.keys().min() {
        return Err(TruthError::UnknownAliasEntity(stray.clone()));
    }
    Ok(entities)
}

/// Gold mention rows per entity, grouped by surface. A manifest
/// without the `email_mentions` table is refused: it predates
/// surface-tagged gold and must be re-rendered, never silently
/// downgraded to a different key.
fn truth_mentions(conn: &Connection) -> Result<HashMap<String, MentionSurfaces>, TruthError> {
    let present: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master
           WHERE type = 'table' AND name = 'email_mentions'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        return Err(TruthError::MissingMentionsTable);
    }
    let mut stmt = conn.prepare("SELECT entity_id, email_id, surface FROM email_mentions")?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut mentions: HashMap<String, MentionSurfaces> = HashMap::new();
    for (entity_id, email_id, surface) in rows.collect::<Result<Vec<_>, _>>()? {
        let surfaces = mentions.entry(entity_id).or_default();
        let set = match surface.as_str() {
            "prose" => &mut surfaces.prose,
            "greeting" => &mut surfaces.greeting,
            "sign_off" => &mut surfaces.sign_off,
            "header" => &mut surfaces.header,
            other => return Err(TruthError::UnknownSurface(other.to_string())),
        };
        set.insert(email_id);
    }
    Ok(mentions)
}

fn truth_queries(conn: &Connection) -> Result<Vec<TruthQuery>, TruthError> {
    // The drawer column arrived with schema 4; a schema-3 manifest (an
    // older scenario dir still feeding trend or score) reads as
    // all-core, so historical artifacts keep re-scoring.
    let drawer_column = table_has_column(conn, "queries", "drawer")?;
    let mut stmt = conn.prepare(&format!(
        "SELECT q.id, a.answer, a.refusal{} FROM queries q
           LEFT JOIN answers a ON a.query_id = q.id
          ORDER BY q.id",
        if drawer_column { ", q.drawer" } else { "" }
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<i64>>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let rows = rows.collect::<Result<Vec<_>, _>>()?;
    let entity_names = entity_names(conn)?;
    let mut ungradeable_lists: Vec<String> = Vec::new();
    let mut duplicate_lists: Vec<String> = Vec::new();
    let queries = rows
        .into_iter()
        .map(|(query_id, answer, refusal, drawer)| {
            let answer_json = answer
                .as_deref()
                .and_then(|text| serde_json::from_str(text).ok());
            let mut query =
                TruthQuery::from_answer(query_id.clone(), refusal.unwrap_or(0) != 0, answer_json);
            query.drawer = drawer.unwrap_or(0) != 0;
            query.expected_list = gold_list_displays(
                query.answer_json.as_ref(),
                &entity_names,
                &query_id,
                &mut ungradeable_lists,
                &mut duplicate_lists,
            );
            query
        })
        .collect();
    // A list gold this loader cannot name is left recorded — but it
    // must never go silent, or the question would invisibly drop out
    // of the graded set. One loud note per affected query.
    for query_id in ungradeable_lists {
        eprintln!(
            "anymatter_eval: query {query_id}: gold list carries non-entity items — \
             left recorded (ungraded)"
        );
    }
    // Duplicate display names (two entities sharing one canonical
    // name) collapse below the item count: grading compares sets, so
    // the deduplicated set is what grades. Loud, so a corpus defect
    // never shrinks a gold set silently.
    for query_id in duplicate_lists {
        eprintln!(
            "anymatter_eval: query {query_id}: gold list has duplicate display names — \
             grading the deduplicated set"
        );
    }
    Ok(queries)
}

/// The gold list's canonical display names: every item must be a
/// single-key `{"entity": "<id>"}` naming a declared entity. Anything
/// else (record-valued items, unknown ids) makes the question
/// ungradeable → None, recorded in `ungradeable_lists` for the loud
/// note. Names are deduplicated by the normalized form grading
/// compares; a collapse below the item count is recorded in
/// `duplicate_lists`.
fn gold_list_displays(
    answer_json: Option<&serde_json::Value>,
    entity_names: &HashMap<String, String>,
    query_id: &str,
    ungradeable_lists: &mut Vec<String>,
    duplicate_lists: &mut Vec<String>,
) -> Option<Vec<String>> {
    let items = answer_json?.get("list")?.as_array()?;
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .as_object()
            .filter(|object| object.len() == 1)
            .and_then(|object| object.get("entity"))
            .and_then(serde_json::Value::as_str);
        match id.and_then(|id| entity_names.get(id)) {
            Some(name) => names.push(name.clone()),
            None => {
                ungradeable_lists.push(query_id.to_string());
                return None;
            }
        }
    }
    let mut seen = HashSet::new();
    let deduped: Vec<String> = names
        .into_iter()
        .filter(|name| seen.insert(model::normalize_name(name)))
        .collect();
    if deduped.len() < items.len() {
        duplicate_lists.push(query_id.to_string());
    }
    Some(deduped)
}

/// canonical_id → canonical display name for every declared entity
/// (persons and organizations alike — a list gold may name either).
/// An unreadable entities table refuses the load: an empty map here
/// would demote every list question as ungradeable while blaming the
/// wrong cause.
fn entity_names(conn: &Connection) -> Result<HashMap<String, String>, TruthError> {
    let mut stmt = conn.prepare("SELECT canonical_id, name FROM entities")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<Result<HashMap<_, _>, _>>()?)
}

/// Whether `table` carries `column`: the additive-column gate that
/// lets current code read manifests from older schema generations.
fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool, TruthError> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let columns = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(columns.iter().any(|name| name == column))
}

// --- fact gold --------------------------------------------------------------

/// The fixed gold-key → app-kind join: account and any
/// future unlisted key render into fact_gold but grade nowhere.
fn gold_kind(key: &str) -> Option<&'static str> {
    match key {
        "deadline" => Some("deadline"),
        "balance" => Some("amount"),
        "promise" => Some("promise"),
        "status" => Some("status"),
        _ => None,
    }
}

/// The typed gold payload a (kind, value) pair carries; None for any
/// kind label or literal the writer cannot have produced.
fn typed_gold(kind: &str, value: &str) -> Option<TypedGold> {
    match kind {
        "date" => chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .ok()
            .map(|date| TypedGold::Date(date.to_string())),
        "number" => value
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .map(TypedGold::Number),
        "text" => Some(TypedGold::Text(value.to_string())),
        _ => None,
    }
}

/// The manifest's `fact_gold` rows plus the corpus bodies. A manifest
/// without the table predates fact gold and loads an empty FactGold —
/// the facts card dashes and every other dimension keeps scoring. A
/// mapped gold key whose value does not type as the kind's payload
/// (deadline → date, balance → number, promise/status → text) is a
/// render defect and fails the load loudly. So is a gold row whose
/// email carries no corpus body: the evidence audit would pass
/// vacuously and grade nothing.
fn truth_fact_gold(
    conn: &Connection,
    manifest_path: &Path,
    emails: &[TruthEmail],
) -> Result<FactGold, TruthError> {
    let present: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master
           WHERE type = 'table' AND name = 'fact_gold'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        return Ok(FactGold::default());
    }
    let mut stmt = conn.prepare(
        "SELECT email_id, thread_id, position, key, kind, value
           FROM fact_gold ORDER BY rowid",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
        ))
    })?;
    let mut gold_rows = Vec::new();
    for (email_id, thread_id, position, key, kind, value) in rows.collect::<Result<Vec<_>, _>>()? {
        let app_kind = gold_kind(&key);
        let type_kind = match app_kind {
            Some("deadline") => "date",
            Some("amount") => "number",
            Some(_) => "text",
            None => kind.as_str(),
        };
        if type_kind != kind.as_str() {
            return Err(TruthError::BadGoldValue {
                email_id,
                key,
                position: position as usize,
                kind: type_kind.to_owned(),
                value,
            });
        }
        let Some(gold) = typed_gold(type_kind, &value) else {
            return Err(TruthError::BadGoldValue {
                email_id,
                key,
                position: position as usize,
                kind: type_kind.to_owned(),
                value,
            });
        };
        gold_rows.push(TruthFactGold {
            email_id,
            thread_id,
            position: position as usize,
            key,
            kind: app_kind.map(str::to_string),
            gold,
        });
    }
    if gold_rows.is_empty() {
        return Ok(FactGold::default());
    }
    let bodies = gold_bodies(manifest_path, emails)?;
    if let Some(row) = gold_rows
        .iter()
        .find(|row| !bodies.contains_key(&row.email_id))
    {
        return Err(TruthError::MissingGoldBody {
            email_id: row.email_id.clone(),
            key: row.key.clone(),
        });
    }
    Ok(FactGold {
        rows: gold_rows,
        bodies,
    })
}

/// Email id → composed body text, read from corpus.mbox and sent.mbox
/// beside the manifest (both siblings of the same freeze). Missing
/// files are tolerated here; the caller refuses a manifest whose fact
/// gold needs bodies the files do not carry. Bytes that do not parse
/// as mbox or RFC 5322 fail loudly — a body the audit silently cannot
/// see would fake a perfect evidence pass. The join key is the bare
/// RFC Message-ID the rest of the crate mints.
fn gold_bodies(
    manifest_path: &Path,
    emails: &[TruthEmail],
) -> Result<BTreeMap<String, String>, TruthError> {
    let dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let mut by_mid: HashMap<String, String> = HashMap::new();
    for name in ["corpus.mbox", "sent.mbox"] {
        let path = dir.join(name);
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        let messages =
            crate::format::mbox_io::read_mboxrd(&data).map_err(|detail| TruthError::MboxParse {
                path: path.clone(),
                detail,
            })?;
        for message in messages {
            let Some(parsed) = mail_parser::MessageParser::default().parse(&message.bytes) else {
                return Err(TruthError::MboxParse {
                    path: path.clone(),
                    detail: "unparseable message".to_owned(),
                });
            };
            let Some(mid) = parsed.message_id() else {
                continue;
            };
            let body = parsed
                .body_text(0)
                .map(|text| text.into_owned())
                .unwrap_or_default();
            by_mid.insert(mid.to_string(), body);
        }
    }
    Ok(emails
        .iter()
        .filter_map(|email| {
            by_mid
                .get(&email.rfc_message_id)
                .map(|body| (email.id.clone(), body.clone()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::DDL;
    use rusqlite::params;
    use std::path::PathBuf;

    const SCENARIO: &str = "truth-fixture";

    fn id_set<const N: usize>(ids: [&str; N]) -> HashSet<String> {
        ids.into_iter().map(str::to_owned).collect()
    }

    fn temp_manifest(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("anymatter-truth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("manifest_eval.db")
    }

    fn write_fixture(path: &std::path::Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(DDL).unwrap();
        let mut email = conn
            .prepare(
                "INSERT INTO emails
                    (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                     from_addr, to_addrs, subject, date_utc)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .unwrap();
        // E1 carries the LATER date with the smaller id: the thread's
        // email order must come out date-ascending, not id-ascending.
        email
            .execute(params![
                "E1",
                "personal",
                0,
                0,
                0,
                "t1",
                "sarah@north.example",
                "bob@client.example",
                "Re: Draft",
                "2026-01-02T09:00:00+00:00"
            ])
            .unwrap();
        email
            .execute(params![
                "E2",
                "transactional",
                0,
                1,
                0,
                "t1",
                "alerts@bank.example",
                "sarah@north.example",
                "Re: Draft",
                "2026-01-01T09:00:00+00:00"
            ])
            .unwrap();
        email
            .execute(params![
                "E3",
                "newsletter",
                1,
                0,
                1,
                "t2",
                "news@list.example",
                "sarah@north.example",
                "Weekly digest",
                "2026-01-03T09:00:00+00:00"
            ])
            .unwrap();

        conn.execute(
            "INSERT INTO matters (id, name) VALUES ('m1', 'Engagement draft')",
            [],
        )
        .unwrap();
        for (email_id, is_primary) in [("E1", 1), ("E2", 0), ("E3", 0)] {
            conn.execute(
                "INSERT INTO matter_emails (matter_id, email_id, is_primary) VALUES ('m1', ?1, ?2)",
                params![email_id, is_primary],
            )
            .unwrap();
        }
        for thread_id in ["t1", "t2"] {
            conn.execute(
                "INSERT INTO matter_threads (matter_id, thread_id) VALUES ('m1', ?1)",
                params![thread_id],
            )
            .unwrap();
        }

        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Sarah Chen', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p2', 'Bob Reyes', 'person')",
            [],
        )
        .unwrap();
        // Same alias pinned to two emails is exactly what the writer
        // emits for a multi-pin alias surface; pins shape alias rows,
        // never gold mentions.
        let aliases = [
            ("p1", "Sarah Chen", None::<&str>),
            ("p1", "S. Chen", Some("E1")),
            ("p1", "S. Chen", Some("E2")),
            ("p2", "Bob Reyes", Some("E3")),
        ];
        for (entity_id, alias, source) in aliases {
            conn.execute(
                "INSERT INTO entity_aliases (entity_id, alias, source_email_id) VALUES (?1, ?2, ?3)",
                params![entity_id, alias, source],
            )
            .unwrap();
        }
        // Gold mentions come only from email_mentions: p1 in-text on
        // two surfaces, the trap p2 header-only.
        for (email_id, entity_id, surface) in [
            ("E1", "p1", "prose"),
            ("E2", "p1", "greeting"),
            ("E3", "p2", "header"),
        ] {
            conn.execute(
                "INSERT INTO email_mentions (email_id, entity_id, surface) VALUES (?1, ?2, ?3)",
                params![email_id, entity_id, surface],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO traps (entity_id, note) VALUES ('p2', 'expected_refusal target; designated: E3')",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_count', 'How many emails name S. Chen?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_trap', 'Who is Bob Reyes?', '[]', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_count', '{\"count\": 2}', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_trap', '{\"entity\": \"p2\"}', 1)",
            [],
        )
        .unwrap();

        for (key, value) in [
            ("scenario_id", SCENARIO),
            ("world_hash", "0123456789abcdef"),
            ("schema_version", "1"),
            ("generator", "anymatter_eval render"),
        ] {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
        }
    }

    #[test]
    fn loads_every_truth_field_from_a_minimal_manifest() {
        let path = temp_manifest("full");
        write_fixture(&path);
        let truth = load_truth(&path).unwrap();

        assert_eq!(truth.scenario_id, SCENARIO);
        assert_eq!(truth.world_hash, "0123456789abcdef");
        assert_eq!(truth.manifest_sha256.len(), 64);
        assert!(truth.manifest_sha256.chars().all(|c| c.is_ascii_hexdigit()));

        assert_eq!(
            truth
                .emails
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["E1", "E2", "E3"]
        );
        assert_eq!(
            truth.emails[0].rfc_message_id,
            crate::expected::expected_rfc_message_id_bare(
                "E1",
                "truth-fixture",
                "sarah@north.example",
                false,
                false,
                "2026-01-02T09:00:00+00:00"
            )
            .unwrap(),
            "the join key derives from the shared minting fn, no angle brackets"
        );
        assert_eq!(
            truth.emails[1].rfc_message_id,
            crate::expected::expected_rfc_message_id_bare(
                "E2",
                "truth-fixture",
                "alerts@bank.example",
                false,
                false,
                "2026-01-01T09:00:00+00:00"
            )
            .unwrap()
        );
        assert_eq!(
            truth.emails[2].rfc_message_id,
            crate::expected::expected_rfc_message_id_bare(
                "E3",
                "truth-fixture",
                "news@list.example",
                false,
                true,
                "2026-01-03T09:00:00+00:00"
            )
            .unwrap()
        );
        assert_eq!(truth.emails[0].class, "personal");
        assert_eq!(
            truth.emails[0].flags,
            Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false
            }
        );
        assert!(truth.emails[1].flags.is_otp);
        assert!(!truth.emails[1].flags.is_mailing_list);
        assert!(!truth.emails[1].flags.spam);
        assert!(truth.emails[2].flags.is_mailing_list);
        assert!(truth.emails[2].flags.spam);
        assert_eq!(truth.emails[0].thread_id, "t1");
        assert_eq!(truth.emails[2].thread_id, "t2");

        assert_eq!(truth.threads.len(), 2);
        assert_eq!(truth.threads[0].id, "t1");
        assert_eq!(truth.threads[0].kind, "chain");
        assert_eq!(truth.threads[0].emails, ["E2", "E1"], "date-ascending");
        assert_eq!(truth.threads[1].id, "t2");
        assert_eq!(truth.threads[1].kind, "singleton");
        assert_eq!(truth.threads[1].emails, ["E3"]);

        assert_eq!(truth.matters.len(), 1);
        assert_eq!(truth.matters[0].id, "m1");
        assert_eq!(truth.matters[0].emails, id_set(["E1", "E2", "E3"]));

        assert_eq!(truth.entities.len(), 2);
        let sarah = &truth.entities[0];
        assert_eq!(sarah.canonical_id, "p1");
        assert_eq!(sarah.entity_type, "person");
        assert_eq!(sarah.name, "Sarah Chen");
        assert_eq!(sarah.aliases, ["Sarah Chen", "S. Chen"], "pins dedupe");
        assert!(!sarah.trap);
        assert_eq!(sarah.mentioned_in.prose, id_set(["E1"]));
        assert_eq!(sarah.mentioned_in.greeting, id_set(["E2"]));
        assert_eq!(
            sarah.mentioned_in.in_text(),
            ["E1", "E2"].iter().copied().collect::<HashSet<_>>(),
            "in-text scope unions the scored surfaces, never header"
        );
        let bob = &truth.entities[1];
        assert_eq!(bob.canonical_id, "p2");
        assert!(bob.trap, "a traps row marks the entity");
        assert_eq!(bob.aliases, ["Bob Reyes"]);
        assert_eq!(bob.mentioned_in.header, id_set(["E3"]));
        assert!(
            bob.mentioned_in.in_text().is_empty(),
            "header alone is outside the scored scope"
        );

        assert_eq!(truth.queries.len(), 2);
        let count_query = &truth.queries[0];
        assert_eq!(count_query.query_id, "q_count");
        assert!(!count_query.refusal);
        assert_eq!(count_query.expected_count, Some(2));
        assert_eq!(
            count_query.answer_json,
            Some(serde_json::json!({ "count": 2 }))
        );
        let refusal_query = &truth.queries[1];
        assert_eq!(refusal_query.query_id, "q_trap");
        assert!(refusal_query.refusal);
        assert_eq!(refusal_query.expected_count, None);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_scenario_id_meta_is_an_error() {
        let path = temp_manifest("meta");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        assert!(matches!(err, TruthError::MissingMeta("scenario_id")));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The meta rows load_truth reads before anything else.
    fn seed_meta(conn: &Connection) {
        for (key, value) in [
            ("scenario_id", SCENARIO),
            ("world_hash", "0123456789abcdef"),
        ] {
            conn.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )
            .unwrap();
        }
    }

    /// The loud-failure rule: a manifest predating email_mentions must
    /// be re-rendered, never silently graded against alias-pin gold.
    #[test]
    fn manifest_without_email_mentions_fails_loudly() {
        let path = temp_manifest("no-mentions");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        seed_meta(&conn);
        conn.execute("DROP TABLE email_mentions", []).unwrap();
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        assert!(matches!(err, TruthError::MissingMentionsTable), "{err}");
        assert!(
            err.to_string().contains("re-render"),
            "error says what to do: {err}"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn unknown_mention_surface_is_rejected() {
        let path = temp_manifest("bad-surface");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        seed_meta(&conn);
        conn.execute(
            "INSERT INTO email_mentions (email_id, entity_id, surface) VALUES ('E1', 'p1', 'marginalia')",
            [],
        )
        .unwrap();
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        match err {
            TruthError::UnknownSurface(surface) => {
                assert_eq!(surface, "marginalia");
            }
            other => panic!("wrong variant: {other}"),
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A mention row naming an entity the manifest does not declare
    /// must refuse the load: silently dropping it would shrink gold.
    #[test]
    fn mention_row_for_undeclared_entity_fails_loudly() {
        let path = temp_manifest("ghost-entity");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        seed_meta(&conn);
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Sarah Chen', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO email_mentions (email_id, entity_id, surface)
             VALUES ('E1', 'ghost', 'prose'), ('E1', 'p1', 'prose')",
            [],
        )
        .unwrap();
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        match err {
            TruthError::UnknownMentionEntity(entity) => {
                assert_eq!(entity, "ghost");
            }
            other => panic!("wrong variant: {other}"),
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A mention row naming an email the manifest does not declare
    /// must refuse the load: it would mint uncoverable gold.
    #[test]
    fn mention_row_for_undeclared_email_fails_loudly() {
        let path = temp_manifest("ghost-email");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        seed_meta(&conn);
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Sarah Chen', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO emails (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                                 from_addr, to_addrs, subject, date_utc)
             VALUES ('E1', 'personal', 0, 0, 0, 't1', 'a@example.test', 'b@example.test',
                     's', '2025-01-01T00:00:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO email_mentions (email_id, entity_id, surface)
             VALUES ('E999', 'p1', 'prose')",
            [],
        )
        .unwrap();
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        match err {
            TruthError::UnknownMentionEmail(email) => {
                assert_eq!(email, "E999");
            }
            other => panic!("wrong variant: {other}"),
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Two declared entities sharing one display name collapse below
    /// the list's item count: the gold grades on the deduplicated set
    /// (grading compares normalized sets) instead of an unreachable
    /// item count.
    #[test]
    fn duplicate_list_display_names_grade_the_deduplicated_set() {
        let path = temp_manifest("dup-list");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        seed_meta(&conn);
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Bob Reyes', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p2', 'bob reyes', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_list', 'Who owes a reply?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal)
             VALUES ('q_list', '{\"list\": [{\"entity\": \"p1\"}, {\"entity\": \"p2\"}]}', 0)",
            [],
        )
        .unwrap();
        drop(conn);
        let truth = load_truth(&path).unwrap();
        assert_eq!(
            truth.queries[0].expected_list,
            Some(vec!["Bob Reyes".to_string()]),
            "the deduplicated set is the gold"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// An unreadable entities table refuses the load: swallowing the
    /// SQL error into an empty map would demote every list question
    /// as ungradeable with a misleading cause.
    #[test]
    fn unreadable_entities_table_fails_loudly() {
        let path = temp_manifest("bad-entities");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        conn.execute("DROP TABLE entities", []).unwrap();
        assert!(matches!(entity_names(&conn), Err(TruthError::Db(_))));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// Fact gold loads with the fixed key→kind join: deadline/balance/
    /// promise/status map, account renders but grades nowhere, and the
    /// corpus bodies arrive keyed by email id. A gold value that does
    /// not type as its kind's payload fails loudly.
    #[test]
    fn fact_gold_loads_mapped_rows_and_bodies() {
        let path = temp_manifest("fact-gold");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        conn.execute(
            "INSERT INTO emails (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                                 from_addr, to_addrs, subject, date_utc)
             VALUES ('E1', 'personal', 0, 0, 0, 't1', 'a@example.test', 'b@example.test',
                     's', '2025-01-01T00:00:00+00:00')",
            [],
        )
        .unwrap();
        for (email_id, thread_id, position, key, kind, value) in [
            ("E1", "t1", 2, "deadline", "date", "2024-01-03"),
            ("E1", "t1", 1, "balance", "number", "490"),
            (
                "E1",
                "t1",
                1,
                "promise",
                "text",
                "the draft will land by 8 May 2026",
            ),
            ("E1", "t1", 2, "status", "text", "in production"),
            ("E1", "t1", 0, "account", "text", "NL-04412"),
        ] {
            conn.execute(
                "INSERT INTO fact_gold (email_id, thread_id, position, key, kind, value)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![email_id, thread_id, position, key, kind, value],
            )
            .unwrap();
        }
        seed_meta(&conn);
        drop(conn);
        let rfc = crate::expected::expected_rfc_message_id_bare(
            "E1",
            SCENARIO,
            "a@example.test",
            false,
            false,
            "2025-01-01T00:00:00+00:00",
        )
        .unwrap();
        let mbox = crate::format::mbox_io::write_mboxrd(&[crate::format::mbox_io::MboxEntry {
            envelope_sender: "a@example.test",
            date: chrono::DateTime::parse_from_rfc3339("2025-01-01T00:00:00+00:00")
                .unwrap()
                .into(),
            message: &format!(
                "From: a@example.test\nTo: b@example.test\nSubject: s\nMessage-ID: <{rfc}>\n\nThe fact gold body lives here.\n"
            )
            .into_bytes(),
        }]);
        std::fs::write(path.parent().unwrap().join("corpus.mbox"), mbox).unwrap();
        let truth = load_truth(&path).unwrap();
        let kinds: Vec<Option<&str>> = truth
            .fact_gold
            .rows
            .iter()
            .map(|row| row.kind.as_deref())
            .collect();
        assert_eq!(
            kinds,
            vec![
                Some("deadline"),
                Some("amount"),
                Some("promise"),
                Some("status"),
                None,
            ],
            "account renders but has no app kind"
        );
        assert_eq!(
            truth.fact_gold.rows[0].gold,
            TypedGold::Date("2024-01-03".to_string())
        );
        assert_eq!(truth.fact_gold.rows[1].gold, TypedGold::Number(490.0));
        assert_eq!(
            truth.fact_gold.rows[4].gold,
            TypedGold::Text("NL-04412".to_string())
        );
        assert!(
            truth.fact_gold.bodies.contains_key("E1"),
            "the mbox body loads beside the gold rows"
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());

        let manifest = temp_manifest("fact-gold-bodies");
        let conn = Connection::open(&manifest).unwrap();
        conn.execute_batch(DDL).unwrap();
        conn.execute(
            "INSERT INTO emails (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                                 from_addr, to_addrs, subject, date_utc)
             VALUES ('E1', 'personal', 0, 0, 0, 't1', 'a@example.test', 'b@example.test',
                     's', '2025-01-01T00:00:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO fact_gold (email_id, thread_id, position, key, kind, value)
             VALUES ('E1', 't1', 1, 'status', 'text', 'in production')",
            [],
        )
        .unwrap();
        seed_meta(&conn);
        drop(conn);
        let rfc = crate::expected::expected_rfc_message_id_bare(
            "E1",
            SCENARIO,
            "a@example.test",
            false,
            false,
            "2025-01-01T00:00:00+00:00",
        )
        .unwrap();
        let mbox = crate::format::mbox_io::write_mboxrd(&[crate::format::mbox_io::MboxEntry {
            envelope_sender: "a@example.test",
            date: chrono::DateTime::parse_from_rfc3339("2025-01-01T00:00:00+00:00")
                .unwrap()
                .into(),
            message: &format!(
                "From: a@example.test\nTo: b@example.test\nSubject: s\nMessage-ID: <{rfc}>\n\nThe panels are in production this week.\n"
            )
            .into_bytes(),
        }]);
        std::fs::write(manifest.parent().unwrap().join("corpus.mbox"), mbox).unwrap();
        let truth = load_truth(&manifest).unwrap();
        assert_eq!(
            truth.fact_gold.bodies.get("E1").map(String::as_str),
            Some("The panels are in production this week.\n"),
            "bodies join from the mbox siblings by bare Message-ID"
        );
        let _ = std::fs::remove_dir_all(manifest.parent().unwrap());

        let mismatch = temp_manifest("gold-mismatch");
        let conn = Connection::open(&mismatch).unwrap();
        conn.execute_batch(DDL).unwrap();
        conn.execute(
            "INSERT INTO fact_gold (email_id, thread_id, position, key, kind, value)
             VALUES ('E1', 't1', 1, 'deadline', 'text', 'by Friday')",
            [],
        )
        .unwrap();
        seed_meta(&conn);
        drop(conn);
        let err = load_truth(&mismatch).unwrap_err();
        assert!(
            matches!(err, TruthError::BadGoldValue { ref key, .. } if key == "deadline"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(mismatch.parent().unwrap());
    }

    /// Fact gold whose email carries no corpus body fails the load:
    /// the evidence audit would pass vacuously and grade nothing.
    #[test]
    fn fact_gold_row_without_a_body_fails_the_load() {
        let path = temp_manifest("gold-no-body");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        conn.execute(
            "INSERT INTO emails (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                                 from_addr, to_addrs, subject, date_utc)
             VALUES ('E1', 'personal', 0, 0, 0, 't1', 'a@example.test', 'b@example.test',
                     's', '2025-01-01T00:00:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO fact_gold (email_id, thread_id, position, key, kind, value)
             VALUES ('E1', 't1', 1, 'status', 'text', 'in production')",
            [],
        )
        .unwrap();
        seed_meta(&conn);
        drop(conn);
        let err = load_truth(&path).unwrap_err();
        match err {
            TruthError::MissingGoldBody { email_id, key } => {
                assert_eq!((email_id.as_str(), key.as_str()), ("E1", "status"));
            }
            other => panic!("wrong variant: {other}"),
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// A schema-4 manifest (pre fact_gold, no such table) keeps
    /// scoring: the loader reads it, fact gold is empty, and the ask
    /// sections come through untouched.
    #[test]
    fn schema4_manifest_without_fact_gold_table_keeps_scoring() {
        let path = temp_manifest("schema4");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(DDL).unwrap();
        conn.execute("DROP TABLE fact_gold", []).unwrap();
        conn.execute(
            "INSERT INTO emails (id, class, is_mailing_list, is_otp, spam_flag, thread_id,
                                 from_addr, to_addrs, subject, date_utc)
             VALUES ('E1', 'personal', 0, 0, 0, 't1', 'a@example.test', 'b@example.test',
                     's', '2025-01-01T00:00:00+00:00')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO entities (canonical_id, name, type) VALUES ('p1', 'Sarah Chen', 'person')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO email_mentions (email_id, entity_id, surface) VALUES ('E1', 'p1', 'prose')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO queries (id, question, lookup_rule, expected_refusal)
             VALUES ('q_count', 'How many emails name Sarah Chen?', '[]', 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO answers (query_id, answer, refusal) VALUES ('q_count', '{\"count\": 1}', 0)",
            [],
        )
        .unwrap();
        seed_meta(&conn);
        drop(conn);
        let truth = load_truth(&path).unwrap();
        assert!(
            truth.fact_gold.rows.is_empty(),
            "no fact gold table, no gold"
        );
        assert!(truth.fact_gold.bodies.is_empty());
        assert_eq!(truth.queries.len(), 1, "the ask section survives");
        let count_query = &truth.queries[0];
        assert_eq!(count_query.query_id, "q_count");
        assert_eq!(count_query.expected_count, Some(1));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_manifest_file_is_an_error() {
        let err = load_truth(Path::new("/nonexistent/anymatter-truth-manifest.db")).unwrap_err();
        assert!(matches!(err, TruthError::Db(_)));
    }

    #[test]
    fn shared_ddl_builds_a_manifest_shaped_fixture() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(DDL).unwrap();
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master
                  WHERE type = 'table' AND name = 'email_mentions'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1, "the exported DDL creates email_mentions");
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            5
        );
    }
}
