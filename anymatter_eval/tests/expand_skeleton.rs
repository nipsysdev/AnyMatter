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
