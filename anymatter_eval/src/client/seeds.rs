//! The sender-class seed payload: manifest truth mapped onto the
//! app's sender-class vocabulary, one seed per email whose class has
//! a mapping, joined to the app by the corpus Message-ID (the same
//! bare form LabelsDoc carries).

use serde::Serialize;

use crate::expected::{expected_rfc_message_id_bare, ExpectedEmail};

/// One seed as the CLI's `seed_sender_facts` tool takes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SenderClassSeed {
    pub rfc_message_id: String,
    pub sender_class: String,
}

/// Manifest class + sender person-hood onto the app vocabulary:
/// Personal→person, Newsletter→newsletter, Transactional→business,
/// Notification→system, Automated→system.
///
/// OOO DECISION (Automated + person sender → None, i.e. SKIP): an
/// away auto-reply is machine-generated, but it is generated ON
/// BEHALF of a person — pinning `system` on it would reclassify that
/// person as automated in the effective view, and the classifier
/// resolves a sender by their NEWEST fact-carrying message. The OOO
/// trio (E082–E084) are exactly that shape, so they stay unseeded and
/// their senders keep the class their human-written mail pins.
///
/// Calendar is likewise unmapped: the corpus's invites all come from
/// persons (an invite a friend sends is person mail), and pinning a
/// machine class on a person would replay the OOO problem. Unseeded
/// classes fall back to the model's own opinion.
pub fn sender_class_for(class: &str, sender_is_person: bool) -> Option<&'static str> {
    match class {
        "personal" => Some("person"),
        "newsletter" => Some("newsletter"),
        "transactional" => Some("business"),
        "notification" => Some("system"),
        "automated" if !sender_is_person => Some("system"),
        _ => None,
    }
}

/// The full seed payload for one scenario: every email whose class
/// maps, keyed by its corpus Message-ID.
pub fn seed_payload(scenario_id: &str, emails: &[ExpectedEmail]) -> Vec<SenderClassSeed> {
    emails
        .iter()
        .filter_map(|email| {
            sender_class_for(&email.class, email.sender_is_person).map(|class| SenderClassSeed {
                rfc_message_id: expected_rfc_message_id_bare(
                    &email.id,
                    scenario_id,
                    &email.from_addr,
                ),
                sender_class: class.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expected::ExpectedManifest;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn email(id: &str, from: &str, class: &str, person: bool) -> ExpectedEmail {
        ExpectedEmail {
            id: id.to_string(),
            from_addr: from.to_string(),
            class: class.to_string(),
            mailbox: "archive".to_string(),
            date_utc: "2026-01-01T00:00:00+00:00".to_string(),
            sender_is_person: person,
        }
    }

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine")
    }

    #[test]
    fn mapping_covers_the_five_classes_and_skips_ooo_and_calendar() {
        assert_eq!(sender_class_for("personal", true), Some("person"));
        assert_eq!(sender_class_for("personal", false), Some("person"));
        assert_eq!(sender_class_for("newsletter", false), Some("newsletter"));
        assert_eq!(sender_class_for("transactional", false), Some("business"));
        assert_eq!(sender_class_for("notification", false), Some("system"));
        assert_eq!(sender_class_for("automated", false), Some("system"));
        // The OOO skip: a person's auto-reply never reclassifies them.
        assert_eq!(sender_class_for("automated", true), None);
        // Calendar and unknown labels stay unseeded.
        assert_eq!(sender_class_for("calendar", true), None);
        assert_eq!(sender_class_for("mystery", false), None);
    }

    #[test]
    fn payload_skips_ooo_and_calendar_and_mints_bare_mids() {
        let emails = vec![
            email(
                "E001",
                "sarah.chen@northlightstudio.example",
                "personal",
                true,
            ),
            email("E002", "no-reply@ledgerly.example", "transactional", false),
            email(
                "E082",
                "devi.rao@northlightstudio.example",
                "automated",
                true,
            ),
            email("E085", "list@designmtl.example", "automated", false),
            email("E137", "damien.rocher@freemail.example", "calendar", true),
        ];
        let payload = seed_payload("northlight-machine", &emails);
        assert_eq!(
            payload,
            vec![
                SenderClassSeed {
                    rfc_message_id: "e001.northlight-machine@northlightstudio.example".to_string(),
                    sender_class: "person".to_string(),
                },
                SenderClassSeed {
                    rfc_message_id: "e002.northlight-machine@ledgerly.example".to_string(),
                    sender_class: "business".to_string(),
                },
                SenderClassSeed {
                    rfc_message_id: "e085.northlight-machine@designmtl.example".to_string(),
                    sender_class: "system".to_string(),
                },
            ]
        );
    }

    /// The frozen corpus's seed payload: every mapped class counted,
    /// the OOO trio and all calendar mail skipped. 69+10 personal,
    /// 13 newsletter, 22 transactional, 18 notification, 11 automated
    /// minus the 3 person auto-replies, 8 calendar → 140 seeds.
    #[test]
    fn fixture_payload_counts_match_the_frozen_corpus() {
        let manifest: ExpectedManifest =
            crate::expected::read(&fixture_dir().join("manifest_eval.db")).unwrap();
        let payload = seed_payload(&manifest.scenario_id, &manifest.emails);
        assert_eq!(payload.len(), 140);
        let by_class: BTreeMap<String, usize> =
            payload.iter().fold(BTreeMap::new(), |mut counts, seed| {
                *counts.entry(seed.sender_class.clone()).or_insert(0) += 1;
                counts
            });
        assert_eq!(by_class.get("person").copied(), Some(79));
        assert_eq!(by_class.get("newsletter").copied(), Some(13));
        assert_eq!(by_class.get("business").copied(), Some(22));
        assert_eq!(by_class.get("system").copied(), Some(26));
        let mids: std::collections::HashSet<&str> = payload
            .iter()
            .map(|seed| seed.rfc_message_id.as_str())
            .collect();
        assert_eq!(mids.len(), payload.len(), "mids are unique");
    }

    /// FIXTURE VERIFICATION for the corpus sender-list window (story
    /// #126 decision 3): the final 14 days relative to the clock pin
    /// 2026-03-13T00:00:00Z must hold ≥1 human-classified and ≥1
    /// automated-classified sender for the seeded-facts tier.
    ///
    /// VERIFIED RESULT ON THE FROZEN CORPUS: both halves hold. The
    /// human half — E136–E149 pin seven distinct persons (damien.
    /// rocher, helene.vidal, frederic.bonnet, celine.aubry, vincent.
    /// leclercq, tom.s.ferreira, yusuf.adeyemi, all Personal →
    /// person; the calendar E137 stays unseeded by the OOO/calendar
    /// rule). The automated half — the `recent_service` skeleton tag
    /// mints two fresh bulletin@meridianbank emails inside the window
    /// (E150 notification → system, E151 newsletter → newsletter), so
    /// the bank's bulletin address resolves to its newest fact, the
    /// issue-#4 digest. Wave-3 (livecheck) can build its "automated
    /// sender in the last 14 days" fixture from these two rows; if
    /// the corpus loses in-window machine mail or the mapping changes,
    /// this assertion breaks and the inventory must be re-derived
    /// deliberately.
    #[test]
    fn fixture_final_fourteen_days_sender_inventory_is_pinned() {
        let manifest: ExpectedManifest =
            crate::expected::read(&fixture_dir().join("manifest_eval.db")).unwrap();
        let cutoff = "2026-02-27T00:00:00+00:00";
        let window: Vec<&ExpectedEmail> = manifest
            .emails
            .iter()
            .filter(|email| email.date_utc.as_str() >= cutoff)
            .collect();
        assert_eq!(
            window
                .iter()
                .map(|email| email.id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "E136", "E137", "E138", "E139", "E140", "E141", "E142", "E143", "E144", "E145",
                "E146", "E147", "E148", "E149", "E150", "E151"
            ],
            "the final 14 days of the corpus"
        );

        let mut humans: Vec<&str> = window
            .iter()
            .filter(|email| {
                sender_class_for(&email.class, email.sender_is_person) == Some("person")
            })
            .map(|email| email.from_addr.as_str())
            .collect();
        humans.sort_unstable();
        humans.dedup();
        assert_eq!(
            humans,
            vec![
                "celine.aubry@freemail.example",
                "damien.rocher@freemail.example",
                "frederic.bonnet@freemail.example",
                "helene.vidal@freemail.example",
                "tom.s.ferreira@northlightstudio.example",
                "vincent.leclercq@freemail.example",
                "yusuf.adeyemi@northlightstudio.example",
            ],
            "the human fixtures: seven persons pinned person"
        );

        let mut automated: Vec<(&str, &str)> = window
            .iter()
            .filter(|email| {
                matches!(
                    sender_class_for(&email.class, email.sender_is_person),
                    Some("business") | Some("system") | Some("newsletter")
                )
            })
            .map(|email| {
                (
                    email.from_addr.as_str(),
                    sender_class_for(&email.class, email.sender_is_person).unwrap(),
                )
            })
            .collect();
        automated.sort_unstable();
        automated.dedup();
        assert_eq!(
            automated,
            vec![
                ("bulletin@meridianbank.example", "newsletter"),
                ("bulletin@meridianbank.example", "system"),
            ],
            "the automated fixtures: the bank bulletin speaks in-window as both a \
             notification (E150 → system) and the issue-#4 digest (E151 → newsletter), \
             the digest newest so the sender's effective class is newsletter"
        );
    }
}
