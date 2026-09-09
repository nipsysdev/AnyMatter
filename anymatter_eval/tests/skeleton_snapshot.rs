use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use std::fs;
use std::path::PathBuf;

const PINNED_WORLD: &str = include_str!("fixtures/skeleton-northlight.yaml");
const PINNED_SLOTS: &str = include_str!("fixtures/skeleton-northlight-slots.json");

fn northlight_roster() -> Roster {
    serde_json::from_str(include_str!("../scenarios/northlight-machine/roster.json"))
        .expect("northlight-machine roster parses")
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The refactor acceptance bar: the deterministic skeleton minted from
/// the scenario's roster is pinned byte-for-byte — world YAML and the
/// fill-slot list (order + contexts included). Any structural change,
/// intentional or accidental, shows up here as a diff. Regenerate
/// deliberately with `UPDATE_SNAPSHOT=1 cargo test --test
/// skeleton_snapshot`, then review the fixture diff as the change's
/// statement of effect.
#[test]
fn skeleton_output_is_byte_pinned() {
    let skeleton =
        synthesize(&northlight_roster(), "northlight-machine").expect("skeleton synthesizes");
    let world_yaml = serde_yaml_ng::to_string(&skeleton.world).expect("world serializes");
    let slots_json = serde_json::to_string_pretty(&skeleton.slots).expect("slots serialize");

    if std::env::var("UPDATE_SNAPSHOT").is_ok() {
        fs::write(fixture_dir().join("skeleton-northlight.yaml"), &world_yaml)
            .expect("write world fixture");
        fs::write(
            fixture_dir().join("skeleton-northlight-slots.json"),
            &slots_json,
        )
        .expect("write slots fixture");
        panic!("snapshot regenerated — review the fixture diff before committing");
    }

    assert_eq!(
        world_yaml, PINNED_WORLD,
        "skeleton world drifted from the pinned snapshot"
    );
    assert_eq!(
        slots_json, PINNED_SLOTS,
        "fill slots (keys, kinds, order, contexts) drifted from the pinned snapshot"
    );
}
