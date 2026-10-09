//! Date rendering: the single conversion point from a world instant
//! to an RFC 5322 date-time header, plus the corpus's hardcoded DST
//! rules. Zones come from the world's cast geography (persona/org
//! `zone` fields); worlds and call sites that predate geography fall
//! back to the dense local default, America/Montreal.

use crate::schema::ZoneId;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, Utc};

/// The local offset in force at an instant, from hardcoded DST rules
/// valid across the corpus span (2024-01-01..=2026-12-31) and well
/// beyond:
/// - North America: 2nd Sunday of March → 1st Sunday of November,
///   switching at 02:00 local.
/// - Europe: last Sunday of March → last Sunday of October, switching
///   at 01:00 UTC.
/// - Kolkata (+05:30) and Johannesburg (+02:00) stay fixed year-round.
pub fn local_offset_at(instant: DateTime<Utc>, zone: ZoneId) -> FixedOffset {
    let seconds = match zone {
        ZoneId::Kolkata => 19800,
        ZoneId::Johannesburg => 7200,
        ZoneId::Montreal => na_rule(instant, -18000, -14400),
        ZoneId::LosAngeles => na_rule(instant, -28800, -25200),
        ZoneId::London => eu_rule(instant, 0, 3600),
        ZoneId::Paris => eu_rule(instant, 3600, 7200),
    };
    FixedOffset::east_opt(seconds).expect("table offsets are in range")
}

/// Daylight time is in force between the 2nd Sunday of March and the
/// 1st Sunday of November. The transitions happen at 02:00 local
/// (02:00 standard time in spring, 02:00 daylight time in fall), so
/// the UTC instants derive by subtracting the offset in force at the
/// switch.
fn na_rule(instant: DateTime<Utc>, standard: i32, daylight: i32) -> i32 {
    let year = instant.year();
    let spring = nth_sunday(year, 3, 2)
        .and_hms_opt(offset_hour(standard), 0, 0)
        .unwrap();
    let fall = nth_sunday(year, 11, 1)
        .and_hms_opt(offset_hour(daylight), 0, 0)
        .unwrap();
    if instant.naive_utc() >= spring && instant.naive_utc() < fall {
        daylight
    } else {
        standard
    }
}

/// Daylight time is in force between the last Sunday of March and the
/// last Sunday of October, switching at 01:00 UTC in both directions.
fn eu_rule(instant: DateTime<Utc>, standard: i32, daylight: i32) -> i32 {
    let year = instant.year();
    let spring = last_sunday(year, 3).and_hms_opt(1, 0, 0).unwrap();
    let fall = last_sunday(year, 10).and_hms_opt(1, 0, 0).unwrap();
    if instant.naive_utc() >= spring && instant.naive_utc() < fall {
        daylight
    } else {
        standard
    }
}

/// The UTC hour of a 02:00-local switch under the given offset
/// (-0800 → 10:00Z, -0700 → 09:00Z, -0500 → 07:00Z, -0400 → 06:00Z,
/// +0100 → 01:00Z).
fn offset_hour(local_switch_offset: i32) -> u32 {
    (2 - local_switch_offset / 3600) as u32
}

/// The n-th Sunday of a month as a naive date.
fn nth_sunday(year: i32, month: u32, nth: u32) -> NaiveDate {
    let first = NaiveDate::from_ymd_opt(year, month, 1).unwrap();
    let first_sunday = 1 + (7 - first.weekday().num_days_from_sunday()) % 7;
    NaiveDate::from_ymd_opt(year, month, first_sunday + 7 * (nth - 1)).unwrap()
}

/// The last Sunday of a month as a naive date.
fn last_sunday(year: i32, month: u32) -> NaiveDate {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let last_day = NaiveDate::from_ymd_opt(next_year, next_month, 1)
        .unwrap()
        .pred_opt()
        .unwrap();
    last_day - chrono::Duration::days(last_day.weekday().num_days_from_sunday() as i64)
}

/// `Thu, 10 Sep 2026 02:52:28 +0200` — day-of-week included and
/// correct by construction (chrono derives it from the local date).
/// Takes a zone, or anything that converts into one: world code
/// passes `ZoneId`, legacy and hand-authored-world call sites pass a
/// sender domain, which resolves to the local default.
pub fn rfc5322_date(instant: DateTime<Utc>, zone: impl Into<ZoneId>) -> String {
    let zone = zone.into();
    instant
        .with_timezone(&local_offset_at(instant, zone))
        .format("%a, %d %b %Y %H:%M:%S %z")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
        chrono::Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    fn at_from(day: NaiveDate, hour: u32) -> DateTime<Utc> {
        chrono::Utc
            .with_ymd_and_hms(day.year(), day.month(), day.day(), hour, 0, 0)
            .unwrap()
    }

    #[test]
    fn montreal_switches_on_both_sides_of_every_boundary() {
        for year in 2024..=2026 {
            let spring = nth_sunday(year, 3, 2);
            let fall = nth_sunday(year, 11, 1);
            // EST (-0500) the day before each switch, EDT (-0400)
            // the day after spring, EST again after fall. Neighbors
            // via date arithmetic: the switch Sunday can be the 1st.
            let cases = [
                (at_from(spring.pred_opt().unwrap(), 12), -18000),
                (at_from(spring.succ_opt().unwrap(), 12), -14400),
                (at_from(fall.pred_opt().unwrap(), 12), -14400),
                (at_from(fall.succ_opt().unwrap(), 12), -18000),
            ];
            for (instant, want) in cases {
                assert_eq!(
                    local_offset_at(instant, ZoneId::Montreal).local_minus_utc(),
                    want,
                    "{instant}"
                );
            }
        }
    }

    #[test]
    fn los_angeles_switches_on_both_sides_of_every_boundary() {
        for year in 2024..=2026 {
            let spring = nth_sunday(year, 3, 2);
            let fall = nth_sunday(year, 11, 1);
            let cases = [
                (at_from(spring.pred_opt().unwrap(), 12), -28800),
                (at_from(spring.succ_opt().unwrap(), 12), -25200),
                (at_from(fall.pred_opt().unwrap(), 12), -25200),
                (at_from(fall.succ_opt().unwrap(), 12), -28800),
            ];
            for (instant, want) in cases {
                assert_eq!(
                    local_offset_at(instant, ZoneId::LosAngeles).local_minus_utc(),
                    want,
                    "{instant}"
                );
            }
        }
    }

    #[test]
    fn london_and_paris_switch_on_both_sides_of_every_boundary() {
        for year in 2024..=2026 {
            let spring = last_sunday(year, 3);
            let fall = last_sunday(year, 10);
            let cases = [
                (ZoneId::London, at_from(spring.pred_opt().unwrap(), 12), 0),
                (
                    ZoneId::London,
                    at_from(spring.succ_opt().unwrap(), 12),
                    3600,
                ),
                (ZoneId::London, at_from(fall.pred_opt().unwrap(), 12), 3600),
                (ZoneId::London, at_from(fall.succ_opt().unwrap(), 12), 0),
                (ZoneId::Paris, at_from(spring.pred_opt().unwrap(), 12), 3600),
                (ZoneId::Paris, at_from(spring.succ_opt().unwrap(), 12), 7200),
                (ZoneId::Paris, at_from(fall.pred_opt().unwrap(), 12), 7200),
                (ZoneId::Paris, at_from(fall.succ_opt().unwrap(), 12), 3600),
            ];
            for (zone, instant, want) in cases {
                assert_eq!(
                    local_offset_at(instant, zone).local_minus_utc(),
                    want,
                    "{zone:?} {instant}"
                );
            }
        }
    }

    #[test]
    fn kolkata_and_johannesburg_stay_fixed_year_round() {
        for instant in [
            at(2024, 1, 15, 0),
            at(2025, 7, 15, 12),
            at(2026, 12, 31, 23),
        ] {
            assert_eq!(
                local_offset_at(instant, ZoneId::Kolkata).local_minus_utc(),
                19800,
                "{instant}"
            );
            assert_eq!(
                local_offset_at(instant, ZoneId::Johannesburg).local_minus_utc(),
                7200,
                "{instant}"
            );
        }
    }

    #[test]
    fn boundary_instants_flip_exactly_at_the_switch_hour() {
        // Montreal 2025: DST starts 2025-03-09 07:00Z, ends
        // 2025-11-02 06:00Z. One second either side flips the offset.
        let spring = chrono::Utc.with_ymd_and_hms(2025, 3, 9, 7, 0, 0).unwrap();
        let fall = chrono::Utc.with_ymd_and_hms(2025, 11, 2, 6, 0, 0).unwrap();
        assert_eq!(
            local_offset_at(spring - chrono::Duration::seconds(1), ZoneId::Montreal)
                .local_minus_utc(),
            -18000
        );
        assert_eq!(
            local_offset_at(spring, ZoneId::Montreal).local_minus_utc(),
            -14400
        );
        assert_eq!(
            local_offset_at(fall - chrono::Duration::seconds(1), ZoneId::Montreal)
                .local_minus_utc(),
            -14400
        );
        assert_eq!(
            local_offset_at(fall, ZoneId::Montreal).local_minus_utc(),
            -18000
        );
        // Los Angeles 2025: DST starts 2025-03-09 10:00Z, ends
        // 2025-11-02 09:00Z (02:00 local under the -0700 daylight
        // offset).
        let spring = chrono::Utc.with_ymd_and_hms(2025, 3, 9, 10, 0, 0).unwrap();
        let fall = chrono::Utc.with_ymd_and_hms(2025, 11, 2, 9, 0, 0).unwrap();
        assert_eq!(
            local_offset_at(spring - chrono::Duration::seconds(1), ZoneId::LosAngeles)
                .local_minus_utc(),
            -28800
        );
        assert_eq!(
            local_offset_at(spring, ZoneId::LosAngeles).local_minus_utc(),
            -25200
        );
        assert_eq!(
            local_offset_at(fall - chrono::Duration::seconds(1), ZoneId::LosAngeles)
                .local_minus_utc(),
            -25200
        );
        assert_eq!(
            local_offset_at(fall, ZoneId::LosAngeles).local_minus_utc(),
            -28800
        );
    }

    #[test]
    fn rfc5322_date_takes_a_zone_or_a_domain() {
        let instant = at(2025, 1, 15, 23);
        assert_eq!(
            rfc5322_date(instant, ZoneId::Paris),
            "Thu, 16 Jan 2025 00:00:00 +0100"
        );
        // Domain strings keep the legacy signature: hand-authored
        // worlds resolve to the local default.
        assert_eq!(
            rfc5322_date(instant, "meridianbank.example"),
            "Wed, 15 Jan 2025 18:00:00 -0500"
        );
    }
}
