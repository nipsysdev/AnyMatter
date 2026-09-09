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
/// construction.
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
        if automated {
            *per_address
                .entry(email.sender.address.as_str())
                .or_default() += 1;
        }
    }
    let worst = per_address.values().copied().max().unwrap_or(0);
    assert!(
        worst <= 4,
        "org address carries {worst} service emails (cap 4): {per_address:?}"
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
/// target 46 lands exactly on that edge — 49 automated of 136 total
/// (0.360, a hair over the 0.36 floor), while 49/138 for the simulated
/// chain sits below it. The estimate alone mints the 3 French chains
/// the roster predicts (ceil(46·0.09)=5 emails → 3 threads, under the
/// 2-per-francophone cap), so zero completion chains may appear.
#[test]
fn french_share_completion_stops_at_the_automated_floor() {
    let mut roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    roster.target_emails = 46;
    let skeleton = synthesize(&roster, "thin-automated-edge").expect("edge roster synthesizes");
    let world = &skeleton.world;
    assert!(
        common::lint_errors(world).is_empty(),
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
    assert!(
        automated as f64 / ((total + 2) as f64) < floor,
        "one more personal chain would break the floor: {}/{} < {floor} must hold",
        automated,
        total + 2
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
        fr_chains, 3,
        "only the 3 estimate chains exist — the completion pass added none"
    );

    // Attribution: a mintable candidate existed (volume under the
    // per-sender cap and a passing top-10 simulation), so the automated
    // floor is what stopped the pass — not exhausted candidates.
    let volumes = sender_volumes(world);
    let cap = world.meta.calibration.top10_sender_share.max;
    let mintable = francophone_candidates(world).iter().any(|person| {
        let volume = volumes
            .get(person.addresses[0].as_str())
            .copied()
            .unwrap_or(0);
        if volume >= 6 {
            return false;
        }
        let mut simulated = volumes.clone();
        *simulated.entry(person.addresses[0].as_str()).or_default() += 2;
        let mut values: Vec<usize> = simulated.values().copied().collect();
        values.sort_unstable_by(|a, b| b.cmp(a));
        let top10: usize = values.iter().take(10).sum();
        top10 as f64 / ((total + 2) as f64) <= cap
    });
    assert!(
        mintable,
        "a francophone candidate was available under both caps, so the automated floor stopped the pass"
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
    assert!(
        common::lint_errors(world).is_empty(),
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
