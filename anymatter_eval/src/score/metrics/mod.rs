//! Pure scoring metrics. Every function is deterministic and side-effect
//! free; numeric fixtures come from the papers and reference
//! implementations (sklearn, torchmetrics, nervaluate, CoNLL scorer).

mod ami;
mod ari;
mod bcubed;
mod ner;
mod sets;

pub use ami::adjusted_mutual_information;
pub use ari::adjusted_rand_index;
pub use bcubed::b_cubed;
pub use ner::{score_ner, ModeCounts, NerReport, Span};
pub use sets::{lists_equal_as_sets, set_prf1};

#[cfg(test)]
pub(super) mod testutil {
    /// Minimal deterministic RNG (Knuth 64-bit LCG) so property tests never
    /// depend on an external crate and never flake across runs.
    pub fn lcg_next(seed: &mut u64) -> u64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *seed >> 33
    }

    pub fn random_labels(seed: &mut u64, n: usize, clusters: u64) -> Vec<u64> {
        (0..n).map(|_| lcg_next(seed) % clusters).collect()
    }
}
