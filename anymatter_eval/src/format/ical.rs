//! text/calendar rendering (RFC 5545): one VEVENT per calendar-class
//! email, UTC `...Z` date-times only, LF endings, lines folded at 75
//! octets. The `method=` Content-Type parameter and the `METHOD:`
//! property always agree because both derive from the same enum.

use crate::generate::stable_hash;
use crate::schema::{CalendarMethod, Email, World};
use chrono::{NaiveDate, NaiveDateTime};

const PRODID: &str = "-//AnyMatter Eval//Corpus 1.0//EN";
/// RFC 5545 §3.1: fold lines at 75 octets; continuations start with one
/// space and hold 74 content octets.
const ICAL_LINE_LIMIT: usize = 75;

pub fn render(world: &World, email: &Email, method: CalendarMethod, summary: &str) -> String {
    let scenario = world.meta.scenario_id.as_str();
    let event = world
        .timeline
        .events
        .iter()
        .find(|event| email.event_refs.iter().any(|id| id == &event.id));
    let (event_id, start_date) = match event {
        Some(event) => (event.id.as_str(), event.date),
        None => ("", email.date.date_naive()),
    };
    let start = event_start(scenario, event_id, &start_date);
    let end = start + chrono::Duration::minutes(event_duration_minutes(scenario, event_id));
    let uid = format!(
        "{}.{}@{}",
        if event_id.is_empty() {
            email.id.to_lowercase()
        } else {
            event_id.to_lowercase()
        },
        scenario,
        super::threading::sender_domain(&email.sender.address)
    );
    let (sequence, status) = match method {
        CalendarMethod::Request => ("0", "CONFIRMED"),
        CalendarMethod::Cancel => ("1", "CANCELLED"),
    };
    let method_word = match method {
        CalendarMethod::Request => "REQUEST",
        CalendarMethod::Cancel => "CANCEL",
    };
    let attendee = email
        .to
        .first()
        .map(|to| to.address.as_str())
        .unwrap_or_default();
    let lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        format!("PRODID:{PRODID}"),
        "VERSION:2.0".to_string(),
        format!("METHOD:{method_word}"),
        "BEGIN:VEVENT".to_string(),
        format!("ORGANIZER:mailto:{}", email.sender.address),
        format!("ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{attendee}"),
        format!("DTSTAMP:{}", utc_stamp(&email.date.naive_utc())),
        format!("DTSTART:{}", utc_stamp(&start)),
        format!("DTEND:{}", utc_stamp(&end)),
        format!("SUMMARY:{}", escape_text(summary)),
        format!("UID:{uid}"),
        format!("SEQUENCE:{sequence}"),
        format!("STATUS:{status}"),
        "END:VEVENT".to_string(),
        "END:VCALENDAR".to_string(),
    ];
    lines
        .iter()
        .flat_map(|line| fold_line(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Deterministic start instant: the event's date (timeline events carry
/// no time) plus a stable hash-chosen office hour.
fn event_start(scenario: &str, event_id: &str, date: &NaiveDate) -> NaiveDateTime {
    let hour = 9 + stable_hash(&["ical-hour", scenario, event_id]) % 8;
    let minute = 30 * (stable_hash(&["ical-minute", scenario, event_id]) % 2);
    date.and_hms_opt(hour as u32, minute as u32, 0)
        .expect("hash-chosen time is in range")
}

fn event_duration_minutes(scenario: &str, event_id: &str) -> i64 {
    30 * (1 + stable_hash(&["ical-duration", scenario, event_id]) % 3) as i64
}

fn utc_stamp(instant: &NaiveDateTime) -> String {
    instant.format("%Y%m%dT%H%M%SZ").to_string()
}

/// RFC 5545 §3.3.11 text escaping.
fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | ';' | ',' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
    out
}

/// Fold one content line at octet boundaries without splitting a
/// multi-byte character.
fn fold_line(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    if bytes.len() <= ICAL_LINE_LIMIT {
        return vec![line.to_string()];
    }
    let mut lines = Vec::new();
    let mut start = 0;
    let mut budget = ICAL_LINE_LIMIT;
    let mut prefix = 0;
    while start < bytes.len() {
        let mut end = (start + budget - prefix).min(bytes.len());
        while end > start && !line.is_char_boundary(end) {
            end -= 1;
        }
        lines.push(format!("{}{}", " ".repeat(prefix), &line[start..end]));
        start = end;
        budget = ICAL_LINE_LIMIT;
        prefix = 1;
    }
    lines
}

/// The METHOD word a Content-Type `method=` parameter must carry.
pub fn method_word(method: CalendarMethod) -> &'static str {
    match method {
        CalendarMethod::Request => "REQUEST",
        CalendarMethod::Cancel => "CANCEL",
    }
}
