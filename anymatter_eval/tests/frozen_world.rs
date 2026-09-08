use anymatter_eval::census;
use anymatter_eval::lint;
use anymatter_eval::parse_world;
use anymatter_eval::schema::{CalendarMethod, EmailClass, Language, OtpFormat};
use std::collections::HashMap;

/// The frozen machine world must hold every enrichment axis the
/// eval-design review demanded (story #83), the lint gate, and the full
/// census. This is the ratchet: regeneration may move the numbers up,
/// never below these floors.
#[test]
fn frozen_northlight_machine_world_meets_every_acceptance_number() {
    let world =
        parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).expect("parses");

    // Gate: lint-clean with at most a handful of warnings by design.
    let findings = lint::run(&world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(errors.is_empty(), "frozen world lints clean: {errors:?}");
    let warnings = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .count();
    assert!(warnings <= 5, "warnings stay a handful: {warnings}");

    // Census: every calibration verdict passes (empty plan — the world
    // is frozen, nothing left to author).
    let projected = census::Census::of(&world, &[]);
    let verdicts = census::verdicts(&world, &projected);
    assert_eq!(verdicts.len(), 10, "the ten calibration verdicts");
    for verdict in &verdicts {
        assert!(
            verdict.pass,
            "census verdict {} fails: {}",
            verdict.name, verdict.detail
        );
    }

    let emails = &world.emails;
    let people: HashMap<&str, &anymatter_eval::schema::Person> = world
        .cast
        .people
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    let trap_ids: std::collections::HashSet<&str> = people
        .values()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();

    // Axis 1: positive entity mentions (recall ground truth).
    let positive = emails
        .iter()
        .filter(|e| e.mentions.iter().any(|m| !trap_ids.contains(m.as_str())))
        .count();
    assert!(positive >= 25, "axis 1: {positive} < 25");

    // Axis 2: multi-matter emails.
    let mut matter_count: HashMap<&str, usize> = HashMap::new();
    for matter in &world.matters {
        for link in &matter.emails {
            *matter_count.entry(link.email.as_str()).or_default() += 1;
        }
    }
    let crosslinked = matter_count.values().filter(|count| **count >= 2).count();
    assert!(crosslinked >= 2, "axis 2: {crosslinked} < 2");

    // Axis 3: spam trio with the phishing tells.
    assert!(
        emails.iter().filter(|e| e.flags.spam).count() >= 3,
        "axis 3: spam trio"
    );
    assert!(
        emails.iter().any(|e| e.flags.spam
            && e.reply_to
                .as_ref()
                .is_some_and(|r| r.address != e.sender.address)
            && e.attachments.iter().any(|a| a.suspicious)),
        "axis 3: the invoice-zip phish carries reply-to divergence + suspicious archive"
    );

    // Axis 4: cc reason addresses and content-bearing attachments.
    assert!(
        emails.iter().filter(|e| !e.cc.is_empty()).count() >= 5,
        "axis 4: cc floor"
    );
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Transactional
            && e.attachments.iter().any(|a| a.mime == "application/pdf")),
        "axis 4: PDF receipts"
    );
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Automated
            && e.attachments.iter().any(|a| a.mime == "message/rfc822")),
        "axis 4: DSN-wrapped originals"
    );

    // Axis 5: calendar methods, at least one cancel.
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
    // Axis 8: answer shapes on every query, the richness set, and the
    // French question filled to its pinned pattern.
    assert!(
        !world.queries.is_empty() && world.queries.iter().all(|q| q.answer_shape.is_some()),
        "axis 8: all queries carry answer shapes"
    );
    assert!(
        world.queries.len() >= 10,
        "axis 8: richness set of 10 queries, found {}",
        world.queries.len()
    );
    assert!(
        world
            .queries
            .iter()
            .any(|q| q.question.to_lowercase().starts_with("qui est ")),
        "axis 8: the French question survived the fill verbatim"
    );

    // Axis 10: alias taxonomy — nickname, typo, and formal forms are
    // minted AND pinned (lint-clean proves the pins hold verbatim).
    let kinds_pinned = |kind: anymatter_eval::schema::AliasKind| {
        world
            .cast
            .people
            .iter()
            .flat_map(|p| p.aliases.iter())
            .filter(|a| a.kind == kind && !a.emails.is_empty())
            .count()
    };
    assert!(
        kinds_pinned(anymatter_eval::schema::AliasKind::Nickname) >= 1,
        "axis 10: owner nickname pinned"
    );
    assert!(
        kinds_pinned(anymatter_eval::schema::AliasKind::Typo) >= 1,
        "axis 10: client typo near-miss pinned"
    );
    assert!(
        kinds_pinned(anymatter_eval::schema::AliasKind::Formal) >= 1,
        "axis 10: professional formal-title pinned"
    );

    // Axis 9: alias pins for the owner's two forms and the client core.
    let owner = world
        .cast
        .people
        .iter()
        .find(|p| p.canonical.role.as_deref() == Some("studio"))
        .expect("owner in cast");
    let pinned = |kind: anymatter_eval::schema::AliasKind| {
        owner
            .aliases
            .iter()
            .any(|a| a.kind == kind && !a.emails.is_empty())
    };
    assert!(
        pinned(anymatter_eval::schema::AliasKind::DisplayName)
            && pinned(anymatter_eval::schema::AliasKind::Initials),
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
}
