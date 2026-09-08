use super::{error, Ctx, Finding};
use crate::schema::{Coverage, EmailClass, Language, StressCase, World};
use std::collections::{HashMap, HashSet};

/// Every required stress case must appear exactly once and its semantic
/// prerequisites must hold. The cases are the eval's discrimination core:
/// headers that scream one class while the truth says another.
pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let required: [&str; 7] = [
        "esp_receipt_marketing_footer",
        "same_sender_divergent_verbs",
        "human_ooo_autoreply",
        "human_mailing_list_post",
        "dsn_bounce_wrapper",
        "same_name_collision",
        "french_thread",
    ];
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for case in &ctx.world.coverage.stress_cases {
        let name = case_name(case);
        *counts.entry(name).or_default() += 1;
    }
    for name in required {
        let seen = counts.get(name).copied().unwrap_or(0);
        if seen == 0 {
            findings.push(error(
                "coverage-case",
                name,
                format!("required stress case '{name}' is missing"),
            ));
        } else if seen > 1 {
            findings.push(error(
                "coverage-case",
                name,
                format!("stress case '{name}' appears {seen} times, exactly once is required"),
            ));
        }
    }
    for case in &ctx.world.coverage.stress_cases {
        findings.extend(semantics(ctx, case));
    }
    findings
}

fn case_name(case: &StressCase) -> &'static str {
    match case {
        StressCase::EspReceiptMarketingFooter { .. } => "esp_receipt_marketing_footer",
        StressCase::SameSenderDivergentVerbs { .. } => "same_sender_divergent_verbs",
        StressCase::HumanOooAutoreply { .. } => "human_ooo_autoreply",
        StressCase::HumanMailingListPost { .. } => "human_mailing_list_post",
        StressCase::DsnBounceWrapper { .. } => "dsn_bounce_wrapper",
        StressCase::SameNameCollision { .. } => "same_name_collision",
        StressCase::FrenchThread { .. } => "french_thread",
    }
}

/// Resolve a stress case's email reference or record a coverage-ref
/// finding: silently skipping would let a case pointing at a nonexistent
/// email pass as covered.
fn require_email<'a>(
    ctx: &'a Ctx<'a>,
    case: &'static str,
    email_id: &str,
    findings: &mut Vec<Finding>,
) -> Option<&'a crate::schema::Email> {
    let Some(email) = ctx.emails.get(email_id).copied() else {
        findings.push(error(
            "coverage-ref",
            format!("{case}/{email_id}"),
            format!("{case} references unknown email {email_id}"),
        ));
        return None;
    };
    Some(email)
}

fn require_thread<'a>(
    ctx: &'a Ctx<'a>,
    case: &'static str,
    thread_id: &str,
    findings: &mut Vec<Finding>,
) -> Option<&'a crate::schema::Thread> {
    let Some(thread) = ctx.threads.get(thread_id).copied() else {
        findings.push(error(
            "coverage-ref",
            format!("{case}/{thread_id}"),
            format!("{case} references unknown thread {thread_id}"),
        ));
        return None;
    };
    Some(thread)
}

fn semantics(ctx: &Ctx, case: &StressCase) -> Vec<Finding> {
    let mut findings = Vec::new();
    match case {
        StressCase::EspReceiptMarketingFooter { email: email_id } => {
            let Some(email) =
                require_email(ctx, "esp_receipt_marketing_footer", email_id, &mut findings)
            else {
                return findings;
            };
            if email.class != EmailClass::Transactional {
                findings.push(error(
                    "coverage-semantics",
                    format!("esp_receipt_marketing_footer/{email_id}"),
                    format!(
                        "the ESP receipt {email_id} must be class transactional, found {:?}",
                        email.class
                    ),
                ));
            }
        }
        StressCase::SameSenderDivergentVerbs { emails } => {
            if emails.len() != 3 {
                findings.push(error(
                    "coverage-semantics",
                    "same_sender_divergent_verbs",
                    format!(
                        "the same-sender trio must list 3 emails, found {}",
                        emails.len()
                    ),
                ));
                return findings;
            }
            let trio: Vec<&crate::schema::Email> = emails
                .iter()
                .filter_map(|id| ctx.emails.get(id.as_str()).copied())
                .collect();
            if trio.len() != 3 {
                findings.push(error(
                    "coverage-ref",
                    "same_sender_divergent_verbs",
                    "the same-sender trio references unknown emails".to_string(),
                ));
                return findings;
            }
            let addresses: HashSet<&str> = trio.iter().map(|e| e.sender.address.as_str()).collect();
            if addresses.len() != 1 {
                findings.push(error(
                    "coverage-semantics",
                    "same_sender_divergent_verbs",
                    format!(
                        "the trio must share one sender address, found {}",
                        addresses.iter().copied().collect::<Vec<_>>().join(", ")
                    ),
                ));
            }
            let classes: HashSet<String> = trio
                .iter()
                .map(|e| format!("{:?}", e.class).to_lowercase())
                .collect();
            let expected: HashSet<String> = ["transactional", "notification", "newsletter"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            if classes != expected {
                findings.push(error(
                    "coverage-semantics",
                    "same_sender_divergent_verbs",
                    format!(
                        "the trio classes must be transactional + notification + newsletter, found {:?}",
                        classes.iter().cloned().collect::<Vec<_>>()
                    ),
                ));
            }
        }
        StressCase::HumanOooAutoreply { email: email_id } => {
            let Some(email) = require_email(ctx, "human_ooo_autoreply", email_id, &mut findings)
            else {
                return findings;
            };
            if email.class != EmailClass::Automated || email.sender.person.is_none() {
                findings.push(error(
                    "coverage-semantics",
                    format!("human_ooo_autoreply/{email_id}"),
                    format!(
                        "the OOO mail {email_id} must be class automated with a person sender (found {:?}, person={:?})",
                        email.class, email.sender.person
                    ),
                ));
            }
        }
        StressCase::HumanMailingListPost { email: email_id } => {
            let Some(email) =
                require_email(ctx, "human_mailing_list_post", email_id, &mut findings)
            else {
                return findings;
            };
            if !email.flags.is_mailing_list || email.sender.person.is_none() {
                findings.push(error(
                    "coverage-semantics",
                    format!("human_mailing_list_post/{email_id}"),
                    format!(
                        "the list post {email_id} must carry is_mailing_list with a person sender (person={:?})",
                        email.sender.person
                    ),
                ));
            }
        }
        StressCase::DsnBounceWrapper { email: email_id } => {
            let Some(email) = require_email(ctx, "dsn_bounce_wrapper", email_id, &mut findings)
            else {
                return findings;
            };
            if email.class != EmailClass::Automated {
                findings.push(error(
                    "coverage-semantics",
                    format!("dsn_bounce_wrapper/{email_id}"),
                    format!(
                        "the DSN wrapper {email_id} must be class automated, found {:?}",
                        email.class
                    ),
                ));
            }
        }
        StressCase::SameNameCollision { people } => {
            if people.len() != 2 {
                findings.push(error(
                    "coverage-semantics",
                    "same_name_collision",
                    format!(
                        "the collision pair must list 2 people, found {}",
                        people.len()
                    ),
                ));
                return findings;
            }
            let group: Option<&str> = people
                .first()
                .and_then(|id| ctx.people.get(id.as_str()))
                .and_then(|p| p.collision_group.as_deref());
            match group {
                None => findings.push(error(
                    "coverage-semantics",
                    "same_name_collision",
                    "the collision pair does not set a collision_group".to_string(),
                )),
                Some(group) => {
                    let aligned = people.iter().all(|id| {
                        ctx.people
                            .get(id.as_str())
                            .is_some_and(|p| p.collision_group.as_deref() == Some(group))
                    });
                    if !aligned {
                        findings.push(error(
                            "coverage-semantics",
                            "same_name_collision",
                            format!("the pair must share one collision_group ('{group}')"),
                        ));
                    }
                }
            }
        }
        StressCase::FrenchThread { thread: thread_id } => {
            let Some(thread) = require_thread(ctx, "french_thread", thread_id, &mut findings)
            else {
                return findings;
            };
            let all_french = thread.emails.iter().all(|id| {
                ctx.emails
                    .get(id.as_str())
                    .is_some_and(|e| e.language == Language::Fr)
            });
            if !all_french {
                findings.push(error(
                    "coverage-semantics",
                    format!("french_thread/{}", thread.id),
                    format!("french_thread {} must be entirely French", thread.id),
                ));
            }
        }
    }
    findings
}

/// Derive the coverage grid from the world itself: each stress case
/// resolves to the emails that actually carry it, or is omitted (the
/// coverage-case lint then names the honest gap).
pub(crate) fn derive_coverage(world: &World) -> Coverage {
    let mut cases = Vec::new();
    if let Some(esp) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Transactional)
    {
        cases.push(StressCase::EspReceiptMarketingFooter {
            email: esp.id.clone(),
        });
    }
    let mut by_address: HashMap<&str, Vec<&crate::schema::Email>> = HashMap::new();
    for email in &world.emails {
        by_address
            .entry(email.sender.address.as_str())
            .or_default()
            .push(email);
    }
    for emails in by_address.values() {
        let has = |class: EmailClass| emails.iter().any(|e| e.class == class);
        if has(EmailClass::Transactional)
            && has(EmailClass::Notification)
            && has(EmailClass::Newsletter)
        {
            let pick = |class: EmailClass| {
                emails
                    .iter()
                    .find(|e| e.class == class)
                    .map(|e| e.id.clone())
                    .unwrap_or_default()
            };
            cases.push(StressCase::SameSenderDivergentVerbs {
                emails: vec![
                    pick(EmailClass::Transactional),
                    pick(EmailClass::Notification),
                    pick(EmailClass::Newsletter),
                ],
            });
            break;
        }
    }
    if let Some(ooo) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Automated && e.sender.person.is_some())
    {
        cases.push(StressCase::HumanOooAutoreply {
            email: ooo.id.clone(),
        });
    }
    if let Some(post) = world
        .emails
        .iter()
        .find(|e| e.flags.is_mailing_list && e.sender.person.is_some())
    {
        cases.push(StressCase::HumanMailingListPost {
            email: post.id.clone(),
        });
    }
    if let Some(dsn) = world
        .emails
        .iter()
        .find(|e| e.class == EmailClass::Automated && e.sender.organization.is_some())
    {
        cases.push(StressCase::DsnBounceWrapper {
            email: dsn.id.clone(),
        });
    }
    let mut collision: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    for person in &world.cast.people {
        if let Some(group) = &person.collision_group {
            groups
                .entry(group.clone())
                .or_default()
                .push(person.id.clone());
        }
    }
    for ids in groups.values() {
        if ids.len() >= 2 {
            collision = vec![ids[0].clone(), ids[1].clone()];
            break;
        }
    }
    if !collision.is_empty() {
        cases.push(StressCase::SameNameCollision { people: collision });
    }
    if let Some(thread) = world.threads.iter().find(|t| {
        !t.emails.is_empty()
            && t.emails.iter().all(|id| {
                world
                    .emails
                    .iter()
                    .any(|e| &e.id == id && e.language == Language::Fr)
            })
    }) {
        cases.push(StressCase::FrenchThread {
            thread: thread.id.clone(),
        });
    }
    Coverage {
        stress_cases: cases,
    }
}
