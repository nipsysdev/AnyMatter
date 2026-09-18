//! Set-based precision/recall/F1 and order-insensitive list equality.

use std::collections::HashSet;
use std::hash::Hash;

/// Set precision/recall/F1. Both empty → (1.0, 1.0, 1.0); one side empty →
/// its rate is 0.0 (and the shared intersection is empty, so all rates fall
/// to 0.0).
pub fn set_prf1<T: Eq + Hash>(gold: &HashSet<T>, pred: &HashSet<T>) -> (f64, f64, f64) {
    if gold.is_empty() && pred.is_empty() {
        return (1.0, 1.0, 1.0);
    }
    let hits = gold.intersection(pred).count() as f64;
    let precision = if pred.is_empty() {
        0.0
    } else {
        hits / pred.len() as f64
    };
    let recall = if gold.is_empty() {
        0.0
    } else {
        hits / gold.len() as f64
    };
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    };
    (precision, recall, f1)
}

/// Order-insensitive comparison treating the slices as SETS (duplicates
/// collapse).
pub fn lists_equal_as_sets<T: Eq + Hash>(a: &[T], b: &[T]) -> bool {
    let set_a: HashSet<&T> = a.iter().collect();
    let set_b: HashSet<&T> = b.iter().collect();
    set_a == set_b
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

    fn set<T: Eq + Hash + Copy>(items: &[T]) -> HashSet<T> {
        items.iter().cloned().collect()
    }

    #[test]
    fn both_empty_scores_perfect() {
        let (p, r, f) = set_prf1::<u8>(&HashSet::new(), &HashSet::new());
        close(p, 1.0);
        close(r, 1.0);
        close(f, 1.0);
    }

    #[test]
    fn one_side_empty_scores_zero() {
        let gold = set(&["a", "b"]);
        let empty: HashSet<&str> = HashSet::new();
        let (p, r, f) = set_prf1(&gold, &empty);
        close(p, 0.0);
        close(r, 0.0);
        close(f, 0.0);
        let (p, r, f) = set_prf1(&empty, &gold);
        close(p, 0.0);
        close(r, 0.0);
        close(f, 0.0);
    }

    #[test]
    fn disjoint_sets_score_zero() {
        let gold = set(&["a", "b"]);
        let pred = set(&["c", "d"]);
        let (p, r, f) = set_prf1(&gold, &pred);
        close(p, 0.0);
        close(r, 0.0);
        close(f, 0.0);
    }

    #[test]
    fn half_overlap_scores_half() {
        let gold = set(&["a", "b", "c", "d"]);
        let pred = set(&["c", "d", "e", "f"]);
        let (p, r, f) = set_prf1(&gold, &pred);
        close(p, 0.5);
        close(r, 0.5);
        close(f, 0.5);
    }

    #[test]
    fn subset_prediction_trades_precision_for_recall() {
        let gold = set(&["a", "b", "c"]);
        let pred = set(&["a"]);
        let (p, r, f) = set_prf1(&gold, &pred);
        close(p, 1.0);
        close(r, 1.0 / 3.0);
        close(f, 0.5);
    }

    #[test]
    fn order_does_not_matter_for_list_equality() {
        assert!(lists_equal_as_sets(&["x", "y", "z"], &["z", "x", "y"]));
    }

    #[test]
    fn duplicates_collapse_for_list_equality() {
        assert!(lists_equal_as_sets(&[1, 1, 2], &[1, 2, 2]));
        assert!(lists_equal_as_sets(&[5], &[5, 5, 5]));
    }

    #[test]
    fn different_members_are_unequal_lists() {
        assert!(!lists_equal_as_sets(&["a", "b"], &["a", "c"]));
    }

    #[test]
    fn empty_lists_are_equal_sets() {
        assert!(lists_equal_as_sets::<u8>(&[], &[]));
        assert!(!lists_equal_as_sets(&[1], &[]));
    }
}
