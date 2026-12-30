//! The sender-class seed payload: manifest truth mapped onto the
//! app's sender-class vocabulary, one seed per email whose class has
//! a mapping, joined to the app by the corpus Message-ID (the same
//! bare form LabelsDoc carries).
//!
//! Machine classes (newsletter, transactional, notification,
//! automated) are machine truth when they come from a machine
//! mailbox: a role account's notifications seed as `system` even
//! when that account also sends calendar invitations, because a
//! shared mailbox has no human classification to protect. A person's
//! machine-class mail is guarded instead: the classifier resolves a
//! sender by their newest fact-carrying message, so pinning
//! `system` on a receipt or an away auto-reply would reclassify a
//! real correspondent as a machine. A person's machine-class mail
//! stays unseeded whenever the same address also sends personal or
//! calendar mail in the corpus; a person whose only corpus mail is
//! machine-shaped has nothing human to protect, so their machine
//! truth seeds. Calendar mail stays unmapped entirely: invites read
//! as person mail from persons, and the app's own opinion is the
//! safer input there.

use std::collections::HashSet;

use serde::Serialize;

use crate::expected::{expected_rfc_message_id_bare, ExpectedEmail};

/// One seed as the CLI's `seed_sender_facts` tool takes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SenderClassSeed {
    pub rfc_message_id: String,
    pub sender_class: String,
}

/// Person senders that send personal or calendar mail anywhere in
/// the corpus — the human-class participation the person-protection
/// guard checks. Role accounts never participate: their machine mail
/// is trusted outright instead (the role-account carve-out).
fn senders_with_human_class_mail(emails: &[ExpectedEmail]) -> HashSet<&str> {
    emails
        .iter()
        .filter(|email| {
            email.sender_is_person && matches!(email.class.as_str(), "personal" | "calendar")
        })
        .map(|email| email.from_addr.as_str())
        .collect()
}

/// Manifest class + sender person-hood onto the app vocabulary:
/// Personal→person, Newsletter→newsletter, Transactional→business,
/// Notification and Automated→system. `sender_has_human_mail` says
/// whether the same address also sends personal or calendar mail.
///
/// Machine classes from a non-person mailbox always map: role
/// accounts don't stand to be reclassified, so their machine mail is
/// trusted outright. From a person, a machine class maps only when
/// that person sends no human-class mail of their own — a person who
/// also writes personal or calendar mail keeps the class that mail
/// pins, because an away auto-reply is generated on their behalf, a
/// stray receipt is sent in their name, and the newest fact would
/// otherwise flip them to a machine class. Calendar never maps.
pub fn sender_class_for(
    class: &str,
    sender_is_person: bool,
    sender_has_human_mail: bool,
) -> Option<&'static str> {
    let machine_class = match class {
        "newsletter" => Some("newsletter"),
        "transactional" => Some("business"),
        "notification" | "automated" => Some("system"),
        "personal" => return Some("person"),
        _ => return None,
    };
    if sender_is_person && sender_has_human_mail {
        None
    } else {
        machine_class
    }
}

/// The full seed payload for one scenario: every email whose class
/// maps, keyed by its corpus Message-ID. Human-class participation
/// is precomputed once from the whole corpus, then applied per
/// email.
pub fn seed_payload(
    scenario_id: &str,
    emails: &[ExpectedEmail],
) -> Result<Vec<SenderClassSeed>, crate::expected::ExpectedError> {
    let human_mail_senders = senders_with_human_class_mail(emails);
    emails
        .iter()
        .filter_map(|email| {
            sender_class_for(
                &email.class,
                email.sender_is_person,
                human_mail_senders.contains(email.from_addr.as_str()),
            )
            .map(|class| {
                Ok(SenderClassSeed {
                    rfc_message_id: expected_rfc_message_id_bare(
                        &email.id,
                        scenario_id,
                        &email.from_addr,
                        email.sender_is_person,
                        email.is_mailing_list,
                        &email.date_utc,
                    )?,
                    sender_class: class.to_string(),
                })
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
            is_mailing_list: false,
        }
    }

    fn fixture_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine")
    }

    #[test]
    fn mapping_covers_the_classes_and_guards_only_person_senders() {
        assert_eq!(sender_class_for("personal", true, true), Some("person"));
        assert_eq!(sender_class_for("personal", false, true), Some("person"));
        // Calendar and unknown labels stay unseeded.
        assert_eq!(sender_class_for("calendar", true, true), None);
        assert_eq!(sender_class_for("mystery", false, false), None);

        // Machine mailboxes always carry machine truth, even when the
        // address also sends calendar invitations (the role-account
        // carve-out).
        assert_eq!(
            sender_class_for("newsletter", false, true),
            Some("newsletter")
        );
        assert_eq!(
            sender_class_for("transactional", false, true),
            Some("business")
        );
        assert_eq!(
            sender_class_for("notification", false, true),
            Some("system")
        );
        assert_eq!(sender_class_for("automated", false, true), Some("system"));

        // A person with no human-class mail of their own has nothing
        // human to protect: machine truth stands.
        assert_eq!(
            sender_class_for("newsletter", true, false),
            Some("newsletter")
        );
        assert_eq!(
            sender_class_for("transactional", true, false),
            Some("business")
        );
        assert_eq!(
            sender_class_for("notification", true, false),
            Some("system")
        );
        assert_eq!(sender_class_for("automated", true, false), Some("system"));

        // A person who also sends personal or calendar mail: every
        // machine class from that address stays unseeded so their
        // newest fact keeps pinning a human class.
        assert_eq!(sender_class_for("newsletter", true, true), None);
        assert_eq!(sender_class_for("transactional", true, true), None);
        assert_eq!(sender_class_for("notification", true, true), None);
        assert_eq!(sender_class_for("automated", true, true), None);
    }

    #[test]
    fn payload_skips_participating_persons_and_mints_bare_mids() {
        let emails = vec![
            email(
                "E001",
                "sarah.chen@northlightstudio.example",
                "personal",
                true,
            ),
            email("E002", "no-reply@ledgerly.example", "transactional", false),
            email(
                "E006",
                "devi.rao@northlightstudio.example",
                "personal",
                true,
            ),
            email(
                "E082",
                "devi.rao@northlightstudio.example",
                "automated",
                true,
            ),
            email("E085", "list@designmtl.example", "automated", false),
            email("E137", "damien.rocher@freemail.example", "calendar", true),
        ];
        let payload = seed_payload("northlight-machine", &emails).unwrap();
        let mid_of = |id: &str, from: &str, person: bool| {
            expected_rfc_message_id_bare(
                id,
                "northlight-machine",
                from,
                person,
                false,
                "2026-01-01T00:00:00+00:00",
            )
            .unwrap()
        };
        assert_eq!(
            payload,
            vec![
                SenderClassSeed {
                    rfc_message_id: mid_of("E001", "sarah.chen@northlightstudio.example", true),
                    sender_class: "person".to_string(),
                },
                SenderClassSeed {
                    rfc_message_id: mid_of("E002", "no-reply@ledgerly.example", false),
                    sender_class: "business".to_string(),
                },
                SenderClassSeed {
                    rfc_message_id: mid_of("E006", "devi.rao@northlightstudio.example", true),
                    sender_class: "person".to_string(),
                },
                SenderClassSeed {
                    rfc_message_id: mid_of("E085", "list@designmtl.example", false),
                    sender_class: "system".to_string(),
                },
            ]
        );
    }

    /// The role-account carve-out, in the frozen corpus's exact
    /// shape: communications@ is not a person, so its calendar mail
    /// never maps AND its notifications seed as machine truth — the
    /// calendar participation must not gate them. The person-entity
    /// counterpart: a real correspondent with personal mail keeps
    /// every machine class from that address unseeded.
    #[test]
    fn participation_guard_keys_on_person_senders_only() {
        let role_account = vec![
            email("E073", "communications@edsmtl.example", "calendar", false),
            email("E074", "communications@edsmtl.example", "calendar", false),
            email(
                "E075",
                "communications@edsmtl.example",
                "notification",
                false,
            ),
            email(
                "E076",
                "communications@edsmtl.example",
                "notification",
                false,
            ),
        ];
        let payload = seed_payload("northlight-machine", &role_account).unwrap();
        let mid_of = |id: &str| {
            expected_rfc_message_id_bare(
                id,
                "northlight-machine",
                "communications@edsmtl.example",
                false,
                false,
                "2026-01-01T00:00:00+00:00",
            )
            .unwrap()
        };
        assert_eq!(
            payload
                .iter()
                .map(|seed| (seed.rfc_message_id.as_str(), seed.sender_class.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (mid_of("E075").as_str(), "system"),
                (mid_of("E076").as_str(), "system")
            ]
        );

        let person = vec![
            email(
                "E006",
                "devi.rao@northlightstudio.example",
                "personal",
                true,
            ),
            email(
                "E091",
                "devi.rao@northlightstudio.example",
                "notification",
                true,
            ),
            email(
                "E092",
                "devi.rao@northlightstudio.example",
                "automated",
                true,
            ),
        ];
        let payload = seed_payload("northlight-machine", &person).unwrap();
        assert_eq!(
            payload
                .iter()
                .map(|seed| (seed.rfc_message_id.as_str(), seed.sender_class.as_str()))
                .collect::<Vec<_>>(),
            vec![(
                expected_rfc_message_id_bare(
                    "E006",
                    "northlight-machine",
                    "devi.rao@northlightstudio.example",
                    true,
                    false,
                    "2026-01-01T00:00:00+00:00",
                )
                .unwrap()
                .as_str(),
                "person",
            )]
        );

        // A person whose only corpus mail is machine-shaped has no
        // human classification to protect: the machine truth seeds.
        let machine_only_person = vec![email(
            "E027",
            "domains@registrar-press.example",
            "notification",
            true,
        )];
        let payload = seed_payload("northlight-machine", &machine_only_person).unwrap();
        assert_eq!(
            payload
                .iter()
                .map(|seed| (seed.rfc_message_id.as_str(), seed.sender_class.as_str()))
                .collect::<Vec<_>>(),
            vec![(
                expected_rfc_message_id_bare(
                    "E027",
                    "northlight-machine",
                    "domains@registrar-press.example",
                    true,
                    false,
                    "2026-01-01T00:00:00+00:00",
                )
                .unwrap()
                .as_str(),
                "system",
            )]
        );
    }

    /// The participation set, directly: only person senders with
    /// personal-or-calendar mail enter it — a person's machine mail
    /// is gated by their human-class mail, a machine-only person is
    /// absent, and a role account never participates even when its
    /// mailbox sends calendar invitations (the role-account
    /// carve-out). Mirrors the src-tauri corpus battery's own pin.
    #[test]
    fn participation_set_keys_on_person_senders_with_human_class_mail() {
        let emails = vec![
            email(
                "E001",
                "devi.rao@northlightstudio.example",
                "calendar",
                true,
            ),
            email(
                "E002",
                "devi.rao@northlightstudio.example",
                "notification",
                true,
            ),
            email("E003", "amelie.lavoie@freemail.example", "personal", true),
            email("E004", "domains@registrar-press.example", "automated", true),
            email("E005", "communications@edsmtl.example", "calendar", false),
        ];
        let set = senders_with_human_class_mail(&emails);
        assert!(set.contains("devi.rao@northlightstudio.example"));
        assert!(set.contains("amelie.lavoie@freemail.example"));
        assert!(!set.contains("domains@registrar-press.example"));
        assert!(!set.contains("communications@edsmtl.example"));
        assert_eq!(set.len(), 2);
    }

    /// The frozen corpus's seed payload: every mapped class counted,
    /// the person auto-replies and all calendar mail skipped. The
    /// realism re-freeze adds the DSN-wrapped owner sends and the
    /// recent-person plantings to person, and the fresh-address
    /// dilution split across business/system.
    #[test]
    fn fixture_payload_counts_match_the_frozen_corpus() {
        let manifest: ExpectedManifest =
            crate::expected::read(&fixture_dir().join("manifest_eval.db")).unwrap();
        let payload = seed_payload(&manifest.scenario_id, &manifest.emails).unwrap();
        assert_eq!(payload.len(), 190);
        let by_class: BTreeMap<String, usize> =
            payload.iter().fold(BTreeMap::new(), |mut counts, seed| {
                *counts.entry(seed.sender_class.clone()).or_insert(0) += 1;
                counts
            });
        assert_eq!(by_class.get("person").copied(), Some(114));
        assert_eq!(by_class.get("newsletter").copied(), Some(13));
        assert_eq!(by_class.get("business").copied(), Some(33));
        assert_eq!(by_class.get("system").copied(), Some(30));
        let mids: std::collections::HashSet<&str> = payload
            .iter()
            .map(|seed| seed.rfc_message_id.as_str())
            .collect();
        assert_eq!(mids.len(), payload.len(), "mids are unique");
    }

    /// FIXTURE VERIFICATION for the corpus sender-list window: the
    /// window past the pinned cutoff must hold ≥1 human-classified
    /// and ≥1 automated-classified sender for the seeded-facts tier.
    ///
    /// On the frozen corpus v2, both halves hold. The human half —
    /// seven distinct persons with Personal mail in the window
    /// (damien.rocher, fanny.ollier, lucie.chevalier, sarah.kubler,
    /// tom.s.ferreira, yohan.demange, yusuf.adeyemi, all → person;
    /// calendar mail stays unseeded by the calendar rule). The
    /// automated half — bulletin@meridianbank speaks as both a
    /// notification (system) and the issue digest (newsletter, newest
    /// wins), and the corpus-v2 Wise plantings add
    /// notifications@wise.example money-in/out mail (business). The
    /// livecheck corpus battery builds its "automated sender in the
    /// last 14 days" fixture from these rows; if the corpus loses
    /// in-window machine mail or the mapping changes, this assertion
    /// breaks and the inventory must be re-derived deliberately.
    #[test]
    fn fixture_final_fourteen_days_sender_inventory_is_pinned() {
        let manifest: ExpectedManifest =
            crate::expected::read(&fixture_dir().join("manifest_eval.db")).unwrap();
        let human_mail_senders = senders_with_human_class_mail(&manifest.emails);
        let class_of = |email: &ExpectedEmail| {
            sender_class_for(
                &email.class,
                email.sender_is_person,
                human_mail_senders.contains(email.from_addr.as_str()),
            )
        };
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
                "E146", "E147", "E148", "E149", "E150", "E151", "E157", "E158", "E159", "E163",
                "E164", "E165", "E166", "E167", "E168", "E169", "E170", "E171", "E172", "E173",
                "E174", "E175", "E179", "E180", "E181", "E182", "E183", "E184", "E185", "E186",
                "E187", "E188", "E189", "E190", "E191", "E192", "E193", "E194", "E195", "E196",
                "E197", "E198", "E199", "E200", "E201", "E202", "E203", "E204", "E205", "E206",
            ],
            "the corpus window after the pinned cutoff"
        );

        let mut humans: Vec<&str> = window
            .iter()
            .filter(|email| class_of(email) == Some("person"))
            .map(|email| email.from_addr.as_str())
            .collect();
        humans.sort_unstable();
        humans.dedup();
        assert_eq!(
            humans.join(" | "),
            [
                "amelie.lavoie@northlightstudio.example",
                "anais.guillard@freemail.example",
                "antoine.rivet@freemail.example",
                "camille.fournier@freemail.example",
                "chantal.dubois@fondationriviere.example",
                "damien.roche@freemail.example",
                "elodie.charbonnier@freemail.example",
                "fanny.ollier@freemail.example",
                "hugo.tremblay@freemail.example",
                "lucie.chevalier@freemail.example",
                "marc.tremblay@halcyoncafe.example",
                "margaux.lefevre@freemail.example",
                "olivier.girard@atelierpresse.example",
                "sarah.chen@northlightstudio.example",
                "sarah.kubler@freemail.example",
                "sophie.delacroix@freemail.example",
                "tom.s.ferreira@northlightstudio.example",
                "yohan.demange@freemail.example",
                "yusuf.adeyemi@northlightstudio.example",
            ]
            .join(" | "),
            "the human fixtures: the seven corpus-v2 persons plus the three \
             recent-person plantings (antoine.rivet, camille.fournier, \
             sophie.delacroix) and the foundation contact pinned person"
        );

        let mut automated: Vec<(&str, &str)> = window
            .iter()
            .filter(|email| {
                matches!(
                    class_of(email),
                    Some("business") | Some("system") | Some("newsletter")
                )
            })
            .map(|email| (email.from_addr.as_str(), class_of(email).unwrap()))
            .collect();
        automated.sort_unstable();
        automated.dedup();
        assert_eq!(
            automated,
            vec![
                ("billing@ledgerly.example", "system"),
                ("bulletin@meridianbank.example", "newsletter"),
                ("bulletin@meridianbank.example", "system"),
                ("cantine@edsmtl.example", "business"),
                ("info@atelierpresse.example", "business"),
                ("invoices@ledgerly.example", "business"),
                ("notices1@meridianbank.example", "system"),
                ("notices2@meridianbank.example", "business"),
                ("notices3@meridianbank.example", "system"),
                ("notifications@wise.example", "business"),
                ("orders@enseigneslumiere.example", "business"),
                ("production@enseigneslumiere.example", "business"),
                ("production@enseigneslumiere.example", "system"),
            ],
            "the automated fixtures: the bank bulletin speaks in-window as both a \
             notification (E150 → system) and the issue-#4 digest (E151 → newsletter), \
             the digest newest so the sender's effective class is newsletter; the \
             census-dilution notices1-3@ singletons plus the Ledgerly invoice/billing \
             pair and the signage status stream round out the machine half"
        );
    }
}
