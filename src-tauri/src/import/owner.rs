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
    use crate::store::testutil::scratch;
    use crate::store::Store;
    use std::path::PathBuf;

    fn message(delivered_to: Option<&str>, to: &[&str], sender: Option<&str>) -> ParsedMessage {
        ParsedMessage {
            sender: sender.map(str::to_string),
            to_addresses: to.iter().map(|address| address.to_string()).collect(),
            delivered_to: delivered_to.map(str::to_string),
            ..ParsedMessage::default()
        }
    }

    fn store_with(tag: &str) -> (Store, PathBuf) {
        let dir = scratch(tag);
        (Store::new(dir.join("anymatter.db")), dir)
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

    fn delivered_to_mbox() -> Vec<u8> {
        "From a@example.test Thu Feb 20 14:04:05 2025\n\
             Delivered-To: owner@example.test\n\
             From: a@example.test\n\
             To: owner@example.test\n\
             Subject: First note\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             First body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             Delivered-To: owner@example.test\n\
             From: b@example.test\n\
             To: owner@example.test\n\
             Subject: Second note\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n"
            .to_string()
            .into_bytes()
    }

    /// The account import always declares Archive, so the full chain is
    /// exercised on received-mail fixtures: a consistent Delivered-To
    /// wins even though To names the same address.
    #[test]
    fn import_derives_the_owner_address_from_delivered_to() {
        let (store, dir) = store_with("owner-delivered-to");
        let report = crate::import::import_mbox_bytes(
            &store,
            &delivered_to_mbox(),
            "corpus",
            MailboxKind::Archive,
        )
        .unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A fixture with a Delivered-To tie: the clear-winner rule falls
    /// through to the To majority instead of guessing.
    #[test]
    fn import_falls_back_to_to_when_delivered_to_has_no_winner() {
        let (store, dir) = store_with("owner-to-fallback");
        let mbox = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             Delivered-To: a@example.test\n\
             From: a@example.test\n\
             To: owner@example.test\n\
             Subject: Root\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             Root body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             Delivered-To: b@example.test\n\
             From: b@example.test\n\
             To: owner@example.test\n\
             Subject: Second root\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n";
        let report =
            crate::import::import_mbox_bytes(&store, mbox, "corpus", MailboxKind::Archive).unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A sent mailbox's To lists the correspondents, so the chain skips
    /// it: the owner is the clear From majority.
    #[test]
    fn a_sent_import_derives_the_owner_address_from_from() {
        let (store, dir) = store_with("owner-from-fallback");
        let mbox = b"From owner@example.test Thu Feb 20 14:04:05 2025\n\
             From: owner@example.test\n\
             To: client@example.test\n\
             Subject: First note\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             First body.\n\
             \n\
             From owner@example.test Fri Feb 21 09:00:00 2025\n\
             From: owner@example.test\n\
             To: other@example.test\n\
             Subject: Second note\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n";
        let report =
            crate::import::import_mbox_bytes(&store, mbox, "sent", MailboxKind::Sent).unwrap();
        assert_eq!(report.owner_address, Some("owner@example.test".to_string()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No step yields a clear winner: the report carries None and the
    /// registry row keeps its file-name label.
    #[test]
    fn an_import_without_a_derivable_owner_answers_none() {
        let (store, dir) = store_with("owner-none");
        let mbox = b"From a@example.test Thu Feb 20 14:04:05 2025\n\
             From: a@example.test\n\
             To: x@example.test\n\
             Subject: Root\n\
             Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
             \n\
             Root body.\n\
             \n\
             From b@example.test Fri Feb 21 09:00:00 2025\n\
             From: b@example.test\n\
             To: y@example.test\n\
             Subject: Second root\n\
             Date: Fri, 21 Feb 2025 09:00:00 +0000\n\
             \n\
             Second body.\n";
        let report =
            crate::import::import_mbox_bytes(&store, mbox, "corpus", MailboxKind::Archive).unwrap();
        assert_eq!(report.owner_address, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
