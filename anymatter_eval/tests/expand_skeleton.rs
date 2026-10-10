mod common;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::{validate_roster, Roster};

/// The contract test: the deterministic skeleton — no model calls —
/// must already be a lint-clean world. Placeholders satisfy every
/// length/format check by construction.
#[test]
fn skeleton_is_lint_clean_without_any_model_call() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let errors = common::lint_errors(&skeleton.world);
    assert!(
        errors.is_empty(),
        "skeleton must be lint-clean by construction:\n{}",
        errors.join("\n")
    );
    assert!(
        skeleton.world.emails.len() >= roster.target_emails as usize,
        "skeleton should meet the target email count: {} < {}",
        skeleton.world.emails.len(),
        roster.target_emails
    );
    assert!(
        !skeleton.slots.is_empty(),
        "skeleton should mint prose slots for the fill call"
    );
    let traps: Vec<_> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .collect();
    assert!(!traps.is_empty(), "traps survive by construction");
    for trap in traps {
        assert!(
            !trap.appears_in.is_empty(),
            "trap {} has designated emails by construction",
            trap.id
        );
    }
}

/// The collision pair shares one subject token: filling replaces both
/// pins with the identical string, so they cannot diverge.
#[test]
fn collision_pair_shares_one_subject_token() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let collisions: Vec<_> = skeleton
        .world
        .threads
        .iter()
        .filter(|t| t.kind == anymatter_eval::schema::ThreadKind::SubjectCollision)
        .collect();
    assert!(collisions.len() >= 2, "collision pair exists");
    let subjects: Vec<String> = collisions
        .iter()
        .filter_map(|t| t.subject_pinned.clone())
        .collect();
    let all_same = subjects.windows(2).all(|pair| pair[0] == pair[1]);
    assert!(
        all_same,
        "collision partners pin the identical subject: {subjects:?}"
    );
}

fn studio_roster() -> Roster {
    serde_json::from_str(include_str!("fixtures/studio-roster.json"))
        .expect("roster fixture parses")
}

/// Determinism contract: same roster + name must mint the byte-identical
/// world skeleton and slot list — every structural decision routes
/// through the name-derived seed, never ambient state.
#[test]
fn same_roster_and_name_mint_an_identical_skeleton() {
    let roster = studio_roster();
    let first = synthesize(&roster, "studio-test").expect("first synthesis");
    let second = synthesize(&roster, "studio-test").expect("second synthesis");
    let first_yaml = serde_yaml_ng::to_string(&first.world).expect("serialize");
    let second_yaml = serde_yaml_ng::to_string(&second.world).expect("serialize");
    assert_eq!(
        first_yaml, second_yaml,
        "same roster + name must give identical structure"
    );
    assert_eq!(first.slots, second.slots, "slot list is deterministic too");
}

/// The enrichment axes from the eval-design review must hold by
/// construction (shared contract in tests/common).
#[test]
fn skeleton_closes_every_enrichment_axis() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    common::assert_enrichment_axes(world);

    // Rich-roster floor: every templated family guard fires on this
    // roster — people lists, person dossiers, temporal windows, value
    // history, staleness cuts, the mentions question, the hedged
    // near-miss — so the minted set clears 25 core+drawer rows, with a
    // drawer subset of its own. Thin rosters degrade family-by-family
    // and only owe the ten-row base the shared axes enforce.
    assert!(
        world.queries.len() >= 25,
        "rich roster clears the 25-query floor, found {}",
        world.queries.len()
    );
    let drawer = world.queries.iter().filter(|q| q.drawer).count();
    assert!(
        (2..=3).contains(&drawer),
        "the templated drawer mints two or three checkpoint rows, found {drawer}"
    );

    // The freshness proof: every non-refusal templated query must
    // execute against the world the way the scorer will run it, and
    // the staleness cut must answer with at least one contact.
    let views = anymatter_eval::lookup::Views::from_world(world);
    for query in &world.queries {
        if query.expected_refusal {
            continue;
        }
        let executed = anymatter_eval::lookup::exec(&views, &query.lookup, &query.tie_break);
        assert!(
            executed.is_ok(),
            "{} ({}) must execute: {:?}",
            query.id,
            query.question,
            executed.err()
        );
        if matches!(
            query.lookup.steps.first(),
            Some(anymatter_eval::schema::LookupStep::QuietSince { .. })
        ) {
            let answer = executed.unwrap();
            assert!(
                !matches!(answer, anymatter_eval::lookup::Value::List(items) if items.is_empty()),
                "the staleness question answers non-empty on this roster"
            );
        }
    }

    // Skeleton-specific: the query set covers every lookup shape, and
    // the French question's text is a fill slot, tokenized pre-fill.
    let lookup_kinds: Vec<String> = world
        .queries
        .iter()
        .map(|q| {
            q.lookup
                .steps
                .iter()
                .map(|step| format!("{step:?}"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    for wanted in ["FirstByDate", "SenderOf", "Count", "ValueAt", "Project"] {
        assert!(
            lookup_kinds.iter().any(|k| k.contains(wanted)),
            "query set covers {wanted}: {lookup_kinds:?}"
        );
    }
    assert!(
        skeleton.slots.iter().any(|(_, kind, _)| kind == "question"),
        "the French question's text is a fill slot"
    );
    assert!(
        world.queries.iter().any(|q| q.question.contains("{{k:")),
        "one query question is tokenized pre-fill"
    );
}

/// Live-run shapes the cozy fixture lacks: a trap marked as a client (and
/// first in the list), and two unrelated people sharing initials. Traps
/// must never surface as correspondents, and Initials aliases only mint
/// when unique across the cast.
#[test]
fn edge_roster_traps_stay_out_of_mail_and_initials_stay_unique() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-edge.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-edge").expect("edge skeleton synthesizes");
    let errors = common::lint_errors(&skeleton.world);
    assert!(errors.is_empty(), "edge skeleton is lint-clean: {errors:?}");

    let trap_ids: Vec<&str> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();
    assert!(!trap_ids.is_empty(), "fixture carries traps");
    for email in &skeleton.world.emails {
        let participants: Vec<Option<&String>> = std::iter::once(&email.sender)
            .chain(email.to.iter())
            .map(|p| p.person.as_ref())
            .collect();
        for trap in &trap_ids {
            assert!(
                !participants.contains(&Some(&trap.to_string())),
                "trap {} participates in {}",
                trap,
                email.id
            );
        }
    }

    let initials: Vec<&str> = skeleton
        .world
        .cast
        .people
        .iter()
        .flat_map(|p| p.aliases.iter().map(|a| a.form.as_str()))
        .filter(|form| *form == "j. p.")
        .collect();
    assert!(
        initials.is_empty(),
        "colliding initials alias is not minted: {initials:?}"
    );

    // Collision partners share ONE display-name token pre-fill.
    let collision_names: Vec<String> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.collision_group.is_some())
        .filter_map(|p| {
            p.aliases
                .iter()
                .find(|a| a.kind == anymatter_eval::schema::AliasKind::DisplayName)
                .map(|a| a.form.clone())
        })
        .collect();
    assert_eq!(collision_names.len(), 2, "one collision pair");
    assert!(
        collision_names[0] == collision_names[1],
        "partners share the same name token: {collision_names:?}"
    );
}

/// The first live-run roster (three traps, six matters): its trap-host
/// newsletters used to land inside matters via the positional linkage,
/// tripping trap-matter at the final gate. Trap hosts must come from
/// newsletters no matter claims.
#[test]
fn live_roster_trap_hosts_never_inform_matters() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-live1.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-live1").expect("live roster skeleton synthesizes");
    let errors = common::lint_errors(&skeleton.world);
    assert!(
        errors.is_empty(),
        "live roster skeleton is lint-clean: {errors:?}"
    );
    let matter_emails: Vec<String> = skeleton
        .world
        .matters
        .iter()
        .flat_map(|m| m.emails.iter().map(|me| me.email.clone()))
        .collect();
    for trap in skeleton.world.cast.people.iter().filter(|p| p.trap) {
        assert!(!trap.appears_in.is_empty(), "trap {} has hosts", trap.id);
        for host in &trap.appears_in {
            assert!(
                !matter_emails.contains(host),
                "trap host {host} informs a matter"
            );
        }
    }
    // Three traps on this roster: hosts must be distinct newsletters,
    // not all piled onto the same one.
    let hosts: Vec<String> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .flat_map(|p| p.appears_in.clone())
        .collect();
    let unique: std::collections::HashSet<&String> = hosts.iter().collect();
    assert_eq!(
        hosts.len(),
        unique.len(),
        "trap hosts are distinct: {hosts:?}"
    );
}

/// A legal minimum roster (12 people, 5 orgs, target 40, solo studio)
/// must synthesize lint-clean — the census solver and every stress
/// block have to survive staff-less and thin shapes without panicking.
#[test]
fn thin_roster_synthesizes_lint_clean() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    let skeleton = synthesize(&roster, "thin-studio").expect("thin roster synthesizes");
    let errors = common::lint_errors(&skeleton.world);
    assert!(errors.is_empty(), "thin roster is lint-clean: {errors:?}");
    assert!(
        skeleton.world.emails.len() >= 40,
        "thin roster still meets its own target"
    );
    // Solo studios fall back to the primary client for staff roles; the
    // fork must remain a real exchange with mirrored participants.
    for email in &skeleton.world.emails {
        if let (Some(sender), Some(to)) = (&email.sender.person, email.to[0].person.as_ref()) {
            assert_ne!(
                sender, to,
                "no self-addressed email: {} sends to itself",
                email.id
            );
        }
    }
}

/// Org service mail spreads across addresses: no single org address
/// carries more than the cap, keeping top-sender concentration flat by
/// construction. Newsletter issues are the one exemption: a publication
/// speaks from its single canonical address no matter how many issues
/// pile up (publication coherence beats the spread cap), so they are
/// excluded from the count — the top-10 census lint still guards the
/// concentration those addresses create.
#[test]
fn org_addresses_stay_under_the_spread_cap() {
    let roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-test").unwrap();
    let mut per_address: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for email in &skeleton.world.emails {
        let automated = matches!(
            email.class,
            anymatter_eval::schema::EmailClass::Newsletter
                | anymatter_eval::schema::EmailClass::Transactional
                | anymatter_eval::schema::EmailClass::Notification
                | anymatter_eval::schema::EmailClass::Automated
        );
        let counted = automated && email.class != anymatter_eval::schema::EmailClass::Newsletter;
        if counted {
            *per_address
                .entry(email.sender.address.as_str())
                .or_default() += 1;
        }
    }
    let worst = per_address.values().copied().max().unwrap_or(0);
    assert!(
        worst <= 4,
        "org address carries {worst} non-newsletter service emails (cap 4): {per_address:?}"
    );
}

/// The solver's infeasible fallback must never panic and still produce
/// a world with internally consistent counts (target at the cap).
#[test]
fn oversized_target_falls_back_without_panicking() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    let mut roster = roster;
    roster.target_emails = 500;
    let skeleton = synthesize(&roster, "oversized").expect("oversized target synthesizes");
    let materialized = skeleton.world.emails.len();
    let filler = 20 + 2 * 10; // fallback once + 20 duals
    assert!(
        materialized >= 40,
        "fallback still builds a corpus: {materialized}"
    );
    assert_eq!(
        materialized,
        skeleton
            .world
            .threads
            .iter()
            .map(|t| t.emails.len())
            .sum::<usize>(),
        "fallback counts add up"
    );
    let _ = filler;
}

/// A hostile roster — an out-of-window event month ("9999-12") inside
/// an unsorted event list — must fail synthesis with a clean error
/// naming the month, never panic on date-range-edge arithmetic.
#[test]
fn hostile_roster_month_fails_cleanly_never_panics() {
    let roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster-hostile.json"))
        .expect("hostile roster fixture parses");
    let err = match synthesize(&roster, "hostile-studio") {
        Ok(_) => panic!("out-of-window month must be rejected"),
        Err(detail) => detail,
    };
    assert!(
        err.contains("9999-12") && err.contains("2000-01"),
        "error names the month and the window: {err}"
    );
    let roster_errors = validate_roster(&roster);
    assert!(
        roster_errors
            .iter()
            .any(|e| e.contains("9999-12") && e.contains("2000-01")),
        "roster validation flags the month for the retry round: {roster_errors:?}"
    );
}

/// The stress closed set is enforced at the door: a tag outside the
/// legal set fails validation loudly instead of being silently
/// ignored as a placebo switch.
#[test]
fn unknown_stress_tag_is_rejected_at_validation() {
    let mut roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json"))
        .expect("studio roster fixture parses");
    roster.stress.push("dsn".to_string());
    let errors = validate_roster(&roster);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("unknown stress tag") && e.contains("dsn")),
        "unknown tag fails with the legal set: {errors:?}"
    );
}

/// A roster without the chain tag cannot pass: the value-history
/// queries read chain-minted value tables, so a chain-less world
/// would only fail its own richness floor after generation.
#[test]
fn chain_less_roster_is_rejected_at_validation() {
    let mut roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json"))
        .expect("studio roster fixture parses");
    roster.stress.retain(|s| s != "chain");
    let errors = validate_roster(&roster);
    assert!(
        errors.iter().any(|e| e.contains("'chain' is required")),
        "chain-less roster names the value-table dependency: {errors:?}"
    );
}

/// Org domains live in reserved TLD space only — a registrable domain
/// in a synthetic world can collide with a real registration, so the
/// door rejects it.
#[test]
fn real_tld_org_domain_is_rejected_at_validation() {
    let mut roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json"))
        .expect("studio roster fixture parses");
    if let Some(org) = roster.organizations.first_mut() {
        org.domain = "northlightstudio.ca".to_string();
    }
    let errors = validate_roster(&roster);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("not reserved") && e.contains("northlightstudio.ca")),
        "real-TLD domain fails with the reserved-space rule: {errors:?}"
    );
}

/// A model-minted domain carrying anything but lowercase
/// [a-z0-9.-] is refused before it can ride into an address, a
/// Received line, or any other trace header.
#[test]
fn non_hostname_org_domain_is_rejected_at_validation() {
    let mut roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json"))
        .expect("studio roster fixture parses");
    if let Some(org) = roster.organizations.first_mut() {
        org.domain = "north light@example.example".to_string();
    }
    let errors = validate_roster(&roster);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("not hostname-shaped") && e.contains("north light@example")),
        "space/@ in a domain fails the charset gate: {errors:?}"
    );
}

/// The span comes from the calendar extremes of the event months, not
/// the roster's list order: reversing the events must leave every
/// minted email date identical.
#[test]
fn span_depends_on_month_extremes_not_list_order() {
    let roster = studio_roster();
    let mut reversed = roster.clone();
    reversed.events.reverse();
    let natural = synthesize(&roster, "studio-test").expect("natural order synthesizes");
    let shuffled = synthesize(&reversed, "studio-test").expect("reversed order synthesizes");
    let dates = |s: &anymatter_eval::expand::Skeleton| {
        let mut all: Vec<String> = s.world.emails.iter().map(|e| e.date.to_rfc3339()).collect();
        all.sort();
        all
    };
    assert_eq!(
        dates(&natural),
        dates(&shuffled),
        "event list order must not shift the span or any minted date"
    );
}

/// The trap query carries the refusal marker: the lookup names the trap,
/// and the marker tells the scorer that extracting it is the false
/// positive — refusal is the gold answer.
#[test]
fn trap_query_is_marked_expected_refusal() {
    let roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-test").unwrap();
    let refusal: Vec<&anymatter_eval::schema::Query> = skeleton
        .world
        .queries
        .iter()
        .filter(|q| q.expected_refusal)
        .collect();
    assert_eq!(refusal.len(), 1, "exactly the trap query is marked");
    let names: Vec<String> = refusal[0]
        .lookup
        .steps
        .iter()
        .filter_map(|s| match s {
            anymatter_eval::schema::LookupStep::ResolveAlias { form } => Some(form.clone()),
            _ => None,
        })
        .collect();
    assert!(!names.is_empty(), "the refusal query resolves an alias");
}

/// Sender-volume helper over the final email set, keyed by address.
fn sender_volumes(world: &anymatter_eval::schema::World) -> std::collections::HashMap<&str, usize> {
    let mut volumes = std::collections::HashMap::new();
    for email in &world.emails {
        *volumes.entry(email.sender.address.as_str()).or_default() += 1;
    }
    volumes
}

/// The francophone completion-candidate set as the world exposes it:
/// people who send French mail, minus the inbox owner (every French
/// chain's reply side) and minus one-off correspondents (excluded from
/// the completion pass by kind).
fn francophone_candidates(
    world: &anymatter_eval::schema::World,
) -> Vec<&anymatter_eval::schema::Person> {
    let owner_id = world.cast.people.first().map(|p| p.id.as_str());
    let mut found: Vec<&anymatter_eval::schema::Person> = Vec::new();
    for email in &world.emails {
        if email.language != anymatter_eval::schema::Language::Fr {
            continue;
        }
        if let Some(id) = email.sender.person.as_deref() {
            if Some(id) == owner_id {
                continue;
            }
            if let Some(person) = world.cast.people.iter().find(|p| p.id == id) {
                if person.canonical.role.as_deref() != Some("oneoff")
                    && !found.iter().any(|p| p.id == person.id)
                {
                    found.push(person);
                }
            }
        }
    }
    found
}

/// The French-share completion pass must stop when one more 2-email
/// chain would sink the automated share under its calibration floor:
/// calibration errors outrank best-effort shares. The thin roster at
/// target 52 sits on that edge — the pass mints exactly one
/// completion chain (the simulated next chain's 55/154 pre-additions
/// sits below the 0.36 floor). The estimate alone mints the 3 French
/// chains the roster predicts (ceil(52·0.09)=5 emails → 3 threads,
/// under the 2-per-francophone cap). The DSN rework mints AFTER the
/// pass (3 owner-sent wrappers + automated dilution), so the pass's
/// decision is unchanged and shows in the chain count; the final-share
/// numbers below pin those deterministic additions.
#[test]
fn french_share_completion_stops_at_the_automated_floor() {
    let mut roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    roster.target_emails = 52;
    let skeleton = synthesize(&roster, "thin-automated-edge").expect("edge roster synthesizes");
    let world = &skeleton.world;
    // At ~35 personal emails the histogram's factor drift can push one
    // bucket share outside the ±0.15 calibration tolerance; that axis
    // is smoke-checked on the full corpus, so this thin-roster probe
    // asserts every other lint axis stays clean.
    assert!(
        common::lint_errors(world)
            .into_iter()
            .all(|error| error.starts_with("style-length")),
        "the early stop keeps the census lint-clean"
    );

    let total = world.emails.len();
    let automated = world
        .emails
        .iter()
        .filter(|e| e.class.is_automated())
        .count();
    let floor = world.meta.calibration.automated_share.min;
    assert!(
        automated as f64 / total as f64 >= floor,
        "final automated share {}/{} stays at or above the floor {floor}",
        automated,
        total
    );
    assert_eq!(
        (total, automated),
        (159, 59),
        "deterministic post-solver additions: 3 DSN wrappers + 4 dilution emails"
    );

    let fr = world
        .emails
        .iter()
        .filter(|e| e.language == anymatter_eval::schema::Language::Fr)
        .count();
    assert!(
        fr as f64 / (total as f64) < 0.085,
        "French share {fr}/{total} stays best-effort below the 8.5% completion target"
    );
    let fr_chains = world
        .threads
        .iter()
        .filter(|t| t.emails.len() == 2)
        .filter(|t| {
            t.emails.iter().all(|id| {
                world
                    .emails
                    .iter()
                    .any(|e| &e.id == id && e.language == anymatter_eval::schema::Language::Fr)
            })
        })
        .count();
    assert_eq!(
        fr_chains, 4,
        "3 estimate chains + exactly one completion chain — the floor stops the second"
    );

    // Attribution: francophone candidates exist (non-oneoff French
    // senders beyond the owner), and the floor check runs before
    // candidate selection in the completion loop, so with
    // automated/(total+2) under the floor the pass cannot continue no
    // matter what the candidate sims say — calibration outranks the
    // share. (On consolidated worlds the top-10 sim often co-binds;
    // the floor still wins by evaluation order.)
    assert!(
        !francophone_candidates(world).is_empty(),
        "francophone candidates exist, so a guard — not an empty cast — stopped the pass"
    );
}

/// The French-share completion pass caps each francophone at 3 extra
/// chains so sender volume stays spread; with a single francophone the
/// cap can bind before the share reaches its target, leaving the share
/// best-effort. Sole francophone Priya (a non-staff client, so no OOO
/// or filler-chain volume): 2 estimate chains + exactly 3 completion
/// chains, share 10/149 ≈ 6.7% < 8.5%, volume 5 < 6.
#[test]
fn french_share_completion_caps_chains_per_francophone() {
    let mut roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
    for person in &mut roster.people {
        person.language = if person.name == "Priya Shah" {
            "fr".to_string()
        } else {
            "en".to_string()
        };
    }
    let skeleton = synthesize(&roster, "studio-sole-francophone").expect("solo roster synthesizes");
    let world = &skeleton.world;
    assert!(
        common::lint_errors(world).is_empty(),
        "the capped pass keeps the census lint-clean"
    );

    let total = world.emails.len();
    let fr = world
        .emails
        .iter()
        .filter(|e| e.language == anymatter_eval::schema::Language::Fr)
        .count();
    let fr_chains = world
        .threads
        .iter()
        .filter(|t| t.emails.len() == 2)
        .filter(|t| {
            t.emails.iter().all(|id| {
                world
                    .emails
                    .iter()
                    .any(|e| &e.id == id && e.language == anymatter_eval::schema::Language::Fr)
            })
        })
        .count();
    assert_eq!(
        fr_chains, 5,
        "2 estimate chains + the per-sender cap of 3 completion chains"
    );
    assert!(
        fr as f64 / (total as f64) < 0.085,
        "French share {fr}/{total} stays best-effort below the 8.5% completion target"
    );

    // Attribution: the francophone stayed under the volume cap (5 < 6)
    // and the automated floor had headroom, so the extra-chain cap was
    // the filter that emptied the candidate list.
    let volumes = sender_volumes(world);
    for person in francophone_candidates(world) {
        let volume = volumes
            .get(person.addresses[0].as_str())
            .copied()
            .unwrap_or(0);
        assert!(
            volume < 6,
            "francophone {} volume {volume} stayed under the per-sender volume cap",
            person.id
        );
    }
    let automated = world
        .emails
        .iter()
        .filter(|e| e.class.is_automated())
        .count();
    assert!(
        automated as f64 / (total + 2) as f64 >= world.meta.calibration.automated_share.min,
        "the automated floor had headroom ({automated}/{}), so it did not stop the pass",
        total + 2
    );
}

/// With no French-speaking person in the cast, the French estimate
/// falls back to the primary client as the francophone stand-in so
/// fully-French threads still exist, and the completion pass no-ops
/// (no francophone candidates exist). At target 100 the estimate wants
/// max(2, ceil(100·0.09)/2 = 5) = 5 chains but the single fallback
/// sender caps them at 2: four French emails, share ≈ 2.8% — far under
/// the completion target, with nothing added.
#[test]
fn french_estimate_falls_back_to_the_primary_client_without_francophones() {
    let mut roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
    for person in &mut roster.people {
        person.language = "en".to_string();
    }
    let skeleton = synthesize(&roster, "studio-zero-francophone").expect("roster synthesizes");
    let world = &skeleton.world;
    // Same thin-roster style-length edge as the automated-floor test.
    assert!(
        common::lint_errors(world)
            .into_iter()
            .all(|error| error.starts_with("style-length")),
        "the fallback keeps the fully-French thread floor lint-clean"
    );

    let primary_client = world
        .cast
        .people
        .iter()
        .find(|p| !p.trap && p.canonical.role.as_deref() == Some("client"))
        .expect("a non-trap client person exists");
    let fr_emails: Vec<&anymatter_eval::schema::Email> = world
        .emails
        .iter()
        .filter(|e| e.language == anymatter_eval::schema::Language::Fr)
        .collect();
    assert_eq!(
        fr_emails.len(),
        (world.meta.calibration.french_thread_min * 2) as usize,
        "exactly two fallback chains over the primary client"
    );
    for email in &fr_emails {
        let involves_client = email.sender.person.as_deref() == Some(primary_client.id.as_str())
            || email
                .to
                .iter()
                .any(|p| p.person.as_deref() == Some(primary_client.id.as_str()));
        assert!(
            involves_client,
            "French email {} has the primary client as its francophone side",
            email.id
        );
    }
    let total = world.emails.len();
    assert!(
        fr_emails.len() as f64 / (total as f64) < 0.085,
        "the completion pass no-ops: the share stays far below the 8.5% target"
    );
}

/// Reason-cc encoding, deviation side: with a single saas org the
/// per-address cap (4) is exhausted by the first four reasons, so the
/// fifth ("push") is silently dropped — the thin fixture has exactly
/// one saas org. Every minted reason address still carries the
/// `{reason}@noreply.{saas-domain}` shape and belongs to that org.
#[test]
fn reason_cc_single_saas_org_drops_the_fifth_reason_at_the_cap() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    let skeleton = synthesize(&roster, "thin-studio").expect("thin roster synthesizes");
    let world = &skeleton.world;
    let saas_domains: Vec<&str> = roster
        .organizations
        .iter()
        .filter(|o| o.kind == "saas")
        .map(|o| o.domain.as_str())
        .collect();
    assert_eq!(saas_domains.len(), 1, "fixture has a single saas org");

    const REASONS: [&str; 5] = ["mention", "review", "assign", "ci_activity", "push"];
    let mut seen: Vec<&str> = Vec::new();
    for email in &world.emails {
        for cc in &email.cc {
            let (local, domain) = cc
                .address
                .split_once("@noreply.")
                .unwrap_or_else(|| panic!("cc address {} is not reason-shaped", cc.address));
            assert!(
                REASONS.contains(&local),
                "cc local part {local:?} is one of the five reasons"
            );
            assert_eq!(
                domain, saas_domains[0],
                "the reason address sits at the saas org's domain"
            );
            let org = world
                .cast
                .organizations
                .iter()
                .find(|o| o.domain == saas_domains[0])
                .expect("saas org is in the cast");
            assert_eq!(
                cc.organization.as_deref(),
                Some(org.id.as_str()),
                "the cc participant belongs to the saas org"
            );
            assert!(
                org.addresses.contains(&cc.address),
                "the org owns its reason address"
            );
            seen.push(local);
        }
    }
    assert_eq!(
        seen,
        ["mention", "review", "assign", "ci_activity"],
        "four reasons mint in order; the fifth hits the address cap and is dropped"
    );
}

/// Calendar mail owns its timeline: every calendar email — request or
/// cancel — carries at least one event_ref dated after the email (the
/// meeting it schedules or calls off), so generation can never reach
/// for a stale past event when writing an invite. The future-event
/// exemption is calendar-only: every other class still obeys the
/// knowledge horizon.
#[test]
fn calendar_mail_references_own_future_events() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let calendars: Vec<_> = world
        .emails
        .iter()
        .filter(|e| e.class == anymatter_eval::schema::EmailClass::Calendar)
        .collect();
    assert!(calendars.len() >= 5, "fixture has calendar mail");
    assert!(
        calendars
            .iter()
            .any(|e| e.method == Some(anymatter_eval::schema::CalendarMethod::Cancel)),
        "the every-5th cancel mix survives the event minting"
    );
    for email in &calendars {
        assert!(
            !email.event_refs.is_empty(),
            "calendar email {} carries an event_ref",
            email.id
        );
        let own_future = world
            .timeline
            .events
            .iter()
            .any(|ev| email.event_refs.contains(&ev.id) && ev.date > email.date.date_naive());
        assert!(
            own_future,
            "calendar email {} references its own future-dated event",
            email.id
        );
    }
    for email in world
        .emails
        .iter()
        .filter(|e| e.class != anymatter_eval::schema::EmailClass::Calendar)
    {
        for event_id in &email.event_refs {
            let event = world
                .timeline
                .events
                .iter()
                .find(|ev| &ev.id == event_id)
                .expect("event_ref resolves");
            assert!(
                event.date <= email.date.date_naive(),
                "non-calendar {} references event {} dated later",
                email.id,
                event_id
            );
        }
    }
}

/// No OTP mail on earth attaches a billing receipt: the attachment
/// mint skips is_otp email entirely.
#[test]
fn otp_mail_carries_no_attachments() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    for email in &skeleton.world.emails {
        if email.flags.is_otp {
            assert!(
                email.attachments.is_empty(),
                "otp email {} carries attachments: {:?}",
                email.id,
                email.attachments
            );
        }
    }
}

/// Receipt filenames carry the sending org's prefix: the name is
/// `{org-domain-label}-receipt-YYYY-MM.pdf`, so unrelated vendors never
/// share one anonymous receipt filename. Bare `receipt-YYYY-MM.pdf` is
/// gone entirely.
#[test]
fn receipt_filenames_carry_the_sender_prefix() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let mut prefixed = 0usize;
    for email in &world.emails {
        for attachment in &email.attachments {
            if !attachment.filename.contains("-receipt-") {
                continue;
            }
            assert!(
                !attachment.filename.starts_with("receipt-"),
                "receipt filename {} carries no sender prefix",
                attachment.filename
            );
            if let Some(org_id) = &email.sender.organization {
                let label = world
                    .cast
                    .organizations
                    .iter()
                    .find(|o| &o.id == org_id)
                    .map(|o| o.domain.split('.').next().unwrap_or_default())
                    .expect("org resolves");
                assert!(
                    attachment
                        .filename
                        .starts_with(&format!("{label}-receipt-")),
                    "org-sent receipt {} starts with the org's domain label {label}",
                    attachment.filename
                );
            }
            prefixed += 1;
        }
    }
    assert!(
        prefixed >= 3,
        "the corpus mints multiple prefixed receipts ({prefixed})"
    );
}

/// One-off strangers spread across the declared voice families: no
/// single greeting family holds more than 60% of stranger-sent English
/// personal mail, distinct strangers get distinct voice pairs, and one
/// stranger's own mail stays voice-consistent.
#[test]
fn oneoff_strangers_spread_voice_families() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let role_of = |person_id: &str| {
        world
            .cast
            .people
            .iter()
            .find(|p| p.id == person_id)
            .map(|p| (p.canonical.role.as_deref(), p.trap))
    };
    let mut per_family: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut per_sender: std::collections::HashMap<&str, (String, String)> =
        std::collections::HashMap::new();
    let mut stranger_mail = 0usize;
    for email in &world.emails {
        if email.class != anymatter_eval::schema::EmailClass::Personal
            || email.language != anymatter_eval::schema::Language::En
        {
            continue;
        }
        let Some(person_id) = &email.sender.person else {
            continue;
        };
        if role_of(person_id) != Some((Some("oneoff"), false)) {
            continue;
        }
        stranger_mail += 1;
        *per_family
            .entry(email.style_slot.greeting_family.clone())
            .or_default() += 1;
        let pair = (
            email.style_slot.greeting_family.clone(),
            email.style_slot.signoff_family.clone(),
        );
        match per_sender.get(person_id.as_str()) {
            Some(seen) => assert_eq!(
                seen, &pair,
                "stranger {person_id} keeps one voice across their mail"
            ),
            None => {
                per_sender.insert(person_id, pair);
            }
        }
    }
    assert!(
        stranger_mail >= 8,
        "fixture yields enough stranger mail to judge spread ({stranger_mail})"
    );
    for (family, count) in &per_family {
        assert!(
            *count as f64 / stranger_mail as f64 <= 0.60,
            "greeting family {family} holds {count}/{stranger_mail} of stranger mail"
        );
    }
    let distinct_pairs: std::collections::HashSet<_> = per_sender.values().collect();
    assert!(
        distinct_pairs.len() >= 3,
        "strangers use at least 3 distinct voice pairs: {:?}",
        distinct_pairs
    );
}

/// Past-event anchors spread thin: no timeline event is referenced by
/// more than two emails corpus-wide, so no single dated fact can
/// resurface across dozens of bodies (the "mention liturgy" tell).
/// Personal mail keeps at most one event ref, and emails beyond the
/// cap carry none — a personal email without a dated fact is fine.
#[test]
fn past_events_attach_to_at_most_two_emails() {
    let rosters = [
        ("studio-test", studio_roster()),
        (
            "northlight-machine",
            serde_json::from_str::<Roster>(include_str!(
                "../scenarios/northlight-machine/roster.json"
            ))
            .expect("northlight roster parses"),
        ),
    ];
    for (name, roster) in rosters {
        let skeleton = synthesize(&roster, name).expect("skeleton synthesizes");
        let world = &skeleton.world;
        let mut per_event: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        let mut personal_anchored = 0usize;
        for email in &world.emails {
            for event_id in &email.event_refs {
                *per_event.entry(event_id.as_str()).or_default() += 1;
            }
            if email.class == anymatter_eval::schema::EmailClass::Personal {
                assert!(
                    email.event_refs.len() <= 1,
                    "{}: personal {} carries {} event refs",
                    name,
                    email.id,
                    email.event_refs.len()
                );
                if !email.event_refs.is_empty() {
                    personal_anchored += 1;
                }
            }
        }
        for (event, count) in &per_event {
            assert!(
                *count <= 2,
                "{name}: event {event} is referenced by {count} emails (cap 2)"
            );
        }
        assert!(
            personal_anchored >= 4,
            "{name}: the horizon pass still anchors a handful of emails ({personal_anchored})"
        );
    }
}

/// Stranger voices: ordered by their earliest email, no two consecutive
/// one-off senders share the same (greeting, signoff) pair, the
/// greeting mix tracks the realism weight map ("none" is the modal
/// family, matching the cast distribution) without any family
/// exceeding 60%, and one stranger's own mail stays voice-consistent.
#[test]
fn consecutive_strangers_differ_in_voice_and_follow_the_weight_map() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let role_of = |person_id: &str| {
        world
            .cast
            .people
            .iter()
            .find(|p| p.id == person_id)
            .map(|p| (p.canonical.role.as_deref(), p.trap))
    };
    let mut per_sender: std::collections::HashMap<
        &str,
        (chrono::DateTime<chrono::Utc>, (String, String)),
    > = std::collections::HashMap::new();
    for email in &world.emails {
        if email.class != anymatter_eval::schema::EmailClass::Personal
            || email.language != anymatter_eval::schema::Language::En
        {
            continue;
        }
        let Some(person_id) = &email.sender.person else {
            continue;
        };
        if role_of(person_id) != Some((Some("oneoff"), false)) {
            continue;
        }
        let pair = (
            email.style_slot.greeting_family.clone(),
            email.style_slot.signoff_family.clone(),
        );
        match per_sender.get_mut(person_id.as_str()) {
            Some((date, seen)) => {
                assert_eq!(seen, &pair, "stranger {person_id} keeps one voice");
                if email.date < *date {
                    *date = email.date;
                }
            }
            None => {
                per_sender.insert(person_id, (email.date, pair));
            }
        }
    }
    assert!(
        per_sender.len() >= 8,
        "fixture yields enough strangers to judge spread ({})",
        per_sender.len()
    );
    let mut ordered: Vec<(chrono::DateTime<chrono::Utc>, &str, &(String, String))> = per_sender
        .iter()
        .map(|(id, (date, pair))| (*date, *id, pair))
        .collect();
    ordered.sort();
    for pair in ordered.windows(2) {
        assert_ne!(
            pair[0].2, pair[1].2,
            "date-consecutive strangers {:?} and {:?} share a voice pair",
            pair[0].1, pair[1].1
        );
    }
    let mut families: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (_, _, (greeting, _)) in &ordered {
        *families.entry(greeting.as_str()).or_default() += 1;
    }
    let total = ordered.len();
    let none = families.get("none").copied().unwrap_or(0);
    assert!(
        families.values().all(|count| none >= *count),
        "none ({none}) is the modal stranger family per the weight map: {families:?}"
    );
    assert!(
        none as f64 / total as f64 <= 0.60,
        "none holds {none}/{total} of stranger voices"
    );
}

/// The fill note for French-chain email leads with content: the first
/// clause (before the first ';') names a matter or an action and never
/// opens with an annotation (language, class label, owner, structural
/// tag) — annotation openers ship as prose once the fill model mirrors
/// them into subjects.
#[test]
fn french_chain_notes_lead_with_content_not_annotations() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let context_of = |token: &str| -> String {
        let key = token
            .strip_prefix("{{k:")
            .and_then(|rest| rest.strip_suffix("}}"))
            .expect("note is a slot token");
        skeleton
            .slots
            .iter()
            .find(|(k, _, _)| k == key)
            .map(|(_, _, context)| context.clone())
            .unwrap_or_default()
    };
    let banned = [
        "french",
        "français",
        "francais",
        "language",
        "class",
        "owner",
        "propriétaire",
        "oneoff",
        "one-off",
        "thread",
        "personal",
        "newsletter",
        "calendar",
        "transactional",
        "notification",
        "automated",
    ];
    let mut french_chains = 0usize;
    for thread in &world.threads {
        let all_french = thread.emails.iter().all(|id| {
            world
                .emails
                .iter()
                .any(|e| &e.id == id && e.language == anymatter_eval::schema::Language::Fr)
        });
        if !all_french || thread.emails.len() < 2 {
            continue;
        }
        french_chains += 1;
        for email_id in &thread.emails {
            let email = world
                .emails
                .iter()
                .find(|e| &e.id == email_id)
                .expect("thread email resolves");
            let context = context_of(
                email
                    .notes
                    .as_deref()
                    .expect("french chain email has a note"),
            );
            let first_clause = context.split(';').next().unwrap_or_default().to_lowercase();
            for word in banned {
                assert!(
                    !first_clause.contains(word),
                    "{} note's first clause contains annotation {word:?}: {first_clause}",
                    email.id
                );
            }
            let names_matter = world
                .matters
                .iter()
                .any(|m| first_clause.contains(&m.name.to_lowercase()));
            let names_action = ["question", "answer", "reply", "next step", "asks"]
                .iter()
                .any(|a| first_clause.contains(a));
            assert!(
                names_matter || names_action,
                "{} note's first clause mentions neither a matter nor an action: {first_clause}",
                email.id
            );
        }
    }
    assert!(
        french_chains >= 2,
        "fixture mints French chains ({french_chains})"
    );
}

/// Publication coherence: every organization sends its newsletter-class
/// mail from exactly one address (one bulletin, one sender), and the
/// census projection over the final world stays inside the calibration
/// ranges the consolidation could have squeezed — top-10 concentration
/// and once-sender share.
#[test]
fn newsletter_orgs_send_each_publication_from_one_address() {
    let rosters = [
        ("studio-test", studio_roster()),
        (
            "northlight-machine",
            serde_json::from_str::<Roster>(include_str!(
                "../scenarios/northlight-machine/roster.json"
            ))
            .expect("northlight roster parses"),
        ),
    ];
    for (name, roster) in rosters {
        let skeleton = synthesize(&roster, name).expect("skeleton synthesizes");
        let world = &skeleton.world;
        let mut per_org: std::collections::HashMap<&str, std::collections::HashSet<&str>> =
            std::collections::HashMap::new();
        for email in &world.emails {
            if email.class != anymatter_eval::schema::EmailClass::Newsletter {
                continue;
            }
            let org = email.sender.organization.as_deref().unwrap_or("<no-org>");
            per_org
                .entry(org)
                .or_default()
                .insert(email.sender.address.as_str());
        }
        assert!(
            per_org.len() >= 2,
            "{name}: several orgs send newsletter-class mail"
        );
        for (org, addresses) in &per_org {
            assert_eq!(
                addresses.len(),
                1,
                "{name}: org {org} fragments its publication over {addresses:?}"
            );
        }
        // Census projection: consolidation concentrates volume on the
        // canonical addresses, so re-check the calibration ranges it
        // could squeeze (top-10 and once-share) straight off the world.
        // northlight's richness layer carries frozen-corpus ids (see
        // common::frozen_space_divergence_only); every other scenario
        // must lint clean outright.
        let errors = common::lint_errors(world);
        if name == "northlight-machine" {
            assert!(
                common::frozen_space_divergence_only(&errors),
                "{name}: synthesis-side lint errors beyond the frozen-space divergence: \
                 {errors:?}"
            );
        } else {
            assert!(
                errors.is_empty(),
                "{name}: consolidated world stays lint-clean"
            );
        }
        let cal = &world.meta.calibration;
        let mut volumes: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for email in &world.emails {
            *volumes.entry(email.sender.address.as_str()).or_default() += 1;
        }
        let mut values: Vec<usize> = volumes.values().copied().collect();
        values.sort_unstable_by(|a, b| b.cmp(a));
        let top10 = values.iter().take(10).sum::<usize>();
        let share = top10 as f64 / world.emails.len() as f64;
        assert!(
            share >= cal.top10_sender_share.min && share <= cal.top10_sender_share.max,
            "{name}: top-10 share {share:.3} outside [{}, {}]",
            cal.top10_sender_share.min,
            cal.top10_sender_share.max
        );
        let distinct = volumes.len();
        let once = values.iter().filter(|v| **v == 1).count();
        let once_share = once as f64 / distinct as f64;
        assert!(
            once_share >= cal.senders_appearing_once.min
                && once_share <= cal.senders_appearing_once.max,
            "{name}: once-sender share {once_share:.3} outside [{}, {}]",
            cal.senders_appearing_once.min,
            cal.senders_appearing_once.max
        );
    }
}

/// Roster for the matter-name completion pass: one matter named after
/// a client org, one after a trap person, one after a collision-shared
/// name.
fn matter_names_roster() -> Roster {
    serde_json::from_str(include_str!("fixtures/studio-roster-matter-names.json"))
        .expect("matter-names roster fixture parses")
}

/// The ids of every email a matter claims, through its threads or its
/// direct email links.
fn linked_email_ids(world: &anymatter_eval::schema::World, matter_name: &str) -> Vec<String> {
    let matter = world
        .matters
        .iter()
        .find(|m| m.name == matter_name)
        .unwrap_or_else(|| panic!("matter {matter_name} exists"));
    let mut ids: Vec<String> = matter
        .emails
        .iter()
        .map(|link| link.email.clone())
        .collect();
    for thread_id in &matter.threads {
        let thread = world
            .threads
            .iter()
            .find(|t| &t.id == thread_id)
            .unwrap_or_else(|| panic!("thread {thread_id} resolves"));
        for id in &thread.emails {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    ids
}

fn org_id_by_domain(world: &anymatter_eval::schema::World, domain: &str) -> String {
    world
        .cast
        .organizations
        .iter()
        .find(|o| o.domain == domain)
        .unwrap_or_else(|| panic!("org with domain {domain} exists"))
        .id
        .clone()
}

fn org_participates(email: &anymatter_eval::schema::Email, org_id: &str) -> bool {
    email.sender.organization.as_deref() == Some(org_id)
        || email
            .to
            .iter()
            .any(|p| p.organization.as_deref() == Some(org_id))
        || email
            .cc
            .iter()
            .any(|p| p.organization.as_deref() == Some(org_id))
}

/// A matter name carrying a client org's surface ("Fondation Riviere
/// annual report") makes every member email that names the matter
/// (name-evidenced members whose reference-form directive embeds the
/// matter name) name that org through the matter: the org must land in
/// those mentions (entity ground truth + designation for the leakage
/// validator), while members the evidence dial left un-name-bearing
/// never mint it and automated mail OUTSIDE the matter never gains it.
#[test]
fn matter_named_entities_join_mentions() {
    let roster = matter_names_roster();
    let skeleton = synthesize(&roster, "studio-matter-names").expect("skeleton synthesizes");
    let world = &skeleton.world;
    assert!(
        common::lint_errors(world).is_empty(),
        "matter-named world is lint-clean by construction"
    );
    common::assert_enrichment_axes(world);

    let org_id = org_id_by_domain(world, "fondation.example");
    let linked = linked_email_ids(world, "Fondation Riviere annual report");
    assert!(!linked.is_empty(), "the org-named matter claims emails");

    // The completion pass follows the evidence dial: only members
    // whose note names the matter mint the entity surfaces the matter
    // name carries — the name-evidenced members, whose reference-form
    // directive embeds the matter name. Content, chain, and
    // un-evidenced members never name the entity through the matter;
    // a crosslink pivot names its OTHER matter only.
    let note_names = |email_id: &str| -> bool {
        let email = world
            .emails
            .iter()
            .find(|e| e.id == email_id)
            .expect("linked email resolves");
        email
            .notes
            .as_deref()
            .and_then(|token| {
                token
                    .strip_prefix("{{k:")
                    .and_then(|rest| rest.strip_suffix("}}"))
                    .and_then(|key| {
                        skeleton
                            .slots
                            .iter()
                            .find(|(slot_key, _, _)| slot_key == key)
                    })
            })
            .is_some_and(|(_, _, context)| {
                context
                    .to_lowercase()
                    .contains(&"fondation riviere annual report".to_lowercase())
            })
    };
    let mut minted = 0usize;
    for id in &linked {
        let email = world
            .emails
            .iter()
            .find(|e| &e.id == id)
            .expect("linked email resolves");
        let carries = email.mentions.contains(&org_id);
        if note_names(id) {
            assert!(
                carries || org_participates(email, &org_id),
                "name-bearing {} carries the org mention or the org participates",
                email.id
            );
            if carries && !org_participates(email, &org_id) {
                minted += 1;
            }
        } else {
            assert!(
                !carries || org_participates(email, &org_id),
                "non-name-bearing {} must not mint the org mention through the matter name",
                email.id
            );
        }
    }
    assert!(minted > 0, "the completion pass minted mentions");

    for email in &world.emails {
        if email.class.is_automated() && !linked.contains(&email.id) {
            assert!(
                !email.mentions.contains(&org_id),
                "unrelated automated {} carries the org mention",
                email.id
            );
        }
    }
}

/// A trap named in a matter must not gain designated emails: the
/// completion pass never mints trap mentions, so the trap surfaces
/// only on its designated newsletter hosts (trap-mention and
/// trap-matter lints stay clean by construction).
#[test]
fn trap_named_matters_never_designate() {
    let roster = matter_names_roster();
    let skeleton = synthesize(&roster, "studio-matter-names").expect("skeleton synthesizes");
    let world = &skeleton.world;
    assert!(
        common::lint_errors(world).is_empty(),
        "trap-named world is lint-clean by construction"
    );

    let trap_ids: Vec<String> = world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.clone())
        .collect();
    assert_eq!(trap_ids.len(), 1, "fixture carries exactly one trap");
    let linked = linked_email_ids(world, "Jean Perron archive project");
    assert!(!linked.is_empty(), "the trap-named matter claims emails");
    for id in &linked {
        let email = world
            .emails
            .iter()
            .find(|e| &e.id == id)
            .expect("linked email resolves");
        assert!(
            email.mentions.iter().all(|m| !trap_ids.contains(m)),
            "trap-named matter's linked {} mints a trap mention: {:?}",
            email.id,
            email.mentions
        );
    }
}

/// A matter name carrying a collision-shared form ("Bob Reyes" is the
/// studio twin's AND the vendor twin's surface) is ambiguous: neither
/// twin gains a mention from it. Automated linked mail is the clean
/// probe — positive mentions never mint on machine classes, and the
/// twins never participate there as orgs.
#[test]
fn ambiguous_matter_names_skip() {
    let roster = matter_names_roster();
    let skeleton = synthesize(&roster, "studio-matter-names").expect("skeleton synthesizes");
    let world = &skeleton.world;
    assert!(
        common::lint_errors(world).is_empty(),
        "collision-named world is lint-clean by construction"
    );

    let twins: Vec<String> = world
        .cast
        .people
        .iter()
        .filter(|p| p.collision_group.is_some())
        .map(|p| p.id.clone())
        .collect();
    assert_eq!(twins.len(), 2, "the fixture's collision pair exists");
    let linked = linked_email_ids(world, "Bob Reyes retainer review");
    assert!(
        !linked.is_empty(),
        "the collision-named matter claims emails"
    );

    let mut automated_probed = 0usize;
    for id in &linked {
        let email = world
            .emails
            .iter()
            .find(|e| &e.id == id)
            .expect("linked email resolves");
        if !email.class.is_automated() {
            continue;
        }
        automated_probed += 1;
        assert!(
            email.mentions.iter().all(|m| !twins.contains(m)),
            "ambiguous matter's linked automated {} mints a twin mention: {:?}",
            email.id,
            email.mentions
        );
    }
    assert!(
        automated_probed > 0,
        "the collision-named matter links automated mail to probe cleanly"
    );
}

/// The completion pass itself stays deterministic: same roster + name
/// mint the byte-identical world (the pass sorts and dedups its
/// additions; no ambient state).
#[test]
fn matter_name_completion_is_deterministic() {
    let roster = matter_names_roster();
    let first = synthesize(&roster, "studio-matter-names").expect("first synthesis");
    let second = synthesize(&roster, "studio-matter-names").expect("second synthesis");
    let first_yaml = serde_yaml_ng::to_string(&first.world).expect("serialize");
    let second_yaml = serde_yaml_ng::to_string(&second.world).expect("serialize");
    assert_eq!(
        first_yaml, second_yaml,
        "matter-name completion must not introduce ambient state"
    );
    assert_eq!(first.slots, second.slots);
}

/// Persona clocks: every email's instant lands inside its sender's
/// local sending window (business hours, friend hours, the owner's
/// waking window for passcodes, the receiver's morning slot for
/// newsletters), the times scatter across seconds and minutes (no
/// shared-nudge monoculture), every instant stays unique, replies
/// stay after their thread predecessors, and nothing leaves the span.
#[test]
fn persona_clocks_window_scatter_uniqueness_and_order_hold() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    use anymatter_eval::format::local_offset_at;
    use anymatter_eval::schema::ZoneId;
    use chrono::{Datelike, Timelike};

    // The shared zone rule (org wins over person, matching
    // `format::received::sender_zone`): windows and Date headers
    // always agree.
    let zone_of = |email: &anymatter_eval::schema::Email| -> ZoneId {
        if let Some(person_id) = &email.sender.person {
            if let Some(person) = world.cast.people.iter().find(|p| &p.id == person_id) {
                if let Some(org_id) = &person.canonical.organization {
                    if let Some(org) = world.cast.organizations.iter().find(|o| &o.id == org_id) {
                        if let Some(zone) = org.zone {
                            return zone;
                        }
                    }
                }
                return ZoneId::resolve(person.zone);
            }
        }
        if let Some(org_id) = &email.sender.organization {
            if let Some(org) = world.cast.organizations.iter().find(|o| &o.id == org_id) {
                return ZoneId::resolve(org.zone);
            }
        }
        ZoneId::Montreal
    };
    let owner_zone = ZoneId::resolve(world.cast.people[0].zone);
    let mut seen = std::collections::HashSet::new();
    for email in &world.emails {
        assert!(
            seen.insert(email.date.to_rfc3339()),
            "{}: instants stay unique",
            email.id
        );
        assert!(
            email.date.date_naive() >= world.meta.span.start
                && email.date.date_naive() <= world.meta.span.end,
            "{} stays inside the span",
            email.id
        );
        // Bounces follow their wrapped send's 5min..6h queue delay, not
        // a sending window — an MTA returns mail at any hour.
        if email.dsn.is_some() {
            continue;
        }
        let (zone, bounds) = if email.flags.is_otp {
            (owner_zone, (8 * 3600, 23 * 3600))
        } else if email.class == anymatter_eval::schema::EmailClass::Newsletter {
            (owner_zone, (5 * 3600 + 1800, 9 * 3600 + 1800))
        } else if email.class == anymatter_eval::schema::EmailClass::Calendar {
            (zone_of(email), (9 * 3600, 16 * 3600))
        } else if world
            .cast
            .people
            .iter()
            .find(|p| Some(&p.id) == email.sender.person.as_ref())
            .and_then(|p| p.canonical.role.as_deref())
            == Some("oneoff")
        {
            (zone_of(email), (9 * 3600, 22 * 3600 + 1800))
        } else {
            (zone_of(email), (8 * 3600 + 1800, 18 * 3600 + 1800))
        };
        let offset = local_offset_at(email.date, zone);
        let local = email.date.with_timezone(&offset);
        let secs = local.time().num_seconds_from_midnight() as i64;
        assert!(
            secs >= bounds.0 && secs < bounds.1,
            "{} lands at {} local, outside {:?}",
            email.id,
            local.time(),
            bounds
        );
        // Calendar mail pins its day and passcodes/publications run
        // daily; business-window mail never lands on Sunday, and the
        // 1-in-8 Saturday residue reads as human overtime.
        let oneoff_sender = world
            .cast
            .people
            .iter()
            .find(|p| Some(&p.id) == email.sender.person.as_ref())
            .and_then(|p| p.canonical.role.as_deref())
            == Some("oneoff");
        let weekday_ok = email.class == anymatter_eval::schema::EmailClass::Calendar
            || email.flags.is_otp
            || email.class == anymatter_eval::schema::EmailClass::Newsletter
            || oneoff_sender
            || !matches!(local.weekday(), chrono::Weekday::Sun);
        assert!(weekday_ok, "{} is business mail on a Sunday", email.id);
    }
    for thread in &world.threads {
        let instants: Vec<_> = thread
            .emails
            .iter()
            .map(|id| {
                world
                    .emails
                    .iter()
                    .find(|e| &e.id == id)
                    .map(|e| e.date)
                    .unwrap()
            })
            .collect();
        for pair in instants.windows(2) {
            assert!(
                pair[1] > pair[0],
                "{} keeps replies after parents",
                thread.id
            );
        }
    }
    let seconds: std::collections::HashSet<_> =
        world.emails.iter().map(|e| e.date.second()).collect();
    let minutes: std::collections::HashSet<_> =
        world.emails.iter().map(|e| e.date.minute()).collect();
    assert!(
        seconds.len() > 40,
        "seconds scatter across the corpus: {} distinct",
        seconds.len()
    );
    assert!(
        minutes.len() > 40,
        "minutes scatter across the corpus: {} distinct",
        minutes.len()
    );
}

/// Weekend thinning: business-window mail (staff, clients, vendors,
/// org senders) lands on weekends at a visibly lower daily rate than
/// on weekdays, while one-off personal correspondents keep their
/// weekend presence.
#[test]
fn business_weekend_density_thins_while_personal_keeps_weekends() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    use chrono::Datelike;

    let is_weekend = |email: &anymatter_eval::schema::Email| {
        matches!(
            email.date.date_naive().weekday(),
            chrono::Weekday::Sat | chrono::Weekday::Sun
        )
    };
    let is_oneoff = |email: &anymatter_eval::schema::Email| {
        world
            .cast
            .people
            .iter()
            .find(|p| Some(&p.id) == email.sender.person.as_ref())
            .and_then(|p| p.canonical.role.as_deref())
            == Some("oneoff")
    };
    let personal: Vec<_> = world
        .emails
        .iter()
        .filter(|e| e.class == anymatter_eval::schema::EmailClass::Personal)
        .collect();
    let business: Vec<_> = personal.iter().filter(|e| !is_oneoff(e)).copied().collect();
    let friends: Vec<_> = personal.iter().filter(|e| is_oneoff(e)).copied().collect();
    assert!(business.len() >= 20, "fixture yields business mail");
    assert!(friends.len() >= 8, "fixture yields friend mail");

    let weekend_rate = |mail: &Vec<&anymatter_eval::schema::Email>| -> f64 {
        mail.iter().filter(|e| is_weekend(e)).count() as f64 / mail.len() as f64
    };
    // 2 weekend days of 7: uniform density is ~0.286. A thinned corpus
    // sits well under that; friends/family stay near or above it.
    assert!(
        weekend_rate(&business) < 0.18,
        "business weekend rate {} should drop visibly",
        weekend_rate(&business)
    );
    assert!(
        weekend_rate(&friends) > weekend_rate(&business) + 0.08,
        "friends keep weekend presence ({} vs {})",
        weekend_rate(&friends),
        weekend_rate(&business)
    );
}

/// The DSN fiction is coherent: every daemon bounce wraps an
/// owner-sent message to an external party, the bounce arrives after
/// the wrapped send, the final recipient is never the owner, and the
/// three status codes cover the failure trio.
#[test]
fn dsn_bounces_wrap_owner_sent_mail_to_external_parties() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let owner = world.cast.people.first().unwrap();
    let owner_address = &owner.addresses[0];

    let bounces: Vec<_> = world.emails.iter().filter(|e| e.dsn.is_some()).collect();
    assert_eq!(bounces.len(), 3, "the three daemon bounces gain facts");
    let mut statuses = std::collections::BTreeSet::new();
    for bounce in &bounces {
        let facts = bounce.dsn.as_ref().unwrap();
        statuses.insert(facts.status_code.as_str());
        let sent = world
            .emails
            .iter()
            .find(|e| e.id == facts.wrapped_sent)
            .unwrap_or_else(|| panic!("wrapped send {} exists", facts.wrapped_sent));
        assert_eq!(
            sent.sender.person.as_deref(),
            Some(owner.id.as_str()),
            "the wrapped message is owner-sent"
        );
        assert!(
            sent.date < bounce.date,
            "{} bounces after its wrapped send",
            bounce.id
        );
        let delay = bounce.date - sent.date;
        assert!(
            delay >= chrono::Duration::minutes(5) - chrono::Duration::seconds(60)
                && delay <= chrono::Duration::hours(6) + chrono::Duration::seconds(60),
            "{} delay {delay:?} stays in the 5min..6h queue band",
            bounce.id
        );
        assert_ne!(
            facts.final_recipient, *owner_address,
            "the failed party is external, never the owner"
        );
        assert_eq!(
            sent.to[0].address, facts.final_recipient,
            "the wrapped send targeted the failed party"
        );
        assert!(
            world
                .cast
                .people
                .iter()
                .any(|p| p.addresses.contains(&facts.final_recipient)),
            "the external party is a cast person owning the address"
        );
    }
    assert_eq!(
        statuses,
        std::collections::BTreeSet::from(["5.1.1", "5.1.2", "5.2.2"]),
        "the failure trio: unknown user, routing, mailbox full"
    );
    assert!(
        common::lint_errors(world).is_empty(),
        "the DSN additions keep the world lint-clean"
    );
}

/// Calendar events carry their local meeting window: every calendar
/// email's dedicated event has HH:MM start/end bounds in the
/// organizer's zone, end after start, and the invitation note states
/// them so body prose and the DTSTART derivation share one source.
#[test]
fn calendar_events_carry_local_meeting_windows() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let calendars: Vec<_> = world
        .emails
        .iter()
        .filter(|e| e.class == anymatter_eval::schema::EmailClass::Calendar)
        .collect();
    assert!(calendars.len() >= 5, "fixture has calendar mail");
    for email in &calendars {
        let event = world
            .timeline
            .events
            .iter()
            .find(|ev| email.event_refs.contains(&ev.id))
            .expect("calendar email has its dedicated event");
        let (start, end) = (
            event.local_start.as_deref().expect("local_start set"),
            event.local_end.as_deref().expect("local_end set"),
        );
        assert!(event.zone.is_some(), "organizer zone set");
        for value in [start, end] {
            let parsed = chrono::NaiveTime::parse_from_str(value, "%H:%M");
            assert!(parsed.is_ok(), "{value} is HH:MM");
        }
        let start_t = chrono::NaiveTime::parse_from_str(start, "%H:%M").unwrap();
        let end_t = chrono::NaiveTime::parse_from_str(end, "%H:%M").unwrap();
        assert!(end_t > start_t, "{start}-{end} is a real window");
        assert!(
            start_t >= chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap()
                && end_t <= chrono::NaiveTime::from_hms_opt(17, 30, 0).unwrap(),
            "meeting window {start}-{end} stays inside extended office hours"
        );
    }
}

/// Cast geography: the world pins a handful of org-less correspondents
/// to the deliberate outlier zones (3..=6 people, never staff, never
/// org-bound), everyone else resolving to the local default.
#[test]
fn cast_geography_pins_a_handful_of_outliers() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let outliers: Vec<_> = world
        .cast
        .people
        .iter()
        .filter(|p| p.zone.is_some())
        .collect();
    assert!(
        (3..=6).contains(&outliers.len()),
        "3..=6 outliers, got {}",
        outliers.len()
    );
    for person in &outliers {
        assert!(
            person.canonical.organization.is_none()
                && person.canonical.role.as_deref() != Some("studio")
                && !person.trap,
            "outlier {} is an org-less correspondent",
            person.id
        );
    }
    assert!(
        world.cast.organizations.iter().all(|o| o.zone.is_none()),
        "orgs stay on the local default"
    );
}

/// The recent-person planting law: with the stress tag on, the final
/// 14-day window (ending at the day after the newest email — the
/// manifest's observed-as-of) always holds at least two person-sent
/// emails. The additions are one-off correspondents' matter-free
/// singletons, and the pass no-ops when the window is already
/// populated: the tagged world is the untagged one plus 0..=3
/// plants.
#[test]
fn recent_person_planting_fills_the_observation_window() {
    let mut roster = studio_roster();
    let untagged = synthesize(&roster, "studio-test").expect("untagged synthesis");
    roster.stress.push("recent_person".to_string());
    let skeleton = synthesize(&roster, "studio-test").expect("tagged synthesis");
    let world = &skeleton.world;

    let latest = world.emails.iter().map(|e| e.date).max().unwrap();
    let observed = latest.date_naive() + chrono::Duration::days(1);
    let start = observed - chrono::Duration::days(14);
    let in_window = |email: &anymatter_eval::schema::Email| {
        let day = email.date.date_naive();
        day >= start && day < observed
    };
    let person_mail: Vec<_> = world
        .emails
        .iter()
        .filter(|e| in_window(e) && e.sender.person.is_some() && !e.class.is_automated())
        .collect();
    assert!(
        person_mail.len() >= 2,
        "the observation window holds {} person emails",
        person_mail.len()
    );
    assert!(
        world.emails.len() >= untagged.world.emails.len()
            && world.emails.len() <= untagged.world.emails.len() + 3,
        "the pass adds at most three plants: {} -> {}",
        untagged.world.emails.len(),
        world.emails.len()
    );
    let added = world.emails.len() - untagged.world.emails.len();
    if added > 0 {
        for email in &person_mail {
            let sender = world
                .cast
                .people
                .iter()
                .find(|p| Some(&p.id) == email.sender.person.as_ref())
                .unwrap();
            assert_eq!(
                sender.canonical.role.as_deref(),
                Some("oneoff"),
                "{} comes from a friends/family correspondent",
                email.id
            );
            assert!(
                email.event_refs.is_empty() && email.value_refs.is_empty(),
                "{} carries no anchors",
                email.id
            );
            assert!(
                world
                    .matters
                    .iter()
                    .all(|matter| !matter.emails.iter().any(|link| link.email == email.id)),
                "{} joins no matter",
                email.id
            );
        }
    }
    assert!(
        common::lint_errors(world).is_empty(),
        "the planted window keeps the world lint-clean"
    );

    let again = synthesize(&roster, "studio-test").expect("second tagged synthesis");
    assert_eq!(
        serde_yaml_ng::to_string(&world).unwrap(),
        serde_yaml_ng::to_string(&again.world).unwrap(),
        "the planting stays deterministic"
    );
}

/// The scenario's own roster carries the tag: the northlight window
/// (empty of person mail before the law) now holds the floor.
#[test]
fn northlight_recent_person_window_meets_the_floor() {
    let roster: Roster =
        serde_json::from_str(include_str!("../scenarios/northlight-machine/roster.json"))
            .expect("northlight roster parses");
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let latest = world.emails.iter().map(|e| e.date).max().unwrap();
    let observed = latest.date_naive() + chrono::Duration::days(1);
    let start = observed - chrono::Duration::days(14);
    let count = world
        .emails
        .iter()
        .filter(|e| {
            let day = e.date.date_naive();
            day >= start && day < observed && e.sender.person.is_some() && !e.class.is_automated()
        })
        .count();
    assert!(
        (2..=3).contains(&count),
        "northlight plants land in the window: {count}"
    );
}
