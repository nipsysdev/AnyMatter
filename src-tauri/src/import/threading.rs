//! Pure thread grouping (deterministic, no chrono): union-find over
//! EVERY message-id a message mentions — its own Message-ID,
//! In-Reply-To, and all References entries. Two messages share a
//! conversation when their mentioned-mid sets connect, directly or
//! transitively, so reply chains, branches, and the broken-threading
//! case (siblings referencing a missing parent mid) all merge. A
//! message mentioning nothing is its own singleton conversation;
//! every message lands in one.

use std::collections::HashMap;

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
fn normalize_mid(mid: &str) -> &str {
    let trimmed = mid.trim();
    trimmed
        .strip_prefix('<')
        .and_then(|inner| inner.strip_suffix('>'))
        .unwrap_or(trimmed)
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
}
