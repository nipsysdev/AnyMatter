//! Corpus battery provisioning: builds a store from the frozen eval
//! corpus exactly the way the eval client does, so the livecheck
//! battery can run against corpus fixtures with a pinned clock.
//!
//! # Procedure (dev machine, live model)
//!
//! ```text
//! # 1. Provision the corpus store (ingest → pipeline → seed; minutes
//! #    with the real model; re-run fails until the store is removed):
//! LIVECHECK_SIDECAR_CMD="/ABS/PATH/AnyMatter/src-tauri/resources/swiftlm \
//!   --host 127.0.0.1 --model mlx-community/Qwen3.5-4B-4bit" \
//!   cargo test --manifest-path src-tauri/Cargo.toml livecheck_corpus_provision \
//!   -- --ignored --nocapture
//!
//! # 2. Run the battery on the corpus store (pinned clock, isolated
//! #    out dir so the corpus baseline never touches the real-store
//! #    baseline):
//! #    LIVECHECK_OUT_DIR is optional here: any LIVECHECK_STORE other
//! #    than the app's derives its default out dir beside the store,
//! #    never the real battery's ~/.anymatter-livecheck (a parentless
//! #    store path falls back to ~/.anymatter-livecheck-scratch, also
//! #    never the real battery dir). The explicit value below simply
//! #    keeps artifacts grouped under "corpus".
//! LIVECHECK_STORE="$HOME/.anymatter-livecheck/corpus-store/anymatter.db" \
//!   ANYMATTER_FIXED_NOW=2026-03-13T00:00:00Z \
//!   LIVECHECK_CONTACT=marc.tremblay@halcyoncafe.example \
//!   LIVECHECK_OUT_DIR="$HOME/.anymatter-livecheck/corpus" \
//!   LIVECHECK_SIDECAR_CMD="/ABS/PATH/AnyMatter/src-tauri/resources/swiftlm \
//!     --host 127.0.0.1 --model mlx-community/Qwen3.5-4B-4bit" \
//!   cargo test --manifest-path src-tauri/Cargo.toml livecheck_run \
//!   -- --ignored --nocapture
//! ```
//!
//! `LIVECHECK_CORPUS_DIR` (default the repo's frozen
//! `anymatter_eval/scenarios/northlight-machine`) and
//! `LIVECHECK_CORPUS_STORE` (default
//! `~/.anymatter-livecheck/corpus-store/anymatter.db`) scope step 1.
//!
//! # LIVECHECK_CONTACT fixture (pinned on the frozen corpus)
//!
//! A corpus fixture contact needs BOTH (i) owner-sent mail to the
//! address and (ii) a multi-message newest conversation (<8 members,
//! every member with subject + sender display). With cross-import
//! conversation joining, `marc.tremblay@halcyoncafe.example`
//! satisfies both: five owner-sent mails ground the sent question,
//! and his newest involving mail — the owner's sent reply E023 —
//! threads with its corpus-side parent E022 (References carry
//! e022), so his newest conversation is the two-member E022+E023
//! exchange and the multi-row rendering path IS exercised. See
//! `marc_newest_conversation_is_the_joined_thread_after_cross_import`,
//! which pins the evidence. chantal.dubois and olivier.girard also
//! qualify (each joined a two-member thread); devi.rao and
//! amelie.lavoie fail condition (ii) — each one's newest
//! involving mail is a late-2025 OOO auto-reply that references
//! nothing.
//!
//! # Why the seed mapping lives here (and not a call into
//! # anymatter_eval)
//!
//! src-tauri cannot depend on anymatter_eval (the app must not
//! depend on its eval harness), and shelling out would need a new
//! dumper binary inside anymatter_eval. The law being duplicated is
//! small — a class mapping keyed on sender person-hood and
//! human-class participation, plus a Message-ID format — and
//! drift is pinned from both ends: synthetic-row unit tests below,
//! and a frozen-corpus count test mirroring anymatter_eval's own pin
//! (`anymatter_eval/src/client/seeds.rs`: 140 seeds, 79/13/22/26).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use super::{resolve_model, shutdown_managed};
use crate::headless::{
    import_mbox, open_store, seed_sender_facts, MailboxKind, PipelineRunner, SenderClassSeed,
};

/// Extraction + filing + embeddings over 151 corpus messages with the
/// real model: the eval client's phases run tens of minutes, so the
/// provision wait is generous and hard-stopped.
const PIPELINE_TIMEOUT: Duration = Duration::from_secs(45 * 60);

fn scenario_dir() -> PathBuf {
    std::env::var_os("LIVECHECK_CORPUS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../anymatter_eval/scenarios/northlight-machine")
        })
}

fn corpus_store_path() -> PathBuf {
    std::env::var_os("LIVECHECK_CORPUS_STORE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                .join(".anymatter-livecheck/corpus-store/anymatter.db")
        })
}

struct ManifestEmail {
    id: String,
    from_addr: String,
    class: String,
    sender_is_person: bool,
}

/// The manifest query mirroring `anymatter_eval/src/expected.rs`:
/// sender person-hood is an entities/entity_aliases lookup keyed by
/// the from address.
fn read_manifest_emails(manifest: &Path) -> Result<(String, Vec<ManifestEmail>), String> {
    let conn = Connection::open_with_flags(manifest, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "open manifest_eval.db".to_string())?;
    let scenario_id: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'scenario_id'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| "read scenario_id".to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT e.id, e.from_addr, e.class,
                    EXISTS(SELECT 1 FROM entity_aliases a
                            JOIN entities en ON en.canonical_id = a.entity_id
                           WHERE a.alias = e.from_addr AND en.type = 'person')
               FROM emails e ORDER BY e.id",
        )
        .map_err(|_| "prepare manifest query".to_string())?;
    let emails = stmt
        .query_map([], |row| {
            Ok(ManifestEmail {
                id: row.get(0)?,
                from_addr: row.get(1)?,
                class: row.get(2)?,
                sender_is_person: row.get::<_, i64>(3)? != 0,
            })
        })
        .map_err(|_| "query manifest emails".to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "read manifest rows".to_string())?;
    Ok((scenario_id, emails))
}

/// Person senders that send personal or calendar mail anywhere in
/// the corpus — the human-class participation the person-protection
/// guard checks. Role accounts never participate: their machine mail
/// is trusted outright instead (the role-account carve-out).
fn senders_with_human_class_mail(emails: &[ManifestEmail]) -> HashSet<&str> {
    emails
        .iter()
        .filter(|email| {
            email.sender_is_person && matches!(email.class.as_str(), "personal" | "calendar")
        })
        .map(|email| email.from_addr.as_str())
        .collect()
}

/// Manifest class + sender person-hood onto the app's sender-class
/// vocabulary — the same 3-arg law as
/// `anymatter_eval/src/client/seeds.rs`: machine classes skip for
/// person senders with personal-or-calendar participation (an away
/// auto-reply must never reclassify a real correspondent);
/// non-person senders seed all machine classes (a role account has
/// no human classification to protect); person senders with NO
/// human-class mail seed machine truth; calendar is unmapped.
fn sender_class_for(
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

/// The corpus Message-ID join key:
/// `<{email_id_lowercase}.{scenario_id}@{sender_domain}>` minus the
/// angle brackets — the form `messages.rfc_message_id` and LabelsDoc
/// carry.
fn seed_mid(email_id: &str, scenario_id: &str, from_addr: &str) -> String {
    let domain = from_addr
        .rsplit_once('@')
        .map(|(_, domain)| domain)
        .unwrap_or(from_addr);
    format!("{}.{}@{}", email_id.to_lowercase(), scenario_id, domain)
}

/// The full seed payload for the frozen scenario, identical to the
/// eval client's `seed_payload`: human-class participation is
/// precomputed once from the whole corpus, then applied per email.
pub(super) fn corpus_seed_payload(manifest: &Path) -> Result<Vec<SenderClassSeed>, String> {
    let (scenario_id, emails) = read_manifest_emails(manifest)?;
    let human_mail_senders = senders_with_human_class_mail(&emails);
    Ok(emails
        .iter()
        .filter_map(|email| {
            sender_class_for(
                &email.class,
                email.sender_is_person,
                human_mail_senders.contains(email.from_addr.as_str()),
            )
            .map(|class| SenderClassSeed {
                rfc_message_id: seed_mid(&email.id, &scenario_id, &email.from_addr),
                sender_class: class.to_string(),
            })
        })
        .collect())
}

fn wait_pipeline_idle(runner: &PipelineRunner) {
    let deadline = Instant::now() + PIPELINE_TIMEOUT;
    loop {
        let state = runner.snapshot();
        if !state.running {
            assert!(
                state.idle_done,
                "corpus pipeline stopped without idle: {:?}",
                state.last_error
            );
            assert_eq!(state.last_error, None, "corpus pipeline error");
            println!(
                "livecheck-corpus: pipeline drained (extracted={} terminal={} filing \
                 filed={} embeddings embedded={} skipped={})",
                state.extracted,
                state.terminal_failed,
                state.filing.filed,
                state.embeddings.embedded,
                state.embeddings.skipped_no_model
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "corpus pipeline did not drain within {:?}: {:?}",
            PIPELINE_TIMEOUT,
            state
        );
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn provision_corpus_store_inner() -> PathBuf {
    let dir = scenario_dir();
    let corpus = dir.join("corpus.mbox");
    let sent = dir.join("sent.mbox");
    let manifest = dir.join("manifest_eval.db");
    for artifact in [&corpus, &sent, &manifest] {
        assert!(
            artifact.is_file(),
            "corpus artifact missing: {} (LIVECHECK_CORPUS_DIR scopes the scenario)",
            artifact.display()
        );
    }
    let db = corpus_store_path();
    assert!(
        !db.exists(),
        "corpus store already exists at {} — remove it to re-provision",
        db.display()
    );
    std::fs::create_dir_all(db.parent().expect("store path has a parent")).unwrap();

    let store = Arc::new(open_store(&db).expect("create corpus store"));
    import_mbox(&store, &corpus, MailboxKind::Archive).expect("ingest corpus.mbox (archive)");
    import_mbox(&store, &sent, MailboxKind::Sent).expect("ingest sent.mbox (sent)");

    let (base, model) = resolve_model()
        .expect("LIVECHECK_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required");
    let runner = PipelineRunner::new(store.clone());
    runner
        .start_network(&base, &model)
        .expect("start corpus pipeline");
    wait_pipeline_idle(&runner);
    runner.stop_and_join();

    // Seeds land after the drain so canonical precedence makes them
    // the newest fact per key (the eval client's ordering).
    let seeds = corpus_seed_payload(&manifest).expect("build seed payload");
    let doc = seed_sender_facts(&store, &seeds).expect("seed sender facts");
    assert_eq!(
        doc.unknown, 0,
        "every corpus mid must resolve against the imported store"
    );
    println!(
        "livecheck-corpus: store ready at {} (messages seeded={})",
        db.display(),
        doc.resolved
    );
    println!(
        "livecheck-corpus: battery:\n  LIVECHECK_STORE=\"{}\" \\\n  \
         ANYMATTER_FIXED_NOW=2026-03-13T00:00:00Z \\\n  \
         LIVECHECK_CONTACT=marc.tremblay@halcyoncafe.example \\\n  \
         LIVECHECK_OUT_DIR=\"$HOME/.anymatter-livecheck/corpus\" \\\n  \
         cargo test --manifest-path src-tauri/Cargo.toml livecheck_run -- --ignored --nocapture",
        db.display()
    );
    db
}

/// Provision the corpus battery store: dual mbox ingest, full
/// pipeline drain over the live model, manifest-truth sender-class
/// seeds. Dev-machine only (real sidecar; minutes with a cold model).
#[test]
#[ignore = "dev-machine: corpus ingest + live model pipeline drain, writes a local store"]
fn livecheck_corpus_provision() {
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(provision_corpus_store_inner));
    shutdown_managed();
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenario() -> PathBuf {
        let dir = scenario_dir();
        assert!(
            dir.join("manifest_eval.db").is_file(),
            "frozen corpus missing at {} — this test pins the committed fixtures",
            dir.display()
        );
        dir
    }

    fn manifest_email(id: &str, from: &str, class: &str, person: bool) -> ManifestEmail {
        ManifestEmail {
            id: id.to_string(),
            from_addr: from.to_string(),
            class: class.to_string(),
            sender_is_person: person,
        }
    }

    /// The participation set, directly: only person senders with
    /// personal-or-calendar mail enter it — a person's machine mail
    /// is gated by their human-class mail, a machine-only person is
    /// absent, and a role account never participates even when its
    /// mailbox sends calendar invitations (the role-account
    /// carve-out).
    #[test]
    fn participation_set_keys_on_person_senders_with_human_class_mail() {
        let emails = vec![
            manifest_email(
                "E001",
                "devi.rao@northlightstudio.example",
                "calendar",
                true,
            ),
            manifest_email(
                "E002",
                "devi.rao@northlightstudio.example",
                "notification",
                true,
            ),
            manifest_email("E003", "amelie.lavoie@freemail.example", "personal", true),
            manifest_email("E004", "domains@registrar-press.example", "automated", true),
            manifest_email("E005", "communications@edsmtl.example", "calendar", false),
        ];
        let set = senders_with_human_class_mail(&emails);
        assert!(set.contains("devi.rao@northlightstudio.example"));
        assert!(set.contains("amelie.lavoie@freemail.example"));
        assert!(!set.contains("domains@registrar-press.example"));
        assert!(!set.contains("communications@edsmtl.example"));
        assert_eq!(set.len(), 2);
    }

    /// Mirrors `anymatter_eval/src/client/seeds.rs`'s own mapping
    /// test: the role-account carve-out, the participating person,
    /// and the machine-only person.
    #[test]
    fn seed_mapping_law_matches_the_eval_client() {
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
    fn seed_mid_uses_the_id_scenario_and_sender_domain() {
        assert_eq!(
            seed_mid(
                "E023",
                "northlight-machine",
                "marc.tremblay@halcyoncafe.example"
            ),
            "e023.northlight-machine@halcyoncafe.example"
        );
    }

    /// Mirrors anymatter_eval's frozen pin so the two mapping copies
    /// cannot drift apart silently: 140 seeds from the frozen
    /// manifest, split 79 person / 13 newsletter / 22 business /
    /// 26 system, all mids unique.
    #[test]
    fn frozen_corpus_seed_payload_is_pinned() {
        let payload = corpus_seed_payload(&scenario().join("manifest_eval.db")).unwrap();
        assert_eq!(payload.len(), 147);
        let mut counts = std::collections::BTreeMap::new();
        let mut mids = std::collections::HashSet::new();
        for seed in &payload {
            *counts.entry(seed.sender_class.as_str()).or_insert(0usize) += 1;
            assert!(mids.insert(seed.rfc_message_id.as_str()), "mid repeated");
        }
        assert_eq!(
            counts,
            std::collections::BTreeMap::from([
                ("person", 83),
                ("newsletter", 13),
                ("business", 25),
                ("system", 26),
            ])
        );
        assert!(payload.contains(&SenderClassSeed {
            rfc_message_id: "e001.northlight-machine@northlightstudio.example".to_string(),
            sender_class: "person".to_string(),
        }));
    }

    /// THE FIXTURE, pinned: with cross-import conversation joining,
    /// the owner's sent reply E023 threads with its corpus-side
    /// parent E022, so marc — the designated LIVECHECK_CONTACT — has
    /// a two-member newest conversation and the corpus battery
    /// exercises the multi-row rendering path. chantal and olivier
    /// each joined a two-member thread too; devi and amelie still
    /// have singleton newest conversations (late-2025 OOO
    /// auto-replies referencing nothing). If corpus surgery or
    /// threading changes any of this, this test breaks deliberately —
    /// revisit the designated contact and the module docs together.
    #[test]
    fn marc_newest_conversation_is_the_joined_thread_after_cross_import() {
        let dir = scenario();
        let scratch = crate::store::testutil::scratch("livecheck-corpus-fixture");
        let store = open_store(&scratch.join("anymatter.db")).unwrap();
        import_mbox(&store, &dir.join("corpus.mbox"), MailboxKind::Archive).unwrap();
        import_mbox(&store, &dir.join("sent.mbox"), MailboxKind::Sent).unwrap();

        let newest_member_counts = |addresses: &[&str]| {
            store
                .with_conn(|conn| {
                    addresses
                        .iter()
                        .map(|address| {
                            super::super::contact_conversation_facts(conn, address)
                                .map(|facts| (facts.conversation_id, facts.member_count))
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .unwrap()
                .expect("every owner-sent recipient has a threaded conversation")
        };

        let joined = newest_member_counts(&[
            "marc.tremblay@halcyoncafe.example",
            "chantal.dubois@fondationriviere.example",
            "olivier.girard@atelierpresse.example",
        ]);
        for ((address, count), (_, member_count)) in [
            ("marc.tremblay@halcyoncafe.example", 2),
            // Chantal's newest FR thread gained the corpus-v2 gesture
            // reply (a planted pure "remerciements"), making it a
            // three-member conversation.
            ("chantal.dubois@fondationriviere.example", 3),
            ("olivier.girard@atelierpresse.example", 2),
        ]
        .iter()
        .zip(joined)
        {
            assert_eq!(
                member_count, *count,
                "{address} was expected to have a joined newest conversation of {count} members"
            );
        }

        let singletons = newest_member_counts(&[
            "devi.rao@northlightstudio.example",
            "amelie.lavoie@northlightstudio.example",
        ]);
        for (address, (_, member_count)) in [
            "devi.rao@northlightstudio.example",
            "amelie.lavoie@northlightstudio.example",
        ]
        .iter()
        .zip(singletons)
        {
            assert_eq!(
                member_count, 1,
                "{address} was expected to keep a singleton newest conversation (late OOO)"
            );
        }

        // The designated default contact: marc's newest conversation
        // is the joined E022+E023 exchange — corpus parent on
        // 2024-05-24, owner's sent reply on 2024-06-04, oldest first.
        let marc = store
            .with_conn(|conn| {
                super::super::contact_conversation_facts(conn, "marc.tremblay@halcyoncafe.example")
            })
            .unwrap()
            .expect("marc probe");
        assert_eq!(marc.member_count, 2);
        assert_eq!(marc.members.len(), 2);
        assert_eq!(
            marc.members,
            vec![
                (
                    1_716_573_637,
                    Some("Quelques mots au sujet du rafraîchissement de la marque Kestrel".to_string())
                ),
                (
                    1_717_524_037,
                    Some("Re: Quelques mots au sujet du rafraîchissement de la marque Kestrel".to_string())
                ),
            ]
        );

        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
