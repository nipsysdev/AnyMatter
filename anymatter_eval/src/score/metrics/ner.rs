//! SemEval-2013 task 9.1 partial-credit NER scoring (nervaluate-compatible):
//! four evaluation modes over gold/prediction span sets with character
//! offsets and end-exclusive boundaries.

/// A labeled character span; `end` is exclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub label: String,
}

/// Outcome tallies for one evaluation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ModeCounts {
    pub correct: usize,
    pub partial: usize,
    pub incorrect: usize,
    pub missed: usize,
    pub spurious: usize,
}

impl ModeCounts {
    /// (correct + 0.5·partial) / actual, where actual counts predictions:
    /// correct + incorrect + partial + spurious. 0/0 resolves to 1.0.
    pub fn precision(&self) -> f64 {
        quotient(
            self.correct as f64 + 0.5 * self.partial as f64,
            self.correct + self.incorrect + self.partial + self.spurious,
        )
    }

    /// (correct + 0.5·partial) / possible, where possible counts gold spans:
    /// correct + incorrect + partial + missed. 0/0 resolves to 1.0.
    pub fn recall(&self) -> f64 {
        quotient(
            self.correct as f64 + 0.5 * self.partial as f64,
            self.correct + self.incorrect + self.partial + self.missed,
        )
    }

    pub fn f1(&self) -> f64 {
        let (p, r) = (self.precision(), self.recall());
        if p + r == 0.0 {
            0.0
        } else {
            2.0 * p * r / (p + r)
        }
    }
}

fn quotient(credit: f64, total: usize) -> f64 {
    if total == 0 {
        1.0
    } else {
        credit / total as f64
    }
}

/// Per-mode tallies for one gold/prediction span-set pair.
#[derive(Debug, Clone)]
pub struct NerReport {
    pub strict: ModeCounts,
    pub exact: ModeCounts,
    pub partial: ModeCounts,
    pub ent_type: ModeCounts,
}

/// Scores `pred` against `gold` under the four nervaluate modes.
///
/// Each prediction lands in exactly one bucket per mode: one overlapping no
/// gold span is spurious everywhere, otherwise the mode decides between
/// correct, incorrect, and partial. Gold spans overlapped by no prediction
/// are missed under every mode.
pub fn score_ner(gold: &[Span], pred: &[Span]) -> NerReport {
    let mut report = NerReport {
        strict: ModeCounts::default(),
        exact: ModeCounts::default(),
        partial: ModeCounts::default(),
        ent_type: ModeCounts::default(),
    };

    for p in pred {
        let hits: Vec<&Span> = gold.iter().filter(|g| overlaps(g, p)).collect();
        if hits.is_empty() {
            report.strict.spurious += 1;
            report.exact.spurious += 1;
            report.partial.spurious += 1;
            report.ent_type.spurious += 1;
            continue;
        }
        let exact_boundaries = hits.iter().any(|g| g.start == p.start && g.end == p.end);
        let exact_boundaries_and_type = hits
            .iter()
            .any(|g| g.start == p.start && g.end == p.end && g.label == p.label);
        let same_type = hits.iter().any(|g| g.label == p.label);

        if exact_boundaries_and_type {
            report.strict.correct += 1;
        } else {
            report.strict.incorrect += 1;
        }
        if exact_boundaries {
            report.exact.correct += 1;
        } else {
            report.exact.incorrect += 1;
        }
        if exact_boundaries {
            report.partial.correct += 1;
        } else {
            report.partial.partial += 1;
        }
        if same_type {
            report.ent_type.correct += 1;
        } else {
            report.ent_type.incorrect += 1;
        }
    }

    let missed = gold
        .iter()
        .filter(|g| !pred.iter().any(|p| overlaps(g, p)))
        .count();
    report.strict.missed = missed;
    report.exact.missed = missed;
    report.partial.missed = missed;
    report.ent_type.missed = missed;

    report
}

fn overlaps(gold: &Span, pred: &Span) -> bool {
    gold.start < pred.end && pred.start < gold.end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn span(start: usize, end: usize, label: &str) -> Span {
        Span {
            start,
            end,
            label: label.to_string(),
        }
    }

    fn assert_prf(counts: &ModeCounts, precision: f64, recall: f64, f1: f64) {
        close(counts.precision(), precision);
        close(counts.recall(), recall);
        close(counts.f1(), f1);
    }

    #[test]
    fn summary_grid() {
        let gold = [
            span(0, 4, "PER"),
            span(10, 14, "PER"),
            span(20, 24, "ORG"),
            span(30, 34, "ORG"),
            span(40, 44, "LOC"),
        ];
        let pred = [
            span(0, 4, "PER"),
            span(10, 14, "PER"),
            span(21, 25, "ORG"),
            span(31, 35, "ORG"),
            span(41, 45, "LOC"),
        ];

        let report = score_ner(&gold, &pred);

        assert_eq!(
            report.ent_type,
            ModeCounts {
                correct: 5,
                ..Default::default()
            }
        );
        assert_prf(&report.ent_type, 1.0, 1.0, 1.0);

        assert_eq!(
            report.exact,
            ModeCounts {
                correct: 2,
                incorrect: 3,
                ..Default::default()
            }
        );
        assert_prf(&report.exact, 0.40, 0.40, 0.40);

        assert_eq!(
            report.partial,
            ModeCounts {
                correct: 2,
                partial: 3,
                ..Default::default()
            }
        );
        assert_prf(&report.partial, 0.70, 0.70, 0.70);

        assert_eq!(
            report.strict,
            ModeCounts {
                correct: 2,
                incorrect: 3,
                ..Default::default()
            }
        );
        assert_prf(&report.strict, 0.40, 0.40, 0.40);
    }

    #[test]
    fn full_grid_with_twinless() {
        let gold = [
            span(0, 4, "PER"),
            span(10, 14, "PER"),
            span(20, 24, "ORG"),
            span(30, 34, "ORG"),
            span(40, 44, "LOC"),
            span(50, 54, "LOC"),
        ];
        let pred = [
            span(0, 4, "PER"),
            span(10, 14, "ORG"),
            span(21, 25, "ORG"),
            span(29, 33, "LOC"),
            span(60, 64, "MISC"),
            span(50, 54, "LOC"),
        ];

        let report = score_ner(&gold, &pred);

        assert_eq!(
            report.strict,
            ModeCounts {
                correct: 2,
                incorrect: 3,
                spurious: 1,
                missed: 1,
                ..Default::default()
            }
        );
        assert_prf(&report.strict, 2.0 / 6.0, 2.0 / 6.0, 2.0 / 6.0);

        assert_eq!(
            report.exact,
            ModeCounts {
                correct: 3,
                incorrect: 2,
                spurious: 1,
                missed: 1,
                ..Default::default()
            }
        );
        assert_prf(&report.exact, 0.50, 0.50, 0.50);

        assert_eq!(
            report.partial,
            ModeCounts {
                correct: 3,
                partial: 2,
                spurious: 1,
                missed: 1,
                ..Default::default()
            }
        );
        assert_prf(&report.partial, 4.0 / 6.0, 4.0 / 6.0, 4.0 / 6.0);

        assert_eq!(
            report.ent_type,
            ModeCounts {
                correct: 3,
                incorrect: 2,
                spurious: 1,
                missed: 1,
                ..Default::default()
            }
        );
        assert_prf(&report.ent_type, 0.50, 0.50, 0.50);
    }

    #[test]
    fn both_empty_scores_one_everywhere() {
        let report = score_ner(&[], &[]);
        for counts in [report.strict, report.exact, report.partial, report.ent_type] {
            assert_eq!(counts, ModeCounts::default());
            assert_prf(&counts, 1.0, 1.0, 1.0);
        }
    }
}
