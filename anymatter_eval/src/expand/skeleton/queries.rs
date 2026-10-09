use super::display_name;
use super::filler::{extend_note_context, slot};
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
        // The question must not echo the name it asks for, so it
        // anchors on a secondary name form the corpus actually shows:
        // the owner's nickname, then their initials, and only when
        // neither exists the canonical name itself.
        let anchor = owner
            .aliases
            .iter()
            .find(|alias| alias.kind == AliasKind::Nickname)
            .or_else(|| {
                owner
                    .aliases
                    .iter()
                    .find(|alias| alias.kind == AliasKind::Initials)
            })
            .map(|alias| alias.form.clone())
            .unwrap_or_else(|| canonical.clone());
        push(
            format!("Who is {anchor}? Give their full name."),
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
        // "Receipt" is the surface a subject filter would ride, so the
        // question describes what a receipt does — confirms a payment
        // went through — and lets the reader find the earliest one.
        push(
            "Which company first confirmed that a payment of mine went through?".to_string(),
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
        // The question must demand the value-history fact — which
        // value the key carried between changes — rather than any
        // single stated date, and must name the owning matter the way
        // the final-value question does, never a bare "the thread".
        let owner = world
            .matters
            .iter()
            .find(|matter| matter.threads.contains(&table.thread));
        let changes = table.positions.len() - 1;
        let history = |subject: String| match changes {
            1 => format!("{subject} changed once — what was it before that change?"),
            2 => format!("{subject} changed twice — what was it after the first change?"),
            _ => format!(
                "{subject} changed {changes} times — what was it one change before the last?"
            ),
        };
        let question = match owner {
            Some(owner) => history(format!("The {} {}", owner.name, table.key)),
            None => history(format!("The {} in its thread", table.key)),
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
/// along via the persona hints. The question must never state the
/// name or organization it asks for — it identifies the person by
/// their work instead — so the slot demands the "Qui est … ?" shape
/// with the identification left to the writer.
pub(super) fn mint_french_question(
    world: &World,
    persona_hints: &HashMap<String, String>,
    slots: &mut Vec<(String, String, String)>,
) -> Option<(String, String)> {
    let french_speaker = french_projection_target(world).map(|person| {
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
                    "a question in French asking who {name} is, phrased so the question \
                     identifies them by their work without ever stating their name or their \
                     organization, in the exact pattern \"Qui est … ? Donnez son nom et son \
                     organisation.\""
                ),
            ),
        )),
        _ => None,
    }
}

/// The person the French projection question resolves: the sender of
/// the first French email, filtered to a non-trap cast member outside
/// every collision group.
fn french_projection_target(world: &World) -> Option<Person> {
    world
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
}

/// Mint the org-mention evidence every organization-projection query
/// needs: the projection lint requires one email that shows the
/// query's entity together with a designated mention of their
/// canonical organization, so the organization answer is
/// reader-derivable from the mail. Targets derive from the query set
/// the same way the lint resolves them — an explicit tie-break first,
/// otherwise a unique surface resolution. The earliest mail that
/// names the person hosts the mention — someone else naming a
/// colleague states their affiliation naturally — falling back to
/// their earliest own mail; a target whose evidence already exists is
/// left untouched.
pub(super) fn mint_projection_org_evidence(
    world: &mut World,
    slots: &mut [(String, String, String)],
) {
    for person in projection_targets(world) {
        mint_org_mention(world, slots, &person);
    }
}

/// The cast people the organization-projection queries resolve to, in
/// query order, deduplicated.
fn projection_targets(world: &World) -> Vec<Person> {
    let mut ids: Vec<String> = Vec::new();
    for query in &world.queries {
        let [LookupStep::ResolveAlias { form }, LookupStep::Project { fields }] =
            &query.lookup.steps[..]
        else {
            continue;
        };
        if !fields
            .iter()
            .any(|field| matches!(field, ProjectField::Organization))
        {
            continue;
        }
        let entity = match &query.tie_break {
            TieBreak {
                rule: TieBreakRule::Explicit,
                entity: Some(id),
            } => Some(id.clone()),
            _ => match resolve_form(world, form) {
                FormResolution::Unique(id) => Some(id),
                FormResolution::Ambiguous | FormResolution::NoEntity => None,
            },
        };
        if let Some(id) = entity {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids.into_iter()
        .filter_map(|id| world.cast.people.iter().find(|p| p.id == id).cloned())
        .collect()
}

/// Add one person's canonical organization as a designated mention on
/// the earliest email that shows them, unless the evidence exists.
fn mint_org_mention(world: &mut World, slots: &mut [(String, String, String)], person: &Person) {
    let Some(org_id) = person.canonical.organization.clone() else {
        return;
    };
    let Some(org_name) = world
        .cast
        .organizations
        .iter()
        .find(|org| org.id == org_id)
        .map(|org| org.name.clone())
    else {
        return;
    };
    let already_evidenced = world.emails.iter().any(|email| {
        email_shows_person(email, &person.id) && email.mentions.iter().any(|m| m == &org_id)
    });
    if already_evidenced {
        return;
    }
    let host = world
        .emails
        .iter()
        .position(|email| email.mentions.iter().any(|m| m == &person.id))
        .or_else(|| {
            world
                .emails
                .iter()
                .position(|email| email_shows_person(email, &person.id))
        });
    let Some(index) = host else {
        return;
    };
    let name = person.canonical.name.clone();
    let directive = format!(
        "the body names {name} together with {org_name} — they are with {org_name}, so a \
         reader can tell which organization they speak for"
    );
    let email = &mut world.emails[index];
    if !email.mentions.contains(&org_id) {
        email.mentions.push(org_id);
    }
    email.mentions.sort();
    extend_note_context(slots, &email.notes, &directive);
}

/// True when the person takes part in the email as sender, recipient,
/// or designated mention.
fn email_shows_person(email: &Email, person_id: &str) -> bool {
    email.sender.person.as_deref() == Some(person_id)
        || email
            .to
            .iter()
            .chain(&email.cc)
            .chain(&email.reply_to)
            .any(|participant| participant.person.as_deref() == Some(person_id))
        || email.mentions.iter().any(|m| m == person_id)
}

/// Resolve an alias form against the cast through the shared surface
/// derivation: the unique claimant, or the failure shape.
fn resolve_form(world: &World, form: &str) -> FormResolution {
    let mut hits = world
        .cast
        .people
        .iter()
        .map(|person| person.id.clone())
        .chain(world.cast.organizations.iter().map(|org| org.id.clone()))
        .filter(|id| {
            crate::generate::compile::entity_surfaces(world, id, false)
                .iter()
                .any(|surface| surface == form)
        });
    let Some(first) = hits.next() else {
        return FormResolution::NoEntity;
    };
    if hits.next().is_some() {
        return FormResolution::Ambiguous;
    }
    FormResolution::Unique(first)
}

enum FormResolution {
    Unique(String),
    Ambiguous,
    NoEntity,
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
