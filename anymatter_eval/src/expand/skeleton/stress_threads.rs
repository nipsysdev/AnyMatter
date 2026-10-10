use super::super::{PersonHint, Roster};
use super::cast::{mint_correspondent, pid};
use super::filler::{assign_chains, slot, CensusBase, FillerSolution};
use super::{base_email, participant, DateMint};
use crate::schema::*;
use std::collections::{HashMap, HashSet};

/// The matter a minted exchange speaks about: positional matter linkage
/// assigns thread i to matter i/4 while those windows last, and chains
/// minted past the windows rotate over the roster matters so every
/// fill note still names a concrete project. Notes lead with content —
/// an annotation opener ("email in a French-language thread") ships as
/// prose the moment the fill model mirrors it.
/// The work an exchange pair refers to: the matter's name on
/// even-numbered threads, its distinctive substance on odd ones. The
/// alternation is what lets the evidence dial land varied forms on the
/// matter these threads inform — a reply never names the work at all
/// (it anchors through its thread), and half the openings carry the
/// name while the rest describe the substance.
fn exchange_topic(world: &World, thread_index: usize) -> String {
    let Some(matter) = world
        .matters
        .get(thread_index / 4)
        .or_else(|| world.matters.get(thread_index % world.matters.len().max(1)))
    else {
        return "the studio's ongoing work".to_string();
    };
    if thread_index.is_multiple_of(2) {
        matter.name.clone()
    } else {
        format!(
            "the {} work",
            super::vocabulary::distinctive_phrase(&matter.summary)
        )
    }
}

fn exchange_note(opening: bool, topic: &str) -> String {
    if opening {
        format!(
            "note for the opening message of a two-email exchange: the writer \
             brings a question about {topic} to the studio and asks for a \
             concrete answer; write the note in French"
        )
    } else {
        "note for the reply in the same exchange: the studio answers the \
         question from the opening note and settles the next step; write \
         the note in French"
            .to_string()
    }
}

/// French-share targets: the pre-solver estimate aims 9% of the roster's
/// floor total; the post-solver completion closes against the final
/// census at 8.5% (the acceptance floor is 8%).
const FRENCH_SHARE_ESTIMATE: f64 = 0.09;
const FRENCH_SHARE_COMPLETE: f64 = 0.085;
/// Backstop trip lines, a hair inside the calibration limits so the
/// loops stop before the lint could fail.
const TOP10_BACKSTOP: f64 = 0.335;
const SINGLETON_BACKSTOP: f64 = 0.955;

/// The deadline chain: a 4-email exchange whose value table dates are
/// minted by code from the thread's own email dates, never by the model.
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_chain_thread(
    world: &World,
    owner_id: &str,
    primary_client_id: &str,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    value_tables: &mut Vec<ValueTable>,
) {
    // The value table's key must read as the word the thread's own
    // mail vocabulary carries: the note describes a deadline chase, so
    // the key is "deadline" — a roster-authored token like
    // "wire_cutoff" would leak into the questions that quote the key
    // while naming a term no reader encounters in the mail.
    let chain_value_key = "deadline".to_string();
    let thread_id = "T001";
    let mut ids = Vec::new();
    let mut dates: Vec<chrono::NaiveDate> = Vec::new();
    for i in 0..4 {
        let id = format!("E{:03}", emails.len() + 1);
        // The pair alternates sender and recipient so the thread is
        // always a real exchange, never self-addressed.
        let (sender, to) = if i % 2 == 0 {
            (owner_id.to_string(), primary_client_id.to_string())
        } else {
            (primary_client_id.to_string(), owner_id.to_string())
        };
        let date = mint.next_in_matter(i).date();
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
            value_refs: value_ref,
            ..base_email(
                &id,
                thread_id,
                date.and_hms_opt(0, 0, 0)
                    .map(|t| chrono::DateTime::from_naive_utc_and_offset(t, chrono::Utc))
                    .unwrap_or_default(),
                EmailClass::Personal,
                participant(world, &sender),
                vec![participant(world, &to)],
                Some(slot(
                    slots,
                    "note",
                    "note for one email of a deadline chase: the delivery date for the work \
                     under discussion moves as the exchange progresses and each side reacts \
                     to the shift",
                )),
            )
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
                value: TypedValue::Date {
                    date: dates[*position],
                },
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

/// The review fork: replies cycle the staff so a solo studio still
/// yields a real fork (two separate replies to the same parent).
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_fork_thread(
    world: &World,
    owner_id: &str,
    staff: &[(String, String)],
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
) {
    let thread_id = format!("T{:03}", threads.len() + 1);
    let mut ids = Vec::new();
    for i in 0..3 {
        let id = format!("E{:03}", emails.len() + 1);
        // Replies cycle the staff so a solo studio still yields a
        // real fork (two separate replies to the same parent).
        let (sender, to): (String, String) = if i == 0 {
            (owner_id.to_string(), staff[0].0.clone())
        } else {
            (staff[(i - 1) % staff.len()].0.clone(), owner_id.to_string())
        };
        emails.push(base_email(
            &id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(mint.next_in_matter(10 + i), chrono::Utc),
            EmailClass::Personal,
            participant(world, &sender),
            vec![participant(world, &to)],
            Some(slot(
                slots,
                "note",
                "note for one reply in a design review: two separate answers react to \
                     the same first message with different feedback",
            )),
        ));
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

/// The broken thread: a reply that omits References (the threading
/// ground truth the extractor must recover from the body quote).
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_broken_thread(
    world: &World,
    owner_id: &str,
    primary_client_id: &str,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
) {
    let thread_id = format!("T{:03}", threads.len() + 1);
    let mut ids = Vec::new();
    for i in 0..2 {
        let id = format!("E{:03}", emails.len() + 1);
        let sender = if i == 0 {
            owner_id.to_string()
        } else {
            primary_client_id.to_string()
        };
        let to = if i == 0 {
            primary_client_id.to_string()
        } else {
            owner_id.to_string()
        };
        emails.push(base_email(
            &id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(mint.next_in_matter(20 + i), chrono::Utc),
            EmailClass::Personal,
            participant(world, &sender),
            vec![participant(world, &to)],
            Some(slot(
                slots,
                "note",
                "note for a follow-up answering the first message of a two-email \
                     exchange; the reply's mail headers lost the thread link, so the body \
                     quotes one line of the message it answers",
            )),
        ));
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

/// The subject-collision pair: two unrelated singletons pinning the
/// SAME subject string, cross-linked via collides_with.
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_subject_collision_pair(
    roster: &Roster,
    world: &World,
    person_ids: &HashMap<(String, String), String>,
    owner_id: &str,
    primary_client: &PersonHint,
    staff: &[(String, String)],
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
) {
    // One shared subject token: both singletons pin the SAME string.
    let subject = slot(slots, "subject", "the subject both unrelated threads share");
    let pair: Vec<String> = ["collision-a", "collision-b"]
        .iter()
        .map(|tag| {
            let thread_id = format!("T{:03}", threads.len() + 1);
            let id = format!("E{:03}", emails.len() + 1);
            let client2 = roster
                .people
                .iter()
                .find(|p| p.kind == "client" && p.name != primary_client.name && !p.trap)
                .map(|p| pid(person_ids, roster, &p.name, "client").unwrap_or_default())
                .unwrap_or_else(|| staff[0].0.clone());
            let (sender, to) = if *tag == "collision-a" {
                (owner_id.to_string(), staff[0].0.clone())
            } else {
                (client2, owner_id.to_string())
            };
            emails.push(base_email(
                &id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(mint.next_in_matter(5), chrono::Utc),
                EmailClass::Personal,
                participant(world, &sender),
                vec![participant(world, &to)],
                Some(slot(
                    slots,
                    "note",
                    "note for a standalone email on an everyday topic; its subject happens \
                     to match another conversation's subject — treat the two as unrelated",
                )),
            ));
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
        .for_each(|t| t.collides_with = Some(pair.iter().find(|p| **p != t.id).unwrap().clone()));
}

/// Fully-French 2-email chains over the francophone cast, serving both
/// the french_thread floor and the French share; the filler solver
/// counts them. Returns the francophone sender ids for the post-solver
/// share completion.
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_french_estimate_chains(
    roster: &Roster,
    world: &World,
    person_ids: &HashMap<(String, String), String>,
    owner_id: &str,
    primary_client_id: &str,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
) -> Vec<String> {
    // French presence is a calibration axis in its own right, not just a
    // stress case: the corpus needs a meaningful French share (target
    // ~9%; a French-rich universe such as Montréal reaches ~20%).
    // Fully-French 2-email chains over the francophone cast serve both
    // the french_thread floor and the share; the filler solver counts
    // them.
    let fr_senders: Vec<String> = roster
        .people
        .iter()
        .filter(|p| p.language == "fr" && !p.trap && p.kind != "oneoff")
        .filter_map(|p| pid(person_ids, roster, &p.name, &p.kind))
        .collect();
    let has_french_stress = roster.stress.iter().any(|s| s == "french");
    if has_french_stress || !fr_senders.is_empty() {
        let mut senders = fr_senders.clone();
        if senders.is_empty() {
            senders.push(primary_client_id.to_string());
        }
        let floor_threads = world.meta.calibration.french_thread_min.max(1) as usize;
        let fr_needed =
            ((roster.target_emails.max(40) as f64) * FRENCH_SHARE_ESTIMATE).ceil() as usize;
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
            let topic = exchange_topic(world, threads.len());
            let mut ids = Vec::new();
            for i in 0..2 {
                let id = format!("E{:03}", emails.len() + 1);
                let (sender, to) = if i == 0 {
                    (fr_id.clone(), owner_id.to_string())
                } else {
                    (owner_id.to_string(), fr_id.clone())
                };
                let note = exchange_note(i == 0, &topic);
                emails.push(Email {
                    language: Language::Fr,
                    ..base_email(
                        &id,
                        &thread_id,
                        chrono::DateTime::from_naive_utc_and_offset(
                            mint.next_in_matter(thread * 2 + i),
                            chrono::Utc,
                        ),
                        EmailClass::Personal,
                        participant(world, &sender),
                        vec![participant(world, &to)],
                        Some(slot(slots, "note", &note)),
                    )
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
    fr_senders
}

/// Once tier: roster one-off people first (already in cast, names are
/// slots), then synthesized correspondents. Dual tier: synthesized
/// correspondents writing two singleton emails each.
pub(super) fn select_singleton_senders(
    world: &mut World,
    slots: &mut Vec<(String, String, String)>,
    persona_hints: &mut HashMap<String, String>,
    oneoffs: &[String],
    solution: &FillerSolution,
    filler_domain: &str,
) -> Vec<(String, &'static str)> {
    // slots), then synthesized correspondents. Dual tier: synthesized
    // correspondents writing two singleton emails each.
    let mut singleton_senders: Vec<(String, &'static str)> = Vec::new();
    for id in oneoffs.iter().take(solution.once_tier) {
        singleton_senders.push((id.clone(), "oneoff"));
    }
    while singleton_senders.len() < solution.once_tier {
        let id = mint_correspondent(world, slots, filler_domain);
        persona_hints.insert(id.clone(), "an unnamed one-off correspondent".to_string());
        singleton_senders.push((id, "oneoff"));
    }
    for _ in 0..solution.dual_tier {
        let id = mint_correspondent(world, slots, filler_domain);
        persona_hints.insert(id.clone(), "an unnamed recurring correspondent".to_string());
        singleton_senders.push((id.clone(), "correspondent"));
        singleton_senders.push((id, "correspondent"));
    }
    singleton_senders
}

/// Materialize singleton filler emails; every 9th becomes a calendar
/// invite so the calendar floor is met from the filler itself.
#[allow(clippy::too_many_arguments)]
pub(super) fn materialize_filler_singletons(
    world: &World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    singleton_senders: &[(String, &'static str)],
    fr_oneoff: &HashSet<String>,
    owner_id: &str,
) {
    // invite so the calendar floor is met from the filler itself.
    let mut calendar_counter = 0usize;
    for (sender_id, tag) in singleton_senders {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let id = format!("E{:03}", emails.len() + 1);
        calendar_counter += 1;
        let class = if calendar_counter % super::filler::CALENDAR_CADENCE == 4 {
            EmailClass::Calendar
        } else {
            EmailClass::Personal
        };
        let is_fr = fr_oneoff.contains(sender_id);
        let language = if is_fr { Language::Fr } else { Language::En };
        let mut note_context = if class == EmailClass::Calendar {
            "note for an invitation this correspondent sends: what the event is about and \
             why that timing suits the sender"
                .to_string()
        } else if *tag == "oneoff" {
            "note for a first email from a new correspondent: what they want and why no \
             reply followed"
                .to_string()
        } else {
            "note for one of two standalone emails from this correspondent, months apart: \
             a different topic than their other message"
                .to_string()
        };
        if is_fr {
            note_context.push_str(" (write the note in French)");
        }
        emails.push(Email {
            language,
            ..base_email(
                &id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(mint.next_spread(), chrono::Utc),
                class,
                participant(world, sender_id),
                vec![participant(world, owner_id)],
                Some(slot(slots, "note", &note_context)),
            )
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

/// Multi tier: 2-email follow-up chains sent by existing humans
/// (owner/staff), lowest current volume first so no sender
/// concentrates. Adds non-singleton threads without new senders.
#[allow(clippy::too_many_arguments)]
pub(super) fn materialize_filler_chains(
    world: &World,
    owner_id: &str,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    chain_pool: &[(String, String)],
    chains: usize,
) {
    // (owner/staff), lowest current volume first so no sender
    // concentrates. Adds non-singleton threads without new senders.
    let mut chain_volumes: HashMap<String, u64> = HashMap::new();
    for email in emails.iter() {
        if let Some(person) = &email.sender.person {
            *chain_volumes.entry(person.clone()).or_default() += 1;
        }
    }
    let pool_ids: Vec<String> = chain_pool.iter().map(|(id, _)| id.clone()).collect();
    let chain_assignment = assign_chains(&mut chain_volumes, &pool_ids, chains);
    for sender_id in &chain_assignment {
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for _ in 0..2 {
            let id = format!("E{:03}", emails.len() + 1);
            emails.push(base_email(
                &id,
                &thread_id,
                chrono::DateTime::from_naive_utc_and_offset(mint.next_spread(), chrono::Utc),
                EmailClass::Personal,
                participant(world, sender_id),
                vec![participant(world, owner_id)],
                Some(slot(
                    slots,
                    "note",
                    "note for one email of a two-message follow-up exchange between two \
                  members of the studio",
                )),
            ));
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
}

/// Backstop for solver miss (e.g. structurally infeasible roster):
/// trim overshoot down to the declared total by dropping true
/// singletons.
pub(super) fn trim_singletons(
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    solution: &FillerSolution,
    base: &CensusBase,
) {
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
}

/// Backstop for solver miss: split top-sender concentration by moving
/// excess personal singletons onto fresh people.
pub(super) fn split_top10(
    world: &mut World,
    slots: &mut Vec<(String, String, String)>,
    persona_hints: &mut HashMap<String, String>,
    filler_domain: &str,
    emails: &mut [Email],
    threads: &[Thread],
) {
    loop {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for email in emails.iter() {
            *counts.entry(email.sender.address.clone()).or_default() += 1;
        }
        let mut volumes: Vec<(String, usize)> = counts.into_iter().collect();
        // Total order (address breaks volume ties): the collection
        // order is hash-random, so a tie at the top must not pick a
        // different address per process.
        volumes.sort_by(|a, b| {
            std::cmp::Reverse(a.1)
                .cmp(&std::cmp::Reverse(b.1))
                .then_with(|| a.0.cmp(&b.0))
        });
        let top10: usize = volumes.iter().take(10).map(|(_, v)| v).sum();
        if top10 as f64 / emails.len() as f64 <= TOP10_BACKSTOP || emails.is_empty() {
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
                slots,
                "person_name",
                &format!("one-off human correspondent number {label} (a plausible name for the scenario's city)"),
            );
                let address_token = slot(
                slots,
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
                    zone: None,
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
}

/// Revive-style pairs top the singleton-thread ratio down under its
/// cap: two distant emails in one chain per iteration. Calibration
/// wins over the backstop: when one more pair would push the top-10
/// sender share over its cap (the pair lands on a top-volume client
/// address), the loop stops and the singleton ratio stays best-effort
/// — same trade the French-share completion makes.
#[allow(clippy::too_many_arguments)]
pub(super) fn revive_pairs(
    world: &World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    primary_client_id: &str,
    owner_id: &str,
    cal: &Calibration,
) {
    // cap: two distant emails in one chain per iteration.
    loop {
        let singleton_threads = threads.iter().filter(|t| t.emails.len() == 1).count();
        let total_threads = threads.len();
        if total_threads == 0
            || singleton_threads as f64 / total_threads as f64 <= SINGLETON_BACKSTOP
        {
            break;
        }
        let mut address_volumes: HashMap<String, usize> = HashMap::new();
        for email in emails.iter() {
            *address_volumes
                .entry(email.sender.address.clone())
                .or_default() += 1;
        }
        let mut simulated = address_volumes;
        let pair_address = world
            .cast
            .people
            .iter()
            .find(|p| p.id == primary_client_id)
            .map(|p| p.addresses[0].clone())
            .unwrap_or_default();
        *simulated.entry(pair_address).or_default() += 2;
        let mut volumes: Vec<usize> = simulated.values().copied().collect();
        volumes.sort_unstable_by(|a, b| b.cmp(a));
        let top10: usize = volumes.iter().take(10).sum();
        if top10 as f64 / ((emails.len() + 2) as f64) > cal.top10_sender_share.max {
            break;
        }
        let thread_id = format!("T{:03}", threads.len() + 1);
        let mut ids = Vec::new();
        for _ in 0..2 {
            let id = format!("E{:03}", emails.len() + 1);
            emails.push(base_email(
            &id,
            &thread_id,
            chrono::DateTime::from_naive_utc_and_offset(mint.next_spread(), chrono::Utc),
            EmailClass::Personal,
            participant(world, primary_client_id),
            vec![participant(world, owner_id)],
            Some(slot(
                slots,
                "note",
                "note for one email of a revived two-message exchange: a client relationship reactivated after months of silence",
            )),
        ));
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
}

/// Exact French-share completion. The solver's landing point drifts
/// from the roster target, so the pre-minted French estimate can land
/// just under the share floor. Close it against the FINAL total: one
/// 2-email chain at a time to the lowest-volume francophone, capped per
/// sender so volume stays spread.
#[allow(clippy::too_many_arguments)]
pub(super) fn complete_french_share(
    world: &World,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    owner_id: &str,
    fr_senders: &[String],
    cal: &Calibration,
) {
    // The solver's landing point drifts from the roster target, so the
    // pre-minted French estimate can land just under the share floor.
    // Close it against the FINAL total: one 2-email chain at a time to
    // the lowest-volume francophone, capped per sender so volume stays
    // spread.
    if !fr_senders.is_empty() {
        let mut fr_extra_chains: HashMap<String, usize> = HashMap::new();
        loop {
            let fr = emails.iter().filter(|e| e.language == Language::Fr).count();
            if fr as f64 / emails.len() as f64 >= FRENCH_SHARE_COMPLETE {
                break;
            }
            // Calibration wins over the share: when one more personal
            // chain would sink the automated share under its floor
            // (thin corpora sit right at the edge), stop — the share
            // stays best-effort rather than breaking the census.
            let automated = emails.iter().filter(|e| e.class.is_automated()).count();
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
            for email in emails.iter() {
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
            let topic = exchange_topic(world, threads.len());
            let mut ids = Vec::new();
            for i in 0..2 {
                let id = format!("E{:03}", emails.len() + 1);
                let (sender, to) = if i == 0 {
                    (fr_id.clone(), owner_id.to_string())
                } else {
                    (owner_id.to_string(), fr_id.clone())
                };
                let note = exchange_note(i == 0, &topic);
                emails.push(Email {
                    language: Language::Fr,
                    ..base_email(
                        &id,
                        &thread_id,
                        chrono::DateTime::from_naive_utc_and_offset(
                            mint.next_in_matter(fr_extra_chains.len() * 2 + i),
                            chrono::Utc,
                        ),
                        EmailClass::Personal,
                        participant(world, &sender),
                        vec![participant(world, &to)],
                        Some(slot(slots, "note", &note)),
                    )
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
}
