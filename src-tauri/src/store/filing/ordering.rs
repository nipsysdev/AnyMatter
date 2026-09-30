//! Pure cold-start scheduler for the filing pipeline: pick the next
//! conversation to file from a snapshot of the claimable set.
//!
//! Ordering is lane, then class, then date, then id:
//! - lane: a conversation whose newest message is newer than the
//!   persisted anchor is live and outranks every catch-up bucket;
//!   buckets are 90 days wide, newest bucket first (bucket 0 is
//!   `[anchor-90d, anchor]` and keeps anchor-90d itself; bucket
//!   k >= 1 is `(anchor-(k+1)*90d, anchor-k*90d]`, so deeper bucket
//!   edges belong to their own bucket).
//! - class: human conversations before automated within a lane. The
//!   class arrives precomputed (the automated.rs sniff — any human
//!   member message makes the conversation human); this module never
//!   classifies.
//! - date: newest conversation (by newest message date) first.
//! - id: conversation id ascending breaks date ties. Import-band
//!   conversations (ids >= 2^62) are numerically far above mirrored
//!   ids, so mirrored conversations — unthreaded singletons (ids
//!   <= 0) included — win ties; deterministic and accepted.
//!
//! On top of the static order sits one interleave: picks repeat the
//! pattern H H H H A. The A slot takes the longest-waiting automated
//! conversation across ALL lanes — waiting is counted in scheduler
//! decisions since the conversation became claimable, never by clock
//! (law 9) — so aging can lift old automated mail past newer humans
//! and newer automated mail. Wait ties fall back to the static
//! automated order. When the slot's class is empty, it falls through
//! to the other class's static head.
//!
//! The scheduler is a pure function of its inputs: same cards +
//! anchor + state in, same pick and same advanced state out, forever.
//! The wait counters are decision history and cannot be derived from
//! a DB snapshot, so the caller persists `SchedulerState` between
//! decisions and hands it back unchanged.
//!
//! PRIVACY: nothing here touches message-derived text — ids, dates,
//! and booleans only.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

/// Catch-up bucket width: 90 days in milliseconds.
pub const WINDOW_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// One pick in five goes to the automated class: H H H H A.
const PATTERN_PERIOD: u64 = 5;

/// A claimable-set snapshot entry for one conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationCard {
    pub conversation_id: i64,
    /// Newest member message date, ms since epoch.
    pub newest_date_ms: i64,
    pub human: bool,
    /// False when the conversation has nothing left to file (all
    /// filed, bodies not ready, or terminal-failed wholesale).
    pub claimable: bool,
}

/// The scheduler's own bookkeeping, persisted by the filing tick
/// between decisions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SchedulerState {
    /// Picks made (calls that took a conversation — including defers,
    /// which claim and return without deciding). Pick index
    /// `picks % 5 == 4` is the A slot.
    pub picks: u64,
    /// Decisions each claimable conversation has waited out without
    /// being picked. Pruned to the current claimable set on every
    /// call, so the persisted state stays bounded.
    pub waits: BTreeMap<i64, u64>,
}

/// The next conversation to file, or `None` when nothing is claimable.
///
/// One call is one scheduler decision. On `Some`, `picks` advances by
/// one, every claimable conversation except the pick ages by one, the
/// pick's own counter resets, and ids no longer in the claimable set
/// fall away. On `None` the state is only pruned.
pub fn next_conversation(
    cards: &[ConversationCard],
    anchor_ms: i64,
    state: &mut SchedulerState,
) -> Option<i64> {
    let claimable: Vec<&ConversationCard> = cards.iter().filter(|c| c.claimable).collect();
    if claimable.is_empty() {
        state.waits.clear();
        return None;
    }
    let humans_exist = claimable.iter().any(|c| c.human);
    let automated_exist = claimable.iter().any(|c| !c.human);
    let picked = if state.picks % PATTERN_PERIOD == PATTERN_PERIOD - 1 && automated_exist {
        a_slot_pick(&claimable, anchor_ms, &state.waits)
    } else if humans_exist {
        head_of_class(&claimable, anchor_ms, true)
    } else {
        head_of_class(&claimable, anchor_ms, false)
    };
    let pick_id = picked.expect("a non-empty claimable set always yields a pick");
    for card in &claimable {
        if card.conversation_id != pick_id {
            *state.waits.entry(card.conversation_id).or_insert(0) += 1;
        }
    }
    state.waits.remove(&pick_id);
    state.picks += 1;
    let claimable_ids: HashSet<i64> = claimable.iter().map(|c| c.conversation_id).collect();
    state.waits.retain(|id, _| claimable_ids.contains(id));
    Some(pick_id)
}

/// Live lane `(0, 0)` or catch-up bucket `(1, k)`; smaller ranks
/// first. Per the spec's brackets: bucket 0 is `[anchor-90d, anchor]`
/// and keeps its closed left edge, while every deeper bucket owns its
/// closed right edge — the only double-claimed seam (anchor-90d)
/// resolves to bucket 0.
fn lane_rank(newest_date_ms: i64, anchor_ms: i64) -> (i64, i64) {
    if newest_date_ms > anchor_ms {
        (0, 0)
    } else {
        let below = anchor_ms - newest_date_ms;
        let bucket = if below == WINDOW_MS {
            0
        } else {
            below / WINDOW_MS
        };
        (1, bucket)
    }
}

/// Total static order within a class: better lane, newer date, then
/// smaller conversation id.
fn class_order(a: &ConversationCard, b: &ConversationCard, anchor_ms: i64) -> Ordering {
    lane_rank(a.newest_date_ms, anchor_ms)
        .cmp(&lane_rank(b.newest_date_ms, anchor_ms))
        .then_with(|| b.newest_date_ms.cmp(&a.newest_date_ms))
        .then_with(|| a.conversation_id.cmp(&b.conversation_id))
}

/// The static head of one class: best lane, then newest, then lowest
/// id.
fn head_of_class(claimable: &[&ConversationCard], anchor_ms: i64, human: bool) -> Option<i64> {
    claimable
        .iter()
        .filter(|c| c.human == human)
        .min_by(|a, b| class_order(a, b, anchor_ms))
        .map(|c| c.conversation_id)
}

/// The A slot: longest-waiting automated conversation, any lane.
/// Wait ties fall back to the static automated order.
fn a_slot_pick(
    claimable: &[&ConversationCard],
    anchor_ms: i64,
    waits: &BTreeMap<i64, u64>,
) -> Option<i64> {
    let wait_of = |id: i64| waits.get(&id).copied().unwrap_or(0);
    claimable
        .iter()
        .filter(|c| !c.human)
        .max_by(|a, b| {
            wait_of(a.conversation_id)
                .cmp(&wait_of(b.conversation_id))
                .then_with(|| class_order(b, a, anchor_ms))
        })
        .map(|c| c.conversation_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANCHOR: i64 = 1_700_000_000_000;

    fn card(id: i64, newest_date_ms: i64, human: bool) -> ConversationCard {
        ConversationCard {
            conversation_id: id,
            newest_date_ms,
            human,
            claimable: true,
        }
    }

    /// Drain like the filing tick does: every pick leaves the
    /// claimable set on the next snapshot. Bounded so a broken
    /// scheduler fails instead of hanging.
    fn drain(
        cards: &mut [ConversationCard],
        anchor_ms: i64,
        state: &mut SchedulerState,
    ) -> Vec<i64> {
        let mut picked = Vec::new();
        for _ in 0..cards.len() + 1 {
            match next_conversation(cards, anchor_ms, state) {
                Some(id) => {
                    if let Some(c) = cards.iter_mut().find(|c| c.conversation_id == id) {
                        c.claimable = false;
                    }
                    picked.push(id);
                }
                None => return picked,
            }
        }
        panic!("scheduler did not drain within cards.len() decisions");
    }

    #[test]
    fn window_boundaries_pin_bucket_edges() {
        assert_eq!(lane_rank(ANCHOR + 1, ANCHOR), (0, 0));
        assert_eq!(
            lane_rank(ANCHOR, ANCHOR),
            (1, 0),
            "exactly anchor is bucket 0, not live"
        );
        assert_eq!(
            lane_rank(ANCHOR - WINDOW_MS, ANCHOR),
            (1, 0),
            "anchor-90d is bucket 0's left edge"
        );
        assert_eq!(lane_rank(ANCHOR - WINDOW_MS + 1, ANCHOR), (1, 0));
        assert_eq!(
            lane_rank(ANCHOR - WINDOW_MS - 1, ANCHOR),
            (1, 1),
            "one ms deeper is bucket 1"
        );
        assert_eq!(
            lane_rank(ANCHOR - 2 * WINDOW_MS, ANCHOR),
            (1, 2),
            "deeper bucket edges belong to their own bucket"
        );

        let mut cards = vec![
            card(1, ANCHOR, true),
            card(2, ANCHOR - WINDOW_MS, true),
            card(3, ANCHOR - WINDOW_MS + 1, true),
            card(4, ANCHOR - WINDOW_MS - 1, true),
        ];
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        assert_eq!(picked, vec![1, 3, 2, 4], "bucket 0 by date, then bucket 1");
    }

    #[test]
    fn live_lane_beats_every_bucket_within_a_class() {
        let mut cards = vec![
            card(2, ANCHOR, true),
            card(1, ANCHOR + 1, true),
            card(12, ANCHOR - 1, false),
            card(11, ANCHOR + 1, false),
        ];
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        // Humans first (live then bucket); with humans drained the
        // fall-through takes the live automated before the bucket one.
        assert_eq!(picked, vec![1, 2, 11, 12]);
    }

    #[test]
    fn human_before_automated_within_a_lane() {
        let mut cards = vec![card(1, ANCHOR - 10, true), card(2, ANCHOR - 1, false)];
        let mut state = SchedulerState::default();
        assert_eq!(
            next_conversation(&cards, ANCHOR, &mut state),
            Some(1),
            "the older human beats the newer automated on an H slot"
        );
        cards[0].claimable = false;
        assert_eq!(
            next_conversation(&cards, ANCHOR, &mut state),
            Some(2),
            "with humans drained the automated goes next"
        );
    }

    #[test]
    fn newest_first_within_a_class() {
        let mut cards = vec![
            card(5, ANCHOR - 3, true),
            card(2, ANCHOR - 1, true),
            card(9, ANCHOR - 1, true),
            card(1, ANCHOR - 2, true),
        ];
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        assert_eq!(picked, vec![2, 9, 1, 5]);
    }

    #[test]
    fn date_ties_break_on_id_ascending_across_origin_bands() {
        let import_base = 1i64 << 62;
        let mut cards = vec![
            card(import_base + 2, ANCHOR - 1, true),
            card(import_base + 1, ANCHOR - 1, true),
            card(7, ANCHOR - 1, true),
            card(-9, ANCHOR - 1, true),
        ];
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        // Mirrored ids (including the negative unthreaded band) sort
        // below the import band, so they win ties.
        assert_eq!(picked, vec![-9, 7, import_base + 1, import_base + 2]);
    }

    /// The contract test: five humans and three automated spanning the
    /// live lane, bucket 0, and bucket 1, drained from a fresh state.
    #[test]
    fn mixed_set_follows_h_h_h_h_a_exactly() {
        let mut cards = vec![
            card(1, ANCHOR + 10, true),
            card(2, ANCHOR - 5, true),
            card(3, ANCHOR - 6, true),
            card(4, ANCHOR - 7, true),
            card(5, ANCHOR - 8, true),
            card(11, ANCHOR + 5, false),
            card(12, ANCHOR - 10, false),
            card(13, ANCHOR - WINDOW_MS - 5, false),
        ];
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        // Four humans (live first, then bucket 0 by date), then the A
        // slot takes an automated conversation even though a fifth
        // human remains — the live automated wins the all-equal wait
        // tie by lane; the last human and both bucket automateds
        // follow by fall-through order.
        assert_eq!(picked, vec![1, 2, 3, 4, 11, 5, 12, 13]);
        assert_eq!(state.picks, 8);
        assert!(state.waits.is_empty(), "a drained set prunes every wait");
    }

    #[test]
    fn a_slot_takes_the_longest_waiting_automated() {
        let cards = vec![
            card(21, ANCHOR - 1, true),
            card(22, ANCHOR - 2, true),
            card(23, ANCHOR - 3, true),
            card(24, ANCHOR - 4, true),
            card(31, ANCHOR + 50, false),
            card(32, ANCHOR - 2 * WINDOW_MS - 5, false),
        ];
        // Mid-flight: pick index 4 is the A slot; the bucket-2
        // automated has waited out four decisions, the live newcomer
        // just became claimable.
        let mut state = SchedulerState {
            picks: 4,
            waits: BTreeMap::from([(32, 4)]),
        };
        assert_eq!(
            next_conversation(&cards, ANCHOR, &mut state),
            Some(32),
            "aging lifts the waiting backlog automated past the live newcomer"
        );
        assert_eq!(state.picks, 5);
        assert_eq!(
            state.waits.get(&31),
            Some(&1),
            "the newcomer aged one decision"
        );
        assert!(
            state.waits.contains_key(&21),
            "claimable humans age alongside"
        );
        assert!(!state.waits.contains_key(&32), "the pick's counter resets");
    }

    #[test]
    fn all_human_set_ignores_the_a_slot() {
        let mut cards: Vec<ConversationCard> = (1..=6).map(|i| card(i, ANCHOR - i, true)).collect();
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        assert_eq!(
            picked,
            vec![1, 2, 3, 4, 5, 6],
            "static newest-first even on the would-be A slot (pick index 4)"
        );
    }

    #[test]
    fn all_automated_set_falls_through_on_h_slots() {
        let mut cards: Vec<ConversationCard> =
            (1..=6).map(|i| card(i, ANCHOR - i, false)).collect();
        let mut state = SchedulerState::default();
        let picked = drain(&mut cards, ANCHOR, &mut state);
        // H slots fall through to the static automated head; the A
        // slot at index 4 sees an all-equal wait tie and keeps the
        // static order too.
        assert_eq!(picked, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn empty_set_picks_none() {
        let mut state = SchedulerState {
            picks: 7,
            waits: BTreeMap::from([(3, 2)]),
        };
        assert_eq!(next_conversation(&[], ANCHOR, &mut state), None);
        assert_eq!(state.picks, 7, "no decision happened");
        assert!(state.waits.is_empty(), "stale waits are pruned");
    }

    #[test]
    fn unclaimable_cards_are_invisible() {
        let mut done = card(1, ANCHOR + 999, true);
        done.claimable = false;
        let mut failed = card(11, ANCHOR + 500, false);
        failed.claimable = false;
        let mut cards = vec![done, failed, card(2, ANCHOR - 1, true)];
        let mut state = SchedulerState::default();
        assert_eq!(next_conversation(&cards, ANCHOR, &mut state), Some(2));
        assert!(
            !state.waits.contains_key(&1) && !state.waits.contains_key(&11),
            "unclaimable conversations never age"
        );
        cards[2].claimable = false;
        assert_eq!(next_conversation(&cards, ANCHOR, &mut state), None);
    }

    #[test]
    fn same_inputs_same_output_forever() {
        let base = vec![
            card(1, ANCHOR + 10, true),
            card(2, ANCHOR - 5, true),
            card(3, ANCHOR - 6, true),
            card(4, ANCHOR - 7, true),
            card(5, ANCHOR - 8, true),
            card(11, ANCHOR + 5, false),
            card(12, ANCHOR - 10, false),
            card(13, ANCHOR - WINDOW_MS - 5, false),
        ];
        let mut state_a = SchedulerState::default();
        let mut cards_a = base.clone();
        let seq_a = drain(&mut cards_a, ANCHOR, &mut state_a);
        let mut state_b = SchedulerState::default();
        let mut cards_b = base.clone();
        let seq_b = drain(&mut cards_b, ANCHOR, &mut state_b);
        assert_eq!(seq_a, seq_b);
        assert_eq!(state_a, state_b, "the advanced state is reproducible too");

        let mut mid_a = SchedulerState {
            picks: 3,
            waits: BTreeMap::from([(12, 2), (13, 2)]),
        };
        let mut mid_b = mid_a.clone();
        assert_eq!(
            next_conversation(&base, ANCHOR, &mut mid_a),
            next_conversation(&base, ANCHOR, &mut mid_b)
        );
        assert_eq!(mid_a, mid_b);
    }
}
