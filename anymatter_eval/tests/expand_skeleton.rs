use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::{validate_roster, Roster};
use anymatter_eval::lint;
use anymatter_eval::schema::{AliasKind, CalendarMethod, EmailClass, Language, OtpFormat};

/// The contract test: the deterministic skeleton — no model calls —
/// must already be a lint-clean world. Placeholders satisfy every
/// length/format check by construction.
#[test]
fn skeleton_is_lint_clean_without_any_model_call() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| format!("{} {}: {}", f.severity.as_str(), f.check, f.message))
        .collect();
    assert!(
        errors.is_empty(),
        "skeleton must be lint-clean by construction:\n{}",
        errors.join("\n")
    );
    assert!(
        skeleton.world.emails.len() >= roster.target_emails as usize,
        "skeleton should meet the target email count: {} < {}",
        skeleton.world.emails.len(),
        roster.target_emails
    );
    assert!(
        !skeleton.slots.is_empty(),
        "skeleton should mint prose slots for the fill call"
    );
    let traps: Vec<_> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .collect();
    assert!(!traps.is_empty(), "traps survive by construction");
    for trap in traps {
        assert!(
            !trap.appears_in.is_empty(),
            "trap {} has designated emails by construction",
            trap.id
        );
    }
}

/// The collision pair shares one subject token: filling replaces both
/// pins with the identical string, so they cannot diverge.
#[test]
fn collision_pair_shares_one_subject_token() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let collisions: Vec<_> = skeleton
        .world
        .threads
        .iter()
        .filter(|t| t.kind == anymatter_eval::schema::ThreadKind::SubjectCollision)
        .collect();
    assert!(collisions.len() >= 2, "collision pair exists");
    let subjects: Vec<String> = collisions
        .iter()
        .filter_map(|t| t.subject_pinned.clone())
        .collect();
    let all_same = subjects.windows(2).all(|pair| pair[0] == pair[1]);
    assert!(
        all_same,
        "collision partners pin the identical subject: {subjects:?}"
    );
}

fn studio_roster() -> Roster {
    serde_json::from_str(include_str!("fixtures/studio-roster.json"))
        .expect("roster fixture parses")
}

/// Determinism contract: same roster + name must mint the byte-identical
/// world skeleton and slot list — every structural decision routes
/// through the name-derived seed, never ambient state.
#[test]
fn same_roster_and_name_mint_an_identical_skeleton() {
    let roster = studio_roster();
    let first = synthesize(&roster, "studio-test").expect("first synthesis");
    let second = synthesize(&roster, "studio-test").expect("second synthesis");
    let first_yaml = serde_yaml_ng::to_string(&first.world).expect("serialize");
    let second_yaml = serde_yaml_ng::to_string(&second.world).expect("serialize");
    assert_eq!(
        first_yaml, second_yaml,
        "same roster + name must give identical structure"
    );
    assert_eq!(first.slots, second.slots, "slot list is deterministic too");
}

/// The enrichment axes from the eval-design review must hold by
/// construction: positive mentions, matter crosslinks, spam tells,
/// cc reason addresses, content-bearing attachments, calendar methods,
/// otp shapes, French share, answer shapes, alias pins.
#[test]
fn skeleton_closes_every_enrichment_axis() {
    let roster = studio_roster();
    let skeleton = synthesize(&roster, "studio-test").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let emails = &world.emails;

    // Axis 1: positive entity mentions — recall side, not just traps.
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
    assert!(
        positive >= 25,
        "at least 25 emails carry non-trap mentions, found {positive}"
    );

    // Axis 2: at least two emails inform two matters.
    let mut matter_count: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for matter in &world.matters {
        for link in &matter.emails {
            *matter_count.entry(link.email.as_str()).or_default() += 1;
        }
    }
    let crosslinked = matter_count.values().filter(|count| **count >= 2).count();
    assert!(
        crosslinked >= 2,
        "at least 2 emails inform two matters, found {crosslinked}"
    );

    // Axis 3: the spam trio with flags, reply-to divergence, and the
    // suspicious invoice zip.
    let spam = emails.iter().filter(|e| e.flags.spam).count();
    assert!(spam >= 3, "at least 3 spam-flagged emails, found {spam}");
    assert!(
        emails.iter().any(|e| e.flags.spam
            && e.reply_to
                .as_ref()
                .is_some_and(|r| r.address != e.sender.address)
            && e.attachments.iter().any(|a| a.suspicious)),
        "the invoice-zip phish carries reply-to divergence and a suspicious archive"
    );

    // Axis 4: cc reason addresses and content-bearing attachments.
    let cc = emails.iter().filter(|e| !e.cc.is_empty()).count();
    assert!(cc >= 5, "at least 5 emails carry cc, found {cc}");
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Transactional
            && e.attachments.iter().any(|a| a.mime == "application/pdf")),
        "transactional receipts carry PDF attachments"
    );
    assert!(
        emails.iter().any(|e| e.class == EmailClass::Automated
            && e.attachments.iter().any(|a| a.mime == "message/rfc822")),
        "DSN bounces wrap the returned original"
    );

    // Axis 5: calendar methods on every invite, at least one cancel.
    let calendars = emails
        .iter()
        .filter(|e| e.class == EmailClass::Calendar)
        .count();
    assert!(calendars >= 5, "calendar floor holds, found {calendars}");
    assert!(
        emails
            .iter()
            .filter(|e| e.class == EmailClass::Calendar)
            .all(|e| e.method.is_some()),
        "every calendar email declares its method"
    );
    assert!(
        emails
            .iter()
            .any(|e| e.method == Some(CalendarMethod::Cancel)),
        "at least one cancelled invitation"
    );

    // Axis 6: otp shapes on every flagged email, both formats present.
    let otp_emails: Vec<_> = emails.iter().filter(|e| e.flags.is_otp).collect();
    assert!(
        !otp_emails.is_empty() && otp_emails.iter().all(|e| e.otp.is_some()),
        "every is_otp email declares its code shape"
    );
    assert!(
        otp_emails
            .iter()
            .any(|e| e.otp.as_ref().unwrap().format == OtpFormat::Digits6)
            && otp_emails
                .iter()
                .any(|e| e.otp.as_ref().unwrap().format == OtpFormat::Alnum8),
        "both OTP code formats appear"
    );

    // Axis 7: French share.
    let fr = emails.iter().filter(|e| e.language == Language::Fr).count();
    let share = fr as f64 / emails.len() as f64;
    assert!(
        share >= 0.08,
        "French share {share:.3} ({fr}/{}) must reach 8%",
        emails.len()
    );
    // Axis 8: every templated query declares its answer shape, the set
    // covers every lookup shape, and the French question is a fill slot.
    assert!(
        !world.queries.is_empty() && world.queries.iter().all(|q| q.answer_shape.is_some()),
        "all templated queries carry answer_shape maps"
    );
    assert!(
        world.queries.len() >= 10,
        "the richness set lands: {} queries",
        world.queries.len()
    );
    let lookup_kinds: Vec<String> = world
        .queries
        .iter()
        .map(|q| {
            q.lookup
                .steps
                .iter()
                .map(|step| format!("{step:?}"))
                .collect::<Vec<_>>()
                .join(",")
        })
        .collect();
    for wanted in ["FirstByDate", "SenderOf", "Count", "ValueAt", "Project"] {
        assert!(
            lookup_kinds.iter().any(|k| k.contains(wanted)),
            "query set covers {wanted}: {lookup_kinds:?}"
        );
    }
    assert!(
        skeleton.slots.iter().any(|(_, kind, _)| kind == "question"),
        "the French question's text is a fill slot"
    );
    assert!(
        world.queries.iter().any(|q| q.question.contains("{{k:")),
        "one query question is tokenized pre-fill"
    );

    // Axis 9: alias pins for the owner's canonical + initials forms and
    // at least two clients.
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
        "owner's canonical and initials forms are pinned"
    );
    let client_pins = world
        .cast
        .people
        .iter()
        .filter(|p| !p.trap && p.canonical.role.as_deref() == Some("client"))
        .filter(|p| p.aliases.iter().any(|a| !a.emails.is_empty()))
        .count();
    assert!(
        client_pins >= 2,
        "at least two clients have pinned surface forms, found {client_pins}"
    );

    // Axis 10: alias taxonomy — nickname, typo, and formal forms exist
    // and are pinned (the lint-clean run proves the pins hold verbatim).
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
        "the owner's nickname form is minted and pinned"
    );
    assert!(
        kinds_pinned(AliasKind::Typo) >= 1,
        "a client typo near-miss form is minted and pinned"
    );
    assert!(
        kinds_pinned(AliasKind::Formal) >= 1,
        "a professional's formal-title form is minted and pinned"
    );
}

/// Live-run shapes the cozy fixture lacks: a trap marked as a client (and
/// first in the list), and two unrelated people sharing initials. Traps
/// must never surface as correspondents, and Initials aliases only mint
/// when unique across the cast.
#[test]
fn edge_roster_traps_stay_out_of_mail_and_initials_stay_unique() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-edge.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-edge").expect("edge skeleton synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(errors.is_empty(), "edge skeleton is lint-clean: {errors:?}");

    let trap_ids: Vec<&str> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .map(|p| p.id.as_str())
        .collect();
    assert!(!trap_ids.is_empty(), "fixture carries traps");
    for email in &skeleton.world.emails {
        let participants: Vec<Option<&String>> = std::iter::once(&email.sender)
            .chain(email.to.iter())
            .map(|p| p.person.as_ref())
            .collect();
        for trap in &trap_ids {
            assert!(
                !participants.contains(&Some(&trap.to_string())),
                "trap {} participates in {}",
                trap,
                email.id
            );
        }
    }

    let initials: Vec<&str> = skeleton
        .world
        .cast
        .people
        .iter()
        .flat_map(|p| p.aliases.iter().map(|a| a.form.as_str()))
        .filter(|form| *form == "j. p.")
        .collect();
    assert!(
        initials.is_empty(),
        "colliding initials alias is not minted: {initials:?}"
    );

    // Collision partners share ONE display-name token pre-fill.
    let collision_names: Vec<String> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.collision_group.is_some())
        .filter_map(|p| {
            p.aliases
                .iter()
                .find(|a| a.kind == anymatter_eval::schema::AliasKind::DisplayName)
                .map(|a| a.form.clone())
        })
        .collect();
    assert_eq!(collision_names.len(), 2, "one collision pair");
    assert!(
        collision_names[0] == collision_names[1],
        "partners share the same name token: {collision_names:?}"
    );
}

/// The first live-run roster (three traps, six matters): its trap-host
/// newsletters used to land inside matters via the positional linkage,
/// tripping trap-matter at the final gate. Trap hosts must come from
/// newsletters no matter claims.
#[test]
fn live_roster_trap_hosts_never_inform_matters() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-live1.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-live1").expect("live roster skeleton synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(
        errors.is_empty(),
        "live roster skeleton is lint-clean: {errors:?}"
    );
    let matter_emails: Vec<String> = skeleton
        .world
        .matters
        .iter()
        .flat_map(|m| m.emails.iter().map(|me| me.email.clone()))
        .collect();
    for trap in skeleton.world.cast.people.iter().filter(|p| p.trap) {
        assert!(!trap.appears_in.is_empty(), "trap {} has hosts", trap.id);
        for host in &trap.appears_in {
            assert!(
                !matter_emails.contains(host),
                "trap host {host} informs a matter"
            );
        }
    }
    // Three traps on this roster: hosts must be distinct newsletters,
    // not all piled onto the same one.
    let hosts: Vec<String> = skeleton
        .world
        .cast
        .people
        .iter()
        .filter(|p| p.trap)
        .flat_map(|p| p.appears_in.clone())
        .collect();
    let unique: std::collections::HashSet<&String> = hosts.iter().collect();
    assert_eq!(
        hosts.len(),
        unique.len(),
        "trap hosts are distinct: {hosts:?}"
    );
}

/// A legal minimum roster (12 people, 5 orgs, target 40, solo studio)
/// must synthesize lint-clean — the census solver and every stress
/// block have to survive staff-less and thin shapes without panicking.
#[test]
fn thin_roster_synthesizes_lint_clean() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    let skeleton = synthesize(&roster, "thin-studio").expect("thin roster synthesizes");
    let findings = lint::run(&skeleton.world);
    let errors: Vec<String> = findings
        .iter()
        .filter(|f| f.severity == lint::Severity::Error)
        .map(|f| f.message.clone())
        .collect();
    assert!(errors.is_empty(), "thin roster is lint-clean: {errors:?}");
    assert!(
        skeleton.world.emails.len() >= 40,
        "thin roster still meets its own target"
    );
    // Solo studios fall back to the primary client for staff roles; the
    // fork must remain a real exchange with mirrored participants.
    for email in &skeleton.world.emails {
        if let (Some(sender), Some(to)) = (&email.sender.person, email.to[0].person.as_ref()) {
            assert_ne!(
                sender, to,
                "no self-addressed email: {} sends to itself",
                email.id
            );
        }
    }
}

/// Org service mail spreads across addresses: no single org address
/// carries more than the cap, keeping top-sender concentration flat by
/// construction.
#[test]
fn org_addresses_stay_under_the_spread_cap() {
    let roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-test").unwrap();
    let mut per_address: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for email in &skeleton.world.emails {
        let automated = matches!(
            email.class,
            anymatter_eval::schema::EmailClass::Newsletter
                | anymatter_eval::schema::EmailClass::Transactional
                | anymatter_eval::schema::EmailClass::Notification
                | anymatter_eval::schema::EmailClass::Automated
        );
        if automated {
            *per_address
                .entry(email.sender.address.as_str())
                .or_default() += 1;
        }
    }
    let worst = per_address.values().copied().max().unwrap_or(0);
    assert!(
        worst <= 4,
        "org address carries {worst} service emails (cap 4): {per_address:?}"
    );
}

/// The solver's infeasible fallback must never panic and still produce
/// a world with internally consistent counts (target at the cap).
#[test]
fn oversized_target_falls_back_without_panicking() {
    let roster: Roster =
        serde_json::from_str(include_str!("fixtures/studio-roster-thin.json")).unwrap();
    let mut roster = roster;
    roster.target_emails = 500;
    let skeleton = synthesize(&roster, "oversized").expect("oversized target synthesizes");
    let materialized = skeleton.world.emails.len();
    let filler = 20 + 2 * 10; // fallback once + 20 duals
    assert!(
        materialized >= 40,
        "fallback still builds a corpus: {materialized}"
    );
    assert_eq!(
        materialized,
        skeleton
            .world
            .threads
            .iter()
            .map(|t| t.emails.len())
            .sum::<usize>(),
        "fallback counts add up"
    );
    let _ = filler;
}

/// A hostile roster — an out-of-window event month ("9999-12") inside
/// an unsorted event list — must fail synthesis with a clean error
/// naming the month, never panic on date-range-edge arithmetic.
#[test]
fn hostile_roster_month_fails_cleanly_never_panics() {
    let roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster-hostile.json"))
        .expect("hostile roster fixture parses");
    let err = match synthesize(&roster, "hostile-studio") {
        Ok(_) => panic!("out-of-window month must be rejected"),
        Err(detail) => detail,
    };
    assert!(
        err.contains("9999-12") && err.contains("2000-01"),
        "error names the month and the window: {err}"
    );
    let roster_errors = validate_roster(&roster);
    assert!(
        roster_errors
            .iter()
            .any(|e| e.contains("9999-12") && e.contains("2000-01")),
        "roster validation flags the month for the retry round: {roster_errors:?}"
    );
}

/// The span comes from the calendar extremes of the event months, not
/// the roster's list order: reversing the events must leave every
/// minted email date identical.
#[test]
fn span_depends_on_month_extremes_not_list_order() {
    let roster = studio_roster();
    let mut reversed = roster.clone();
    reversed.events.reverse();
    let natural = synthesize(&roster, "studio-test").expect("natural order synthesizes");
    let shuffled = synthesize(&reversed, "studio-test").expect("reversed order synthesizes");
    let dates = |s: &anymatter_eval::expand::Skeleton| {
        let mut all: Vec<String> = s.world.emails.iter().map(|e| e.date.to_rfc3339()).collect();
        all.sort();
        all
    };
    assert_eq!(
        dates(&natural),
        dates(&shuffled),
        "event list order must not shift the span or any minted date"
    );
}

/// The trap query carries the refusal marker: the lookup names the trap,
/// and the marker tells the scorer that extracting it is the false
/// positive — refusal is the gold answer.
#[test]
fn trap_query_is_marked_expected_refusal() {
    let roster: Roster = serde_json::from_str(include_str!("fixtures/studio-roster.json")).unwrap();
    let skeleton = synthesize(&roster, "studio-test").unwrap();
    let refusal: Vec<&anymatter_eval::schema::Query> = skeleton
        .world
        .queries
        .iter()
        .filter(|q| q.expected_refusal)
        .collect();
    assert_eq!(refusal.len(), 1, "exactly the trap query is marked");
    let names: Vec<String> = refusal[0]
        .lookup
        .steps
        .iter()
        .filter_map(|s| match s {
            anymatter_eval::schema::LookupStep::ResolveAlias { form } => Some(form.clone()),
            _ => None,
        })
        .collect();
    assert!(!names.is_empty(), "the refusal query resolves an alias");
}
