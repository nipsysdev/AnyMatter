use super::display_name;
use super::filler::slot;
use super::vocabulary::short_matter_name as short_name;
use crate::schema::*;
use std::collections::HashMap;

pub(super) fn templated_queries(
    world: &World,
    french_target: Option<(String, String)>,
) -> Vec<Query> {
    const NO_TIE: TieBreak = TieBreak {
        rule: TieBreakRule::None,
        entity: None,
    };
    let mut queries = Vec::new();
    let mut query_index = 0;
    let mut push = |question: String,
                    steps: Vec<LookupStep>,
                    tie: TieBreak,
                    shape: Option<std::collections::BTreeMap<String, String>>,
                    expected_refusal: bool| {
        query_index += 1;
        queries.push(Query {
            id: format!("Q{query_index:02}"),
            question,
            lookup: Lookup { steps },
            tie_break: tie,
            answer_shape: shape,
            expected_refusal,
        });
    };
    let owner = world.cast.people.first().cloned();
    if let Some(owner) = &owner {
        let canonical = display_name(owner);
        push(
            format!("Who is {canonical}? Give their full name."),
            vec![
                LookupStep::ResolveAlias {
                    form: canonical.clone(),
                },
                LookupStep::Project {
                    fields: vec![ProjectField::Name],
                },
            ],
            NO_TIE,
            Some(shape(&[("name", "string")])),
            false,
        );
    }
    let collision: Vec<&Person> = world
        .cast
        .people
        .iter()
        .filter(|p| p.collision_group.is_some())
        .collect();
    if collision.len() >= 2 {
        let name = display_name(collision[0]);
        push(
            format!(
                "Which {name} works at {}?",
                collision[1]
                    .canonical
                    .organization
                    .as_ref()
                    .and_then(|id| world.cast.organizations.iter().find(|o| &o.id == id))
                    .map(|o| o.name.clone())
                    .unwrap_or_else(|| "the other organization".into())
            ),
            vec![
                LookupStep::ResolveAlias { form: name },
                LookupStep::Project {
                    fields: vec![ProjectField::Name, ProjectField::Organization],
                },
            ],
            TieBreak {
                rule: TieBreakRule::Explicit,
                entity: Some(collision[1].id.clone()),
            },
            Some(shape(&[("name", "string"), ("organization", "string")])),
            false,
        );
    }
    if let Some(matter) = world.matters.first() {
        push(
            format!("How many emails are about {}?", short_name(&matter.name)),
            vec![
                LookupStep::EmailsOfMatter {
                    matter: matter.id.clone(),
                },
                LookupStep::Count,
            ],
            NO_TIE,
            Some(shape(&[("count", "integer")])),
            false,
        );
    }
    if let Some(table) = world.value_tables.first() {
        let position = table.positions.last().map(|p| p.position).unwrap_or(0);
        // "in its thread" leaves an antecedent the mail never names;
        // the thread's first owning matter is the reference a reader
        // can actually resolve. The first listed owner of the
        // value-table's thread is the naming owner — deterministic via
        // the pinned fixture.
        let question = match world
            .matters
            .iter()
            .find(|matter| matter.threads.contains(&table.thread))
        {
            Some(owner) => format!(
                "What is the final {} in the {} thread?",
                table.key, owner.name
            ),
            None => format!("What is the final value of {} in its thread?", table.key),
        };
        push(
            question,
            vec![LookupStep::ValueAt {
                thread: table.thread.clone(),
                key: table.key.clone(),
                position,
            }],
            NO_TIE,
            Some(shape(&[("value", "string")])),
            false,
        );
    }
    // The richness set: earliest-email, receipt sender, thread span,
    // a mid-thread value, and one French-language question — every
    // lookup shape the downstream scorer must execute.
    if let Some(matter) = world.matters.first() {
        push(
            format!("Which email opened the {} work?", short_name(&matter.name)),
            vec![
                LookupStep::EmailsOfMatter {
                    matter: matter.id.clone(),
                },
                LookupStep::FirstByDate,
            ],
            NO_TIE,
            Some(shape(&[("email", "string")])),
            false,
        );
    }
    if let Some(receipt) = world.emails.iter().find(|e| {
        e.class == EmailClass::Transactional && !e.flags.spam && e.sender.person.is_none()
    }) {
        push(
            "Which organization issued the first receipt in the archive?".to_string(),
            vec![
                LookupStep::SenderOf {
                    email: receipt.id.clone(),
                },
                LookupStep::Project {
                    fields: vec![ProjectField::Name],
                },
            ],
            NO_TIE,
            Some(shape(&[("name", "string")])),
            false,
        );
    }
    if let Some(matter) = world.matters.get(1).or_else(|| world.matters.first()) {
        // The full matter name carries the disambiguating words the
        // short form strips — "annual report" separates this matter
        // from every other thread the short name admits.
        push(
            format!("How many threads does the {} span?", matter.name),
            vec![
                LookupStep::ThreadsOfMatter {
                    matter: matter.id.clone(),
                },
                LookupStep::Count,
            ],
            NO_TIE,
            Some(shape(&[("count", "integer")])),
            false,
        );
    }
    if let Some(table) = world.value_tables.iter().find(|t| t.positions.len() >= 2) {
        let position = table.positions[table.positions.len() - 2].position;
        push(
            format!(
                "What was the {} before its final change in the thread?",
                table.key
            ),
            vec![LookupStep::ValueAt {
                thread: table.thread.clone(),
                key: table.key.clone(),
                position,
            }],
            NO_TIE,
            Some(shape(&[("value", "string")])),
            false,
        );
    }
    if let Some((form, question)) = french_target {
        push(
            question,
            vec![
                LookupStep::ResolveAlias { form },
                LookupStep::Project {
                    fields: vec![ProjectField::Name, ProjectField::Organization],
                },
            ],
            NO_TIE,
            Some(shape(&[("name", "string"), ("organization", "string")])),
            false,
        );
    }
    let trap = world.cast.people.iter().find(|p| p.trap);
    if let Some(trap) = trap {
        let name = display_name(trap);
        push(
            format!("Who is {name}, mentioned in the newsletter?"),
            vec![
                LookupStep::ResolveAlias { form: name },
                LookupStep::Project {
                    fields: vec![ProjectField::Name],
                },
            ],
            NO_TIE,
            Some(shape(&[("name", "string")])),
            true,
        );
    }
    queries
}

/// Answer-shape map for a templated query: field name -> primitive type.
fn shape(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, kind)| (key.to_string(), kind.to_string()))
        .collect()
}

/// The French question's text is a fill slot minted here (the model
/// writes the question); the target francophone's roster name rides
/// along via the persona hints.
pub(super) fn mint_french_question(
    world: &World,
    persona_hints: &HashMap<String, String>,
    slots: &mut Vec<(String, String, String)>,
) -> Option<(String, String)> {
    let french_speaker = world
        .emails
        .iter()
        .find(|e| e.language == Language::Fr)
        .and_then(|e| e.sender.person.clone())
        .and_then(|id| {
            world
                .cast
                .people
                .iter()
                .find(|p| p.id == id && p.collision_group.is_none() && !p.trap)
                .cloned()
        })
        .map(|person| {
            (
                display_name(&person),
                persona_hints.get(&person.id).cloned().unwrap_or_default(),
            )
        });
    match french_speaker {
        Some((form, name)) if !name.is_empty() => Some((
            form,
            slot(
                slots,
                "question",
                &format!(
                    "a question in French asking who {name} is, in the exact pattern \"Qui est {name} ? Donnez son nom et son organisation.\""
                ),
            ),
        )),
        _ => None,
    }
}

/// Derive the coverage grid from the world itself: each stress case
/// resolves to the emails that actually carry it, or is omitted (the
/// coverage-case lint then names the honest gap).
pub(crate) fn derive_coverage(world: &World) -> Coverage {
    let mut cases = Vec::new();
    if let Some(esp) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Transactional)
    {
        cases.push(StressCase::EspReceiptMarketingFooter {
            email: esp.id.clone(),
        });
    }
    let mut by_address: HashMap<&str, Vec<&Email>> = HashMap::new();
    for email in &world.emails {
        by_address
            .entry(email.sender.address.as_str())
            .or_default()
            .push(email);
    }
    for emails in by_address.values() {
        let has = |class: EmailClass| emails.iter().any(|e| e.class == class);
        if has(EmailClass::Transactional)
            && has(EmailClass::Notification)
            && has(EmailClass::Newsletter)
        {
            let pick = |class: EmailClass| {
                emails
                    .iter()
                    .find(|e| e.class == class)
                    .map(|e| e.id.clone())
                    .unwrap_or_default()
            };
            cases.push(StressCase::SameSenderDivergentVerbs {
                emails: vec![
                    pick(EmailClass::Transactional),
                    pick(EmailClass::Notification),
                    pick(EmailClass::Newsletter),
                ],
            });
            break;
        }
    }
    if let Some(ooo) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Automated && e.sender.person.is_some())
    {
        cases.push(StressCase::HumanOooAutoreply {
            email: ooo.id.clone(),
        });
    }
    if let Some(post) = world
        .emails
        .iter()
        .find(|e| e.flags.is_mailing_list && e.sender.person.is_some())
    {
        cases.push(StressCase::HumanMailingListPost {
            email: post.id.clone(),
        });
    }
    if let Some(dsn) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Automated && e.sender.organization.is_some())
    {
        cases.push(StressCase::DsnBounceWrapper {
            email: dsn.id.clone(),
        });
    }
    let mut collision: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for person in &world.cast.people {
        if let Some(group) = &person.collision_group {
            groups
                .entry(group.clone())
                .or_default()
                .push(person.id.clone());
        }
    }
    for ids in groups.values() {
        if ids.len() >= 2 {
            collision = vec![ids[0].clone(), ids[1].clone()];
            break;
        }
    }
    if !collision.is_empty() {
        cases.push(StressCase::SameNameCollision { people: collision });
    }
    if let Some(thread) = world.threads.iter().find(|t| {
        !t.emails.is_empty()
            && t.emails.iter().all(|id| {
                world
                    .emails
                    .iter()
                    .any(|e| &e.id == id && e.language == Language::Fr)
            })
    }) {
        cases.push(StressCase::FrenchThread {
            thread: thread.id.clone(),
        });
    }
    Coverage {
        stress_cases: cases,
    }
}

#[cfg(test)]
mod tests {
    use super::super::vocabulary::short_matter_name as short_name;

    #[test]
    fn strips_trailing_type_words_greedily() {
        assert_eq!(short_name("Halcyon rebrand"), "Halcyon");
        assert_eq!(short_name("Halcyon Rebrand"), "Halcyon");
        assert_eq!(
            short_name("Fondation Rivière annual report"),
            "Fondation Rivière"
        );
        for word in [
            "refresh", "project", "plan", "booking", "inquiry", "request", "review",
        ] {
            assert_eq!(short_name(&format!("Acme {word}")), "Acme");
        }
    }

    #[test]
    fn keeps_names_without_a_trailing_type_word() {
        assert_eq!(short_name("Ferry Dock Repair"), "Ferry Dock Repair");
        assert_eq!(short_name("Meridian Bank"), "Meridian Bank");
    }

    #[test]
    fn never_strips_a_single_word_name() {
        assert_eq!(short_name("Rebrand"), "Rebrand");
        assert_eq!(short_name("report"), "report");
    }
}
