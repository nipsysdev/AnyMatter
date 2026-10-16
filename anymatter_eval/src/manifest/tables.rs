use super::{ManifestError, ManifestMeta};
use crate::generate::validate::bounded_hits;
use crate::generate::ParticipantRole;
use crate::schema::{
    Email, EmailClass, Participant, Person, TieBreakRule, TypedValue, ValueRef, World,
};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap, HashSet};

const GENERATOR: &str = "anymatter_eval render";
/// Readers gate on table presence, not this value: a manifest whose
/// shape changed is re-rendered from the world, never migrated in
/// place (see score::truth's MissingMentionsTable).
const SCHEMA_VERSION: &str = "5";

/// The manifest's full schema, single-sourced: the writer creates these
/// tables and every fixture that needs a manifest-shaped database
/// executes this same DDL instead of hand-copying it.
pub const DDL: &str = "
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
    date_utc TEXT NOT NULL,
    mailbox TEXT NOT NULL DEFAULT 'archive'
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
CREATE TABLE email_mentions (
    email_id TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    surface TEXT NOT NULL,
    PRIMARY KEY (email_id, entity_id, surface)
);
CREATE TABLE value_tables (
    thread_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    key TEXT NOT NULL,
    kind TEXT NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE fact_gold (
    email_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    key TEXT NOT NULL,
    kind TEXT NOT NULL,
    value TEXT NOT NULL
);
CREATE TABLE queries (
    id TEXT PRIMARY KEY,
    question TEXT NOT NULL,
    lookup_rule TEXT NOT NULL,
    tie_break TEXT,
    expected_refusal INTEGER NOT NULL,
    answer_shape TEXT,
    drawer INTEGER NOT NULL DEFAULT 0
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
PRAGMA user_version = 5;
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
    bodies: &BTreeMap<String, String>,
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
    insert_email_mentions(conn, world, bodies)?;
    insert_value_tables(conn, world, &thread_ids)?;
    insert_fact_gold(conn, world, &thread_ids)?;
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
            (id, class, is_mailing_list, is_otp, spam_flag, thread_id, from_addr, to_addrs, subject, date_utc, mailbox)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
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
            crate::format::mailbox_of(world, email).label(),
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

/// Append one mention row unless it names a trap entity or the exact
/// (email, entity, surface) triple is already present.
fn push_mention_row(
    rows: &mut Vec<(String, String, String)>,
    traps: &HashSet<&str>,
    email_id: &str,
    entity_id: &str,
    surface: &str,
) {
    if traps.contains(entity_id) {
        return;
    }
    let row = (
        email_id.to_owned(),
        entity_id.to_owned(),
        surface.to_owned(),
    );
    if !rows.contains(&row) {
        rows.push(row);
    }
}

/// Every true name occurrence in the mail's text, one row per
/// (email, entity, surface). 'prose' carries the world's `mentions`
/// minus trap ids (the trap-host designation is a refusal probe, never
/// a scored mention); 'greeting' and 'sign_off' are region scans over
/// the frozen body text — see [`region_scan_rows`]; 'header' records
/// From:/To: participants whose display name reaches the emitted
/// headers (the DSN daemon's bare From: carries none).
fn insert_email_mentions(
    conn: &Connection,
    world: &World,
    bodies: &BTreeMap<String, String>,
) -> Result<(), ManifestError> {
    let traps: HashSet<&str> = world
        .cast
        .people
        .iter()
        .filter(|person| person.trap)
        .map(|person| person.id.as_str())
        .collect();
    let mut rows: Vec<(String, String, String)> = Vec::new();
    for email in &world.emails {
        let body = bodies
            .get(&email.id)
            .map(String::as_str)
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| ManifestError::MissingBody(email.id.clone()))?;
        for (entity_id, surface) in body_mention_rows(world, email, body)? {
            push_mention_row(&mut rows, &traps, &email.id, entity_id, surface);
        }
        for directive in crate::generate::compile::alias_directives(world, email) {
            if directive.entity_id.is_empty() {
                continue;
            }
            let from_bare_daemon =
                directive.role == ParticipantRole::Sender && crate::format::is_dsn(email);
            if matches!(
                directive.role,
                ParticipantRole::Sender | ParticipantRole::To
            ) && !directive.display.is_empty()
                && !from_bare_daemon
            {
                push_mention_row(&mut rows, &traps, &email.id, &directive.entity_id, "header");
            }
        }
    }
    let mut stmt = conn.prepare_cached(
        "INSERT INTO email_mentions (email_id, entity_id, surface) VALUES (?1, ?2, ?3)",
    )?;
    for (email_id, entity_id, surface) in &rows {
        stmt.execute(params![email_id, entity_id, surface])?;
    }
    Ok(())
}

/// Greeting region: the first [`GREETING_REGION_LINES`] content lines
/// of the mail's text. Sign-off region: the last
/// [`SIGN_OFF_REGION_LINES`]. A content line is non-blank and does not
/// start with '>', so quoted reply material never counts.
const GREETING_REGION_LINES: usize = 3;
const SIGN_OFF_REGION_LINES: usize = 4;

/// Region-scan greeting and sign-off rows for one email, in to-order
/// then sender order.
///
/// The scan names what the text says, role-resolved: a greeting row
/// needs a TO-participant's surface inside the greeting region (the
/// region names the addressee, so shared name forms stay unambiguous),
/// a sign_off row needs the SENDER's surface inside the sign-off
/// region. "Greeting" therefore means "named in the opening region"
/// and "sign_off" means "named in the closing region" — on bodies
/// shorter than both windows the regions coincide with the whole
/// text, so a notification line naming the addressee up front still
/// carries a greeting row. Surfaces are the declared forms
/// (`compile::entity_surfaces` without addresses — an address
/// localpart is not a name occurrence) matched case-insensitively and
/// word-bounded like the scorer's `normalize_name` comparisons, plus
/// a person's given-name form (see [`given_name_of`]) matched
/// word-bounded with its proper-noun capitalization, so greetings
/// like "Hi Sarah," and signatures like "Thanks, / Sarah" resolve
/// while common nouns ("the domain") and address fragments
/// ("sarah.chen@…") never mint rows. The given-name form of a role
/// account would mint false gold and fails the write loudly (see
/// [`is_role_account`]). Machine-toned mail is not filtered out: a
/// newsletter that opens "Hi Sarah," or signs "The Fieldnotes Weekly
/// team" carries those rows because the text says so. A surface hit
/// on someone who is not a region candidate yields nothing — no row,
/// no error.
/// The entity surfaces the mail's body text names, as (entity_id,
/// surface-kind) rows — the body-text half of [`insert_email_mentions`]
/// (declared prose mentions plus the greeting/sign-off region hits).
/// Header rows are not derived from body text and are the caller's
/// business. Shared by the manifest write and the HTML door check so
/// both sides enumerate facts with one vocabulary.
pub(crate) fn body_mention_rows<'e>(
    world: &World,
    email: &'e Email,
    body: &str,
) -> Result<Vec<(&'e str, &'static str)>, ManifestError> {
    let traps: HashSet<&str> = world
        .cast
        .people
        .iter()
        .filter(|person| person.trap)
        .map(|person| person.id.as_str())
        .collect();
    let entity_ids: HashSet<&str> = world
        .cast
        .people
        .iter()
        .map(|person| person.id.as_str())
        .chain(world.cast.organizations.iter().map(|org| org.id.as_str()))
        .collect();
    let mut rows = Vec::new();
    for mention in &email.mentions {
        if !entity_ids.contains(mention.as_str()) {
            return Err(ManifestError::Dangling {
                what: "entity",
                id: mention.clone(),
            });
        }
        if !traps.contains(mention.as_str()) {
            rows.push((mention.as_str(), "prose"));
        }
    }
    rows.extend(region_scan_rows(world, email, body)?);
    Ok(rows)
}

/// One mail's true name occurrences in its body text: 'prose' carries
/// the world's `mentions` minus trap ids (the trap-host designation is
/// a refusal probe, never a scored mention); 'greeting' and
/// 'sign_off' are region scans over the frozen body text — see
/// [`region_scan_rows`].
fn region_scan_rows<'e>(
    world: &World,
    email: &'e Email,
    body: &str,
) -> Result<Vec<(&'e str, &'static str)>, ManifestError> {
    let lines: Vec<&str> = body
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('>'))
        .collect();
    let mut rows = Vec::new();
    let greeting = lines
        .iter()
        .take(GREETING_REGION_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    for participant in &email.to {
        push_region_hit(&mut rows, world, &greeting, participant, "greeting")?;
    }
    let sign_off = lines[lines.len().saturating_sub(SIGN_OFF_REGION_LINES)..].join("\n");
    push_region_hit(&mut rows, world, &sign_off, &email.sender, "sign_off")?;
    Ok(rows)
}

fn push_region_hit<'e>(
    rows: &mut Vec<(&'e str, &'static str)>,
    world: &World,
    region: &str,
    participant: &'e Participant,
    surface: &'static str,
) -> Result<(), ManifestError> {
    let Some(entity_id) = participant_entity(participant) else {
        return Ok(());
    };
    if text_names_entity(world, region, entity_id)? {
        rows.push((entity_id, surface));
    }
    Ok(())
}

/// The entity a participant names, mirroring `alias_directives`'
/// person-then-organization resolution.
fn participant_entity(participant: &Participant) -> Option<&str> {
    participant
        .person
        .as_deref()
        .or(participant.organization.as_deref())
}

/// Whether the text names the entity with any of its declared
/// surfaces (case-insensitive, word-bounded) or its given-name form.
/// The matcher behind the greeting/sign-off region scan; the HTML
/// door check reuses it so both sides match facts with one
/// vocabulary.
pub(crate) fn text_names_entity(
    world: &World,
    text: &str,
    entity_id: &str,
) -> Result<bool, ManifestError> {
    let surfaces = crate::generate::compile::entity_surfaces(world, entity_id, false);
    if surfaces
        .iter()
        .any(|surface| bounded_hits(text, surface, true) > 0)
    {
        return Ok(true);
    }
    let Some(person) = world
        .cast
        .people
        .iter()
        .find(|person| person.id == entity_id)
    else {
        return Ok(false);
    };
    let Some(given) = given_name_of(&person.canonical.name) else {
        return Ok(false);
    };
    let from_given = !surfaces.iter().any(|surface| surface.as_str() == given)
        && bounded_hits(text, given, false) > 0;
    if from_given && is_role_account(world, person) {
        return Err(ManifestError::RoleAccountGivenName {
            entity: person.id.clone(),
            name: person.canonical.name.clone(),
            given: given.to_owned(),
        });
    }
    Ok(from_given)
}

/// A oneoff role account: a cast person that exists purely as a
/// machine mailbox — the spam trio's "IT Service Desk" or a spoofed
/// "IT Helpdesk", never a human correspondent. The structural test is
/// participation, not name shape: the account never sends human-toned
/// mail (personal or calendar) and is never addressed on to or cc, so
/// every appearance it makes is machine-shaped. `given_name_of`'s
/// suffix list blocks the accounts minted today by name; this
/// predicate is the structural gate behind it — a role account whose
/// given-name form would mint a mention row (a bare "Rewards" or
/// "Domain" hit in marketing text) fails the derivation loudly
/// instead of becoming false gold. An account with no participation
/// at all (roster traps) reads as a role account here; it is never a
/// region candidate, so the gate never fires for it.
fn is_role_account(world: &World, person: &Person) -> bool {
    let id = person.id.as_str();
    !world.emails.iter().any(|email| {
        let sends_human_mail =
            email.sender.person.as_deref() == Some(id) && !email.class.is_automated();
        let addressed = email
            .to
            .iter()
            .chain(&email.cc)
            .any(|p| p.person.as_deref() == Some(id));
        sends_human_mail || addressed
    })
}

/// The first token of a person's canonical name when it reads as a
/// given name: purely alphabetic, at least 3 characters, and neither
/// an honorific ("Oncle Rémy", "Dr. Chen") nor the opener of a
/// role-account name whose last token is a generic unit ("Rewards
/// Desk", "Domain Registry Services") — those accounts are greeted
/// and cited by full form, never by a bare first word, and a bare
/// "Rewards" or "Domain" hit in marketing text would mint false gold.
///
/// Single source for both sides of scoring: the region scan matches
/// this form in body text, and the scorer's alias table resolves it
/// from predicted mentions.
pub fn given_name_of(name: &str) -> Option<&str> {
    const HONORIFICS: [&str; 10] = [
        "dr", "mr", "mrs", "ms", "me", "mme", "mlle", "oncle", "tante", "prof",
    ];
    const ACCOUNT_SUFFIXES: [&str; 8] = [
        "desk",
        "services",
        "team",
        "helpdesk",
        "support",
        "bot",
        "newsletter",
        "weekly",
    ];
    let tokens: Vec<&str> = name.split_whitespace().collect();
    let token = *tokens.first()?;
    let last = *tokens.last()?;
    let plausible = token.chars().count() >= 3 && token.chars().all(char::is_alphabetic);
    let honorific = HONORIFICS.contains(&token.to_lowercase().as_str());
    let role_account =
        tokens.len() >= 2 && ACCOUNT_SUFFIXES.contains(&last.to_lowercase().as_str());
    (plausible && !honorific && !role_account).then_some(token)
}

fn insert_value_tables(
    conn: &Connection,
    world: &World,
    thread_ids: &HashSet<&str>,
) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO value_tables (thread_id, position, key, kind, value)
         VALUES (?1, ?2, ?3, ?4, ?5)",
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
                entry.value.kind(),
                entry.value.canonical()
            ])?;
        }
    }
    Ok(())
}

/// Gold fact rows: one per (email, value_ref) pair, resolved to the
/// value table's exact-position entry. A reference naming a thread
/// with no table, or a position the table does not carry, is a
/// derivation defect — refused, never silently dropped. Position-0
/// statements (the opening email's baseline) carry no value_refs by
/// the compile rule, so they correctly mint no rows.
/// The value-table entry a reference names: ISO dates, verbatim text,
/// or numbers by (thread, key, position). A dangling reference is a
/// derivation defect and fails loudly — the manifest write and the
/// HTML door check share this resolution.
pub(crate) fn resolved_value<'w>(
    world: &'w World,
    value_ref: &ValueRef,
) -> Result<&'w TypedValue, ManifestError> {
    let entries: HashMap<(&str, &str, usize), &TypedValue> = world
        .value_tables
        .iter()
        .flat_map(|table| {
            table.positions.iter().map(move |entry| {
                (
                    (table.thread.as_str(), table.key.as_str(), entry.position),
                    &entry.value,
                )
            })
        })
        .collect();
    entries
        .get(&(
            value_ref.thread.as_str(),
            value_ref.key.as_str(),
            value_ref.position,
        ))
        .copied()
        .ok_or_else(|| ManifestError::Dangling {
            what: "value table entry",
            id: format!(
                "{}/{}@{}",
                value_ref.thread, value_ref.key, value_ref.position
            ),
        })
}

fn insert_fact_gold(
    conn: &Connection,
    world: &World,
    thread_ids: &HashSet<&str>,
) -> Result<(), ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO fact_gold (email_id, thread_id, position, key, kind, value)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for email in &world.emails {
        for value_ref in &email.value_refs {
            if !thread_ids.contains(value_ref.thread.as_str()) {
                return Err(ManifestError::Dangling {
                    what: "thread",
                    id: value_ref.thread.clone(),
                });
            }
            let value = resolved_value(world, value_ref)?;
            stmt.execute(params![
                email.id,
                value_ref.thread,
                value_ref.position as i64,
                value_ref.key,
                value.kind(),
                value.canonical()
            ])?;
        }
    }
    Ok(())
}

fn insert_queries(conn: &Connection, world: &World) -> Result<usize, ManifestError> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO queries (id, question, lookup_rule, tie_break, expected_refusal, answer_shape, drawer)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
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
            shape,
            query.drawer as i64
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
