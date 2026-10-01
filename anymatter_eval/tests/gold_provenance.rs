use std::path::Path;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use anymatter_eval::parse_world;

/// The rulebook gold is regen-stable: re-minting the skeleton from the
/// committed roster.json must reproduce the committed scenario
/// world.yaml's matters section exactly. The gold layer is authored
/// data (the locked email-by-email rulings applied as a typed pass at
/// the end of synthesize) — a regen that reverts to the six-matter
/// mint, or drifts from the committed answer key in any membership,
/// fails here instead of silently wiping the recalibration.
#[test]
fn recalibrated_gold_reproduces_from_roster_json() {
    let roster: Roster =
        serde_json::from_str(include_str!("../scenarios/northlight-machine/roster.json"))
            .expect("northlight-machine roster parses");
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");

    let world_yaml = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine/world.yaml"),
    )
    .expect("scenario world.yaml readable");
    let committed = parse_world(&world_yaml).expect("scenario world.yaml parses");

    assert_eq!(
        skeleton.world.matters, committed.matters,
        "skeleton regen no longer reproduces the recalibrated gold"
    );
}
