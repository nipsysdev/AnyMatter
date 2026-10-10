//! Shared helpers for the integration-test binaries. Every binary
//! includes the whole module, so each one legitimately uses only part
//! of it.
#![allow(dead_code)]

pub mod fake_swiftlm;

use anymatter_eval::lint;
use anymatter_eval::schema::{AliasKind, CalendarMethod, EmailClass, Language, OtpFormat, World};
use std::collections::HashMap;

/// Coarse Message-ID fingerprint classes mirroring the minting pools:
/// apple UUID, provider webmail token, exchange hex, ESP transport
/// id, Mailman sequence, and the generic transport fallback.
pub fn mid_shape(id_left: &str) -> &'static str {
    let bare = id_left.trim_start_matches('<');
    if bare.contains('-')
        && bare.len() == 36
        && bare.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    {
        "uuid"
    } else if bare.starts_with("CA") {
        "webmail"
    } else if bare.chars().all(|c| c.is_ascii_hexdigit()) {
        "hex"
    } else if bare.contains('.')
        && bare.split('.').count() == 2
        && bare.ends_with(|c: char| c.is_ascii_digit())
    {
        "esp"
    } else if bare.split('.').count() == 3 {
        "list-seq"
    } else {
        "transport"
    }
}

/// Every value of one header in the raw header block, RFC 5322
/// continuation lines unfolded with single spaces.
pub fn unfolded_headers(bytes: &[u8], name: &str) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let header_block = text.split("\n\n").next().unwrap_or_default();
    let prefix = format!("{name}:");
    let mut values = Vec::new();
    let mut current: Option<String> = None;
    for line in header_block.split('\n') {
        if let Some(rest) = line.strip_prefix(&prefix) {
            if let Some(value) = current.take() {
                values.push(value);
            }
            current = Some(rest.trim_start().to_string());
        } else if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(value) = current.as_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
        } else if let Some(value) = current.take() {
            values.push(value);
        }
    }
    if let Some(value) = current.take() {
        values.push(value);
    }
    values
}

/// Errors from the lint gate, rendered for assertion messages.
pub fn lint_errors(world: &World) -> Vec<String> {
    lint::run(world)
        .into_iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| format!("{}: {}", f.check, f.message))
        .collect()
}

/// True when every lint error is the richness layer's frozen-space
/// divergence: the gold linkage and the authored queries carry
/// FROZEN-corpus ids, and in synthesis space the same ids are
/// fill-space entities (the transplant renumbered the planted
/// families). The allowed shapes are the reference misses (query-ref)
/// and the trap alias not yet named in fill space (query-refusal on
/// Q32); the only matter-thread miss is M02's authored promise thread,
/// whose members live frozen-side (M01's rebrand threads all exist in
/// synthesis space, so it lints clean). The frozen world is the clean
/// copy and pins the real gate.
pub fn frozen_space_divergence_only(errors: &[String]) -> bool {
    errors.iter().all(|error| {
        error.starts_with("query-ref: ")
            || error.starts_with("query-refusal: Q32 ")
            || error.starts_with("matter-thread: M02 lists thread T152 ")
    })
}

/// The enrichment-axes contract every world must hold by construction:
/// positive mentions, matter crosslinks, spam tells, cc reason
/// addresses, content-bearing attachments, calendar methods, otp
/// shapes, French share, answer shapes, core alias pins, and the
/// nickname/typo/formal taxonomy. Shared by the skeleton test (studio
/// roster), the northlight preview, and the frozen-world ratchet so
/// the three cannot drift apart.
pub fn assert_enrichment_axes(world: &World) {
    let emails = &world.emails;
    let trap_ids: std::collections::HashSet<&str> = world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();

    // Axis 1: positive entity mentions — recall side, not just traps.
    let positive = emails
        .iter()
        .filter(|e| e.mentions.iter().any(|m| !trap_ids.contains(m.as_str())))
        .count();
    assert!(positive >= 25, "axis 1: {positive} < 25 non-trap mentions");

    // Axis 2: at least one email informs two matters — the
    // many-to-many shape stays exercised. The gold's dual-member
    // email is E004 (M01+M06); author-note-only ties do not earn
    // membership (E033 is tags-only), so one crosslink is the full
    // population.
    let mut matter_count: HashMap<&str, usize> = HashMap::new();
    for matter in &world.matters {
        for link in &matter.emails {
            *matter_count.entry(link.email.as_str()).or_default() += 1;
        }
    }
    let crosslinked = matter_count.values().filter(|count| **count >= 2).count();
    assert!(crosslinked >= 1, "axis 2: {crosslinked} < 1 crosslinks");

    // Axis 3: the spam trio with the phishing tells.
    let spam = emails.iter().filter(|e| e.flags.spam).count();
    assert!(spam >= 3, "axis 3: {spam} < 3 spam-flagged emails");
    assert!(
        emails.iter().any(|e| e.flags.spam
            && e.reply_to
                .as_ref()
                .is_some_and(|r| r.address != e.sender.address)
            && e.attachments.iter().any(|a| a.suspicious)),
        "axis 3: the invoice-zip phish carries reply-to divergence + suspicious archive"
    );

    // Axis 4: cc reason addresses and content-bearing attachments.
    let cc = emails.iter().filter(|e| !e.cc.is_empty()).count();
    assert!(cc >= 5, "axis 4: {cc} < 5 cc-carrying emails");
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Transactional
            && e.attachments.iter().any(|a| a.mime == "application/pdf")),
        "axis 4: PDF receipts on transactional mail"
    );
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Automated
            && e.attachments.iter().any(|a| a.mime == "message/rfc822")),
        "axis 4: DSN bounces wrap the returned original"
    );

    // Axis 5: calendar methods on every invite, at least one cancel.
    let calendars = emails
        .iter()
        .filter(|e| e.class == EmailClass::Calendar)
        .count();
    assert!(calendars >= 5, "axis 5: {calendars} < 5 calendar emails");
    assert!(
        emails
            .iter()
            .filter(|e| e.class == EmailClass::Calendar)
            .all(|e| e.method.is_some()),
        "axis 5: methods on all calendar mail"
    );
    assert!(
        emails
            .iter()
            .any(|e| e.method == Some(CalendarMethod::Cancel)),
        "axis 5: a cancelled invitation"
    );

    // Axis 6: otp shapes everywhere the flag is set, both formats.
    let otp_emails: Vec<_> = emails.iter().filter(|e| e.flags.is_otp).collect();
    assert!(!otp_emails.is_empty(), "axis 6: otp mail exists");
    assert!(
        otp_emails.iter().all(|e| e.otp.is_some()),
        "axis 6: shapes on all otp mail"
    );
    assert!(
        otp_emails
            .iter()
            .filter_map(|e| e.otp.as_ref())
            .any(|o| o.format == OtpFormat::Digits6)
            && otp_emails
                .iter()
                .filter_map(|e| e.otp.as_ref())
                .any(|o| o.format == OtpFormat::Alnum8),
        "axis 6: both otp formats"
    );

    // Axis 7: French share.
    let fr = emails.iter().filter(|e| e.language == Language::Fr).count();
    let share = fr as f64 / emails.len() as f64;
    assert!(
        share >= 0.08,
        "axis 7: French share {share:.3} ({fr}/{}) below 8%",
        emails.len()
    );

    // Axis 8: every query either declares its answer shape or ends in
    // a list-yielding step (lists carry their items' conventional keys
    // and declare no shape); the set size is a per-scenario pin (the
    // frozen world pins 35).
    let terminal_is_list = |query: &anymatter_eval::schema::Query| {
        use anymatter_eval::schema::LookupStep::*;
        matches!(
            query.lookup.steps.last(),
            Some(
                EmailsOfMatter { .. }
                    | EmailsOfPerson { .. }
                    | PeopleOfMatter { .. }
                    | ThreadsOfMatter { .. }
                    | ValueChanged { .. }
                    | BeforeDate { .. }
                    | AfterDate { .. }
                    | QuietSince { .. }
                    | MentionsIn { .. }
            )
        )
    };
    assert!(
        !world.queries.is_empty()
            && world
                .queries
                .iter()
                .all(|q| q.answer_shape.is_some() || terminal_is_list(q)),
        "axis 8: all queries carry answer shapes (or end in a list step)"
    );
    // The absolute floor: the ten base openers every world mints.
    // The templated families above it are guarded — a thin roster
    // simply skips the families whose structure it lacks (the
    // degradation law on templated_queries), so only the base set is
    // guaranteed here; rich rosters must clear 25 core+drawer rows
    // (asserted on the studio fixture and the northlight preview).
    assert!(
        world.queries.len() >= 10,
        "axis 8: base query set of 10, found {}",
        world.queries.len()
    );

    // Axis 9: alias pins for the owner's two forms and the client core.
    let owner = world
        .cast
        .people
        .iter()
        .find(|p| p.canonical.role.as_deref() == Some("studio"))
        .expect("owner in cast");
    let pinned = |kind: AliasKind| {
        owner
            .aliases
            .iter()
            .any(|a| a.kind == kind && !a.emails.is_empty())
    };
    assert!(
        pinned(AliasKind::DisplayName) && pinned(AliasKind::Initials),
        "axis 9: owner canonical + initials pinned"
    );
    let client_pins = world
        .cast
        .people
        .iter()
        .filter(|p| !p.trap && p.canonical.role.as_deref() == Some("client"))
        .filter(|p| p.aliases.iter().any(|a| !a.emails.is_empty()))
        .count();
    assert!(client_pins >= 2, "axis 9: {client_pins} clients pinned < 2");

    // Axis 10: nickname, typo, and formal forms minted AND pinned (the
    // lint-clean run proves the pins hold verbatim).
    let kinds_pinned = |kind: AliasKind| {
        world
            .cast
            .people
            .iter()
            .flat_map(|p| p.aliases.iter())
            .filter(|a| a.kind == kind && !a.emails.is_empty())
            .count()
    };
    assert!(
        kinds_pinned(AliasKind::Nickname) >= 1,
        "axis 10: owner nickname pinned"
    );
    assert!(
        kinds_pinned(AliasKind::Typo) >= 1,
        "axis 10: client typo near-miss pinned"
    );
    assert!(
        kinds_pinned(AliasKind::Formal) >= 1,
        "axis 10: professional formal-title pinned"
    );
}

/// The corpus-v2 story plantings (spec #112 §5): the #18 shapes, #131's
/// gesture gold and yearly-series pair, and #119's Wise event mail.
/// Shared by the northlight skeleton tests only — the FROZEN world
/// predates the plantings, so the frozen ratchet must not call this
/// until the combined v2 re-freeze lands.
pub fn assert_planting_axes(world: &World, slots: &[(String, String, String)]) {
    use chrono::Datelike;

    let note_context = |email: &anymatter_eval::schema::Email| -> String {
        email
            .notes
            .as_deref()
            .and_then(|token| {
                token
                    .strip_prefix("{{k:")
                    .and_then(|rest| rest.strip_suffix("}}"))
            })
            .and_then(|key| {
                slots
                    .iter()
                    .find(|(slot_key, _, _)| slot_key == key)
                    .map(|(_, _, context)| context.as_str())
            })
            .unwrap_or_default()
            .to_lowercase()
    };
    let email_of = |id: &str| world.emails.iter().find(|e| e.id == id);
    let matter_of = |id: &str| world.matters.iter().find(|m| m.id == id);
    let thread_of_email =
        |email: &anymatter_eval::schema::Email| world.threads.iter().find(|t| t.id == email.thread);

    assert_eq!(
        world.matters.len(),
        62,
        "the yearly-series occurrence joins as matter 62"
    );
    let occurrence = matter_of("M04").expect("the yearly-series occurrence matter exists");
    assert_eq!(
        occurrence.name, "Studio visit (16 September 2026)",
        "the occurrence shares the recurring series' name stem"
    );

    // #18 shape: relation-bearing machine mail inside a matter. M01
    // carries the signage vendor's Transactional confirmation, and its
    // note names the work — the tie is visible in the writing. The
    // gold linkage grows it again with the signage status stream.
    let m01 = matter_of("M01").expect("M01 exists");
    assert_eq!(
        m01.emails.len(),
        19,
        "Q03's gold: M01 grows by the plantings and the signage status stream"
    );
    assert!(matches!(
        m01.evidence_profile,
        Some(anymatter_eval::schema::EvidenceProfile::FullyEvidenced)
    ));
    assert!(
        m01.emails
            .iter()
            .all(|link| { email_of(&link.email).is_some_and(|e| e.evidence.is_some()) }),
        "strict-count M01 keeps every member evidenced"
    );
    let signage = m01
        .emails
        .iter()
        .map(|link| email_of(&link.email).expect("M01 member resolves"))
        .find(|e| {
            e.class == EmailClass::Transactional
                && e.evidence == Some(anymatter_eval::schema::Evidence::Name)
                && note_context(e).contains("halcyon rebrand")
        })
        .expect("M01 carries a relation-bearing Transactional member (the signage confirmation)");

    // #18 shape: subject-anchored human one-offs — the pinned subject
    // IS the matter's name.
    let pinned_oneoffs = world
        .matters
        .iter()
        .filter(|m| m.emails.len() == 1)
        .filter(|m| {
            let email = email_of(&m.emails[0].email).expect("one-off member resolves");
            thread_of_email(email)
                .and_then(|t| t.subject_pinned.as_deref())
                .is_some_and(|pinned| pinned.eq_ignore_ascii_case(&m.name))
        })
        .count();
    assert!(
        pinned_oneoffs >= 2,
        "{pinned_oneoffs} one-off matters titled by their matter name, need >= 2"
    );

    // #132's re-file seed: a later email reveals the thin-subject
    // email's relation in the writing; the thin subject itself stays
    // thin (a fill slot, never re-titled).
    let reveal = world
        .emails
        .iter()
        .filter(|e| {
            let ctx = note_context(e);
            ctx.contains("thursday planning meeting") && ctx.contains("halcyon rebrand")
        })
        .count();
    assert_eq!(
        reveal, 1,
        "exactly one reveal email names the Thursday meeting's work"
    );
    let thin = email_of("E010").expect("the thin-subject email exists");
    let thin_thread = thread_of_email(thin).expect("the thin thread exists");
    assert_eq!(
        thin_thread.emails.len(),
        1,
        "the collision pair member stays a singleton — the reveal opens its own thread"
    );
    assert!(
        thin_thread
            .subject_pinned
            .as_deref()
            .is_some_and(|pinned| pinned.starts_with("{{k:")),
        "the thin subject stays the collision pair's shared fill slot"
    );
    assert!(
        m01.emails.iter().any(|link| {
            email_of(&link.email).is_some_and(|e| {
                let ctx = note_context(e);
                ctx.contains("thursday planning meeting") && ctx.contains("halcyon rebrand")
            })
        }),
        "the reveal email files under M01 (the underlying project matter)"
    );

    // #131 gesture gold: pure-gesture replies, chain-evidenced, inside
    // matter threads; at most one is French.
    let gestures: Vec<&anymatter_eval::schema::Email> = world
        .emails
        .iter()
        .filter(|e| {
            e.evidence == Some(anymatter_eval::schema::Evidence::Chain)
                && e.style_slot.length_words.1 <= 20
                && thread_of_email(e).is_some_and(|t| t.emails.len() >= 2)
                && world
                    .matters
                    .iter()
                    .any(|m| m.emails.iter().any(|link| link.email == e.id))
        })
        .collect();
    assert!(
        gestures.len() >= 3,
        "{} gesture members, need >= 3",
        gestures.len()
    );
    let fr_gestures = gestures
        .iter()
        .filter(|e| e.language == anymatter_eval::schema::Language::Fr)
        .count();
    assert!(
        fr_gestures <= 1,
        "{fr_gestures} French gestures, at most one"
    );
    assert!(
        gestures.iter().all(|e| {
            let ctx = note_context(e);
            ctx.contains("no new substance") || ctx.contains("aucun contenu nouveau")
        }),
        "every gesture's note holds the pure-gesture law (no substance, question, or task)"
    );

    // E036's body evidence: the kickoff-confirmation receipt names the
    // Kestrel work it pays for.
    let e036 = email_of("E036").expect("E036 exists");
    assert_eq!(e036.class, EmailClass::Transactional);
    assert_eq!(e036.evidence, Some(anymatter_eval::schema::Evidence::Name));
    assert!(note_context(e036).contains("kestrel brand refresh"));

    // #131 yearly-series pair: same year-stripped stem, ~1-year
    // representative-date gap across distinct calendar years — the
    // occasion detector's strict evidence.
    let stem = |name: &str| -> String {
        // Same semantics as the occasion detector: years strip as
        // standalone alphanumeric runs, so "(2025)" yields "2025" and
        // goes, while "AR2025" stays.
        name.chars()
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect::<String>()
            .to_lowercase()
            .split_whitespace()
            .filter(|word| {
                !(word.len() == 4
                    && word.chars().all(|c| c.is_ascii_digit())
                    && (word.starts_with("19") || word.starts_with("20")))
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut series: Vec<(&str, String, chrono::NaiveDate, i32)> = Vec::new();
    for matter in &world.matters {
        let representative = matter
            .emails
            .iter()
            .filter_map(|link| email_of(&link.email).map(|e| e.date.date_naive()))
            .max();
        if let Some(date) = representative {
            series.push((&matter.id, stem(&matter.name), date, date.year()));
        }
    }
    let mut paired = false;
    for a in 0..series.len() {
        for b in a + 1..series.len() {
            if series[a].1 == series[b].1 {
                let gap = (series[b].2 - series[a].2).num_days().abs();
                if (300..=430).contains(&gap) && series[a].3 != series[b].3 {
                    paired = true;
                }
            }
        }
    }
    assert!(
        paired,
        "a yearly-series matter pair satisfies the occasion detector's strict evidence"
    );

    // #119 corpus side: Wise money-in/out event mail — digit-grounded,
    // relation-less, tags-only by the rulebook.
    let wise: Vec<&anymatter_eval::schema::Email> = world
        .emails
        .iter()
        .filter(|e| e.sender.address.ends_with("@wise.example"))
        .collect();
    assert!(wise.len() >= 2, "the Wise pair mints");
    assert!(wise.iter().all(|e| e.class == EmailClass::Transactional));
    assert!(
        wise.iter().all(|e| {
            !world
                .matters
                .iter()
                .any(|m| m.emails.iter().any(|link| link.email == e.id))
        }),
        "Wise event mail joins no matter (tags-only)"
    );
    let wise_notes: Vec<String> = wise.iter().map(|e| note_context(e)).collect();
    assert!(
        wise_notes
            .iter()
            .any(|n| n.contains("money-sent") && n.contains("1,250.00 cad")),
        "the Tremblay notification pins counterparty digits verbatim"
    );
    assert!(
        wise_notes
            .iter()
            .any(|n| n.contains("money-sent") && n.contains("1,450.00 eur")),
        "the Girard notification pins counterparty digits verbatim"
    );

    // Strict-count M02 (Q07's matter) stays fully evidenced. The gold
    // linkage adds the promise exchange's thread.
    let m02 = matter_of("M02").expect("M02 exists");
    assert_eq!(
        m02.threads.len(),
        6,
        "Q07's gold: the gesture joins an existing M02 thread, the promise exchange links in"
    );
    assert!(matches!(
        m02.evidence_profile,
        Some(anymatter_eval::schema::EvidenceProfile::FullyEvidenced)
    ));
    assert!(
        m02.emails
            .iter()
            .all(|link| { email_of(&link.email).is_some_and(|e| e.evidence.is_some()) }),
        "strict-count M02 keeps every member evidenced"
    );
    assert!(
        signage
            .sender
            .address
            .ends_with("@enseigneslumiere.example"),
        "the relation-bearing machine mail comes from the signage vendor org"
    );
}
