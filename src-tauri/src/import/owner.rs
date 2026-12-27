//! Owner address: the Delivered-To strict majority — a tie or no stamps answers None and the label stays.

use std::collections::HashMap;

use super::parse::ParsedMessage;

pub(crate) fn derive_owner_address(parsed: &[ParsedMessage]) -> Option<String> {
    majority(
        parsed
            .iter()
            .filter_map(|message| message.delivered_to.as_deref()),
    )
}

/// Strict majority only: a tie at the top — or no occurrences — answers None.
fn majority<'a>(occurrences: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut counts: HashMap<String, (&str, usize)> = HashMap::new();
    for address in occurrences {
        let entry = counts.entry(address.to_lowercase()).or_insert((address, 0));
        entry.1 += 1;
    }
    let mut ranked: Vec<(String, (&str, usize))> = counts.into_iter().collect();
    ranked.sort_unstable_by(|(_, (_, left_count)), (_, (_, right_count))| {
        right_count.cmp(left_count)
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
    use crate::import::MailboxKind;
    use crate::store::testutil::scratch;
    use crate::store::Store;
    use std::path::PathBuf;

    fn message(delivered_to: Option<&str>) -> ParsedMessage {
        ParsedMessage {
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
            message(Some("owner@example.test")),
            message(Some("owner@example.test")),
            message(Some("other@example.test")),
        ];
        assert_eq!(
            derive_owner_address(&parsed),
            Some("owner@example.test".to_string())
        );
    }

    #[test]
    fn no_majority_answers_none_and_keeps_the_label() {
        let parsed = vec![
            message(Some("a@example.test")),
            message(Some("b@example.test")),
        ];
        assert_eq!(derive_owner_address(&parsed), None);
        assert_eq!(derive_owner_address(&[]), None);
    }

    #[test]
    fn two_letter_cases_of_one_address_count_as_one_candidate() {
        let parsed = vec![
            message(Some("Owner@Example.com")),
            message(Some("owner@example.com")),
            message(Some("other@example.test")),
        ];
        assert_eq!(
            derive_owner_address(&parsed),
            Some("Owner@Example.com".to_string())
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

    #[test]
    fn import_answers_none_when_delivered_to_has_no_winner() {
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
        assert_eq!(report.owner_address, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_sent_import_answers_none_without_a_delivered_to_winner() {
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
        assert_eq!(report.owner_address, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
