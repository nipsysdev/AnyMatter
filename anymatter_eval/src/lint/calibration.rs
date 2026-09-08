use super::{error, Ctx, Finding};
use crate::schema::EmailClass;
use std::collections::{BTreeMap, HashMap};

/// Corpus calibration: the world's actual mix must land inside the ranges
/// declared in meta.calibration, and the sampled style slots must match
/// the declared style targets. Calendar mail counts as human-initiated
/// (an invite is written by a person, only formatted by a machine), so it
/// is excluded from the automated share.
pub fn check(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    findings.extend(mix(ctx));
    findings.extend(style(ctx));
    findings
}

fn mix(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let cal = &ctx.world.meta.calibration;
    let total = ctx.world.emails.len();
    if total == 0 {
        findings.push(error(
            "calibration-empty",
            "emails",
            "the world has no emails".to_string(),
        ));
        return findings;
    }

    let automated_classes = [
        EmailClass::Newsletter,
        EmailClass::Transactional,
        EmailClass::Notification,
        EmailClass::Automated,
    ];
    let automated = ctx
        .world
        .emails
        .iter()
        .filter(|e| automated_classes.contains(&e.class))
        .count();
    let share = automated as f64 / total as f64;
    range_check(
        &mut findings,
        "calibration-automated-share",
        share,
        &cal.automated_share,
        &format!("{automated}/{total} emails are automated-class"),
    );

    let mut sender_volume: HashMap<&str, usize> = HashMap::new();
    for email in &ctx.world.emails {
        *sender_volume
            .entry(email.sender.address.as_str())
            .or_default() += 1;
    }
    let mut volumes: Vec<usize> = sender_volume.values().copied().collect();
    volumes.sort_unstable_by(|a, b| b.cmp(a));
    let top10: usize = volumes.iter().take(10).sum();
    let top10_share = top10 as f64 / total as f64;
    range_check(
        &mut findings,
        "calibration-top10-sender-share",
        top10_share,
        &cal.top10_sender_share,
        &format!("top-10 senders carry {top10}/{total} emails"),
    );

    let distinct_senders = sender_volume.len();
    let once = sender_volume.values().filter(|count| **count == 1).count();
    let once_share = once as f64 / distinct_senders as f64;
    range_check(
        &mut findings,
        "calibration-senders-once",
        once_share,
        &cal.senders_appearing_once,
        &format!("{once}/{distinct_senders} distinct senders appear exactly once"),
    );

    let singleton_threads = ctx
        .world
        .threads
        .iter()
        .filter(|t| t.emails.len() == 1)
        .count();
    let thread_total = ctx.world.threads.len();
    let singleton_share = singleton_threads as f64 / thread_total as f64;
    range_check(
        &mut findings,
        "calibration-singleton-share",
        singleton_share,
        &cal.singleton_thread_share,
        &format!("{singleton_threads}/{thread_total} threads are singletons"),
    );

    let span = &ctx.world.meta.span;
    let months = (span.end - span.start).num_days() as f64 / 30.44;
    if months < cal.min_span_months as f64 {
        findings.push(error(
            "calibration-span",
            format!("{}/{}", span.start, span.end),
            format!(
                "span is {months:.1} months, minimum is {}",
                cal.min_span_months
            ),
        ));
    }

    let french = ctx
        .world
        .threads
        .iter()
        .filter(|t| {
            !t.emails.is_empty()
                && t.emails.iter().all(|id| {
                    ctx.emails
                        .get(id.as_str())
                        .is_some_and(|e| e.language == crate::schema::Language::Fr)
                })
        })
        .count();
    if (french as u32) < cal.french_thread_min {
        findings.push(error(
            "calibration-french",
            "threads",
            format!(
                "{french} fully-French threads, minimum is {}",
                cal.french_thread_min
            ),
        ));
    }

    let floors = [
        (
            EmailClass::Personal,
            cal.per_class_floor.personal,
            "personal",
        ),
        (
            EmailClass::Newsletter,
            cal.per_class_floor.newsletter,
            "newsletter",
        ),
        (
            EmailClass::Transactional,
            cal.per_class_floor.transactional,
            "transactional",
        ),
        (
            EmailClass::Notification,
            cal.per_class_floor.notification,
            "notification",
        ),
        (
            EmailClass::Calendar,
            cal.per_class_floor.calendar,
            "calendar",
        ),
        (
            EmailClass::Automated,
            cal.per_class_floor.automated,
            "automated",
        ),
    ];
    for (class, floor, name) in floors {
        let count = ctx.world.emails.iter().filter(|e| e.class == class).count();
        if count < floor {
            findings.push(error(
                "calibration-class-floor",
                name,
                format!("{count} {name} emails, floor is {floor}"),
            ));
        }
    }
    findings
}

fn range_check(
    findings: &mut Vec<Finding>,
    check: &'static str,
    actual: f64,
    range: &crate::schema::Range,
    detail: &str,
) {
    if actual < range.min || actual > range.max {
        findings.push(error(
            check,
            "meta.calibration",
            format!(
                "{detail} -> share {actual:.3} outside [{}, {}]",
                range.min, range.max
            ),
        ));
    }
}

fn style(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let style = &ctx.world.style;
    let sum: f64 = style.length_histogram.values().sum();
    if (sum - 1.0).abs() > 0.01 {
        findings.push(error(
            "style-sum",
            "style.length_histogram",
            format!("length histogram sums to {sum:.3}, expected 1.0 ± 0.01"),
        ));
    }
    let formality_sum: f64 = style.formality.values().sum();
    if (formality_sum - 1.0).abs() > 0.01 {
        findings.push(error(
            "style-sum",
            "style.formality",
            format!("formality targets sum to {formality_sum:.3}, expected 1.0 ± 0.01"),
        ));
    }
    for bucket in style.length_histogram.keys() {
        let parts: Vec<&str> = bucket.split('-').collect();
        let well_formed = parts.len() == 2
            && parts[0]
                .parse::<u32>()
                .is_ok_and(|lo| parts[1].parse::<u32>().is_ok_and(|hi| lo <= hi));
        if !well_formed {
            findings.push(error(
                "style-bucket",
                format!("style/{bucket}"),
                format!("bucket key '{bucket}' must be a numeric 'lo-hi' range"),
            ));
        }
    }

    for email in &ctx.world.emails {
        let slot = &email.style_slot;
        if !style.formality.contains_key(&slot.formality) {
            findings.push(error(
                "style-family",
                format!("{}/{}", email.id, slot.formality),
                format!(
                    "{} formality '{}' is not a declared formality key",
                    email.id, slot.formality
                ),
            ));
        }
        if !style.greeting_families.contains(&slot.greeting_family) {
            findings.push(error(
                "style-family",
                format!("{}/{}", email.id, slot.greeting_family),
                format!(
                    "{} greeting family '{}' is not declared",
                    email.id, slot.greeting_family
                ),
            ));
        }
        if !style.signoff_families.contains(&slot.signoff_family) {
            findings.push(error(
                "style-family",
                format!("{}/{}", email.id, slot.signoff_family),
                format!(
                    "{} sign-off family '{}' is not declared",
                    email.id, slot.signoff_family
                ),
            ));
        }
        if slot.length_words.0 > slot.length_words.1 {
            findings.push(error(
                "style-family",
                email.id.as_str(),
                format!(
                    "{} length_words {:?} must be min <= max",
                    email.id, slot.length_words
                ),
            ));
        }
    }

    findings.extend(formality_distribution(ctx));
    findings.extend(length_distribution(ctx));
    findings
}

/// Style targets calibrate HUMAN mail; automated classes are template
/// reality (receipts are always "formal, no greeting") and would swamp
/// the distribution if counted.
fn personal_emails<'a>(ctx: &'a Ctx<'a>) -> Vec<&'a crate::schema::Email> {
    ctx.world
        .emails
        .iter()
        .filter(|e| e.class == EmailClass::Personal)
        .collect()
}

fn formality_distribution(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let corpus = personal_emails(ctx);
    let total = corpus.len();
    if total == 0 {
        return findings;
    }
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for email in &corpus {
        *counts
            .entry(email.style_slot.formality.as_str())
            .or_default() += 1;
    }
    for (formality, target) in &ctx.world.style.formality {
        let actual = counts.get(formality.as_str()).copied().unwrap_or(0) as f64 / total as f64;
        if (actual - target).abs() > 0.15 {
            findings.push(error(
                "style-formality",
                format!("style/{formality}"),
                format!(
                    "sampled human-mail slots are {actual:.3} {formality}, target {target:.3} (± 0.15)"
                ),
            ));
        }
    }
    findings
}

fn length_distribution(ctx: &Ctx) -> Vec<Finding> {
    let mut findings = Vec::new();
    let corpus = personal_emails(ctx);
    let total = corpus.len();
    if total == 0 {
        return findings;
    }
    let mut bucket_counts: HashMap<&str, usize> = HashMap::new();
    for email in &corpus {
        let (lo, hi) = email.style_slot.length_words;
        let midpoint = (u64::from(lo) + u64::from(hi)) / 2;
        for bucket in ctx.world.style.length_histogram.keys() {
            let Some((blo, bhi)) = bucket.split_once('-') else {
                continue;
            };
            let (Ok(blo), Ok(bhi)) = (blo.parse::<u32>(), bhi.parse::<u32>()) else {
                continue;
            };
            if midpoint >= u64::from(blo) && midpoint <= u64::from(bhi) {
                *bucket_counts.entry(bucket.as_str()).or_default() += 1;
            }
        }
    }
    for (bucket, target) in &ctx.world.style.length_histogram {
        let actual = bucket_counts.get(bucket.as_str()).copied().unwrap_or(0) as f64 / total as f64;
        if (actual - target).abs() > 0.15 {
            findings.push(error(
                "style-length",
                format!("style/{bucket}"),
                format!(
                    "sampled slots put {actual:.3} of email lengths in bucket {bucket}, target {target:.3} (± 0.15)"
                ),
            ));
        }
    }
    findings
}
