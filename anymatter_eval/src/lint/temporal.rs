use super::{error, warn, Ctx, Finding};
use std::collections::{HashMap, HashSet};

pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(unique_dates(ctx));
    findings.extend(event_horizons(ctx));
    findings.extend(value_tables(ctx));
    findings.extend(value_refs(ctx));
    findings
}

fn unique_dates(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut seen: HashMap<String, &str> = HashMap::new();
    for email in &ctx.world.emails {
        let stamp = email.date.to_rfc3339();
        if let Some(first) = seen.insert(stamp, email.id.as_str()) {
            findings.push(error(
                "date-unique",
                format!("{first}/{}", email.id),
                format!(
                    "emails {first} and {} share date {}",
                    email.id,
                    email.date.to_rfc3339()
                ),
            ));
        }
    }
    findings
}

/// Knowledge horizon: an email may reference only events at or before its
/// date. A March 3 email must not mention the March 10 change.
/// Calendar-class mail is the carve-out: an invite or cancellation
/// references the meeting it schedules, which is dated after the email
/// by construction.
fn event_horizons(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for email in &ctx.world.emails {
        for event_id in &email.event_refs {
            let Some(event) = ctx.events.get(event_id.as_str()) else {
                findings.push(error(
                    "horizon-ref",
                    format!("{}/{}", email.id, event_id),
                    format!("{} references unknown event {event_id}", email.id),
                ));
                continue;
            };
            if email.date.date_naive() < event.date
                && email.class != crate::schema::EmailClass::Calendar
            {
                findings.push(error(
                    "horizon-event",
                    format!("{}/{}", email.id, event_id),
                    format!(
                        "{} ({}) references event {event_id} dated later ({})",
                        email.id,
                        email.date.date_naive(),
                        event.date
                    ),
                ));
            }
        }
    }
    findings
}

fn value_tables(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut seen_keys: HashSet<(&str, &str)> = HashSet::new();
    for table in &ctx.world.value_tables {
        let label = format!("{}/{}", table.thread, table.key);
        if !seen_keys.insert((table.thread.as_str(), table.key.as_str())) {
            findings.push(error(
                "value-table-duplicate",
                label.as_str(),
                format!("value table {label} is declared more than once"),
            ));
        }
        let thread_len = ctx
            .threads
            .get(table.thread.as_str())
            .map(|t| t.emails.len());
        let Some(thread_len) = thread_len else {
            findings.push(error(
                "value-table-ref",
                label.as_str(),
                format!(
                    "value table {label} references unknown thread {}",
                    table.thread
                ),
            ));
            continue;
        };
        if table.positions.first().map(|p| p.position) != Some(0) {
            findings.push(error(
                "value-table-positions",
                label.as_str(),
                format!("value table {label} must start at position 0"),
            ));
        }
        for pair in table.positions.windows(2) {
            if pair[1].position <= pair[0].position {
                findings.push(error(
                    "value-table-positions",
                    label.as_str(),
                    format!(
                        "value table {label} positions must strictly increase ({} then {})",
                        pair[0].position, pair[1].position
                    ),
                ));
            }
        }
        for point in &table.positions {
            if point.position >= thread_len {
                findings.push(error(
                    "value-table-positions",
                    label.as_str(),
                    format!(
                        "value table {label} position {} is out of bounds for a {}-email thread",
                        point.position, thread_len
                    ),
                ));
            }
            match &point.value {
                crate::schema::TypedValue::Text { text } if text.trim().is_empty() => {
                    findings.push(error(
                        "value-table-value",
                        label.as_str(),
                        format!(
                            "value table {label} position {} carries an empty text value",
                            point.position
                        ),
                    ));
                }
                crate::schema::TypedValue::Number { number } if !number.is_finite() => {
                    findings.push(error(
                        "value-table-value",
                        label.as_str(),
                        format!(
                            "value table {label} position {} carries a non-finite number",
                            point.position
                        ),
                    ));
                }
                _ => {}
            }
        }
        findings.extend(change_announced(ctx, table, &label));
    }
    findings
}

/// The email at a change position must discuss the change: it carries a
/// value_ref to this table. Warn, since the alternative is a subject-line
/// or implied change the schema cannot see.
fn change_announced(ctx: &Ctx, table: &crate::schema::ValueTable, label: &str) -> Vec<Finding> {
    let mut findings = Vec::new();
    let Some(thread) = ctx.threads.get(table.thread.as_str()) else {
        return findings;
    };
    for point in table.positions.iter().skip(1) {
        let Some(email_id) = thread.emails.get(point.position) else {
            continue;
        };
        let Some(email) = ctx.emails.get(email_id.as_str()) else {
            continue;
        };
        let announced = email.value_refs.iter().any(|r| {
            r.thread == table.thread && r.key == table.key && r.position == point.position
        });
        if !announced {
            findings.push(warn(
                "value-table-change-ref",
                format!("{label}/{email_id}"),
                format!(
                    "{label} changes at position {} ({email_id}) but that email has no value_ref announcing it",
                    point.position
                ),
            ));
        }
    }
    findings
}

fn value_refs(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for email in &ctx.world.emails {
        let own_position = ctx.thread_position(&email.id);
        for value_ref in &email.value_refs {
            let label = format!("{}/{}", email.id, value_ref.key);
            let table = ctx
                .world
                .value_tables
                .iter()
                .find(|t| t.thread == value_ref.thread && t.key == value_ref.key);
            let Some(table) = table else {
                findings.push(error(
                    "value-table-ref",
                    label.as_str(),
                    format!(
                        "{} references value {}/{} at position {} but no such table exists",
                        email.id, value_ref.thread, value_ref.key, value_ref.position
                    ),
                ));
                continue;
            };
            if value_ref.thread != email.thread {
                findings.push(error(
                    "value-table-ref",
                    label.as_str(),
                    format!(
                        "{} belongs to thread {} but references the value table of thread {}",
                        email.id, email.thread, value_ref.thread
                    ),
                ));
                continue;
            }
            let max_position = table.positions.last().map(|p| p.position).unwrap_or(0);
            if value_ref.position > max_position {
                findings.push(error(
                    "value-table-ref",
                    label.as_str(),
                    format!(
                        "{} references position {} of {}/{} but the table only defines up to {}",
                        email.id, value_ref.position, value_ref.thread, value_ref.key, max_position
                    ),
                ));
            }
            if let Some(position) = own_position {
                if value_ref.position > position {
                    findings.push(error(
                        "horizon-value",
                        label.as_str(),
                        format!(
                            "{} is at thread position {} but references the value at position {} (knowledge horizon)",
                            email.id, position, value_ref.position
                        ),
                    ));
                }
            }
        }
    }
    findings
}
