use anymatter_eval::expand2::skeleton::synthesize;
use anymatter_eval::expand2::Roster;
use anymatter_eval::lint;

/// The v2 contract test: the deterministic skeleton — no model calls —
/// must already be a lint-clean world. Placeholders satisfy every
/// length/format check by construction.
#[test]
fn skeleton_is_lint_clean_without_any_model_call() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-v2").expect("skeleton synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| format!("{} {}: {}", f.severity.as_str(), f.check, f.message))
        .collect();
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
    let skeleton = synthesize(&roster, "studio-v2").expect("skeleton synthesizes");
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

/// Live-run shapes the cozy fixture lacks: a trap marked as a client (and
/// first in the list), and two unrelated people sharing initials. Traps
/// must never surface as correspondents, and Initials aliases only mint
/// when unique across the cast.
#[test]
fn edge_roster_traps_stay_out_of_mail_and_initials_stay_unique() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-edge.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-edge").expect("edge skeleton synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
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
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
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
}
