use super::display_name;
use crate::schema::*;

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
            format!("How many emails inform {}?", matter.name),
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
        push(
            format!("What is the final value of {} in its thread?", table.key),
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
            format!("Which email opened the {} work?", matter.name),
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
            "Which organization issued the first purchase receipt in the archive?".to_string(),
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
