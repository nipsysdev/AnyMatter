//! Reciprocal-rank fusion of the ask stage's two retrieval channels:
//! FTS5 keyword hits and sqlite-vec nearest-neighbor hits combine into
//! one candidate catch. Pure ranks in, fused candidates out — all SQL
//! and hydration live in the executor. The blend only decides WHICH
//! messages are found; display order is decided downstream
//! (newest-first, never reordered by relevance).

use crate::store::vec::KnnHit;

/// RRF smoothing constant (k=60); ranks are 0-based per channel — the
/// fusion recipe locked by the storage story.
pub(crate) const RRF_K: f64 = 60.0;

/// The keyword arm's fetch window: the same depth the keyword-only
/// degrade path fetches, so both paths see the same keyword pool. The
/// catch itself is still truncated by fused score (CATCH_SIZE) — when
/// the union overflows, a keyword hit can lose its slot to a stronger
/// vector hit.
pub(crate) const FTS_POOL: i64 = 32;

/// Chunk-level k for the vector arm: chunk vectors compete for slots,
/// so k counts chunks and the per-message collapse happens after.
pub(crate) const KNN_K: i64 = 32;

/// The fused candidate catch: top fused scores from the union of both
/// channels, at the depth the display path already handles.
pub(crate) const CATCH_SIZE: usize = 32;

/// Vector-arm admission gate (cosine distance; 0 = identical, 1 =
/// orthogonal). KNN always returns the k nearest rows no matter how
/// far they are, so without a gate every query over an embedded corpus
/// would seed the catch with unrelated mail and erase the honest
/// no-match. Near-orthogonal hits drop; the RRF recipe itself is
/// untouched.
pub(crate) const KNN_MAX_DISTANCE: f32 = 0.75;

/// One fused catch member: which channels found the message, at what
/// 0-based rank each, and the fused RRF score.
pub(crate) struct FusedCandidate {
    pub(crate) message_id: i64,
    pub(crate) fts_rank: Option<usize>,
    /// Which chunk-nearest rank the vector arm gave the message — the
    /// fusion recipe's per-channel evidence; production reads the
    /// score and keyword rank, tests pin this too.
    #[allow(dead_code)]
    pub(crate) knn_rank: Option<usize>,
    pub(crate) score: f64,
}

/// Fuse the keyword arm (`fts` = message ids in bm25 order, best
/// first) with the vector arm (raw chunk hits; the best distance per
/// message wins and orders that channel). A message one channel found
/// contributes that channel's term alone; a message both found takes
/// both. Output is ordered by fused score — ties break to the keyword
/// arm, then message id — and truncated to `catch`.
pub(crate) fn fuse(fts: &[i64], knn: &[KnnHit], catch: usize) -> Vec<FusedCandidate> {
    let mut best: std::collections::BTreeMap<i64, f32> = std::collections::BTreeMap::new();
    for hit in knn {
        best.entry(hit.message_id)
            .and_modify(|distance| *distance = distance.min(hit.distance))
            .or_insert(hit.distance);
    }
    let mut knn_ranked: Vec<(i64, f32)> = best.into_iter().collect();
    knn_ranked.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    let knn_rank: std::collections::HashMap<i64, usize> = knn_ranked
        .iter()
        .enumerate()
        .map(|(rank, (message_id, _))| (*message_id, rank))
        .collect();

    let mut candidates: Vec<FusedCandidate> = Vec::new();
    for (rank, message_id) in fts.iter().enumerate() {
        let knn_rank = knn_rank.get(message_id).copied();
        candidates.push(FusedCandidate {
            message_id: *message_id,
            fts_rank: Some(rank),
            knn_rank,
            score: rrf(rank) + knn_rank.map_or(0.0, rrf),
        });
    }
    for (rank, (message_id, _)) in knn_ranked.iter().enumerate() {
        if fts.contains(message_id) {
            continue;
        }
        candidates.push(FusedCandidate {
            message_id: *message_id,
            fts_rank: None,
            knn_rank: Some(rank),
            score: rrf(rank),
        });
    }
    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(
                a.fts_rank
                    .unwrap_or(usize::MAX)
                    .cmp(&b.fts_rank.unwrap_or(usize::MAX)),
            )
            .then(a.message_id.cmp(&b.message_id))
    });
    candidates.truncate(catch);
    candidates
}

fn rrf(rank: usize) -> f64 {
    1.0 / (RRF_K + rank as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn knn(message_id: i64, chunk_index: i64, distance: f32) -> KnnHit {
        KnnHit {
            message_id,
            chunk_index,
            distance,
        }
    }

    fn assert_score(candidate: &FusedCandidate, expected: f64) {
        assert!(
            (candidate.score - expected).abs() < 1e-12,
            "message {}: score was {}, want {expected}",
            candidate.message_id,
            candidate.score
        );
    }

    #[test]
    fn rrf_scores_are_the_locked_recipe() {
        let out = fuse(&[10, 11], &[knn(11, 0, 0.1), knn(12, 0, 0.4)], 32);
        // Message 11: fts rank 1 + knn rank 0 beats both single-channel
        // rank-0 hits; message 10 wins the 1/60 tie against message 12
        // because the keyword arm breaks cross-channel ties.
        assert_eq!(
            out.iter().map(|c| c.message_id).collect::<Vec<_>>(),
            vec![11, 10, 12]
        );
        assert_eq!(out[0].fts_rank, Some(1));
        assert_eq!(out[0].knn_rank, Some(0));
        assert_score(&out[0], 1.0 / 61.0 + 1.0 / 60.0);
        assert_eq!(out[1].fts_rank, Some(0));
        assert_eq!(out[1].knn_rank, None);
        assert_score(&out[1], 1.0 / 60.0);
        assert_eq!(out[2].fts_rank, None);
        assert_eq!(out[2].knn_rank, Some(1));
        assert_score(&out[2], 1.0 / 61.0);
    }

    #[test]
    fn chunk_hits_collapse_to_the_best_distance() {
        // Message 5's second chunk is its nearest; the collapsed 0.2
        // outranks message 6's 0.3.
        let out = fuse(&[], &[knn(5, 0, 0.9), knn(6, 0, 0.3), knn(5, 1, 0.2)], 32);
        assert_eq!(
            out.iter().map(|c| c.message_id).collect::<Vec<_>>(),
            vec![5, 6]
        );
        assert_eq!(out[0].knn_rank, Some(0));
        assert_eq!(out[1].knn_rank, Some(1));
    }

    #[test]
    fn equal_distances_tie_break_by_message_id() {
        let out = fuse(&[], &[knn(9, 0, 0.5), knn(4, 0, 0.5)], 32);
        assert_eq!(
            out.iter().map(|c| c.message_id).collect::<Vec<_>>(),
            vec![4, 9]
        );
    }

    #[test]
    fn empty_fts_arm_yields_knn_order() {
        let out = fuse(&[], &[knn(3, 0, 0.2), knn(8, 0, 0.7)], 32);
        assert_eq!(
            out.iter().map(|c| c.message_id).collect::<Vec<_>>(),
            vec![3, 8]
        );
        assert_score(&out[0], 1.0 / 60.0);
        assert_score(&out[1], 1.0 / 61.0);
        assert!(out.iter().all(|c| c.fts_rank.is_none()));
    }

    #[test]
    fn empty_knn_arm_yields_fts_order() {
        let out = fuse(&[11, 12], &[], 32);
        assert_eq!(
            out.iter().map(|c| c.message_id).collect::<Vec<_>>(),
            vec![11, 12]
        );
        assert_score(&out[0], 1.0 / 60.0);
        assert_score(&out[1], 1.0 / 61.0);
        assert!(out.iter().all(|c| c.knn_rank.is_none()));
    }

    #[test]
    fn both_arms_empty_yields_no_candidates() {
        assert!(fuse(&[], &[], 32).is_empty());
    }

    #[test]
    fn catch_keeps_the_top_fused_scores() {
        let fts: Vec<i64> = (0..40).collect();
        let out = fuse(&fts, &[], 32);
        assert_eq!(out.len(), 32);
        assert_eq!(out[0].message_id, 0);
        assert_eq!(out[31].message_id, 31);
    }

    #[test]
    fn cross_channel_score_ties_prefer_the_keyword_arm() {
        let out = fuse(&[7], &[knn(9, 0, 0.1)], 32);
        assert_eq!(out[0].message_id, 7);
        assert_eq!(out[1].message_id, 9);
        assert!((out[0].score - out[1].score).abs() < 1e-12);
    }
}
