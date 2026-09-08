use anymatter_eval::census::{self, Census, PlanLine};
use anymatter_eval::parse_world;
use anymatter_eval::schema::EmailClass;

const MINIMAL: &str = include_str!("fixtures/minimal.yaml");

fn line(address: &str, class: &str, count: u64) -> PlanLine {
    PlanLine {
        address: address.to_string(),
        class: class.to_string(),
        count,
    }
}

#[test]
fn unknown_plan_classes_skip_and_fail_instead_of_panicking() {
    let world = parse_world(MINIMAL).expect("minimal fixture parses");
    let plan = vec![
        line("deals@shop.example", "spam", 3),
        line("bullets@shop.example", "marketing", 2),
        line("news@shop.example", "newsletter", 1),
    ];

    let projected = Census::of(&world, &plan);

    assert_eq!(projected.total, 21, "only the valid line is projected");
    assert_eq!(
        projected.class_counts.get(&EmailClass::Newsletter),
        Some(&3),
        "2 authored newsletters + 1 planned"
    );

    let verdicts = census::verdicts(&world, &projected);
    let invalid = verdicts
        .iter()
        .find(|v| v.name == "plan-invalid")
        .expect("unknown classes must produce a plan-invalid verdict");
    assert!(!invalid.pass);
    assert!(
        invalid.detail.contains("spam") && invalid.detail.contains("marketing"),
        "verdict must list the bad classes: {}",
        invalid.detail
    );
}

#[test]
fn valid_plans_produce_no_plan_invalid_verdict() {
    let world = parse_world(MINIMAL).expect("minimal fixture parses");
    let plan = vec![line("news@shop.example", "newsletter", 2)];
    let projected = Census::of(&world, &plan);
    assert!(projected.skipped_lines.is_empty());
    assert!(census::verdicts(&world, &projected)
        .iter()
        .all(|v| v.name != "plan-invalid"));
}
