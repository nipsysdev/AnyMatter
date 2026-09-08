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
