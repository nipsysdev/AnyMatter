use std::time::{SystemTime, UNIX_EPOCH};

/// The ask path's observation clock: wall time, or the instant pinned by ANYMATTER_FIXED_NOW (RFC 3339) for
/// deterministic corpus runs — the eval client and the livecheck battery source it from the corpus manifest's
/// `observed_as_of` by default. A honoured pin prints one notice per process (the GUI shares this seam, so a
/// stale inherited pin must be visible); an unparseable value warns with the raw text only and falls back to
/// wall time — a broken pin must never break asking.
pub(crate) const FIXED_NOW_ENV: &str = "ANYMATTER_FIXED_NOW";

pub(crate) fn ask_now_unix() -> i64 {
    if let Ok(raw) = std::env::var(FIXED_NOW_ENV) {
        match parse_rfc3339_unix(raw.trim()) {
            Some(unix) => {
                notice_fixed_now(raw.trim());
                return unix;
            }
            None => eprintln!(
                "[anymatter:ask] {FIXED_NOW_ENV} is not an RFC 3339 timestamp (\"{raw}\"); using wall clock"
            ),
        }
    }
    wall_now_unix()
}

/// One-time notice per process that the pinned ask clock is active; stderr covers every
/// terminal-launched context. A Finder/Dock-launched GUI has no visible stderr — accepted,
/// because the env var is operator test tooling and GUI launches don't inherit a shell
/// environment.
fn notice_fixed_now(pinned: &str) {
    static NOTICED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !NOTICED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!("[anymatter:ask] {FIXED_NOW_ENV} pin honored (\"{pinned}\"); ask clock pinned");
    }
}

fn wall_now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Restores `ANYMATTER_FIXED_NOW` on drop: a panic between pin and reset must not leak the pin
/// into whatever runs after the failing scope.
#[cfg(test)]
pub(crate) struct FixedNowGuard {
    prior: Option<std::ffi::OsString>,
}

#[cfg(test)]
impl FixedNowGuard {
    /// Pin the ask clock, restoring the prior value on drop.
    pub(crate) fn set(pin: &str) -> Self {
        let prior = std::env::var_os(FIXED_NOW_ENV);
        std::env::set_var(FIXED_NOW_ENV, pin);
        Self { prior }
    }

    /// Force the wall clock by unsetting the pin, restoring the prior value on drop.
    pub(crate) fn absent() -> Self {
        let prior = std::env::var_os(FIXED_NOW_ENV);
        std::env::remove_var(FIXED_NOW_ENV);
        Self { prior }
    }
}

#[cfg(test)]
impl Drop for FixedNowGuard {
    fn drop(&mut self) {
        match self.prior.as_ref() {
            Some(value) => std::env::set_var(FIXED_NOW_ENV, value),
            None => std::env::remove_var(FIXED_NOW_ENV),
        }
    }
}

/// Byte-based so hostile UTF-8 never panics a slice.
fn digit_field(field: &[u8], width: usize) -> Option<i64> {
    if field.len() == width && field.iter().all(|b| b.is_ascii_digit()) {
        std::str::from_utf8(field).ok()?.parse().ok()
    } else {
        None
    }
}

/// Howard Hinnant's days-from-civil, the inverse of fixed.rs's
/// `civil_from_days`: (y, m, d) to days since 1970-01-01.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `YYYY-MM-DD` with real calendar bounds (leap years included) to days since the epoch.
pub(crate) fn date_to_days(date: &str) -> Option<i64> {
    let mut parts = date.split('-');
    let year = digit_field(parts.next()?.as_bytes(), 4)?;
    let month = digit_field(parts.next()?.as_bytes(), 2)?;
    let day = digit_field(parts.next()?.as_bytes(), 2)?;
    if parts.next().is_some() {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month_len = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=month_len).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// `HH:MM:SS` with optional fractional seconds and a `Z`/`±HH:MM` zone to (seconds of day, zone
/// offset); a zone is required — a local time pins no clock. Byte-based: the env value is
/// untrusted input.
fn time_and_zone(rest: &str) -> Option<(i64, i64)> {
    let bytes = rest.as_bytes();
    if bytes.len() < 9 || bytes[2] != b':' || bytes[5] != b':' {
        return None;
    }
    let hour = digit_field(&bytes[..2], 2)?;
    let minute = digit_field(&bytes[3..5], 2)?;
    let second = digit_field(&bytes[6..8], 2)?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let tail = &bytes[8..];
    let zone: &[u8] = if tail.first() == Some(&b'.') {
        let frac = &tail[1..];
        let end = frac
            .iter()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(frac.len());
        if end == 0 {
            return None;
        }
        &frac[end..]
    } else {
        tail
    };
    let offset = match zone {
        b"Z" | b"z" => 0,
        _ => {
            let sign = match zone.first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return None,
            };
            let body = &zone[1..];
            if body.len() != 5 || body[2] != b':' {
                return None;
            }
            let h = digit_field(&body[..2], 2)?;
            let m = digit_field(&body[3..5], 2)?;
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 3600 + m * 60)
        }
    };
    Some((hour * 3600 + minute * 60 + second, offset))
}

/// An RFC 3339 timestamp to unix seconds; lower-case `t`/`z` accepted, fractions truncated,
/// numeric zone offsets denote the same instant as their UTC spelling.
pub(crate) fn parse_rfc3339_unix(raw: &str) -> Option<i64> {
    let (date, rest) = raw.split_once(['T', 't'])?;
    let days = date_to_days(date)?;
    let (seconds_of_day, offset) = time_and_zone(rest)?;
    Some(days * 86_400 + seconds_of_day - offset)
}
#[cfg(test)]
#[path = "fixed_now_tests.rs"]
mod tests;
