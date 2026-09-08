use crate::schema::{EmailClass, World};
use std::collections::HashMap;

/// Census planner: projects the calibration numbers of a world plus a
/// planned batch of singleton emails (address, class, count) BEFORE the
/// emails are authored. Authoring against a green census beats authoring
/// a hundred emails and discovering the top-10 share is over budget.
pub struct Census {
    pub total: u64,
    pub class_counts: HashMap<EmailClass, u64>,
    pub sender_volumes: Vec<(String, u64)>,
    pub distinct_senders: u64,
    pub once_senders: u64,
    pub singleton_threads: u64,
    pub total_threads: u64,
    /// Plan lines whose class is outside the taxonomy ("spam" is a flag,
    /// not a class). They are excluded from the projection and surfaced
    /// by `verdicts` as the failing `plan-invalid` verdict.
    pub skipped_lines: Vec<String>,
}

impl Census {
    pub fn of(world: &World, plan: &[PlanLine]) -> Census {
        let mut sender_volumes: HashMap<String, u64> = HashMap::new();
        let mut class_counts: HashMap<EmailClass, u64> = HashMap::new();
        for email in &world.emails {
            *sender_volumes
                .entry(email.sender.address.clone())
                .or_default() += 1;
            *class_counts.entry(email.class).or_default() += 1;
        }
        let mut planned: u64 = 0;
        let mut skipped_lines = Vec::new();
        for line in plan {
            let Some(class) = parse_class(&line.class) else {
                skipped_lines.push(format!("{}\t{}\t{}", line.address, line.class, line.count));
                continue;
            };
            *sender_volumes.entry(line.address.clone()).or_default() += line.count;
            *class_counts.entry(class).or_default() += line.count;
            planned += line.count;
        }
        let total = world.emails.len() as u64 + planned;
        let existing_singletons =
            world.threads.iter().filter(|t| t.emails.len() == 1).count() as u64;
        let distinct_senders = sender_volumes.len() as u64;
        let once_senders = sender_volumes.values().filter(|v| **v == 1).count() as u64;
        let mut sender_volumes: Vec<(String, u64)> = sender_volumes.into_iter().collect();
        sender_volumes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        Census {
            total,
            class_counts,
            sender_volumes,
            distinct_senders,
            once_senders,
            singleton_threads: existing_singletons + planned,
            total_threads: world.threads.len() as u64 + planned,
            skipped_lines,
        }
    }

    pub fn top10_share(&self) -> f64 {
        let top10: u64 = self.sender_volumes.iter().take(10).map(|(_, v)| v).sum();
        top10 as f64 / self.total as f64
    }

    pub fn once_share(&self) -> f64 {
        self.once_senders as f64 / self.distinct_senders as f64
    }

    pub fn singleton_share(&self) -> f64 {
        self.singleton_threads as f64 / self.total_threads as f64
    }

    pub fn automated_share(&self) -> f64 {
        let automated: u64 = [
            EmailClass::Newsletter,
            EmailClass::Transactional,
            EmailClass::Notification,
            EmailClass::Automated,
        ]
        .iter()
        .map(|c| self.class_counts.get(c).copied().unwrap_or(0))
        .sum();
        automated as f64 / self.total as f64
    }
}

#[derive(Clone, PartialEq)]
pub struct PlanLine {
    pub address: String,
    pub class: String,
    pub count: u64,
}

pub fn parse_plan(text: &str) -> Vec<PlanLine> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut parts = l.split('\t');
            PlanLine {
                address: parts.next().unwrap_or_default().trim().to_string(),
                class: parts.next().unwrap_or_default().trim().to_string(),
                count: parts.next().unwrap_or_default().trim().parse().unwrap_or(0),
            }
        })
        .collect()
}

fn parse_class(name: &str) -> Option<EmailClass> {
    match name {
        "personal" => Some(EmailClass::Personal),
        "newsletter" => Some(EmailClass::Newsletter),
        "transactional" => Some(EmailClass::Transactional),
        "notification" => Some(EmailClass::Notification),
        "calendar" => Some(EmailClass::Calendar),
        "automated" => Some(EmailClass::Automated),
        _ => None,
    }
}

pub struct Verdict {
    pub name: String,
    pub detail: String,
    pub pass: bool,
}

pub fn verdicts(world: &World, census: &Census) -> Vec<Verdict> {
    let cal = &world.meta.calibration;
    let mut verdicts = Vec::new();
    if !census.skipped_lines.is_empty() {
        verdicts.push(Verdict {
            name: "plan-invalid".into(),
            detail: format!(
                "skipped plan lines with unknown classes: {}",
                census.skipped_lines.join("; ")
            ),
            pass: false,
        });
    }
    let share = |value: f64, range: &crate::schema::Range| value >= range.min && value <= range.max;
    verdicts.push(Verdict {
        name: "automated_share".into(),
        detail: format!(
            "{:.3} in [{}, {}]",
            census.automated_share(),
            cal.automated_share.min,
            cal.automated_share.max
        ),
        pass: share(census.automated_share(), &cal.automated_share),
    });
    verdicts.push(Verdict {
        name: "top10_sender_share".into(),
        detail: format!(
            "{:.3} in [{}, {}]",
            census.top10_share(),
            cal.top10_sender_share.min,
            cal.top10_sender_share.max
        ),
        pass: share(census.top10_share(), &cal.top10_sender_share),
    });
    verdicts.push(Verdict {
        name: "senders_appearing_once".into(),
        detail: format!(
            "{}/{} = {:.3} in [{}, {}]",
            census.once_senders,
            census.distinct_senders,
            census.once_share(),
            cal.senders_appearing_once.min,
            cal.senders_appearing_once.max
        ),
        pass: share(census.once_share(), &cal.senders_appearing_once),
    });
    verdicts.push(Verdict {
        name: "singleton_thread_share".into(),
        detail: format!(
            "{}/{} = {:.3} in [{}, {}]",
            census.singleton_threads,
            census.total_threads,
            census.singleton_share(),
            cal.singleton_thread_share.min,
            cal.singleton_thread_share.max
        ),
        pass: share(census.singleton_share(), &cal.singleton_thread_share),
    });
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
        let count = census.class_counts.get(&class).copied().unwrap_or(0);
        verdicts.push(Verdict {
            name: format!("floor_{name}"),
            detail: format!("{count} >= {floor}"),
            pass: count >= floor as u64,
        });
    }
    verdicts
}
