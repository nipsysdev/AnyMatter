use anymatter_eval::generate::{
    compile, forbidden_date_forms, prose_dates, validate_email, Anchor, BodyEnvelope, EmailJob,
    ForbiddenReason, OtpDirective, ParticipantRole, Severity,
};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{OtpFormat, OtpPlacement};
use chrono::NaiveDate;

fn northlight() -> Vec<EmailJob> {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    compile(&world)
}

fn minimal() -> Vec<EmailJob> {
    let world = parse_world(include_str!("fixtures/minimal.yaml")).unwrap();
    compile(&world)
}

const ALIAS_FIXTURE: &str = r#"
meta:
  scenario_id: alias-fixture
  title: "Alias semantics fixture"
  seed: 7
  span: {start: 2025-01-01, end: 2025-02-01}
  calibration:
    automated_share: {min: 0.0, max: 1.0}
    top10_sender_share: {min: 0.0, max: 1.0}
    senders_appearing_once: {min: 0.0, max: 1.0}
    singleton_thread_share: {min: 0.0, max: 1.0}
    min_span_months: 1
    french_thread_min: 0
    per_class_floor: {personal: 0, newsletter: 0, transactional: 0, notification: 0, calendar: 0, automated: 0}
  taxonomy: [personal]
  flags: []
cast:
  people:
    - id: P01
      canonical: {name: "Sarah Chen", organization: O01, role: "studio"}
      addresses: ["sarah@northlight.example"]
      aliases:
        - {form: "Sarah Chen", kind: display_name, emails: []}
        - {form: "Sadie", kind: nickname, emails: [E01]}
        - {form: "Sara Chen", kind: typo, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P04
      canonical: {name: "Bob Reyes", organization: O01, role: "studio"}
      addresses: ["bob@northlight.example"]
      aliases:
        - {form: "Bob Reyes", kind: display_name, emails: []}
      collision_group: bob
      trap: false
      appears_in: []
    - id: P05
      canonical: {name: "Bob Reyes", organization: O02, role: "banker"}
      addresses: ["bob@meridian.example"]
      aliases:
        - {form: "Bob Reyes", kind: display_name, emails: []}
        - {form: "B. Reyes", kind: initials, emails: []}
      collision_group: bob
      trap: false
      appears_in: []
    - id: P06
      canonical: {name: "Jean Perron", organization: O03, role: "editor"}
      addresses: ["jean@fieldnotes.example"]
      aliases:
        - {form: "Jean Perron", kind: display_name, emails: []}
      collision_group: null
      trap: true
      appears_in: [E02]
  organizations:
    - id: O01
      name: Northlight Studio
      domain: northlight.example
      addresses: ["hello@northlight.example"]
    - id: O02
      name: Meridian Bank
      domain: meridian.example
      addresses: ["info@meridian.example"]
    - id: O03
      name: Fieldnotes Weekly
      domain: fieldnotes.example
      addresses: ["hello@fieldnotes.example"]
personas: []
timeline:
  events:
    - id: EV01
      date: 2025-01-05
      description: "Kickoff"
      key: null
    - id: EV02
      date: 2025-01-20
      description: "Later horizon event"
      key: null
matters: []
threads:
  - id: T01
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E01]
    structure: null
  - id: T02
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E02]
    structure: null
emails:
  - id: E01
    thread: T01
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sadie", address: "sarah@northlight.example"}
    to:
      - {person: P04, organization: null, alias: "Bob Reyes", address: "bob@northlight.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: [EV01]
    notes: "Nickname-form greeting to the studio Bob."
  - id: E02
    thread: T02
    date: 2025-01-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@northlight.example"}
    to:
      - {person: P04, organization: null, alias: "Bob Reyes", address: "bob@northlight.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    mentions: [P06]
    notes: "Designates the trap editor via mention."
value_tables:
  - thread: T01
    key: deadline
    positions:
      - {position: 0, value: "2025-01-15"}
      - {position: 1, value: "2025-01-25"}
style:
  length_histogram: {"40-80": 1.0}
  formality: {casual: 1.0}
  greeting_families: [hi_first]
  signoff_families: [thanks]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

fn alias_fixture() -> Vec<EmailJob> {
    let world = parse_world(ALIAS_FIXTURE).unwrap();
    compile(&world)
}

fn job<'a>(jobs: &'a [EmailJob], id: &str) -> &'a EmailJob {
    jobs.iter()
        .find(|job| job.spec.email_id == id)
        .unwrap_or_else(|| panic!("job {id} missing"))
}

fn envelope(subject: &str, body: &str, signature: Option<&str>) -> BodyEnvelope {
    BodyEnvelope {
        subject: subject.to_string(),
        body: body.to_string(),
        signature: signature.map(str::to_string),
    }
}

const E001_BODY: &str = "Hi Marc Tremblay,\n\nGreat kickoff on 1 March 2025. The rebrand work for Halcyon Café now has a clear schedule: I will send the first mark explorations next week, Devi will follow with palette variants, and the staging preview comes after that. Does the timeline work for you and the café team? If anything looks tight, say so soon and we will adjust the plan together before the design work starts.\n\nThanks,";

fn e001_job() -> EmailJob {
    job(&minimal(), "E001").clone()
}

fn clean_e001() -> BodyEnvelope {
    envelope("Kickoff follow-up", E001_BODY, Some("S. Chen"))
}

#[test]
fn northlight_world_compiles_into_the_frozen_job_set_deterministically() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    let jobs = compile(&world);
    assert_eq!(jobs.len(), 148, "one job per frozen email");
    for (job, email) in jobs.iter().zip(world.emails.iter()) {
        assert_eq!(job.email.id, email.id);
        assert_eq!(job.email.thread, email.thread);
        assert_eq!(job.spec.email_id, email.id);
        assert_eq!(job.spec.thread_id, email.thread);
        assert!(
            !job.spec.aliases.is_empty(),
            "{} has at least the sender directive",
            email.id
        );
        assert!(
            !job.spec.subject_brief.trim().is_empty(),
            "{} carries a subject brief",
            email.id
        );
    }

    let again = compile(&world);
    let first = serde_json::to_string(&jobs).unwrap();
    let second = serde_json::to_string(&again).unwrap();
    assert_eq!(first, second, "compile is byte-identical across runs");

    let roundtrip: EmailJob =
        serde_json::from_str(&serde_json::to_string(&jobs[0]).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_string(&roundtrip).unwrap(),
        serde_json::to_string(&jobs[0]).unwrap(),
        "jobs round-trip through serde"
    );
}

#[test]
fn chain_email_requires_its_position_value_and_forbids_only_later_ones() {
    let jobs = northlight();
    let e003 = job(&jobs, "E003");
    assert_eq!(e003.spec.position_in_thread, 2);
    let required: Vec<&str> = e003
        .spec
        .required
        .iter()
        .filter_map(|anchor| match anchor {
            Anchor::Value { exact, .. } => Some(exact.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(required, vec!["2024-01-03"], "the position-2 value");

    let forbidden: Vec<&str> = e003
        .spec
        .forbidden
        .iter()
        .filter_map(|anchor| match anchor {
            Anchor::Value { exact, .. } => Some(exact.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(forbidden, vec!["2024-01-06"], "only the position-3 value");

    let e004 = job(&jobs, "E004");
    assert_eq!(e004.spec.position_in_thread, 3);
    let required: Vec<&str> = e004
        .spec
        .required
        .iter()
        .filter_map(|anchor| match anchor {
            Anchor::Value { exact, .. } => Some(exact.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(required, vec!["2024-01-06"]);
    assert!(
        !e004
            .spec
            .forbidden
            .iter()
            .any(|anchor| matches!(anchor, Anchor::Value { .. })),
        "no values lie beyond the chain's last position"
    );

    let state = &e004.context.thread_state;
    assert!(
        state
            .iter()
            .any(|line| line.starts_with("E002 · ") && line.contains("from ")),
        "prior emails appear as note lines: {state:?}"
    );
    assert!(
        state
            .iter()
            .any(|line| line == "T001/deadline (current): 2024-01-06"),
        "the current value line: {state:?}"
    );
}

#[test]
fn earlier_chain_values_stay_discussable_in_generated_bodies() {
    let jobs = northlight();
    let e003 = job(&jobs, "E003");
    let banned: Vec<&str> = e003
        .spec
        .forbidden
        .iter()
        .filter_map(|anchor| match anchor {
            Anchor::Value { exact, .. } => Some(exact.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !banned.contains(&"2023-12-31"),
        "the position-0 value may be narrated as the deadline being moved: {banned:?}"
    );
}

#[test]
fn alias_directives_pin_participant_forms_and_forbid_wrong_twin_and_leak_forms() {
    let jobs = alias_fixture();
    let e01 = job(&jobs, "E01");

    let displays: Vec<(&ParticipantRole, &str)> = e01
        .spec
        .aliases
        .iter()
        .map(|directive| (&directive.role, directive.display.as_str()))
        .collect();
    assert_eq!(
        displays,
        vec![
            (&ParticipantRole::Sender, "Sadie"),
            (&ParticipantRole::To, "Bob Reyes")
        ]
    );

    let forbidden = |surface: &str| {
        e01.spec
            .forbidden_aliases
            .iter()
            .find(|f| f.surface == surface)
    };
    let wrong = forbidden("Sarah Chen").expect("canonical/display form forbidden");
    assert_eq!(wrong.entity_id, "P01");
    assert_eq!(wrong.reason, ForbiddenReason::WrongFormForParticipant);
    assert_eq!(
        forbidden("Sara Chen").map(|f| f.reason),
        Some(ForbiddenReason::WrongFormForParticipant),
        "the typo form is not designated for E01"
    );
    let twin = forbidden("B. Reyes").expect("twin-only form forbidden");
    assert_eq!(twin.entity_id, "P05");
    assert_eq!(twin.reason, ForbiddenReason::CollisionTwin);
    assert!(
        forbidden("Bob Reyes").is_none(),
        "the twin's shared form is the required display and stays legal"
    );
    let leak = forbidden("Meridian Bank").expect("uninvolved org leaked");
    assert_eq!(leak.entity_id, "O02");
    assert_eq!(leak.reason, ForbiddenReason::CastLeakage);

    let mention = forbidden("Jean Perron").expect("trap present");
    assert_eq!(mention.entity_id, "P06");
    assert_eq!(mention.reason, ForbiddenReason::TrapNotDesignated);
}

#[test]
fn trap_forms_are_forbidden_only_outside_designated_emails() {
    let jobs = alias_fixture();
    let e02 = job(&jobs, "E02");
    assert!(
        !e02.spec
            .forbidden_aliases
            .iter()
            .any(|f| f.surface == "Jean Perron"),
        "E02 mentions P06, so the trap's form is legal there"
    );
    let mentions: Vec<&Anchor> = e02
        .spec
        .required
        .iter()
        .filter(|anchor| matches!(anchor, Anchor::Mention { .. }))
        .collect();
    assert_eq!(mentions.len(), 1);
    match mentions[0] {
        Anchor::Mention {
            entity_id,
            accepted_forms,
        } => {
            assert_eq!(entity_id, "P06");
            assert_eq!(
                accepted_forms.to_vec(),
                vec!["Jean Perron".to_string()],
                "accepted forms are exactly the cast-declared alias and canonical forms"
            );
        }
        _ => unreachable!(),
    }
}

#[test]
fn otp_codes_mint_stably_in_each_format_shape() {
    let first = northlight();
    let second = northlight();
    let codes = |jobs: &[EmailJob]| {
        jobs.iter()
            .filter_map(|job| {
                job.spec
                    .otp
                    .as_ref()
                    .map(|directive| (job.spec.email_id.clone(), directive.code.clone()))
            })
            .collect::<Vec<(String, String)>>()
    };
    let first_codes = codes(&first);
    assert!(!first_codes.is_empty(), "the frozen world mints OTP codes");
    assert_eq!(first_codes, codes(&second), "minting is deterministic");

    let formats: Vec<OtpFormat> = first
        .iter()
        .filter_map(|job| job.spec.otp.as_ref().map(|directive| directive.format))
        .collect();
    assert!(formats.contains(&OtpFormat::Digits6));
    assert!(formats.contains(&OtpFormat::Alnum8));

    for job in first.iter().filter(|job| job.spec.otp.is_some()) {
        let directive = job.spec.otp.as_ref().unwrap();
        match directive.format {
            OtpFormat::Digits6 => assert!(
                directive.code.len() == 6 && directive.code.chars().all(|c| c.is_ascii_digit()),
                "{}: {}",
                job.spec.email_id,
                directive.code
            ),
            OtpFormat::Alnum8 => assert!(
                directive.code.len() == 8
                    && directive
                        .code
                        .chars()
                        .all(|c| "23456789ABCDEFGHJKLMNPQRSTUVWXYZ".contains(c)),
                "{}: {}",
                job.spec.email_id,
                directive.code
            ),
        }
    }
}

enum Expect {
    Clean,
    Finding(&'static str, Severity, String),
}

fn run_case(name: &str, job: &EmailJob, envelope: &BodyEnvelope, expect: &Expect) {
    let findings = validate_email(job, envelope);
    match expect {
        Expect::Clean => assert!(
            findings.is_empty(),
            "{name}: expected clean, got {findings:?}"
        ),
        Expect::Finding(check, severity, cause_contains) => {
            let hit = findings
                .iter()
                .find(|finding| finding.check == *check)
                .unwrap_or_else(|| panic!("{name}: no {check} finding in {findings:?}"));
            assert_eq!(hit.severity, *severity, "{name}");
            assert!(
                hit.cause().contains(cause_contains.as_str()),
                "{name}: cause '{}' lacks '{cause_contains}'",
                hit.cause()
            );
        }
    }
}

fn e017_job() -> EmailJob {
    job(&minimal(), "E017").clone()
}

#[test]
fn validators_table_drive_each_defect_class_with_repair_specifics() {
    let mut cases: Vec<(&str, EmailJob, BodyEnvelope, Expect)> = Vec::new();

    let clean = clean_e001();
    cases.push((
        "clean personal envelope passes",
        e001_job(),
        clean.clone(),
        Expect::Clean,
    ));

    let e002 = job(&minimal(), "E002").clone();
    let e002_body = "Hi Sarah Chen,\n\nThanks for the note about the wire cutoff change on 10 March 2025; I have updated our records and will send the revised schedule accordingly.\n\nBest regards,\nMarc Tremblay";
    cases.push((
        "value anchor absent",
        e002.clone(),
        envelope("Re: kickoff", e002_body, None),
        Expect::Finding("anchor-value", Severity::Error, "2025-03-27".to_string()),
    ));

    let mut iso_date = clean_e001();
    iso_date.body = iso_date.body.replace("1 March 2025", "2025-03-01");
    cases.push((
        "event date as prose words passes",
        e001_job(),
        clean_e001(),
        Expect::Clean,
    ));
    cases.push((
        "event date in ISO fails the human-prose ban",
        e001_job(),
        iso_date,
        Expect::Finding(
            "date-iso-prose",
            Severity::Error,
            "1 March 2025".to_string(),
        ),
    ));
    let mut iso_only = clean_e001();
    iso_only.body = iso_only.body.replace("1 March 2025", "2025-03-01");
    cases.push((
        "ISO digits no longer satisfy a human event-date anchor",
        e001_job(),
        iso_only.clone(),
        Expect::Finding(
            "anchor-event-date",
            Severity::Error,
            "banned in human prose".to_string(),
        ),
    ));
    let mut no_date = clean_e001();
    no_date.body = no_date.body.replace(
        "Great kickoff on 1 March 2025.",
        "Great kickoff earlier today.",
    );
    cases.push((
        "event date absent",
        e001_job(),
        no_date,
        Expect::Finding(
            "anchor-event-date",
            Severity::Error,
            "2025-03-01".to_string(),
        ),
    ));

    let otp = e017_job();
    let code = otp.spec.otp.as_ref().unwrap().code.clone();
    let otp_body =
        "Northbeam sign-in notice: use the code below to finish logging into your account. The code expires shortly, so enter it soon to complete the sign-in.";
    let otp_body = otp_body.replacen("code below", &format!("code {code}"), 1);
    cases.push((
        "otp code in subject passes",
        otp.clone(),
        envelope(&format!("Your Northbeam code {code}"), &otp_body, None),
        Expect::Clean,
    ));
    cases.push((
        "otp code embedded in a longer digit run fails",
        otp.clone(),
        envelope(&format!("Your Northbeam code 1{code}"), &otp_body, None),
        Expect::Finding("anchor-otp", Severity::Error, code.clone()),
    ));
    let mut wrong_placement = envelope("Your Northbeam code", &otp_body, None);
    wrong_placement.subject = "Your Northbeam sign-in code".to_string();
    cases.push((
        "otp code missing from its placement fails",
        otp,
        wrong_placement,
        Expect::Finding("anchor-otp", Severity::Error, code.clone()),
    ));

    let mut alnum = e017_job();
    alnum.spec.otp = Some(OtpDirective {
        code: "K7QMX3Z9".to_string(),
        format: OtpFormat::Alnum8,
        placement: OtpPlacement::Body,
    });
    alnum.spec.required = alnum
        .spec
        .required
        .iter()
        .map(|anchor| match anchor {
            Anchor::OtpCode { .. } => Anchor::OtpCode {
                code: "K7QMX3Z9".to_string(),
            },
            other => other.clone(),
        })
        .collect();
    let alnum_body = "Northbeam account verification: enter the code K7QMX3Z9 to continue with your account setup today. The code works once and expires after several minutes.";
    cases.push((
        "alnum otp with word boundaries passes",
        alnum.clone(),
        envelope("Your Northbeam code", alnum_body, None),
        Expect::Clean,
    ));
    let embedded = alnum_body.replace("K7QMX3Z9", "XK7QMX3Z9Z");
    cases.push((
        "alnum otp inside a longer token fails",
        alnum,
        envelope("Your Northbeam code", &embedded, None),
        Expect::Finding("anchor-otp", Severity::Error, "K7QMX3Z9".to_string()),
    ));

    let mut attachment = e001_job();
    attachment.spec.required.push(Anchor::AttachmentName {
        filename: "invoice.zip".to_string(),
    });
    let with_attachment = format!("{}\n\nThe terms are in invoice.zip.", E001_BODY);
    cases.push((
        "attachment named in body passes",
        attachment.clone(),
        envelope("Kickoff follow-up", &with_attachment, Some("S. Chen")),
        Expect::Clean,
    ));
    cases.push((
        "attachment never named fails",
        attachment,
        clean.clone(),
        Expect::Finding(
            "anchor-attachment",
            Severity::Error,
            "invoice.zip".to_string(),
        ),
    ));

    let mut no_mention = clean_e001();
    no_mention.body = no_mention.body.replace(
        "The rebrand work for Halcyon Café now",
        "The rebrand work for the café now",
    );
    cases.push((
        "mention entity absent fails",
        e001_job(),
        no_mention,
        Expect::Finding("anchor-mention", Severity::Error, "Halcyon".to_string()),
    ));

    let mut wrong_name = clean_e001();
    wrong_name.body = wrong_name.body.replace("Hi Marc Tremblay", "Hi there");
    wrong_name.body = wrong_name.body.replace("Thanks,", "Thanks, Sarah Chen");
    wrong_name.signature = None;
    cases.push((
        "required alias form missing fails",
        e001_job(),
        wrong_name.clone(),
        Expect::Finding("alias-required", Severity::Error, "S. Chen".to_string()),
    ));
    cases.push((
        "forbidden alias surface present fails",
        e001_job(),
        wrong_name,
        Expect::Finding("forbidden-alias", Severity::Error, "Sarah Chen".to_string()),
    ));
    let mut scars = clean_e001();
    scars.body = format!("{}\nNo scars from the old brand at all.", scars.body);
    cases.push((
        "forbidden form inside a longer word stays quiet",
        e001_job(),
        scars.clone(),
        Expect::Clean,
    ));

    let mut future_value = e001_job();
    future_value.spec.forbidden.push(Anchor::Value {
        key: "deadline".to_string(),
        thread: "T001".to_string(),
        exact: "2031-01-01".to_string(),
    });
    let leaked_value = format!("{E001_BODY}\n\nWe already set the new date as 2031-01-01.");
    cases.push((
        "future value revealed fails",
        future_value,
        envelope("Kickoff follow-up", &leaked_value, Some("S. Chen")),
        Expect::Finding("forbidden-value", Severity::Error, "2031-01-01".to_string()),
    ));

    let mut future_event = e001_job();
    future_event.spec.forbidden.push(Anchor::EventDate {
        event_id: "EV-later".to_string(),
        date: NaiveDate::from_ymd_opt(2025, 4, 1).unwrap(),
    });
    let clean_of_future = clean_e001();
    cases.push((
        "post-horizon event absent passes",
        future_event.clone(),
        clean_of_future,
        Expect::Clean,
    ));
    let leaked_event = format!("{E001_BODY}\n\nWe can reconvene on 1 April 2025.");
    cases.push((
        "post-horizon event in prose fails",
        future_event,
        envelope("Kickoff follow-up", &leaked_event, Some("S. Chen")),
        Expect::Finding(
            "forbidden-event-date",
            Severity::Error,
            "2025-04-01".to_string(),
        ),
    ));

    let mut synthetic = clean_e001();
    synthetic.body = format!(
        "{}\n\nThis synthetic scenario doubles as a benchmark for the team.",
        E001_BODY
    );
    let meta_job = e001_job();
    let leaks = validate_email(&meta_job, &synthetic);
    let terms: Vec<&str> = leaks
        .iter()
        .filter(|finding| finding.check == "meta-leak")
        .map(|finding| finding.target.as_str())
        .collect();
    assert!(
        terms.contains(&"synthetic") && terms.contains(&"scenario") && terms.contains(&"benchmark"),
        "each leaked term reports separately: {leaks:?}"
    );
    assert!(
        leaks
            .iter()
            .any(|finding| finding.cause().contains("'synthetic'")),
        "the cause quotes the offending term"
    );

    let mut ai_body = clean_e001();
    ai_body.body = format!("{}\n\nThe AI draft was rejected.", E001_BODY);
    cases.push((
        "case-sensitive AI leaks",
        e001_job(),
        ai_body,
        Expect::Finding("meta-leak", Severity::Error, "AI".to_string()),
    ));
    let mut said_body = clean_e001();
    said_body.body = format!("{}\n\nHe said hello to the café team.", E001_BODY);
    cases.push((
        "the word said does not trip the AI scan",
        e001_job(),
        said_body.clone(),
        Expect::Clean,
    ));

    let mut llm_body = clean_e001();
    llm_body.body = format!("{}\n\nAn llm drafted this once.", E001_BODY);
    cases.push((
        "lowercase llm still leaks the case-insensitive term",
        e001_job(),
        llm_body,
        Expect::Finding("meta-leak", Severity::Error, "LLM".to_string()),
    ));

    let e013_body = "Hello Sarah Chen,\n\nThis automated notice confirms that your name was mentioned in a recent message thread handled by Meridian Bank. No action is required from you at this point. The mention has been recorded in your account activity log, and you can review it the next time you sign in to the online banking portal.";
    let e013 = job(&minimal(), "E013").clone();
    cases.push((
        "automated mail without signature passes",
        e013.clone(),
        envelope("You were mentioned in a message", e013_body, None),
        Expect::Clean,
    ));
    cases.push((
        "automated mail with signature fails",
        e013,
        envelope(
            "You were mentioned in a message",
            e013_body,
            Some("The Meridian Bank team"),
        ),
        Expect::Finding(
            "signature-automated",
            Severity::Error,
            "The Meridian Bank team".to_string(),
        ),
    ));
    cases.push((
        "personal mail may carry a signature",
        e001_job(),
        clean.clone(),
        Expect::Clean,
    ));

    let e010 = job(&minimal(), "E010").clone();
    let english = "Hello Sarah Chen,\n\nHere is a quick note about the budget as promised. I will send the updated numbers by Friday and I hope they still work for you and the whole team. Thanks for your patience while everything gets double checked with the accountant this coming week.\n\nMarc Tremblay";
    cases.push((
        "French slot with an English body warns",
        e010.clone(),
        envelope("Le budget", english, None),
        Expect::Finding("language-fr", Severity::Warn, "French".to_string()),
    ));
    let french = "Bonjour Sarah Chen,\n\nJe vous écris pour le budget du café. Nous pouvons garder le budget tel quel, mais j'aurais besoin de la facture avant la fin du mois, comme convenu ensemble. Merci encore pour votre patience, et dites-moi si vous préférez que nous en parlions par téléphone cette semaine.\n\nMarc Tremblay";
    cases.push((
        "French body with function words passes",
        e010,
        envelope("Le budget", french, None),
        Expect::Clean,
    ));

    let short = "Marc Tremblay, kickoff 1 March 2025 for Halcyon Café. Regards, S. Chen";
    cases.push((
        "far-under-slot body warns on style",
        e001_job(),
        envelope("Kickoff follow-up", short, None),
        Expect::Finding("style-length", Severity::Warn, "words".to_string()),
    ));

    for (name, job, envelope, expect) in cases {
        run_case(name, &job, &envelope, &expect);
    }
}

#[test]
fn envelope_shape_errors_cover_subject_length_newlines_and_emptiness() {
    let job = e001_job();
    let long_subject = "K".repeat(121);
    let multiline = format!("{}{}", long_subject, "\nsecond line");
    let findings = validate_email(&job, &envelope(&multiline, E001_BODY, Some("S. Chen")));
    assert!(findings
        .iter()
        .any(|finding| finding.check == "subject-length" && finding.severity == Severity::Error));
    assert!(findings
        .iter()
        .any(|finding| finding.check == "subject-newline" && finding.severity == Severity::Error));
    let findings = validate_email(&job, &envelope("", E001_BODY, Some("S. Chen")));
    assert!(findings
        .iter()
        .any(|finding| finding.check == "subject-empty" && finding.severity == Severity::Error));
    let findings = validate_email(&job, &envelope("Kickoff follow-up", "   ", Some("S. Chen")));
    assert!(findings
        .iter()
        .any(|finding| finding.check == "body-empty" && finding.severity == Severity::Error));
}

#[test]
fn prose_dates_cover_english_french_and_us_variants() {
    let double_digit = prose_dates(NaiveDate::from_ymd_opt(2026, 3, 10).unwrap());
    assert_eq!(double_digit.len(), 9);
    assert!(double_digit.contains(&"10 March 2026".to_string()));
    assert!(double_digit.contains(&"10 mars 2026".to_string()));
    assert!(double_digit.contains(&"March 10, 2026".to_string()));
    assert!(double_digit.contains(&"March 10 2026".to_string()));
    assert!(double_digit.contains(&"Mar 10, 2026".to_string()));
    assert!(double_digit.contains(&"10 Mar 2026".to_string()));

    let single_digit = prose_dates(NaiveDate::from_ymd_opt(2026, 3, 3).unwrap());
    assert!(single_digit.contains(&"3 March 2026".to_string()));
    assert!(single_digit.contains(&"03 March 2026".to_string()));
    assert!(single_digit.contains(&"3 mars 2026".to_string()));
    assert!(single_digit.contains(&"03 mars 2026".to_string()));
}

#[test]
fn forbidden_date_forms_add_bare_month_day_mentions() {
    let forms = forbidden_date_forms(NaiveDate::from_ymd_opt(2026, 3, 10).unwrap());
    assert_eq!(forms.len(), 13);
    assert!(forms.contains(&"March 10".to_string()));
    assert!(forms.contains(&"10 March".to_string()));
    assert!(forms.contains(&"Mar 10".to_string()));
    assert!(forms.contains(&"10 Mar".to_string()));
    assert!(
        !prose_dates(NaiveDate::from_ymd_opt(2026, 3, 10).unwrap())
            .contains(&"March 10".to_string()),
        "required anchors never accept the year-less forms"
    );
}

#[test]
fn designated_mention_forms_are_sanctioned_even_when_a_twin_shares_them() {
    let jobs = northlight();
    let e003 = jobs.iter().find(|j| j.spec.email_id == "E003").unwrap();
    assert!(
        !e003
            .spec
            .forbidden_aliases
            .iter()
            .any(|f| f.surface == "Bob Reyes"),
        "E003 must mention P12 as Bob Reyes; the twin's identical form is sanctioned here"
    );
    let e004 = jobs.iter().find(|j| j.spec.email_id == "E004").unwrap();
    assert!(
        e004.spec
            .forbidden_aliases
            .iter()
            .any(|f| f.surface == "Bob Reyes"),
        "an email designating neither Bob must still forbid the name"
    );
}

#[test]
fn pinned_display_containing_a_forbidden_surface_does_not_self_incriminate() {
    let jobs = northlight();
    let e018 = jobs.iter().find(|j| j.spec.email_id == "E018").unwrap();
    assert!(e018
        .spec
        .aliases
        .iter()
        .any(|d| d.display == "Dr Olivier Girard"));
    assert!(e018
        .spec
        .forbidden_aliases
        .iter()
        .any(|f| f.surface == "Olivier Girard"));
    let envelope = BodyEnvelope {
        subject: "Signature block clarification".into(),
        body: "Sarah — could you confirm the attached figure before Friday? Dr Olivier Girard will sign off on the final version.".into(),
        signature: Some("Sarah Chen".into()),
    };
    assert!(
        !validate_email(e018, &envelope)
            .iter()
            .any(|f| f.check == "forbidden-alias"),
        "using the pinned display must not trip the bare form it contains"
    );
    let bare = BodyEnvelope {
        subject: "Signature block clarification".into(),
        body: "Olivier Girard will sign off on the final version.".into(),
        signature: None,
    };
    assert!(
        validate_email(e018, &bare)
            .iter()
            .any(|f| f.check == "forbidden-alias" && f.message.contains("Olivier Girard")),
        "the bare form outside the pinned display must still fail"
    );
}

const DATE_FIXTURE: &str = r#"
meta:
  scenario_id: date-fixture
  title: "Date relation fixture"
  seed: 21
  span: {start: 2025-06-01, end: 2025-07-01}
  calibration:
    automated_share: {min: 0.0, max: 1.0}
    top10_sender_share: {min: 0.0, max: 1.0}
    senders_appearing_once: {min: 0.0, max: 1.0}
    singleton_thread_share: {min: 0.0, max: 1.0}
    min_span_months: 1
    french_thread_min: 0
    per_class_floor: {personal: 0, newsletter: 0, transactional: 0, notification: 0, calendar: 0, automated: 0}
  taxonomy: [personal]
  flags: []
cast:
  people:
    - id: P01
      canonical: {name: "Sarah Chen", organization: null, role: "director"}
      addresses: ["sarah@studio.example"]
      aliases:
        - {form: "Sarah Chen", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P02
      canonical: {name: "Marc Tremblay", organization: null, role: "owner"}
      addresses: ["marc@cafe.example"]
      aliases:
        - {form: "Marc Tremblay", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
  organizations: []
personas: []
timeline:
  events:
    - id: EV1
      date: 2025-06-10
      description: "Review call"
      key: null
    - id: EVX
      date: 2025-06-20
      description: "Unrelated later event"
      key: null
matters: []
threads:
  - id: T1
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E1]
    structure: null
  - id: T2
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E2]
    structure: null
  - id: T3
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E3]
    structure: null
emails:
  - id: E1
    thread: T1
    date: 2025-06-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: [EV1]
    value_refs: []
    mentions: []
    notes: "Today anchor."
  - id: E2
    thread: T2
    date: 2025-06-10T10:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: []
    value_refs:
      - {thread: T2, key: deadline, position: 0}
    mentions: []
    notes: "Past deadline."
  - id: E3
    thread: T3
    date: 2025-06-10T11:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: []
    value_refs:
      - {thread: T3, key: deadline, position: 0}
    mentions: []
    notes: "Future deadline."
value_tables:
  - thread: T2
    key: deadline
    positions:
      - {position: 0, value: "2025-06-01"}
  - thread: T3
    key: deadline
    positions:
      - {position: 0, value: "2025-06-20"}
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 1.0}
  greeting_families: [hi_first]
  signoff_families: [thanks]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

fn date_fixture() -> Vec<EmailJob> {
    let world = parse_world(DATE_FIXTURE).unwrap();
    compile(&world)
}

fn e1_job() -> EmailJob {
    let mut j = job(&date_fixture(), "E1").clone();
    j.spec
        .required
        .retain(|anchor| !matches!(anchor, Anchor::EventDate { .. } | Anchor::Value { .. }));
    j.spec.forbidden.clear();
    j
}

#[test]
fn date_relation_guidance_states_today_past_and_future_with_deadline_suffix() {
    let jobs = date_fixture();
    let e1 = job(&jobs, "E1");
    assert!(
        e1.spec
            .body_guidance
            .iter()
            .any(|line| line == "2025-06-10 is TODAY relative to this email"),
        "{:?}",
        e1.spec.body_guidance
    );
    let e2 = job(&jobs, "E2");
    assert!(
        e2.spec.body_guidance.iter().any(|line| line
            == "2025-06-01 is 9 days BEFORE this email — it already happened; use past tense; treat it as passed/overdue or discuss its change; do not propose it as future"),
        "{:?}",
        e2.spec.body_guidance
    );
    let e3 = job(&jobs, "E3");
    assert!(
        e3.spec
            .body_guidance
            .iter()
            .any(|line| line
                == "2025-06-20 is 10 days AFTER this email — discuss it as upcoming/future"),
        "{:?}",
        e3.spec.body_guidance
    );
}

#[test]
fn own_required_dates_are_never_minted_as_forbidden_event_dates() {
    let jobs = date_fixture();
    let e1 = job(&jobs, "E1");
    assert!(
        e1.spec.forbidden.iter().any(
            |anchor| matches!(anchor, Anchor::EventDate { event_id, date }
                if event_id == "EVX" && *date == NaiveDate::from_ymd_opt(2025, 6, 20).unwrap())
        ),
        "E1 does not require 2025-06-20, so EVX stays forbidden: {:?}",
        e1.spec.forbidden
    );
    let e3 = job(&jobs, "E3");
    assert!(
        !e3.spec
            .forbidden
            .iter()
            .any(|anchor| matches!(anchor, Anchor::EventDate { date, .. }
                if *date == NaiveDate::from_ymd_opt(2025, 6, 20).unwrap())),
        "E3's own required deadline shares EVX's date; a required date cannot also be a leak: {:?}",
        e3.spec.forbidden
    );

    let body = "Hi Sarah,\n\nThe 20 June 2025 deadline holds for the print run, so I will send the final files a week ahead of it and keep the proofing window open until then. Nothing else changed on the schedule this week, and the studio can plan around the delivery as we agreed at kickoff.\n\nMarc";
    let findings = validate_email(e3, &envelope("Print deadline", body, None));
    assert!(
        !findings
            .iter()
            .any(|f| f.check == "forbidden-event-date" || f.check == "anchor-value"),
        "stating the own deadline in prose satisfies the anchor without tripping EVX: {findings:?}"
    );
}

#[test]
fn forbidden_scan_catches_us_order_and_bare_month_day_leaks() {
    let base = e1_job();
    let body_with = |tail: &str| {
        format!("Hi Marc,\n\nQuick note before the review call on 10 June 2025: I have the agenda drafted and will circulate it tomorrow morning so we can keep the whole hour for the open questions about the spring campaign.\n\n{tail}")
    };

    let mut us_order = base.clone();
    us_order.spec.forbidden.push(Anchor::EventDate {
        event_id: "EV-later".to_string(),
        date: NaiveDate::from_ymd_opt(2026, 3, 27).unwrap(),
    });
    let findings = validate_email(
        &us_order,
        &envelope(
            "Review prep",
            &body_with("We can reconvene on March 27, 2026."),
            None,
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "forbidden-event-date" && f.message.contains("2026-03-27")),
        "{findings:?}"
    );

    let mut month_day = base.clone();
    month_day.spec.forbidden.push(Anchor::EventDate {
        event_id: "EV-later".to_string(),
        date: NaiveDate::from_ymd_opt(2026, 3, 27).unwrap(),
    });
    let findings = validate_email(
        &month_day,
        &envelope(
            "Review prep",
            &body_with("We can reconvene on 27 Mar."),
            None,
        ),
    );
    assert!(
        findings.iter().any(|f| f.check == "forbidden-event-date"),
        "the year-less abbreviation still leaks the post-horizon date: {findings:?}"
    );

    let mut value_leak = base;
    value_leak.spec.forbidden.push(Anchor::Value {
        key: "deadline".to_string(),
        thread: "T9".to_string(),
        exact: "2026-01-06".to_string(),
    });
    let findings = validate_email(
        &value_leak,
        &envelope(
            "Review prep",
            &body_with("He mentioned the new deadline is January 6."),
            None,
        ),
    );
    assert!(
        findings.iter().any(|f| f.check == "forbidden-value"),
        "a future value leaked as a bare month-day no longer escapes: {findings:?}"
    );
}

#[test]
fn iso_date_ban_fires_on_human_mail_but_not_on_machine_mail() {
    let mut personal = clean_e001();
    personal.body = personal.body.replace("1 March 2025", "2025-03-01");
    let findings = validate_email(&e001_job(), &personal);
    assert!(
        findings.iter().any(|f| f.check == "date-iso-prose"
            && f.severity == Severity::Error
            && f.message.contains("2025-03-01")
            && f.message.contains("1 March 2025")),
        "{findings:?}"
    );
    let mut longer_run = clean_e001();
    longer_run.body = longer_run.body.replace("1 March 2025", "12025-03-011");
    let findings = validate_email(&e001_job(), &longer_run);
    assert!(
        !findings.iter().any(|f| f.check == "date-iso-prose"),
        "a digit run is not a standalone ISO date: {findings:?}"
    );

    let e011 = job(&minimal(), "E011").clone();
    let machine_body = "Meridian Bank processed your wire transfer on 2025-03-10 under the new noon cutoff. This confirmation is the receipt of record for the transaction, and the footer below restates the reference numbers for your files.";
    let findings = validate_email(&e011, &envelope("Wire confirmation", machine_body, None));
    assert!(
        !findings.iter().any(|f| f.check == "date-iso-prose"),
        "machine-generated mail may carry ISO dates: {findings:?}"
    );
}

#[test]
fn bare_month_day_does_not_satisfy_a_required_human_anchor() {
    let mut j = e1_job();
    j.spec.required.push(Anchor::EventDate {
        event_id: "EV1".to_string(),
        date: NaiveDate::from_ymd_opt(2025, 6, 10).unwrap(),
    });
    let body = "Hi Marc,\n\nThe review call lands on June 10 and should take under an hour. I have the agenda drafted and will circulate it tomorrow morning so we can keep the whole time for open questions about the spring campaign materials.\n\nSarah";
    let findings = validate_email(&j, &envelope("Review prep", body, None));
    assert!(
        findings
            .iter()
            .any(|f| f.check == "anchor-event-date" && f.message.contains("2025-06-10")),
        "year-less mentions are forbidden-scan shapes, not anchor shapes: {findings:?}"
    );
}

#[test]
fn pinned_subjects_must_match_exactly_with_reply_prefixes_only_on_replies() {
    let jobs = minimal();
    let e008 = job(&jobs, "E008");
    assert_eq!(e008.spec.subject_pinned.as_deref(), Some("RE: Meeting"));
    assert_eq!(
        e008.spec.subject_brief,
        "Subject pinned by the world: use EXACTLY \"RE: Meeting\""
    );
    let body = "Hi Devi,\n\nBoth matters now carry their updated status lines after this morning's review pass. The rebrand checklist is current through the signage milestone, and the studio ops ledger reflects the latest invoice dates we reconciled together. Nothing is pending on my side before the weekend, so we can pick the remaining questions up on Monday when the studio reopens.\n\nSarah";

    let findings = validate_email(e008, &envelope("RE: Meeting", body, None));
    assert!(
        !findings.iter().any(|f| f.check == "subject-pinned"),
        "{findings:?}"
    );
    let findings = validate_email(e008, &envelope("Meeting notes", body, None));
    assert!(
        findings.iter().any(|f| f.check == "subject-pinned"
            && f.severity == Severity::Error
            && f.message.contains("\"RE: Meeting\"")),
        "{findings:?}"
    );
    let findings = validate_email(e008, &envelope("Re: RE: Meeting", body, None));
    assert!(
        findings.iter().any(|f| f.check == "subject-pinned"),
        "a thread root takes the pinned subject verbatim, prefixes included: {findings:?}"
    );

    let mut reply = e008.clone();
    reply.spec.position_in_thread = 1;
    for subject in ["Re: RE: Meeting", "Fwd: RE: Meeting", "re: RE: Meeting"] {
        let findings = validate_email(&reply, &envelope(subject, body, None));
        assert!(
            !findings.iter().any(|f| f.check == "subject-pinned"),
            "{subject} is legal on a reply: {findings:?}"
        );
    }
    let findings = validate_email(&reply, &envelope("Re: meeting notes", body, None));
    assert!(
        findings
            .iter()
            .any(|f| f.check == "subject-pinned" && f.message.contains("RE: Meeting")),
        "{findings:?}"
    );
}

#[test]
fn cold_machine_mail_rejects_greetings_and_signoffs_but_ooo_stays_human() {
    let jobs = minimal();
    let e019 = job(&jobs, "E019");
    assert!(e019.spec.cold_shape, "the DSN wrapper is cold");
    assert!(
        e019.spec
            .body_guidance
            .iter()
            .any(|line| line.starts_with("Machine text only:")),
        "{:?}",
        e019.spec.body_guidance
    );

    let machine_body = "This is a delivery-status notification.\n\nThe attached message could not be delivered to one or more recipients. The destination address rejected the transfer with a permanent error, so the original message will not be retried by the mail system.";
    let findings = validate_email(
        e019,
        &envelope("Delivery status notification", machine_body, None),
    );
    assert!(
        !findings.iter().any(|f| f.check == "cold-shape"),
        "{findings:?}"
    );

    let greeted = "Hello Sarah Chen,\n\nThis is a delivery-status notification for a message that could not be delivered. The destination mailbox rejected the transfer with a permanent error and no retry will be attempted by the system.";
    let findings = validate_email(
        e019,
        &envelope("Delivery status notification", greeted, None),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "cold-shape" && f.message.contains("Hello Sarah Chen,")),
        "{findings:?}"
    );

    let signed = format!("{machine_body}\n\nThanks,");
    let findings = validate_email(
        e019,
        &envelope("Delivery status notification", &signed, None),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "cold-shape" && f.message.contains("Thanks,")),
        "{findings:?}"
    );

    let e015 = job(&jobs, "E015");
    assert!(
        !e015.spec.cold_shape,
        "an OOO autoreply keeps its human tone"
    );
    let ooo = "Hello,\n\nI am out of the studio until Monday and will answer your message when I am back. Anything urgent can go to Sarah, who is covering the desk for the rest of the week and holds all the keys to the project archive.\n\nThanks,";
    let findings = validate_email(e015, &envelope("Away from the studio", ooo, None));
    assert!(
        !findings.iter().any(|f| f.check == "cold-shape"),
        "{findings:?}"
    );

    let e017 = job(&jobs, "E017");
    assert!(e017.spec.cold_shape, "OTP mail is cold");
}

#[test]
fn newsletters_pin_issue_numbers_and_their_own_list_address() {
    let jobs = minimal();
    let e012 = job(&jobs, "E012");
    assert_eq!(e012.spec.newsletter_issue, Some(1));
    assert!(
        e012.spec.body_guidance.iter().any(|line| line
            == "This is issue #1 of this sender's bulletin; issue numbers increase over time."),
        "{:?}",
        e012.spec.body_guidance
    );
    assert!(
        e012.spec
            .body_guidance
            .iter()
            .any(|line| line
                .contains("this sender's own list address hello-list@fieldnotes.example")),
        "{:?}",
        e012.spec.body_guidance
    );
    let e018 = job(&jobs, "E018");
    assert_eq!(
        e018.spec.newsletter_issue,
        Some(1),
        "E011/E013 share the address but are not newsletters"
    );

    let good = "Issue #1 of Fieldnotes Weekly: slow craft in a fast season.\n\nThis first bulletin from the editor desk covers the small studios we visited this month, the tools that survived the workshop shelf, and one recipe worth your weekend. Jean Perron sets the tone in the opening essay, arguing that a slower cadence produces work that ages better than anything chased against a deadline.\n\nThree links worth your time: a profile of a letterpress shop that still sets type by hand, a field guide to paper stock for short runs, and a short interview with a bookbinder who restores ledgers for family archives.\n\nThe reading list grows with every issue, and back numbers arrive as this bulletin settles into its rhythm.\n\nFieldnotes Weekly · hello@fieldnotes.example\nUnsubscribe: hello-list@fieldnotes.example";
    let findings = validate_email(e012, &envelope("Fieldnotes Weekly #1", good, None));
    assert!(
        !findings
            .iter()
            .any(|f| f.check == "newsletter-issue" || f.check == "newsletter-list-address"),
        "{findings:?}"
    );

    let wrong_issue = good.replacen("Issue #1", "Issue #2", 1);
    let findings = validate_email(e012, &envelope("Fieldnotes Weekly #2", &wrong_issue, None));
    assert!(
        findings
            .iter()
            .any(|f| f.check == "newsletter-issue" && f.message.contains("issue #1")),
        "{findings:?}"
    );

    let foreign_list = good.replace(
        "hello-list@fieldnotes.example",
        "meridian-list@bank.example",
    );
    let findings = validate_email(e012, &envelope("Fieldnotes Weekly #1", &foreign_list, None));
    assert!(
        findings.iter().any(|f| f.check == "newsletter-list-address"
            && f.message.contains("meridian-list@bank.example")
            && f.message.contains("hello-list@fieldnotes.example")),
        "{findings:?}"
    );
}

#[test]
fn subject_brief_takes_only_the_content_clause_of_notes() {
    let jobs = minimal();
    assert_eq!(
        job(&jobs, "E001").spec.subject_brief,
        "Kickoff follow-up",
        "the clause after ';' is eval intent"
    );
    assert_eq!(
        job(&jobs, "E002").spec.subject_brief,
        "Reply acknowledging the moved deadline"
    );
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    let northlight = compile(&world);
    let note = world
        .emails
        .iter()
        .find(|email| email.id == "E057")
        .and_then(|email| email.notes.as_deref())
        .unwrap_or_default();
    let expected: String = note
        .split(';')
        .next()
        .unwrap_or(note)
        .split('.')
        .next()
        .unwrap_or_default()
        .to_string();
    assert_eq!(job(&northlight, "E057").spec.subject_brief, expected.trim());
    let spam_note = world
        .emails
        .iter()
        .find(|email| email.id == "E026")
        .and_then(|email| email.notes.as_deref())
        .unwrap_or_default();
    let spam_expected: String = spam_note
        .split(';')
        .next()
        .unwrap_or(spam_note)
        .split('.')
        .next()
        .unwrap_or_default()
        .to_string();
    assert_eq!(
        job(&northlight, "E026").spec.subject_brief,
        spam_expected.trim(),
        "notes without a ';' cut at the first sentence"
    );
}
