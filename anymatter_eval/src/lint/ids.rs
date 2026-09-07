use super::{error, Ctx, Finding};

/// Every id is unique within its namespace and carries the entity-type
/// prefix (P person, O org, PER persona, M matter, T thread, E email,
/// EV event, Q query). Duplicates are checked against the raw lists —
/// indexed lookups would hide them.
pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let namespaces: [(&str, &str, Vec<String>); 8] = [
        (
            "person",
            "P",
            ctx.world.cast.people.iter().map(|p| p.id.clone()).collect(),
        ),
        (
            "organization",
            "O",
            ctx.world
                .cast
                .organizations
                .iter()
                .map(|o| o.id.clone())
                .collect(),
        ),
        (
            "persona",
            "PER",
            ctx.world.personas.iter().map(|p| p.id.clone()).collect(),
        ),
        (
            "matter",
            "M",
            ctx.world.matters.iter().map(|m| m.id.clone()).collect(),
        ),
        (
            "thread",
            "T",
            ctx.world.threads.iter().map(|t| t.id.clone()).collect(),
        ),
        (
            "email",
            "E",
            ctx.world.emails.iter().map(|e| e.id.clone()).collect(),
        ),
        (
            "event",
            "EV",
            ctx.world
                .timeline
                .events
                .iter()
                .map(|e| e.id.clone())
                .collect(),
        ),
        (
            "query",
            "Q",
            ctx.world.queries.iter().map(|q| q.id.clone()).collect(),
        ),
    ];
    for (name, prefix, mut ids) in namespaces {
        ids.sort();
        let mut duplicated: Vec<&str> = Vec::new();
        for pair in ids.windows(2) {
            if pair[0] == pair[1] && !duplicated.contains(&pair[0].as_str()) {
                duplicated.push(pair[0].as_str());
            }
        }
        for id in duplicated {
            findings.push(error(
                "id-duplicate",
                id,
                format!("{name} id '{id}' is used more than once"),
            ));
        }
        for id in ids {
            let rest = id.strip_prefix(prefix).unwrap_or(id.as_str());
            let valid = id.starts_with(prefix)
                && !rest.is_empty()
                && rest.chars().all(|c| c.is_ascii_digit());
            if !valid {
                findings.push(error(
                    "id-prefix",
                    id.as_str(),
                    format!("{name} id '{id}' must match {prefix}<digits>, e.g. {prefix}01"),
                ));
            }
        }
    }
    findings
}
