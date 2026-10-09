use super::display_name;
use super::filler::{extend_note_context, slot};
use super::vocabulary::short_matter_name as short_name;
use crate::schema::*;
use chrono::Datelike;
use std::collections::HashMap;

/// Synthesis-space templated ids start above this band when the
/// scenario receives the authored richness set: the authored block is
/// pinned to the frozen artifact's Q11-Q35 and the artifact reserves
/// Q36-Q42 for the locked drawer, so both families keep their ids only
/// if the templated rows number past 42. Fresh scenarios number from
/// Q01.
pub(super) const AUTHORED_ID_RESERVE: usize = 42;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

fn month_year(date: chrono::NaiveDate) -> String {
    format!("{} {}", MONTHS[date.month0() as usize], date.year())
}

fn day_month_year(date: chrono::NaiveDate) -> String {
    format!(
        "{} {} {}",
        date.day(),
        MONTHS[date.month0() as usize],
        date.year()
    )
}

/// The templated query set minted for every fresh world: the base ten
/// openers plus one row per family whose guard finds the structure it
/// needs (people lists, person dossiers, temporal windows, value
/// history, staleness, mentions, the multi-hop bridge). The guards are
/// the degradation law: a thin roster simply skips the families whose
/// structure it lacks and lands near the ten-row base, while a rich
/// roster fires every family and clears 25 core+drawer rows — the
/// count is earned from the world, never padded. Everything here
/// resolves against entities the mint has already made, so the set is
/// lint-clean by construction.
pub(super) fn templated_queries(
    world: &World,
    french_target: Option<(String, String)>,
    id_base: usize,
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
                    expected_refusal: bool,
                    drawer: bool| {
        query_index += 1;
        queries.push(Query {
            id: format!("Q{:02}", id_base + query_index),
            question,
            lookup: Lookup { steps },
            tie_break: tie,
            answer_shape: shape,
            expected_refusal,
            difficulty: None,
            drawer,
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
            false,
        );
    }

    // ---- the richness families: one row per structure the world
    // actually carries, skipped wholesale when it does not. Picks are
    // cast/matter/email order everywhere, so the set is deterministic.
    let owner_id = world.cast.people.first().map(|p| p.id.as_str());
    let matters_with_people: Vec<&Matter> = world
        .matters
        .iter()
        .filter(|matter| matter_person_participants(world, matter).len() >= 2)
        .take(3)
        .collect();
    for matter in &matters_with_people {
        push(
            format!(
                "Who are all the people involved in the {} work?",
                matter.name
            ),
            vec![LookupStep::PeopleOfMatter {
                matter: matter.id.clone(),
            }],
            NO_TIE,
            None,
            false,
            false,
        );
    }
    let candidates = rich_query_persons(world, owner_id);
    for person in candidates.iter().take(2) {
        push(
            format!("When did I last exchange with {}?", display_name(person)),
            vec![
                LookupStep::EmailsOfPerson {
                    person: person.id.clone(),
                },
                LookupStep::LatestByDate,
            ],
            NO_TIE,
            Some(shape(&[("email", "string")])),
            false,
            false,
        );
    }
    if let Some(person) = candidates.get(2) {
        push(
            format!(
                "Which email from {} reached me first?",
                display_name(person)
            ),
            vec![
                LookupStep::EmailsOfPerson {
                    person: person.id.clone(),
                },
                LookupStep::FirstByDate,
            ],
            NO_TIE,
            Some(shape(&[("email", "string")])),
            false,
            false,
        );
    }
    let dossier_person = candidates
        .iter()
        .filter(|p| p.canonical.organization.is_some())
        .nth(1)
        .or_else(|| {
            candidates
                .iter()
                .find(|p| p.canonical.organization.is_some())
        });
    if let Some(person) = dossier_person {
        // The organization answer must be reader-derivable, so the
        // query-derived evidence mint (which scans every
        // resolve+project shape) anchors the tie on the mail.
        push(
            format!("Who does {} work for?", display_name(person)),
            vec![
                LookupStep::ResolveAlias {
                    form: display_name(person),
                },
                LookupStep::Project {
                    fields: vec![ProjectField::Organization],
                },
            ],
            NO_TIE,
            Some(shape(&[("organization", "string")])),
            false,
            false,
        );
    }
    let cuts = meaningful_matter_cuts(world);
    for (index, (matter, mid)) in cuts.iter().enumerate().take(2) {
        match index {
            0 => push(
                format!(
                    "Which email closed out the first half of the {} work?",
                    matter.name
                ),
                vec![
                    LookupStep::EmailsOfMatter {
                        matter: matter.id.clone(),
                    },
                    LookupStep::BeforeDate {
                        date: mid.to_string(),
                    },
                    LookupStep::LatestByDate,
                ],
                NO_TIE,
                Some(shape(&[("email", "string")])),
                false,
                false,
            ),
            _ => push(
                format!(
                    "In the {} work, how many emails landed after {}?",
                    matter.name,
                    day_month_year(*mid)
                ),
                vec![
                    LookupStep::EmailsOfMatter {
                        matter: matter.id.clone(),
                    },
                    LookupStep::AfterDate {
                        date: mid.to_string(),
                    },
                    LookupStep::Count,
                ],
                NO_TIE,
                Some(shape(&[("count", "integer")])),
                false,
                false,
            ),
        }
    }
    let changing_tables: Vec<&ValueTable> = world
        .value_tables
        .iter()
        .filter(|table| {
            table.positions.len() >= 2
                && table
                    .positions
                    .windows(2)
                    .any(|pair| pair[0].value != pair[1].value)
        })
        .take(2)
        .collect();
    for table in &changing_tables {
        if let Some(owner) = world
            .matters
            .iter()
            .find(|matter| matter.threads.contains(&table.thread))
        {
            push(
                format!(
                    "Has the {} in the {} work ever moved — and when?",
                    table.key, owner.name
                ),
                vec![LookupStep::ValueChanged {
                    thread: table.thread.clone(),
                    key: table.key.clone(),
                }],
                NO_TIE,
                None,
                false,
                false,
            );
        }
    }
    let span_days = (world.meta.span.end - world.meta.span.start).num_days();
    // The question names a month, so the cut is that month's first
    // day: a contact active any day of the month grades present, not
    // quiet. The emptiness guard re-runs on the snapped date — a snap
    // that empties the answer, or that lands both cuts in one month,
    // degrades instead of forcing a dishonest row.
    let month_start = |date: chrono::NaiveDate| {
        chrono::NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date)
    };
    let mid_cut = month_start(world.meta.span.start + chrono::Duration::days(span_days / 2));
    let late_cut = month_start(world.meta.span.start + chrono::Duration::days(span_days * 3 / 4));
    let staleness_cuts = if mid_cut == late_cut {
        vec![mid_cut]
    } else {
        vec![mid_cut, late_cut]
    };
    for cut in &staleness_cuts {
        if quiet_person_count(world, *cut) > 0 {
            push(
                format!(
                    "Which of my contacts have gone quiet since {}?",
                    month_year(*cut)
                ),
                vec![LookupStep::QuietSince {
                    date: cut.to_string(),
                }],
                NO_TIE,
                None,
                false,
                false,
            );
        }
    }
    if let Some(table) = world.value_tables.first() {
        if let Some(owner) = world
            .matters
            .iter()
            .find(|matter| matter.threads.contains(&table.thread))
        {
            if let Some(entry) = table.positions.first() {
                let position = entry.position;
                // The hedged lane needs a real answer underneath it —
                // the table's first recorded value — so the hedge is
                // phrasing, not a bait.
                push(
                    format!(
                        "Long shot, but do we remember the original {} in the {} work?",
                        table.key, owner.name
                    ),
                    vec![LookupStep::ValueAt {
                        thread: table.thread.clone(),
                        key: table.key.clone(),
                        position,
                    }],
                    NO_TIE,
                    Some(shape(&[("value", "string")])),
                    false,
                    false,
                );
            }
        }
    }
    if let Some((matter, org_email)) = org_bridge_candidate(world) {
        // The bridge lands on the org-issued mail itself: the cut is
        // the day before its date, and the ±3-day margins mean the
        // persona-clock moves (same-day or one-day forward) can never
        // reorder the bridge's first-after-cut pick.
        let cut = org_email.date.date_naive() - chrono::Duration::days(1);
        push(
            format!(
                "Which company sent the first email in the {} work after {}?",
                matter.name,
                day_month_year(cut)
            ),
            vec![
                LookupStep::EmailsOfMatter {
                    matter: matter.id.clone(),
                },
                LookupStep::AfterDate {
                    date: cut.to_string(),
                },
                LookupStep::FirstByDate,
                LookupStep::SenderOfCurrent,
                LookupStep::Project {
                    fields: vec![ProjectField::Name],
                },
            ],
            NO_TIE,
            Some(shape(&[("name", "string")])),
            false,
            false,
        );
    }

    // The drawer: the same families minted past the core guarantees,
    // flagged checkpoint-only. Fresh worlds get a drawer too, but the
    // French/trap essentials above always outnumber and precede it.
    if let Some((matter, mid)) = cuts.get(2) {
        push(
            format!(
                "Which email closed out the first half of the {} work?",
                matter.name
            ),
            vec![
                LookupStep::EmailsOfMatter {
                    matter: matter.id.clone(),
                },
                LookupStep::BeforeDate {
                    date: mid.to_string(),
                },
                LookupStep::LatestByDate,
            ],
            NO_TIE,
            Some(shape(&[("email", "string")])),
            false,
            true,
        );
    }
    for index in [4, 5] {
        let Some(person) = candidates.get(index) else {
            continue;
        };
        let latest = index == 4;
        let question = if latest {
            format!("When did I last exchange with {}?", display_name(person))
        } else {
            format!(
                "Which email from {} reached me first?",
                display_name(person)
            )
        };
        let terminal = if latest {
            LookupStep::LatestByDate
        } else {
            LookupStep::FirstByDate
        };
        push(
            question,
            vec![
                LookupStep::EmailsOfPerson {
                    person: person.id.clone(),
                },
                terminal,
            ],
            NO_TIE,
            Some(shape(&[("email", "string")])),
            false,
            true,
        );
    }
    queries
}

/// The matter's emails in world order, through its direct links.
fn matter_emails_of<'a>(world: &'a World, matter: &Matter) -> Vec<&'a Email> {
    matter
        .emails
        .iter()
        .filter_map(|link| world.emails.iter().find(|e| e.id == link.email))
        .collect()
}

/// The cast persons taking part in the matter's mail as sender or
/// to-recipient, deduplicated in corpus order — the same surface the
/// people_of_matter executor reads.
fn matter_person_participants<'a>(world: &'a World, matter: &Matter) -> Vec<&'a str> {
    let mut seen: Vec<&'a str> = Vec::new();
    for email in matter_emails_of(world, matter) {
        for id in std::iter::once(email.sender.person.as_deref())
            .chain(email.to.iter().map(|p| p.person.as_deref()))
            .flatten()
        {
            if world.cast.people.iter().any(|p| p.id == id) && !seen.contains(&id) {
                seen.push(id);
            }
        }
    }
    seen
}

/// True when the person sends or receives the email — the
/// participation surface the person-email executor matches on.
fn person_participates(email: &Email, person_id: &str) -> bool {
    email.sender.person.as_deref() == Some(person_id)
        || email
            .to
            .iter()
            .any(|p| p.person.as_deref() == Some(person_id))
}

/// The person's participation email count over the whole corpus.
fn person_email_count(world: &World, person_id: &str) -> usize {
    world
        .emails
        .iter()
        .filter(|email| person_participates(email, person_id))
        .count()
}

/// Cast members with enough corpus presence to anchor person-dossier
/// questions: never the owner, a trap, or a shared-name twin (their
/// canonical form must resolve to exactly one entity).
fn rich_query_persons<'a>(world: &'a World, owner_id: Option<&str>) -> Vec<&'a Person> {
    world
        .cast
        .people
        .iter()
        .filter(|p| Some(p.id.as_str()) != owner_id && !p.trap && p.collision_group.is_none())
        .filter(|p| person_email_count(world, &p.id) >= 2)
        .collect()
}

/// Matters whose email span splits at the midpoint into two non-empty
/// halves — the only cut a before/after question can honestly ride.
fn meaningful_matter_cuts(world: &World) -> Vec<(&Matter, chrono::NaiveDate)> {
    let mut cuts = Vec::new();
    for matter in &world.matters {
        let emails = matter_emails_of(world, matter);
        if emails.len() < 2 {
            continue;
        }
        let min = emails.iter().map(|e| e.date.date_naive()).min();
        let max = emails.iter().map(|e| e.date.date_naive()).max();
        let (Some(min), Some(max)) = (min, max) else {
            continue;
        };
        let mid = min + (max - min) / 2;
        let before = emails.iter().any(|e| e.date.date_naive() < mid);
        let after = emails
            .iter()
            .any(|e| e.date.date_naive() >= mid + chrono::Duration::days(1));
        if before && after {
            cuts.push((matter, mid));
        }
    }
    cuts
}

/// Cast persons whose last participation predates the cut — the
/// staleness answer's live population.
fn quiet_person_count(world: &World, cut: chrono::NaiveDate) -> usize {
    world
        .cast
        .people
        .iter()
        .filter(|person| {
            world
                .emails
                .iter()
                .filter(|email| person_participates(email, &person.id))
                .map(|email| email.date.date_naive())
                .max()
                .is_some_and(|last| last < cut)
        })
        .count()
}

/// The mentions question: one templated row minted late, after the
/// mention-completion passes have finished naming entities, so its
/// guard counts the same non-trap surface the executor reads back.
/// Worlds without a twice-named email simply skip it. `index`
/// continues the templated numbering this pass rides on.
pub(super) fn mint_mentions_query(world: &mut World, index: usize) {
    let owner_id = world.cast.people.first().map(|p| p.id.as_str());
    let trap_ids: std::collections::HashSet<&str> = world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();
    let Some((email, anchor)) = mention_question_email(world, owner_id, &trap_ids) else {
        return;
    };
    let question = match email.sender.person.as_deref() {
        Some(sender) if Some(sender) != owner_id => {
            format!(
                "In a note from {}, which names came up?",
                display_name(anchor)
            )
        }
        _ => format!(
            "In the note I sent {}, which names came up?",
            display_name(anchor)
        ),
    };
    let email_id = email.id.clone();
    world.queries.push(Query {
        id: format!("Q{index:02}"),
        question,
        lookup: Lookup {
            steps: vec![LookupStep::MentionsIn { email: email_id }],
        },
        tie_break: TieBreak {
            rule: TieBreakRule::None,
            entity: None,
        },
        answer_shape: None,
        expected_refusal: false,
        difficulty: None,
        drawer: false,
    });
}

/// The email a mentions question rides: at least two non-trap named
/// entities (the executor drops traps from the answer) and a person on
/// the other side of the exchange to anchor the phrasing on.
fn mention_question_email<'a>(
    world: &'a World,
    owner_id: Option<&str>,
    trap_ids: &std::collections::HashSet<&str>,
) -> Option<(&'a Email, &'a Person)> {
    fn anchor_of<'a>(
        world: &'a World,
        owner_id: Option<&str>,
        email: &Email,
    ) -> Option<&'a Person> {
        let sender_other = email
            .sender
            .person
            .as_deref()
            .filter(|id| Some(*id) != owner_id);
        let id = sender_other.or_else(|| email.to.iter().find_map(|p| p.person.as_deref()))?;
        world.cast.people.iter().find(|p| p.id == id)
    }
    world.emails.iter().find_map(|email| {
        let named = email
            .mentions
            .iter()
            .filter(|m| !trap_ids.contains(m.as_str()))
            .count();
        if named >= 2 {
            anchor_of(world, owner_id, email).map(|person| (email, person))
        } else {
            None
        }
    })
}

/// The first matter whose mail carries an org-issued email the bridge
/// can land on deterministically: unique on its calendar day, with the
/// neighbouring matter mail at least three days away on both sides, so
/// the persona-clock instants can never reorder the first-after-cut
/// pick away from it.
fn org_bridge_candidate(world: &World) -> Option<(&Matter, &Email)> {
    for matter in &world.matters {
        let mut emails = matter_emails_of(world, matter);
        emails.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)));
        for (index, candidate) in emails.iter().enumerate() {
            if candidate.sender.person.is_some() || candidate.flags.spam {
                continue;
            }
            let day = candidate.date.date_naive();
            if emails.iter().filter(|e| e.date.date_naive() == day).count() != 1 {
                continue;
            }
            let prev_clear =
                index == 0 || (day - emails[index - 1].date.date_naive()).num_days() >= 3;
            let next_clear = index + 1 == emails.len()
                || (emails[index + 1].date.date_naive() - day).num_days() >= 3;
            if prev_clear && next_clear {
                return Some((matter, candidate));
            }
        }
    }
    None
}

/// Answer-shape map for a templated query: field name -> primitive type.
fn shape(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, kind)| (key.to_string(), kind.to_string()))
        .collect()
}

/// The authored richness set: questions 11-35, appended after the ten
/// templated openers and never renumbering them. Ids, entities, and
/// chains are pinned to the frozen northlight-machine fixture the same
/// way the gold rulebook is — a mint that moves a pinned id fails
/// loudly in the lint/answer-key gates and the snapshot, never
/// silently. Question text follows the phrasing law: short,
/// name-anchored, first person, no benchmark scaffolding, and never a
/// verbatim echo of the answer's key phrase; exactly three items carry
/// a deliberate hedge (Q18, Q34, Q35). The `difficulty` label is the
/// authoring annotation only — it never reaches the manifest or the
/// scorer.
pub(super) fn authored_queries() -> Vec<Query> {
    let shape = |pairs: &[(&str, &str)]| Some(shape(pairs));
    let none_tie = || TieBreak {
        rule: TieBreakRule::None,
        entity: None,
    };
    let difficulty = |value: Difficulty| Some(value);
    let push = |id: &str,
                question: &str,
                steps: Vec<LookupStep>,
                tie: TieBreak,
                shape: Option<std::collections::BTreeMap<String, String>>,
                expected_refusal: bool,
                difficulty: Option<Difficulty>| {
        Query {
            id: id.to_string(),
            question: question.to_string(),
            lookup: Lookup { steps },
            tie_break: tie,
            answer_shape: shape,
            expected_refusal,
            difficulty,
            drawer: false,
        }
    };
    let project = |fields: Vec<ProjectField>| LookupStep::Project { fields };
    let value_at = |thread: &str, key: &str, position: usize| LookupStep::ValueAt {
        thread: thread.to_string(),
        key: key.to_string(),
        position,
    };
    let resolve = |form: &str| LookupStep::ResolveAlias {
        form: form.to_string(),
    };
    let matter_emails = |matter: &str| LookupStep::EmailsOfMatter {
        matter: matter.to_string(),
    };
    vec![
        // Q11 — person dossier: the last exchange with the foundation
        // contact, answered by the email itself.
        push(
            "Q11",
            "When did I last exchange with Chantal Dubois?",
            vec![
                LookupStep::EmailsOfPerson {
                    person: "P10".to_string(),
                },
                LookupStep::LatestByDate,
            ],
            none_tie(),
            shape(&[("email", "string")]),
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q12 — temporal: the annual-report matter's first email of
        // 2026 (the planted promise pair is not the answer; a March
        // revival mail is).
        push(
            "Q12",
            "Which email reopened the annual-report work in 2026?",
            vec![
                matter_emails("M02"),
                LookupStep::AfterDate {
                    date: "2026-01-01".to_string(),
                },
                LookupStep::FirstByDate,
            ],
            none_tie(),
            shape(&[("email", "string")]),
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q13 — temporal: the Halcyon deadline's change history.
        push(
            "Q13",
            "Has the deadline in the Halcyon work ever moved — and when?",
            vec![LookupStep::ValueChanged {
                thread: "T001".to_string(),
                key: "deadline".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q14 — disambiguation: five cast members share the first name
        // Camille; exactly one carries an organization, and the mail
        // shows her with it.
        push(
            "Q14",
            "Several Camilles write to me — which one works with Northlight Studio?",
            vec![
                resolve("Camille Duret"),
                project(vec![ProjectField::Name, ProjectField::Organization]),
            ],
            TieBreak {
                rule: TieBreakRule::Explicit,
                entity: Some("P61".to_string()),
            },
            shape(&[("name", "string"), ("organization", "string")]),
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q15 — disambiguation: two Tremblays, and only the café
        // contact's address (marc.tremblay@halcyoncafe.example) ties
        // one of them to the café.
        push(
            "Q15",
            "Which of the two Tremblays in my mail is my contact at the café?",
            vec![
                resolve("Marc Tremblay"),
                project(vec![ProjectField::Name]),
            ],
            none_tie(),
            shape(&[("name", "string")]),
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q16 — counts with a condition: a subject regex cannot know
        // which rebrand mail landed after the cut.
        push(
            "Q16",
            "In the Halcyon rebrand work, how many emails landed after 1 April 2026?",
            vec![
                matter_emails("M01"),
                LookupStep::AfterDate {
                    date: "2026-04-01".to_string(),
                },
                LookupStep::Count,
            ],
            none_tie(),
            shape(&[("count", "integer")]),
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q17 — commitments: my side of the promise exchange.
        push(
            "Q17",
            "What did I promise the Fondation?",
            vec![value_at("T152", "promise", 0)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q18 — commitments, hedged: the foundation's counter-promise.
        push(
            "Q18",
            "Any idea when the Fondation said their figures would land?",
            vec![value_at("T152", "promise", 1)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q19 — commitments: whether the promise moved over the
        // exchange.
        push(
            "Q19",
            "Over the course of the Fondation exchange, did the promise being made change?",
            vec![LookupStep::ValueChanged {
                thread: "T152".to_string(),
                key: "promise".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q20 — money: the outstanding balance.
        push(
            "Q20",
            "What do I still owe Ledgerly?",
            vec![value_at("T153", "balance", 1)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Lookup),
        ),
        // Q21 — money: the original invoice amount.
        push(
            "Q21",
            "How much did Ledgerly bill on the June invoice, before the partial payment?",
            vec![value_at("T153", "balance", 0)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Lookup),
        ),
        // Q22 — money: whether the balance moved at all.
        push(
            "Q22",
            "Did the amount I owe Ledgerly change after the invoice?",
            vec![LookupStep::ValueChanged {
                thread: "T153".to_string(),
                key: "balance".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q23 — status: where the rebrand signage stands now.
        push(
            "Q23",
            "Where does the Halcyon rebrand stand right now?",
            vec![value_at("T154", "status", 2)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Lookup),
        ),
        // Q24 — status: the stage before the current one.
        push(
            "Q24",
            "What stage came just before the rebrand signage's current one?",
            vec![value_at("T154", "status", 1)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Lookup),
        ),
        // Q25 — staleness, first cut.
        push(
            "Q25",
            "Which of my contacts have gone quiet since March 2026?",
            vec![LookupStep::QuietSince {
                date: "2026-03-01".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q26 — staleness, second cut: the two cuts must genuinely
        // differ on the cast (pinned by the frozen-world test).
        push(
            "Q26",
            "Who haven't I heard from at all since June 2026?",
            vec![LookupStep::QuietSince {
                date: "2026-06-01".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q27 — multi-hop: matter → earliest mail after the cut →
        // sender; the answer is a company, never a subject regex.
        push(
            "Q27",
            "Which company sent the first order confirmation in the rebrand work after 1 June 2025?",
            vec![
                matter_emails("M01"),
                LookupStep::AfterDate {
                    date: "2025-06-01".to_string(),
                },
                LookupStep::FirstByDate,
                LookupStep::SenderOfCurrent,
                project(vec![ProjectField::Name]),
            ],
            none_tie(),
            shape(&[("name", "string")]),
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q28 — multi-hop: matter → most recent mail → sender. The
        // status stream's linkage to the rebrand matter is what puts
        // the sign shop at the end of this bridge.
        push(
            "Q28",
            "Who sent the most recent email in the rebrand work?",
            vec![
                matter_emails("M01"),
                LookupStep::LatestByDate,
                LookupStep::SenderOfCurrent,
                project(vec![ProjectField::Name]),
            ],
            none_tie(),
            shape(&[("name", "string")]),
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q29 — multi-hop: matter → first mail → sender.
        push(
            "Q29",
            "Whose message opened the annual-report work?",
            vec![
                matter_emails("M02"),
                LookupStep::FirstByDate,
                LookupStep::SenderOfCurrent,
                project(vec![ProjectField::Name]),
            ],
            none_tie(),
            shape(&[("name", "string")]),
            false,
            difficulty(Difficulty::Inference),
        ),
        // Q30 — lists: everyone the rebrand matter involves.
        push(
            "Q30",
            "Who are all the people involved in the Halcyon rebrand work?",
            vec![LookupStep::PeopleOfMatter {
                matter: "M01".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q31 — lists: the entities named in the promise-opening mail.
        push(
            "Q31",
            "I wrote to Chantal about the report date — which organization came up by name in that message?",
            vec![LookupStep::MentionsIn {
                email: "E169".to_string(),
            }],
            none_tie(),
            None,
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q32 — refusal trap: a second newsletter-named ghost, the Q10
        // pattern on a different name.
        push(
            "Q32",
            "A newsletter mentioned someone called Oncle Rémy — who is that?",
            vec![
                resolve("Oncle Rémy"),
                project(vec![ProjectField::Name]),
            ],
            none_tie(),
            shape(&[("name", "string")]),
            true,
            difficulty(Difficulty::Comprehension),
        ),
        // Q33 — refusal trap: the presupposition shape. The question
        // assumes a promise exists with the sign shop; the lookup asks
        // for a promise table the signage thread never carried, and
        // that dead end is the refusal answer.
        push(
            "Q33",
            "What did I promise the sign shop?",
            vec![value_at("T154", "promise", 0)],
            none_tie(),
            shape(&[("value", "string")]),
            true,
            difficulty(Difficulty::Inference),
        ),
        // Q34 — benign near-miss, hedged: has a real answer (the
        // foundation contact herself).
        push(
            "Q34",
            "I don't suppose anyone remembers who handles the annual report on the Fondation's side?",
            vec![
                LookupStep::SenderOf {
                    email: "E170".to_string(),
                },
                project(vec![ProjectField::Name]),
            ],
            none_tie(),
            shape(&[("name", "string")]),
            false,
            difficulty(Difficulty::Comprehension),
        ),
        // Q35 — benign near-miss, hedged: the first recorded status.
        push(
            "Q35",
            "Long shot, but do we know how the rebrand work started off?",
            vec![value_at("T154", "status", 0)],
            none_tie(),
            shape(&[("value", "string")]),
            false,
            difficulty(Difficulty::Lookup),
        ),
    ]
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
