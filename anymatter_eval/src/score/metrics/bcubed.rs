//! B³ (Bagga & Baldwin) clustering F1 with CoNLL-scorer conventions.

use std::collections::HashMap;

/// Mention-weighted B³ precision, recall, and F1 for two partitions of the
/// same mentions, given as aligned per-mention cluster ids.
///
/// `None` marks a mention absent from that partition (missed on the
/// reference side, spurious on the response side) and matches nothing, not
/// even another `None`. A mention's numerator counts the mentions sharing
/// its cluster on BOTH sides; precision divides that by the response
/// cluster size and averages over mentions the response has, recall by the
/// reference cluster size over mentions the reference has. F1 is the
/// harmonic mean of the aggregate precision and recall (the CoNLL-scorer
/// choice, not the mean of per-mention F1). No mention present on either
/// side resolves to perfect agreement; a fully absent side scores 0.0.
pub fn b_cubed(reference: &[Option<u64>], response: &[Option<u64>]) -> (f64, f64, f64) {
    assert_eq!(
        reference.len(),
        response.len(),
        "B³ compares aligned per-mention cluster ids"
    );
    if !reference.iter().any(|c| c.is_some()) && !response.iter().any(|c| c.is_some()) {
        return (1.0, 1.0, 1.0);
    }
    let precision = side_aggregate(response, reference);
    let recall = side_aggregate(reference, response);
    let f1 = if precision + recall > 0.0 {
        2.0 * precision * recall / (precision + recall)
    } else {
        0.0
    };
    (precision, recall, f1)
}

/// Mean of overlap/|own cluster| over the mentions present on `side`,
/// where a mention's overlap counts mentions in its cluster on both
/// partitions (0 when the mention is absent from the other side). A side
/// carrying no mentions scores 0.0.
fn side_aggregate(side: &[Option<u64>], other: &[Option<u64>]) -> f64 {
    let mut cluster_sizes: HashMap<u64, u64> = HashMap::new();
    for cluster in side.iter().flatten() {
        *cluster_sizes.entry(*cluster).or_insert(0) += 1;
    }
    let mut overlaps: HashMap<(u64, u64), u64> = HashMap::new();
    for (mine, theirs) in side.iter().zip(other) {
        if let (Some(mine), Some(theirs)) = (mine, theirs) {
            *overlaps.entry((*mine, *theirs)).or_insert(0) += 1;
        }
    }
    let mut sum = 0.0;
    let mut mentions = 0u64;
    for (mine, theirs) in side.iter().zip(other) {
        if let Some(cluster) = mine {
            let overlap = match theirs {
                Some(paired) => overlaps[&(*cluster, *paired)],
                None => 0,
            };
            sum += overlap as f64 / cluster_sizes[cluster] as f64;
            mentions += 1;
        }
    }
    if mentions == 0 {
        0.0
    } else {
        sum / mentions as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-12,
            "expected {expected}, got {actual}"
        );
    }

    fn close_triple(actual: (f64, f64, f64), expected: (f64, f64, f64)) {
        close(actual.0, expected.0);
        close(actual.1, expected.1);
        close(actual.2, expected.2);
    }

    #[test]
    fn split_partitions_cut_recall_only() {
        let reference = [Some(0), Some(0), Some(0), Some(0), Some(1), Some(1)];
        let response = [Some(0), Some(0), Some(1), Some(1), Some(2), Some(2)];
        close_triple(b_cubed(&reference, &response), (1.0, 2.0 / 3.0, 0.8));
    }

    #[test]
    fn merged_partitions_cut_precision_only() {
        let reference = [Some(0), Some(0), Some(1), Some(1)];
        let response = [Some(0), Some(0), Some(0), Some(0)];
        close_triple(b_cubed(&reference, &response), (0.5, 1.0, 2.0 / 3.0));
    }

    #[test]
    fn response_singletons_keep_precision_drop_recall() {
        let reference = [Some(0), Some(0), Some(0), Some(0)];
        let response = [Some(0), Some(1), Some(2), Some(3)];
        close_triple(b_cubed(&reference, &response), (1.0, 0.25, 0.4));
    }

    #[test]
    fn identical_partitions_score_one() {
        let labels = [Some(0), Some(3), Some(3), Some(1), Some(1), Some(1)];
        close_triple(b_cubed(&labels, &labels), (1.0, 1.0, 1.0));
    }

    #[test]
    fn twinless_mentions_follow_the_conll_fixture() {
        // Pradhan et al. §4.2: e is missed, h and i are spurious.
        let reference = [
            Some(0),
            Some(0),
            Some(0),
            Some(1),
            Some(1),
            Some(1),
            Some(1),
            None,
            None,
        ];
        let response = [
            Some(0),
            Some(0),
            Some(1),
            Some(1),
            None,
            Some(2),
            Some(2),
            Some(2),
            Some(2),
        ];
        // The paper's printed 0.46 is F computed on the rounded P/R pair.
        close_triple(
            b_cubed(&reference, &response),
            (0.5, 5.0 / 12.0, 5.0 / 11.0),
        );
    }

    #[test]
    fn swapping_sides_swaps_precision_and_recall() {
        let reference = [Some(0), Some(0), Some(0), Some(1), Some(1), None];
        let response = [Some(0), Some(1), Some(1), Some(1), Some(2), Some(2)];
        let (p, r, f) = b_cubed(&reference, &response);
        let (swapped_p, swapped_r, swapped_f) = b_cubed(&response, &reference);
        close(swapped_p, r);
        close(swapped_r, p);
        close(swapped_f, f);
    }

    #[test]
    fn degenerate_cases_follow_the_convention() {
        close_triple(b_cubed(&[], &[]), (1.0, 1.0, 1.0));
        close_triple(b_cubed(&[None, None], &[None, None]), (1.0, 1.0, 1.0));
        close_triple(b_cubed(&[Some(0), Some(1)], &[None, None]), (0.0, 0.0, 0.0));
    }
}
