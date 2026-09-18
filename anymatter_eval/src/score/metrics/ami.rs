//! Adjusted mutual information (Vinh et al.), pinned to sklearn's contract:
//! arithmetic averaging of the entropies and natural logarithms.

use std::collections::HashMap;
use std::hash::Hash;

/// Chance-adjusted shared information between two partitions.
///
/// AMI corrects MI by the expected MI under a hypergeometric model with
/// fixed margins, so random labelings score near zero regardless of cluster
/// counts. Degenerate quotients (single-cluster vs single-cluster, or fewer
/// than two items) resolve to 1.0, matching sklearn.
pub fn adjusted_mutual_information<T: Hash + Eq>(a: &[T], b: &[T]) -> f64 {
    assert_eq!(
        a.len(),
        b.len(),
        "AMI compares label vectors over the same items"
    );
    if a.len() < 2 {
        return 1.0;
    }
    let n = a.len() as u64;
    let (labels_a, labels_b) = dense_labels(a, b);
    let (rows, cols, table) = contingency(&labels_a, &labels_b);

    let mut row_sums = vec![0u64; rows];
    let mut col_sums = vec![0u64; cols];
    for i in 0..rows {
        for j in 0..cols {
            let c = table[i * cols + j];
            row_sums[i] += c;
            col_sums[j] += c;
        }
    }

    let ln_fact = ln_factorial_table(n);
    let ln_choose =
        |x: u64, y: u64| ln_fact[x as usize] - ln_fact[y as usize] - ln_fact[(x - y) as usize];

    let entropy = |sums: &[u64]| -> f64 {
        sums.iter()
            .filter(|&&s| s > 0)
            .map(|&s| {
                let p = s as f64 / n as f64;
                -p * p.ln()
            })
            .sum()
    };
    let h_a = entropy(&row_sums);
    let h_b = entropy(&col_sums);

    let mut mi = 0.0f64;
    for i in 0..rows {
        for j in 0..cols {
            let c = table[i * cols + j];
            if c == 0 {
                continue;
            }
            let p = c as f64 / n as f64;
            mi += p * ((c * n) as f64 / (row_sums[i] * col_sums[j]) as f64).ln();
        }
    }

    // The expectation runs over EVERY contingency cell, including cells
    // whose count is zero — skipping them is the classic AMI bug.
    let mut expected_mi = 0.0f64;
    for &a_i in &row_sums {
        for &b_j in &col_sums {
            let k_lo = a_i.saturating_add(b_j).saturating_sub(n).max(1);
            let k_hi = a_i.min(b_j);
            for k in k_lo..=k_hi {
                let log_prob = ln_choose(a_i, k) + ln_choose(n - a_i, b_j - k) - ln_choose(n, b_j);
                let weight = (k as f64 / n as f64) * ((n * k) as f64 / (a_i * b_j) as f64).ln();
                expected_mi += log_prob.exp() * weight;
            }
        }
    }

    let denominator = 0.5 * (h_a + h_b) - expected_mi;
    if denominator == 0.0 {
        return 1.0;
    }
    (mi - expected_mi) / denominator
}

fn ln_factorial_table(n: u64) -> Vec<f64> {
    let mut table = Vec::with_capacity(n as usize + 1);
    table.push(0.0);
    let mut acc = 0.0f64;
    for i in 1..=n {
        acc += (i as f64).ln();
        table.push(acc);
    }
    table
}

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
    use crate::score::metrics::testutil;

    fn close(actual: f64, expected: f64, tol: f64) {
        assert!(
            (actual - expected).abs() < tol,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn sklearn_docstring_fixtures() {
        close(
            adjusted_mutual_information(&[0, 0, 1, 1], &[0, 0, 1, 1]),
            1.0,
            1e-9,
        );
        close(
            adjusted_mutual_information(&[0, 0, 1, 1], &[1, 1, 0, 0]),
            1.0,
            1e-9,
        );
        close(
            adjusted_mutual_information(&[0, 0, 0, 0], &[0, 1, 2, 3]),
            0.0,
            1e-9,
        );
    }

    #[test]
    fn torchmetrics_negative_quarter_fixture() {
        // arithmetic averaging yields exactly -0.25 for this pair
        close(
            adjusted_mutual_information(&[2, 1, 0, 1, 0], &[0, 2, 1, 1, 0]),
            -0.25,
            1e-9,
        );
    }

    #[test]
    fn degenerate_cases_follow_the_convention() {
        close(
            adjusted_mutual_information(&[0, 0, 0, 0], &[0, 0, 0, 0]),
            1.0,
            1e-9,
        );
        close(adjusted_mutual_information(&[7], &[3]), 1.0, 1e-9);
    }

    #[test]
    fn permuting_and_relabeling_change_nothing() {
        let a = [0, 0, 1, 1, 2, 2, 2, 3];
        let b = [5, 5, 5, 6, 6, 7, 7, 7];
        let permutation = [3usize, 0, 6, 1, 7, 2, 5, 4];
        let pa: Vec<i32> = permutation.iter().map(|&i| a[i]).collect();
        let pb: Vec<i32> = permutation.iter().map(|&i| b[i]).collect();
        close(
            adjusted_mutual_information(&a, &b),
            adjusted_mutual_information(&pa, &pb),
            1e-12,
        );
    }

    #[test]
    fn symmetric_in_its_arguments() {
        let a = [0, 0, 1, 1, 2];
        let b = [0, 1, 1, 2, 2];
        close(
            adjusted_mutual_information(&a, &b),
            adjusted_mutual_information(&b, &a),
            1e-12,
        );
    }

    #[test]
    fn random_labelings_stay_near_zero() {
        let mut seed = 0x5EED_0002u64;
        let mut mean = 0.0;
        for _ in 0..5 {
            let a = testutil::random_labels(&mut seed, 200, 20);
            let b = testutil::random_labels(&mut seed, 200, 20);
            mean += adjusted_mutual_information(&a, &b);
        }
        mean /= 5.0;
        assert!(
            mean.abs() < 0.15,
            "chance AMI should stay near zero, got {mean}"
        );
    }
}
