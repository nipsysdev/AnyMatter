//! Persona clocks: the finalization layer that turns the day-level
//! date walk into wall-clock-realistic instants. DateMint owns WHICH
//! day an email lands on (thread clustering, service rhythm, span
//! coverage); this pass owns the time of day — each email's day is
//! projected into its sender's local sending window, converted
//! local→UTC with DST-correct offsets, and kept unique and
//! thread-ordered by construction.

use super::hash_seed;
use crate::format::dates::local_offset_at;
use crate::schema::{Email, EmailClass, World, ZoneId};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use std::collections::HashMap;

/// Multi-part hash seed: parts joined by a separator no seed key
/// contains, so ("a", "b") and ("ab", "") never collide.
fn seed_of(parts: &[&str]) -> u64 {
    let joined = parts.join("\u{1f}");
    hash_seed(&joined)
}

/// Local sending windows, in seconds past local midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendWindow {
    /// Business personas and every org sender: work hours, weekdays.
    Business,
    /// Friends and family (one-off personal correspondents): any day.
    FriendsFamily,
    /// OTP and service codes: inside the mailbox owner's waking hours.
    OtpWaking,
    /// Newsletters and digests: the receiver's local morning slot.
    MorningSlot,
    /// Calendar mail: office hours capped at 16:00 local so the
    /// instant never rolls into the next UTC day in any supported
    /// zone — the invite's own timeline event is dated relative to
    /// its email's day.
    Calendar,
}

impl SendWindow {
    fn bounds(self) -> (u32, u32) {
        match self {
            SendWindow::Business => (8 * 3600 + 1800, 18 * 3600 + 1800),
            SendWindow::FriendsFamily => (9 * 3600, 22 * 3600 + 1800),
            SendWindow::OtpWaking => (8 * 3600, 23 * 3600),
            SendWindow::MorningSlot => (5 * 3600 + 1800, 9 * 3600 + 1800),
            SendWindow::Calendar => (9 * 3600, 16 * 3600),
        }
    }

    /// Only the business window thins on weekends; friends, family,
    /// passcodes, and morning publications keep weekend presence.
    /// Calendar mail never moves days at all (see `finalize_instant`).
    fn thins_weekends(self) -> bool {
        matches!(self, SendWindow::Business)
    }
}

/// The window an email lands in, from world truth only: OTP flags
/// first, then calendar-class mail (office hours, day pinned), then
/// newsletter-class mail (the publication morning slot), then the
/// sender's shape — org senders are business infrastructure, humans
/// split by role (one-offs are personal contacts; staff, clients, and
/// vendors work office hours).
fn window_of(world: &World, email: &Email) -> SendWindow {
    if email.flags.is_otp {
        return SendWindow::OtpWaking;
    }
    if email.class == EmailClass::Calendar {
        return SendWindow::Calendar;
    }
    if email.class == EmailClass::Newsletter {
        return SendWindow::MorningSlot;
    }
    if email.sender.person.is_some() {
        let oneoff = world
            .cast
            .people
            .iter()
            .find(|p| Some(&p.id) == email.sender.person.as_ref())
            .and_then(|p| p.canonical.role.as_deref())
            .is_some_and(|role| role == "oneoff");
        return if oneoff {
            SendWindow::FriendsFamily
        } else {
            SendWindow::Business
        };
    }
    SendWindow::Business
}

/// The home zone of an email's sender, shared with the emission
/// layer's Date header so windows and headers can never disagree: a
/// persona's organization wins when they have one, else the person's
/// own zone; org senders carry the org zone; the local default
/// otherwise. See `format::received::sender_zone`.
pub(super) use crate::format::received::sender_zone;

pub(super) fn org_zone(world: &World, org_id: &str) -> ZoneId {
    org_zone_opt(world, org_id).unwrap_or(ZoneId::Montreal)
}

fn org_zone_opt(world: &World, org_id: &str) -> Option<ZoneId> {
    world
        .cast
        .organizations
        .iter()
        .find(|org| org.id == org_id)
        .and_then(|org| org.zone)
}

fn owner_zone(world: &World) -> ZoneId {
    world
        .cast
        .people
        .first()
        .and_then(|owner| owner.zone)
        .unwrap_or(ZoneId::Montreal)
}

/// A weekend landing for weekday-thinned windows moves to the next
/// weekday, except one Saturday in eight stays put — a thin residue of
/// weekend business mail reads human; none at all reads synthetic.
fn push_off_weekend(day: NaiveDate, window: SendWindow, seed_key: &str) -> NaiveDate {
    if !window.thins_weekends() {
        return day;
    }
    match day.weekday() {
        chrono::Weekday::Sat => {
            if seed_of(&["clock-sat-keep", seed_key]).is_multiple_of(8) {
                day
            } else {
                day + chrono::Duration::days(2)
            }
        }
        chrono::Weekday::Sun => day + chrono::Duration::days(1),
        _ => day,
    }
}

/// Project one day into a local window: hash-seeded hour, minute, and
/// second inside the bounds, expressed in `zone`, returned as UTC.
/// When the day is the span's last (`utc_day_cap` set), the window's
/// evening end is trimmed so the local wall time still converts into
/// that same UTC day — a local wall time L maps to the same UTC day
/// exactly while `L` stays at or below `86_400 + offset`, so western
/// zones lose their late evening and eastern zones lose nothing.
fn project(
    day: NaiveDate,
    window: SendWindow,
    zone: ZoneId,
    seed_key: &str,
    utc_day_cap: bool,
) -> DateTime<Utc> {
    let (start, end) = window.bounds();
    let mut effective_end = end;
    if utc_day_cap {
        let offset =
            local_offset_at(day.and_hms_opt(12, 0, 0).unwrap().and_utc(), zone).local_minus_utc();
        // Local seconds that keep the instant inside the same UTC
        // day, less a minute of headroom for ordering nudges.
        let same_day_local = (86_400 + offset).max(60) as u32 - 60;
        effective_end = effective_end.min(same_day_local);
    }
    let span = (effective_end.saturating_sub(start).max(1)) as u64;
    let offset_secs = (seed_of(&["clock", seed_key]) % span) as u32;
    let local =
        day.and_hms_opt(0, 0, 0).unwrap() + chrono::Duration::seconds((start + offset_secs) as i64);
    local_to_utc(local, zone)
}

/// Naive local → UTC under the hardcoded DST rules. Two passes: the
/// offset looked up under the first estimate usually confirms itself;
/// when it does not (the instant sits inside a transition hour), the
/// second offset wins. Corpus windows span 05:30–23:00 local and every
/// rule switches between 01:00 and 03:00, so a windowed wall time is
/// never actually ambiguous.
fn local_to_utc(local: chrono::NaiveDateTime, zone: ZoneId) -> DateTime<Utc> {
    let first = local.and_utc();
    let offset = local_offset_at(first, zone).local_minus_utc();
    let second = first - chrono::Duration::seconds(offset as i64);
    let confirmed = local_offset_at(second, zone).local_minus_utc();
    if confirmed == offset {
        second
    } else {
        first - chrono::Duration::seconds(confirmed as i64)
    }
}

/// A hash-derived uniqueness step: colliding instants move forward by
/// 1..=59 seconds instead of one fixed constant (a shared nudge value
/// is itself a forensic tell).
fn nudge_step(seed_key: &str) -> chrono::Duration {
    chrono::Duration::seconds(1 + (seed_of(&["clock-nudge", seed_key]) % 59) as i64)
}

/// The finalized instant of one non-DSN email: its minted day (weekend
/// pushes applied), projected into its window, pulled back inside the
/// span, held above the thread floor, and kept globally unique. The
/// span clamp runs BEFORE the floor and uniqueness passes and both
/// re-run after every adjustment, so the instant registered in `used`
/// is exactly the one returned — a reply can never land before its
/// parent, and no phantom pre-clamp instant ever occupies the set.
/// Every adjustment moves forward (bounded nudge walk, then a
/// last-evening free-slot scan), so the loop cannot cycle.
fn finalize_instant(
    world: &World,
    email: &Email,
    floor: Option<DateTime<Utc>>,
    used: &mut std::collections::HashSet<String>,
) -> DateTime<Utc> {
    let window = window_of(world, email);
    // Calendar mail keeps its minted day: the dedicated timeline event
    // (and the body prose anchored to it) is dated relative to that
    // day, so only the time of day may move.
    let span_end = world.meta.span.end;
    let day = if email.class == EmailClass::Calendar {
        email.date.date_naive()
    } else {
        let pushed = push_off_weekend(email.date.date_naive(), window, &email.id);
        if pushed > span_end {
            email.date.date_naive()
        } else {
            pushed
        }
    };
    let zone = match window {
        SendWindow::OtpWaking | SendWindow::MorningSlot => owner_zone(world),
        _ => sender_zone(world, email),
    };
    let mut candidate = project(day, window, zone, &email.id, day == span_end);
    // Safety net for the compressed tail: a projection past the
    // span's last day folds to the last evening BEFORE the ordering
    // passes run.
    let ceiling = span_end.and_hms_opt(23, 59, 59).unwrap().and_utc();
    if candidate > ceiling {
        candidate = ceiling;
    }
    let step = nudge_step(&email.id);
    let mut nudges = 0;
    loop {
        if let Some(floor_value) = floor {
            if candidate <= floor_value {
                let lifted = floor_value + step;
                // Fold the lift to the evening ceiling unless the
                // floor sits at the ceiling itself — there the thread
                // order outranks the day cap rather than cycling.
                candidate = if lifted > ceiling && floor_value < ceiling {
                    ceiling
                } else {
                    lifted
                };
                continue;
            }
        }
        if used.insert(candidate.to_rfc3339()) {
            return candidate;
        }
        nudges += 1;
        if nudges > 64 {
            // The nudge walk is stuck on a crowded slot: take the
            // latest free second of the last evening above the floor.
            let floor_value = floor.unwrap_or(DateTime::<Utc>::MIN_UTC);
            let mut slot = ceiling;
            while slot > floor_value && slot > DateTime::<Utc>::MIN_UTC {
                if used.insert(slot.to_rfc3339()) {
                    return slot;
                }
                slot -= chrono::Duration::seconds(1);
            }
            // Every second of the evening is taken (unreachable at
            // corpus scales): concede uniqueness, keep the ordering.
            return floor_value + chrono::Duration::seconds(1);
        }
        candidate += step;
        if candidate > ceiling {
            candidate = ceiling;
        }
    }
}

/// Finalize every email's instant. Threads are processed in listed
/// order (parents mint before replies) and each email lands strictly
/// after its thread predecessor, so reply-after-parent holds by
/// construction even when a weekend push moves days around. DSN
/// bounces finalize last: their instant derives from the finalized
/// wrapped message plus 5 minutes to 6 hours of MTA queue time.
pub(super) fn apply_persona_clocks(world: &mut World) {
    let mut used = std::collections::HashSet::new();
    let mut finalized: HashMap<String, DateTime<Utc>> = HashMap::new();
    let dsn_ids: Vec<String> = world
        .emails
        .iter()
        .filter(|email| email.dsn.is_some())
        .map(|email| email.id.clone())
        .collect();

    // Voice-spread ground: one-off correspondents' personal mail keeps
    // its raw relative order, because the style pass allocates
    // distinct voices along that order. Finalizing them first, as one
    // date-ordered chain, preserves it while their times still scatter
    // inside their windows.
    let mut stranger_mail: Vec<&Email> = world
        .emails
        .iter()
        .filter(|email| {
            email.class == EmailClass::Personal
                && email.dsn.is_none()
                && world
                    .cast
                    .people
                    .iter()
                    .find(|p| Some(&p.id) == email.sender.person.as_ref())
                    .and_then(|p| p.canonical.role.as_deref())
                    .is_some_and(|role| role == "oneoff")
        })
        .collect();
    stranger_mail.sort_by(|a, b| (a.date, &a.id).cmp(&(b.date, &b.id)));
    let mut stranger_floor: Option<DateTime<Utc>> = None;
    for email in stranger_mail {
        let instant = finalize_instant(world, email, stranger_floor, &mut used);
        stranger_floor = Some(instant);
        finalized.insert(email.id.clone(), instant);
    }

    for thread in &world.threads {
        let mut floor: Option<DateTime<Utc>> = None;
        for email_id in &thread.emails {
            let Some(email) = world.emails.iter().find(|e| &e.id == email_id) else {
                continue;
            };
            if email.dsn.is_some() || finalized.contains_key(&email.id) {
                continue;
            }
            let instant = finalize_instant(world, email, floor, &mut used);
            finalized.insert(email.id.clone(), instant);
            floor = Some(instant);
        }
    }
    // Safety net for emails no thread claims (none today): finalize in
    // world order so the pass cannot silently skip mail.
    for email in &world.emails {
        if email.dsn.is_none() && !finalized.contains_key(&email.id) {
            let instant = finalize_instant(world, email, None, &mut used);
            finalized.insert(email.id.clone(), instant);
        }
    }

    for email in world.emails.iter_mut() {
        if let Some(instant) = finalized.get(&email.id) {
            email.date = *instant;
        }
    }
    for dsn_id in dsn_ids {
        let Some(email) = world.emails.iter_mut().find(|e| e.id == dsn_id) else {
            continue;
        };
        let Some(facts) = email.dsn.clone() else {
            continue;
        };
        let Some(sent) = finalized.get(&facts.wrapped_sent).copied() else {
            continue;
        };
        let delay = 300 + seed_of(&["dsn-delay", &email.id]) % (6 * 3600 - 300);
        let mut candidate = sent + chrono::Duration::seconds(delay as i64);
        // A tail-of-span send can push the bounce past the span's end
        // day; pull it back to the last in-span evening, still after
        // the wrapped send.
        let end_cap = world
            .meta
            .span
            .end
            .and_hms_opt(23, 59, 0)
            .unwrap()
            .and_utc();
        if candidate > end_cap {
            candidate = end_cap - nudge_step(&email.id);
            if candidate <= sent {
                candidate = sent + nudge_step(&email.id);
            }
        }
        while !used.insert(candidate.to_rfc3339()) {
            candidate += nudge_step(&email.id);
        }
        email.date = candidate;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Timelike};

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> DateTime<Utc> {
        chrono::Utc.with_ymd_and_hms(y, m, d, h, min, s).unwrap()
    }

    #[test]
    fn business_window_lands_inside_bounds_on_weekdays() {
        for day in [
            NaiveDate::from_ymd_opt(2025, 3, 5).unwrap(),
            NaiveDate::from_ymd_opt(2025, 6, 11).unwrap(),
            NaiveDate::from_ymd_opt(2025, 11, 20).unwrap(),
        ] {
            let instant = project(day, SendWindow::Business, ZoneId::Montreal, "probe", false);
            let local = instant
                + chrono::Duration::seconds(
                    local_offset_at(instant, ZoneId::Montreal).local_minus_utc() as i64,
                );
            let secs = local.time().num_seconds_from_midnight();
            assert!(
                (8 * 3600 + 1800..18 * 3600 + 1800).contains(&secs),
                "{local} outside the business window"
            );
        }
    }

    #[test]
    fn sunday_business_pushes_to_monday_and_saturday_mostly_moves() {
        let sat = NaiveDate::from_ymd_opt(2025, 4, 5).unwrap();
        let sun = NaiveDate::from_ymd_opt(2025, 4, 6).unwrap();
        assert_eq!(sun.weekday(), chrono::Weekday::Sun);
        assert_eq!(
            push_off_weekend(sun, SendWindow::Business, "x"),
            NaiveDate::from_ymd_opt(2025, 4, 7).unwrap()
        );
        let mut stayed = 0;
        for index in 0..64 {
            let pushed = push_off_weekend(sat, SendWindow::Business, &format!("sat-{index}"));
            if pushed == sat {
                stayed += 1;
            } else {
                assert_eq!(
                    pushed,
                    NaiveDate::from_ymd_opt(2025, 4, 7).unwrap(),
                    "Saturday pushes to Monday, not Sunday"
                );
            }
        }
        assert!(
            stayed > 0 && stayed < 64,
            "some Saturdays stay, most move: {stayed}/64"
        );
        // Non-thinning windows never move.
        assert_eq!(push_off_weekend(sun, SendWindow::FriendsFamily, "x"), sun);
    }

    #[test]
    fn every_window_scatters_seconds_and_minutes() {
        let day = NaiveDate::from_ymd_opt(2025, 5, 14).unwrap();
        let mut seconds = std::collections::HashSet::new();
        let mut minutes = std::collections::HashSet::new();
        for index in 0..48 {
            let instant = project(
                day,
                SendWindow::FriendsFamily,
                ZoneId::Montreal,
                &format!("scatter-{index}"),
                false,
            );
            seconds.insert(instant.timestamp() % 60);
            minutes.insert((instant.timestamp() / 60) % 60);
        }
        assert!(
            seconds.len() > 30,
            "seconds scatter: {} distinct",
            seconds.len()
        );
        assert!(
            minutes.len() > 20,
            "minutes scatter: {} distinct",
            minutes.len()
        );
    }

    #[test]
    fn local_to_utc_tracks_dst_edges_both_ways() {
        // 2025-03-09 02:00 EST -> 03:00 EDT (Montreal). A 12:00 local
        // meeting is 17:00Z before and after the switch.
        let before = local_to_utc(
            NaiveDate::from_ymd_opt(2025, 3, 8)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
            ZoneId::Montreal,
        );
        let after = local_to_utc(
            NaiveDate::from_ymd_opt(2025, 3, 10)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap(),
            ZoneId::Montreal,
        );
        assert_eq!(before, utc(2025, 3, 8, 17, 0, 0));
        assert_eq!(after, utc(2025, 3, 10, 16, 0, 0));
    }
}
