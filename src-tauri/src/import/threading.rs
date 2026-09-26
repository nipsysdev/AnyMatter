//! Pure thread grouping (deterministic, no chrono): union-find over
//! EVERY message-id a message mentions — its own Message-ID,
//! In-Reply-To, and all References entries. Two messages share a
//! conversation when their mentioned-mid sets connect, directly or
//! transitively, so reply chains, branches, and the broken-threading
//! case (siblings referencing a missing parent mid) all merge. A
//! message mentioning nothing is its own singleton conversation;
//! every message lands in one.

use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ThreadMessage {
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
}

impl ThreadMessage {
    fn mentioned(&self) -> impl Iterator<Item = &str> {
        self.message_id
            .as_deref()
            .into_iter()
            .chain(self.in_reply_to.as_deref())
            .chain(self.references.iter().map(String::as_str))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Threads {
    /// Conversation group index per input message, in input order.
    pub(crate) group_of: Vec<usize>,
    /// One member list per conversation: input indices in mbox order.
    pub(crate) groups: Vec<Vec<usize>>,
}

pub(crate) fn group_threads(messages: &[ThreadMessage]) -> Threads {
    let mut parent: Vec<usize> = Vec::new();
    let mut mid_node: HashMap<&str, usize> = HashMap::new();
    let mut message_node: Vec<Option<usize>> = vec![None; messages.len()];

    for (i, message) in messages.iter().enumerate() {
        let mut first: Option<usize> = None;
        for mid in message.mentioned() {
            let mid = normalize_mid(mid);
            if mid.is_empty() {
                continue;
            }
            let node = *mid_node.entry(mid).or_insert_with(|| {
                parent.push(parent.len());
                parent.len() - 1
            });
            match first {
                None => first = Some(node),
                Some(anchor) => union(&mut parent, anchor, node),
            }
        }
        message_node[i] = first;
    }

    let mut group_of = vec![usize::MAX; messages.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut root_group: HashMap<usize, usize> = HashMap::new();
    for (i, node) in message_node.iter().enumerate() {
        let group = match node {
            Some(node) => {
                let root = find(&mut parent, *node);
                *root_group.entry(root).or_insert_with(|| {
                    groups.push(Vec::new());
                    groups.len() - 1
                })
            }
            None => {
                groups.push(Vec::new());
                groups.len() - 1
            }
        };
        group_of[i] = group;
        groups[group].push(i);
    }
    Threads { group_of, groups }
}

/// Mids compare exactly (case-sensitive) after trimming whitespace
/// and stripping one surrounding `<>` pair.
pub(crate) fn normalize_mid(mid: &str) -> &str {
    let trimmed = mid.trim();
    trimmed
        .strip_prefix('<')
        .and_then(|inner| inner.strip_suffix('>'))
        .unwrap_or(trimmed)
}

/// Every distinct non-empty mid the batch mentions (own Message-ID
/// included), normalized and in first-appearance order — the lookup
/// keys for cross-import conversation joins.
pub(crate) fn mentioned_mids<'a>(
    messages: impl IntoIterator<Item = &'a ThreadMessage>,
) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut mids: Vec<String> = Vec::new();
    for message in messages {
        for mid in message.mentioned() {
            let mid = normalize_mid(mid);
            if !mid.is_empty() && seen.insert(mid.to_string()) {
                mids.push(mid.to_string());
            }
        }
    }
    mids
}

/// Where a batch group's conversation lands after cross-import
/// joining.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GroupDestination {
    /// No stored message matched any group mid — a fresh band id.
    Fresh,
    /// The group joins this existing import conversation.
    Existing(i64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadPlan {
    /// Destination per group, in group order.
    pub(crate) destination: Vec<GroupDestination>,
    /// How many groups need a fresh conversation row.
    pub(crate) fresh: usize,
    /// Existing conversations folded into a survivor: (absorbed,
    /// survivor), survivor = the set's minimum id.
    pub(crate) merges: Vec<(i64, i64)>,
}

/// Extend the within-batch grouping with joins to conversations
/// already in the store: `existing` maps every batch mid that matched
/// a stored import message to that message's conversation id. Batch
/// groups and existing conversations union transitively — a group
/// citing two stored conversations merges them (survivor = min id),
/// and two groups citing one stored conversation land together in it.
pub(crate) fn plan_threads(
    messages: &[ThreadMessage],
    threads: &Threads,
    existing: &HashMap<String, i64>,
) -> ThreadPlan {
    // Node space: batch groups 0..groups.len(), then one node per
    // distinct existing conversation id.
    let mut parent: Vec<usize> = (0..threads.groups.len()).collect();
    let mut conv_node: HashMap<i64, usize> = HashMap::new();
    for (i, message) in messages.iter().enumerate() {
        let group_node = threads.group_of[i];
        for mid in message.mentioned() {
            let mid = normalize_mid(mid);
            if let Some(conversation) = existing.get(mid) {
                let node = *conv_node.entry(*conversation).or_insert_with(|| {
                    parent.push(parent.len());
                    parent.len() - 1
                });
                union(&mut parent, group_node, node);
            }
        }
    }

    let mut root_convs: HashMap<usize, Vec<i64>> = HashMap::new();
    for (conversation, node) in &conv_node {
        let root = find(&mut parent, *node);
        root_convs.entry(root).or_default().push(*conversation);
    }
    let mut survivor_of_root: HashMap<usize, i64> = HashMap::new();
    let mut merges: Vec<(i64, i64)> = Vec::new();
    for (root, mut convs) in root_convs {
        convs.sort_unstable();
        let survivor = convs[0];
        for absorbed in &convs[1..] {
            merges.push((*absorbed, survivor));
        }
        survivor_of_root.insert(root, survivor);
    }

    let mut fresh = 0;
    let destination = (0..threads.groups.len())
        .map(
            |group| match survivor_of_root.get(&find(&mut parent, group)) {
                Some(conversation) => GroupDestination::Existing(*conversation),
                None => {
                    fresh += 1;
                    GroupDestination::Fresh
                }
            },
        )
        .collect();
    ThreadPlan {
        destination,
        fresh,
        merges,
    }
}

fn find(parent: &mut [usize], node: usize) -> usize {
    let mut root = node;
    while parent[root] != root {
        root = parent[root];
    }
    let mut current = node;
    while parent[current] != root {
        let next = parent[current];
        parent[current] = root;
        current = next;
    }
    root
}

fn union(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (find(parent, a), find(parent, b));
    if ra != rb {
        parent[rb] = ra;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(
        message_id: Option<&str>,
        in_reply_to: Option<&str>,
        references: &[&str],
    ) -> ThreadMessage {
        ThreadMessage {
            message_id: message_id.map(str::to_string),
            in_reply_to: in_reply_to.map(str::to_string),
            references: references.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn singleton(id: Option<&str>) -> ThreadMessage {
        thread(id, None, &[])
    }

    #[test]
    fn linear_reply_chain_forms_one_conversation() {
        let messages = [
            singleton(Some("root@x.test")),
            thread(Some("r1@x.test"), Some("root@x.test"), &[]),
            thread(Some("r2@x.test"), Some("r1@x.test"), &[]),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 1);
        assert_eq!(threads.groups[0], vec![0, 1, 2]);
        assert_eq!(threads.group_of, vec![0, 0, 0]);
    }

    #[test]
    fn branch_replies_merge_on_shared_parent() {
        let messages = [
            singleton(Some("root@x.test")),
            thread(Some("b1@x.test"), Some("root@x.test"), &[]),
            thread(Some("b2@x.test"), Some("root@x.test"), &[]),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 1);
        assert_eq!(threads.groups[0], vec![0, 1, 2]);
    }

    /// Broken threading: both replies reference a parent mid no
    /// message in the file carries — they still merge on it.
    #[test]
    fn broken_threading_merges_on_missing_parent_mid() {
        let messages = [
            thread(Some("s1@x.test"), Some("lost@x.test"), &[]),
            thread(Some("s2@x.test"), Some("lost@x.test"), &[]),
            singleton(Some("other@x.test")),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 2);
        assert_eq!(threads.groups[0], vec![0, 1]);
        assert_eq!(threads.groups[1], vec![2]);
    }

    /// An absent mid inside References of a present chain still
    /// stitches the chain together.
    #[test]
    fn references_to_absent_mids_still_merge() {
        let messages = [
            thread(Some("a@x.test"), None, &["gone@x.test", "alsogone@x.test"]),
            thread(Some("b@x.test"), None, &["alsogone@x.test"]),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 1);
        assert_eq!(threads.groups[0], vec![0, 1]);
    }

    #[test]
    fn messages_without_mids_are_singletons() {
        let messages = [
            singleton(None),
            singleton(None),
            singleton(Some("m@x.test")),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 3);
        assert_eq!(threads.group_of, vec![0, 1, 2]);
        assert_eq!(threads.groups[2], vec![2]);
    }

    #[test]
    fn conversation_ids_follow_first_appearance_order() {
        let messages = [
            thread(Some("a@x.test"), Some("z@x.test"), &[]),
            singleton(None),
            singleton(Some("z@x.test")),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.group_of, vec![0, 1, 0]);
        assert_eq!(threads.groups.len(), 2);
        assert_eq!(threads.groups[0], vec![0, 2]);
        assert_eq!(threads.groups[1], vec![1]);
    }

    #[test]
    fn mid_normalization_strips_angle_brackets_and_whitespace() {
        let messages = [
            singleton(Some("<a@x.test>")),
            thread(Some("b@x.test"), Some(" a@x.test "), &[]),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 1);
    }

    #[test]
    fn mid_comparison_is_case_sensitive() {
        let messages = [singleton(Some("a@x.test")), singleton(Some("A@x.test"))];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 2);
    }

    /// A message citing its own mid in References introduces no
    /// phantom sibling: it stays a singleton.
    #[test]
    fn self_referencing_mid_stays_singleton() {
        let messages = [
            thread(Some("a@x.test"), None, &["a@x.test"]),
            singleton(Some("b@x.test")),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 2);
        assert_eq!(threads.groups[0], vec![0]);
    }

    #[test]
    fn duplicate_mid_merges_into_one_conversation() {
        let messages = [
            singleton(Some("dup@x.test")),
            singleton(Some("dup@x.test")),
            singleton(Some("other@x.test")),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 2);
        assert_eq!(threads.groups[0], vec![0, 1]);
    }

    fn existing_map(pairs: &[(&str, i64)]) -> HashMap<String, i64> {
        pairs
            .iter()
            .map(|(mid, conversation)| (mid.to_string(), *conversation))
            .collect()
    }

    #[test]
    fn mentioned_mids_dedupe_normalize_and_keep_order() {
        let messages = [
            thread(Some("<a@x.test>"), Some(" b@x.test "), &["a@x.test", ""]),
            singleton(None),
        ];
        assert_eq!(
            mentioned_mids(&messages),
            vec!["a@x.test".to_string(), "b@x.test".to_string()]
        );
    }

    /// No stored mid matches: every group stays fresh, nothing merges.
    #[test]
    fn plan_without_external_matches_is_all_fresh() {
        let messages = [
            singleton(Some("root@x.test")),
            thread(Some("r@x.test"), Some("root@x.test"), &[]),
            singleton(None),
        ];
        let threads = group_threads(&messages);
        let plan = plan_threads(
            &messages,
            &threads,
            &existing_map(&[("unrelated@x.test", 100)]),
        );
        assert_eq!(plan.destination, vec![GroupDestination::Fresh; 2]);
        assert_eq!(plan.fresh, 2);
        assert!(plan.merges.is_empty());
    }

    /// A reply to a stored mid adopts that message's conversation.
    #[test]
    fn plan_joins_group_to_existing_conversation() {
        let messages = [thread(Some("r@x.test"), Some("root@x.test"), &[])];
        let threads = group_threads(&messages);
        let plan = plan_threads(
            &messages,
            &threads,
            &existing_map(&[("root@x.test", 4611686018427389134)]),
        );
        assert_eq!(
            plan.destination,
            vec![GroupDestination::Existing(4611686018427389134)]
        );
        assert_eq!(plan.fresh, 0);
        assert!(plan.merges.is_empty());
    }

    /// One group citing two stored conversations merges them; the
    /// smaller id survives.
    #[test]
    fn plan_merges_two_existing_conversations_on_min_id() {
        let messages = [thread(Some("r@x.test"), None, &["a@x.test", "b@x.test"])];
        let threads = group_threads(&messages);
        let plan = plan_threads(
            &messages,
            &threads,
            &existing_map(&[("a@x.test", 30), ("b@x.test", 20)]),
        );
        assert_eq!(plan.destination, vec![GroupDestination::Existing(20)]);
        assert_eq!(plan.merges, vec![(30, 20)]);
    }

    /// Two batch groups citing the same stored conversation land
    /// together in it — the union is transitive through the store,
    /// not just within the file. Each group cites its own mid (no
    /// shared mid within the file), both mapping to one conversation.
    #[test]
    fn plan_unions_batch_groups_through_shared_conversation() {
        let messages = [
            thread(Some("x@x.test"), None, &["p@x.test"]),
            thread(Some("y@x.test"), None, &["q@x.test"]),
            singleton(Some("z@x.test")),
        ];
        let threads = group_threads(&messages);
        assert_eq!(threads.groups.len(), 3);
        let plan = plan_threads(
            &messages,
            &threads,
            &existing_map(&[("p@x.test", 40), ("q@x.test", 40)]),
        );
        assert_eq!(
            plan.destination,
            vec![
                GroupDestination::Existing(40),
                GroupDestination::Existing(40),
                GroupDestination::Fresh
            ]
        );
        assert_eq!(plan.fresh, 1);
        assert!(plan.merges.is_empty());
    }

    /// A stored own-mid match (the same mail re-imported under a new
    /// stem) joins like a reference would — mirroring the within-file
    /// duplicate-mid rule.
    #[test]
    fn plan_joins_on_matching_own_mid() {
        let messages = [singleton(Some("dup@x.test"))];
        let threads = group_threads(&messages);
        let plan = plan_threads(&messages, &threads, &existing_map(&[("dup@x.test", 50)]));
        assert_eq!(plan.destination, vec![GroupDestination::Existing(50)]);
    }
}
