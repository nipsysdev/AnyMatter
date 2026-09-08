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

fn assert_line(got: &PlanLine, address: &str, class: &str, count: u64, context: &str) {
    assert_eq!(got.address, address, "address ({context})");
    assert_eq!(got.class, class, "class ({context})");
    assert_eq!(got.count, count, "count ({context})");
}

fn count_of(draws: &[&str], item: &str) -> usize {
    draws.iter().filter(|&&d| d == item).count()
}

/// parse_plan reads tab-separated `address\tclass\tcount` rows, skipping
/// blank lines and `#` comments; fields are trimmed and columns past the
/// third are ignored.
#[test]
fn parse_plan_reads_tsv_rows_and_skips_blanks_and_comments() {
    let text = concat!(
        "# planned batch\n",
        "\n",
        "deals@shop.example\ttransactional\t3\n",
        "news@shop.example \tnewsletter\t 2 \tignored\n",
    );
    let plan = census::parse_plan(text);
    assert_eq!(plan.len(), 2, "blank and comment rows are dropped");
    assert_line(
        &plan[0],
        "deals@shop.example",
        "transactional",
        3,
        "plain row",
    );
    assert_line(
        &plan[1],
        "news@shop.example",
        "newsletter",
        2,
        "fields trim, extra column ignores",
    );
}

/// Malformed rows degrade instead of erroring: missing columns become
/// empty strings and an unparseable count becomes 0. The row survives so
/// downstream census projection and the plan-invalid verdict can see it.
#[test]
fn parse_plan_degrades_malformed_rows_instead_of_dropping_them() {
    let text = concat!(
        "only-address\n",
        "addr@shop.example\tnot-a-count\n",
        "ok@shop.example\tnewsletter\t1\n",
    );
    let plan = census::parse_plan(text);
    assert_eq!(plan.len(), 3, "malformed rows are kept, never dropped");
    assert_line(
        &plan[0],
        "only-address",
        "",
        0,
        "tab-less row collapses into the address",
    );
    assert_line(
        &plan[1],
        "addr@shop.example",
        "not-a-count",
        0,
        "count parse failure",
    );
    assert_line(
        &plan[2],
        "ok@shop.example",
        "newsletter",
        1,
        "well-formed row",
    );
}

/// Empty or comment-only plan text yields an empty plan — no rows, no
/// panic.
#[test]
fn parse_plan_empty_text_yields_empty_plan() {
    assert!(census::parse_plan("").is_empty(), "empty text has no rows");
    assert!(
        census::parse_plan("# only comments\n\n   \n").is_empty(),
        "comment and whitespace-only text has no rows"
    );
}

/// exact_allocation distributes `count` draws so the output length is
/// exactly `count` and every item lands on floor(share*count) — when the
/// shares divide count evenly, the histogram reproduces exactly, with
/// copies grouped in input order.
#[test]
fn exact_allocation_matches_shares_when_integral() {
    let items = [("a", 0.5), ("b", 0.3), ("c", 0.2)];
    let out = census::exact_allocation(&items, 10);
    assert_eq!(out.len(), 10, "allocation length must equal count");
    assert_eq!(
        out,
        vec!["a", "a", "a", "a", "a", "b", "b", "b", "c", "c"],
        "integral shares reproduce the target histogram"
    );
}

/// When shares do not divide count evenly, floors are taken first and
/// each leftover goes to the largest fractional remainder — never more
/// than floor+1 per item, never more than count draws in total.
#[test]
fn exact_allocation_gives_leftovers_to_largest_remainders() {
    let items = [("a", 5.0), ("b", 3.0), ("c", 2.0)];
    let out = census::exact_allocation(&items, 7);
    // exact draw counts are [3.5, 2.1, 1.4]: floors [3, 2, 1], and the
    // single leftover belongs to "a" (largest fraction).
    assert_eq!(
        count_of(&out, "a"),
        4,
        "largest remainder wins the leftover"
    );
    assert_eq!(count_of(&out, "b"), 2, "floor of 2.1");
    assert_eq!(count_of(&out, "c"), 1, "floor of 1.4");
    assert_eq!(out.len(), 7, "no oversell: length stays at count");
}

/// A zero share-sum (e.g. an all-zero histogram) would turn normalized
/// shares into NaN; the allocator falls back to equal shares so it never
/// panics and still returns exactly `count` draws.
#[test]
fn exact_allocation_zero_total_falls_back_to_equal_shares() {
    let items = [("a", 0.0), ("b", 0.0)];
    let out = census::exact_allocation(&items, 5);
    assert_eq!(out.len(), 5, "fallback still allocates every draw");
    assert_eq!(
        count_of(&out, "a"),
        3,
        "equal shares split as evenly as usize allows"
    );
    assert_eq!(count_of(&out, "b"), 2);
}

/// Degenerate shapes stay exact: no items means nothing to allocate
/// (never a panic), count zero means an empty draw, and a lone item with
/// any positive share absorbs the whole count.
#[test]
fn exact_allocation_degenerate_shapes_stay_exact() {
    let none: [(&str, f64); 0] = [];
    assert!(
        census::exact_allocation(&none, 4).is_empty(),
        "no items -> no output"
    );
    assert!(
        census::exact_allocation(&[("only", 0.7)], 0).is_empty(),
        "count 0 -> no output"
    );
    assert_eq!(
        census::exact_allocation(&[("only", 0.7)], 4),
        vec!["only"; 4],
        "single item takes the full count"
    );
}

/// A zero-share item never draws while a positive-share item absorbs
/// everything — zero means zero, not "at least one".
#[test]
fn exact_allocation_zero_share_item_gets_nothing() {
    let out = census::exact_allocation(&[("a", 1.0), ("b", 0.0)], 3);
    assert_eq!(
        count_of(&out, "a"),
        3,
        "the whole-share item absorbs all draws"
    );
    assert_eq!(count_of(&out, "b"), 0, "zero share draws nothing");
}
