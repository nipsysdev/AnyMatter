use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use anymatter_eval::lint;
use anymatter_eval::schema::{CalendarMethod, EmailClass, Language, OtpFormat};
use std::collections::HashMap;

fn northlight_roster() -> Roster {
    serde_json::from_str(include_str!("../scenarios/northlight-machine/roster.json"))
        .expect("northlight-machine roster parses")
}

/// Zero-API preview of the live regeneration: the deterministic skeleton
/// minted from the scenario's own roster must already be lint-clean and
/// close every enrichment axis, so the live fill call only has to write
/// prose. If this fails, the regen fails — fix the generator, not the
/// world.
#[test]
fn northlight_roster_skeleton_closes_every_axis_and_lints_clean() {
    let roster = northlight_roster();
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(
        errors.is_empty(),
        "northlight skeleton is lint-clean: {errors:?}"
    );
    let warnings = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .count();
    assert!(
        warnings <= 5,
        "skeleton warnings stay a handful by construction: {warnings}"
    );

    let world = &skeleton.world;
    let emails = &world.emails;
    let trap_ids: std::collections::HashSet<&str> = world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();

    let positive = emails
        .iter()
        .filter(|e| e.mentions.iter().any(|m| !trap_ids.contains(m.as_str())))
        .count();
    assert!(positive >= 25, "axis 1 mentions: {positive}");

    let mut matter_count: HashMap<&str, usize> = HashMap::new();
    for matter in &world.matters {
        for link in &matter.emails {
            *matter_count.entry(link.email.as_str()).or_default() += 1;
        }
    }
    let crosslinked = matter_count.values().filter(|count| **count >= 2).count();
    assert!(crosslinked >= 2, "axis 2 crosslinks: {crosslinked}");

    let spam = emails.iter().filter(|e| e.flags.spam).count();
    assert!(spam >= 3, "axis 3 spam: {spam}");
    assert!(
        emails.iter().any(|e| e.flags.spam
            && e.reply_to
                .as_ref()
                .is_some_and(|r| r.address != e.sender.address)
            && e.attachments.iter().any(|a| a.suspicious)),
        "axis 3 phish tells: reply-to divergence + suspicious zip"
    );

    let cc = emails.iter().filter(|e| !e.cc.is_empty()).count();
    assert!(cc >= 5, "axis 4 cc: {cc}");
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Transactional
            && e.attachments.iter().any(|a| a.mime == "application/pdf")),
        "axis 4 receipt attachments"
    );
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Automated
            && e.attachments.iter().any(|a| a.mime == "message/rfc822")),
        "axis 4 DSN attachments"
    );

    assert!(
        emails
            .iter()
            .filter(|e| e.class == EmailClass::Calendar)
            .all(|e| e.method.is_some()),
        "axis 5 methods on all calendar mail"
    );
    assert!(
        emails
            .iter()
            .any(|e| e.method == Some(CalendarMethod::Cancel)),
        "axis 5 at least one cancel"
    );

    let otp_emails: Vec<_> = emails.iter().filter(|e| e.flags.is_otp).collect();
    assert!(
        !otp_emails.is_empty() && otp_emails.iter().all(|e| e.otp.is_some()),
        "axis 6 shapes on all OTP mail"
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
        "axis 6 both OTP formats"
    );

    let fr = emails.iter().filter(|e| e.language == Language::Fr).count();
    let share = fr as f64 / emails.len() as f64;
    assert!(
        share >= 0.08,
        "axis 7 French share: {share:.3} ({fr}/{})",
        emails.len()
    );
    assert!(
        !world.queries.is_empty() && world.queries.iter().all(|q| q.answer_shape.is_some()),
        "axis 8 answer shapes on all queries"
    );
    assert!(
        world.queries.len() >= 10,
        "axis 8 richness set: {} queries",
        world.queries.len()
    );
    assert!(
        skeleton.slots.iter().any(|(_, kind, _)| kind == "question"),
        "axis 8 French question is a fill slot"
    );
    let kinds_pinned = |kind: anymatter_eval::schema::AliasKind| {
        world
            .cast
            .people
            .iter()
            .flat_map(|p| p.aliases.iter())
            .filter(|a| a.kind == kind && !a.emails.is_empty())
            .count()
    };
    assert!(kinds_pinned(anymatter_eval::schema::AliasKind::Nickname) >= 1);
    assert!(kinds_pinned(anymatter_eval::schema::AliasKind::Typo) >= 1);
    assert!(kinds_pinned(anymatter_eval::schema::AliasKind::Formal) >= 1);

    let owner_mails = world
        .cast
        .people
        .iter()
        .find(|p| p.canonical.role.as_deref() == Some("studio"))
        .expect("owner in cast");
    let pinned = |kind: anymatter_eval::schema::AliasKind| {
        owner_mails
            .aliases
            .iter()
            .any(|a| a.kind == kind && !a.emails.is_empty())
    };
    assert!(
        pinned(anymatter_eval::schema::AliasKind::DisplayName)
            && pinned(anymatter_eval::schema::AliasKind::Initials),
        "axis 9 owner canonical + initials pinned"
    );
    let client_pins = world
        .cast
        .people
        .iter()
        .filter(|p| !p.trap && p.canonical.role.as_deref() == Some("client"))
        .filter(|p| p.aliases.iter().any(|a| !a.emails.is_empty()))
        .count();
    assert!(client_pins >= 2, "axis 9 client pins: {client_pins}");
}
