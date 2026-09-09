//! Deterministic executor for the query lookup DSL plus the answer-key
//! gate: every world query must resolve against world-derived views, so
//! manifest answer derivation and scoring can trust the lookups.

use crate::schema::{
    Email, Lookup, LookupStep, Matter, Organization, Person, ProjectField, Query, TieBreak,
    TieBreakRule, ValueTable, World,
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// World state indexed once for lookup execution. Pure derivation of
/// `&World`; no ambient state.
#[derive(Debug)]
pub struct Views {
    people: HashMap<String, Person>,
    orgs: HashMap<String, Organization>,
    emails: HashMap<String, Email>,
    email_order: Vec<String>,
    threads: HashSet<String>,
    matters: HashMap<String, Matter>,
    value_tables: HashMap<(String, String), ValueTable>,
    alias_index: HashMap<String, Vec<String>>,
}

impl Views {
    pub fn from_world(world: &World) -> Self {
        let mut alias_index: HashMap<String, Vec<String>> = HashMap::new();
        for person in &world.cast.people {
            for surface in person_surfaces(person) {
                alias_index
                    .entry(surface.to_owned())
                    .or_default()
                    .push(person.id.clone());
            }
        }
        for org in &world.cast.organizations {
            for surface in org_surfaces(org) {
                alias_index
                    .entry(surface.to_owned())
                    .or_default()
                    .push(org.id.clone());
            }
        }
        Views {
            people: world
                .cast
                .people
                .iter()
                .cloned()
                .map(|person| (person.id.clone(), person))
                .collect(),
            orgs: world
                .cast
                .organizations
                .iter()
                .cloned()
                .map(|org| (org.id.clone(), org))
                .collect(),
            emails: world
                .emails
                .iter()
                .cloned()
                .map(|email| (email.id.clone(), email))
                .collect(),
            email_order: world.emails.iter().map(|email| email.id.clone()).collect(),
            threads: world
                .threads
                .iter()
                .map(|thread| thread.id.clone())
                .collect(),
            matters: world
                .matters
                .iter()
                .cloned()
                .map(|matter| (matter.id.clone(), matter))
                .collect(),
            value_tables: world
                .value_tables
                .iter()
                .map(|table| ((table.thread.clone(), table.key.clone()), table.clone()))
                .collect(),
            alias_index,
        }
    }
}

/// Distinct alias surfaces of a person: alias forms, canonical name, and
/// addresses (one entity pushes its id once per distinct form).
fn person_surfaces(person: &Person) -> HashSet<&str> {
    let mut surfaces: HashSet<&str> = person.aliases.iter().map(|a| a.form.as_str()).collect();
    surfaces.insert(person.canonical.name.as_str());
    surfaces.extend(person.addresses.iter().map(String::as_str));
    surfaces
}

fn org_surfaces(org: &Organization) -> HashSet<&str> {
    let mut surfaces: HashSet<&str> = org.aliases.iter().map(|a| a.form.as_str()).collect();
    surfaces.insert(org.name.as_str());
    surfaces.extend(org.addresses.iter().map(String::as_str));
    surfaces
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// Entity id (person or organization).
    Entity(String),
    /// Email id.
    Email(String),
    /// Thread id.
    Thread(String),
    Count(usize),
    /// Value-table value.
    Str(String),
    /// Project output: "name"/"organization"/"role" -> rendered value.
    Fields(BTreeMap<String, String>),
    List(Vec<Value>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupError {
    UnresolvableAlias {
        form: String,
    },
    /// Dangling email/matter/thread/entity/value_table reference.
    UnknownRef {
        what: &'static str,
        id: String,
    },
    NoValueAt {
        thread: String,
        key: String,
        position: usize,
    },
    StepMismatch {
        step: &'static str,
        got: &'static str,
    },
    AmbiguousAlias {
        form: String,
        candidates: Vec<String>,
    },
    /// Resolution reached a trap entity: for expected_refusal queries
    /// this error IS the answer key.
    TrapResolved {
        entity: String,
    },
}

impl std::fmt::Display for LookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LookupError::UnresolvableAlias { form } => {
                write!(f, "alias '{form}' resolves against no entity")
            }
            LookupError::UnknownRef { what, id } => write!(f, "unknown {what} '{id}'"),
            LookupError::NoValueAt {
                thread,
                key,
                position,
            } => {
                write!(
                    f,
                    "no '{key}' value at position {position} in thread {thread}"
                )
            }
            LookupError::StepMismatch { step, got } => write!(f, "{step} cannot consume {got}"),
            LookupError::AmbiguousAlias { form, candidates } => write!(
                f,
                "alias '{form}' matches multiple entities: {}",
                candidates.join(", ")
            ),
            LookupError::TrapResolved { entity } => write!(f, "resolved trap entity {entity}"),
        }
    }
}

impl std::error::Error for LookupError {}

/// Execute a lookup left to right: source steps (resolve_alias,
/// sender_of, *_of_matter, value_at) ignore the incoming value;
/// transforming steps (project, count, first_by_date) consume it.
/// Reaching a trap entity short-circuits the chain: TrapResolved is the
/// refusal answer, later steps never run.
pub fn exec(views: &Views, lookup: &Lookup, tie_break: &TieBreak) -> Result<Value, LookupError> {
    let mut current: Option<Value> = None;
    for step in &lookup.steps {
        current = Some(apply_step(views, step, current, tie_break)?);
    }
    current.ok_or(LookupError::StepMismatch {
        step: "lookup",
        got: "no steps",
    })
}

fn apply_step(
    views: &Views,
    step: &LookupStep,
    input: Option<Value>,
    tie_break: &TieBreak,
) -> Result<Value, LookupError> {
    match step {
        LookupStep::ResolveAlias { form } => resolve_alias(views, form, tie_break),
        LookupStep::Project { fields } => project(views, input, fields),
        LookupStep::SenderOf { email } => sender_of(views, email),
        LookupStep::EmailsOfMatter { matter } => emails_of_matter(views, matter),
        LookupStep::ThreadsOfMatter { matter } => threads_of_matter(views, matter),
        LookupStep::ValueAt {
            thread,
            key,
            position,
        } => value_at(views, thread, key, *position),
        LookupStep::Count => count(input),
        LookupStep::FirstByDate => first_by_date(views, input),
    }
}

fn resolve_alias(views: &Views, form: &str, tie_break: &TieBreak) -> Result<Value, LookupError> {
    let candidates = views.alias_index.get(form).cloned().unwrap_or_default();
    match candidates.as_slice() {
        [] => Err(LookupError::UnresolvableAlias {
            form: form.to_owned(),
        }),
        [entity] => resolve_entity(views, entity),
        many => {
            let chosen = (tie_break.rule == TieBreakRule::Explicit)
                .then_some(tie_break.entity.as_deref())
                .flatten()
                .filter(|entity| many.iter().any(|candidate| candidate.as_str() == *entity));
            match chosen {
                Some(entity) => resolve_entity(views, entity),
                None => Err(LookupError::AmbiguousAlias {
                    form: form.to_owned(),
                    candidates: many.to_vec(),
                }),
            }
        }
    }
}

fn resolve_entity(views: &Views, id: &str) -> Result<Value, LookupError> {
    if let Some(person) = views.people.get(id) {
        if person.trap {
            return Err(LookupError::TrapResolved {
                entity: id.to_owned(),
            });
        }
        return Ok(Value::Entity(id.to_owned()));
    }
    if views.orgs.contains_key(id) {
        return Ok(Value::Entity(id.to_owned()));
    }
    Err(LookupError::UnknownRef {
        what: "entity",
        id: id.to_owned(),
    })
}

fn sender_of(views: &Views, email_id: &str) -> Result<Value, LookupError> {
    let email = email_ref(views, email_id)?;
    let sender = email
        .sender
        .person
        .as_deref()
        .or(email.sender.organization.as_deref())
        .ok_or_else(|| LookupError::UnknownRef {
            what: "participant",
            id: email_id.to_owned(),
        })?;
    resolve_entity(views, sender)
}

fn email_ref<'a>(views: &'a Views, id: &str) -> Result<&'a Email, LookupError> {
    views.emails.get(id).ok_or_else(|| LookupError::UnknownRef {
        what: "email",
        id: id.to_owned(),
    })
}

/// Emails of a matter in world-emails order, deduped by construction;
/// a dangling matter->email link is an error, never a silent drop.
fn emails_of_matter(views: &Views, matter_id: &str) -> Result<Value, LookupError> {
    let matter = views
        .matters
        .get(matter_id)
        .ok_or_else(|| LookupError::UnknownRef {
            what: "matter",
            id: matter_id.to_owned(),
        })?;
    let mut joined: HashSet<&str> = HashSet::new();
    for link in &matter.emails {
        email_ref(views, &link.email)?;
        joined.insert(link.email.as_str());
    }
    Ok(Value::List(
        views
            .email_order
            .iter()
            .filter(|id| joined.contains(id.as_str()))
            .map(|id| Value::Email(id.clone()))
            .collect(),
    ))
}

fn threads_of_matter(views: &Views, matter_id: &str) -> Result<Value, LookupError> {
    let matter = views
        .matters
        .get(matter_id)
        .ok_or_else(|| LookupError::UnknownRef {
            what: "matter",
            id: matter_id.to_owned(),
        })?;
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for thread_id in &matter.threads {
        if !views.threads.contains(thread_id.as_str()) {
            return Err(LookupError::UnknownRef {
                what: "thread",
                id: thread_id.clone(),
            });
        }
        if seen.insert(thread_id.as_str()) {
            out.push(Value::Thread(thread_id.clone()));
        }
    }
    Ok(Value::List(out))
}

fn value_at(views: &Views, thread: &str, key: &str, position: usize) -> Result<Value, LookupError> {
    let table = views
        .value_tables
        .get(&(thread.to_owned(), key.to_owned()))
        .ok_or_else(|| LookupError::UnknownRef {
            what: "value_table",
            id: format!("{thread}/{key}"),
        })?;
    table
        .positions
        .iter()
        .find(|entry| entry.position == position)
        .map(|entry| Value::Str(entry.value.clone()))
        .ok_or_else(|| LookupError::NoValueAt {
            thread: thread.to_owned(),
            key: key.to_owned(),
            position,
        })
}

fn count(input: Option<Value>) -> Result<Value, LookupError> {
    match input {
        Some(Value::List(items)) => Ok(Value::Count(items.len())),
        Some(value) => Err(LookupError::StepMismatch {
            step: "count",
            got: value_kind(&value),
        }),
        None => Err(LookupError::StepMismatch {
            step: "count",
            got: "nothing",
        }),
    }
}

fn first_by_date(views: &Views, input: Option<Value>) -> Result<Value, LookupError> {
    let items = match input {
        Some(Value::List(items)) => items,
        Some(value) => {
            return Err(LookupError::StepMismatch {
                step: "first_by_date",
                got: value_kind(&value),
            })
        }
        None => {
            return Err(LookupError::StepMismatch {
                step: "first_by_date",
                got: "nothing",
            })
        }
    };
    let mut earliest: Option<(String, chrono::DateTime<chrono::Utc>)> = None;
    for item in items {
        let Value::Email(id) = item else {
            return Err(LookupError::StepMismatch {
                step: "first_by_date",
                got: "list",
            });
        };
        let date = email_ref(views, &id)?.date;
        let better = earliest
            .as_ref()
            .is_none_or(|(_, earliest_date)| date < *earliest_date);
        if better {
            earliest = Some((id, date));
        }
    }
    earliest
        .map(|(id, _)| Value::Email(id))
        .ok_or(LookupError::StepMismatch {
            step: "first_by_date",
            got: "empty list",
        })
}

fn project(
    views: &Views,
    input: Option<Value>,
    fields: &[ProjectField],
) -> Result<Value, LookupError> {
    let entity_id = match input {
        Some(Value::Entity(id)) => id,
        Some(value) => {
            return Err(LookupError::StepMismatch {
                step: "project",
                got: value_kind(&value),
            })
        }
        None => {
            return Err(LookupError::StepMismatch {
                step: "project",
                got: "nothing",
            })
        }
    };
    let rendered = fields
        .iter()
        .map(|field| Ok((field_key(field), render_field(views, &entity_id, field)?)))
        .collect::<Result<BTreeMap<_, _>, LookupError>>()?;
    Ok(Value::Fields(rendered))
}

fn field_key(field: &ProjectField) -> String {
    match field {
        ProjectField::Name => "name",
        ProjectField::Organization => "organization",
        ProjectField::Role => "role",
    }
    .to_owned()
}

/// Projection is total: an absent organization or role renders as the
/// empty string so every requested field is present in the output.
fn render_field(
    views: &Views,
    entity_id: &str,
    field: &ProjectField,
) -> Result<String, LookupError> {
    if let Some(person) = views.people.get(entity_id) {
        return match field {
            ProjectField::Name => Ok(person.canonical.name.clone()),
            ProjectField::Role => Ok(person.canonical.role.clone().unwrap_or_default()),
            ProjectField::Organization => match person.canonical.organization.as_deref() {
                Some(org_id) => views
                    .orgs
                    .get(org_id)
                    .map(|org| org.name.clone())
                    .ok_or_else(|| LookupError::UnknownRef {
                        what: "organization",
                        id: org_id.to_owned(),
                    }),
                None => Ok(String::new()),
            },
        };
    }
    let org = views
        .orgs
        .get(entity_id)
        .ok_or_else(|| LookupError::UnknownRef {
            what: "entity",
            id: entity_id.to_owned(),
        })?;
    Ok(match field {
        ProjectField::Name => org.name.clone(),
        ProjectField::Organization | ProjectField::Role => String::new(),
    })
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Entity(_) => "entity",
        Value::Email(_) => "email",
        Value::Thread(_) => "thread",
        Value::Count(_) => "count",
        Value::Str(_) => "string",
        Value::Fields(_) => "fields",
        Value::List(_) => "list",
    }
}

/// The answer-key gate: every query's lookup must resolve. For
/// expected_refusal queries TrapResolved is the pass; anything else is
/// a failure. Returns one human-readable line per failing query; an
/// empty vec means the gate passes.
pub fn answer_key_gate(world: &World) -> Vec<String> {
    let views = Views::from_world(world);
    world
        .queries
        .iter()
        .filter_map(|query| gate_failure(query, exec(&views, &query.lookup, &query.tie_break)))
        .collect()
}

fn gate_failure(query: &Query, outcome: Result<Value, LookupError>) -> Option<String> {
    let prefix = format!("{} {}", query.id, question_prefix(&query.question));
    match outcome {
        Ok(_) if !query.expected_refusal => None,
        Ok(_) => Some(format!(
            "{prefix}: expected a refusal but the lookup resolved"
        )),
        Err(LookupError::TrapResolved { .. }) if query.expected_refusal => None,
        Err(LookupError::TrapResolved { entity }) => Some(format!(
            "{prefix}: resolved trap entity {entity} without expected_refusal"
        )),
        Err(error) => Some(format!("{prefix}: {error}")),
    }
}

fn question_prefix(question: &str) -> String {
    const LIMIT: usize = 48;
    if question.chars().count() > LIMIT {
        let cut: String = question.chars().take(LIMIT).collect();
        format!("{cut}…")
    } else {
        question.to_owned()
    }
}
