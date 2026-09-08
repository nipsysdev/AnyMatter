use super::{error, warn, Ctx, Finding};

pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(meta(ctx));
    findings.extend(personas(ctx));
    findings
}

fn meta(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let meta = &ctx.world.meta;
    if meta.scenario_id.is_empty()
        || !meta
            .scenario_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        findings.push(error(
            "meta-scenario-id",
            meta.scenario_id.as_str(),
            format!("scenario_id '{}' must match ^[a-z0-9-]+$", meta.scenario_id),
        ));
    }
    if meta.span.start >= meta.span.end {
        findings.push(error(
            "meta-span",
            format!("{}/{}", meta.span.start, meta.span.end),
            format!(
                "span start {} is not before end {}",
                meta.span.start, meta.span.end
            ),
        ));
    }
    for email in &ctx.world.emails {
        let day = email.date.date_naive();
        if day < meta.span.start || day > meta.span.end {
            findings.push(error(
                "meta-span",
                email.id.as_str(),
                format!(
                    "{} ({day}) falls outside the span {} .. {}",
                    email.id, meta.span.start, meta.span.end
                ),
            ));
        }
    }
    let taxonomy: Vec<&str> = [
        "personal",
        "newsletter",
        "transactional",
        "notification",
        "calendar",
        "automated",
    ]
    .to_vec();
    if meta.taxonomy != taxonomy {
        findings.push(error(
            "meta-taxonomy",
            "meta.taxonomy",
            format!(
                "taxonomy must be exactly {taxonomy:?}, found {:?}",
                meta.taxonomy
            ),
        ));
    }
    let flags = ["is_mailing_list", "is_otp", "spam"];
    if meta.flags != flags {
        findings.push(error(
            "meta-taxonomy",
            "meta.flags",
            format!("flags must be exactly {flags:?}, found {:?}", meta.flags),
        ));
    }
    findings
}

fn personas(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    for person in &ctx.world.cast.people {
        if let Some(persona_id) = &person.persona {
            if !ctx.personas.contains_key(persona_id.as_str()) {
                findings.push(error(
                    "persona-ref",
                    format!("{}/{}", person.id, persona_id),
                    format!("{} references unknown persona {persona_id}", person.id),
                ));
            }
        }
    }
    for persona in &ctx.world.personas {
        if persona.facts.is_empty() {
            findings.push(error(
                "persona-facts",
                persona.id.as_str(),
                format!("{} has no facts", persona.id),
            ));
        }
        if persona.writing_samples.len() < 2 || persona.writing_samples.len() > 3 {
            findings.push(error(
                "persona-samples",
                persona.id.as_str(),
                format!(
                    "{} has {} writing samples; 2-3 required",
                    persona.id,
                    persona.writing_samples.len()
                ),
            ));
        }
        for (i, sample) in persona.writing_samples.iter().enumerate() {
            if sample.chars().count() < 20 {
                findings.push(error(
                    "persona-samples",
                    format!("{}/{}", persona.id, i + 1),
                    format!(
                        "{} writing sample {} is under 20 characters",
                        persona.id,
                        i + 1
                    ),
                ));
            }
        }
        for relationship in &persona.relationships {
            if relationship.with == persona.id {
                findings.push(error(
                    "persona-relationship",
                    persona.id.as_str(),
                    format!("{} relates to itself", persona.id),
                ));
            } else if !ctx.people.contains_key(relationship.with.as_str()) {
                findings.push(error(
                    "persona-relationship",
                    format!("{}/{}", persona.id, relationship.with),
                    format!(
                        "{} relates to unknown person {}",
                        persona.id, relationship.with
                    ),
                ));
            }
        }
    }
    findings.extend(persona_coverage(ctx));
    findings
}

/// Everyone who writes or receives personal mail needs a dossier: without
/// one the generator has no voice to hold. Warn — some humans appear only
/// in passing and a persona would be dead weight.
fn persona_coverage(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut with_personal: Vec<&str> = ctx
        .world
        .emails
        .iter()
        .filter(|e| e.class == crate::schema::EmailClass::Personal)
        .flat_map(|e| {
            let sender = e.sender.person.as_deref();
            let recipients = e.to.iter().filter_map(|p| p.person.as_deref());
            sender.into_iter().chain(recipients)
        })
        .collect();
    with_personal.sort_unstable();
    with_personal.dedup();
    for person_id in with_personal {
        let Some(person) = ctx.people.get(person_id) else {
            continue;
        };
        if !person.trap && person.persona.is_none() {
            findings.push(warn(
                "persona-coverage",
                person_id,
                format!("{person_id} participates in personal mail but has no persona"),
            ));
        }
    }
    findings
}
