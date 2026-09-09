use super::{error, Ctx, Finding};
use crate::schema::{StructureEdge, ThreadKind};
use std::collections::{HashMap, HashSet};

pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for thread in &ctx.world.threads {
        findings.extend(thread_refs(ctx, thread));
        findings.extend(thread_order(ctx, thread));
        findings.extend(thread_structure(ctx, thread));
        findings.extend(thread_collision(ctx, thread));
    }
    for email in &ctx.world.emails {
        findings.extend(email_attachments(email));
        findings.extend(email_method(email));
        findings.extend(email_otp(email));
        findings.extend(email_thread_backref(ctx, email));
    }
    findings
}

/// The reverse membership direction: an email declaring a thread must be
/// listed in that thread. Without this check the compiler silently
/// anchors such emails at position 0, producing wrong thread state.
fn email_thread_backref(ctx: &Ctx, email: &crate::schema::Email) -> Vec<Finding> {
    let Some(thread) = ctx.threads.get(email.thread.as_str()).copied() else {
        return vec![error(
            "thread-membership",
            format!("{}/{}", email.id, email.thread),
            format!("{} declares unknown thread {}", email.id, email.thread),
        )];
    };
    if thread.emails.iter().any(|id| id == &email.id) {
        return Vec::new();
    }
    vec![error(
        "thread-membership",
        format!("{}/{}", email.thread, email.id),
        format!(
            "{} declares thread {} but is not listed in its emails",
            email.id, email.thread
        ),
    )]
}

/// Calendar mail must declare its iCalendar METHOD and nothing else may
/// carry one. Missing-method stays a warning: worlds authored before
/// the field existed stay lint-clean by design.
fn email_method(email: &crate::schema::Email) -> Vec<Finding> {
    let mut findings = Vec::new();
    match (&email.method, email.class) {
        (Some(_), class) if class != crate::schema::EmailClass::Calendar => {
            findings.push(error(
                "calendar-method",
                email.id.as_str(),
                format!(
                    "{} is class {:?} but carries a calendar method; only calendar mail may",
                    email.id, email.class
                ),
            ));
        }
        (None, crate::schema::EmailClass::Calendar) => {
            findings.push(super::warn(
                "calendar-method",
                email.id.as_str(),
                format!(
                    "calendar email {} declares no method (request/cancel)",
                    email.id
                ),
            ));
        }
        _ => {}
    }
    findings
}

/// An OTP shape is the render contract for the code; it belongs only on
/// mail flagged is_otp. Flag-without-shape warns (worlds authored
/// before the field existed), shape-without-flag is a hard error.
fn email_otp(email: &crate::schema::Email) -> Vec<Finding> {
    let mut findings = Vec::new();
    match (&email.otp, email.flags.is_otp) {
        (Some(_), false) => {
            findings.push(error(
                "otp-flag",
                email.id.as_str(),
                format!(
                    "{} declares an otp shape but is not flagged is_otp",
                    email.id
                ),
            ));
        }
        (None, true) => {
            findings.push(super::warn(
                "otp-flag",
                email.id.as_str(),
                format!("{} is flagged is_otp but declares no otp shape", email.id),
            ));
        }
        _ => {}
    }
    findings
}

/// Attachments are manifest material: a present entry must carry a real
/// filename and a plausible size.
fn email_attachments(email: &crate::schema::Email) -> Vec<Finding> {
    let mut findings = Vec::new();
    for (index, attachment) in email.attachments.iter().enumerate() {
        if attachment.filename.trim().is_empty() {
            findings.push(error(
                "attachment-shape",
                format!("{}/{}", email.id, index),
                format!("{} attachment {} has an empty filename", email.id, index),
            ));
        }
        if attachment.size_kb == 0 || attachment.size_kb > 100_000 {
            findings.push(error(
                "attachment-shape",
                format!("{}/{}", email.id, index),
                format!(
                    "{} attachment {} has an implausible size {}kb",
                    email.id, index, attachment.size_kb
                ),
            ));
        }
    }
    findings
}

fn thread_refs(ctx: &Ctx, thread: &crate::schema::Thread) -> Vec<Finding> {
    let mut findings = Vec::new();
    for email_id in &thread.emails {
        if let Some(email) = ctx.emails.get(email_id.as_str()) {
            if email.thread != thread.id {
                findings.push(error(
                    "thread-membership",
                    format!("{}/{}", thread.id, email_id),
                    format!(
                        "{email_id} is listed in {} but declares thread {}",
                        thread.id, email.thread
                    ),
                ));
            }
        } else {
            findings.push(error(
                "thread-ref",
                thread.id.as_str(),
                format!("{} lists unknown email {email_id}", thread.id),
            ));
        }
    }
    if let Some(other) = &thread.collides_with {
        if !ctx.threads.contains_key(other.as_str()) {
            findings.push(error(
                "thread-ref",
                thread.id.as_str(),
                format!("{} collides_with unknown thread {other}", thread.id),
            ));
        }
    }
    findings
}

fn thread_order(ctx: &Ctx, thread: &crate::schema::Thread) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut prev: Option<&crate::schema::Email> = None;
    for email_id in &thread.emails {
        let Some(email) = ctx.emails.get(email_id.as_str()) else {
            continue;
        };
        if let Some(before) = prev {
            if email.date <= before.date {
                findings.push(error(
                    "thread-order",
                    format!("{}/{}", thread.id, email_id),
                    format!(
                        "{} email {email_id} ({}) is not after the preceding email ({})",
                        thread.id,
                        email.date.to_rfc3339(),
                        before.date.to_rfc3339()
                    ),
                ));
            }
        }
        prev = Some(email);
    }
    findings
}

fn thread_structure(ctx: &Ctx, thread: &crate::schema::Thread) -> Vec<Finding> {
    let mut findings = Vec::new();
    let needs_structure = matches!(
        thread.kind,
        ThreadKind::Chain | ThreadKind::Fork | ThreadKind::Broken
    );
    if needs_structure != thread.structure.is_some() {
        findings.push(error(
            "thread-structure-coverage",
            thread.id.as_str(),
            format!(
                "{} is kind {:?}: structure must be present iff the kind is chain, fork, or broken",
                thread.id, thread.kind
            ),
        ));
        return findings;
    }
    if thread.emails.is_empty() {
        findings.push(error(
            "thread-structure-coverage",
            thread.id.as_str(),
            format!("{} has no emails", thread.id),
        ));
        return findings;
    }
    let Some(structure) = &thread.structure else {
        // Singleton and subject_collision threads carry no edges.
        return findings;
    };
    let non_roots: HashSet<&String> = thread.emails.iter().skip(1).collect();
    let mut covered: HashSet<&String> = HashSet::new();
    for edge in structure {
        if !non_roots.contains(&edge.email) {
            findings.push(error(
                "thread-structure-coverage",
                format!("{}/{}", thread.id, edge.email),
                format!(
                    "{} lists a structure edge for root or foreign email {}",
                    thread.id, edge.email
                ),
            ));
        }
        if !covered.insert(&edge.email) {
            findings.push(error(
                "thread-structure-coverage",
                format!("{}/{}", thread.id, edge.email),
                format!(
                    "{} has multiple structure edges for {}",
                    thread.id, edge.email
                ),
            ));
        }
        let Some(email) = ctx.emails.get(edge.email.as_str()) else {
            continue;
        };
        let Some(parent) = ctx.emails.get(edge.parent.as_str()) else {
            findings.push(error(
                "thread-ref",
                format!("{}/{}", thread.id, edge.email),
                format!(
                    "{} edge for {} references unknown parent {}",
                    thread.id, edge.email, edge.parent
                ),
            ));
            continue;
        };
        if parent.thread != thread.id {
            findings.push(error(
                "thread-ref",
                format!("{}/{}", thread.id, edge.email),
                format!(
                    "{} edge parent {} belongs to another thread",
                    thread.id, edge.parent
                ),
            ));
        }
        if parent.date >= email.date {
            findings.push(error(
                "thread-cycle",
                format!("{}/{}", thread.id, edge.email),
                format!(
                    "{} parent {} ({}) is not before child {} ({})",
                    thread.id,
                    edge.parent,
                    parent.date.to_rfc3339(),
                    edge.email,
                    email.date.to_rfc3339()
                ),
            ));
        }
    }
    for email_id in non_roots {
        if !covered.contains(email_id) {
            findings.push(error(
                "thread-structure-coverage",
                format!("{}/{}", thread.id, email_id),
                format!(
                    "{} has no structure edge for non-root email {email_id}",
                    thread.id
                ),
            ));
        }
    }
    findings.extend(thread_kind(thread, structure));
    findings
}

fn thread_kind(thread: &crate::schema::Thread, structure: &[StructureEdge]) -> Vec<Finding> {
    let mut findings = Vec::new();
    match thread.kind {
        ThreadKind::Singleton => {
            if thread.emails.len() != 1 {
                findings.push(kind_error(
                    thread,
                    "a singleton thread must have exactly one email",
                ));
            }
        }
        ThreadKind::Chain => {
            for edge in structure {
                // Edges for foreign or root emails already carry a
                // thread-structure-coverage finding; the kind check only
                // judges parents it can safely locate.
                let Some(pos) = thread
                    .emails
                    .iter()
                    .position(|email_id| email_id == &edge.email)
                    .filter(|pos| *pos > 0)
                else {
                    continue;
                };
                let expected_parent = &thread.emails[pos - 1];
                if edge.parent != *expected_parent {
                    findings.push(kind_error(
                        thread,
                        &format!(
                            "chain email {} must have parent {}, found {}",
                            edge.email, expected_parent, edge.parent
                        ),
                    ));
                }
            }
        }
        ThreadKind::Fork => {
            let mut children: HashMap<&str, usize> = HashMap::new();
            for edge in structure {
                *children.entry(edge.parent.as_str()).or_default() += 1;
            }
            if !children.values().any(|count| *count >= 2) {
                findings.push(kind_error(
                    thread,
                    "a fork thread needs a parent with at least two children",
                ));
            }
        }
        ThreadKind::Broken => {
            if !structure.iter().any(|e| e.omit_references) {
                findings.push(kind_error(
                    thread,
                    "a broken thread needs at least one edge with omit_references: true",
                ));
            }
        }
        ThreadKind::SubjectCollision => {
            if thread.emails.len() != 1 {
                findings.push(kind_error(
                    thread,
                    "a subject_collision thread must be a singleton",
                ));
            }
        }
    }
    findings
}

fn kind_error(thread: &crate::schema::Thread, message: &str) -> Finding {
    error(
        "thread-kind",
        thread.id.as_str(),
        format!("{} (kind {:?}): {message}", thread.id, thread.kind),
    )
}

fn thread_collision(ctx: &Ctx, thread: &crate::schema::Thread) -> Vec<Finding> {
    let mut findings = Vec::new();
    if thread.kind == ThreadKind::SubjectCollision {
        let Some(other_id) = &thread.collides_with else {
            findings.push(error(
                "thread-collision",
                thread.id.as_str(),
                format!(
                    "{} is subject_collision but has no collides_with",
                    thread.id
                ),
            ));
            return findings;
        };
        let Some(other) = ctx.threads.get(other_id.as_str()) else {
            return findings;
        };
        if other.kind != ThreadKind::SubjectCollision {
            findings.push(error(
                "thread-collision",
                format!("{}/{}", thread.id, other_id),
                format!(
                    "{} collides with {} which is not subject_collision",
                    thread.id, other_id
                ),
            ));
        }
        if other.collides_with.as_deref() != Some(thread.id.as_str()) {
            findings.push(error(
                "thread-collision",
                format!("{}/{}", thread.id, other_id),
                format!(
                    "collides_with must be mutual: {} -> {} but the reverse is {:?}",
                    thread.id, other_id, other.collides_with
                ),
            ));
        }
        let (Some(a), Some(b)) = (&thread.subject_pinned, &other.subject_pinned) else {
            findings.push(error(
                "thread-collision",
                thread.id.as_str(),
                format!(
                    "{} subject_collision requires subject_pinned on both sides",
                    thread.id
                ),
            ));
            return findings;
        };
        if a != b {
            findings.push(error(
                "thread-collision",
                format!("{}/{}", thread.id, other_id),
                format!("pinned subjects differ: '{a}' vs '{b}'"),
            ));
        }
    } else if thread.collides_with.is_some() {
        findings.push(error(
            "thread-collision",
            thread.id.as_str(),
            format!(
                "{} is not subject_collision but sets collides_with",
                thread.id
            ),
        ));
    }
    findings
}
