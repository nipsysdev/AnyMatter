//! Date rendering: the single conversion point from a world instant to
//! an RFC 5322 date-time header. Each sending domain keeps one stable
//! home timezone (pure hash of the domain, no DST, no wall-clock).

use crate::generate::stable_hash;
use chrono::{DateTime, FixedOffset, Utc};

/// Dense clusters around European and North-American office zones plus
/// one rare outlier, as (seconds-east, weight).
const ZONE_TABLE: [(i32, u64); 5] = [
    (3600, 30),   // +0100
    (7200, 25),   // +0200
    (-18000, 25), // -0500
    (-28800, 15), // -0800
    (19800, 5),   // +0530
];

/// The home timezone offset of a sending domain. Same domain, same
/// offset, always.
pub fn domain_offset(domain: &str) -> FixedOffset {
    let total: u64 = ZONE_TABLE.iter().map(|(_, weight)| *weight).sum();
    let mut slot = stable_hash(&["home-zone", domain]) % total;
    for &(seconds, weight) in &ZONE_TABLE {
        if slot < weight {
            return FixedOffset::east_opt(seconds).expect("table offsets are in range");
        }
        slot -= weight;
    }
    unreachable!("weights sum to the table total");
}

/// `Thu, 10 Sep 2026 02:52:28 +0200` — day-of-week included and
/// correct by construction (chrono derives it from the local date).
pub fn rfc5322_date(instant: DateTime<Utc>, sender_domain: &str) -> String {
    instant
        .with_timezone(&domain_offset(sender_domain))
        .format("%a, %d %b %Y %H:%M:%S %z")
        .to_string()
}
