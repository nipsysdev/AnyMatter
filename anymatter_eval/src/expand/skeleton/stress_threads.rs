use super::super::{PersonHint, Roster};
use super::cast::pid;
use super::filler::slot;
use super::{base_email, participant, DateMint};
use crate::schema::*;
use std::collections::HashMap;

/// French-share targets: the pre-solver estimate aims 9% of the roster's
/// floor total; the post-solver completion closes against the final
/// census at 8.5% (the acceptance floor is 8%).
pub(super) const FRENCH_SHARE_ESTIMATE: f64 = 0.09;

/// The deadline chain: a 4-email exchange whose value table dates are
/// minted by code from the thread's own email dates, never by the model.
#[allow(clippy::too_many_arguments)]
pub(super) fn mint_chain_thread(
    roster: &Roster,
    world: &World,
    owner_id: &str,
    primary_client_id: &str,
    mint: &mut DateMint,
    slots: &mut Vec<(String, String, String)>,
    emails: &mut Vec<Email>,
    threads: &mut Vec<Thread>,
    value_tables: &mut Vec<ValueTable>,
) {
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
                Some(slot(slots, "note", "email in the deadline chain")),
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
            Some(slot(slots, "note", "email in the review fork")),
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
            Some(slot(slots, "note", "email in the broken thread")),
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
                Some(slot(slots, "note", "subject-collision singleton")),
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
            let mut ids = Vec::new();
            for i in 0..2 {
                let id = format!("E{:03}", emails.len() + 1);
                let (sender, to) = if i == 0 {
                    (fr_id.clone(), owner_id.to_string())
                } else {
                    (owner_id.to_string(), fr_id.clone())
                };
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
                        Some(slot(
                            slots,
                            "note",
                            "email in a French-language thread (write the note in French)",
                        )),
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
