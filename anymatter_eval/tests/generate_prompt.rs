//! Contract for the content-generation prompt layer: the exemplar
//! loader strips provenance before anything reaches a prompt, the
//! envelope parser rejects anything but the three-field JSON shape,
//! and every rendered northlight prompt carries its required anchors
//! without ever surfacing a forbidden name outside the lists that must
//! name them.

use anymatter_eval::generate::exemplars::{dir_for, ExemplarPack};
use anymatter_eval::generate::{
    compile, dossier_for, parse_envelope, render, Anchor, BodyEnvelope, EmailJob, ParticipantRole,
    PromptInputs,
};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{EmailClass, Language, World};
use std::path::{Path, PathBuf};

const EXPECTED_DIRS: &[&str] = &[
    "calendar",
    "mailing_list",
    "notification",
    "otp",
    "personal",
    "phishing",
    "spam",
    "transactional",
];

const FILLER_EML: &str = "X-AnyMatter-Exemplar-Type: filler\nX-AnyMatter-Exemplar-Source: hand-written\nX-AnyMatter-Exemplar-License: project-original\nX-AnyMatter-Exemplar-Safe-Usage: verbatim\nX-AnyMatter-Exemplar-Notes: filler\nFrom: A <a@example.com>\nTo: B <b@example.com>\nSubject: s\n\nbody\n";

fn northlight() -> World {
    parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).expect("parses")
}

fn temp_pack_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("anymatter-eval-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp pack root");
    dir
}

fn fill_every_dir(root: &Path, body: &str) {
    for dir in EXPECTED_DIRS {
        std::fs::create_dir_all(root.join(dir)).expect("temp type dir");
        std::fs::write(root.join(dir).join("01-filler.eml"), body).expect("write filler");
    }
}

#[test]
fn exemplar_pack_strips_provenance_headers_and_covers_every_type() {
    let pack = ExemplarPack::load().expect("exemplar pack loads");
    let names = pack.dir_names();
    for dir in EXPECTED_DIRS {
        assert!(names.contains(dir), "type dir {dir} missing from the pack");
    }
    let mut count = 0;
    for exemplar in pack.iter() {
        assert!(
            !exemplar.text.contains("X-AnyMatter-Exemplar"),
            "provenance headers survive in {}",
            exemplar.kind
        );
        assert!(!exemplar.text.trim().is_empty());
        count += 1;
    }
    assert_eq!(count, 72, "the shipped 72-file inventory");
    for dir in EXPECTED_DIRS {
        assert!(
            pack.pick(dir, "E001").is_some(),
            "pick from {dir} must yield an exemplar"
        );
    }
}

#[test]
fn exemplar_pick_is_deterministic_across_loads() {
    let first = ExemplarPack::load().expect("first load");
    let second = ExemplarPack::load().expect("second load");
    for dir in EXPECTED_DIRS {
        for email_id in ["E001", "E042", "E149"] {
            let a = first.pick(dir, email_id).expect("pick");
            let b = second.pick(dir, email_id).expect("pick");
            assert_eq!(a.text, b.text, "{dir}/{email_id} must pick identically");
        }
    }
}

#[test]
fn structure_only_exemplar_is_refused_at_load() {
    let root = temp_pack_dir("structure-only");
    fill_every_dir(&root, FILLER_EML);
    std::fs::write(
        root.join("personal/02-refused.eml"),
        "X-AnyMatter-Exemplar-Type: personal\nX-AnyMatter-Exemplar-Source: hand-written\nX-AnyMatter-Exemplar-License: project-original\nX-AnyMatter-Exemplar-Safe-Usage: structure-only\nX-AnyMatter-Exemplar-Notes: never pasted\nFrom: A <a@example.com>\nTo: B <b@example.com>\nSubject: s\n\nbody\n",
    )
    .expect("write refused exemplar");
    let error = ExemplarPack::load_from(&root).expect_err("structure-only must be refused");
    assert!(
        error.contains("structure-only"),
        "error names the refusal: {error}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn exemplar_without_provenance_headers_is_refused() {
    let root = temp_pack_dir("no-provenance");
    fill_every_dir(&root, FILLER_EML);
    std::fs::write(
        root.join("personal/01-bare.eml"),
        "From: A <a@example.com>\nTo: B <b@example.com>\nSubject: s\n\nbody\n",
    )
    .expect("write bare exemplar");
    let error = ExemplarPack::load_from(&root).expect_err("provenance is mandatory");
    assert!(
        error.contains("provenance"),
        "error names the problem: {error}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn envelope_parser_accepts_the_exact_shape() {
    let envelope = parse_envelope(r#"{"subject":"Re: kiln","body":"done","signature":null}"#)
        .expect("null signature is legal");
    assert_eq!(envelope.subject, "Re: kiln");
    assert_eq!(envelope.body, "done");
    assert_eq!(envelope.signature, None);
    let envelope = parse_envelope(r#"{"subject":"Re: kiln","body":"done","signature":"— Sarah"}"#)
        .expect("string signature is legal");
    assert_eq!(envelope.signature.as_deref(), Some("— Sarah"));
}

#[test]
fn envelope_parser_names_the_offending_field() {
    let missing = parse_envelope(r#"{"subject":"s"}"#).unwrap_err();
    assert!(missing.contains("body"), "names the field: {missing}");
    let ill_typed = parse_envelope(r#"{"subject":7,"body":"b","signature":null}"#).unwrap_err();
    assert!(
        ill_typed.contains("subject"),
        "names the field: {ill_typed}"
    );
    let bad_signature = parse_envelope(r#"{"subject":"s","body":"b","signature":3}"#).unwrap_err();
    assert!(
        bad_signature.contains("signature"),
        "names the field: {bad_signature}"
    );
    let extra =
        parse_envelope(r#"{"subject":"s","body":"b","signature":null,"footer":"x"}"#).unwrap_err();
    assert!(extra.contains("footer"), "names the field: {extra}");
    assert!(
        parse_envelope("[1,2]").is_err(),
        "non-object JSON is rejected"
    );
    assert!(parse_envelope("not json").is_err(), "non-JSON is rejected");
}

#[test]
fn render_is_byte_identical_across_calls() {
    let world = northlight();
    let pack = ExemplarPack::load().expect("pack");
    let jobs = compile(&world);
    let job = jobs
        .iter()
        .find(|job| job.spec.position_in_thread > 0)
        .expect("a reply job");
    let previous = BodyEnvelope {
        subject: "stub".to_string(),
        body: "prior body".to_string(),
        signature: None,
    };
    let inputs = PromptInputs {
        job,
        sender_dossier: dossier_for(&world, job),
        exemplar: pack.pick(dir_for(job), &job.spec.email_id),
        previous_email: Some(&previous),
    };
    let first = render(&inputs);
    let second = render(&inputs);
    assert_eq!(first.system, second.system);
    assert_eq!(first.user, second.user);
}

#[test]
fn newsletter_class_grounds_in_notification_bulk_shapes() {
    let world = northlight();
    let jobs = compile(&world);
    let plain = |job: &EmailJob| {
        !job.email.flags.spam && !job.email.flags.is_mailing_list && job.spec.otp.is_none()
    };
    for job in jobs.iter().filter(|job| plain(job)) {
        let expected = match job.email.class {
            EmailClass::Personal => "personal",
            EmailClass::Newsletter | EmailClass::Notification | EmailClass::Automated => {
                "notification"
            }
            EmailClass::Transactional => "transactional",
            EmailClass::Calendar => "calendar",
        };
        assert_eq!(
            dir_for(job),
            expected,
            "{} ({:?})",
            job.spec.email_id,
            job.email.class
        );
    }
    assert!(jobs
        .iter()
        .all(|job| job.spec.otp.is_none() || dir_for(job) == "otp"));
    assert!(jobs
        .iter()
        .all(|job| !job.email.flags.is_mailing_list || dir_for(job) == "mailing_list"));
    for job in jobs.iter().filter(|job| job.email.flags.spam) {
        let diverged = job
            .email
            .reply_to
            .as_ref()
            .is_some_and(|reply_to| reply_to.address != job.email.sender.address);
        assert_eq!(
            dir_for(job),
            if diverged { "phishing" } else { "spam" },
            "{}",
            job.spec.email_id
        );
    }
}

#[test]
fn northlight_prompts_carry_every_contract_surface() {
    let world = northlight();
    let pack = ExemplarPack::load().expect("pack");
    let jobs = compile(&world);
    assert_eq!(jobs.len(), 175);
    let mut voice_sections = 0;
    for job in &jobs {
        let inputs = PromptInputs {
            job,
            sender_dossier: dossier_for(&world, job),
            exemplar: pack.pick(dir_for(job), &job.spec.email_id),
            previous_email: None,
        };
        let rendered = render(&inputs);
        let user = &rendered.user;

        assert!(!user.contains("X-AnyMatter-Exemplar"));
        assert!(
            user.contains(
                "## Reference (style grounding only — its cast/products are NOT your world)"
            ),
            "{}: exemplar section missing",
            job.spec.email_id
        );
        let exemplar = inputs.exemplar.expect("pick always yields");
        assert!(
            user.contains(&exemplar.text),
            "{}: exemplar text not verbatim",
            job.spec.email_id
        );
        assert!(
            user.len() < 30_000,
            "{}: user prompt is {} chars",
            job.spec.email_id,
            user.len()
        );

        let sender = job
            .spec
            .aliases
            .iter()
            .find(|directive| directive.role == ParticipantRole::Sender)
            .expect("sender alias");
        assert!(
            user.contains(&sender.display),
            "{}: sender display missing",
            job.spec.email_id
        );
        assert!(
            user.contains(&sender.address),
            "{}: sender address missing",
            job.spec.email_id
        );

        for line in &job.context.cast_directory {
            assert!(
                user.contains(line.as_str()),
                "{}: cast line missing: {line}",
                job.spec.email_id
            );
        }

        for anchor in &job.spec.required {
            let present = match anchor {
                Anchor::Value { exact, .. } => user.contains(exact.as_str()),
                Anchor::EventDate { date, .. } => user.contains(&date.to_string()),
                Anchor::OtpCode { code } => user.contains(code.as_str()),
                Anchor::AttachmentName { filename } => user.contains(filename.as_str()),
                Anchor::Mention { accepted_forms, .. } => accepted_forms
                    .iter()
                    .any(|form| user.contains(form.as_str())),
            };
            assert!(
                present,
                "{}: required anchor {anchor:?} never quoted",
                job.spec.email_id
            );
        }

        let spec_region = spec_region_before_do_not_use(user);
        // A forbidden surface can be unavoidable: it may be a substring
        // of a surface the spec must print exactly ("Olivier Girard"
        // inside the pinned "M. Olivier Girard", or the two Bob
        // Reyeses sharing one string a designated mention accepts).
        let mut pinned: Vec<&str> = job
            .spec
            .aliases
            .iter()
            .map(|directive| directive.display.as_str())
            .collect();
        for anchor in &job.spec.required {
            if let Anchor::Mention { accepted_forms, .. } = anchor {
                pinned.extend(accepted_forms.iter().map(String::as_str));
            }
        }
        for forbidden in &job.spec.forbidden_aliases {
            let unavoidable = pinned
                .iter()
                .any(|surface| surface.contains(forbidden.surface.as_str()));
            if unavoidable {
                continue;
            }
            assert!(
                !spec_region.contains(forbidden.surface.as_str()),
                "{}: forbidden surface '{}' leaks into the spec region",
                job.spec.email_id,
                forbidden.surface
            );
        }

        if user.contains("## Your voice") {
            voice_sections += 1;
        }
        if job.email.language == Language::Fr {
            assert!(
                user.contains("Write the body in French"),
                "{}: French instruction missing",
                job.spec.email_id
            );
        }
        if let Some(directive) = &job.spec.otp {
            assert!(
                user.contains(&directive.code),
                "{}: OTP code missing",
                job.spec.email_id
            );
        }
    }
    assert!(
        voice_sections > 0 && voice_sections < jobs.len(),
        "some senders carry a dossier, org senders do not: {voice_sections}"
    );
}

#[test]
fn reply_prompt_quotes_the_previous_email_verbatim() {
    let world = northlight();
    let pack = ExemplarPack::load().expect("pack");
    let job = compile(&world)
        .into_iter()
        .find(|job| job.spec.position_in_thread > 0)
        .expect("a reply job exists");
    let previous = BodyEnvelope {
        subject: "glaze order follow-up".to_string(),
        body: "The supplier pushed delivery to Friday — heads up before the firing.".to_string(),
        signature: Some("Sarah".to_string()),
    };
    let inputs = PromptInputs {
        job: &job,
        sender_dossier: None,
        exemplar: pack.pick(dir_for(&job), &job.spec.email_id),
        previous_email: Some(&previous),
    };
    let rendered = render(&inputs);
    assert!(rendered.user.contains("### Previous email (verbatim)"));
    assert!(rendered.user.contains(&previous.subject));
    assert!(rendered.user.contains(&previous.body));
}

#[test]
fn system_prompt_bans_iso_dates_in_human_prose() {
    let world = northlight();
    let job = compile(&world)
        .into_iter()
        .find(|job| job.email.class == EmailClass::Personal)
        .expect("a personal job");
    let inputs = PromptInputs {
        job: &job,
        sender_dossier: None,
        exemplar: None,
        previous_email: None,
    };
    let rendered = render(&inputs);
    assert!(
        rendered.system.contains(
            "Write dates inside prose as words (\"12 March 2026\", \"12 mars 2026\" in French) — never as 2026-03-12 — unless the email is machine-generated (then the format given wins)."
        ),
        "{}",
        rendered.system
    );
}

#[test]
fn pinned_subjects_render_as_verbatim_instructions_and_dates_carry_relation_lines() {
    let world = northlight();
    let pack = ExemplarPack::load().expect("pack");
    let jobs = compile(&world);
    let pinned = jobs
        .iter()
        .find(|job| job.spec.subject_pinned.as_deref() == Some("Menu update"))
        .expect("the frozen world pins a subject");
    let inputs = PromptInputs {
        job: pinned,
        sender_dossier: dossier_for(&world, pinned),
        exemplar: pack.pick(dir_for(pinned), &pinned.spec.email_id),
        previous_email: None,
    };
    let rendered = render(&inputs);
    assert!(
        rendered
            .user
            .contains("Subject: Subject pinned by the world: use EXACTLY \"Menu update\""),
        "{}",
        rendered.user
    );

    let dated = jobs
        .iter()
        .find(|job| {
            job.spec
                .body_guidance
                .iter()
                .any(|line| line.contains("relative to this email"))
        })
        .expect("a job with a date-relation guidance line");
    let inputs = PromptInputs {
        job: dated,
        sender_dossier: None,
        exemplar: None,
        previous_email: None,
    };
    let rendered = render(&inputs);
    let relation_line = dated
        .spec
        .body_guidance
        .iter()
        .find(|line| line.contains("relative to this email"))
        .expect("a date-relation guidance line");
    assert!(
        rendered.user.contains(relation_line.as_str()),
        "the relation line rides the body guidance: {}",
        rendered.user
    );
}

/// The spec region the renderer constructs itself (participants,
/// guidance, style, OTP, required facts) — after the cast directory,
/// which must list every member including traps, and before the
/// Do-Not-Use list, which must name what it forbids.
fn spec_region_before_do_not_use(user: &str) -> &str {
    let start = user.find("## Your spec").expect("spec section");
    let end = user.find("Do-Not-Use list:").unwrap_or(user.len());
    &user[start..end]
}

#[test]
fn envelope_treats_an_absent_signature_as_null() {
    let parsed = parse_envelope(r#"{"subject": "Code 842335", "body": "Use this code."}"#)
        .expect("absent signature key parses as none");
    assert_eq!(parsed.signature, None);
}
