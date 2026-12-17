use super::{Roster, Skeleton};
use crate::schema::*;
use std::collections::HashSet;

mod cast;
mod clocks;
mod enrichment;
mod filler;
mod gold;
mod plantings;
mod queries;
mod service_mail;
mod stress_threads;
pub mod vocabulary;
pub(crate) mod voice;

use cast::{expand_cast, mint_personas, pid};
use enrichment::{
    apply_event_horizons, apply_style_slots, assign_positive_mentions, attach_receipts_and_bounces,
    crosslink_matters, designate_trap_hosts, emit_secondary_alias_forms, enrich_calendar_and_otp,
    mint_reason_cc_notifications, mint_spam_trio, pin_core_aliases,
};
pub(crate) use filler::padded_min;
use filler::{slot, solve_filler, CensusBase};
use queries::{mint_french_question, mint_projection_org_evidence, templated_queries};
use service_mail::{
    add_bulletin_trio, add_list_confirm_purpose, add_ooo_purposes, add_purpose_email,
    build_org_purposes, mint_dsn_wrapped_sent, mint_list_post, mint_recent_service_mail,
    register_extra_addresses, spread_purposes, top_up_automated, top_up_class_floors,
};
use stress_threads::{
    complete_french_share, materialize_filler_chains, materialize_filler_singletons,
    mint_broken_thread, mint_chain_thread, mint_fork_thread, mint_french_estimate_chains,
    mint_subject_collision_pair, revive_pairs, select_singleton_senders, split_top10,
    trim_singletons,
};

const CALIBRATION_FLOORS: (usize, usize, usize, usize, usize, usize) = (30, 10, 12, 10, 5, 9);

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
    let (person_ids, org_ids, mut persona_hints) =
        expand_cast(roster, &mut world, &mut slots, seed);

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
            local_start: None,
            local_end: None,
            zone: None,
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
            evidence_profile: None,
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
        mint_chain_thread(
            &world,
            &owner_id,
            &primary_client_id,
            &mut mint,
            &mut slots,
            &mut emails,
            &mut threads,
            &mut value_tables,
        );
    }

    if roster.stress.iter().any(|s| s == "fork") {
        mint_fork_thread(
            &world,
            &owner_id,
            &staff,
            &mut mint,
            &mut slots,
            &mut emails,
            &mut threads,
        );
    }

    if roster.stress.iter().any(|s| s == "broken") {
        mint_broken_thread(
            &world,
            &owner_id,
            &primary_client_id,
            &mut mint,
            &mut slots,
            &mut emails,
            &mut threads,
        );
    }

    if roster.stress.iter().any(|s| s == "collision") && roster.matters.len() >= 2 {
        mint_subject_collision_pair(
            roster,
            &world,
            &person_ids,
            &owner_id,
            primary_client,
            &staff,
            &mut mint,
            &mut slots,
            &mut emails,
            &mut threads,
        );
    }

    let fr_senders = mint_french_estimate_chains(
        roster,
        &world,
        &person_ids,
        &owner_id,
        &primary_client_id,
        &mut mint,
        &mut slots,
        &mut emails,
        &mut threads,
    );

    // ---- automated + service mail (deterministic purposes) ----
    let mut purposes: Vec<(String, EmailClass, Flags, &'static str)> = Vec::new();
    let mut extra_addresses: Vec<(String, String)> = Vec::new();
    build_org_purposes(
        roster,
        &world,
        &org_ids,
        &mut purposes,
        &mut extra_addresses,
    );

    // Person-driven stress purposes.
    add_ooo_purposes(roster, &world, &staff, &mut purposes);
    add_list_confirm_purpose(roster, &world, &org_ids, &mut purposes);
    mint_list_post(
        roster,
        &world,
        &org_ids,
        &staff,
        &mut mint,
        &mut slots,
        &mut emails,
        &mut threads,
    );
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

    add_bulletin_trio(roster, &org_ids, &mut purposes, &mut extra_addresses);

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

    register_extra_addresses(&mut world, &extra_addresses);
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
        register_extra_addresses(&mut world, &extra_addresses);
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

    let singleton_senders = select_singleton_senders(
        &mut world,
        &mut slots,
        &mut persona_hints,
        &oneoffs,
        &solution,
        &filler_domain,
    );
    materialize_filler_singletons(
        &world,
        &mut emails,
        &mut threads,
        &mut mint,
        &mut slots,
        &singleton_senders,
        &fr_oneoff,
        &owner_id,
    );
    materialize_filler_chains(
        &world,
        &owner_id,
        &mut emails,
        &mut threads,
        &mut mint,
        &mut slots,
        &chain_pool,
        solution.chains,
    );
    trim_singletons(&mut emails, &mut threads, &solution, &base);
    split_top10(
        &mut world,
        &mut slots,
        &mut persona_hints,
        &filler_domain,
        &mut emails,
        &threads,
    );
    revive_pairs(
        &world,
        &mut emails,
        &mut threads,
        &mut mint,
        &mut slots,
        &primary_client_id,
        &owner_id,
        &cal,
    );
    complete_french_share(
        &world,
        &mut emails,
        &mut threads,
        &mut mint,
        &mut slots,
        &owner_id,
        &fr_senders,
        &cal,
    );

    // Backstops for solver miss (e.g. structurally infeasible roster):
    // trim overshoot, then split top-sender concentration by moving
    // excess personal singletons onto fresh people.
    // ---- personas for personal-mail writers ----
    mint_personas(&mut world, &emails, &persona_hints, &mut slots);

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
    // (many-to-many ground truth between the spine matter and the
    // operational matter) ----
    crosslink_matters(&threads, &mut world.matters, &mut emails, &mut slots);

    designate_trap_hosts(&mut world, &mut emails);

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
    // attachments, minted over the final email set. Event horizons run
    // first: personal mail anchors to roster events only, before the
    // calendar pass mints meeting events that only calendar mail may
    // reference ----
    apply_event_horizons(&world, &mut emails);
    enrich_calendar_and_otp(&mut world, &mut emails, &mut slots);
    attach_receipts_and_bounces(&world, &mut emails);

    // ---- style slots (exact allocation over personal mail) ----
    apply_style_slots(&world, &threads, &mut emails);

    world.threads = threads;
    world.emails = emails;
    world.value_tables = value_tables;
    // Queries template off value tables, so they mint only after the
    // tables are attached. The French question's text is a fill slot
    // minted here (the model writes the question); the target
    // francophone's roster name rides along via the persona hints.
    let french_target = mint_french_question(&world, &persona_hints, &mut slots);
    // The gated scenario appends the authored richness set (frozen ids
    // Q11-Q35) and the frozen artifact reserves Q36-Q42 for the locked
    // drawer, so its templated rows number above that band and both
    // families keep their pinned ids; fresh worlds number from Q01.
    let id_base = if name == "northlight-machine" {
        queries::AUTHORED_ID_RESERVE
    } else {
        0
    };
    world.queries = templated_queries(&world, french_target, id_base);
    let templated_count = world.queries.len();
    world.coverage = queries::derive_coverage(&world);
    // The final structural act: fresh service mail near the corpus
    // tail, dated behind the newest existing mail so recent-window
    // fixtures (the sender-class seeds) always hold machine classes.
    // Runs after every enrichment pass — the pair joins no matter,
    // carries no anchors, and mints only its own note slots.
    mint_recent_service_mail(roster, &mut world, &mut mint, &mut slots);
    // The story plantings (relation-bearing machine-mail shapes, gesture
    // gold, event mail) append
    // after the last numbered email so the frozen ids stay put, and
    // BEFORE the gold layer so the planted memberships ride along.
    plantings::mint_story_plantings(name, roster, &mut world, &mut mint, &mut slots)?;
    // The DSN fiction wraps owner-sent mail: the sent messages append
    // here (ids stay stable for the gold key) and the existing daemon
    // bounces gain their delivery-status facts.
    mint_dsn_wrapped_sent(roster, &mut world, &mut mint, &mut slots);
    // Late person activity: the final 14 days before the observation
    // date must hold human mail (the sender-list window's floor) —
    // minted here so the ids append behind the DSN wrappers and ahead
    // of the gold layer.
    service_mail::mint_recent_person_activity(roster, &mut world, &mut mint, &mut slots);
    // The answer key lands last of all, and only for the scenario it
    // was ruled over: the rulebook gold is northlight-machine's
    // email-by-email answer key, applied AFTER every pass that reads
    // membership for corpus semantics so threads/emails/notes keep
    // their minted shape and only the gold moves. Other scenarios
    // keep the mint's cast matters. The affiliation gold and the
    // authored richness set ride the same gate — they name the planted
    // threads' tables, the rulebook matters, and the final cast, none
    // of which exist in another scenario's mint. They run before the
    // evidence dial and the projection-evidence mint so a
    // dial-bearing world covers every query it now serves.
    if name == "northlight-machine" {
        plantings::anchor_disambiguation_affiliation(&mut world, roster)?;
        gold::apply(&mut world)?;
        world.queries.extend(queries::authored_queries());
    }
    // The evidence dial runs over the FINAL matters: the gold layer
    // replaces world.matters wholesale, so per-matter profiles and
    // per-member evidence must land after it. The mention pass
    // follows the dial — name-bearing members mint their entity
    // mentions against the final matter names, and members the dial
    // left non-evidenced never do.
    enrichment::apply_evidence_dial(&mut world, &mut slots);
    enrichment::complete_matter_mentions(roster, &person_ids, &org_ids, &mut world, &slots);
    // The organization-projection queries' org-mention evidence: runs
    // after the plantings and the gold layer so an already-planted
    // co-mention counts, and before the clocks so every structural
    // read of the email set stays ahead of the final instant moves.
    mint_projection_org_evidence(&mut world, &mut slots);
    // The mentions question reads the COMPLETED mention surface —
    // completion and projection evidence included — so it mints after
    // both passes, continuing the templated numbering past the drawer.
    queries::mint_mentions_query(&mut world, id_base + templated_count + 1);
    // The last structural act: project every minted day into its
    // sender's local sending window. Runs after every pass that reads
    // dates (horizons, calendar events, the recent tail) so those
    // day-level decisions stay authoritative and only the instants
    // move.
    clocks::apply_persona_clocks(&mut world);
    Ok(Skeleton { world, slots })
}

// -- helpers --

fn empty_world(
    name: &str,
    seed: u64,
    span_start: &chrono::NaiveDate,
    span_end: &chrono::NaiveDate,
) -> World {
    let (p, n, t, c, a, m) = CALIBRATION_FLOORS;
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
            mail_provider: None,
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
            ("20-45".into(), 0.18),
            ("45-110".into(), 0.35),
            ("110-250".into(), 0.22),
            ("250-500".into(), 0.13),
            ("500-700".into(), 0.12),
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
        greeting_weights: [
            ("none".into(), 0.41),
            ("bare_vocative".into(), 0.10),
            ("hi".into(), 0.28),
            ("hey".into(), 0.08),
            ("dear".into(), 0.03),
            ("other".into(), 0.10),
        ]
        .into_iter()
        .collect(),
        signoff_weights: [
            ("none".into(), 0.38),
            ("bare_name".into(), 0.14),
            ("thanks".into(), 0.25),
            ("best".into(), 0.11),
            ("cheers".into(), 0.06),
            ("regards".into(), 0.05),
            ("other".into(), 0.01),
        ]
        .into_iter()
        .collect(),
        subject_shapes: [
            ("empty".into(), 0.02),
            ("le_2_words".into(), 0.20),
            ("words_3_5".into(), 0.48),
            ("words_6_plus".into(), 0.30),
        ]
        .into_iter()
        .collect(),
        // The families lists are the enumeration fallback (uniform
        // weights) and the lint's declared-family universe: the EN
        // weight keys plus the FR families.
        greeting_families: [
            "none",
            "bare_vocative",
            "hi",
            "hey",
            "dear",
            "other",
            "bonjour",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        signoff_families: [
            "none",
            "bare_name",
            "thanks",
            "best",
            "cheers",
            "regards",
            "other",
            "merci",
            "bien_a_vous",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        typo_rate: 0.06,
    }
}

fn default_slot() -> StyleSlot {
    StyleSlot {
        length_words: (45, 70),
        formality: "neutral".to_string(),
        greeting_family: "none".to_string(),
        signoff_family: "none".to_string(),
        typo_budget: 0,
        phone_sent: false,
        subject_shape: "words_3_5".to_string(),
    }
}

/// The style slot for late-minted OUTGOING personal mail (DSN-wrapped
/// owner sends, recent-person plantings): a fresh standalone note to
/// a person opens with a greeting — the default slot's none/none
/// shape is for thread replies, and a batch of greeting-less
/// singletons tips the corpus greeting-mix band. Signoffs alternate
/// bare-name and closer shapes so a batch cannot tip the signoff-mix
/// band either; the length band centers the corpus median so the
/// originals median stays put.
pub(super) fn outgoing_style(seed_key: &str, language: Language, bare_sign: bool) -> StyleSlot {
    let seed = hash_seed(&format!("late-style\u{1f}{seed_key}"));
    let fr_greetings: &[(&str, u64)] = &[("bonjour", 4), ("bare_vocative", 1)];
    let en_greetings: &[(&str, u64)] = &[
        ("hi", 5),
        ("hey", 2),
        ("bare_vocative", 2),
        ("dear", 1),
        ("other", 1),
    ];
    let fr_closers: &[(&str, u64)] = &[("merci", 2), ("bien_a_vous", 1)];
    let en_closers: &[(&str, u64)] = &[("thanks", 4), ("best", 2), ("cheers", 1), ("regards", 1)];
    let greetings = if language == Language::Fr {
        fr_greetings
    } else {
        en_greetings
    };
    let closers = if language == Language::Fr {
        fr_closers
    } else {
        en_closers
    };
    let pick = |table: &[(&str, u64)], draw: u64| -> String {
        let total: u64 = table.iter().map(|(_, weight)| *weight).sum();
        let mut ticket = draw % total;
        for (family, weight) in table {
            if ticket < *weight {
                return family.to_string();
            }
            ticket -= *weight;
        }
        table[0].0.to_string()
    };
    StyleSlot {
        length_words: (60, 100),
        formality: if seed.is_multiple_of(2) {
            "casual".to_string()
        } else {
            "neutral".to_string()
        },
        greeting_family: pick(greetings, seed / 2),
        signoff_family: if bare_sign {
            "bare_name".to_string()
        } else {
            pick(closers, seed / 3)
        },
        typo_budget: 0,
        phone_sent: false,
        subject_shape: "words_3_5".to_string(),
    }
}

// -- deterministic census solver (every email materializes exactly
//    once, so the filler counts solve by direct search over small
//    integers) --

pub(super) fn hash_seed(text: &str) -> u64 {
    text.bytes().fold(1469598103934665603u64, |h, b| {
        (h ^ b as u64).wrapping_mul(1099511628211)
    })
}

pub(super) fn slug(text: &str) -> String {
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

/// The common skeleton email: minted identity plus the default surface
/// every pass shares. Call sites override only the fields they own via
/// struct-update syntax; the date and the note slot evaluate here in
/// the same statement position the inline literals used, so mint order
/// — and therefore determinism — is unchanged.
pub(super) fn base_email(
    id: &str,
    thread: &str,
    date: chrono::DateTime<chrono::Utc>,
    class: EmailClass,
    sender: Participant,
    to: Vec<Participant>,
    notes: Option<String>,
) -> Email {
    Email {
        id: id.to_string(),
        thread: thread.to_string(),
        date,
        class,
        flags: Flags::default(),
        sender,
        to,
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
        evidence: None,
        dsn: None,
        notes,
    }
}

pub(super) fn participant(world: &World, person_id: &str) -> Participant {
    let person = world
        .cast
        .people
        .iter()
        .find(|p| p.id == person_id)
        .unwrap();
    Participant {
        person: Some(person.id.clone()),
        organization: None,
        alias: display_name(person),
        address: person.addresses[0].clone(),
    }
}

pub(super) fn org_participant(world: &World, org_id: &str, address: &str) -> Participant {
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

/// The standing calibration floor: a 24-month span and at least two
/// French threads.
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
/// span. Uniqueness by construction via a running instant cursor. The
/// cursor walk is DAY-level only — the persona-clock pass in `clocks`
/// finalizes each day into a sender-realistic time of day afterwards.
pub(super) struct DateMint {
    cursor: chrono::NaiveDateTime,
    span_end: chrono::NaiveDateTime,
    used: HashSet<String>,
}

impl DateMint {
    pub(super) fn new(
        span_start: chrono::NaiveDate,
        span_end: chrono::NaiveDate,
        seed: u64,
    ) -> Self {
        let mut cursor = span_start.and_hms_opt(8, 0, 0).unwrap();
        cursor += chrono::Duration::hours((seed % 48) as i64);
        DateMint {
            cursor,
            span_end: span_end.and_hms_opt(20, 0, 0).unwrap(),
            used: HashSet::new(),
        }
    }

    /// A hash-derived uniqueness step: colliding instants move forward
    /// by 1..=59 seconds. A shared constant nudge is itself a forensic
    /// tell, so the step varies per candidate.
    fn nudge(candidate: chrono::NaiveDateTime) -> chrono::Duration {
        let key = format!("mint-nudge\u{1f}{}", candidate.and_utc().to_rfc3339());
        let step = 1 + (hash_seed(&key) % 59) as i64;
        chrono::Duration::seconds(step)
    }

    pub(super) fn mint(&mut self, forward_days: i64) -> chrono::NaiveDateTime {
        let mut candidate = self.cursor + chrono::Duration::days(forward_days);
        if candidate > self.span_end {
            candidate = self.span_end - chrono::Duration::hours(1);
        }
        while !self.used.insert(candidate.and_utc().to_rfc3339()) {
            candidate += Self::nudge(candidate);
        }
        self.cursor = candidate;
        candidate
    }

    pub(super) fn next_in_matter(&mut self, offset: usize) -> chrono::NaiveDateTime {
        self.mint(offset as i64)
    }

    pub(super) fn next_service(&mut self) -> chrono::NaiveDateTime {
        self.mint(9)
    }

    pub(super) fn next_spread(&mut self) -> chrono::NaiveDateTime {
        self.mint(1)
    }

    /// Reserve a computed instant without walking the cursor: late
    /// top-ups date relative to the corpus tail (newest mail minus
    /// fixed offsets), not to the cursor's forward walk, which would
    /// overshoot the span. Uniqueness keeps the mint contract — a
    /// collision nudges forward by the hash-derived step, exactly like
    /// `mint`.
    pub(super) fn at_instant(&mut self, candidate: chrono::NaiveDateTime) -> chrono::NaiveDateTime {
        let mut candidate = candidate;
        while !self.used.insert(candidate.and_utc().to_rfc3339()) {
            candidate += Self::nudge(candidate);
        }
        candidate
    }

    /// `at_instant` for a candidate that must stay strictly before a
    /// ceiling (a wrapped send ahead of its own bounce): collisions
    /// nudge BACKWARD by the hash-derived step, so the uniqueness
    /// walk can never push the instant to or past the ceiling.
    pub(super) fn at_instant_before(
        &mut self,
        candidate: chrono::NaiveDateTime,
        ceiling: chrono::NaiveDateTime,
    ) -> chrono::NaiveDateTime {
        let mut candidate = candidate;
        while !self.used.insert(candidate.and_utc().to_rfc3339()) {
            candidate -= Self::nudge(candidate);
        }
        assert!(
            candidate < ceiling,
            "uniqueness walk pushed {candidate} to its ceiling {ceiling}"
        );
        candidate
    }
}

/// The person's display-name alias form, falling back to the canonical
/// name (skeleton people always carry a display alias; the fallback
/// covers hand-authored worlds).
pub(super) fn display_name(person: &Person) -> String {
    person
        .aliases
        .iter()
        .find(|a| a.kind == AliasKind::DisplayName)
        .map(|a| a.form.clone())
        .unwrap_or_else(|| person.canonical.name.clone())
}

#[cfg(test)]
mod style_knob_tests {
    use super::default_style;

    /// The length histogram mirrors docs/style-guide-realism.md §2;
    /// this pin fails when one side drifts without the other.
    #[test]
    fn default_histogram_matches_the_style_guide() {
        let style = default_style();
        let expected = [
            ("20-45", 0.18),
            ("45-110", 0.35),
            ("110-250", 0.22),
            ("250-500", 0.13),
            ("500-700", 0.12),
        ];
        for (bucket, share) in expected {
            assert_eq!(
                style.length_histogram.get(bucket),
                Some(&share),
                "bucket {bucket} drifted from the style guide"
            );
        }
        let sum: f64 = style.length_histogram.values().sum();
        assert!((sum - 1.0).abs() < 1e-9);
    }
}
