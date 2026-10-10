mod common;

use anymatter_eval::expand::skeleton::synthesize;
use anymatter_eval::expand::Roster;
use anymatter_eval::lint;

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
    let errors = common::lint_errors(&skeleton.world);
    assert!(
        common::frozen_space_divergence_only(&errors),
        "northlight skeleton lints clean beyond the richness layer's frozen-space divergence: \
         {errors:?}"
    );
    let warnings = lint::run(&skeleton.world)
        .into_iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .count();
    assert!(
        warnings <= 5,
        "skeleton warnings stay a handful by construction: {warnings}"
    );

    common::assert_enrichment_axes(&skeleton.world);
    common::assert_planting_axes(&skeleton.world, &skeleton.slots);
    assert!(
        skeleton.slots.iter().any(|(_, kind, _)| kind == "question"),
        "the French question's text is a fill slot"
    );
    // Rich-roster floor: the templated families fire on this roster
    // and the authored set rides on top (its frozen-id misses are the
    // divergence set above).
    assert!(
        skeleton.world.queries.len() >= 25,
        "rich roster clears the 25-query floor, found {}",
        skeleton.world.queries.len()
    );

    // Census: every calibration verdict passes on the planted
    // skeleton, exactly as the frozen ratchet demands post re-freeze.
    let projected = anymatter_eval::census::Census::of(&skeleton.world, &[]);
    for verdict in anymatter_eval::census::verdicts(&skeleton.world, &projected) {
        assert!(
            verdict.pass,
            "census verdict {} fails: {}",
            verdict.name, verdict.detail
        );
    }
}

/// Every cc address in a synthesized world is a reason address: the
/// local part is one of the five subscription reasons, joined to the
/// saas org's domain by "@noreply." exactly, the cc participant belongs
/// to that org, and the org owns the address. With two saas orgs the
/// spread keeps every reason under the per-address cap, so all five
/// mint exactly once.
#[test]
fn reason_cc_addresses_encode_the_subscription_reason() {
    let roster = northlight_roster();
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let saas_orgs: Vec<&anymatter_eval::schema::Organization> = world
        .cast
        .organizations
        .iter()
        .filter(|o| {
            roster
                .organizations
                .iter()
                .any(|hint| hint.domain == o.domain && hint.kind == "saas")
        })
        .collect();
    assert_eq!(saas_orgs.len(), 2, "the scenario carries two saas orgs");

    const REASONS: [&str; 5] = ["mention", "review", "assign", "ci_activity", "push"];
    let mut seen: Vec<&str> = Vec::new();
    for email in &world.emails {
        for cc in &email.cc {
            let (local, domain) = cc
                .address
                .split_once("@noreply.")
                .unwrap_or_else(|| panic!("cc address {} is not reason-shaped", cc.address));
            assert!(
                REASONS.contains(&local),
                "cc local part {local:?} is one of the five reasons"
            );
            let org = saas_orgs
                .iter()
                .find(|o| o.domain == domain)
                .unwrap_or_else(|| panic!("cc domain {domain} is not a saas org domain"));
            assert_eq!(
                cc.organization.as_deref(),
                Some(org.id.as_str()),
                "the cc participant belongs to the domain's org"
            );
            assert!(
                org.addresses.contains(&cc.address),
                "org {} owns its reason address {}",
                org.id,
                cc.address
            );
            assert_eq!(
                email.sender.organization.as_deref(),
                Some(org.id.as_str()),
                "the notification sends from the same org its cc reason belongs to"
            );
            seen.push(local);
        }
    }
    let mut all: Vec<&str> = REASONS.to_vec();
    all.sort_unstable();
    seen.sort_unstable();
    assert_eq!(
        seen, all,
        "every reason mints exactly once across the saas orgs"
    );
}

/// Positive mentions never name a participant of the email carrying
/// them: for every mention of a non-trap person (or any organization),
/// that entity is not the sender, a to-recipient, or a cc of the same
/// email — discussing someone in mail they are part of would make the
/// mention indistinguishable from addressing them.
#[test]
fn positive_mentions_never_name_a_participant_of_their_email() {
    let roster = northlight_roster();
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");
    let world = &skeleton.world;
    let mut person_mentions = 0usize;
    let mut org_mentions = 0usize;
    for email in &world.emails {
        for mention in &email.mentions {
            if let Some(person) = world.cast.people.iter().find(|p| &p.id == mention) {
                if person.trap {
                    continue;
                }
                person_mentions += 1;
                let participates = email.sender.person.as_deref() == Some(mention)
                    || email
                        .to
                        .iter()
                        .any(|p| p.person.as_deref() == Some(mention))
                    || email
                        .cc
                        .iter()
                        .any(|p| p.person.as_deref() == Some(mention));
                assert!(
                    !participates,
                    "email {} mentions {} who is one of its participants",
                    email.id, mention
                );
            } else if let Some(org) = world.cast.organizations.iter().find(|o| &o.id == mention) {
                org_mentions += 1;
                let participates = email.sender.organization.as_deref() == Some(mention)
                    || email
                        .to
                        .iter()
                        .any(|p| p.organization.as_deref() == Some(mention))
                    || email
                        .cc
                        .iter()
                        .any(|p| p.organization.as_deref() == Some(mention));
                assert!(
                    !participates,
                    "email {} mentions org {} ({}) which is one of its participants",
                    email.id, mention, org.domain
                );
            } else {
                panic!(
                    "email {} mentions {} which resolves to no cast entity",
                    email.id, mention
                );
            }
        }
    }
    assert!(
        person_mentions > 0 && org_mentions > 0,
        "the scenario exercises both person and org mentions ({person_mentions} persons, {org_mentions} orgs)"
    );
}

#[test]
fn northlight_synthesis_warning_budget() {
    let roster = northlight_roster();
    let skeleton = synthesize(&roster, "northlight-machine").expect("skeleton synthesizes");
    let warnings: Vec<String> = lint::run(&skeleton.world)
        .into_iter()
        .filter(|f| f.severity == lint::Severity::Warn)
        .map(|f| format!("{} {}: {}", f.check, f.target, f.message))
        .collect();
    assert!(
        warnings.len() <= 3
            && warnings
                .iter()
                .all(|warning| warning.starts_with("persona-coverage P")),
        "synthesis warnings are the late-minted persona trio at most: {warnings:?}"
    );
}
