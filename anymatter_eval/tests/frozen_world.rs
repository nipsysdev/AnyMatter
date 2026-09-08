mod common;

use anymatter_eval::census;
use anymatter_eval::lint;
use anymatter_eval::parse_world;

/// The frozen machine world must hold every enrichment axis the
/// eval-design review demanded (story #83), the lint gate, and the full
/// census. This is the ratchet: regeneration may move the numbers up,
/// never below these floors.
#[test]
fn frozen_northlight_machine_world_meets_every_acceptance_number() {
    let world =
        parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).expect("parses");

    // Gate: lint-clean with at most a handful of warnings by design.
    let findings = lint::run(&world);
    let errors = common::lint_errors(&world);
    assert!(errors.is_empty(), "frozen world lints clean: {errors:?}");
    let warnings = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .count();
    assert!(warnings <= 5, "warnings stay a handful: {warnings}");

    // Census: every calibration verdict passes (empty plan — the world
    // is frozen, nothing left to author).
    let projected = census::Census::of(&world, &[]);
    let verdicts = census::verdicts(&world, &projected);
    assert_eq!(verdicts.len(), 10, "the ten calibration verdicts");
    for verdict in &verdicts {
        assert!(
            verdict.pass,
            "census verdict {} fails: {}",
            verdict.name, verdict.detail
        );
    }

    // All nine structural axes plus the richness/taxonomy set.
    common::assert_enrichment_axes(&world);

    // The French question survived the fill verbatim.
    assert!(
        world
            .queries
            .iter()
            .any(|q| q.question.to_lowercase().starts_with("qui est ")),
        "the French question filled to its pinned pattern"
    );
}
