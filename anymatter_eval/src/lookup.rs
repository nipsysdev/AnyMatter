//! Deterministic executor for the query lookup DSL plus the answer-key
//! gate: every world query must resolve against world-derived views, so
//! manifest answer derivation and scoring can trust the lookups.

use crate::schema::{
    Email, Lookup, LookupStep, Matter, Organization, Person, ProjectField, Query, TieBreak,
    TieBreakRule, ValueTable, World,
};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The data access the lookup steps run against. The world-backed
/// [`Views`] and the manifest's SQLite reader implement it, so both
/// executors share one step semantics and answers cannot drift between
/// the world and the frozen manifest.
pub trait LookupSource {
    /// Entity ids an exact surface form resolves to, in cast order.
    fn alias_candidates(&self, form: &str) -> Vec<String>;
    /// None when the id is neither a person nor an organization.
    fn entity_kind(&self, id: &str) -> Option<EntityKind>;
    /// Only called for ids that resolved to a person.
    fn person_trap(&self, id: &str) -> bool;
    /// Sender entity id, or None when the email names no participant.
    /// Errors when the email id is unknown.
    fn email_sender(&self, email_id: &str) -> Result<Option<String>, LookupError>;
    /// Emails of a matter in corpus order, deduped; errors on unknown
    /// matter or dangling email link.
    fn matter_emails(&self, matter_id: &str) -> Result<Vec<String>, LookupError>;
    /// Threads of a matter in listed order, deduped; errors on unknown
    /// matter or dangling thread link.
    fn matter_threads(&self, matter_id: &str) -> Result<Vec<String>, LookupError>;
    /// (position, value) entries sorted by position; None when the
    /// thread carries no such table.
    fn value_entries(&self, thread: &str, key: &str) -> Option<Vec<(usize, String)>>;
    /// Errors when the email id is unknown.
    fn email_date(&self, email_id: &str) -> Result<chrono::DateTime<chrono::Utc>, LookupError>;
    /// Canonical projection fields; None when the entity is unknown.
    fn projection(&self, id: &str) -> Option<Projection>;
    /// Organization display name; None when the org id is unknown.
    fn organization_name(&self, org_id: &str) -> Option<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityKind {
    Person,
    Organization,
}

/// The fields `project` renders. `role` and `organization` are
/// person-only; organizations leave them None and the executor renders
/// them as empty strings.
#[derive(Debug, Clone)]
pub struct Projection {
    pub name: String,
    pub role: Option<String>,
    /// Organization entity id, resolved to its name by the executor.
    pub organization: Option<String>,
}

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
        for entity_id in world
            .cast
            .people
            .iter()
            .map(|person| person.id.as_str())
            .chain(world.cast.organizations.iter().map(|org| org.id.as_str()))
        {
            for surface in crate::generate::compile::entity_surfaces(world, entity_id, true) {
                alias_index
                    .entry(surface)
                    .or_default()
                    .push(entity_id.to_owned());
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

impl LookupSource for Views {
    fn alias_candidates(&self, form: &str) -> Vec<String> {
        self.alias_index.get(form).cloned().unwrap_or_default()
    }

    fn entity_kind(&self, id: &str) -> Option<EntityKind> {
        if self.people.contains_key(id) {
            Some(EntityKind::Person)
        } else if self.orgs.contains_key(id) {
            Some(EntityKind::Organization)
        } else {
            None
        }
    }

    fn person_trap(&self, id: &str) -> bool {
        self.people.get(id).is_some_and(|person| person.trap)
    }

    fn email_sender(&self, email_id: &str) -> Result<Option<String>, LookupError> {
        let email = email_ref(self, email_id)?;
        Ok(email
            .sender
            .person
            .clone()
            .or_else(|| email.sender.organization.clone()))
    }

    fn matter_emails(&self, matter_id: &str) -> Result<Vec<String>, LookupError> {
        let matter = matter_ref(self, matter_id)?;
        let mut joined: HashSet<&str> = HashSet::new();
        for link in &matter.emails {
            email_ref(self, &link.email)?;
            joined.insert(link.email.as_str());
        }
        Ok(self
            .email_order
            .iter()
            .filter(|id| joined.contains(id.as_str()))
            .cloned()
            .collect())
    }

    fn matter_threads(&self, matter_id: &str) -> Result<Vec<String>, LookupError> {
        let matter = matter_ref(self, matter_id)?;
        let mut out = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for thread_id in &matter.threads {
            if !self.threads.contains(thread_id.as_str()) {
                return Err(LookupError::UnknownRef {
                    what: "thread",
                    id: thread_id.clone(),
                });
            }
            if seen.insert(thread_id.as_str()) {
                out.push(thread_id.clone());
            }
        }
        Ok(out)
    }

    fn value_entries(&self, thread: &str, key: &str) -> Option<Vec<(usize, String)>> {
        self.value_tables
            .get(&(thread.to_owned(), key.to_owned()))
            .map(|table| {
                table
                    .positions
                    .iter()
                    .map(|entry| (entry.position, entry.value.clone()))
                    .collect()
            })
    }

    fn email_date(&self, email_id: &str) -> Result<chrono::DateTime<chrono::Utc>, LookupError> {
        Ok(email_ref(self, email_id)?.date)
    }

    fn projection(&self, id: &str) -> Option<Projection> {
        if let Some(person) = self.people.get(id) {
            return Some(Projection {
                name: person.canonical.name.clone(),
                role: person.canonical.role.clone(),
                organization: person.canonical.organization.clone(),
            });
        }
        self.orgs.get(id).map(|org| Projection {
            name: org.name.clone(),
            role: None,
            organization: None,
        })
    }

    fn organization_name(&self, org_id: &str) -> Option<String> {
        self.orgs.get(org_id).map(|org| org.name.clone())
    }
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
pub fn exec<S: LookupSource + ?Sized>(
    source: &S,
    lookup: &Lookup,
    tie_break: &TieBreak,
) -> Result<Value, LookupError> {
    let mut current: Option<Value> = None;
    for step in &lookup.steps {
        current = Some(apply_step(source, step, current, tie_break)?);
    }
    current.ok_or(LookupError::StepMismatch {
        step: "lookup",
        got: "no steps",
    })
}

/// One step of [`exec`], exposed so manifest answer derivation can run
/// a chain stepwise and blame the exact failing step.
pub(crate) fn apply_step<S: LookupSource + ?Sized>(
    source: &S,
    step: &LookupStep,
    input: Option<Value>,
    tie_break: &TieBreak,
) -> Result<Value, LookupError> {
    match step {
        LookupStep::ResolveAlias { form } => resolve_alias(source, form, tie_break),
        LookupStep::Project { fields } => project(source, input, fields),
        LookupStep::SenderOf { email } => sender_of(source, email),
        LookupStep::EmailsOfMatter { matter } => emails_of_matter(source, matter),
        LookupStep::ThreadsOfMatter { matter } => threads_of_matter(source, matter),
        LookupStep::ValueAt {
            thread,
            key,
            position,
        } => value_at(source, thread, key, *position),
        LookupStep::Count => count(input),
        LookupStep::FirstByDate => first_by_date(source, input),
    }
}

fn resolve_alias<S: LookupSource + ?Sized>(
    source: &S,
    form: &str,
    tie_break: &TieBreak,
) -> Result<Value, LookupError> {
    let candidates = source.alias_candidates(form);
    match candidates.as_slice() {
        [] => Err(LookupError::UnresolvableAlias {
            form: form.to_owned(),
        }),
        [entity] => resolve_entity(source, entity),
        many => {
            let chosen = (tie_break.rule == TieBreakRule::Explicit)
                .then_some(tie_break.entity.as_deref())
                .flatten()
                .filter(|entity| many.iter().any(|candidate| candidate.as_str() == *entity));
            match chosen {
                Some(entity) => resolve_entity(source, entity),
                None => Err(LookupError::AmbiguousAlias {
                    form: form.to_owned(),
                    candidates: many.to_vec(),
                }),
            }
        }
    }
}

fn resolve_entity<S: LookupSource + ?Sized>(source: &S, id: &str) -> Result<Value, LookupError> {
    match source.entity_kind(id) {
        Some(EntityKind::Person) if source.person_trap(id) => Err(LookupError::TrapResolved {
            entity: id.to_owned(),
        }),
        Some(_) => Ok(Value::Entity(id.to_owned())),
        None => Err(LookupError::UnknownRef {
            what: "entity",
            id: id.to_owned(),
        }),
    }
}

fn sender_of<S: LookupSource + ?Sized>(source: &S, email_id: &str) -> Result<Value, LookupError> {
    let sender = source
        .email_sender(email_id)?
        .ok_or_else(|| LookupError::UnknownRef {
            what: "participant",
            id: email_id.to_owned(),
        })?;
    resolve_entity(source, &sender)
}

fn email_ref<'a>(source: &'a Views, id: &str) -> Result<&'a Email, LookupError> {
    source
        .emails
        .get(id)
        .ok_or_else(|| LookupError::UnknownRef {
            what: "email",
            id: id.to_owned(),
        })
}

fn matter_ref<'a>(views: &'a Views, id: &str) -> Result<&'a Matter, LookupError> {
    views
        .matters
        .get(id)
        .ok_or_else(|| LookupError::UnknownRef {
            what: "matter",
            id: id.to_owned(),
        })
}

/// Emails of a matter in world-emails order, deduped by construction;
/// a dangling matter->email link is an error, never a silent drop.
fn emails_of_matter<S: LookupSource + ?Sized>(
    source: &S,
    matter_id: &str,
) -> Result<Value, LookupError> {
    Ok(Value::List(
        source
            .matter_emails(matter_id)?
            .into_iter()
            .map(Value::Email)
            .collect(),
    ))
}

fn threads_of_matter<S: LookupSource + ?Sized>(
    source: &S,
    matter_id: &str,
) -> Result<Value, LookupError> {
    Ok(Value::List(
        source
            .matter_threads(matter_id)?
            .into_iter()
            .map(Value::Thread)
            .collect(),
    ))
}

/// Same range semantics as the compiler's `applicable_value`: the entry
/// with the greatest position at or before the queried one (a value
/// applies from its position until the next change). Only a query
/// preceding every entry has no value.
fn value_at<S: LookupSource + ?Sized>(
    source: &S,
    thread: &str,
    key: &str,
    position: usize,
) -> Result<Value, LookupError> {
    let entries = source
        .value_entries(thread, key)
        .ok_or_else(|| LookupError::UnknownRef {
            what: "value_table",
            id: format!("{thread}/{key}"),
        })?;
    entries
        .iter()
        .rfind(|(at, _)| *at <= position)
        .map(|(_, value)| Value::Str(value.clone()))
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

fn first_by_date<S: LookupSource + ?Sized>(
    source: &S,
    input: Option<Value>,
) -> Result<Value, LookupError> {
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
        let date = source.email_date(&id)?;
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

fn project<S: LookupSource + ?Sized>(
    source: &S,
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
        .map(|field| Ok((field_key(field), render_field(source, &entity_id, field)?)))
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
fn render_field<S: LookupSource + ?Sized>(
    source: &S,
    entity_id: &str,
    field: &ProjectField,
) -> Result<String, LookupError> {
    let Some(record) = source.projection(entity_id) else {
        return Err(LookupError::UnknownRef {
            what: "entity",
            id: entity_id.to_owned(),
        });
    };
    match field {
        ProjectField::Name => Ok(record.name),
        ProjectField::Role => Ok(record.role.unwrap_or_default()),
        ProjectField::Organization => match record.organization.as_deref() {
            Some(org_id) => {
                source
                    .organization_name(org_id)
                    .ok_or_else(|| LookupError::UnknownRef {
                        what: "organization",
                        id: org_id.to_owned(),
                    })
            }
            None => Ok(String::new()),
        },
    }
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
/// a failure. Strict-count evidence failures surface here too, so the
/// corpus pass reports them at generate time. Returns one
/// human-readable line per failure; an empty vec means the gate passes.
pub fn answer_key_gate(world: &World) -> Vec<String> {
    let views = Views::from_world(world);
    let mut lines: Vec<String> = world
        .queries
        .iter()
        .filter_map(|query| gate_failure(query, exec(&views, &query.lookup, &query.tie_break)))
        .collect();
    lines.extend(crate::lint::evidence::strict_count_evidence(world));
    lines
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
