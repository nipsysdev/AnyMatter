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
//! # 2. Run the battery on the corpus store (isolated out dir so the
//! #    corpus baseline never touches the real-store baseline):
//! #    LIVECHECK_OUT_DIR is optional here: any LIVECHECK_STORE other
//! #    than the app's derives its default out dir beside the store,
//! #    never the real battery's ~/.anymatter-livecheck (a parentless
//! #    store path falls back to ~/.anymatter-livecheck-scratch, also
//! #    never the real battery dir). The explicit value below simply
//! #    keeps artifacts grouped under "corpus".
//! #    The clock needs NO env var: provisioning stamps the corpus
//! #    manifest's observed_as_of beside the store, and the battery
//! #    pins itself from it (ANYMATTER_FIXED_NOW still overrides).
//! LIVECHECK_STORE="$HOME/.anymatter-livecheck/corpus-store/anymatter.db" \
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
//! dumper binary inside anymatter_eval. The laws being duplicated
//! are small — a class mapping keyed on sender person-hood and
//! human-class participation, plus the Message-ID minting ported
//! verbatim from `anymatter_eval/src/format/threading.rs`
//! (`message_id_from_parts` over manifest columns) — and drift is
//! pinned from both ends: synthetic-row unit tests below, a
//! frozen-corpus count test mirroring anymatter_eval's own pin
//! (`anymatter_eval/src/client/seeds.rs`: 156 seeds, 89/13/26/28),
//! and an mbox-membership test proving every seed mid is the exact
//! Message-ID the frozen emission carries.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

use super::{resolve_model, shutdown_managed};
use crate::headless::{
    import_mbox, open_store, seed_sender_facts, MailboxKind, PipelineRunner, SenderClassSeed,
};

/// Extraction + filing + embeddings over 155 corpus messages with the
/// real model: the eval client's phases run tens of minutes, so the
/// provision wait is generous and hard-stopped.
const PIPELINE_TIMEOUT: Duration = Duration::from_secs(45 * 60);

/// The manifest meta key carrying the corpus's observation date — the
/// same row `anymatter_eval`'s render stage stamps (day after the
/// newest email, at UTC midnight). src-tauri cannot depend on
/// anymatter_eval, so the key and the derivation law are duplicated
/// here and pinned from both ends by tests, exactly like the seed
/// mapping below.
const OBSERVED_AS_OF_KEY: &str = "observed_as_of";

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
    date_utc: String,
    sender_is_person: bool,
    is_mailing_list: bool,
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
            "SELECT e.id, e.from_addr, e.class, e.is_mailing_list, e.date_utc,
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
                is_mailing_list: row.get::<_, i64>(3)? != 0,
                date_utc: row.get(4)?,
                sender_is_person: row.get::<_, i64>(5)? != 0,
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

/// The corpus Message-ID join key, minted by the same single law
/// the emission uses (`anymatter_eval/src/format/threading.rs`
/// `message_id_from_parts`, bracket-stripped the way
/// `messages.rfc_message_id` and LabelsDoc carry it): a
/// per-persona client fingerprint before the '@' — Apple Mail
/// uppercase UUIDs, provider webmail base64ish tokens, Exchange
/// hex — while machine senders keep transport-shaped id-lefts
/// (Postfix daemon stamp, Mailman list sequence, ESP token); the
/// RHS is always the sender domain. The hash and stream helpers
/// below are verbatim ports of the eval side's.
fn seed_mid(email: &ManifestEmail, scenario_id: &str) -> String {
    let domain = sender_domain(&email.from_addr);
    format!("{}@{}", mid_left(email, scenario_id, domain), domain)
}

/// The text after the LAST '@' of the sender address (same rule as
/// the eval side's `sender_domain`).
fn sender_domain(address: &str) -> &str {
    match address.rsplit_once('@') {
        Some((_, domain)) => domain,
        None => address,
    }
}

/// FNV-1a with a 0x1f separator per part — the eval side's
/// `generate::stable_hash`, the one hash every minted id derives
/// from.
fn stable_hash(parts: &[&str]) -> u64 {
    let mut h = 1469598103934665603u64;
    for part in parts {
        for byte in part.as_bytes() {
            h = (h ^ *byte as u64).wrapping_mul(1099511628211);
        }
        h = (h ^ 0x1f).wrapping_mul(1099511628211);
    }
    h
}

fn mid_left(email: &ManifestEmail, scenario: &str, domain: &str) -> String {
    if is_dsn_addr(&email.from_addr) {
        return postfix_left(scenario, &email.id, &email.date_utc);
    }
    if email.sender_is_person {
        return match persona_family(scenario, &email.from_addr) {
            PersonaFamily::AppleMail => uuid_upper(stable_hash(&["mid", scenario, &email.id])),
            PersonaFamily::ProviderWebmail => webmail_left(
                stable_hash(&["mid", scenario, &email.id]),
                (24 + stable_hash(&["mid-len", scenario, &email.id]) % 10) as usize,
            ),
            PersonaFamily::Exchange => hex_left(stable_hash(&["mid", scenario, &email.id]), 32),
        };
    }
    if email.is_mailing_list {
        let (year, month, day, ..) = utc_stamp_parts(&email.date_utc);
        let list_name = domain.split('.').next().unwrap_or(domain);
        return format!(
            "{list_name}.{year:04}{month:02}{day:02}.{:04}",
            1 + stable_hash(&["mid-seq", scenario, &email.id]) % 900
        );
    }
    format!(
        "{}.{}",
        hex_left(stable_hash(&["mid", scenario, &email.id]), 32),
        1_000_000 + stable_hash(&["mid-esp", scenario, &email.id]) % 9_000_000
    )
}

/// A daemon bounce: the sender local part is the mailer-daemon
/// convention (same rule as the eval side's `headers::is_dsn`).
fn is_dsn_addr(from_addr: &str) -> bool {
    let local = from_addr
        .split_once('@')
        .map_or(from_addr, |(local, _)| local);
    local.eq_ignore_ascii_case("mailer-daemon")
}

/// Postfix daemon mint: `yyyymmddHHMMSS.QUEUEID` stamped at the
/// bounce's send instant.
fn postfix_left(scenario: &str, email_id: &str, date_utc: &str) -> String {
    let (year, month, day, hour, minute, second) = utc_stamp_parts(date_utc);
    format!(
        "{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}.{}",
        upper_alnum(stable_hash(&["mid-qid", scenario, email_id]), 11)
    )
}

/// ≈40% Apple Mail, ≈40% provider webmail, ≈20% Exchange — one
/// client per persona, stable across every email the persona sends.
enum PersonaFamily {
    AppleMail,
    ProviderWebmail,
    Exchange,
}

fn persona_family(scenario: &str, sender_addr: &str) -> PersonaFamily {
    match stable_hash(&["mid-family", scenario, sender_addr]) % 10 {
        0..=3 => PersonaFamily::AppleMail,
        4..=7 => PersonaFamily::ProviderWebmail,
        _ => PersonaFamily::Exchange,
    }
}

/// The manifest's RFC 3339 instant to UTC calendar digits; an
/// unparseable date (hand-built fixtures only) falls back to the
/// epoch, the same deterministic floor the eval side uses.
fn utc_stamp_parts(date_utc: &str) -> (i64, i64, i64, i64, i64, i64) {
    let unix = super::super::parse_rfc3339_unix(date_utc).unwrap_or(0);
    let days = unix.div_euclid(86_400);
    let seconds = unix.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    (
        year,
        month,
        day,
        seconds / 3_600,
        (seconds / 60) % 60,
        seconds % 60,
    )
}

/// Apple Mail: uppercase UUID with the v4 version and variant nibbles.
fn uuid_upper(seed: u64) -> String {
    let mut bytes = [0u8; 16];
    let mut stream = seed;
    for byte in bytes.iter_mut() {
        stream = stream
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *byte = (stream >> 33) as u8;
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Provider webmail: base64ish token with a couple of dots.
fn webmail_left(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut stream = seed;
    let mut out = String::from("CA");
    for index in 0..len {
        stream = stream
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        if index > 6 && index % 11 == 3 {
            out.push('.');
        } else {
            out.push(ALPHABET[((stream >> 33) % 64) as usize] as char);
        }
    }
    out
}

fn hex_left(seed: u64, len: usize) -> String {
    let mut stream = seed;
    let mut out = String::with_capacity(len);
    while out.len() < len {
        stream = stream
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out.push_str(&format!("{:016x}", stream));
    }
    out.truncate(len);
    out
}

fn upper_alnum(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut stream = seed;
    (0..len)
        .map(|_| {
            stream = stream
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ALPHABET[((stream >> 33) % 36) as usize] as char
        })
        .collect()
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
                rfc_message_id: seed_mid(email, &scenario_id),
                sender_class: class.to_string(),
            })
        })
        .collect())
}

/// The corpus battery's clock pin: the manifest's `observed_as_of`
/// row — every manifest the renderer writes carries it, so a manifest
/// with no row is a hard error rather than a silent wall-clock pin.
/// A row that is blank, unparseable, or older than the newest email
/// would silently misdate every recency window, so it is warned
/// about and discarded in favor of the day-after-newest derivation.
fn resolve_corpus_pin(manifest: &Path) -> Result<String, String> {
    let row = match read_observed_as_of_row(manifest) {
        Ok(Some(row)) => row,
        Ok(None) => {
            return Err(format!(
                "manifest has no '{OBSERVED_AS_OF_KEY}' row — every rendered manifest carries it"
            ));
        }
        Err(reason) => {
            eprintln!(
                "livecheck-corpus: {OBSERVED_AS_OF_KEY} row unreadable ({reason}) — \
                 falling back to day-after-newest"
            );
            return derived_pin(manifest);
        }
    };
    let trimmed = row.trim();
    if trimmed.is_empty() {
        eprintln!(
            "livecheck-corpus: blank {OBSERVED_AS_OF_KEY} row — \
             falling back to day-after-newest"
        );
        return derived_pin(manifest);
    }
    let Some(pin_unix) = super::super::parse_rfc3339_unix(trimmed) else {
        eprintln!(
            "livecheck-corpus: unparseable {OBSERVED_AS_OF_KEY} row {trimmed} — \
             falling back to day-after-newest"
        );
        return derived_pin(manifest);
    };
    if let Some(newest) = newest_date_utc(manifest) {
        if let Some(newest_unix) = super::super::parse_rfc3339_unix(&newest) {
            if pin_unix < newest_unix {
                eprintln!(
                    "livecheck-corpus: {OBSERVED_AS_OF_KEY} row {trimmed} predates the \
                     newest email {newest} — falling back to day-after-newest"
                );
                return derived_pin(manifest);
            }
        }
    }
    Ok(row)
}

/// The failure-mode fallback behind the row guards: the
/// day-after-newest derivation. A manifest it cannot derive from
/// (no emails, unreadable database) fails the resolution too.
fn derived_pin(manifest: &Path) -> Result<String, String> {
    day_after_newest(manifest)
        .ok_or_else(|| "cannot derive day-after-newest from the manifest's emails".to_string())
}

fn read_observed_as_of_row(manifest: &Path) -> Result<Option<String>, String> {
    let conn = Connection::open_with_flags(manifest, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "open manifest_eval.db".to_string())?;
    match conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        rusqlite::params![OBSERVED_AS_OF_KEY],
        |row| row.get(0),
    ) {
        Ok(value) => Ok(Some(value)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(_) => Err("read observed_as_of row".to_string()),
    }
}

/// The newest `date_utc` in the manifest. The RFC 3339 rows share
/// one fixed format, so the SQL MAX (lexicographic) is the
/// chronological newest.
fn newest_date_utc(manifest: &Path) -> Option<String> {
    let conn = Connection::open_with_flags(manifest, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.query_row("SELECT MAX(date_utc) FROM emails", [], |row| row.get(0))
        .ok()
}

/// The day after the newest email, at UTC midnight, derived from the
/// manifest's `emails.date_utc` column.
fn day_after_newest(manifest: &Path) -> Option<String> {
    next_utc_midnight(newest_date_utc(manifest)?.get(0..10)?)
}

/// The `YYYY-MM-DD` prefix of an RFC 3339 instant to the next day's
/// `YYYY-MM-DDT00:00:00Z`, via ask's integer civil-date math (the
/// app crate has no chrono). Calendar bounds — month lengths and
/// leap years — come from ask's `date_to_days`, so an impossible
/// date (Feb 31) is a parse failure, not a silent roll into March.
fn next_utc_midnight(date: &str) -> Option<String> {
    let (year, month, day) = civil_from_days(super::super::date_to_days(date)? + 1);
    Some(format!("{year:04}-{month:02}-{day:02}T00:00:00Z"))
}

/// Days since the epoch to (y, m, d) — Howard Hinnant's
/// civil_from_days, the inverse of ask's `days_from_civil`.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Stamp the clock pin beside the provisioned store so the battery
/// run pins itself (see `livecheck::apply_corpus_clock_pin`).
fn write_corpus_clock_pin(store: &Path, pin: &str) -> std::io::Result<()> {
    std::fs::write(
        store
            .parent()
            .expect("store path has a parent")
            .join(super::CORPUS_CLOCK_FILE),
        format!("{pin}\n"),
    )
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

    // The battery's clock pin comes from the corpus itself: stamped
    // beside the store so the run needs no operator-set env var.
    let pin = resolve_corpus_pin(&manifest)
        .expect("resolve the corpus clock pin from the manifest's observed_as_of row");
    write_corpus_clock_pin(&db, &pin).expect("stamp the corpus clock pin beside the store");
    println!(
        "livecheck-corpus: store ready at {} (messages seeded={}, clock pin {})",
        db.display(),
        doc.resolved,
        pin
    );
    println!(
        "livecheck-corpus: battery (clock pins itself; ANYMATTER_FIXED_NOW overrides):\n  \
          LIVECHECK_STORE=\"{}\" \\\n  \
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
        manifest_email_full(id, from, class, person, false, "2026-01-01T00:00:00+00:00")
    }

    fn manifest_email_full(
        id: &str,
        from: &str,
        class: &str,
        person: bool,
        is_mailing_list: bool,
        date_utc: &str,
    ) -> ManifestEmail {
        ManifestEmail {
            id: id.to_string(),
            from_addr: from.to_string(),
            class: class.to_string(),
            date_utc: date_utc.to_string(),
            sender_is_person: person,
            is_mailing_list,
        }
    }

    /// A synthetic manifest with the meta table and an emails table
    /// carrying only what the clock-pin reader touches: the
    /// `observed_as_of` row and the `date_utc` column.
    fn pin_fixture(tag: &str, observed_as_of: &str, date_utcs: &[&str]) -> PathBuf {
        let manifest = manifest_fixture(tag);
        let conn = Connection::open(&manifest).unwrap();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            rusqlite::params![OBSERVED_AS_OF_KEY, observed_as_of],
        )
        .unwrap();
        insert_email_dates(&conn, date_utcs);
        manifest
    }

    /// The error-path shape: a manifest with an emails table but no
    /// `observed_as_of` meta row at all.
    fn rowless_pin_fixture(tag: &str) -> PathBuf {
        let manifest = manifest_fixture(tag);
        let conn = Connection::open(&manifest).unwrap();
        insert_email_dates(&conn, &["2026-09-24T12:00:00+00:00"]);
        manifest
    }

    fn manifest_fixture(tag: &str) -> PathBuf {
        let dir = crate::store::testutil::scratch(tag);
        let manifest = dir.join("manifest_eval.db");
        let conn = Connection::open(&manifest).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE emails (id TEXT PRIMARY KEY, date_utc TEXT NOT NULL);",
        )
        .unwrap();
        manifest
    }

    fn insert_email_dates(conn: &Connection, date_utcs: &[&str]) {
        for (index, date_utc) in date_utcs.iter().enumerate() {
            conn.execute(
                "INSERT INTO emails (id, date_utc) VALUES (?1, ?2)",
                rusqlite::params![format!("E{index:03}"), date_utc],
            )
            .unwrap();
        }
    }

    /// The date law on literal prefixes: always the next day's UTC
    /// midnight, across month, year, and leap-day boundaries; garbage
    /// prefixes pin nothing rather than inventing a date.
    #[test]
    fn next_utc_midnight_crosses_calendar_boundaries() {
        assert_eq!(
            next_utc_midnight("2026-03-12"),
            Some("2026-03-13T00:00:00Z".to_string())
        );
        assert_eq!(
            next_utc_midnight("2024-02-28"),
            Some("2024-02-29T00:00:00Z".to_string()),
            "leap day"
        );
        assert_eq!(
            next_utc_midnight("2023-02-28"),
            Some("2023-03-01T00:00:00Z".to_string()),
            "non-leap February"
        );
        assert_eq!(
            next_utc_midnight("2024-12-31"),
            Some("2025-01-01T00:00:00Z".to_string()),
            "year boundary"
        );
        assert_eq!(
            next_utc_midnight("2026-01-31"),
            Some("2026-02-01T00:00:00Z".to_string())
        );
        assert_eq!(next_utc_midnight("2026-13-01"), None, "month out of range");
        assert_eq!(next_utc_midnight("2026-00-10"), None, "month out of range");
        assert_eq!(next_utc_midnight("2026-01-32"), None, "day out of range");
        assert_eq!(
            next_utc_midnight("2026-02-31"),
            None,
            "impossible day must not roll into March"
        );
        assert_eq!(
            next_utc_midnight("2024-02-30"),
            None,
            "leap February still ends on the 29th"
        );
        assert_eq!(next_utc_midnight("2026-04-31"), None, "April has 30 days");
        assert_eq!(next_utc_midnight("not-a-date"), None);
    }

    /// The manifest row is the declared truth: it wins even when the
    /// newest-email derivation would land elsewhere.
    #[test]
    fn corpus_pin_prefers_the_manifest_row() {
        let manifest = pin_fixture(
            "livecheck-pin-row",
            "2031-01-01T00:00:00Z",
            &["2026-09-24T12:00:00+00:00", "2026-02-03T09:00:00+00:00"],
        );
        assert_eq!(
            resolve_corpus_pin(&manifest),
            Ok("2031-01-01T00:00:00Z".to_string())
        );
    }

    /// A stale row predating the newest email would silently misdate
    /// every recency window: the guard discards it for the
    /// day-after-newest derivation.
    #[test]
    fn stale_pin_row_predating_the_newest_email_falls_back() {
        let manifest = pin_fixture(
            "livecheck-pin-stale",
            "2020-01-01T00:00:00Z",
            &["2026-09-24T12:00:00+00:00", "2026-02-03T09:00:00+00:00"],
        );
        assert_eq!(
            resolve_corpus_pin(&manifest),
            Ok("2026-09-25T00:00:00Z".to_string())
        );
    }

    /// Blank and unparseable rows pin nothing on their own: both
    /// fall back to the derivation rather than silently winning.
    #[test]
    fn blank_or_garbage_pin_rows_fall_back_to_the_derivation() {
        for (index, bad) in ["", "   ", "not-a-date"].iter().enumerate() {
            let manifest = pin_fixture(
                &format!("livecheck-pin-bad-{index}"),
                bad,
                &["2026-09-24T12:00:00+00:00"],
            );
            assert_eq!(
                resolve_corpus_pin(&manifest),
                Ok("2026-09-25T00:00:00Z".to_string()),
                "row {bad:?} must not win"
            );
        }
    }

    /// A manifest with no observed_as_of row is a hard error: every
    /// manifest the renderer writes carries the row, and silently
    /// pinning from the wall clock would misdate every recency
    /// window.
    #[test]
    fn a_manifest_without_the_pin_row_is_a_hard_error() {
        let manifest = rowless_pin_fixture("livecheck-pin-rowless");
        let err = resolve_corpus_pin(&manifest).unwrap_err();
        assert!(err.contains(OBSERVED_AS_OF_KEY), "{err}");
    }

    /// The frozen corpus's pin, pinned structurally so a corpus
    /// re-freeze can shift dates without breaking the shape: it
    /// parses as RFC 3339, lands strictly after the newest email's
    /// instant, and equals the fallback derivation (the manifest row,
    /// once committed, is the same law over the same instants).
    #[test]
    fn frozen_corpus_pin_parses_and_lands_after_the_newest_email() {
        use crate::ask::parse_rfc3339_unix;
        let manifest = scenario().join("manifest_eval.db");
        let pin = resolve_corpus_pin(&manifest).expect("the frozen corpus resolves a pin");
        let pin_unix = parse_rfc3339_unix(&pin).expect("pin parses as RFC 3339");
        assert!(pin.ends_with("T00:00:00Z"), "midnight UTC: {pin}");
        let conn =
            Connection::open_with_flags(&manifest, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let newest: String = conn
            .query_row("SELECT MAX(date_utc) FROM emails", [], |row| row.get(0))
            .unwrap();
        let newest_unix = parse_rfc3339_unix(&newest).expect("newest date_utc parses");
        assert!(
            pin_unix > newest_unix,
            "pin {pin} must observe after the newest email {newest}"
        );
        assert_eq!(Some(pin), day_after_newest(&manifest));
    }

    /// The provisioning stamp is what a battery run later reads back
    /// through livecheck's pin application.
    #[test]
    fn provisioning_stamp_round_trips_into_the_battery_reader() {
        let dir = crate::store::testutil::scratch("livecheck-pin-stamp");
        let store = dir.join("anymatter.db");
        write_corpus_clock_pin(&store, "2026-09-25T00:00:00Z").unwrap();
        assert_eq!(
            super::super::read_corpus_clock_pin(&store),
            Some("2026-09-25T00:00:00Z".to_string())
        );
        std::fs::remove_dir_all(&dir).unwrap();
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

    /// The minted shapes, one per branch of the emission's law, each
    /// literal the byte-exact Message-ID the frozen corpus carries
    /// for that manifest row: persona-family id-lefts (Apple UUID,
    /// provider webmail token) and transport id-lefts (Postfix
    /// daemon stamp, Mailman list sequence, ESP token), RHS always
    /// the sender domain, no angle brackets.
    #[test]
    fn seed_mid_mints_the_emission_law_shapes() {
        let mid = |id: &str, from: &str, person: bool, list: bool, date: &str| {
            seed_mid(
                &manifest_email_full(id, from, "unmapped-class", person, list, date),
                "northlight-machine",
            )
        };
        assert_eq!(
            mid(
                "E001",
                "sarah.chen@northlightstudio.example",
                true,
                false,
                "2024-01-01T20:15:14+00:00"
            ),
            "D5F919F6-FA37-4C07-A08A-B61AAD37DCDF@northlightstudio.example"
        );
        assert_eq!(
            mid(
                "E026",
                "promotions@winbig.example",
                true,
                false,
                "2024-07-01T11:35:45+00:00"
            ),
            "CAWJea1+Uj7dm7jZ.MdMiw/mEJ1.aiem@winbig.example"
        );
        assert_eq!(
            mid(
                "E094",
                "hugo.tremblay@freemail.example",
                true,
                false,
                "2026-01-16T17:47:28+00:00"
            ),
            "37f2449565dd2aee78ecfd993c1a1f25@freemail.example"
        );
        assert_eq!(
            mid(
                "E045",
                "mailer-daemon@meridianbank.example",
                false,
                false,
                "2024-12-19T23:35:09+00:00"
            ),
            "20241219233509.EOJGDAA33SC@meridianbank.example"
        );
        assert_eq!(
            mid(
                "E063",
                "news@fieldnotesweekly.example",
                false,
                true,
                "2025-05-30T11:15:50+00:00"
            ),
            "fieldnotesweekly.20250530.0704@fieldnotesweekly.example"
        );
        assert_eq!(
            mid(
                "E053",
                "no-reply@ledgerly.example",
                false,
                false,
                "2025-03-02T00:18:01+00:00"
            ),
            "a046cd2f5778db5b1be41eabfc6f354e.2127827@ledgerly.example"
        );
    }

    /// Mirrors anymatter_eval's frozen pin so the two mapping copies
    /// cannot drift apart silently: 190 seeds from the frozen
    /// manifest, split 114 person / 13 newsletter / 33 business /
    /// 30 system, all mids unique.
    #[test]
    fn frozen_corpus_seed_payload_is_pinned() {
        let payload = corpus_seed_payload(&scenario().join("manifest_eval.db")).unwrap();
        assert_eq!(payload.len(), 190);
        let mut counts = std::collections::BTreeMap::new();
        let mut mids = std::collections::HashSet::new();
        for seed in &payload {
            *counts.entry(seed.sender_class.as_str()).or_insert(0usize) += 1;
            assert!(mids.insert(seed.rfc_message_id.as_str()), "mid repeated");
        }
        assert_eq!(
            counts,
            std::collections::BTreeMap::from([
                ("person", 114),
                ("newsletter", 13),
                ("business", 33),
                ("system", 30),
            ])
        );
        assert!(payload.contains(&SenderClassSeed {
            rfc_message_id: "D5F919F6-FA37-4C07-A08A-B61AAD37DCDF@northlightstudio.example"
                .to_string(),
            sender_class: "person".to_string(),
        }));
    }

    /// THE JOIN, pinned from the emission side: every seed mid the
    /// battery mints must be the byte-exact Message-ID of a message
    /// in the frozen corpus or sent mbox. A mid shape that drifts
    /// from the emission's minting resolves to zero store rows and
    /// provisioning fails on the seed-unknown assert — this test
    /// breaks first, on the fixtures alone.
    #[test]
    fn every_seed_mid_matches_a_frozen_mbox_message_id() {
        let dir = scenario();
        let mut mbox_mids = HashSet::new();
        for box_name in ["corpus.mbox", "sent.mbox"] {
            let raw = std::fs::read_to_string(dir.join(box_name))
                .unwrap_or_else(|_| panic!("read {box_name}"));
            for line in raw.lines() {
                if let Some(rest) = line.strip_prefix("Message-ID:") {
                    mbox_mids.insert(rest.trim().trim_matches(['<', '>']).to_string());
                }
            }
        }
        let payload = corpus_seed_payload(&dir.join("manifest_eval.db")).unwrap();
        for seed in &payload {
            assert!(
                mbox_mids.contains(seed.rfc_message_id.as_str()),
                "seed mid {} resolves to no frozen mbox message",
                seed.rfc_message_id
            );
        }
    }

    /// THE FIXTURE, pinned: with cross-import conversation joining,
    /// marc — the designated LIVECHECK_CONTACT — keeps a multi-member
    /// newest conversation and the corpus battery exercises the
    /// multi-row rendering path. His newest exchange is the 2026
    /// Halcyon terrace chain: corpus-side E191+E192, joined by the
    /// owner-sent replies E201 and E205 (the follow-ups carrying
    /// In-Reply-To). The joined E022+E023 exchange stays
    /// older. chantal's newest conversation is her 2026 calendar
    /// invite E188 joined by the owner-sent reply E202 — two members.
    /// The planted promise pair still stays split — a corpus-side
    /// reply whose owner-sent parent imports second never joins,
    /// because cross-import joins key on stored own message-ids,
    /// which a reply imported before its parent never matches.
    /// olivier and devi keep singleton newest conversations (their
    /// newest entries reference nothing: olivier's 2026 OOO, devi's
    /// late-2025 OOO — both newer than the owner-sent replies that
    /// join their older exchanges). amelie's newest is her April note
    /// joined by the owner-sent reply E203 — two members. If corpus
    /// surgery or threading changes any of this, this test breaks
    /// deliberately — revisit the designated contact and the module
    /// docs together.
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
            "amelie.lavoie@northlightstudio.example",
        ]);
        for ((address, count), (_, member_count)) in [
            ("marc.tremblay@halcyoncafe.example", 4),
            // Chantal's newest conversation is her 2026 calendar invite
            // E188 joined by the owner-sent reply E202. The older planted
            // promise pair also stays split into singletons: it
            // imports reply-first (the corpus reply lands with
            // corpus.mbox, the owner-sent parent with sent.mbox), and
            // cross-import joins key on stored own message-ids, which
            // a reply imported before its parent never matches.
            ("chantal.dubois@fondationriviere.example", 2),
            ("amelie.lavoie@northlightstudio.example", 2),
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
            "olivier.girard@atelierpresse.example",
            "devi.rao@northlightstudio.example",
        ]);
        for (address, (_, member_count)) in [
            "olivier.girard@atelierpresse.example",
            "devi.rao@northlightstudio.example",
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
        // is the joined 2026 Halcyon terrace chain — E191 on
        // 2026-06-08 10:05 UTC, its In-Reply-To follow-up E192 on
        // 17:20 UTC, then the owner-sent replies E201 (2026-06-09
        // 09:15 UTC) and E205 (2026-08-18 14:20 UTC), oldest first.
        let marc = store
            .with_conn(|conn| {
                super::super::contact_conversation_facts(conn, "marc.tremblay@halcyoncafe.example")
            })
            .unwrap()
            .expect("marc probe");
        assert_eq!(marc.member_count, 4);
        assert_eq!(marc.members.len(), 4);
        assert_eq!(
            marc.members,
            vec![
                (1_780_913_100, Some("Échéance terrasse Halcyon".to_string())),
                (
                    1_780_939_200,
                    Some("Re: Échéance terrasse Halcyon".to_string())
                ),
                (
                    1_780_996_500,
                    Some("Re: Échéance terrasse Halcyon".to_string())
                ),
                (
                    1_787_062_800,
                    Some("Re: Échéance terrasse Halcyon".to_string())
                ),
            ]
        );

        std::fs::remove_dir_all(&scratch).unwrap();
    }
}
