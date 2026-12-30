//! Paired bootstrap comparison of two prediction versions: truth emails are
//! resampled with replacement, both versions score the same resample, and
//! each card line reports B's win rate plus a delta interval. Deterministic
//! in the seed; pure over the scoring IR.

use std::collections::HashMap;

use super::dims::{self, Card};
use super::model;

/// The card lines a comparison reports, in card order.
const LINES: [&str; 6] = [
    "classification-accuracy",
    "threading-ami",
    "threading-ari",
    "extraction-f1",
    "matters-email-view-f1",
    "ask-strict-rate",
];

/// One card line's paired-resample verdict for version B against A.
#[derive(Debug, Clone, PartialEq)]
pub struct PairedLine {
    pub line: &'static str,
    /// Resamples where B beat A strictly.
    pub wins_b: usize,
    /// Resamples this line was scored over.
    pub draws: usize,
    pub win_rate: f64,
    pub delta_mean: f64,
    /// 5th percentile of (B − A) across resamples.
    pub delta_p05: f64,
    /// 95th percentile of (B − A) across resamples.
    pub delta_p95: f64,
    /// win_rate ≥ 1 − 0.05 / (2 · compared lines): the Bonferroni-style
    /// stricter threshold, computed once over all lines.
    pub strict_survivor: bool,
}

/// The full paired comparison: one line per scored dimension plus the
/// resample count and seed that produced it.
#[derive(Debug, Clone, PartialEq)]
pub struct PairedComparison {
    pub lines: Vec<PairedLine>,
    pub draws: usize,
    pub seed: u64,
}

/// The Wilson score interval bounds: low and high proportions clamped
/// into [0, 1]. Shared by the bar line and the bootstrap percentiles.
#[derive(Debug, Clone, PartialEq)]
pub struct Interval {
    pub low: f64,
    pub high: f64,
}

/// The Wilson score interval at 95% confidence for a proportion observed
/// as `successes` out of `total` trials. `successes` may be fractional
/// (a mean count over repeats). Pure: returns the bounds clamped into
/// [0, 1]; (0.0, 0.0) for an empty total.
pub fn wilson_interval(successes: f64, total: usize) -> Interval {
    /// The 95% confidence quantile of the standard normal distribution.
    const Z_95: f64 = 1.959963984540054;
    if total == 0 {
        return Interval {
            low: 0.0,
            high: 0.0,
        };
    }
    let n = total as f64;
    let p = (successes / n).clamp(0.0, 1.0);
    let center = (p + Z_95 * Z_95 / (2.0 * n)) / (1.0 + Z_95 * Z_95 / n);
    let spread =
        Z_95 / (1.0 + Z_95 * Z_95 / n) * (p * (1.0 - p) / n + Z_95 * Z_95 / (4.0 * n * n)).sqrt();
    Interval {
        low: (center - spread).max(0.0),
        high: (center + spread).min(1.0),
    }
}

/// Compares version B against version A over `draws` email-level bootstrap
/// resamples. Each draw samples `truth.emails.len()` emails with
/// replacement; messages and message-bound mentions follow their email's
/// multiplicity while threads, matters, entities, resolutions, and asks
/// ride along unchanged (duplicates are legitimate items for the agreement
/// metrics). Identical arguments produce identical results.
pub fn compare_versions(
    a: &model::Predictions,
    b: &model::Predictions,
    truth: &model::Truth,
    draws: usize,
    seed: u64,
) -> PairedComparison {
    let n_emails = truth.emails.len();
    let mut rng = seed;
    let mut wins = [0usize; LINES.len()];
    let mut sums = [0.0f64; LINES.len()];
    let mut deltas: Vec<Vec<f64>> = LINES.iter().map(|_| Vec::with_capacity(draws)).collect();

    for _ in 0..draws {
        let mut rfc_counts: HashMap<&str, usize> = HashMap::new();
        let mut emails = Vec::with_capacity(n_emails);
        for _ in 0..n_emails {
            let drawn = &truth.emails[(lcg_next(&mut rng) % n_emails as u64) as usize];
            *rfc_counts.entry(drawn.rfc_message_id.as_str()).or_insert(0) += 1;
            emails.push(drawn.clone());
        }
        let mut resampled_truth = truth.clone();
        resampled_truth.emails = emails;
        let card_a = dims::score(&resample_predictions(a, &rfc_counts), &resampled_truth);
        let card_b = dims::score(&resample_predictions(b, &rfc_counts), &resampled_truth);
        for (i, &line) in LINES.iter().enumerate() {
            let delta = headline(line, &card_b) - headline(line, &card_a);
            if delta > 0.0 {
                wins[i] += 1;
            }
            sums[i] += delta;
            deltas[i].push(delta);
        }
    }

    let strict_threshold = 1.0 - 0.05 / (2.0 * LINES.len() as f64);
    let mut lines: Vec<PairedLine> = Vec::with_capacity(LINES.len());
    for (i, &line) in LINES.iter().enumerate() {
        let win_rate = ratio(wins[i], draws);
        let delta_mean = if draws > 0 {
            sums[i] / draws as f64
        } else {
            0.0
        };
        let mut sorted = std::mem::take(&mut deltas[i]);
        sorted.sort_by(|x, y| x.total_cmp(y));
        let bounds = percentile_bounds(&sorted, delta_mean);
        lines.push(PairedLine {
            line,
            wins_b: wins[i],
            draws,
            win_rate,
            delta_mean,
            delta_p05: bounds.low,
            delta_p95: bounds.high,
            strict_survivor: win_rate >= strict_threshold,
        });
    }

    PairedComparison { lines, draws, seed }
}

/// The headline value a comparison tracks for one line.
fn headline(line: &str, card: &Card) -> f64 {
    match line {
        "classification-accuracy" => card.classification.accuracy,
        "threading-ami" => card.threading.ami,
        "threading-ari" => card.threading.ari,
        "extraction-f1" => card.extraction.f1,
        "matters-email-view-f1" => card.matters.email_view.2,
        "ask-strict-rate" => ratio(card.ask.strict_correct, card.ask.strict_total),
        _ => unreachable!("unknown headline line {line}"),
    }
}

/// Duplicates predictions per the drawn email multiset: a message belongs
/// to the resample when its rfc matches a drawn email, once per copy drawn
/// (message-bound mentions likewise; aggregate mentions carry over once).
fn resample_predictions(
    source: &model::Predictions,
    rfc_counts: &HashMap<&str, usize>,
) -> model::Predictions {
    let multiplicity = |rfc: &str| rfc_counts.get(rfc).copied().unwrap_or(0);
    model::Predictions {
        messages: source
            .messages
            .iter()
            .flat_map(|m| std::iter::repeat_n(m.clone(), multiplicity(&m.rfc_message_id)))
            .collect(),
        mentions: source
            .mentions
            .iter()
            .flat_map(|m| {
                let copies = match m.message.as_deref() {
                    Some(rfc) => multiplicity(rfc),
                    None => 1,
                };
                std::iter::repeat_n(m.clone(), copies)
            })
            .collect(),
        matters: source.matters.clone(),
        resolutions: source.resolutions.clone(),
        asks: source.asks.clone(),
        // Message-bound facts follow their email's multiplicity like
        // mentions do.
        facts: source
            .facts
            .iter()
            .flat_map(|f| std::iter::repeat_n(f.clone(), multiplicity(&f.message)))
            .collect(),
    }
}

/// Percentiles of the sorted deltas via linear interpolation between order
/// statistics (numpy "linear" / R type 7: index p·(n−1) into the slice).
/// With fewer than 10 draws the interval degenerates to the mean — too few
/// order statistics for the tails to mean anything.
fn percentile_bounds(sorted: &[f64], mean: f64) -> Interval {
    if sorted.len() < 10 {
        return Interval {
            low: mean,
            high: mean,
        };
    }
    Interval {
        low: interpolate(sorted, 0.05),
        high: interpolate(sorted, 0.95),
    }
}

fn interpolate(sorted: &[f64], p: f64) -> f64 {
    let index = p * (sorted.len() - 1) as f64;
    let lower = index.floor() as usize;
    let upper = index.ceil() as usize;
    let fraction = index - lower as f64;
    sorted[lower] + fraction * (sorted[upper] - sorted[lower])
}

/// Knuth 64-bit LCG, same family as the metrics testutil but private so
/// runtime draws never depend on test-only code.
fn lcg_next(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *seed >> 33
}

fn ratio(numerator: usize, denominator: usize) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOMAIN: &str = "example.test";

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn line_of<'a>(comparison: &'a PairedComparison, name: &str) -> &'a PairedLine {
        comparison
            .lines
            .iter()
            .find(|l| l.line == name)
            .unwrap_or_else(|| panic!("no line {name}"))
    }

    fn paired_truth() -> model::Truth {
        let email = |id: &str, thread: &str| model::TruthEmail {
            id: id.to_string(),
            rfc_message_id: format!("{id}@{DOMAIN}"),
            class: "personal".to_string(),
            flags: model::Flags {
                is_mailing_list: false,
                is_otp: false,
                spam: false,
            },
            thread_id: thread.to_string(),
        };
        let thread = |id: &str, kind: &str, members: &[&str]| model::TruthThread {
            id: id.to_string(),
            kind: kind.to_string(),
            emails: members.iter().map(|e| e.to_string()).collect(),
        };
        model::Truth {
            scenario_id: "scenario".to_string(),
            world_hash: String::new(),
            manifest_sha256: String::new(),
            emails: vec![
                email("e1", "t1"),
                email("e2", "t1"),
                email("e3", "t2"),
                email("e4", "t2"),
            ],
            threads: vec![
                thread("t1", "chain", &["e1", "e2"]),
                thread("t2", "chain", &["e3", "e4"]),
            ],
            matters: vec![],
            entities: vec![model::TruthEntity {
                canonical_id: "P".to_string(),
                entity_type: "person".to_string(),
                name: "Sarah Chen".to_string(),
                aliases: vec!["s.chen".to_string()],
                trap: false,
                mentioned_in: model::MentionSurfaces {
                    prose: ["e1", "e2"].iter().map(|e| e.to_string()).collect(),
                    ..model::MentionSurfaces::default()
                },
            }],
            queries: vec![model::TruthQuery::from_answer(
                "q1".to_string(),
                false,
                Some(serde_json::json!({ "count": 2 })),
            )],
            fact_gold: model::FactGold::default(),
        }
    }

    fn message(id: &str, conversation: i64, class: &str) -> model::PredictedMessage {
        model::PredictedMessage {
            rfc_message_id: format!("{id}@{DOMAIN}"),
            conversation_id: conversation,
            class: Some(class.to_string()),
            flags: None,
        }
    }

    fn mention(id: &str, name: &str) -> model::PredictedMention {
        model::PredictedMention {
            message: Some(format!("{id}@{DOMAIN}")),
            name: name.to_string(),
            surface: Some(model::PredictedSurface::Greeting),
        }
    }

    fn predictions(
        messages: Vec<model::PredictedMessage>,
        mentions: Vec<model::PredictedMention>,
        ask_answer: &str,
    ) -> model::Predictions {
        model::Predictions {
            messages,
            mentions,
            matters: None,
            resolutions: None,
            asks: vec![model::PredictedAsk {
                query_id: "q1".to_string(),
                answer: Some(ask_answer.to_string()),
                answered: true,
                form: None,
            }],
            facts: Vec::new(),
        }
    }

    fn version_b_perfect() -> model::Predictions {
        predictions(
            vec![
                message("e1", 10, "personal"),
                message("e2", 10, "personal"),
                message("e3", 30, "personal"),
                message("e4", 30, "personal"),
            ],
            vec![mention("e1", "Sarah Chen"), mention("e2", "s.chen")],
            "2 messages.",
        )
    }

    fn version_a_imperfect() -> model::Predictions {
        predictions(
            vec![
                message("e1", 10, "newsletter"),
                message("e2", 20, "newsletter"),
                message("e3", 30, "newsletter"),
                message("e4", 30, "newsletter"),
            ],
            vec![mention("e1", "Sarah Chen")],
            "7 messages.",
        )
    }

    #[test]
    fn identical_versions() {
        let truth = paired_truth();
        let preds = version_b_perfect();
        let comparison = compare_versions(&preds, &preds, &truth, 50, 7);
        assert_eq!(comparison.lines.len(), 6);
        for line in &comparison.lines {
            assert_eq!(line.wins_b, 0, "{}", line.line);
            assert_eq!(line.draws, 50);
            close(line.win_rate, 0.0);
            close(line.delta_mean, 0.0);
            close(line.delta_p05, 0.0);
            close(line.delta_p95, 0.0);
            assert!(!line.strict_survivor, "{}", line.line);
        }
    }

    #[test]
    fn strictly_better_b() {
        let truth = paired_truth();
        let a = version_a_imperfect();
        let b = version_b_perfect();
        let comparison = compare_versions(&a, &b, &truth, 200, 12345);

        // A is wrong on every email, so classification improves in every draw.
        let classification = line_of(&comparison, "classification-accuracy");
        assert!(classification.win_rate > 0.5);
        assert!(classification.delta_mean > 0.0);
        assert_eq!(classification.wins_b, 200);
        close(classification.win_rate, 1.0);
        close(classification.delta_mean, 1.0);
        close(classification.delta_p05, 1.0);
        close(classification.delta_p95, 1.0);
        assert!(classification.strict_survivor);

        // Asks ride along unchanged, so the strict-rate delta is constant.
        let ask = line_of(&comparison, "ask-strict-rate");
        close(ask.win_rate, 1.0);
        close(ask.delta_mean, 1.0);
        assert!(ask.strict_survivor);

        let extraction = line_of(&comparison, "extraction-f1");
        assert!(extraction.win_rate > 0.5);
        assert!(extraction.delta_mean > 0.0);

        // A split thread only shows when both members are drawn, so wins
        // are partial here by design.
        for name in ["threading-ami", "threading-ari"] {
            let line = line_of(&comparison, name);
            assert!(line.wins_b > 0, "{name}");
            assert!(line.delta_mean > 0.0, "{name}");
        }

        let matters = line_of(&comparison, "matters-email-view-f1");
        close(matters.win_rate, 0.0);
        close(matters.delta_mean, 0.0);
    }

    #[test]
    fn determinism() {
        let truth = paired_truth();
        let a = version_a_imperfect();
        let b = version_b_perfect();
        let first = compare_versions(&a, &b, &truth, 100, 42);
        let second = compare_versions(&a, &b, &truth, 100, 42);
        assert_eq!(first, second);
        assert_eq!(first.seed, 42);
        assert_eq!(first.draws, 100);
    }

    #[test]
    fn percentile_helper() {
        // Pinned convention: numpy "linear" (R type 7), index p·(n−1) with
        // floor/ceil interpolation, so the (0..100) ramp lands on 4.95 and
        // 94.05 exactly.
        let ramp: Vec<f64> = (0..100).map(|i| i as f64).collect();
        close(interpolate(&ramp, 0.05), 4.95);
        close(interpolate(&ramp, 0.95), 94.05);

        let short = [1.0, 2.0, 3.0];
        close(percentile_bounds(&short, 2.5).low, 2.5);
        close(percentile_bounds(&short, 2.5).high, 2.5);
    }

    /// The Wilson interval pins its exact bounds for the bar-line cases:
    /// degenerate proportions collapse toward the boundary, mid ones sit
    /// symmetric around the observed rate.
    #[test]
    fn wilson_interval_bounds_for_the_ask_bar_cases() {
        let interval = wilson_interval(0.0, 29);
        close(interval.low, 0.0);
        close(interval.high, 0.116969798500);

        let interval = wilson_interval(5.0, 29);
        close(interval.low, 0.075978572529);
        close(interval.high, 0.345484398902);

        let interval = wilson_interval(15.0, 29);
        close(interval.low, 0.344310218820);
        close(interval.high, 0.686139098473);

        let interval = wilson_interval(29.0, 29);
        close(interval.low, 0.883030201500);
        close(interval.high, 1.0);

        // Mid fraction: p = 0.5 exactly, symmetric bounds.
        let interval = wilson_interval(14.5, 29);
        close(interval.low, 0.328995761383);
        close(interval.high, 0.671004238617);
        close(interval.high - 0.5, 0.5 - interval.low);
    }

    /// A fractional success count (the mean over repeats) is accepted, and
    /// an empty total degenerates instead of dividing by zero.
    #[test]
    fn wilson_interval_tolerates_fractional_counts_and_empty_total() {
        let interval = wilson_interval(14.0, 29);
        close(interval.low, 0.313860901527);
        close(interval.high, 0.655689781180);
        assert!(interval.low <= interval.high);
        assert_eq!(
            wilson_interval(0.0, 0),
            Interval {
                low: 0.0,
                high: 0.0
            }
        );
    }
}
