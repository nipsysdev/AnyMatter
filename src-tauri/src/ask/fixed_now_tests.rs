use super::*;

// ---- clock pin ----

/// RFC 3339 pins resolve to exact unix instants: offsets and fractions denote the same
/// instant as their UTC spelling; impossible dates reject.
#[test]
fn rfc3339_pins_parse_to_exact_unix_instants() {
    assert_eq!(parse_rfc3339_unix("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_rfc3339_unix("2025-02-19T21:20:00Z"),
        Some(1_740_000_000)
    );
    assert_eq!(
        parse_rfc3339_unix("2026-03-13T00:00:00Z"),
        Some(1_773_360_000)
    );
    assert_eq!(
        parse_rfc3339_unix("2026-03-13T01:30:00+01:30"),
        parse_rfc3339_unix("2026-03-13T00:00:00Z")
    );
    assert_eq!(
        parse_rfc3339_unix("2026-03-12T23:45:00-00:15"),
        parse_rfc3339_unix("2026-03-13T00:00:00Z")
    );
    assert_eq!(
        parse_rfc3339_unix("2025-02-19t21:20:00.123z"),
        parse_rfc3339_unix("2025-02-19T21:20:00Z")
    );
    // 2024 is a leap year; 2025 is not.
    assert_eq!(
        parse_rfc3339_unix("2024-02-29T00:00:00Z"),
        Some(1_709_164_800)
    );
    // The calendar ceiling: no i64-day overflow on the last representable four-digit year.
    assert_eq!(
        parse_rfc3339_unix("9999-12-31T23:59:59Z"),
        Some(253_402_300_799)
    );
    // The largest zone offset denotes the same instant as its UTC spelling.
    assert_eq!(
        parse_rfc3339_unix("2026-03-13T14:00:00+14:00"),
        parse_rfc3339_unix("2026-03-13T00:00:00Z")
    );
    for raw in [
        "2025-02-29T00:00:00Z",
        "2026-13-01T00:00:00Z",
        "2026-03-32T00:00:00Z",
        "2026-03-13T24:00:00Z",
        "2026-03-13T00:60:00Z",
        "2026-03-13",
        "2026-03-13T00:00:00",
        "2026-3-13T00:00:00Z",
        "yesterday",
        "",
    ] {
        assert_eq!(parse_rfc3339_unix(raw), None, "{raw} must not pin");
    }
    // Hostile multi-byte shapes must reject, never panic a slice.
    for raw in [
        "2026-03-13T00:00:0\u{a0}Z",
        "2026-03-13T00:00:00.\u{fffd}Z",
        "20\u{fffd}6-03-13T00:00:00Z",
    ] {
        assert_eq!(parse_rfc3339_unix(raw), None, "{raw:?} must not pin");
    }
}

/// A parseable ANYMATTER_FIXED_NOW pins the exact instant; an absent or garbage value falls
/// back to wall time without panicking. One sequential test (shared process environment);
/// the guard restores the environment even on panic.
#[test]
fn fixed_now_env_pins_or_falls_back_to_wall_clock() {
    let _restore = FixedNowGuard::absent();
    let before = wall_now_unix();
    let wall = ask_now_unix();
    let after = wall_now_unix();
    assert!(
        wall >= before && wall <= after,
        "absent env reads wall clock"
    );

    std::env::set_var(FIXED_NOW_ENV, "2026-03-13T00:00:00Z");
    assert_eq!(ask_now_unix(), 1_773_360_000);

    // Trailing shell whitespace must not silently degrade a pin to wall clock.
    std::env::set_var(FIXED_NOW_ENV, "  2026-03-13T00:00:00Z \n");
    assert_eq!(ask_now_unix(), 1_773_360_000);

    std::env::set_var(FIXED_NOW_ENV, "not a timestamp");
    let before = wall_now_unix();
    let wall = ask_now_unix();
    let after = wall_now_unix();
    assert!(
        wall >= before && wall <= after,
        "garbage env falls back to wall clock, no panic"
    );
}
