mod common;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use anymatter_eval::lint;

fn northlight_roster() -> Roster {
    serde_json::from_str(include_str!("../scenarios/northlight-machine/roster.json"))
        .expect("northlight-machine roster parses")
}

/// Zero-API preview of the live regeneration: the deterministic skeleton
/// minted from the scenario's own roster must already be lint-clean and
/// close every enrichment axis, so the live fill call only has to write
/// prose. If this fails, the regen fails — fix the generator, not the
/// world.
#[test]
fn northlight_roster_skeleton_closes_every_axis_and_lints_clean() {
    let roster = northlight_roster();
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");
    let errors = common::lint_errors(&skeleton.world);
    assert!(
        errors.is_empty(),
        "northlight skeleton is lint-clean: {errors:?}"
    );
    let warnings = lint::run(&skeleton.world)
        .into_iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .count();
    assert!(
        warnings <= 5,
        "skeleton warnings stay a handful by construction: {warnings}"
    );

    common::assert_enrichment_axes(&skeleton.world);
    assert!(
        skeleton.slots.iter().any(|(_, kind, _)| kind == "question"),
        "the French question's text is a fill slot"
    );
}
