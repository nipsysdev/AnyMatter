//! Shared helpers for the integration-test binaries. Every binary
//! includes the whole module, so each one legitimately uses only part
//! of it.
#![allow(dead_code)]

pub mod fake_swiftlm;

use anymatter_eval::lint;
use anymatter_eval::schema::{AliasKind, CalendarMethod, EmailClass, Language, OtpFormat, World};
use std::collections::HashMap;

/// Errors from the lint gate, rendered for assertion messages.
pub fn lint_errors(world: &World) -> Vec<String> {
    lint::run(world)
        .into_iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| format!("{}: {}", f.check, f.message))
        .collect()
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

    // Axis 8: every query declares its answer shape, richness set.
    assert!(
        !world.queries.is_empty() && world.queries.iter().all(|q| q.answer_shape.is_some()),
        "axis 8: all queries carry answer shapes"
    );
    assert!(
        world.queries.len() >= 10,
        "axis 8: richness set of 10 queries, found {}",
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
