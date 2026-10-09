use super::{error, warn, Ctx, Finding};
use crate::schema::{LookupStep, ProjectField, TieBreakRule};

/// The lookup DSL must resolve structurally against the world file so the
/// downstream scorer can execute every query deterministically against the
/// manifest. Expected answers are always DERIVED, never hand-authored.
pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for query in &ctx.world.queries {
        if query.lookup.steps.is_empty() {
            findings.push(error(
                "query-empty",
                query.id.as_str(),
                format!("{} has no lookup steps", query.id),
            ));
            continue;
        }
        // The refusal marker must match reality: a query marked
        // expected_refusal must tempt the scorer toward a trap, and an
        // unmarked query must never resolve to one (extracting a trap
        // is a scored false positive). A lookup reaches a trap either by
        // resolving its alias or by sender_of on an email it sends.
        // A marked query may also be a presupposition refusal — the
        // value_at bait asks for a table the world never carried — so
        // the bait check accepts both shapes; the false-positive
        // direction keeps the strict trap-only rule.
        let resolves_trap = query.lookup.steps.iter().any(|step| match step {
            LookupStep::ResolveAlias { form } => resolve_alias(ctx, form).iter().any(|entity| {
                ctx.people
                    .get(entity.as_str())
                    .is_some_and(|person| person.trap)
            }),
            LookupStep::SenderOf { email } => ctx
                .emails
                .get(email.as_str())
                .and_then(|email| email.sender.person.as_deref())
                .is_some_and(|person_id| {
                    ctx.people.get(person_id).is_some_and(|person| person.trap)
                }),
            _ => false,
        });
        let presupposition_bait = query.lookup.steps.iter().any(|step| match step {
            LookupStep::ValueAt { thread, key, .. } => !ctx
                .world
                .value_tables
                .iter()
                .any(|table| &table.thread == thread && &table.key == key),
            _ => false,
        });
        if query.expected_refusal && !(resolves_trap || presupposition_bait) {
            findings.push(error(
                "query-refusal",
                query.id.as_str(),
                format!(
                    "{} is marked expected_refusal but resolves no trap entity and no presupposition bait",
                    query.id
                ),
            ));
        }
        if !query.expected_refusal && resolves_trap {
            findings.push(error(
                "query-refusal",
                query.id.as_str(),
                format!(
                    "{} resolves a trap entity without expected_refusal: extracting it is a scored false positive",
                    query.id
                ),
            ));
        }
        let mut ambiguous: Option<String> = None;
        // Whether the running value is a list of emails: the state the
        // email-set steps (before_date, after_date, latest_by_date)
        // statically require.
        let mut email_set = false;
        // Whether the running value is a single email: the state
        // sender_of_current (the bridge hop) statically requires.
        let mut email_single = false;
        for step in &query.lookup.steps {
            match step {
                LookupStep::ResolveAlias { form } => match resolve_alias(ctx, form).len() {
                    0 => findings.push(error(
                        "query-ref",
                        format!("{}/{}", query.id, form),
                        format!("{} resolves alias '{form}' against no entity", query.id),
                    )),
                    1 => {}
                    _ => ambiguous = Some(form.clone()),
                },
                LookupStep::Project { fields } => {
                    if fields.is_empty() {
                        findings.push(error(
                            "query-ref",
                            query.id.as_str(),
                            format!("{} has an empty project step", query.id),
                        ));
                    }
                }
                LookupStep::SenderOf { email } => {
                    if !ctx.emails.contains_key(email.as_str()) {
                        findings.push(error(
                            "query-ref",
                            format!("{}/{email}", query.id),
                            format!("{} sender_of references unknown email {email}", query.id),
                        ));
                    }
                }
                LookupStep::EmailsOfMatter { matter } => {
                    if !ctx.matters.contains_key(matter.as_str()) {
                        findings.push(error(
                            "query-ref",
                            format!("{}/{matter}", query.id),
                            format!(
                                "{} emails_of_matter references unknown matter {matter}",
                                query.id
                            ),
                        ));
                    }
                }
                LookupStep::ThreadsOfMatter { matter } => {
                    if !ctx.matters.contains_key(matter.as_str()) {
                        findings.push(error(
                            "query-ref",
                            format!("{}/{matter}", query.id),
                            format!(
                                "{} threads_of_matter references unknown matter {matter}",
                                query.id
                            ),
                        ));
                    }
                }
                LookupStep::ValueAt {
                    thread,
                    key,
                    position,
                } => {
                    let table = ctx
                        .world
                        .value_tables
                        .iter()
                        .find(|t| t.thread == *thread && t.key == *key);
                    match table {
                        // A missing table on an expected_refusal query
                        // is the presupposition bait itself, not a
                        // dangling reference — the refusal lane above
                        // already demands the bait shape.
                        None if query.expected_refusal => {}
                        None => findings.push(error(
                            "query-ref",
                            format!("{}/{key}", query.id),
                            format!(
                                "{} value_at references unknown table {thread}/{key}",
                                query.id
                            ),
                        )),
                        Some(table) => {
                            let max_position =
                                table.positions.last().map(|p| p.position).unwrap_or(0);
                            if *position > max_position {
                                findings.push(error(
                                    "query-ref",
                                    format!("{}/{key}", query.id),
                                    format!(
                                        "{} value_at position {position} exceeds table max {max_position}",
                                        query.id
                                    ),
                                ));
                            }
                        }
                    }
                }
                LookupStep::Count | LookupStep::FirstByDate => {}
                LookupStep::PeopleOfMatter { matter } => {
                    if !ctx.matters.contains_key(matter.as_str()) {
                        findings.push(error(
                            "query-ref",
                            format!("{}/{matter}", query.id),
                            format!(
                                "{} people_of_matter references unknown matter {matter}",
                                query.id
                            ),
                        ));
                    }
                }
                LookupStep::EmailsOfPerson { person } => {
                    if !ctx.people.contains_key(person.as_str()) {
                        findings.push(error(
                            "query-ref",
                            format!("{}/{person}", query.id),
                            format!(
                                "{} emails_of_person references unknown person {person}",
                                query.id
                            ),
                        ));
                    }
                }
                LookupStep::ValueChanged { thread, key } => {
                    let table = ctx
                        .world
                        .value_tables
                        .iter()
                        .find(|t| t.thread == *thread && t.key == *key);
                    match table {
                        None => findings.push(error(
                            "query-ref",
                            format!("{}/{key}", query.id),
                            format!(
                                "{} value_changed references unknown table {thread}/{key}",
                                query.id
                            ),
                        )),
                        Some(table) => match ctx.threads.get(thread.as_str()) {
                            None => findings.push(error(
                                "query-ref",
                                format!("{}/{key}", query.id),
                                format!(
                                    "{} value_changed references unknown thread {thread}",
                                    query.id
                                ),
                            )),
                            Some(thread) => {
                                for entry in &table.positions {
                                    if entry.position >= thread.emails.len() {
                                        findings.push(error(
                                            "query-ref",
                                            format!("{}/{key}", query.id),
                                            format!(
                                                "{} value_changed position {} is beyond thread {}'s {} emails",
                                                query.id,
                                                entry.position,
                                                thread.id,
                                                thread.emails.len()
                                            ),
                                        ));
                                    }
                                }
                            }
                        },
                    }
                }
                LookupStep::QuietSince { date } => {
                    check_date(&mut findings, query, "quiet_since", date)
                }
                LookupStep::BeforeDate { date } => {
                    check_date(&mut findings, query, "before_date", date)
                }
                LookupStep::AfterDate { date } => {
                    check_date(&mut findings, query, "after_date", date)
                }
                LookupStep::MentionsIn { email } => {
                    if !ctx.emails.contains_key(email.as_str()) {
                        findings.push(error(
                            "query-ref",
                            format!("{}/{email}", query.id),
                            format!("{} mentions_in references unknown email {email}", query.id),
                        ));
                    }
                }
                LookupStep::LatestByDate => {}
                LookupStep::SenderOfCurrent => {
                    require_email_single(&mut findings, query, step, email_single)
                }
            }
            email_set = match step {
                LookupStep::EmailsOfMatter { .. } | LookupStep::EmailsOfPerson { .. } => true,
                LookupStep::BeforeDate { .. } | LookupStep::AfterDate { .. } => {
                    require_email_set(&mut findings, query, step, email_set);
                    email_set
                }
                LookupStep::LatestByDate => {
                    require_email_set(&mut findings, query, step, email_set);
                    false
                }
                _ => false,
            };
            email_single = match step {
                LookupStep::FirstByDate | LookupStep::LatestByDate => true,
                LookupStep::SenderOfCurrent => email_single,
                _ => false,
            };
        }
        if let Some(form) = ambiguous {
            if query.tie_break.rule == TieBreakRule::None {
                findings.push(error(
                    "query-ambiguous",
                    format!("{}/{form}", query.id),
                    format!(
                        "{}: alias '{form}' matches multiple entities; tie_break.rule must not be none",
                        query.id
                    ),
                ));
            }
        }
        if query.tie_break.rule == TieBreakRule::Explicit {
            let entity = query
                .tie_break
                .entity
                .as_deref()
                .filter(|id| ctx.people.contains_key(*id) || ctx.orgs.contains_key(*id));
            if entity.is_none() {
                findings.push(error(
                    "query-ref",
                    query.id.as_str(),
                    format!(
                        "{} tie_break is explicit but names no existing entity ({:?})",
                        query.id, query.tie_break.entity
                    ),
                ));
            }
        }
        findings.extend(answer_shape(query));
    }
    findings
}

fn answer_shape(query: &crate::schema::Query) -> Vec<Finding> {
    let mut findings = Vec::new();
    let Some(shape) = &query.answer_shape else {
        return findings;
    };
    // The shape describes what the FINAL step yields: projected fields,
    // or the scalar a terminal step produces (count, value-at, an email
    // id from first/latest-by-date). List-yielding steps (the *_of_*
    // sources, the date filters, quiet_since, mentions_in) carry their
    // items' conventional keys and declare no shape.
    let allowed: Vec<String> = match query.lookup.steps.last() {
        Some(LookupStep::Project { fields }) => fields.iter().map(field_name).collect(),
        Some(LookupStep::Count) => vec!["count".to_string()],
        Some(LookupStep::ValueAt { .. }) => vec!["value".to_string()],
        Some(LookupStep::FirstByDate | LookupStep::LatestByDate) => vec!["email".to_string()],
        _ => Vec::new(),
    };
    if allowed.is_empty() {
        findings.push(warn(
            "query-shape",
            query.id.as_str(),
            format!(
                "{} declares answer_shape but its lookup's final step yields no fields",
                query.id
            ),
        ));
        return findings;
    }
    for key in shape.keys() {
        if !allowed.contains(key) {
            findings.push(error(
                "query-shape",
                format!("{}/{key}", query.id),
                format!(
                    "{} answer_shape key '{key}' is not among the answer fields {}",
                    query.id,
                    allowed.join(", ")
                ),
            ));
        }
    }
    findings
}

fn field_name(field: &ProjectField) -> String {
    match field {
        ProjectField::Name => "name",
        ProjectField::Organization => "organization",
        ProjectField::Role => "role",
    }
    .to_string()
}

/// Date parameters anchor at midnight UTC of a YYYY-MM-DD day.
fn check_date(findings: &mut Vec<Finding>, query: &crate::schema::Query, op: &str, date: &str) {
    if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() {
        findings.push(error(
            "query-ref",
            format!("{}/{date}", query.id),
            format!("{} {op} date '{date}' is not a YYYY-MM-DD date", query.id),
        ));
    }
}

/// The email-set steps consume the preceding step's email list;
/// anything else before them can never feed one.
fn require_email_set(
    findings: &mut Vec<Finding>,
    query: &crate::schema::Query,
    step: &LookupStep,
    email_set: bool,
) {
    if !email_set {
        let op = match step {
            LookupStep::BeforeDate { .. } => "before_date",
            LookupStep::AfterDate { .. } => "after_date",
            LookupStep::LatestByDate => "latest_by_date",
            _ => unreachable!("only email-set steps are checked"),
        };
        findings.push(error(
            "query-chain",
            format!("{}/{op}", query.id),
            format!(
                "{} {op} needs a preceding email-list step (emails_of_matter, emails_of_person, before_date, after_date)",
                query.id
            ),
        ));
    }
}

/// The bridge hop consumes the preceding step's single email; a chain
/// that never reduced a list to one email can never feed it.
fn require_email_single(
    findings: &mut Vec<Finding>,
    query: &crate::schema::Query,
    _step: &LookupStep,
    email_single: bool,
) {
    if !email_single {
        findings.push(error(
            "query-chain",
            format!("{}/sender_of_current", query.id),
            format!(
                "{} sender_of_current needs a preceding first_by_date or latest_by_date step",
                query.id
            ),
        ));
    }
}

/// Case-insensitive match over alias forms, canonical names, and addresses.
fn resolve_alias(ctx: &Ctx, form: &str) -> Vec<String> {
    let needle = form.to_lowercase();
    let mut matches = Vec::new();
    for person in &ctx.world.cast.people {
        let mut names = person
            .aliases
            .iter()
            .map(|a| a.form.as_str())
            .chain([person.canonical.name.as_str()])
            .chain(person.addresses.iter().map(String::as_str));
        if names.any(|n| n.to_lowercase() == needle) {
            matches.push(person.id.clone());
        }
    }
    for org in &ctx.world.cast.organizations {
        let mut names = org
            .aliases
            .iter()
            .map(|a| a.form.as_str())
            .chain([org.name.as_str()])
            .chain(org.addresses.iter().map(String::as_str));
        if names.any(|n| n.to_lowercase() == needle) {
            matches.push(org.id.clone());
        }
    }
    matches
}
