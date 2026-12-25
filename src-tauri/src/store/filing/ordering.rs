//! Pure cold-start scheduler. Order: lane (live beats catch-up; 90-day buckets, newest first),
//! class (human before automated — precomputed by the automated sniff, never re-classified
//! here), date (newest first), id ascending (legacy and unthreaded ids win ties over import-band
//! ids — deterministic, accepted).
//! One interleave: picks repeat H H H H A, the A slot taking the longest-waiting automated
//! conversation across ALL lanes, wait counted in scheduler decisions, never clock.
//! Pure function: same inputs → same pick + advanced state; wait counters cannot be derived from
//! a snapshot, so the caller persists SchedulerState.
//! PRIVACY: ids, dates, booleans only.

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
    /// Picks made (including defers, which claim and return without deciding); `picks % 5 == 4`
    /// is the A slot.
    pub picks: u64,
    /// Wait counters, pruned to the current claimable set on every call, so the persisted state
    /// stays bounded.
    pub waits: BTreeMap<i64, u64>,
}

/// One call is one scheduler decision. On `Some`, `picks` advances by one, every claimable
/// conversation except the pick ages by one, and ids outside the claimable set fall away; on
/// `None` the state is only pruned.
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

/// Live lane `(0, 0)` or catch-up bucket `(1, k)`; bucket 0 keeps its closed left edge, every
/// deeper bucket owns its closed right edge — the double-claimed seam (anchor-90d) resolves to
/// bucket 0.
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

    /// Every pick leaves the claimable set on the next snapshot; bounded so a broken scheduler
    /// fails instead of hanging.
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
        // Legacy ids (including the negative unthreaded band) sort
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
        // The A slot takes an automated conversation even though a fifth human remains — the
        // live automated wins the all-equal wait tie by lane; the rest follow by fall-through
        // order.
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
        // Pick index 4 is the A slot; the bucket-2 automated has waited out four decisions.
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
        // H slots fall through to the static automated head; the A slot keeps the static order
        // on an all-equal wait tie.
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
