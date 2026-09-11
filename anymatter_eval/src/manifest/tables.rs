use super::{ManifestError, ManifestMeta};
use crate::schema::{Email, EmailClass, TieBreakRule, World};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap, HashSet};

const GENERATOR: &str = "anymatter_eval render";
const SCHEMA_VERSION: &str = "1";

const DDL: &str = "
CREATE TABLE emails (
    id TEXT PRIMARY KEY,
    class TEXT NOT NULL,
    is_mailing_list INTEGER NOT NULL,
    is_otp INTEGER NOT NULL,
    spam_flag INTEGER NOT NULL,
    thread_id TEXT NOT NULL,
    from_addr TEXT NOT NULL,
    to_addrs TEXT NOT NULL,
    subject TEXT NOT NULL,
    date_utc TEXT NOT NULL
);
CREATE TABLE matters (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL
);
CREATE TABLE matter_emails (
    matter_id TEXT NOT NULL,
    email_id TEXT NOT NULL,
    is_primary INTEGER NOT NULL
);
CREATE TABLE matter_threads (
    matter_id TEXT NOT NULL,
    thread_id TEXT NOT NULL
);
CREATE TABLE entities (
    canonical_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    type TEXT NOT NULL,
    role TEXT,
    organization_id TEXT
);
CREATE TABLE entity_aliases (
    id INTEGER PRIMARY KEY,
    entity_id TEXT NOT NULL,
    alias TEXT NOT NULL,
    source_email_id TEXT
);
CREATE TABLE traps (
    entity_id TEXT NOT NULL,
    note TEXT NOT NULL
);
CREATE TABLE value_tables (
    thread_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE queries (
    id TEXT PRIMARY KEY,
    question TEXT NOT NULL,
    lookup_rule TEXT NOT NULL,
    tie_break TEXT,
    expected_refusal INTEGER NOT NULL,
    answer_shape TEXT
);
CREATE TABLE answers (
    query_id TEXT PRIMARY KEY,
    answer TEXT NOT NULL,
    refusal INTEGER NOT NULL
);
CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
PRAGMA user_version = 1;
";

pub(super) struct Fill {
    pub(super) email_count: usize,
    pub(super) query_count: usize,
}

pub(super) fn create(conn: &Connection) -> Result<(), ManifestError> {
    conn.execute_batch(DDL)?;
    Ok(())
}

pub(super) fn fill(
    conn: &Connection,
    world: &World,
    subjects: &BTreeMap<String, String>,
    meta: &ManifestMeta,
    world_hash: &str,
) -> Result<Fill, ManifestError> {
    let email_ids: HashSet<&str> = world.emails.iter().map(|email| email.id.as_str()).collect();
    let thread_ids: HashSet<&str> = world.threads.iter().map(|t| t.id.as_str()).collect();
    let pinned: HashMap<&str, &str> = world
        .threads
        .iter()
        .filter_map(|t| {
            t.subject_pinned
                .as_deref()
                .map(|subject| (t.id.as_str(), subject))
        })
        .collect();
    let surfaces = surface_rows(world)?;

    insert_emails(conn, world, subjects, &pinned, &surfaces.address_owners)?;
    insert_matters(conn, world, &email_ids, &thread_ids)?;
    insert_entities(conn, world)?;
    insert_aliases(conn, &surfaces.rows, &email_ids)?;
    insert_traps(conn, world)?;
    insert_value_tables(conn, world, &thread_ids)?;
    let query_count = insert_queries(conn, world)?;
    insert_meta(conn, world, meta, world_hash)?;
    Ok(Fill {
        email_count: world.emails.len(),
        query_count,
    })
}

struct Surfaces {
    rows: Vec<(String, String, Option<String>)>,
    address_owners: HashMap<String, String>,
}

/// One row per resolvable surface per entity (alias forms carrying
/// their pin list, then the canonical name and addresses) — exactly the
/// set `Views::from_world` indexes, so manifest alias resolution cannot
/// drift from world resolution. Addresses also record their owner so
/// email insertion can pin each from_addr to the world's sender.
fn surface_rows(world: &World) -> Result<Surfaces, ManifestError> {
    let mut rows = Vec::new();
    let mut address_owners: HashMap<String, String> = HashMap::new();
    let entities = world
        .cast
        .people
        .iter()
        .map(|p| (p.id.as_str(), p.addresses.as_slice(), p.aliases.as_slice()))
        .chain(
            world
                .cast
                .organizations
                .iter()
                .map(|o| (o.id.as_str(), o.addresses.as_slice(), o.aliases.as_slice())),
        );
    for (id, addresses, aliases) in entities {
        let pins: HashMap<&str, &[String]> = aliases
            .iter()
            .map(|alias| (alias.form.as_str(), alias.emails.as_slice()))
            .collect();
        for surface in crate::generate::compile::entity_surfaces(world, id, true) {
            // A declared alias with an empty pin list is still a
            // resolvable surface; only non-empty lists fan out per pin.
            match pins.get(surface.as_str()).filter(|list| !list.is_empty()) {
                Some(pin_list) => {
                    for pin in *pin_list {
                        rows.push((id.to_owned(), surface.clone(), Some(pin.clone())));
                    }
                }
                None => rows.push((id.to_owned(), surface.clone(), None)),
            }
        }
        for address in addresses {
            if address_owners
                .insert(address.clone(), id.to_owned())
                .is_some()
            {
                return Err(ManifestError::SharedAddress(address.clone()));
            }
        }
    }
    Ok(Surfaces {
        rows,
        address_owners,
    })
}

fn insert_emails(
    conn: &Connection,
    world: &World,
    subjects: &BTreeMap<String, String>,
    pinned: &HashMap<&str, &str>,
    address_owners: &HashMap<String, String>,
) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO emails
            (id, class, is_mailing_list, is_otp, spam_flag, thread_id, from_addr, to_addrs, subject, date_utc)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    for email in &world.emails {
        check_sender(email, address_owners)?;
        stmt.execute(params![
            email.id,
            class_str(email.class),
            email.flags.is_mailing_list as i64,
            email.flags.is_otp as i64,
            email.flags.spam as i64,
            email.thread,
            email.sender.address,
            email
                .to
                .iter()
                .map(|p| p.address.as_str())
                .collect::<Vec<_>>()
                .join(","),
            subject_of(email, pinned, subjects),
            email.date.to_rfc3339(),
        ])?;
    }
    Ok(())
}

/// The manifest's sender_of resolves from_addr through entity_aliases,
/// so the write pins that resolution to the world's declared sender; a
/// mismatch would freeze wrong sender answers.
fn check_sender(
    email: &Email,
    address_owners: &HashMap<String, String>,
) -> Result<(), ManifestError> {
    let sender = email
        .sender
        .person
        .as_deref()
        .or(email.sender.organization.as_deref())
        .ok_or_else(|| ManifestError::EmailProjection {
            email_id: email.id.clone(),
            detail: "sender names neither a person nor an organization".to_owned(),
        })?;
    match address_owners.get(email.sender.address.as_str()) {
        Some(owner) if owner == sender => Ok(()),
        Some(owner) => Err(ManifestError::EmailProjection {
            email_id: email.id.clone(),
            detail: format!(
                "from_addr {} resolves to entity {owner}, not the sender {sender}",
                email.sender.address
            ),
        }),
        None => Err(ManifestError::EmailProjection {
            email_id: email.id.clone(),
            detail: format!("from_addr {} resolves to no entity", email.sender.address),
        }),
    }
}

fn class_str(class: EmailClass) -> &'static str {
    match class {
        EmailClass::Personal => "personal",
        EmailClass::Newsletter => "newsletter",
        EmailClass::Transactional => "transactional",
        EmailClass::Notification => "notification",
        EmailClass::Calendar => "calendar",
        EmailClass::Automated => "automated",
    }
}

fn subject_of(
    email: &Email,
    pinned: &HashMap<&str, &str>,
    subjects: &BTreeMap<String, String>,
) -> String {
    if let Some(pinned) = pinned.get(email.thread.as_str()) {
        return (*pinned).to_owned();
    }
    if let Some(envelope) = subjects.get(&email.id) {
        return envelope.clone();
    }
    format!("[unrendered:{}]", email.id)
}

/// The reader JOINs matter links; a dangling row would silently vanish
/// from matter answers, so it is rejected here.
fn insert_matters(
    conn: &Connection,
    world: &World,
    email_ids: &HashSet<&str>,
    thread_ids: &HashSet<&str>,
) -> Result<(), ManifestError> {
    let mut matter_stmt = conn.prepare_cached("INSERT INTO matters (id, name) VALUES (?1, ?2)")?;
    let mut email_stmt = conn.prepare_cached(
        "INSERT INTO matter_emails (matter_id, email_id, is_primary) VALUES (?1, ?2, ?3)",
    )?;
    let mut thread_stmt =
        conn.prepare_cached("INSERT INTO matter_threads (matter_id, thread_id) VALUES (?1, ?2)")?;
    for matter in &world.matters {
        matter_stmt.execute(params![matter.id, matter.name])?;
        for link in &matter.emails {
            if !email_ids.contains(link.email.as_str()) {
                return Err(ManifestError::Dangling {
                    what: "email",
                    id: link.email.clone(),
                });
            }
            email_stmt.execute(params![matter.id, link.email, link.primary as i64])?;
        }
        for thread_id in &matter.threads {
            if !thread_ids.contains(thread_id.as_str()) {
                return Err(ManifestError::Dangling {
                    what: "thread",
                    id: thread_id.clone(),
                });
            }
            thread_stmt.execute(params![matter.id, thread_id])?;
        }
    }
    Ok(())
}

fn insert_entities(conn: &Connection, world: &World) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO entities (canonical_id, name, type, role, organization_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for person in &world.cast.people {
        stmt.execute(params![
            person.id,
            person.canonical.name,
            "person",
            person.canonical.role,
            person.canonical.organization
        ])?;
    }
    for org in &world.cast.organizations {
        stmt.execute(params![
            org.id,
            org.name,
            "organization",
            None::<String>,
            None::<String>
        ])?;
    }
    Ok(())
}

fn insert_aliases(
    conn: &Connection,
    rows: &[(String, String, Option<String>)],
    email_ids: &HashSet<&str>,
) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO entity_aliases (entity_id, alias, source_email_id) VALUES (?1, ?2, ?3)",
    )?;
    for (entity, surface, pin) in rows {
        if let Some(pin) = pin {
            if !email_ids.contains(pin.as_str()) {
                return Err(ManifestError::Dangling {
                    what: "email",
                    id: pin.clone(),
                });
            }
        }
        stmt.execute(params![entity, surface, pin])?;
    }
    Ok(())
}

fn insert_traps(conn: &Connection, world: &World) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached("INSERT INTO traps (entity_id, note) VALUES (?1, ?2)")?;
    for person in world.cast.people.iter().filter(|person| person.trap) {
        let note = format!(
            "expected_refusal target; designated: {}",
            person.appears_in.join(", ")
        );
        stmt.execute(params![person.id, note])?;
    }
    Ok(())
}

fn insert_value_tables(
    conn: &Connection,
    world: &World,
    thread_ids: &HashSet<&str>,
) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO value_tables (thread_id, position, key, value) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for table in &world.value_tables {
        if !thread_ids.contains(table.thread.as_str()) {
            return Err(ManifestError::Dangling {
                what: "thread",
                id: table.thread.clone(),
            });
        }
        for entry in &table.positions {
            stmt.execute(params![
                table.thread,
                entry.position as i64,
                table.key,
                entry.value
            ])?;
        }
    }
    Ok(())
}

fn insert_queries(conn: &Connection, world: &World) -> Result<usize, ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO queries (id, question, lookup_rule, tie_break, expected_refusal, answer_shape)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for query in &world.queries {
        let tie_break = if matches!(query.tie_break.rule, TieBreakRule::None) {
            None
        } else {
            Some(serde_json::to_string(&query.tie_break)?)
        };
        let shape = query
            .answer_shape
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        stmt.execute(params![
            query.id,
            query.question,
            serde_json::to_string(&query.lookup)?,
            tie_break,
            query.expected_refusal as i64,
            shape
        ])?;
    }
    Ok(world.queries.len())
}

fn insert_meta(
    conn: &Connection,
    world: &World,
    meta: &ManifestMeta,
    world_hash: &str,
) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached("INSERT INTO meta (key, value) VALUES (?1, ?2)")?;
    let mut put = |key: &str, value: &str| -> Result<(), ManifestError> {
        stmt.execute(params![key, value])?;
        Ok(())
    };
    put("scenario_id", &world.meta.scenario_id)?;
    put("world_hash", world_hash)?;
    put("schema_version", SCHEMA_VERSION)?;
    put("generator", GENERATOR)?;
    if let Some(value) = &meta.realifier_severity {
        put("realifier_severity", value)?;
    }
    if let Some(value) = &meta.bodies_vintage {
        put("bodies_vintage", value)?;
    }
    if let Some(value) = &meta.mail_parser_version {
        put("mail_parser_version", value)?;
    }
    Ok(())
}
