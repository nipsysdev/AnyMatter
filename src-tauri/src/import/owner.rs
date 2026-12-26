//! The mailbox owner's address, derived from one import file's parsed
//! messages. The chain follows where the owner's address reliably
//! lives: Delivered-To stamps received mail with the receiving
//! mailbox, To names it on received mail, and From names it on sent
//! mail. Every step needs a clear majority among the header's
//! occurrences — a tie answers nothing and falls through to the next
//! step, and a chain with no winner leaves the source on its label.

use std::collections::HashMap;

use super::parse::ParsedMessage;
use super::MailboxKind;

pub(crate) fn derive_owner_address(kind: MailboxKind, parsed: &[ParsedMessage]) -> Option<String> {
    majority(
        parsed
            .iter()
            .filter_map(|message| message.delivered_to.as_deref()),
    )
    .or_else(|| match kind {
        // Received mail names the owner in To. A sent mailbox's To
        // lists the correspondents, never the owner, so it skips
        // straight to From.
        MailboxKind::Archive => majority(
            parsed
                .iter()
                .flat_map(|message| message.to_addresses.iter().map(String::as_str)),
        ),
        MailboxKind::Sent => None,
    })
    .or_else(|| {
        majority(
            parsed
                .iter()
                .filter_map(|message| message.sender.as_deref()),
        )
    })
}

/// The address occurring strictly more often than every other
/// candidate. Occurrences are counted case-insensitively — one address
/// in two letter cases is one candidate — while the winner keeps its
/// original casing. A tie at the top — or no occurrences at all — is
/// no winner: the caller falls through rather than guessing.
fn majority<'a>(occurrences: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut counts: HashMap<String, (&str, usize)> = HashMap::new();
    for address in occurrences {
        let entry = counts.entry(address.to_lowercase()).or_insert((address, 0));
        entry.1 += 1;
    }
    let mut ranked: Vec<(String, (&str, usize))> = counts.into_iter().collect();
    ranked.sort_unstable_by(|(_, (left, left_count)), (_, (right, right_count))| {
        right_count.cmp(left_count).then_with(|| left.cmp(right))
    });
    match ranked.first() {
        Some((_, (winner, count)))
            if ranked.iter().skip(1).all(|(_, (_, other))| other < count) =>
        {
            Some((*winner).to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(delivered_to: Option<&str>, to: &[&str], sender: Option<&str>) -> ParsedMessage {
        ParsedMessage {
            sender: sender.map(str::to_string),
            to_addresses: to.iter().map(|address| address.to_string()).collect(),
            delivered_to: delivered_to.map(str::to_string),
            ..ParsedMessage::default()
        }
    }

    #[test]
    fn a_clear_delivered_to_majority_wins() {
        let parsed = vec![
            message(
                Some("owner@example.test"),
                &["x@example.test"],
                Some("x@example.test"),
            ),
            message(
                Some("owner@example.test"),
                &["y@example.test"],
                Some("y@example.test"),
            ),
            message(Some("other@example.test"), &[], Some("z@example.test")),
        ];
        assert_eq!(
            derive_owner_address(MailboxKind::Archive, &parsed),
            Some("owner@example.test".to_string())
        );
    }

    #[test]
    fn a_delivered_to_tie_falls_through_to_the_to_majority() {
        let parsed = vec![
            message(Some("a@example.test"), &["owner@example.test"], None),
            message(Some("b@example.test"), &["owner@example.test"], None),
        ];
        assert_eq!(
            derive_owner_address(MailboxKind::Archive, &parsed),
            Some("owner@example.test".to_string())
        );
    }

    #[test]
    fn an_archive_without_delivered_to_reads_the_owner_from_to() {
        let parsed = vec![
            message(
                None,
                &["owner@example.test", "list@example.test"],
                Some("x@example.test"),
            ),
            message(None, &["owner@example.test"], Some("y@example.test")),
        ];
        assert_eq!(
            derive_owner_address(MailboxKind::Archive, &parsed),
            Some("owner@example.test".to_string())
        );
    }

    #[test]
    fn a_sent_mailbox_skips_to_and_reads_the_owner_from_from() {
        let parsed = vec![
            message(None, &["client@example.test"], Some("owner@example.test")),
            message(None, &["other@example.test"], Some("owner@example.test")),
        ];
        assert_eq!(
            derive_owner_address(MailboxKind::Sent, &parsed),
            Some("owner@example.test".to_string())
        );
    }

    #[test]
    fn an_archive_with_a_to_tie_falls_through_to_from() {
        let parsed = vec![
            message(None, &["a@example.test"], Some("owner@example.test")),
            message(None, &["b@example.test"], Some("owner@example.test")),
        ];
        assert_eq!(
            derive_owner_address(MailboxKind::Archive, &parsed),
            Some("owner@example.test".to_string())
        );
    }

    #[test]
    fn no_majority_anywhere_answers_none_and_keeps_the_label() {
        let parsed = vec![
            message(
                Some("a@example.test"),
                &["x@example.test"],
                Some("p@example.test"),
            ),
            message(
                Some("b@example.test"),
                &["y@example.test"],
                Some("q@example.test"),
            ),
        ];
        assert_eq!(derive_owner_address(MailboxKind::Archive, &parsed), None);
        assert_eq!(derive_owner_address(MailboxKind::Sent, &parsed), None);
        assert_eq!(derive_owner_address(MailboxKind::Archive, &[]), None);
    }

    #[test]
    fn two_letter_cases_of_one_address_count_as_one_candidate() {
        let parsed = vec![
            message(Some("Owner@Example.com"), &[], None),
            message(Some("owner@example.com"), &[], None),
            message(Some("other@example.test"), &[], None),
        ];
        // Case-insensitively two occurrences against one; the winner
        // keeps its original casing.
        assert_eq!(
            derive_owner_address(MailboxKind::Archive, &parsed),
            Some("Owner@Example.com".to_string())
        );
    }

    #[test]
    fn every_to_address_occurrence_counts_per_message() {
        let parsed = vec![
            message(
                None,
                &["owner@example.test", "list@example.test"],
                Some("x@example.test"),
            ),
            message(None, &["owner@example.test"], Some("y@example.test")),
            message(None, &["other@example.test"], Some("z@example.test")),
        ];
        // Two occurrences against one: a clear winner despite the split.
        assert_eq!(
            derive_owner_address(MailboxKind::Archive, &parsed),
            Some("owner@example.test".to_string())
        );
    }
}
