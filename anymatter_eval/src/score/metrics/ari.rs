//! Adjusted Rand index (Hubert & Arabie 1985), sklearn conventions.

use std::collections::HashMap;
use std::hash::Hash;

/// Chance-adjusted agreement between two partitions of the same items.
///
/// Identical partitions (up to relabeling) score exactly 1.0; discordant
/// ones can go negative. Degenerate quotients (fewer than two items, or
/// both partitions carrying the same single degenerate structure) resolve
/// to 1.0, matching sklearn's convention.
pub fn adjusted_rand_index<T: Hash + Eq>(a: &[T], b: &[T]) -> f64 {
    assert_eq!(
        a.len(),
        b.len(),
        "ARI compares label vectors over the same items"
    );
    if a.len() < 2 {
        return 1.0;
    }
    let (labels_a, labels_b) = dense_labels(a, b);
    let (rows, cols, table) = contingency(&labels_a, &labels_b);
    let n = a.len() as u64;

    let mut cell_pairs = 0u64;
    let mut row_sums = Vec::with_capacity(rows);
    for i in 0..rows {
        let mut row_sum = 0u64;
        for j in 0..cols {
            let c = table[i * cols + j];
            if c >= 2 {
                cell_pairs += c * (c - 1) / 2;
            }
            row_sum += c;
        }
        row_sums.push(row_sum);
    }
    let mut col_sums = Vec::with_capacity(cols);
    for j in 0..cols {
        let mut col_sum = 0u64;
        for i in 0..rows {
            col_sum += table[i * cols + j];
        }
        col_sums.push(col_sum);
    }

    let sum_row_pairs: u64 = row_sums.iter().copied().map(pairs).sum();
    let sum_col_pairs: u64 = col_sums.iter().copied().map(pairs).sum();
    let expected = (sum_row_pairs as f64 * sum_col_pairs as f64) / pairs(n) as f64;
    let denominator = 0.5 * (sum_row_pairs + sum_col_pairs) as f64 - expected;
    if denominator == 0.0 {
        return 1.0;
    }
    (cell_pairs as f64 - expected) / denominator
}

fn pairs(n: u64) -> u64 {
    if n < 2 {
        0
    } else {
        n * (n - 1) / 2
    }
}

/// Map arbitrary labels of both sides to dense u64 cluster ids (per side).
fn dense_labels<'a, T: Hash + Eq>(a: &'a [T], b: &'a [T]) -> (Vec<u64>, Vec<u64>) {
    let mut map_a: HashMap<&'a T, u64> = HashMap::new();
    let mut map_b: HashMap<&'a T, u64> = HashMap::new();
    let labels_a = a
        .iter()
        .map(|x| {
            let next = map_a.len() as u64;
            *map_a.entry(x).or_insert(next)
        })
        .collect();
    let labels_b = b
        .iter()
        .map(|y| {
            let next = map_b.len() as u64;
            *map_b.entry(y).or_insert(next)
        })
        .collect();
    (labels_a, labels_b)
}

fn contingency(a: &[u64], b: &[u64]) -> (usize, usize, Vec<u64>) {
    let rows = a.iter().copied().max().map_or(0, |m| m as usize + 1);
    let cols = b.iter().copied().max().map_or(0, |m| m as usize + 1);
    let mut table = vec![0u64; rows * cols];
    for (x, y) in a.iter().zip(b) {
        table[*x as usize * cols + *y as usize] += 1;
    }
    (rows, cols, table)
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

    #[test]
    fn sklearn_docstring_fixtures() {
        close(adjusted_rand_index(&[0, 0, 1, 1], &[0, 0, 1, 1]), 1.0);
        close(adjusted_rand_index(&[0, 0, 1, 1], &[1, 1, 0, 0]), 1.0);
        close(adjusted_rand_index(&[0, 0, 1, 2], &[0, 0, 1, 1]), 4.0 / 7.0);
        close(adjusted_rand_index(&[0, 0, 1, 1], &[0, 1, 0, 1]), -0.5);
        close(adjusted_rand_index(&[0, 0, 0, 0], &[0, 1, 2, 3]), 0.0);
    }

    #[test]
    fn degenerate_cases_follow_the_convention() {
        close(adjusted_rand_index(&[0, 0, 0, 0], &[0, 0, 0, 0]), 1.0);
        close(adjusted_rand_index(&[7], &[3]), 1.0);
    }

    #[test]
    fn relabeling_either_side_changes_nothing() {
        let a = [0, 0, 1, 1, 2, 2, 2, 3];
        let b = [5, 5, 5, 6, 6, 7, 7, 7];
        let relabeled: Vec<i32> = a.iter().map(|&x| x + 100).collect();
        let shifted: Vec<i32> = b.iter().map(|&x| 3 * x - 1).collect();
        close(
            adjusted_rand_index(&a, &b),
            adjusted_rand_index(&relabeled, &shifted),
        );
    }

    #[test]
    fn permuting_items_changes_nothing() {
        let a = [0, 0, 1, 1, 2, 2, 2, 3];
        let b = [1, 1, 0, 2, 2, 0, 3, 3];
        let permutation = [3usize, 0, 6, 1, 7, 2, 5, 4];
        let pa: Vec<i32> = permutation.iter().map(|&i| a[i]).collect();
        let pb: Vec<i32> = permutation.iter().map(|&i| b[i]).collect();
        close(adjusted_rand_index(&a, &b), adjusted_rand_index(&pa, &pb));
    }

    #[test]
    fn symmetric_in_its_arguments() {
        let a = [0, 0, 1, 1, 2];
        let b = [0, 1, 1, 2, 2];
        close(adjusted_rand_index(&a, &b), adjusted_rand_index(&b, &a));
    }

    #[test]
    fn random_labelings_stay_near_chance() {
        let mut seed = 0x5EED_0001u64;
        let mut total = 0.0;
        for _ in 0..5 {
            let a = crate::score::metrics::testutil::random_labels(&mut seed, 200, 20);
            let b = crate::score::metrics::testutil::random_labels(&mut seed, 200, 20);
            let score = adjusted_rand_index(&a, &b);
            assert!(score < 0.2, "chance ARI should stay small, got {score}");
            total += score;
        }
        assert!(total / 5.0 > -0.2, "chance ARI mean drifted: {total}");
    }
}
