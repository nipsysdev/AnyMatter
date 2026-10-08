use crate::schema::*;
use std::collections::HashMap;

/// Every CALENDAR_CADENCE-th filler singleton becomes a calendar invite.
/// The solver mirrors this conversion when it projects class floors —
/// keep filler_calendar_conversions() in sync with the modulo here.
pub(super) const CALENDAR_CADENCE: usize = 9;

/// How many of the first `fillers` filler singletons the materializer
/// converts to calendar invites: the counter runs 1..=fillers and every
/// k ≡ 4 (mod CALENDAR_CADENCE) flips — that count is (fillers + 5) / 9.
fn filler_calendar_conversions(fillers: usize) -> usize {
    (fillers + 5) / CALENDAR_CADENCE
}

/// Canonical names are fill tokens; matching roster hints to synthesized
/// people goes through the display-name alias token containing the hint
/// name is impossible pre-fill, so kind-based matching is used instead.
pub(super) fn slot(slots: &mut Vec<(String, String, String)>, kind: &str, context: &str) -> String {
    let key = format!("{kind}-{}", slots.len());
    slots.push((key.clone(), kind.to_string(), context.to_string()));
    format!("{{{{k:{key}}}}}")
}

pub(super) fn padded_token(
    slots: &mut Vec<(String, String, String)>,
    kind: &str,
    context: &str,
) -> String {
    let token = slot(slots, kind, context);
    let padding = padded_min(kind).saturating_sub(token.chars().count());
    format!("{token}{}", "-".repeat(padding))
}

/// Minimum placeholder length per padded kind: the bare token would be
/// too short for the skeleton's own lint gate. Shared with the splice
/// stage so the padding is replaced together with the token.
pub(crate) fn padded_min(kind: &str) -> usize {
    match kind {
        "fact" => 25,
        "sample" => 130,
        _ => 0,
    }
}

/// Appends eval guidance to an email's fill-note slot without touching
/// the minted token itself.
pub(super) fn extend_note_context(
    slots: &mut [(String, String, String)],
    notes: &Option<String>,
    extra: &str,
) {
    let Some(token) = notes.as_deref() else {
        return;
    };
    let Some(key) = token
        .strip_prefix("{{k:")
        .and_then(|rest| rest.strip_suffix("}}"))
    else {
        return;
    };
    if let Some((_, _, context)) = slots.iter_mut().find(|(k, _, _)| k == key) {
        context.push_str("; ");
        context.push_str(extra);
    }
}

/// extend_note_context over an email reference, so call sites never
/// clone the note token just to satisfy the borrow checker.
pub(super) fn extend_note(email: &Email, slots: &mut [(String, String, String)], extra: &str) {
    extend_note_context(slots, &email.notes, extra);
}

pub(super) struct CensusBase {
    pub(super) total: usize,
    pub(super) automated: usize,
    pub(super) personal: usize,
    pub(super) calendar: usize,
    pub(super) threads: usize,
    pub(super) singleton_threads: usize,
    pub(super) volumes: Vec<(String, u64)>,
}

impl CensusBase {
    pub(super) fn of(emails: &[Email], threads: &[Thread]) -> Self {
        let mut volumes: HashMap<String, u64> = HashMap::new();
        let mut automated = 0usize;
        let mut personal = 0usize;
        let mut calendar = 0usize;
        for email in emails {
            *volumes.entry(email.sender.address.clone()).or_default() += 1;
            match email.class {
                class if class.is_automated() => automated += 1,
                EmailClass::Personal => personal += 1,
                EmailClass::Calendar => calendar += 1,
                _ => {}
            }
        }
        CensusBase {
            total: emails.len(),
            automated,
            personal,
            calendar,
            threads: threads.len(),
            singleton_threads: threads.iter().filter(|t| t.emails.len() == 1).count(),
            volumes: volumes.into_iter().collect(),
        }
    }
}

pub(super) struct FillerSolution {
    pub(super) total: usize,
    pub(super) once_tier: usize,
    pub(super) dual_tier: usize,
    pub(super) chains: usize,
}

/// Hands out `chains` 2-email chains to pool members, always the current
/// lowest-volume sender (ties: pool order), so added volume stays flat.
/// `load` is keyed by pool member id.
pub(super) fn assign_chains(
    volumes: &mut HashMap<String, u64>,
    pool: &[String],
    chains: usize,
) -> Vec<String> {
    let mut assigned = Vec::new();
    for _ in 0..chains {
        let Some(pick) = pool
            .iter()
            .min_by_key(|id| volumes.get(*id).copied().unwrap_or(0))
            .cloned()
        else {
            break;
        };
        *volumes.entry(pick.clone()).or_insert(0) += 2;
        assigned.push(pick);
    }
    assigned
}

/// Projects the census after adding `once` one-off singleton senders,
/// `dual` two-singleton senders, and `chains` 2-email chains on pool
/// members. Mirrors the materializer exactly (chains via assign_chains,
/// every 9th filler singleton converting to calendar).
fn project_census(
    base: &CensusBase,
    chain_pool: &[(String, String)],
    once: usize,
    dual: usize,
    chains: usize,
) -> [f64; 4] {
    let base_load = |addr: &str| {
        base.volumes
            .iter()
            .find(|(a, _)| a == addr)
            .map(|(_, v)| *v)
            .unwrap_or(0)
    };
    let mut loads: HashMap<String, u64> = chain_pool
        .iter()
        .map(|(id, addr)| (id.clone(), base_load(addr)))
        .collect();
    let pool_ids: Vec<String> = chain_pool.iter().map(|(id, _)| id.clone()).collect();
    assign_chains(&mut loads, &pool_ids, chains);
    let mut volumes: HashMap<String, u64> = base.volumes.iter().cloned().collect();
    for (id, addr) in chain_pool {
        let delta = loads[id].saturating_sub(base_load(addr));
        if delta > 0 {
            *volumes.entry(addr.clone()).or_default() += delta;
        }
    }
    let mut values: Vec<u64> = volumes.values().copied().collect();
    values.extend(std::iter::repeat_n(1u64, once));
    values.extend(std::iter::repeat_n(2u64, dual));
    values.sort_unstable_by(|a, b| b.cmp(a));
    let top10: u64 = values.iter().take(10).sum();
    let distinct = values.len();
    let once_senders = values.iter().filter(|v| **v == 1).count();
    let total = base.total + once + 2 * dual + 2 * chains;
    let singletons = base.singleton_threads + once + 2 * dual;
    let thread_total = base.threads + once + 2 * dual + chains;
    [
        base.automated as f64 / total as f64,
        top10 as f64 / total as f64,
        once_senders as f64 / distinct as f64,
        singletons as f64 / thread_total as f64,
    ]
}

fn range_violation(actual: f64, range: &crate::schema::Range) -> f64 {
    if actual < range.min {
        range.min - actual
    } else if actual > range.max {
        actual - range.max
    } else {
        0.0
    }
}

/// Direct search for filler counts satisfying every calibration range.
/// The space is tiny (total x chains x dual split), so exhaustive search
/// beats analytic solving and stays exact for any roster shape.
/// Returns the plan and its total calibration violation (0.0 when a
/// fully feasible point exists).
pub(super) fn solve_filler(
    base: &CensusBase,
    chain_pool: &[(String, String)],
    target: usize,
    cal: &crate::schema::Calibration,
) -> (FillerSolution, f64) {
    let ranges = [
        cal.automated_share.clone(),
        cal.top10_sender_share.clone(),
        cal.senders_appearing_once.clone(),
        cal.singleton_thread_share.clone(),
    ];
    let lo = target.max(40).max(base.total);
    // The automated-share floor caps the range's top; when a lean roster
    // pulls that below the target the search must still run (an empty
    // range would silently fall back past the census).
    let hi = ((base.automated as f64 / cal.automated_share.min.max(0.01)) as usize)
        .max(base.total + 60)
        .max(lo);
    // Feasibility first, then closeness to range midpoints.
    let mut best: Option<(f64, f64, FillerSolution)> = None;
    for total in lo..=hi {
        for chains in 0..=8usize {
            let filler = total as i64 - base.total as i64 - 2 * chains as i64;
            if filler < 0 {
                continue;
            }
            for dual in 0..=(filler / 2) as usize {
                let once = filler as usize - 2 * dual;
                let shares = project_census(base, chain_pool, once, dual, chains);
                let violation: f64 = shares
                    .iter()
                    .zip(&ranges)
                    .map(|(actual, range)| range_violation(*actual, range))
                    .sum();
                // Mirror the materializer's calendar conversion exactly,
                // including the boundary bucket.
                let converted = filler_calendar_conversions(once + 2 * dual);
                let personal_after = base.personal + once + 2 * dual + 2 * chains - converted;
                let calendar_after = base.calendar + converted;
                let floor_violation = (cal.per_class_floor.personal.saturating_sub(personal_after)
                    + cal.per_class_floor.calendar.saturating_sub(calendar_after))
                    as f64;
                let violation = violation + floor_violation;
                let score = shares
                    .iter()
                    .zip(&ranges)
                    .map(|(actual, range)| (actual - (range.min + range.max) / 2.0).abs())
                    .sum::<f64>()
                    + (total as f64 - target as f64).abs() * 0.001;
                if best
                    .as_ref()
                    .is_none_or(|(bv, bs, _)| (violation, score) < (*bv, *bs))
                {
                    best = Some((
                        violation,
                        score,
                        FillerSolution {
                            total,
                            once_tier: once,
                            dual_tier: dual,
                            chains,
                        },
                    ));
                }
            }
        }
    }
    // Structurally infeasible inputs land here; the counts must still
    // add up to the declared total or the trim backstop fights ghosts.
    match best {
        Some((violation, _, solution)) => (solution, violation),
        None => (
            FillerSolution {
                total: base.total + 40,
                once_tier: 20,
                dual_tier: 10,
                chains: 0,
            },
            f64::MAX,
        ),
    }
}
