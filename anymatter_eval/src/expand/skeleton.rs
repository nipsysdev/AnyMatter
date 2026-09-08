use super::{PersonHint, Roster, Skeleton};
use crate::schema::*;
use std::collections::{HashMap, HashSet};

const REFERENCE_FLOORS: (usize, usize, usize, usize, usize, usize) = (30, 10, 12, 10, 5, 9);

/// Deterministic skeleton synthesis: everything structural is minted here
/// from the roster + a seed derived from the scenario name. Placeholders
/// (unique "{{k:...}}" tokens) mark every prose field the fill call owns.
pub fn synthesize(roster: &Roster, name: &str) -> Result<Skeleton, String> {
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
                &format!(
                    "organization of kind {} — use the exact name \"{}\"",
                    org.kind, org.name
                ),
            ),
            domain: org.domain.clone(),
            addresses,
            aliases: Vec::new(),
        });
        org_ids.insert(org.name.clone(), id);
    }
    let mut person_ids: HashMap<(String, String), String> = HashMap::new();
    let mut persona_hints: HashMap<String, String> = HashMap::new();
    let mut collision_groups: HashMap<String, Vec<String>> = HashMap::new();
    // Collision partners share ONE name slot so the shared display name
    // (the point of the stress case) cannot diverge at fill time.
    let mut shared_name_tokens: HashMap<String, String> = HashMap::new();
    // Initials aliases must be unique across the cast — two different
    // J. P.s would trip the alias-collision lint.
    let mut initials_counts: HashMap<String, usize> = HashMap::new();
    for person in &roster.people {
        *initials_counts.entry(initials_token(person)).or_default() += 1;
    }
    for (index, person) in roster.people.iter().enumerate() {
        let id = format!("P{:02}", index + 1);
        let org_id = person
            .at_org
            .as_ref()
            .and_then(|org| org_ids.get(org).cloned());
        let address = person_address(person, org_id.as_deref(), &world, roster);
        // A collision twin either declares collision_with itself or is
        // the declared partner's namesake; both sides share the group.
        let inferred_collision = person.collision_with.is_none()
            && roster
                .people
                .iter()
                .any(|other| other.name == person.name && other.collision_with.is_some());
        let in_collision = person.collision_with.is_some() || inferred_collision;
        // The roster call read the outline and named these people; the
        // fill call never sees the roster, so the slot context carries
        // the name to use exactly — keeping identities, addresses, and
        // outline flavor coherent.
        let name_token = if in_collision {
            shared_name_tokens
                .entry(slug(&person.name))
                .or_insert_with(|| {
                    slot(
                        &mut slots,
                        "person_name",
                        &format!(
                            "display name shared by the collision pair — use the exact name \"{}\"",
                            person.name
                        ),
                    )
                })
                .clone()
        } else {
            slot(
                &mut slots,
                "person_name",
                &format!(
                    "person of kind {} (language {}) — use the exact name \"{}\"",
                    person.kind, person.language, person.name
                ),
            )
        };
        let mut aliases = vec![Alias {
            form: name_token.clone(),
            kind: AliasKind::DisplayName,
            emails: Vec::new(),
        }];
        let unique_initials = initials_counts.get(&initials_token(person)) == Some(&1);
        if !in_collision && unique_initials {
            aliases.push(Alias {
                form: initials_token(person),
                kind: AliasKind::Initials,
                emails: Vec::new(),
            });
        }
        if in_collision {
            let group = format!("auto-{}", slug(&person.name));
            collision_groups.entry(group).or_default().push(id.clone());
        }
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                // Same slot as the display alias: after the fill call
                // both hold the identical name (traps included).
                name: name_token.clone(),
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
        person_ids.insert((person.name.clone(), person.kind.clone()), id.clone());
        // Persona prose needs to know WHO it describes; roster names are
        // the anchor (synthesized correspondents register at minting).
        persona_hints.insert(id, person.name.clone());
    }
    // Collision groups need a shared concrete value (empty strings
    // collide); sorted so group numbering is run-to-run stable.
    let mut group_values: HashMap<String, String> = HashMap::new();
    let mut counter = 0;
    let mut ordered_groups: Vec<&String> = collision_groups.keys().collect();
    ordered_groups.sort();
    for group in ordered_groups {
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
        if !event_month_in_window(&event.month) {
            return Err(format!(
                "event month {:?} outside 2000-01..=2100-12",
                event.month
            ));
        }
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
    let owner_id = pid(&person_ids, roster, owner, "studio")
        .ok_or_else(|| format!("inbox owner {owner} missing from roster people"))?;
    let mut staff: Vec<(String, String)> = roster
        .people
        .iter()
        .filter(|p| p.kind == "studio" && p.name != *owner && !p.trap)
        .filter_map(|p| pid(&person_ids, roster, &p.name, "studio").map(|id| (id, p.name.clone())))
        .collect();
    let primary_client = roster
        .people
        .iter()
        .find(|p| p.kind == "client" && !p.trap)
        .ok_or("roster needs at least one client person")?;
    let primary_client_id = pid(&person_ids, roster, &primary_client.name, "client")
        .ok_or("primary client id missing")?;
    // A solo studio has no staff; the primary client stands in so thin
    // rosters still get fork/collision/ooo structure instead of panicking.
    if staff.is_empty() {
        staff.push((primary_client_id.clone(), primary_client.name.clone()));
    }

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
        let mut ids = Vec::new();
        let mut dates: Vec<chrono::NaiveDate> = Vec::new();
        for i in 0..4 {
            let id = format!("E{:03}", emails.len() + 1);
            // The pair alternates sender and recipient so the thread is
            // always a real exchange, never self-addressed.
            let (sender, to) = if i % 2 == 0 {
                (owner_id.clone(), primary_client_id.clone())
            } else {
                (primary_client_id.clone(), owner_id.clone())
            };
            let date = mint.next_in_matter(0, i).date();
            dates.push(date);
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
                date: date
                    .and_hms_opt(0, 0, 0)
                    .map(|t| chrono::DateTime::from_naive_utc_and_offset(t, chrono::Utc))
                    .unwrap_or_default(),
                class: EmailClass::Personal,
                flags: Flags::default(),
                sender: participant(&world, &sender, "canonical"),
                to: vec![participant(&world, &to, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: value_ref,
                mentions: Vec::new(),
                cc: Vec::new(),
                reply_to: None,
                attachments: Vec::new(),
                method: None,
                otp: None,
                notes: Some(slot(&mut slots, "note", "email in the deadline chain")),
            });
            ids.push(id);
        }
        // Ground truth dates are minted by code from the thread's own
        // email dates (strictly increasing), never by the model — the
        // eval's value tracking must not depend on model arithmetic.
        value_tables.push(ValueTable {
            thread: thread_id.to_string(),
            key: chain_value_key.clone(),
            positions: [0, 2, 3]
                .iter()
                .map(|position| ValueAt {
                    position: *position,
                    value: dates[*position].format("%Y-%m-%d").to_string(),
                })
                .collect(),
        });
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
    }

    if roster.stress.iter().any(|s| s == "fork") {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for i in 0..3 {
            let id = format!("E{:03}", emails.len() + 1);
            // Replies cycle the staff so a solo studio still yields a
            // real fork (two separate replies to the same parent).
            let (sender, to): (String, String) = if i == 0 {
                (owner_id.clone(), staff[0].0.clone())
            } else {
                (staff[(i - 1) % staff.len()].0.clone(), owner_id.clone())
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
                cc: Vec::new(),
                reply_to: None,
                attachments: Vec::new(),
                method: None,
                otp: None,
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
                cc: Vec::new(),
                reply_to: None,
                attachments: Vec::new(),
                method: None,
                otp: None,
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
                    .find(|p| p.kind == "client" && p.name != primary_client.name && !p.trap)
                    .map(|p| pid(&person_ids, roster, &p.name, "client").unwrap_or_default())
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
                    cc: Vec::new(),
                    reply_to: None,
                    attachments: Vec::new(),
                    method: None,
                    otp: None,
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

    // French presence is a calibration axis in its own right, not just a
    // stress case: the corpus needs a meaningful French share (target
    // ~9%, the reference world sits near 21%). Fully-French 2-email
    // chains over the francophone cast serve both the french_thread
    // floor and the share; the filler solver counts them.
    let fr_senders: Vec<String> = roster
        .people
        .iter()
        .filter(|p| p.language == "fr" && !p.trap && p.kind != "oneoff")
        .filter_map(|p| pid(&person_ids, roster, &p.name, &p.kind))
        .collect();
    let has_french_stress = roster.stress.iter().any(|s| s == "french");
    if has_french_stress || !fr_senders.is_empty() {
        let mut senders = fr_senders.clone();
        if senders.is_empty() {
            senders.push(primary_client_id.clone());
        }
        let floor_threads = world.meta.calibration.french_thread_min.max(1) as usize;
        let fr_needed = ((roster.target_emails.max(40) as f64) * 0.09).ceil() as usize;
        let share_threads = fr_needed.div_ceil(2);
        let wanted = if has_french_stress {
            floor_threads.max(share_threads)
        } else {
            share_threads
        };
        // Two chains per francophone at most so sender volume stays flat.
        for thread in 0..wanted.min(senders.len() * 2) {
            let fr_id = senders[thread % senders.len()].clone();
            let thread_id = format!("T{:03}", threads.len() + 1);
            let mut ids = Vec::new();
            for i in 0..2 {
                let id = format!("E{:03}", emails.len() + 1);
                let (sender, to) = if i == 0 {
                    (fr_id.clone(), owner_id.clone())
                } else {
                    (owner_id.clone(), fr_id.clone())
                };
                emails.push(Email {
                    id: id.clone(),
                    thread: thread_id.clone(),
                    date: chrono::DateTime::from_naive_utc_and_offset(
                        mint.next_in_matter(2, thread * 2 + i),
                        chrono::Utc,
                    ),
                    class: EmailClass::Personal,
                    flags: Flags::default(),
                    sender: participant(&world, &sender, "canonical"),
                    to: vec![participant(&world, &to, "canonical")],
                    language: Language::Fr,
                    style_slot: default_slot(),
                    event_refs: Vec::new(),
                    value_refs: Vec::new(),
                    mentions: Vec::new(),
                    cc: Vec::new(),
                    reply_to: None,
                    attachments: Vec::new(),
                    method: None,
                    otp: None,
                    notes: Some(slot(
                        &mut slots,
                        "note",
                        "email in a French-language thread (write the note in French)",
                    )),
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
        slots: &mut Vec<(String, String, String)>,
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
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
            notes: Some(slot(slots, "note", &purpose_context(purpose, &class))),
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
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
                notes: Some(slot(
                    &mut slots,
                    "note",
                    "note for a post this studio member sent to a mailing list (the list address is the recipient)",
                )),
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

    // ---- spam trio: classification ground truth. Spam is a flag; the
    // classes stay the real shapes each spam mimics. Senders are cast
    // persons on lookalike domains so the phishing tells (reply-to
    // divergence, suspicious archive) are manifest material ----
    mint_spam_trio(
        &mut world,
        &mut emails,
        &mut threads,
        &mut mint,
        &owner_id,
        &mut slots,
    );

    // ---- GitHub-style per-event notifications: sender is the org, the
    // cc address carries the subscription reason in its local part ----
    mint_reason_cc_notifications(
        &mut world,
        &mut emails,
        &mut threads,
        &mut mint,
        &owner_id,
        &mut slots,
        &roster.organizations,
    );

    // Coverage requires one address speaking in three classes (the
    // same-sender divergent-verbs stress case): a dedicated bulletin@
    // trio, volume 3, within the address cap.
    if let Some(org) = roster
        .organizations
        .iter()
        .find(|o| o.kind == "bank")
        .or_else(|| roster.organizations.first())
    {
        let trio = format!("bulletin@{}", org.domain);
        extra_addresses.push((org_ids[&org.name].clone(), trio.clone()));
        purposes.push((
            trio.clone(),
            EmailClass::Transactional,
            Flags::default(),
            "trio_receipt",
        ));
        purposes.push((
            trio.clone(),
            EmailClass::Notification,
            Flags::default(),
            "trio_notice",
        ));
        purposes.push((
            trio,
            EmailClass::Newsletter,
            Flags {
                is_mailing_list: true,
                ..Flags::default()
            },
            "trio_digest",
        ));
    }

    top_up_class_floors(
        &mut purposes,
        &world,
        &roster.organizations,
        &mut extra_addresses,
    );
    spread_purposes(
        &mut purposes,
        &world,
        &roster.organizations,
        &mut extra_addresses,
    );

    for (org_id, address) in &extra_addresses {
        if let Some(org) = world
            .cast
            .organizations
            .iter_mut()
            .find(|o| &o.id == org_id)
        {
            if !org.addresses.contains(address) {
                org.addresses.push(address.clone());
            }
        }
    }
    for (address, class, flags, purpose) in &purposes {
        add_purpose_email(
            &mut mint,
            &world,
            &owner_id,
            address,
            *class,
            flags.clone(),
            purpose,
            &mut slots,
            &mut emails,
            &mut threads,
        );
    }

    // ---- direct filler solver: close the census exactly ----
    let mut base = CensusBase::of(&emails, &threads);
    let cal = world.meta.calibration.clone();
    let target = roster.target_emails.max(40) as usize;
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
    let filler_domain = "freemail.example".to_string();
    // Roster one-offs keep their language: French one-offs write French
    // singletons (the language tags feed the share, not just matters).
    let fr_oneoff: HashSet<String> = roster
        .people
        .iter()
        .filter(|p| p.kind == "oneoff" && !p.trap && p.language == "fr")
        .filter_map(|p| pid(&person_ids, roster, &p.name, "oneoff"))
        .collect();
    let chain_pool: Vec<(String, String)> = std::iter::once(owner_id.clone())
        .chain(staff.iter().map(|s| s.0.clone()))
        .map(|id| {
            let address = world
                .cast
                .people
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.addresses[0].clone())
                .unwrap_or_default();
            (id, address)
        })
        .collect();
    let mut solution = solve_filler(&base, &chain_pool, target, &cal);
    // Lean casts can be structurally infeasible (top-10 concentration
    // needs a total the automated floor forbids); extra service mail
    // widens the range until the census lands.
    for _ in 0..3 {
        if solution.1 == 0.0 {
            break;
        }
        let top10_sum: u64 = {
            let mut values: Vec<u64> = base.volumes.iter().map(|(_, v)| *v).collect();
            values.sort_unstable_by(|a, b| b.cmp(a));
            values.iter().take(10).sum()
        };
        let needed = ((cal.automated_share.min / cal.top10_sender_share.max) * top10_sum as f64)
            as usize
            + 2;
        let before = purposes.len();
        top_up_automated(
            &mut purposes,
            needed.saturating_sub(base.automated).max(4),
            &world,
            &roster.organizations,
            &mut extra_addresses,
        );
        for (org_id, address) in &extra_addresses {
            if let Some(org) = world
                .cast
                .organizations
                .iter_mut()
                .find(|o| &o.id == org_id)
            {
                if !org.addresses.contains(address) {
                    org.addresses.push(address.clone());
                }
            }
        }
        for (address, class, flags, purpose) in &purposes[before..] {
            add_purpose_email(
                &mut mint,
                &world,
                &owner_id,
                address,
                *class,
                flags.clone(),
                purpose,
                &mut slots,
                &mut emails,
                &mut threads,
            );
        }
        base = CensusBase::of(&emails, &threads);
        solution = solve_filler(&base, &chain_pool, target, &cal);
    }
    let solution = solution.0;

    // Once tier: roster one-off people first (already in cast, names are
    // slots), then synthesized correspondents. Dual tier: synthesized
    // correspondents writing two singleton emails each.
    let mut singleton_senders: Vec<(String, &'static str)> = Vec::new();
    for id in oneoffs.iter().take(solution.once_tier) {
        singleton_senders.push((id.clone(), "oneoff"));
    }
    while singleton_senders.len() < solution.once_tier {
        let id = mint_correspondent(&mut world, &mut slots, &filler_domain);
        persona_hints.insert(id.clone(), "an unnamed one-off correspondent".to_string());
        singleton_senders.push((id, "oneoff"));
    }
    for _ in 0..solution.dual_tier {
        let id = mint_correspondent(&mut world, &mut slots, &filler_domain);
        persona_hints.insert(id.clone(), "an unnamed recurring correspondent".to_string());
        singleton_senders.push((id.clone(), "correspondent"));
        singleton_senders.push((id, "correspondent"));
    }

    // Materialize singleton filler emails; every 9th becomes a calendar
    // invite so the calendar floor is met from the filler itself.
    let mut calendar_counter = 0usize;
    for (sender_id, tag) in &singleton_senders {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let id = format!("E{:03}", emails.len() + 1);
        calendar_counter += 1;
        let class = if calendar_counter % 9 == 4 {
            EmailClass::Calendar
        } else {
            EmailClass::Personal
        };
        let is_fr = fr_oneoff.contains(sender_id);
        let language = if is_fr { Language::Fr } else { Language::En };
        let mut note_context = if class == EmailClass::Calendar {
            "note for a calendar invite this correspondent sends the studio owner".to_string()
        } else if *tag == "oneoff" {
            "note for a one-off email from a new correspondent to the studio owner: what they want and why it never became a thread".to_string()
        } else {
            "note for one of two standalone emails this correspondent sends the studio owner, months apart".to_string()
        };
        if is_fr {
            note_context.push_str(" (write the note in French)");
        }
        emails.push(Email {
            id: id.clone(),
            thread: thread_id.clone(),
            date: chrono::DateTime::from_naive_utc_and_offset(mint.next_spread(), chrono::Utc),
            class,
            flags: Flags::default(),
            sender: participant(&world, sender_id, "canonical"),
            to: vec![participant(&world, &owner_id, "canonical")],
            language,
            style_slot: default_slot(),
            event_refs: Vec::new(),
            value_refs: Vec::new(),
            mentions: Vec::new(),
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
            notes: Some(slot(&mut slots, "note", &note_context)),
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

    // Multi tier: 2-email follow-up chains sent by existing humans
    // (owner/staff), lowest current volume first so no sender
    // concentrates. Adds non-singleton threads without new senders.
    let mut chain_volumes: HashMap<String, u64> = HashMap::new();
    for email in &emails {
        if let Some(person) = &email.sender.person {
            *chain_volumes.entry(person.clone()).or_default() += 1;
        }
    }
    let pool_ids: Vec<String> = chain_pool.iter().map(|(id, _)| id.clone()).collect();
    let chain_assignment = assign_chains(&mut chain_volumes, &pool_ids, solution.chains);
    for sender_id in &chain_assignment {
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
                sender: participant(&world, sender_id, "canonical"),
                to: vec![participant(&world, &owner_id, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
                notes: Some(slot(
                    &mut slots,
                    "note",
                    "note for one email of a two-message follow-up exchange between this studio member and the owner",
                )),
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

    // Backstops for solver miss (e.g. structurally infeasible roster):
    // trim overshoot, then split top-sender concentration by moving
    // excess personal singletons onto fresh people.
    let target_total = solution.total.max(base.total + 20);
    while emails.len() > target_total {
        // Trim only true singletons; with none left the loop cannot
        // shrink further without orphaning multi-email threads.
        let Some(last_singleton) = threads.iter().rposition(|t| t.emails.len() == 1) else {
            break;
        };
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
                let address_token = slot(
                    &mut slots,
                    "address",
                    &format!(
                        "email local part for one-off human correspondent {label}, derived from their name (lowercase, dots allowed)"
                    ),
                );
                let address = format!("{address_token}@{filler_domain}");
                persona_hints.insert(id.clone(), format!("one-off correspondent {label}"));
                world.cast.people.push(Person {
                    id: id.clone(),
                    canonical: Canonical {
                        name: name_token.clone(),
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
                sender: participant(&world, &primary_client_id, "canonical"),
                to: vec![participant(&world, &owner_id, "canonical")],
                language: Language::En,
                style_slot: default_slot(),
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
                notes: Some(slot(
                    &mut slots,
                    "note",
                    "note for one email of a revived two-message exchange: a client relationship reactivated after months of silence",
                )),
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

    // ---- exact French-share completion ----
    // The solver's landing point drifts from the roster target, so the
    // pre-minted French estimate can land just under the share floor.
    // Close it against the FINAL total: one 2-email chain at a time to
    // the lowest-volume francophone, capped per sender so volume stays
    // spread.
    if !fr_senders.is_empty() {
        let mut fr_extra_chains: HashMap<String, usize> = HashMap::new();
        loop {
            let fr = emails.iter().filter(|e| e.language == Language::Fr).count();
            if fr as f64 / emails.len() as f64 >= 0.085 {
                break;
            }
            // Calibration wins over the share: when one more personal
            // chain would sink the automated share under its floor
            // (thin corpora sit right at the edge), stop — the share
            // stays best-effort rather than breaking the census.
            let automated = emails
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
            if automated as f64 / ((emails.len() + 2) as f64) < cal.automated_share.min {
                break;
            }
            let address_of = |id: &str| -> Option<String> {
                world
                    .cast
                    .people
                    .iter()
                    .find(|p| p.id == id)
                    .map(|p| p.addresses[0].clone())
            };
            let volume_of = |id: &str| -> usize {
                address_of(id)
                    .map(|address| {
                        emails
                            .iter()
                            .filter(|e| e.sender.address == address)
                            .count()
                    })
                    .unwrap_or(usize::MAX)
            };
            // A chain only mints when the census stays inside its
            // ranges after it: simulate the two emails landing on the
            // candidate's address and check the top-10 concentration
            // the same way the calibration lint measures it.
            let mut address_volumes: HashMap<String, usize> = HashMap::new();
            for email in &emails {
                *address_volumes
                    .entry(email.sender.address.clone())
                    .or_default() += 1;
            }
            let mut candidates: Vec<String> = fr_senders
                .iter()
                .filter(|id| fr_extra_chains.get(*id).copied().unwrap_or(0) < 3)
                .filter(|id| volume_of(id) < 6)
                .cloned()
                .collect();
            candidates.sort_by_key(|id| volume_of(id));
            let mut chosen: Option<String> = None;
            for candidate in &candidates {
                let Some(address) = address_of(candidate) else {
                    continue;
                };
                let mut simulated = address_volumes.clone();
                *simulated.entry(address).or_default() += 2;
                let mut volumes: Vec<usize> = simulated.values().copied().collect();
                volumes.sort_unstable_by(|a, b| b.cmp(a));
                let top10: usize = volumes.iter().take(10).sum();
                if top10 as f64 / ((emails.len() + 2) as f64) <= cal.top10_sender_share.max {
                    chosen = Some(candidate.clone());
                    break;
                }
            }
            let Some(fr_id) = chosen else {
                break;
            };
            *fr_extra_chains.entry(fr_id.clone()).or_default() += 1;
            let thread_id = format!("T{:03}", threads.len() + 1);
            let mut ids = Vec::new();
            for i in 0..2 {
                let id = format!("E{:03}", emails.len() + 1);
                let (sender, to) = if i == 0 {
                    (fr_id.clone(), owner_id.clone())
                } else {
                    (owner_id.clone(), fr_id.clone())
                };
                emails.push(Email {
                    id: id.clone(),
                    thread: thread_id.clone(),
                    date: chrono::DateTime::from_naive_utc_and_offset(
                        mint.next_in_matter(2, fr_extra_chains.len() * 2 + i),
                        chrono::Utc,
                    ),
                    class: EmailClass::Personal,
                    flags: Flags::default(),
                    sender: participant(&world, &sender, "canonical"),
                    to: vec![participant(&world, &to, "canonical")],
                    language: Language::Fr,
                    style_slot: default_slot(),
                    event_refs: Vec::new(),
                    value_refs: Vec::new(),
                    mentions: Vec::new(),
                    cc: Vec::new(),
                    reply_to: None,
                    attachments: Vec::new(),
                    method: None,
                    otp: None,
                    notes: Some(slot(
                        &mut slots,
                        "note",
                        "email in a French-language thread (write the note in French)",
                    )),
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
        // Facts and samples must describe THIS person; the anchored name
        // keeps the model from writing about whoever shares the chunk.
        let who = persona_hints
            .get(&person.id)
            .cloned()
            .unwrap_or_else(|| "this person".to_string());
        let pid = format!("PER{:02}", persona_index + 1);
        persona_index += 1;
        let fact = padded_token(&mut slots, "fact", &format!("fact about {who} themself"));
        let sample1 = padded_token(
            &mut slots,
            "sample",
            &format!("first writing sample in {who}'s own voice"),
        );
        let sample2 = padded_token(
            &mut slots,
            "sample",
            &format!("second writing sample in {who}'s own voice"),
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

    // ---- matter linkage (before trap hosts: a trap's host newsletter
    // must never inform a matter, so hosts are picked from newsletters
    // no matter claims) ----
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

    // ---- matter crosslinks: at least two emails inform two matters
    // (many-to-many ground truth, mirroring the reference world's
    // spine+ops pair) ----
    crosslink_matters(&threads, &mut world.matters, &mut emails, &mut slots);

    // ---- traps: designate host emails (unclaimed newsletters) ----
    // Hosts round-robin so traps spread across the noise mail instead
    // of piling onto the same two newsletters; when free newsletters
    // run out, the last hosts are shared.
    let matter_emails: HashSet<String> = world
        .matters
        .iter()
        .flat_map(|m| m.emails.iter().map(|me| me.email.clone()))
        .collect();
    let free_newsletters: Vec<String> = emails
        .iter()
        .filter(|e| e.class == EmailClass::Newsletter && !matter_emails.contains(&e.id))
        .map(|e| e.id.clone())
        .collect();
    let mut host_of: HashMap<String, Vec<String>> = HashMap::new();
    if !free_newsletters.is_empty() {
        for (index, person) in world.cast.people.iter_mut().filter(|p| p.trap).enumerate() {
            let host = free_newsletters[index.min(free_newsletters.len() - 1)].clone();
            person.appears_in = vec![host.clone()];
            host_of.entry(host).or_default().push(person.id.clone());
        }
    }
    for email in emails.iter_mut() {
        if let Some(trap_ids) = host_of.get(&email.id) {
            email.mentions.extend(trap_ids.iter().cloned());
        }
    }

    // ---- positive entity mentions: recall ground truth. Traps cover
    // the false-positive side; this pass mints the true-positive side
    // (client orgs, colleagues, vendors discussed in human mail) with
    // per-category fill notes ----
    assign_positive_mentions(roster, &person_ids, &org_ids, &mut emails, &mut slots);

    // ---- alias pins for the owner and the client core: the pinned
    // surface forms (canonical + initials) mark exactly which emails
    // must carry them verbatim ----
    pin_core_aliases(&mut world, &mut emails, &mut slots, &owner_id);

    // ---- secondary alias taxonomy: nickname (owner), typo near-miss
    // (client), formal title (professional) — each pinned to an email
    // whose surface form rewrites to match ----
    emit_secondary_alias_forms(
        &mut world,
        &mut emails,
        &mut slots,
        roster,
        &person_ids,
        &owner_id,
    );

    // ---- structured calendar/otp ground truth + content-bearing
    // attachments, minted over the final email set ----
    enrich_calendar_and_otp(&mut emails, &mut slots);
    attach_receipts_and_bounces(&mut emails);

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
    // ---- style slots (exact allocation over personal mail) ----
    apply_style_slots(&mut world, &mut emails);

    world.threads = threads;
    world.emails = emails;
    world.value_tables = value_tables;
    // Queries template off value tables, so they mint only after the
    // tables are attached. The French question's text is a fill slot
    // minted here (the model writes the question); the target
    // francophone's roster name rides along via the persona hints.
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
            let form = person
                .aliases
                .iter()
                .find(|a| a.kind == AliasKind::DisplayName)
                .map(|a| a.form.clone())
                .unwrap_or_else(|| person.canonical.name.clone());
            (
                form,
                persona_hints.get(&person.id).cloned().unwrap_or_default(),
            )
        });
    let french_target = match french_speaker {
        Some((form, name)) if !name.is_empty() => Some((
            form,
            slot(
                &mut slots,
                "question",
                &format!(
                    "a question in French asking who {name} is, in the exact pattern \"Qui est {name} ? Donnez son nom et son organisation.\""
                ),
            ),
        )),
        _ => None,
    };
    world.queries = templated_queries(&world, french_target);
    world.coverage = crate::lint::coverage::derive_coverage(&world);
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
                min_span_months: 24,
                french_thread_min: 2,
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

// -- deterministic census solver (every email materializes exactly
//    once, so the filler counts solve by direct search over small
//    integers) --

const ORG_ADDRESS_CAP: usize = 4;

/// A second local part per org kind, used when one address would carry
/// more service mail than ORG_ADDRESS_CAP allows.
fn spill_local(kind: &str) -> &'static str {
    match kind {
        "bank" => "alerts",
        "newsletter" => "dispatch",
        "school" => "notices",
        "saas" => "bulletins",
        _ => "office",
    }
}

fn spread_purposes(
    purposes: &mut [(String, EmailClass, Flags, &'static str)],
    world: &World,
    roster_orgs: &[super::OrgHint],
    extra_addresses: &mut Vec<(String, String)>,
) {
    let org_of_address: HashMap<&str, (String, String, String)> = world
        .cast
        .organizations
        .iter()
        .flat_map(|org| {
            let kind = roster_orgs
                .iter()
                .find(|hint| hint.domain == org.domain)
                .map(|hint| hint.kind.clone())
                .unwrap_or_default();
            org.addresses.iter().map(move |a| {
                (
                    a.as_str(),
                    (org.id.clone(), org.domain.clone(), kind.clone()),
                )
            })
        })
        .collect();
    let mut load: HashMap<String, usize> = HashMap::new();
    let mut spills: usize = 0;
    for (address, _, _, _) in purposes.iter_mut() {
        let Some((org_id, domain, kind)) = org_of_address.get(address.as_str()).cloned() else {
            continue;
        };
        let count = load.entry(address.clone()).or_insert(0);
        *count += 1;
        if *count <= ORG_ADDRESS_CAP {
            continue;
        }
        spills += 1;
        let base = spill_local(&kind);
        let spill = if spills == 1 {
            format!("{base}@{domain}")
        } else {
            format!("{base}{spills}@{domain}")
        };
        let spill_count = load.entry(spill.clone()).or_insert(0);
        *spill_count += 1;
        if *spill_count == 1
            && !extra_addresses
                .iter()
                .any(|(id, a)| id == &org_id && a == &spill)
        {
            extra_addresses.push((org_id, spill.clone()));
        }
        *address = spill;
    }
}

/// Rosters without an org of the needed kind can leave an automated
/// class under its floor; deterministic top-up purposes close the gap
/// before the census solver runs.
fn top_up_class_floors(
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
    world: &World,
    roster_orgs: &[super::OrgHint],
    extra_addresses: &mut Vec<(String, String)>,
) {
    let floors = &world.meta.calibration.per_class_floor;
    let wanted: [(EmailClass, usize, &str, &str); 4] = [
        (
            EmailClass::Newsletter,
            floors.newsletter,
            "newsletter",
            "digest",
        ),
        (
            EmailClass::Transactional,
            floors.transactional,
            "saas",
            "receipt",
        ),
        (
            EmailClass::Notification,
            floors.notification,
            "school",
            "notice",
        ),
        (EmailClass::Automated, floors.automated, "bank", "confirm"),
    ];
    for (class, floor, org_kind, purpose) in wanted {
        let have = purposes.iter().filter(|(_, c, _, _)| *c == class).count();
        let deficit = floor.saturating_sub(have);
        if deficit == 0 {
            continue;
        }
        let org = roster_orgs
            .iter()
            .find(|o| o.kind == org_kind)
            .or_else(|| roster_orgs.first());
        let Some(org) = org else { continue };
        let org_id = world
            .cast
            .organizations
            .iter()
            .find(|o| o.domain == org.domain)
            .map(|o| o.id.clone());
        let Some(org_id) = org_id else { continue };
        let address = format!("{}@{}", spill_local(org_kind), org.domain);
        if !extra_addresses
            .iter()
            .any(|(id, a)| id == &org_id && a == &address)
        {
            extra_addresses.push((org_id, address.clone()));
        }
        for _ in 0..deficit {
            let flags = if class == EmailClass::Newsletter {
                Flags {
                    is_mailing_list: true,
                    ..Flags::default()
                }
            } else {
                Flags::default()
            };
            purposes.push((address.clone(), class, flags, purpose));
        }
    }
}

struct CensusBase {
    total: usize,
    automated: usize,
    personal: usize,
    calendar: usize,
    threads: usize,
    singleton_threads: usize,
    volumes: Vec<(String, u64)>,
}

impl CensusBase {
    fn of(emails: &[Email], threads: &[Thread]) -> Self {
        let mut volumes: HashMap<String, u64> = HashMap::new();
        let mut automated = 0usize;
        let mut personal = 0usize;
        let mut calendar = 0usize;
        for email in emails {
            *volumes.entry(email.sender.address.clone()).or_default() += 1;
            match email.class {
                EmailClass::Newsletter
                | EmailClass::Transactional
                | EmailClass::Notification
                | EmailClass::Automated => automated += 1,
                EmailClass::Personal => personal += 1,
                EmailClass::Calendar => calendar += 1,
            }
        }
        CensusBase {
            total: emails.len(),
            automated,
            personal,
            calendar,
            threads: threads.len(),
            singleton_threads: threads.iter().filter(|t| t.emails.len() == 1).count(),
            volumes: volumes.into_iter().collect(),
        }
    }
}

struct FillerSolution {
    total: usize,
    once_tier: usize,
    dual_tier: usize,
    chains: usize,
}

/// Collision pairs share a display name by design, so person ids are
/// keyed by (name, kind). Senders resolve through the kind they act as;
/// the roster-order fallback covers hints with a looser kind.
fn pid(
    person_ids: &HashMap<(String, String), String>,
    roster: &Roster,
    name: &str,
    kind: &str,
) -> Option<String> {
    if let Some(id) = person_ids.get(&(name.to_string(), kind.to_string())) {
        return Some(id.clone());
    }
    let fallback_kind = roster
        .people
        .iter()
        .find(|p| p.name == name)
        .map(|p| p.kind.clone())?;
    person_ids.get(&(name.to_string(), fallback_kind)).cloned()
}

/// Hands out `chains` 2-email chains to pool members, always the current
/// lowest-volume sender (ties: pool order), so added volume stays flat.
/// `load` is keyed by pool member id.
fn assign_chains(
    volumes: &mut HashMap<String, u64>,
    pool: &[String],
    chains: usize,
) -> Vec<String> {
    let mut assigned = Vec::new();
    for _ in 0..chains {
        let Some(pick) = pool
            .iter()
            .min_by_key(|id| volumes.get(*id).copied().unwrap_or(0))
            .cloned()
        else {
            break;
        };
        *volumes.entry(pick.clone()).or_insert(0) += 2;
        assigned.push(pick);
    }
    assigned
}

/// Projects the census after adding `once` one-off singleton senders,
/// `dual` two-singleton senders, and `chains` 2-email chains on pool
/// members. Mirrors the materializer exactly (chains via assign_chains,
/// every 9th filler singleton converting to calendar).
fn project_census(
    base: &CensusBase,
    chain_pool: &[(String, String)],
    once: usize,
    dual: usize,
    chains: usize,
) -> [f64; 4] {
    let base_load = |addr: &str| {
        base.volumes
            .iter()
            .find(|(a, _)| a == addr)
            .map(|(_, v)| *v)
            .unwrap_or(0)
    };
    let mut loads: HashMap<String, u64> = chain_pool
        .iter()
        .map(|(id, addr)| (id.clone(), base_load(addr)))
        .collect();
    let pool_ids: Vec<String> = chain_pool.iter().map(|(id, _)| id.clone()).collect();
    assign_chains(&mut loads, &pool_ids, chains);
    let mut volumes: HashMap<String, u64> = base.volumes.iter().cloned().collect();
    for (id, addr) in chain_pool {
        let delta = loads[id].saturating_sub(base_load(addr));
        if delta > 0 {
            *volumes.entry(addr.clone()).or_insert(0) += delta;
        }
    }
    let mut values: Vec<u64> = volumes.values().copied().collect();
    values.extend(std::iter::repeat_n(1u64, once));
    values.extend(std::iter::repeat_n(2u64, dual));
    values.sort_unstable_by(|a, b| b.cmp(a));
    let top10: u64 = values.iter().take(10).sum();
    let distinct = values.len();
    let once_senders = values.iter().filter(|v| **v == 1).count();
    let total = base.total + once + 2 * dual + 2 * chains;
    let singletons = base.singleton_threads + once + 2 * dual;
    let thread_total = base.threads + once + 2 * dual + chains;
    [
        base.automated as f64 / total as f64,
        top10 as f64 / total as f64,
        once_senders as f64 / distinct as f64,
        singletons as f64 / thread_total as f64,
    ]
}

fn range_violation(actual: f64, range: &crate::schema::Range) -> f64 {
    if actual < range.min {
        range.min - actual
    } else if actual > range.max {
        actual - range.max
    } else {
        0.0
    }
}

/// Direct search for filler counts satisfying every calibration range.
/// The space is tiny (total x chains x dual split), so exhaustive search
/// beats analytic solving and stays exact for any roster shape.
/// Returns the plan and its total calibration violation (0.0 when a
/// fully feasible point exists).
/// Feasibility needs the automated pool big enough that its share floor
/// permits the total the top-10 concentration demands: when the solver
/// cannot land, more service mail widens the viable range. Additions go
/// to FRESH addresses (never the current top-10) so the concentration
/// sum freezes while the pool grows.
fn top_up_automated(
    purposes: &mut Vec<(String, EmailClass, Flags, &'static str)>,
    count: usize,
    world: &World,
    roster_orgs: &[super::OrgHint],
    extra_addresses: &mut Vec<(String, String)>,
) {
    let mix: [(EmailClass, &str, &str, &str); 3] = [
        (EmailClass::Transactional, "saas", "receipt", "billing"),
        (EmailClass::Notification, "school", "notice", "updates"),
        (EmailClass::Newsletter, "newsletter", "issue", "dispatch"),
    ];
    let taken: std::collections::HashSet<String> = purposes
        .iter()
        .map(|(address, _, _, _)| address.clone())
        .chain(extra_addresses.iter().map(|(_, a)| a.clone()))
        .collect();
    let mut seq = 0usize;
    let mut issued = 0usize;
    while issued < count {
        let (class, org_kind, purpose, local) = mix[issued % mix.len()];
        let org = roster_orgs
            .iter()
            .find(|o| o.kind == org_kind)
            .or_else(|| roster_orgs.first());
        let Some(org) = org else { continue };
        let Some(org_id) = world
            .cast
            .organizations
            .iter()
            .find(|o| o.domain == org.domain)
            .map(|o| o.id.clone())
        else {
            continue;
        };
        seq += 1;
        let mut address = format!("{local}{seq}@{}", org.domain);
        while taken.contains(&address) {
            seq += 1;
            address = format!("{local}{seq}@{}", org.domain);
        }
        extra_addresses.push((org_id, address.clone()));
        let flags = if class == EmailClass::Newsletter {
            Flags {
                is_mailing_list: true,
                ..Flags::default()
            }
        } else {
            Flags::default()
        };
        // Pairs of emails per fresh address: under the spread cap and
        // below the top-10 cut for any realistic concentration.
        for _ in 0..2 {
            if issued >= count {
                break;
            }
            purposes.push((address.clone(), class, flags.clone(), purpose));
            issued += 1;
        }
    }
}

fn solve_filler(
    base: &CensusBase,
    chain_pool: &[(String, String)],
    target: usize,
    cal: &crate::schema::Calibration,
) -> (FillerSolution, f64) {
    let ranges = [
        cal.automated_share.clone(),
        cal.top10_sender_share.clone(),
        cal.senders_appearing_once.clone(),
        cal.singleton_thread_share.clone(),
    ];
    let lo = target.max(40).max(base.total);
    // The automated-share floor caps the range's top; when a lean roster
    // pulls that below the target the search must still run (an empty
    // range would silently fall back past the census).
    let hi = ((base.automated as f64 / cal.automated_share.min.max(0.01)) as usize)
        .max(base.total + 60)
        .max(lo);
    // Feasibility first, then closeness to range midpoints.
    let mut best: Option<(f64, f64, FillerSolution)> = None;
    for total in lo..=hi {
        for chains in 0..=8usize {
            let filler = total as i64 - base.total as i64 - 2 * chains as i64;
            if filler < 0 {
                continue;
            }
            for dual in 0..=(filler / 2) as usize {
                let once = filler as usize - 2 * dual;
                let shares = project_census(base, chain_pool, once, dual, chains);
                let violation: f64 = shares
                    .iter()
                    .zip(&ranges)
                    .map(|(actual, range)| range_violation(*actual, range))
                    .sum();
                // The materializer converts every 9th filler singleton
                // (counter % 9 == 4 over 1..=n); mirror that count
                // exactly, including the boundary bucket.
                let converted = (once + 2 * dual + 5) / 9;
                let personal_after = base.personal + once + 2 * dual + 2 * chains - converted;
                let calendar_after = base.calendar + converted;
                let floor_violation = (cal.per_class_floor.personal.saturating_sub(personal_after)
                    + cal.per_class_floor.calendar.saturating_sub(calendar_after))
                    as f64;
                let violation = violation + floor_violation;
                let score = shares
                    .iter()
                    .zip(&ranges)
                    .map(|(actual, range)| (actual - (range.min + range.max) / 2.0).abs())
                    .sum::<f64>()
                    + (total as f64 - target as f64).abs() * 0.001;
                if best
                    .as_ref()
                    .is_none_or(|(bv, bs, _)| (violation, score) < (*bv, *bs))
                {
                    best = Some((
                        violation,
                        score,
                        FillerSolution {
                            total,
                            once_tier: once,
                            dual_tier: dual,
                            chains,
                        },
                    ));
                }
            }
        }
    }
    // Structurally infeasible inputs land here; the counts must still
    // add up to the declared total or the trim backstop fights ghosts.
    match best {
        Some((violation, _, solution)) => (solution, violation),
        None => (
            FillerSolution {
                total: base.total + 40,
                once_tier: 20,
                dual_tier: 10,
                chains: 0,
            },
            f64::MAX,
        ),
    }
}

/// Synthesizes a one-off correspondent: canonical name and address are
/// fill slots (the model owns both), everything structural is minted.
fn mint_correspondent(
    world: &mut World,
    slots: &mut Vec<(String, String, String)>,
    domain: &str,
) -> String {
    let label = world.cast.people.len() + 1;
    let id = format!("P{label:02}");
    let name_token = slot(
        slots,
        "person_name",
        &format!("one-off correspondent {label} (a plausible name for the scenario's city)"),
    );
    let address_token = slot(
        slots,
        "address",
        &format!(
            "email local part for one-off correspondent {label}, derived from their name (lowercase, dots allowed)"
        ),
    );
    world.cast.people.push(Person {
        id: id.clone(),
        canonical: Canonical {
            name: name_token.clone(),
            organization: None,
            role: Some("oneoff".to_string()),
        },
        addresses: vec![format!("{address_token}@{domain}")],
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
    id
}

/// Canonical names are fill tokens; matching roster hints to synthesized
/// people goes through the display-name alias token containing the hint
/// name is impossible pre-fill, so kind-based matching is used instead.
fn slot(slots: &mut Vec<(String, String, String)>, kind: &str, context: &str) -> String {
    let key = format!("{kind}-{}", slots.len());
    slots.push((key.clone(), kind.to_string(), context.to_string()));
    format!("{{{{k:{key}}}}}")
}

/// Human-readable fill context per service purpose tag: the note is the
/// eval intent for the future email-content generator, so the model
/// needs to know what kind of email it is describing.
fn purpose_context(purpose: &str, class: &EmailClass) -> String {
    let what = match purpose {
        "esp" => "an e-statement receipt from the bank with a marketing footer",
        "receipt" => "an automated purchase or payment receipt",
        "notice" => "an account notification from an institution",
        "digest" => "a periodic newsletter digest",
        "dsn" => "a mailer-daemon delivery-failure bounce report",
        "invoice" => "a subscription invoice from a SaaS provider",
        "price" => "a pricing-change announcement",
        "confirm" => "a no-reply signup or delivery confirmation",
        "otp" => "a one-time passcode email",
        "issue" => "a regular newsletter issue",
        "invite" => "a calendar invite from an institution",
        "menu" => "a weekly menu notification from the school canteen",
        "ooo" => "an out-of-office autoreply sent by a person's mail client",
        "trio_receipt" => "the transactional leg of the same-sender trio (receipt)",
        "trio_notice" => "the notification leg of the same-sender trio (account notice)",
        "trio_digest" => "the newsletter leg of the same-sender trio (digest)",
        other => return format!("note for an automated email ({other})"),
    };
    format!("note for {what} (class {class:?}, sent to the studio owner)")
}

/// Minimum placeholder length per padded kind: the bare token would be
/// too short for the skeleton's own lint gate. Shared with the splice
/// stage so the padding is replaced together with the token.
pub(crate) fn padded_min(kind: &str) -> usize {
    match kind {
        "fact" => 25,
        "sample" => 130,
        _ => 0,
    }
}

/// Spam trio: invoice-zip phish (reply-to divergence + suspicious
/// archive), gift-card promo (reply-to divergence), domain-renewal
/// pressure. Spam is a flag; each class stays the real shape the spam
/// mimics. Senders are cast persons on lookalike domains so the tells
/// are manifest material, and the notes spell them out for the content
/// generator.
fn mint_spam_trio(
    world: &mut World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    owner_id: &str,
    slots: &mut Vec<(String, String, String)>,
) {
    let shapes: [(&str, [&str; 2], EmailClass, &str); 3] = [
        (
            "IT Service Desk",
            [
                "invoice.desk@freemail.example",
                "billing.questions@freemail.example",
            ],
            EmailClass::Transactional,
            "PHISHING: fake invoice urging payment before a deadline; the attachment is a zip archive named like an invoice; the reply-to address diverges from the sender address — that divergence is the tell; mirrored spam flag",
        ),
        (
            "Rewards Desk",
            [
                "promotions@winbig.example",
                "claims@winbig.example",
            ],
            EmailClass::Newsletter,
            "SPAM: gift-card promotion with urgency framing and a prize claim; the reply-to address diverges from the sender; newsletter-shaped, spam flag",
        ),
        (
            "Domain Registry Services",
            [
                "domains@registrar-press.example",
                "renewals@registrar-press.example",
            ],
            EmailClass::Notification,
            "SPAM: domain-renewal pressure notice with a 48-hour deadline for a domain the studio does not own; spoofed registrar branding, spam flag",
        ),
    ];
    for (index, (display, addresses, class, note)) in shapes.iter().enumerate() {
        let id = format!("P{:02}", world.cast.people.len() + 1);
        world.cast.people.push(Person {
            id: id.clone(),
            canonical: Canonical {
                name: display.to_string(),
                organization: None,
                role: Some("oneoff".to_string()),
            },
            addresses: addresses.iter().map(|a| a.to_string()).collect(),
            aliases: vec![Alias {
                form: display.to_string(),
                kind: AliasKind::DisplayName,
                emails: Vec::new(),
            }],
            persona: None,
            collision_group: None,
            trap: false,
            appears_in: Vec::new(),
        });
        let thread_id = format!("T{:03}", threads.len() + 1);
        let email_id = format!("E{:03}", emails.len() + 1);
        let attachments = if index == 0 {
            vec![Attachment {
                filename: format!("invoice_{:05}.zip", 48291 + index),
                mime: "application/zip".to_string(),
                size_kb: 118,
                suspicious: true,
            }]
        } else {
            Vec::new()
        };
        let reply_to = if index < 2 {
            Some(Participant {
                person: Some(id.clone()),
                organization: None,
                alias: display.to_string(),
                address: addresses[1].to_string(),
            })
        } else {
            None
        };
        emails.push(Email {
            id: email_id.clone(),
            thread: thread_id.clone(),
            date: chrono::DateTime::from_naive_utc_and_offset(
                mint.next_service(addresses[0]),
                chrono::Utc,
            ),
            class: *class,
            flags: Flags {
                spam: true,
                ..Flags::default()
            },
            sender: Participant {
                person: Some(id),
                organization: None,
                alias: display.to_string(),
                address: addresses[0].to_string(),
            },
            to: vec![participant(world, owner_id, "canonical")],
            language: Language::En,
            style_slot: default_slot(),
            event_refs: Vec::new(),
            value_refs: Vec::new(),
            mentions: Vec::new(),
            cc: Vec::new(),
            reply_to,
            attachments,
            method: None,
            otp: None,
            notes: Some(slot(slots, "note", &format!("note for {note}"))),
        });
        threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![email_id],
            structure: None,
        });
    }
}

/// GitHub-style per-event notifications: the org sends from its
/// notifications@ address and the cc address carries the subscription
/// reason in its local part (mention@, review@, ...). Senders spread
/// across the saas orgs under the per-address cap.
fn mint_reason_cc_notifications(
    world: &mut World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    owner_id: &str,
    slots: &mut Vec<(String, String, String)>,
    roster_orgs: &[super::OrgHint],
) {
    const REASONS: [&str; 5] = ["mention", "review", "assign", "ci_activity", "push"];
    let saas_domains: Vec<String> = roster_orgs
        .iter()
        .filter(|o| o.kind == "saas")
        .map(|o| o.domain.clone())
        .collect();
    let automated = |email: &Email| {
        matches!(
            email.class,
            EmailClass::Newsletter
                | EmailClass::Transactional
                | EmailClass::Notification
                | EmailClass::Automated
        )
    };
    for reason in REASONS {
        let mut best: Option<(String, String, usize)> = None;
        for org in world.cast.organizations.iter() {
            if !saas_domains.contains(&org.domain) {
                continue;
            }
            let notifications = org
                .addresses
                .iter()
                .find(|a| a.starts_with("notifications@"))
                .or_else(|| org.addresses.first())
                .cloned()
                .unwrap_or_default();
            if notifications.is_empty() {
                continue;
            }
            let load = emails
                .iter()
                .filter(|e| e.sender.address == notifications && automated(e))
                .count();
            if load >= ORG_ADDRESS_CAP {
                continue;
            }
            if best.as_ref().is_none_or(|(_, _, seen)| load < *seen) {
                best = Some((org.id.clone(), notifications, load));
            }
        }
        let Some((org_id, notifications, _)) = best else {
            continue;
        };
        let domain = world
            .cast
            .organizations
            .iter()
            .find(|o| o.id == org_id)
            .map(|o| o.domain.clone())
            .unwrap_or_default();
        let reason_address = format!("{reason}@noreply.{domain}");
        if let Some(org) = world.cast.organizations.iter_mut().find(|o| o.id == org_id) {
            if !org.addresses.contains(&reason_address) {
                org.addresses.push(reason_address.clone());
            }
        }
        let thread_id = format!("T{:03}", threads.len() + 1);
        let email_id = format!("E{:03}", emails.len() + 1);
        emails.push(Email {
            id: email_id.clone(),
            thread: thread_id.clone(),
            date: chrono::DateTime::from_naive_utc_and_offset(
                mint.next_service(&notifications),
                chrono::Utc,
            ),
            class: EmailClass::Notification,
            flags: Flags::default(),
            sender: org_participant(world, &org_id, &notifications),
            to: vec![participant(world, owner_id, "canonical")],
            language: Language::En,
            style_slot: default_slot(),
            event_refs: Vec::new(),
            value_refs: Vec::new(),
            mentions: Vec::new(),
            cc: vec![org_participant(world, &org_id, &reason_address)],
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
            notes: Some(slot(
                slots,
                "note",
                &format!(
                    "note for a per-event notification from the project tool: a {reason}-reason notification; the cc address encodes the subscription reason and the subject uses the [repo] title pattern (class Notification, sent to the studio owner)"
                ),
            )),
        });
        threads.push(Thread {
            id: thread_id,
            kind: ThreadKind::Singleton,
            subject_pinned: None,
            collides_with: None,
            emails: vec![email_id],
            structure: None,
        });
    }
}

/// Appends eval guidance to an email's fill-note slot without touching
/// the minted token itself.
fn extend_note_context(
    slots: &mut [(String, String, String)],
    notes: &Option<String>,
    extra: &str,
) {
    let Some(token) = notes.as_deref() else {
        return;
    };
    let Some(key) = token
        .strip_prefix("{{k:")
        .and_then(|rest| rest.strip_suffix("}}"))
    else {
        return;
    };
    if let Some((_, _, context)) = slots.iter_mut().find(|(k, _, _)| k == key) {
        context.push_str("; ");
        context.push_str(extra);
    }
}

/// Crosslinks: the spine matter's opening thread and the last matter's
/// opening thread each donate one email to the other matter, so at
/// least two emails inform two matters (many-to-many ground truth).
fn crosslink_matters(
    threads: &[Thread],
    matters: &mut [Matter],
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
) {
    if matters.len() < 2 {
        return;
    }
    let first_thread = |matter: &Matter| -> Option<&Thread> {
        matter
            .threads
            .iter()
            .find_map(|tid| threads.iter().find(|t| &t.id == tid))
            .filter(|t| !t.emails.is_empty())
    };
    let Some(spine) = first_thread(&matters[0]) else {
        return;
    };
    let Some(ops) = first_thread(&matters[matters.len() - 1]) else {
        return;
    };
    let pivot_a = spine.emails.last().unwrap().clone();
    let pivot_b = ops.emails.first().unwrap().clone();
    if pivot_a == pivot_b {
        return;
    }
    let ops_name = matters[matters.len() - 1].name.clone();
    let spine_name = matters[0].name.clone();
    matters[matters.len() - 1].emails.push(MatterEmail {
        email: pivot_a.clone(),
        primary: false,
    });
    matters[0].emails.push(MatterEmail {
        email: pivot_b.clone(),
        primary: false,
    });
    for (email_id, other) in [(pivot_a, ops_name), (pivot_b, spine_name)] {
        if let Some(email) = emails.iter_mut().find(|e| e.id == email_id) {
            let notes = email.notes.clone();
            extend_note_context(
                slots,
                &notes,
                &format!("this email informs two matters: it also moves {other} forward"),
            );
        }
    }
}

const POSITIVE_MENTION_FLOOR: usize = 25;

#[derive(Clone)]
struct MentionCandidate {
    id: String,
    note: String,
}

fn person_mention_cands(
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    kind: &str,
    note: fn(&str) -> String,
) -> Vec<MentionCandidate> {
    roster
        .people
        .iter()
        .filter(|p| p.kind == kind && !p.trap)
        .filter_map(|p| {
            pid(person_ids, roster, &p.name, kind).map(|id| MentionCandidate {
                id,
                note: note(&p.name),
            })
        })
        .collect()
}

/// True-positive entity mentions: client contacts, client and vendor
/// organizations, colleagues, and vendors discussed in human mail.
/// Categories interleave so consecutive mentions differ in kind; each
/// category carries its own fill-note phrasing.
fn assign_positive_mentions(
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    org_ids: &HashMap<String, String>,
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
) {
    let owner = &roster.inbox_owner;
    let client_persons = person_mention_cands(roster, person_ids, "client", |name| {
        format!("names {name} (a client contact) in passing")
    });
    // Colleagues exclude the inbox owner (their own mail always
    // involves them).
    let colleague_ids: HashSet<String> = roster
        .people
        .iter()
        .filter(|p| p.kind == "studio" && p.name != *owner && !p.trap)
        .filter_map(|p| pid(person_ids, roster, &p.name, "studio"))
        .collect();
    let colleagues: Vec<MentionCandidate> =
        person_mention_cands(roster, person_ids, "studio", |name| {
            format!("mentions {name} (a studio colleague) by name")
        })
        .into_iter()
        .filter(|candidate| colleague_ids.contains(&candidate.id))
        .collect();
    let vendor_persons = person_mention_cands(roster, person_ids, "vendor", |name| {
        format!("references {name} (a vendor contact)")
    });
    let org_cands = |kind: &str, note: fn(&str) -> String| -> Vec<MentionCandidate> {
        roster
            .organizations
            .iter()
            .filter(|o| o.kind == kind)
            .filter_map(|o| {
                org_ids.get(&o.name).map(|id| MentionCandidate {
                    id: id.clone(),
                    note: note(&o.name),
                })
            })
            .collect()
    };
    let client_orgs = org_cands("client", |name| {
        format!("discusses {name} (a client organization)")
    });
    let vendor_orgs = org_cands("vendor", |name| format!("brings up {name} (a vendor)"));
    // Colleagues exclude the inbox owner (their own mail always
    // involves them).
    let colleague_ids: HashSet<String> = roster
        .people
        .iter()
        .filter(|p| p.kind == "studio" && p.name != *owner && !p.trap)
        .filter_map(|p| pid(person_ids, roster, &p.name, "studio"))
        .collect();
    let colleagues: Vec<MentionCandidate> = colleagues
        .into_iter()
        .filter(|c| colleague_ids.contains(&c.id))
        .collect();
    let buckets = [
        client_persons,
        client_orgs,
        colleagues,
        vendor_persons,
        vendor_orgs,
    ];
    let total: usize = buckets.iter().map(Vec::len).sum();
    if total == 0 {
        return;
    }
    let mut candidates = Vec::with_capacity(total);
    let max_len = buckets.iter().map(Vec::len).max().unwrap_or(0);
    for index in 0..max_len {
        for bucket in &buckets {
            if let Some(candidate) = bucket.get(index) {
                candidates.push(candidate.clone());
            }
        }
    }
    let involved = |email: &Email, id: &str| {
        let person_hit = email.sender.person.as_deref() == Some(id)
            || email.to.iter().any(|p| p.person.as_deref() == Some(id))
            || email.cc.iter().any(|p| p.person.as_deref() == Some(id));
        let org_hit = email.sender.organization.as_deref() == Some(id)
            || email
                .to
                .iter()
                .any(|p| p.organization.as_deref() == Some(id))
            || email
                .cc
                .iter()
                .any(|p| p.organization.as_deref() == Some(id));
        person_hit || org_hit
    };
    let eligible: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            matches!(e.class, EmailClass::Personal | EmailClass::Calendar)
                && e.sender.person.is_some()
                && e.mentions.is_empty()
        })
        .map(|(index, _)| index)
        .collect();
    let mut assigned = 0usize;
    let mut cursor = 0usize;
    for (position, &index) in eligible.iter().enumerate() {
        if position % 3 == 2 && assigned >= POSITIVE_MENTION_FLOOR {
            continue;
        }
        let pick = (0..candidates.len())
            .map(|offset| (cursor + offset) % candidates.len())
            .find(|&ci| !involved(&emails[index], &candidates[ci].id));
        let Some(pick) = pick else { continue };
        cursor = (pick + 1) % candidates.len();
        let candidate = candidates[pick].clone();
        let email = &mut emails[index];
        if !email.mentions.contains(&candidate.id) {
            email.mentions.push(candidate.id.clone());
            let notes = email.notes.clone();
            extend_note_context(slots, &notes, &format!("the prose also {}", candidate.note));
            assigned += 1;
        }
    }
}

struct AliasPin {
    person: String,
    kind: AliasKind,
    form: String,
    index: usize,
}

/// Pins the owner's canonical and initials forms plus the client core's
/// canonical forms to specific emails. An initials pin rewrites the
/// participant's surface alias on that email so the pin holds verbatim.
fn pin_core_aliases(
    world: &mut World,
    emails: &mut [Email],
    slots: &mut [(String, String, String)],
    owner_id: &str,
) {
    let participation = |person_id: &str| -> Vec<usize> {
        emails
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.sender.person.as_deref() == Some(person_id)
                    || e.to.iter().any(|p| p.person.as_deref() == Some(person_id))
            })
            .map(|(index, _)| index)
            .collect()
    };
    let initials_of = |people: &[Person], id: &str| -> Option<String> {
        people
            .iter()
            .find(|p| p.id == id)?
            .aliases
            .iter()
            .find(|a| a.kind == AliasKind::Initials)
            .map(|a| a.form.clone())
    };
    let mut pins: Vec<AliasPin> = Vec::new();
    let owner_mails = participation(owner_id);
    if let Some(&first) = owner_mails.first() {
        pins.push(AliasPin {
            person: owner_id.to_string(),
            kind: AliasKind::DisplayName,
            form: world
                .cast
                .people
                .iter()
                .find(|p| p.id == owner_id)
                .and_then(|p| p.aliases.first())
                .map(|a| a.form.clone())
                .unwrap_or_default(),
            index: first,
        });
        let initials_email = owner_mails
            .iter()
            .copied()
            .find(|&i| i != first && emails[i].sender.person.as_deref() == Some(owner_id))
            .or_else(|| owner_mails.iter().copied().find(|&i| i != first));
        if let (Some(index), Some(form)) =
            (initials_email, initials_of(&world.cast.people, owner_id))
        {
            pins.push(AliasPin {
                person: owner_id.to_string(),
                kind: AliasKind::Initials,
                form,
                index,
            });
        }
    }
    let clients: Vec<String> = world
        .cast
        .people
        .iter()
        .filter(|p| !p.trap && p.canonical.role.as_deref() == Some("client"))
        .map(|p| p.id.clone())
        .collect();
    for client in clients.iter().take(3) {
        let mails = participation(client);
        let Some(&first) = mails.first() else {
            continue;
        };
        pins.push(AliasPin {
            person: client.clone(),
            kind: AliasKind::DisplayName,
            form: world
                .cast
                .people
                .iter()
                .find(|p| &p.id == client)
                .and_then(|p| p.aliases.first())
                .map(|a| a.form.clone())
                .unwrap_or_default(),
            index: first,
        });
        if let (Some(&second), Some(form)) = (mails.get(1), initials_of(&world.cast.people, client))
        {
            pins.push(AliasPin {
                person: client.clone(),
                kind: AliasKind::Initials,
                form,
                index: second,
            });
        }
    }
    for pin in pins {
        let email_id = emails[pin.index].id.clone();
        if pin.kind == AliasKind::Initials {
            let rewritten = {
                let email = &mut emails[pin.index];
                let target = if email.sender.person.as_deref() == Some(&pin.person) {
                    Some(&mut email.sender)
                } else {
                    email
                        .to
                        .iter_mut()
                        .find(|p| p.person.as_deref() == Some(&pin.person))
                };
                match target {
                    Some(participant) if participant.alias != pin.form => {
                        participant.alias = pin.form.clone();
                        true
                    }
                    Some(_) => true,
                    None => false,
                }
            };
            if !rewritten {
                continue;
            }
            let notes = emails[pin.index].notes.clone();
            extend_note_context(
                slots,
                &notes,
                "this email addresses the participant by their initials alias form",
            );
        }
        if let Some(person) = world.cast.people.iter_mut().find(|p| p.id == pin.person) {
            if let Some(alias) = person.aliases.iter_mut().find(|a| a.kind == pin.kind) {
                if !alias.emails.contains(&email_id) {
                    alias.emails.push(email_id);
                }
            }
        }
    }
}

/// Calendar mail gets its iCalendar method (every 5th is a
/// cancellation, forced to at least one) and OTP mail gets its code
/// shape; both append the render contract to the fill note.
/// Secondary alias taxonomy: a nickname for the inbox owner, a typo
/// near-miss for a client, a formal title for a professional. Each form
/// is a fill slot, registered as a new alias, and pinned to an email
/// whose participant surface rewrites to it (the pin-holds-verbatim
/// contract).
fn emit_secondary_alias_forms(
    world: &mut World,
    emails: &mut [Email],
    slots: &mut Vec<(String, String, String)>,
    roster: &Roster,
    person_ids: &HashMap<(String, String), String>,
    owner_id: &str,
) {
    let try_pin = |world: &mut World,
                   emails: &mut [Email],
                   slots: &mut Vec<(String, String, String)>,
                   person_id: &str,
                   kind: AliasKind,
                   kind_name: &str,
                   context: String|
     -> bool {
        let Some(person) = world.cast.people.iter().find(|p| p.id == person_id) else {
            return false;
        };
        if person.collision_group.is_some() || person.trap {
            return false;
        }
        let already_pinned: HashSet<&String> = person
            .aliases
            .iter()
            .flat_map(|a| a.emails.iter())
            .collect();
        let Some(index) = emails
            .iter()
            .enumerate()
            .find(|(_, e)| {
                !already_pinned.contains(&e.id)
                    && (e.sender.person.as_deref() == Some(person_id)
                        || e.to.iter().any(|p| p.person.as_deref() == Some(person_id)))
            })
            .map(|(index, _)| index)
        else {
            return false;
        };
        let form = slot(slots, kind_name, &context);
        {
            let email = &mut emails[index];
            let target = if email.sender.person.as_deref() == Some(person_id) {
                Some(&mut email.sender)
            } else {
                email
                    .to
                    .iter_mut()
                    .find(|p| p.person.as_deref() == Some(person_id))
            };
            if let Some(participant) = target {
                participant.alias = form.clone();
            }
        }
        let email_id = emails[index].id.clone();
        let notes = emails[index].notes.clone();
        extend_note_context(
            slots,
            &notes,
            &format!("this email addresses the participant by their {kind_name} alias form"),
        );
        if let Some(person) = world.cast.people.iter_mut().find(|p| p.id == person_id) {
            person.aliases.push(Alias {
                form,
                kind,
                emails: vec![email_id],
            });
        }
        true
    };

    // Nickname: the inbox owner, in a colleague's mail.
    try_pin(
        world,
        emails,
        slots,
        owner_id,
        AliasKind::Nickname,
        "nickname",
        format!(
            "a short one-word nickname colleagues use for {} (derived from their first name, not their real name, not their initials)",
            roster.inbox_owner
        ),
    );
    // Typo near-miss: the first client it fits.
    for client in roster
        .people
        .iter()
        .filter(|p| p.kind == "client" && !p.trap)
    {
        let Some(id) = pid(person_ids, roster, &client.name, "client") else {
            continue;
        };
        if try_pin(
            world,
            emails,
            slots,
            &id,
            AliasKind::Typo,
            "typo",
            format!(
                "a near-miss misspelling of {} — change, drop, or swap exactly one letter, keeping the name recognizable",
                client.name
            ),
        ) {
            break;
        }
    }
    // Formal title: a professional — vendors first, then the wider
    // client bench.
    let mut professionals: Vec<&super::PersonHint> = roster
        .people
        .iter()
        .filter(|p| p.kind == "vendor" && !p.trap)
        .collect();
    professionals.extend(
        roster
            .people
            .iter()
            .filter(|p| p.kind == "client" && !p.trap)
            .skip(1),
    );
    for professional in professionals {
        let Some(id) = pid(person_ids, roster, &professional.name, &professional.kind) else {
            continue;
        };
        if try_pin(
            world,
            emails,
            slots,
            &id,
            AliasKind::Formal,
            "formal",
            format!(
                "the formal titled form of {} for official correspondence: their exact name prefixed with one professional title such as \"Me \", \"Dr \", or \"Mme \"",
                professional.name
            ),
        ) {
            break;
        }
    }
}

fn enrich_calendar_and_otp(emails: &mut [Email], slots: &mut [(String, String, String)]) {
    let mut calendar_seen = 0usize;
    let mut otp_seen = 0usize;
    for email in emails.iter_mut() {
        if email.class == EmailClass::Calendar {
            calendar_seen += 1;
            let method = if calendar_seen % 5 == 3 {
                CalendarMethod::Cancel
            } else {
                CalendarMethod::Request
            };
            if method == CalendarMethod::Cancel {
                let notes = email.notes.clone();
                extend_note_context(
                    slots,
                    &notes,
                    "this invitation was later cancelled (calendar METHOD: CANCEL)",
                );
            }
            email.method = Some(method);
        }
        if email.flags.is_otp {
            otp_seen += 1;
            let shape = if otp_seen.is_multiple_of(2) {
                OtpShape {
                    format: OtpFormat::Alnum8,
                    placement: OtpPlacement::Body,
                }
            } else {
                OtpShape {
                    format: OtpFormat::Digits6,
                    placement: OtpPlacement::Subject,
                }
            };
            let notes = email.notes.clone();
            let guidance = match (&shape.format, &shape.placement) {
                (OtpFormat::Digits6, OtpPlacement::Subject) => {
                    "the passcode is a 6-digit numeric code that ALSO appears in the subject line"
                }
                (OtpFormat::Digits6, OtpPlacement::Body) => {
                    "the passcode is a 6-digit numeric code shown only in the body"
                }
                (OtpFormat::Alnum8, OtpPlacement::Subject) => {
                    "the passcode is an 8-character alphanumeric code that ALSO appears in the subject line"
                }
                (OtpFormat::Alnum8, OtpPlacement::Body) => {
                    "the passcode is an 8-character alphanumeric code shown only in the body"
                }
            };
            extend_note_context(slots, &notes, guidance);
            email.otp = Some(shape);
        }
    }
    if calendar_seen > 0
        && !emails
            .iter()
            .any(|e| e.method == Some(CalendarMethod::Cancel))
    {
        if let Some(email) = emails
            .iter_mut()
            .rev()
            .find(|e| e.class == EmailClass::Calendar)
        {
            email.method = Some(CalendarMethod::Cancel);
        }
    }
}

/// Content-bearing attachments over the final set: transactional
/// receipts carry a PDF, DSN bounces wrap the returned original.
fn attach_receipts_and_bounces(emails: &mut [Email]) {
    for email in emails.iter_mut() {
        let seed = hash_seed(&email.id);
        match email.class {
            EmailClass::Transactional if seed.is_multiple_of(2) => {
                let month = email.date.format("%Y-%m");
                email.attachments.push(Attachment {
                    filename: format!("receipt-{month}.pdf"),
                    mime: "application/pdf".to_string(),
                    size_kb: 40 + (seed % 180) as u32,
                    suspicious: false,
                });
            }
            EmailClass::Automated if email.sender.address.starts_with("mailer-daemon") => {
                email.attachments.push(Attachment {
                    filename: "undelivered-message.eml".to_string(),
                    mime: "message/rfc822".to_string(),
                    size_kb: 3 + (seed % 6) as u32,
                    suspicious: false,
                });
            }
            _ => {}
        }
    }
}

fn padded_token(slots: &mut Vec<(String, String, String)>, kind: &str, context: &str) -> String {
    let key = format!("{kind}-{}", slots.len());
    slots.push((key.clone(), kind.to_string(), context.to_string()));
    let token = format!("{{{{k:{key}}}}}");
    let padding = padded_min(kind).saturating_sub(token.chars().count());
    format!("{token}{}", "-".repeat(padding))
}

fn hash_seed(text: &str) -> u64 {
    text.bytes().fold(1469598103934665603u64, |h, b| {
        (h ^ b as u64).wrapping_mul(1099511628211)
    })
}

fn slug(text: &str) -> String {
    // Diacritics fold to ASCII before separation ("Amélie" -> amelie, not
    // am-lie) and any punctuation run separates words ("Dr. Anna" ->
    // dr-anna), so downstream address derivation cannot mint double dots.
    let folded: String = text
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'ç' => 'c',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ÿ' => 'y',
            'À' | 'Â' | 'Ä' => 'A',
            'Ç' => 'C',
            'É' | 'È' | 'Ê' | 'Ë' => 'E',
            'Î' | 'Ï' => 'I',
            'Ô' | 'Ö' => 'O',
            'Ù' | 'Û' | 'Ü' => 'U',
            'Ÿ' => 'Y',
            other => other,
        })
        .collect();
    folded
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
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
    // One-off correspondents write from personal mailboxes, not the
    // studio domain, so they cannot be mistaken for staff.
    if person.kind == "oneoff" {
        return format!("{slug_name}@freemail.example");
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

/// The reference pair's calibration is the floor this generator holds
/// itself to: a 24-month span and at least two French threads.
const MIN_SPAN_MONTHS: u32 = 24;

fn span_from_events(roster: &Roster) -> (chrono::NaiveDate, chrono::NaiveDate) {
    // Roster events arrive in no guaranteed order; the span needs the
    // calendar extremes, not the list's first/last entries.
    let mut months: Vec<chrono::NaiveDate> = roster
        .events
        .iter()
        .filter_map(|e| parse_month_start(&e.month))
        .collect();
    months.sort();
    let first = months
        .first()
        .copied()
        .unwrap_or_else(|| chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap());
    let last = months.last().copied().unwrap_or(first);
    // Saturate at the date range instead of panicking: roster months
    // outside the window are rejected by validation, but synthesis must
    // stay panic-free even when called directly with a hostile roster.
    let end = last
        .checked_add_months(chrono::Months::new(4))
        .unwrap_or(chrono::NaiveDate::MAX);
    // Start backs up past the first event when the events themselves
    // span less than the calibrated minimum (one extra day because the
    // lint measures months in 30.44-day units).
    let floored_start = end
        .checked_sub_months(chrono::Months::new(MIN_SPAN_MONTHS))
        .and_then(|day| day.pred_opt())
        .unwrap_or_else(|| first.pred_opt().unwrap_or(first));
    let start = first.pred_opt().unwrap_or(first).min(floored_start);
    (start, end)
}

fn parse_month_start(month: &str) -> Option<chrono::NaiveDate> {
    let (y, m) = month.split_once('-')?;
    chrono::NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, 1)
}

/// Event months stay inside a plausible calendar window so date
/// arithmetic never runs at the edge of the representable range.
pub(super) fn event_month_in_window(month: &str) -> bool {
    let Some((year, month_num)) = month.split_once('-') else {
        return false;
    };
    match (year.parse::<i32>(), month_num.parse::<u32>()) {
        (Ok(year), Ok(month_num)) => (2000..=2100).contains(&year) && (1..=12).contains(&month_num),
        _ => false,
    }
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

fn templated_queries(world: &World, french_target: Option<(String, String)>) -> Vec<Query> {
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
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
            TieBreak {
                rule: TieBreakRule::None,
                entity: None,
            },
            Some(shape(&[("name", "string"), ("organization", "string")])),
            false,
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
    let greetings: Vec<(String, f64)> = world
        .style
        .greeting_families
        .iter()
        .filter(|g| **g != "bonjour")
        .map(|g| (g.clone(), 1.0))
        .collect();
    let signoffs: Vec<(String, f64)> = world
        .style
        .signoff_families
        .iter()
        .filter(|s| **s != "merci" && **s != "bien_a_vous")
        .map(|s| (s.clone(), 1.0))
        .collect();
    let personal: Vec<usize> = emails
        .iter()
        .enumerate()
        .filter(|(_, e)| e.class == EmailClass::Personal)
        .map(|(i, _)| i)
        .collect();
    let lengths = crate::census::exact_allocation(&buckets, personal.len());
    let forms = crate::census::exact_allocation(&formalities, personal.len());
    let greet_alloc = crate::census::exact_allocation(&greetings, personal.len());
    let sign_alloc = crate::census::exact_allocation(&signoffs, personal.len());
    for (slot_index, email_index) in personal.iter().enumerate() {
        let email = &mut emails[*email_index];
        if let Some(&(lo, hi)) = lengths.get(slot_index) {
            // u64 before the midpoint divide: bucket edges parse from
            // YAML strings, so extreme values must not wrap u32.
            let mid = ((u64::from(lo) + u64::from(hi)) / 2) as u32;
            email.style_slot.length_words = (mid.saturating_sub(5), mid.saturating_add(5));
        }
        if let Some(form) = forms.get(slot_index).cloned() {
            email.style_slot.formality = form;
        }
        // French mail takes the French families; the rest split over
        // the remaining greeting/signoff families so the corpus never
        // hardens into one voice.
        if email.language == Language::Fr {
            email.style_slot.greeting_family = "bonjour".to_string();
            email.style_slot.signoff_family = if slot_index % 2 == 0 {
                "merci".to_string()
            } else {
                "bien_a_vous".to_string()
            };
        } else {
            if let Some(greet) = greet_alloc.get(slot_index).cloned() {
                email.style_slot.greeting_family = greet;
            }
            if let Some(sign) = sign_alloc.get(slot_index).cloned() {
                email.style_slot.signoff_family = sign;
            }
        }
    }
}
