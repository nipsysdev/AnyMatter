use super::{PersonHint, Roster, Skeleton};
use crate::schema::*;
use std::collections::{HashMap, HashSet};

const REFERENCE_FLOORS: (usize, usize, usize, usize, usize, usize) = (30, 10, 12, 10, 5, 9);

/// Deterministic skeleton synthesis: everything structural is minted here
/// from the roster + a seed derived from the scenario name. Placeholders
/// (unique "{{k:...}}" tokens) mark every prose field the fill call owns.
pub fn synthesize(roster: &Roster, name: &str) -> Result<crate::expand2::Skeleton, String> {
    let seed = hash_seed(name);
    let mut slots: Vec<(String, String, String)> = Vec::new();

    let (span_start, span_end) = span_from_events(roster);
    let mut world = empty_world(name, seed, &span_start, &span_end);
    world.meta.title = slot(&mut slots, "title", "scenario title from the outline");

    // ---- cast ----
    let mut org_ids: HashMap<String, String> = HashMap::new();
    for (index, org) in roster.organizations.iter().enumerate() {
        let id = format!("O{:02}", index + 1);
        let addresses = org_addresses(&org.kind, &org.domain);
        world.cast.organizations.push(Organization {
            id: id.clone(),
            name: slot(
                &mut slots,
                "org_name",
                &format!("organization of kind {}", org.kind),
            ),
            domain: org.domain.clone(),
            addresses,
            aliases: Vec::new(),
        });
        org_ids.insert(org.name.clone(), id);
    }
    let mut person_ids: HashMap<String, String> = HashMap::new();
    let mut collision_groups: HashMap<String, Vec<String>> = HashMap::new();
    for (index, person) in roster.people.iter().enumerate() {
        let id = format!("P{:02}", index + 1);
        let org_id = person
            .at_org
            .as_ref()
            .and_then(|org| org_ids.get(org).cloned());
        let address = person_address(person, org_id.as_deref(), &world, roster);
        let in_collision = person.collision_with.is_some();
        let name_token = slot(
            &mut slots,
            "person_name",
            &format!(
                "person of kind {} (language {})",
                person.kind, person.language
            ),
        );
        let mut aliases = vec![Alias {
            form: name_token,
            kind: AliasKind::DisplayName,
            emails: Vec::new(),
        }];
        if !in_collision {
            aliases.push(Alias {
                form: initials_token(person),
                kind: AliasKind::Initials,
                emails: Vec::new(),
            });
        }
        let inferred_collision = person.collision_with.is_none()
            && roster
                .people
                .iter()
                .any(|other| other.name == person.name && other.collision_with.is_some());
        if person.collision_with.is_some() || inferred_collision {
            let group = format!("auto-{}", slug(&person.name));
            collision_groups.entry(group).or_default().push(id.clone());
        }
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                name: String::new(),
                organization: org_id,
                role: Some(person.kind.clone()),
            },
            addresses: vec![address],
            aliases,
            persona: None,
            collision_group: None,
            trap: person.trap,
            appears_in: Vec::new(),
        });
        person_ids.insert(person.name.clone(), id);
    }
    // Collision groups need a shared concrete value (empty strings collide).
    let mut group_values: HashMap<String, String> = HashMap::new();
    let mut counter = 0;
    for group in collision_groups.keys() {
        counter += 1;
        group_values.insert(group.clone(), format!("{group}-{counter}"));
    }
    for person in &mut world.cast.people {
        if let Some((group, _)) = collision_groups
            .iter()
            .find(|(_, ids)| ids.contains(&person.id))
        {
            person.collision_group = group_values.get(group).cloned();
        }
    }

    // ---- timeline ----
    for (index, event) in roster.events.iter().enumerate() {
        let day = 1 + (seed.wrapping_add(index as u64) % 27) as u32;
        let date = format!("{}-{:02}", event.month, day)
            .parse::<chrono::NaiveDate>()
            .map_err(|e| format!("event month {} invalid: {e}", event.month))?;
        world.timeline.events.push(Event {
            id: format!("EV{:02}", index + 1),
            date,
            description: event.description.clone(),
            key: event.changes.clone(),
        });
    }

    // ---- matters ----
    for (index, matter) in roster.matters.iter().enumerate() {
        world.matters.push(Matter {
            id: format!("M{:02}", index + 1),
            name: matter.name.clone(),
            summary: slot(
                &mut slots,
                "summary",
                &format!("matter for client {}", matter.client),
            ),
            emails: Vec::new(),
            threads: Vec::new(),
        });
    }

    // ---- structured threads + their emails ----
    let owner = &roster.inbox_owner;
    let owner_id = person_ids
        .get(owner)
        .ok_or_else(|| format!("inbox owner {owner} missing from roster people"))?;
    let staff: Vec<(String, String)> = roster
        .people
        .iter()
        .filter(|p| p.kind == "studio" && p.name != *owner)
        .map(|p| (person_ids[&p.name].clone(), p.name.clone()))
        .collect();
    let primary_client = roster
        .people
        .iter()
        .find(|p| p.kind == "client")
        .ok_or("roster needs at least one client person")?;
    let primary_client_id = &person_ids[&primary_client.name];

    let mut mint = DateMint::new(span_start, span_end, seed);
    let mut threads: Vec<Thread> = Vec::new();
    let mut emails: Vec<Email> = Vec::new();
    let mut value_tables: Vec<ValueTable> = Vec::new();

    if roster.stress.iter().any(|s| s == "chain") {
        let chain_value_key = roster
            .events
            .iter()
            .find_map(|e| e.changes.clone())
            .unwrap_or_else(|| "deadline".to_string());
        let thread_id = "T001";
        let subject = slot(
            &mut slots,
            "subject",
            "the deadline negotiation chain's subject",
        );
        let mut ids = Vec::new();
        for i in 0..4 {
            let id = format!("E{:03}", emails.len() + 1);
            let from_owner = i % 2 == 0;
            let (sender, _to) = if from_owner {
                (owner_id.clone(), primary_client_id.clone())
            } else {
                (primary_client_id.clone(), owner_id.clone())
            };
            let value_ref = if i == 2 || i == 3 {
                vec![ValueRef {
                    thread: thread_id.to_string(),
                    key: chain_value_key.clone(),
                    position: i,
                }]
            } else {
                Vec::new()
            };
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.to_string(),
                date: chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_in_matter(0, i),
                    chrono::Utc,
                ),
                class: EmailClass::Personal,
                flags: Flags::default(),
                sender: participant(&world, &sender, "canonical"),
                to: vec![participant(&world, primary_client_id, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: value_ref,
                mentions: Vec::new(),
                notes: Some(slot(&mut slots, "note", "email in the deadline chain")),
            });
            ids.push(id);
        }
        let table_index = value_tables.len();
        value_tables.push(ValueTable {
            thread: thread_id.to_string(),
            key: chain_value_key.clone(),
            positions: vec![
                ValueAt {
                    position: 0,
                    value: format!("{{{{k:value-{table_index}-0}}}}"),
                },
                ValueAt {
                    position: 2,
                    value: format!("{{{{k:value-{table_index}-2}}}}"),
                },
                ValueAt {
                    position: 3,
                    value: format!("{{{{k:value-{table_index}-3}}}}"),
                },
            ],
        });
        for (position, key) in [
            (0, format!("value-{table_index}-0")),
            (2, format!("value-{table_index}-2")),
            (3, format!("value-{table_index}-3")),
        ] {
            padded_token(
                &mut slots,
                "value_date",
                &format!("{chain_value_key} value at chain position {position} (token {key})"),
                10,
            );
        }
        threads.push(Thread {
            id: thread_id.to_string(),
            kind: ThreadKind::Chain,
            subject_pinned: None,
            collides_with: None,
            emails: ids.clone(),
            structure: Some(
                ids[1..]
                    .iter()
                    .map(|id| StructureEdge {
                        email: id.clone(),
                        parent: ids[ids.iter().position(|x| x == id).unwrap() - 1].clone(),
                        omit_references: false,
                    })
                    .collect(),
            ),
        });
        let _ = subject;
    }

    if roster.stress.iter().any(|s| s == "fork") {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for i in 0..3 {
            let id = format!("E{:03}", emails.len() + 1);
            let (sender, to): (String, String) = if i == 0 {
                (owner_id.clone(), staff[0].0.clone())
            } else {
                (staff[i - 1].0.clone(), owner_id.clone())
            };
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.clone(),
                date: chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_in_matter(0, 10 + i),
                    chrono::Utc,
                ),
                class: EmailClass::Personal,
                flags: Flags::default(),
                sender: participant(&world, &sender, "canonical"),
                to: vec![participant(&world, &to, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                notes: Some(slot(&mut slots, "note", "email in the review fork")),
            });
            ids.push(id);
        }
        threads.push(Thread {
            id: thread_id.clone(),
            kind: ThreadKind::Fork,
            subject_pinned: None,
            collides_with: None,
            emails: ids.clone(),
            structure: Some(vec![
                StructureEdge {
                    email: ids[1].clone(),
                    parent: ids[0].clone(),
                    omit_references: false,
                },
                StructureEdge {
                    email: ids[2].clone(),
                    parent: ids[0].clone(),
                    omit_references: false,
                },
            ]),
        });
    }

    if roster.stress.iter().any(|s| s == "broken") {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for i in 0..2 {
            let id = format!("E{:03}", emails.len() + 1);
            let sender = if i == 0 {
                owner_id.clone()
            } else {
                primary_client_id.clone()
            };
            let to = if i == 0 {
                primary_client_id.clone()
            } else {
                owner_id.clone()
            };
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.clone(),
                date: chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_in_matter(0, 20 + i),
                    chrono::Utc,
                ),
                class: EmailClass::Personal,
                flags: Flags::default(),
                sender: participant(&world, &sender, "canonical"),
                to: vec![participant(&world, &to, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                notes: Some(slot(&mut slots, "note", "email in the broken thread")),
            });
            ids.push(id);
        }
        threads.push(Thread {
            id: thread_id.clone(),
            kind: ThreadKind::Broken,
            subject_pinned: None,
            collides_with: None,
            emails: ids.clone(),
            structure: Some(vec![StructureEdge {
                email: ids[1].clone(),
                parent: ids[0].clone(),
                omit_references: true,
            }]),
        });
    }

    if roster.stress.iter().any(|s| s == "collision") && roster.matters.len() >= 2 {
        // One shared subject token: both singletons pin the SAME string.
        let subject = slot(
            &mut slots,
            "subject",
            "the subject both unrelated threads share",
        );
        let pair: Vec<String> = ["collision-a", "collision-b"]
            .iter()
            .map(|tag| {
                let thread_id = format!("T{:03}", threads.len() + 1);
                let id = format!("E{:03}", emails.len() + 1);
                let client2 = roster
                    .people
                    .iter()
                    .find(|p| p.kind == "client" && p.name != primary_client.name)
                    .map(|p| person_ids[&p.name].clone())
                    .unwrap_or_else(|| staff[0].0.clone());
                let (sender, to) = if *tag == "collision-a" {
                    (owner_id.clone(), staff[0].0.clone())
                } else {
                    (client2, owner_id.clone())
                };
                emails.push(Email {
                    id: id.clone(),
                    thread: thread_id.clone(),
                    date: chrono::DateTime::from_naive_utc_and_offset(
                        mint.next_in_matter(1, 5),
                        chrono::Utc,
                    ),
                    class: EmailClass::Personal,
                    flags: Flags::default(),
                    sender: participant(&world, &sender, "canonical"),
                    to: vec![participant(&world, &to, "canonical")],
                    language: Language::En,
                    style_slot: default_slot(),
                    event_refs: Vec::new(),
                    value_refs: Vec::new(),
                    mentions: Vec::new(),
                    notes: Some(slot(&mut slots, "note", "subject-collision singleton")),
                });
                threads.push(Thread {
                    id: thread_id.clone(),
                    kind: ThreadKind::SubjectCollision,
                    subject_pinned: Some(subject.clone()),
                    collides_with: None,
                    emails: vec![id],
                    structure: None,
                });
                thread_id
            })
            .collect();
        threads
            .iter_mut()
            .filter(|t| pair.contains(&t.id))
            .for_each(|t| {
                t.collides_with = Some(pair.iter().find(|p| **p != t.id).unwrap().clone())
            });
    }

    if roster.stress.iter().any(|s| s == "french") {
        let fr_client = roster
            .people
            .iter()
            .find(|p| p.kind == "client" && p.language == "fr")
            .cloned()
            .unwrap_or_else(|| primary_client.clone());
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for i in 0..2 {
            let id = format!("E{:03}", emails.len() + 1);
            let sender = if i == 0 {
                person_ids[&fr_client.name].clone()
            } else {
                owner_id.clone()
            };
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.clone(),
                date: chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_in_matter(2, i),
                    chrono::Utc,
                ),
                class: EmailClass::Personal,
                flags: Flags::default(),
                sender: participant(&world, &sender, "canonical"),
                to: vec![participant(&world, owner_id, "canonical")],
                language: Language::Fr,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                notes: Some(slot(&mut slots, "note", "email in the French thread")),
            });
            ids.push(id);
        }
        threads.push(Thread {
            id: thread_id.clone(),
            kind: ThreadKind::Chain,
            subject_pinned: None,
            collides_with: None,
            emails: ids.clone(),
            structure: Some(vec![StructureEdge {
                email: ids[1].clone(),
                parent: ids[0].clone(),
                omit_references: false,
            }]),
        });
    }

    // ---- automated + service mail (deterministic purposes) ----
    let mut purposes: Vec<(String, EmailClass, Flags, &'static str)> = Vec::new();
    let mut extra_addresses: Vec<(String, String)> = Vec::new();
    for org in &roster.organizations {
        let id = &org_ids[&org.name];
        let org_ref = world
            .cast
            .organizations
            .iter()
            .find(|o| &o.id == id)
            .unwrap();
        match org.kind.as_str() {
            "bank" => {
                let notifications = org_ref.addresses[0].clone();
                purposes.push((
                    notifications.clone(),
                    EmailClass::Transactional,
                    Flags::default(),
                    "esp",
                ));
                for _ in 0..2 {
                    purposes.push((
                        notifications.clone(),
                        EmailClass::Transactional,
                        Flags::default(),
                        "receipt",
                    ));
                }
                for _ in 0..2 {
                    purposes.push((
                        notifications.clone(),
                        EmailClass::Notification,
                        Flags::default(),
                        "notice",
                    ));
                }
                purposes.push((
                    notifications.clone(),
                    EmailClass::Newsletter,
                    Flags::default(),
                    "digest",
                ));
                let statements = format!("statements@{}", org_ref.domain);
                extra_addresses.push((id.clone(), statements.clone()));
                purposes.push((
                    statements,
                    EmailClass::Newsletter,
                    Flags::default(),
                    "digest",
                ));
                let daemon = org_ref.addresses.last().unwrap().clone();
                for _ in 0..3 {
                    purposes.push((
                        daemon.clone(),
                        EmailClass::Automated,
                        Flags::default(),
                        "dsn",
                    ));
                }
            }
            "saas" => {
                let invoices = org_ref.addresses[0].clone();
                for _ in 0..3 {
                    purposes.push((
                        invoices.clone(),
                        EmailClass::Transactional,
                        Flags::default(),
                        "invoice",
                    ));
                }
                let notifications = org_ref.addresses.get(1).cloned().unwrap_or(invoices);
                purposes.push((
                    notifications,
                    EmailClass::Notification,
                    Flags::default(),
                    "price",
                ));
                let noreply = org_ref.addresses.last().unwrap().clone();
                purposes.push((
                    noreply.clone(),
                    EmailClass::Automated,
                    Flags::default(),
                    "confirm",
                ));
                for _ in 0..2 {
                    purposes.push((
                        noreply.clone(),
                        EmailClass::Transactional,
                        Flags {
                            is_otp: true,
                            ..Flags::default()
                        },
                        "otp",
                    ));
                }
            }
            "newsletter" => {
                let hello = org_ref.addresses[0].clone();
                for _ in 0..5 {
                    purposes.push((
                        hello.clone(),
                        EmailClass::Newsletter,
                        Flags {
                            is_mailing_list: true,
                            ..Flags::default()
                        },
                        "issue",
                    ));
                }
                purposes.push((
                    hello.clone(),
                    EmailClass::Automated,
                    Flags::default(),
                    "confirm",
                ));
                // Overflow issues land on a second newsletter so no single
                // address carries the whole class floor.
                let second = format!("bureau@{}", org_ref.domain);
                extra_addresses.push((id.clone(), second.clone()));
                for _ in 0..3 {
                    purposes.push((
                        second.clone(),
                        EmailClass::Newsletter,
                        Flags::default(),
                        "issue",
                    ));
                }
                purposes.push((second, EmailClass::Automated, Flags::default(), "confirm"));
            }
            "school" => {
                let comms = org_ref.addresses[0].clone();
                for _ in 0..2 {
                    purposes.push((
                        comms.clone(),
                        EmailClass::Calendar,
                        Flags::default(),
                        "invite",
                    ));
                }
                for _ in 0..3 {
                    purposes.push((
                        comms.clone(),
                        EmailClass::Notification,
                        Flags::default(),
                        "notice",
                    ));
                }
                let cantine = org_ref.addresses.last().unwrap().clone();
                for _ in 0..3 {
                    purposes.push((
                        cantine.clone(),
                        EmailClass::Notification,
                        Flags::default(),
                        "menu",
                    ));
                }
            }
            _ => {
                let info = org_ref.addresses[0].clone();
                purposes.push((info, EmailClass::Transactional, Flags::default(), "receipt"));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_purpose_email(
        mint: &mut DateMint,
        world: &World,
        owner_id: &str,
        address: &str,
        class: EmailClass,
        flags: Flags,
        purpose: &str,
        emails: &mut Vec<Email>,
        threads: &mut Vec<Thread>,
    ) {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let id = format!("E{:03}", emails.len() + 1);
        let sender = org_or_person_sender(world, address);
        emails.push(Email {
            id: id.clone(),
            thread: thread_id.clone(),
            date: chrono::DateTime::from_naive_utc_and_offset(
                mint.next_service(address),
                chrono::Utc,
            ),
            class,
            flags,
            sender,
            to: vec![participant(world, owner_id, "canonical")],
            language: Language::En,
            style_slot: default_slot(),
            event_refs: Vec::new(),
            value_refs: Vec::new(),
            mentions: Vec::new(),
            notes: Some(format!("[{purpose}]")),
        });
        threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![id],
            structure: None,
        });
    }

    // Person-driven stress purposes.
    if roster.stress.iter().any(|s| s == "ooo") {
        for member in staff.iter().take(3) {
            purposes.push((
                world
                    .cast
                    .people
                    .iter()
                    .find(|p| p.id == member.0)
                    .unwrap()
                    .addresses[0]
                    .clone(),
                EmailClass::Automated,
                Flags::default(),
                "ooo",
            ));
        }
    }
    if let Some(list_org) = roster.organizations.iter().find(|o| o.kind == "list") {
        let list_address = world
            .cast
            .organizations
            .iter()
            .find(|o| o.id == org_ids[&list_org.name])
            .unwrap()
            .addresses[0]
            .clone();
        purposes.push((
            list_address,
            EmailClass::Automated,
            Flags::default(),
            "confirm",
        ));
    }
    if roster.stress.iter().any(|s| s == "list_post") {
        if let (Some(list_org), Some(staff_second)) = (
            roster.organizations.iter().find(|o| o.kind == "list"),
            staff.get(1).or(staff.first()),
        ) {
            let list_address = world
                .cast
                .organizations
                .iter()
                .find(|o| o.id == org_ids[&list_org.name])
                .unwrap()
                .addresses[0]
                .clone();
            let person_address = world
                .cast
                .people
                .iter()
                .find(|p| p.id == staff_second.0)
                .unwrap()
                .addresses[0]
                .clone();
            let thread_id = format!("T{:03}", threads.len() + 1);
            let id = format!("E{:03}", emails.len() + 1);
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.clone(),
                date: chrono::DateTime::from_naive_utc_and_offset(
                    mint.next_service(&person_address),
                    chrono::Utc,
                ),
                class: EmailClass::Personal,
                flags: Flags {
                    is_mailing_list: true,
                    ..Flags::default()
                },
                sender: participant(&world, &staff_second.0, "canonical"),
                to: vec![org_participant(
                    &world,
                    &org_ids[&list_org.name],
                    &list_address,
                )],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                notes: Some("[list_post]".to_string()),
            });
            threads.push(Thread {
                id: thread_id,
                kind: ThreadKind::Singleton,
                subject_pinned: None,
                collides_with: None,
                emails: vec![id],
                structure: None,
            });
        }
    }

    for (org_id, address) in &extra_addresses {
        if let Some(org) = world
            .cast
            .organizations
            .iter_mut()
            .find(|o| &o.id == org_id)
        {
            org.addresses.push(address.clone());
        }
    }
    for (address, class, flags, purpose) in &purposes {
        add_purpose_email(
            &mut mint,
            &world,
            owner_id,
            address,
            *class,
            flags.clone(),
            purpose,
            &mut emails,
            &mut threads,
        );
    }

    // ---- balance the rest as personal/one-off singletons ----
    let target = roster.target_emails.max(40) as usize;
    let remaining = target.saturating_sub(emails.len());
    // Roster one-offs match synthesized people positionally: the people
    // list was built in roster order, so the i-th oneoff hint is the
    // i-th person whose role tag is "oneoff" and trap flag false.
    let wanted: Vec<bool> = roster
        .people
        .iter()
        .map(|p| p.kind == "oneoff" && !p.trap)
        .collect();
    let mut oneoffs: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    for person in &world.cast.people {
        if cursor < wanted.len()
            && wanted[cursor]
            && person.canonical.role.as_deref() == Some("oneoff")
            && !person.trap
        {
            oneoffs.push(person.id.clone());
        }
        if person.canonical.role.is_some() {
            cursor += 1;
        }
    }
    // Code may synthesize additional filler people when the roster lacks
    // enough distinct one-off senders for the census; the fill call names
    // them (person_name slots).
    let needed_once_senders = (remaining / 2).saturating_sub(oneoffs.len());
    let filler_domain = roster
        .organizations
        .first()
        .map(|o| o.domain.clone())
        .unwrap_or_else(|| "personal.example".to_string());
    for i in 0..needed_once_senders {
        let id = format!("P{:02}", world.cast.people.len() + 1);
        let label = i + 1;
        let name_token = slot(
            &mut slots,
            "person_name",
            &format!("one-off human correspondent {label} (a plausible Montréal name)"),
        );
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                name: String::new(),
                organization: None,
                role: Some("oneoff".to_string()),
            },
            addresses: vec![format!(
                "correspondent{}@{filler_domain}",
                world.cast.people.len() + 1
            )],
            aliases: vec![Alias {
                form: name_token,
                kind: AliasKind::DisplayName,
                emails: Vec::new(),
            }],
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
        });
        oneoffs.push(id);
    }
    // Purposes AND fillers become plan lines through the v1 census
    // balancer (it already solves the interacting share constraints);
    // then each line materializes as that many singleton emails, and the
    // revive-pair loop tops the singleton ratio down if needed.
    let mut lines: Vec<crate::census::PlanLine> = Vec::new();
    {
        let mut grouped: HashMap<(String, String), u64> = HashMap::new();
        for (address, class, _, _) in &purposes {
            let class_name = match class {
                EmailClass::Personal => "personal",
                EmailClass::Newsletter => "newsletter",
                EmailClass::Transactional => "transactional",
                EmailClass::Notification => "notification",
                EmailClass::Calendar => "calendar",
                EmailClass::Automated => "automated",
            };
            *grouped
                .entry((address.clone(), class_name.to_string()))
                .or_default() += 1;
        }
        for ((address, class), count) in grouped {
            lines.push(crate::census::PlanLine {
                address,
                class,
                count,
            });
        }
    }
    let cal = &world.meta.calibration;
    let t0 = emails.len();
    let a0 = emails
        .iter()
        .filter(|e| {
            matches!(
                e.class,
                EmailClass::Newsletter
                    | EmailClass::Transactional
                    | EmailClass::Notification
                    | EmailClass::Automated
            )
        })
        .count();
    let s0_top: u64 = {
        let mut volumes: Vec<u64> = {
            let mut counts: HashMap<String, u64> = HashMap::new();
            for email in &emails {
                *counts.entry(email.sender.address.clone()).or_default() += 1;
            }
            for line in &lines {
                *counts.entry(line.address.clone()).or_default() += line.count;
            }
            counts.values().copied().collect()
        };
        volumes.sort_unstable_by(|a, b| b.cmp(a));
        volumes.iter().take(10).sum()
    };
    let structural_total = t0 + lines.iter().map(|l| l.count as usize).sum::<usize>();
    let mut target = roster.target_emails.max(40) as usize;
    target = target.max((a0 as f64 / (cal.automated_share.max - 0.02)).ceil() as usize);
    target = target.max((s0_top as f64 / (cal.top10_sender_share.max - 0.03)).ceil() as usize);
    let personal_needed = target.saturating_sub(structural_total);

    // Filler senders: synthesized one-off people (names are fill slots)
    // plus the studio humans as the multi tier.
    let filler_domain = roster
        .organizations
        .first()
        .map(|o| o.domain.clone())
        .unwrap_or_else(|| "personal.example".to_string());
    let once_tier = (personal_needed / 2).max(1);
    let mut filler_pool: Vec<String> = Vec::new();
    while filler_pool.len() < once_tier {
        let id = format!("P{:02}", world.cast.people.len() + 1);
        let label = world.cast.people.len() + 1;
        let name_token = slot(
            &mut slots,
            "person_name",
            &format!("one-off human correspondent number {label} (a plausible name for the scenario's city)"),
        );
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                name: String::new(),
                organization: None,
                role: Some("oneoff".to_string()),
            },
            addresses: vec![format!("correspondent{label}@{filler_domain}")],
            aliases: vec![Alias {
                form: name_token,
                kind: AliasKind::DisplayName,
                emails: Vec::new(),
            }],
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
        });
        filler_pool.push(id);
    }
    for person in &filler_pool {
        let address = world
            .cast
            .people
            .iter()
            .find(|p| &p.id == person)
            .unwrap()
            .addresses[0]
            .clone();
        lines.push(crate::census::PlanLine {
            address,
            class: "personal".to_string(),
            count: 1,
        });
    }
    let staff_pool: Vec<String> = std::iter::once(owner_id.clone())
        .chain(staff.iter().map(|s| s.0.clone()))
        .collect();
    for id in &staff_pool {
        let address = world
            .cast
            .people
            .iter()
            .find(|p| &p.id == id)
            .unwrap()
            .addresses[0]
            .clone();
        lines.push(crate::census::PlanLine {
            address,
            class: "personal".to_string(),
            count: 2,
        });
    }
    {
        let mut structural = world.clone();
        structural.threads = threads.clone();
        structural.emails = emails.clone();
        lines = crate::expand::balance_plan_pub(&structural, lines);
    }

    // Materialize every line as singleton emails (calendar sprinkled in
    // for personal senders); the thread-level revive pairs afterwards fix
    // the singleton ratio if it rides above the cap.
    let mut calendar_counter = 0usize;
    for line in &lines {
        // Balancer-synthesized addresses get cast people on materialization.
        let unowned = !world
            .cast
            .people
            .iter()
            .any(|p| p.addresses.contains(&line.address))
            && !world
                .cast
                .organizations
                .iter()
                .any(|o| o.addresses.contains(&line.address));
        if unowned {
            let id = format!("P{:02}", world.cast.people.len() + 1);
            let label = world.cast.people.len() + 1;
            let name_token = slot(
                &mut slots,
                "person_name",
                &format!("one-off human correspondent number {label} (a plausible name for the scenario's city)"),
            );
            world.cast.people.push(Person {
                id: id.clone(),
                canonical: Canonical {
                    name: String::new(),
                    organization: None,
                    role: Some("oneoff".to_string()),
                },
                addresses: vec![line.address.clone()],
                aliases: vec![Alias {
                    form: name_token,
                    kind: AliasKind::DisplayName,
                    emails: Vec::new(),
                }],
                persona: None,
                collision_group: None,
                trap: false,
                appears_in: Vec::new(),
            });
        }
        let sender_id = world
            .cast
            .people
            .iter()
            .find(|p| p.addresses.contains(&line.address))
            .map(|p| p.id.clone());
        for _ in 0..line.count {
            let thread_id = format!("T{:03}", threads.len() + 1);
            let id = format!("E{:03}", emails.len() + 1);
            let class = match EmailClass::from_name(&line.class) {
                Some(class) => class,
                None => EmailClass::Personal,
            };
            let class = if class == EmailClass::Personal {
                calendar_counter += 1;
                if calendar_counter % 9 == 4 {
                    EmailClass::Calendar
                } else {
                    class
                }
            } else {
                class
            };
            let flags = if line.class == "transactional" && line.address.contains("no-reply") {
                Flags {
                    is_otp: true,
                    ..Flags::default()
                }
            } else if line.class == "newsletter" {
                Flags {
                    is_mailing_list: true,
                    ..Flags::default()
                }
            } else {
                Flags::default()
            };
            let sender = match &sender_id {
                Some(person_id) => participant(&world, person_id, "canonical"),
                None => org_or_person_sender(&world, &line.address),
            };
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.clone(),
                date: chrono::DateTime::from_naive_utc_and_offset(mint.next_spread(), chrono::Utc),
                class,
                flags,
                sender,
                to: vec![participant(&world, owner_id, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                notes: Some(format!("[{}]", line.class)),
            });
            threads.push(Thread {
                id: thread_id,
                kind: ThreadKind::Singleton,
                subject_pinned: None,
                collides_with: None,
                emails: vec![id],
                structure: None,
            });
        }
    }

    // Trim balancer overshoot back to target, then split any top-sender
    // concentration directly: excess singletons move to fresh people.
    let target_total = target.max(t0 + 20);
    while emails.len() > target_total {
        let last_singleton = threads
            .iter()
            .rposition(|t| t.emails.len() == 1)
            .unwrap_or(threads.len() - 1);
        if last_singleton + 1 > threads.len() {
            break;
        }
        let email_id = threads[last_singleton].emails[0].clone();
        emails.retain(|e| e.id != email_id);
        threads.remove(last_singleton);
    }
    loop {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for email in &emails {
            *counts.entry(email.sender.address.clone()).or_default() += 1;
        }
        let mut volumes: Vec<(String, usize)> = counts.into_iter().collect();
        volumes.sort_by_key(|(_, v)| std::cmp::Reverse(*v));
        let top10: usize = volumes.iter().take(10).map(|(_, v)| v).sum();
        if top10 as f64 / emails.len() as f64 <= 0.335 || emails.is_empty() {
            break;
        }
        let (top_address, top_volume) = volumes[0].clone();
        if top_volume <= 4 {
            break;
        }
        let mut moved = 0usize;
        for email in emails.iter_mut().rev() {
            if moved >= top_volume - 3 {
                break;
            }
            if email.sender.address == top_address
                && email.class == EmailClass::Personal
                && threads
                    .iter()
                    .any(|t| t.emails.len() == 1 && t.emails[0] == email.id)
            {
                let id = format!("P{:02}", world.cast.people.len() + 1);
                let label = world.cast.people.len() + 1;
                let name_token = slot(
                    &mut slots,
                    "person_name",
                    &format!("one-off human correspondent number {label} (a plausible name for the scenario's city)"),
                );
                let address = format!("correspondent{label}@{filler_domain}");
                world.cast.people.push(Person {
                    id: id.clone(),
                    canonical: Canonical {
                        name: String::new(),
                        organization: None,
                        role: Some("oneoff".to_string()),
                    },
                    addresses: vec![address.clone()],
                    aliases: vec![Alias {
                        form: name_token.clone(),
                        kind: AliasKind::DisplayName,
                        emails: Vec::new(),
                    }],
                    persona: None,
                    collision_group: None,
                    trap: false,
                    appears_in: Vec::new(),
                });
                email.sender = Participant {
                    person: Some(id),
                    organization: None,
                    alias: name_token,
                    address,
                };
                moved += 1;
            }
        }
        if moved == 0 {
            break;
        }
    }

    // Revive-style pairs top the singleton-thread ratio down under its
    // cap: two distant emails in one chain per iteration.
    loop {
        let singleton_threads = threads.iter().filter(|t| t.emails.len() == 1).count();
        let total_threads = threads.len();
        if total_threads == 0 || singleton_threads as f64 / total_threads as f64 <= 0.955 {
            break;
        }
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for _ in 0..2 {
            let id = format!("E{:03}", emails.len() + 1);
            emails.push(Email {
                id: id.clone(),
                thread: thread_id.clone(),
                date: chrono::DateTime::from_naive_utc_and_offset(mint.next_spread(), chrono::Utc),
                class: EmailClass::Personal,
                flags: Flags::default(),
                sender: participant(&world, primary_client_id, "canonical"),
                to: vec![participant(&world, owner_id, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                notes: Some("[revive-pair]".to_string()),
            });
            ids.push(id);
        }
        threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Chain,
            subject_pinned: None,
            collides_with: None,
            emails: ids.clone(),
            structure: Some(vec![StructureEdge {
                email: ids[1].clone(),
                parent: ids[0].clone(),
                omit_references: false,
            }]),
        });
    }

    // ---- personas for personal-mail writers ----
    let mut persona_index = 0usize;
    for person in &mut world.cast.people {
        let writes_personal = emails.iter().any(|e| {
            e.sender.person.as_deref() == Some(&person.id) && e.class == EmailClass::Personal
        });
        if person.trap || !writes_personal {
            continue;
        }
        let pid = format!("PER{:02}", persona_index + 1);
        persona_index += 1;
        let fact = padded_token(
            &mut slots,
            "fact",
            &format!("fact about {}", "this person"),
            25,
        );
        let sample1 = padded_token(
            &mut slots,
            "sample",
            "first writing sample in this person's voice",
            130,
        );
        let sample2 = padded_token(
            &mut slots,
            "sample",
            "second writing sample in this person's voice",
            130,
        );
        person.persona = Some(pid.clone());
        person.aliases[0].emails.clear();
        world.personas.push(Persona {
            id: pid,
            facts: vec![fact],
            relationships: Vec::new(),
            writing_samples: vec![sample1, sample2],
        });
    }

    // ---- traps: designate host emails (newsletters) ----
    let newsletter_emails: Vec<String> = emails
        .iter()
        .filter(|e| e.class == EmailClass::Newsletter)
        .take(2)
        .map(|e| e.id.clone())
        .collect();
    for person in world.cast.people.iter_mut().filter(|p| p.trap) {
        person.appears_in = newsletter_emails.clone();
    }
    for email in emails
        .iter_mut()
        .filter(|e| newsletter_emails.contains(&e.id))
    {
        if let Some(trap_id) = world
            .cast
            .people
            .iter()
            .find(|p| p.trap)
            .map(|p| p.id.clone())
        {
            email.mentions.push(trap_id);
        }
    }

    // ---- matter linkage ----
    let mut matter_fill = world.matters.clone();
    for (index, matter) in matter_fill.iter_mut().enumerate() {
        let start = index * 4;
        for (offset, thread) in threads.iter().skip(start).take(4).enumerate() {
            matter.threads.push(thread.id.clone());
            for email_id in &thread.emails {
                matter.emails.push(MatterEmail {
                    email: email_id.clone(),
                    primary: index == 0 && offset == 0 && email_id == &thread.emails[0],
                });
            }
        }
    }
    world.matters = matter_fill;

    // ---- horizons: safe event refs (only past events, at most one) ----
    for email in &mut emails {
        if email.class != EmailClass::Personal || !email.event_refs.is_empty() {
            continue;
        }
        if let Some(event) = world
            .timeline
            .events
            .iter()
            .filter(|ev| ev.date <= email.date.date_naive())
            .max_by_key(|ev| ev.id.clone())
        {
            if hash_seed(&email.id).is_multiple_of(3) {
                email.event_refs.push(event.id.clone());
            }
        }
    }

    // ---- queries (code-templated) ----
    world.queries = templated_queries(&world);

    // ---- style slots (exact allocation over personal mail) ----
    apply_style_slots(&mut world, &mut emails);

    world.threads = threads;
    world.emails = emails;
    world.value_tables = value_tables;
    world.coverage = crate::expand::derive_coverage_pub(&world);
    Ok(Skeleton { world, slots })
}

// -- helpers --

fn empty_world(
    name: &str,
    seed: u64,
    span_start: &chrono::NaiveDate,
    span_end: &chrono::NaiveDate,
) -> World {
    let (p, n, t, c, a, m) = REFERENCE_FLOORS;
    World {
        meta: Meta {
            scenario_id: slug(name),
            title: String::new(),
            seed,
            span: Span {
                start: *span_start,
                end: *span_end,
            },
            calibration: Calibration {
                automated_share: crate::schema::Range {
                    min: 0.36,
                    max: 0.48,
                },
                top10_sender_share: crate::schema::Range {
                    min: 0.22,
                    max: 0.34,
                },
                senders_appearing_once: crate::schema::Range {
                    min: 0.35,
                    max: 0.47,
                },
                singleton_thread_share: crate::schema::Range {
                    min: 0.88,
                    max: 0.96,
                },
                min_span_months: 18,
                french_thread_min: 1,
                per_class_floor: PerClassFloor {
                    personal: p,
                    newsletter: n,
                    transactional: t,
                    notification: c,
                    calendar: a,
                    automated: m,
                },
            },
            taxonomy: [
                "personal",
                "newsletter",
                "transactional",
                "notification",
                "calendar",
                "automated",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            flags: ["is_mailing_list", "is_otp", "spam"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        },
        cast: Cast::default(),
        personas: Vec::new(),
        timeline: Timeline::default(),
        matters: Vec::new(),
        threads: Vec::new(),
        emails: Vec::new(),
        value_tables: Vec::new(),
        style: default_style(),
        queries: Vec::new(),
        coverage: Coverage {
            stress_cases: Vec::new(),
        },
    }
}

fn default_style() -> Style {
    Style {
        length_histogram: [
            ("20-40".into(), 0.28),
            ("40-80".into(), 0.45),
            ("80-150".into(), 0.17),
            ("150-300".into(), 0.10),
        ]
        .into_iter()
        .collect(),
        formality: [
            ("casual".into(), 0.40),
            ("neutral".into(), 0.37),
            ("formal".into(), 0.23),
        ]
        .into_iter()
        .collect(),
        greeting_families: ["hi_first", "hey", "dear_full", "none", "bonjour"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        signoff_families: [
            "thanks",
            "best",
            "cheers",
            "regards",
            "none",
            "merci",
            "bien_a_vous",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        typo_rate: 0.05,
    }
}

impl EmailClass {
    fn from_name(name: &str) -> Option<EmailClass> {
        match name {
            "personal" => Some(EmailClass::Personal),
            "newsletter" => Some(EmailClass::Newsletter),
            "transactional" => Some(EmailClass::Transactional),
            "notification" => Some(EmailClass::Notification),
            "calendar" => Some(EmailClass::Calendar),
            "automated" => Some(EmailClass::Automated),
            _ => None,
        }
    }
}

fn default_slot() -> StyleSlot {
    StyleSlot {
        length_words: (45, 70),
        formality: "neutral".to_string(),
        greeting_family: "hi_first".to_string(),
        signoff_family: "best".to_string(),
        typo_budget: 0,
        phone_sent: false,
    }
}

/// Canonical names are fill tokens; matching roster hints to synthesized
/// people goes through the display-name alias token containing the hint
/// name is impossible pre-fill, so kind-based matching is used instead.
fn slot(slots: &mut Vec<(String, String, String)>, kind: &str, context: &str) -> String {
    let key = format!("{kind}-{}", slots.len());
    slots.push((key.clone(), kind.to_string(), context.to_string()));
    format!("{{{{k:{key}}}}}")
}

fn padded_token(
    slots: &mut Vec<(String, String, String)>,
    kind: &str,
    context: &str,
    min_len: usize,
) -> String {
    let key = format!("{kind}-{}", slots.len());
    slots.push((key.clone(), kind.to_string(), context.to_string()));
    let token = format!("{{{{k:{key}}}}}");
    let padding = min_len.saturating_sub(token.chars().count());
    format!("{token}{}", "-".repeat(padding))
}

fn hash_seed(text: &str) -> u64 {
    text.bytes().fold(1469598103934665603u64, |h, b| {
        (h ^ b as u64).wrapping_mul(1099511628211)
    })
}

fn slug(text: &str) -> String {
    let slugged: String = text
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    slugged.trim_matches('-').to_string()
}

fn initials_token(person: &PersonHint) -> String {
    let parts: Vec<&str> = person.name.split_whitespace().collect();
    let initials: Vec<String> = parts
        .iter()
        .filter_map(|p| p.chars().next())
        .map(|c| format!("{c}."))
        .collect();
    initials.join(" ")
}

fn org_addresses(kind: &str, domain: &str) -> Vec<String> {
    let local = match kind {
        "bank" => vec!["notifications", "mailer-daemon"],
        "saas" => vec!["invoices", "notifications", "no-reply"],
        "newsletter" => vec!["hello"],
        "list" => vec!["list"],
        "school" => vec!["communications", "cantine"],
        _ => vec!["info"],
    };
    local.iter().map(|l| format!("{l}@{domain}")).collect()
}

fn person_address(
    person: &PersonHint,
    org_id: Option<&str>,
    world: &World,
    roster: &Roster,
) -> String {
    let slug_name = slug(&person.name).replace('-', ".");
    if let Some(org_id) = org_id {
        if let Some(org) = world.cast.organizations.iter().find(|o| o.id == org_id) {
            return format!("{slug_name}@{}", org.domain);
        }
    }
    let fallback_domain = roster
        .organizations
        .first()
        .map(|o| o.domain.clone())
        .unwrap_or_else(|| "personal.example".to_string());
    format!("{slug_name}@{fallback_domain}")
}

fn participant(world: &World, person_id: &str, _form: &str) -> Participant {
    let person = world
        .cast
        .people
        .iter()
        .find(|p| p.id == person_id)
        .unwrap();
    Participant {
        person: Some(person.id.clone()),
        organization: None,
        alias: person
            .aliases
            .iter()
            .find(|a| a.kind == AliasKind::DisplayName)
            .map(|a| a.form.clone())
            .unwrap_or_default(),
        address: person.addresses[0].clone(),
    }
}

fn org_participant(world: &World, org_id: &str, address: &str) -> Participant {
    Participant {
        person: None,
        organization: Some(org_id.to_string()),
        alias: world
            .cast
            .organizations
            .iter()
            .find(|o| o.id == org_id)
            .map(|o| o.name.clone())
            .unwrap_or_default(),
        address: address.to_string(),
    }
}

fn org_or_person_sender(world: &World, address: &str) -> Participant {
    if let Some(org) = world
        .cast
        .organizations
        .iter()
        .find(|o| o.addresses.iter().any(|a| a == address))
    {
        return Participant {
            person: None,
            organization: Some(org.id.clone()),
            alias: org.name.clone(),
            address: address.to_string(),
        };
    }
    if let Some(person) = world
        .cast
        .people
        .iter()
        .find(|p| p.addresses.iter().any(|a| a == address))
    {
        return participant(world, &person.id, "canonical");
    }
    Participant {
        person: None,
        organization: world.cast.organizations.first().map(|o| o.id.clone()),
        alias: "Unknown Sender".to_string(),
        address: address.to_string(),
    }
}

fn span_from_events(roster: &Roster) -> (chrono::NaiveDate, chrono::NaiveDate) {
    let months: Vec<&str> = roster.events.iter().map(|e| e.month.as_str()).collect();
    let first = months
        .first()
        .and_then(|m| parse_month_start(m))
        .unwrap_or_else(|| chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
    let last = months
        .last()
        .and_then(|m| parse_month_start(m))
        .unwrap_or(first);
    (first.pred_opt().unwrap(), last + chrono::Months::new(4))
}

fn parse_month_start(month: &str) -> Option<chrono::NaiveDate> {
    let (y, m) = month.split_once('-')?;
    chrono::NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, 1)
}

/// Deterministic date minter: unique instants, thread clusters in matter
/// months, service senders rhythmically spaced, filler spread over the
/// span. Uniqueness by construction via a running instant cursor.
struct DateMint {
    cursor: chrono::NaiveDateTime,
    span_end: chrono::NaiveDateTime,
    used: HashSet<String>,
}

impl DateMint {
    fn new(span_start: chrono::NaiveDate, span_end: chrono::NaiveDate, seed: u64) -> Self {
        let mut cursor = span_start.and_hms_opt(8, 0, 0).unwrap();
        cursor += chrono::Duration::hours((seed % 48) as i64);
        DateMint {
            cursor,
            span_end: span_end.and_hms_opt(20, 0, 0).unwrap(),
            used: HashSet::new(),
        }
    }

    fn mint(&mut self, forward_days: i64) -> chrono::NaiveDateTime {
        let mut candidate = self.cursor + chrono::Duration::days(forward_days);
        if candidate > self.span_end {
            candidate = self.span_end - chrono::Duration::hours(1);
        }
        while !self.used.insert(candidate.and_utc().to_rfc3339()) {
            candidate += chrono::Duration::seconds(37);
        }
        self.cursor = candidate;
        candidate
    }

    fn next_in_matter(&mut self, _matter: usize, offset: usize) -> chrono::NaiveDateTime {
        self.mint(offset as i64)
    }

    fn next_service(&mut self, _address: &str) -> chrono::NaiveDateTime {
        self.mint(9)
    }

    fn next_spread(&mut self) -> chrono::NaiveDateTime {
        self.mint(1)
    }
}

fn templated_queries(world: &World) -> Vec<Query> {
    let mut queries = Vec::new();
    let mut query_index = 0;
    let mut push = |question: String,
                    steps: Vec<LookupStep>,
                    tie: TieBreak,
                    shape: Option<std::collections::BTreeMap<String, String>>| {
        query_index += 1;
        queries.push(Query {
            id: format!("Q{query_index:02}"),
            question,
            lookup: Lookup { steps },
            tie_break: tie,
            answer_shape: shape,
        });
    };
    let owner = world.cast.people.first().cloned();
    if let Some(owner) = &owner {
        let canonical = owner
            .aliases
            .iter()
            .find(|a| a.kind == AliasKind::DisplayName)
            .map(|a| a.form.clone())
            .unwrap_or_else(|| owner.canonical.name.clone());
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
            None,
        );
    }
    let collision: Vec<&Person> = world
        .cast
        .people
        .iter()
        .filter(|p| p.collision_group.is_some())
        .collect();
    if collision.len() >= 2 {
        let name = collision[0]
            .aliases
            .iter()
            .find(|a| a.kind == AliasKind::DisplayName)
            .map(|a| a.form.clone())
            .unwrap_or_else(|| collision[0].canonical.name.clone());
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
            None,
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
            None,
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
            None,
        );
    }
    let trap = world.cast.people.iter().find(|p| p.trap);
    if let Some(trap) = trap {
        let name = trap
            .aliases
            .iter()
            .find(|a| a.kind == AliasKind::DisplayName)
            .map(|a| a.form.clone())
            .unwrap_or_else(|| trap.canonical.name.clone());
        push(
            format!("Who is {name}, mentioned in the newsletter?"),
            vec![
                LookupStep::ResolveAlias { form: name },
                LookupStep::Project {
                    fields: vec![ProjectField::Name],
                },
            ],
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
            None,
        );
    }
    queries
}

fn apply_style_slots(world: &mut World, emails: &mut [Email]) {
    let buckets: Vec<((u32, u32), f64)> = world
        .style
        .length_histogram
        .iter()
        .filter_map(|(k, v)| {
            let (lo, hi) = k.split_once('-')?;
            Some(((lo.parse().ok()?, hi.parse().ok()?), *v))
        })
        .collect();
    let formalities: Vec<(String, f64)> = world
        .style
        .formality
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    let personal: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| e.class == EmailClass::Personal)
        .map(|(i, _)| i)
        .collect();
    let lengths = crate::expand::exact_allocation_pub(&buckets, personal.len());
    let forms = crate::expand::exact_allocation_pub(&formalities, personal.len());
    for (slot_index, email_index) in personal.iter().enumerate() {
        let email = &mut emails[*email_index];
        if let Some(&(lo, hi)) = lengths.get(slot_index) {
            let mid = lo + (hi - lo) / 2;
            email.style_slot.length_words = (mid.saturating_sub(5), mid + 5);
        }
        if let Some(form) = forms.get(slot_index).cloned() {
            email.style_slot.formality = form.clone();
        }
    }
}
