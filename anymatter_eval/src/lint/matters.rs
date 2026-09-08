use super::{error, Ctx, Finding};
use std::collections::HashSet;

pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(matter_refs(ctx));
    findings.extend(traps(ctx));
    findings
}

fn matter_refs(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for matter in &ctx.world.matters {
        if matter.emails.is_empty() {
            findings.push(error(
                "matter-empty",
                matter.id.as_str(),
                format!("{} has no emails", matter.id),
            ));
        }
        let primary_count = matter.emails.iter().filter(|e| e.primary).count();
        if primary_count > 1 {
            findings.push(error(
                "matter-primary",
                matter.id.as_str(),
                format!(
                    "{} marks {primary_count} emails as primary; at most one is allowed",
                    matter.id
                ),
            ));
        }
        for link in &matter.emails {
            if !ctx.emails.contains_key(link.email.as_str()) {
                findings.push(error(
                    "matter-ref",
                    format!("{}/{}", matter.id, link.email),
                    format!("{} links unknown email {}", matter.id, link.email),
                ));
            }
        }
        let matter_emails: HashSet<&str> = matter.emails.iter().map(|e| e.email.as_str()).collect();
        for thread_id in &matter.threads {
            let Some(thread) = ctx.threads.get(thread_id.as_str()) else {
                findings.push(error(
                    "matter-ref",
                    format!("{}/{}", matter.id, thread_id),
                    format!("{} links unknown thread {thread_id}", matter.id),
                ));
                continue;
            };
            let overlap = thread
                .emails
                .iter()
                .any(|e| matter_emails.contains(e.as_str()));
            if !overlap {
                findings.push(error(
                    "matter-thread",
                    format!("{}/{}", matter.id, thread_id),
                    format!(
                        "{} lists thread {thread_id} but none of the matter's emails are in it",
                        matter.id
                    ),
                ));
            }
        }
    }
    findings
}

/// Trap entities are present-but-not-extractable: they may appear only in
/// their designated emails and never inform a matter. Extracting one is a
/// scored false positive.
fn traps(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let trap_people: Vec<&crate::schema::Person> =
        ctx.world.cast.people.iter().filter(|p| p.trap).collect();
    let matter_emails: HashSet<&str> = ctx
        .world
        .matters
        .iter()
        .flat_map(|m| m.emails.iter().map(|e| e.email.as_str()))
        .collect();

    for trap in &trap_people {
        let id = trap.id.as_str();
        if trap.appears_in.is_empty() {
            findings.push(error(
                "trap-empty",
                id,
                format!("trap person {id} designates no appears_in emails"),
            ));
            continue;
        }
        for email_id in &trap.appears_in {
            if !ctx.emails.contains_key(email_id.as_str()) {
                findings.push(error(
                    "trap-ref",
                    format!("{id}/{}", email_id),
                    format!("trap {id} designates unknown email {email_id}"),
                ));
            }
        }
        for email in &ctx.world.emails {
            let involves = email.mentions.iter().any(|m| m == id)
                || email.sender.person.as_deref() == Some(id)
                || email.to.iter().any(|p| p.person.as_deref() == Some(id));
            if !involves {
                continue;
            }
            if !trap.appears_in.contains(&email.id) {
                findings.push(error(
                    "trap-mention",
                    format!("{id}/{}", email.id),
                    format!(
                        "{} involves trap {id} outside its designated appears_in emails",
                        email.id
                    ),
                ));
            }
            if matter_emails.contains(email.id.as_str()) {
                findings.push(error(
                    "trap-matter",
                    format!("{id}/{}", email.id),
                    format!("matter email {} involves trap {id}", email.id),
                ));
            }
        }
    }
    findings
}
