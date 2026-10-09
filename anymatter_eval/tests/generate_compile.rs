use anymatter_eval::generate::{
    bare_month_day_forms, compile, prose_dates, validate_email, Anchor, BodyEnvelope, EmailJob,
    ForbiddenReason, OtpDirective, ParticipantRole, Severity, GENERATOR_VINTAGE,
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
      - {position: 0, value: {kind: date, date: "2025-01-15"}}
      - {position: 1, value: {kind: date, date: "2025-01-25"}}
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

const E001_BODY: &str = "Hi Marc Tremblay,\n\nGreat kickoff on 1 March 2025. The rebrand work for Halcyon Café now has a clear schedule: I will send the first mark explorations next week ahead of the 20 March 2025 deadline, Devi will follow with palette variants, and the staging preview comes after that. Does the timeline work for you and the café team? If anything looks tight, say so soon and we will adjust the plan together before the design work starts.\n\nThanks,";

fn e001_job() -> EmailJob {
    job(&minimal(), "E001").clone()
}

fn clean_e001() -> BodyEnvelope {
    envelope(
        "Kickoff follow-up for the rebrand",
        E001_BODY,
        Some("S. Chen"),
    )
}

#[test]
fn northlight_world_compiles_into_the_frozen_job_set_deterministically() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    let jobs = compile(&world);
    assert_eq!(jobs.len(), 175, "one job per frozen email");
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
    let with_attachment = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nThe terms are in invoice.zip.\n\nThanks,",
    );
    cases.push((
        "attachment named in body passes",
        attachment.clone(),
        envelope(
            "Kickoff follow-up for the rebrand",
            &with_attachment,
            Some("S. Chen"),
        ),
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
    scars.body = scars.body.replace(
        "\n\nThanks,",
        "\nNo scars from the old brand at all.\n\nThanks,",
    );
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
    let leaked_value = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nWe already set the new date as 2031-01-01.\n\nThanks,",
    );
    cases.push((
        "future value revealed fails",
        future_value,
        envelope(
            "Kickoff follow-up for the rebrand",
            &leaked_value,
            Some("S. Chen"),
        ),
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
    let leaked_event = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nWe can reconvene on 1 April 2025.\n\nThanks,",
    );
    cases.push((
        "post-horizon event in prose fails",
        future_event,
        envelope(
            "Kickoff follow-up for the rebrand",
            &leaked_event,
            Some("S. Chen"),
        ),
        Expect::Finding(
            "forbidden-event-date",
            Severity::Error,
            "2025-04-01".to_string(),
        ),
    ));

    let mut synthetic = clean_e001();
    synthetic.body = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nThis synthetic scenario doubles as a benchmark for the team.\n\nThanks,",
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
    ai_body.body = E001_BODY.replace("\n\nThanks,", "\n\nThe AI draft was rejected.\n\nThanks,");
    cases.push((
        "case-sensitive AI leaks",
        e001_job(),
        ai_body,
        Expect::Finding("meta-leak", Severity::Error, "AI".to_string()),
    ));
    let mut said_body = clean_e001();
    said_body.body = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nHe said hello to the café team.\n\nThanks,",
    );
    cases.push((
        "the word said does not trip the AI scan",
        e001_job(),
        said_body.clone(),
        Expect::Clean,
    ));

    let mut llm_body = clean_e001();
    llm_body.body = E001_BODY.replace("\n\nThanks,", "\n\nAn llm drafted this once.\n\nThanks,");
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
    let french = "Bonjour Sarah Chen,\n\nJe vous écris pour le budget du café. Nous pouvons garder le budget tel quel, mais j'aurais besoin de la facture avant la fin du mois, comme convenu ensemble. Merci encore pour votre patience, et dites-moi si vous préférez que nous en parlions par téléphone cette semaine.\n\nMerci,";
    cases.push((
        "French body with function words passes",
        e010,
        envelope("Le budget du café", french, None),
        Expect::Clean,
    ));

    let short = "Marc Tremblay, kickoff 1 March 2025 for Halcyon Café. Regards, S. Chen";
    cases.push((
        "far-under-slot body warns on style",
        e001_job(),
        envelope("Kickoff follow-up for the rebrand", short, None),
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
    let findings = validate_email(
        &job,
        &envelope("Kickoff follow-up for the rebrand", "   ", Some("S. Chen")),
    );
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
fn forbidden_forms_split_by_case_sensitivity_and_precision() {
    let date = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
    assert_eq!(prose_dates(date).len(), 9, "year-bearing leak shapes");
    let bare = bare_month_day_forms(date);
    assert_eq!(
        bare,
        vec![
            "March 10".to_string(),
            "10 March".to_string(),
            "Mar 10".to_string(),
            "10 Mar".to_string(),
        ]
    );
    let september = bare_month_day_forms(NaiveDate::from_ymd_opt(2026, 9, 11).unwrap());
    assert_eq!(september.len(), 6, "September gains the Sept forms");
    assert!(september.contains(&"Sept 11".to_string()));
    assert!(september.contains(&"11 Sept".to_string()));
    assert!(
        !prose_dates(date).contains(&"March 10".to_string()),
        "required value anchors never accept the year-less forms"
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
        .any(|d| d.display == "M. Olivier Girard"));
    assert!(e018
        .spec
        .forbidden_aliases
        .iter()
        .any(|f| f.surface == "Olivier Girard"));
    let envelope = BodyEnvelope {
        subject: "Signature block clarification".into(),
        body: "Sarah — could you confirm the attached figure before Friday? M. Olivier Girard will sign off on the final version.".into(),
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
      - {position: 0, value: {kind: date, date: "2025-06-01"}}
  - thread: T3
    key: deadline
    positions:
      - {position: 0, value: {kind: date, date: "2025-06-20"}}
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
fn bare_month_day_satisfies_event_anchors_but_never_value_anchors() {
    let mut event_job = e1_job();
    event_job.spec.required.push(Anchor::EventDate {
        event_id: "EV1".to_string(),
        date: NaiveDate::from_ymd_opt(2025, 6, 10).unwrap(),
    });
    let body = "Hi Marc,\n\nThe review call lands on June 10 and should take under an hour. I have the agenda drafted and will circulate it tomorrow morning so we can keep the whole time for open questions about the spring campaign materials.\n\nSarah";
    let findings = validate_email(&event_job, &envelope("Review prep", body, None));
    assert!(
        !findings.iter().any(|f| f.check == "anchor-event-date"),
        "the bare month and day satisfy an event-date anchor: {findings:?}"
    );

    let mut value_job = e1_job();
    value_job.spec.required.push(Anchor::Value {
        key: "deadline".to_string(),
        thread: "T1".to_string(),
        exact: "2025-06-10".to_string(),
    });
    let findings = validate_email(&value_job, &envelope("Review prep", body, None));
    assert!(
        findings
            .iter()
            .any(|f| f.check == "anchor-value" && f.message.contains("2025-06-10")),
        "value anchors are the eval's ground truth and keep full precision: {findings:?}"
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

    // The runner-pinned form: the pin itself starts with Re: and the
    // envelope reproduces it exactly, so the check passes by
    // construction; dropping the prefix is a defect.
    let mut runner_pinned = e008.clone();
    runner_pinned.spec.subject_pinned = Some("Re: RE: Meeting".to_string());
    let findings = validate_email(&runner_pinned, &envelope("Re: RE: Meeting", body, None));
    assert!(
        !findings.iter().any(|f| f.check == "subject-pinned"),
        "{findings:?}"
    );
    let findings = validate_email(&runner_pinned, &envelope("RE: Meeting", body, None));
    assert!(
        findings.iter().any(|f| f.check == "subject-pinned"),
        "a reply pinned to the Re: form must not drop the prefix: {findings:?}"
    );
}

const THREAD_PIN_FIXTURE: &str = r#"
meta:
  scenario_id: thread-pin-fixture
  title: "Thread pin fixture"
  seed: 23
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
  events: []
matters: []
threads:
  - id: T91
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E91, E92]
    structure:
      - {email: E92, parent: E91, omit_references: false}
  - id: T92
    kind: chain
    subject_pinned: Planning meeting Thursday
    collides_with: null
    emails: [E94, E95]
    structure:
      - {email: E95, parent: E94, omit_references: false}
  - id: T93
    kind: chain
    subject_pinned: "Re: Re: Status sync"
    collides_with: null
    emails: [E96, E97]
    structure:
      - {email: E97, parent: E96, omit_references: false}
  - id: T94
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E98]
    structure: null
  - id: T95
    kind: chain
    subject_pinned: Planning meeting Thursday
    collides_with: null
    emails: [E99, E100]
    structure:
      - {email: E100, parent: E99, omit_references: false}
emails:
  - id: E91
    thread: T91
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Opens the unpinned chain."
  - id: E92
    thread: T91
    date: 2025-01-11T09:00:00Z
    class: notification
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Posts an automated status inside the unpinned chain."
  - id: E94
    thread: T92
    date: 2025-01-10T10:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Opens the pinned chain."
  - id: E95
    thread: T92
    date: 2025-01-11T10:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hello_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "Replies inside the pinned chain."
  - id: E96
    thread: T93
    date: 2025-01-10T11:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Opens the stacked-prefix pin chain."
  - id: E97
    thread: T93
    date: 2025-01-11T11:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hello_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "Replies under a stacked-prefix pin."
  - id: E98
    thread: T94
    date: 2025-01-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "A standalone original on its own subject."
  - id: E99
    thread: T95
    date: 2025-01-12T10:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Opens the pinned chain that gets an automated reply."
  - id: E100
    thread: T95
    date: 2025-01-13T10:00:00Z
    class: notification
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Posts an automated status inside the pinned chain."
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 0.5, neutral: 0.5}
  greeting_families: [hi_first, hello_first, none]
  signoff_families: [thanks, best, none]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

fn thread_pin_fixture() -> Vec<EmailJob> {
    let world = parse_world(THREAD_PIN_FIXTURE).unwrap();
    compile(&world)
}

#[test]
fn thread_pins_propagate_to_replies_and_originals_stay_unpinned() {
    let jobs = thread_pin_fixture();

    // An unpinned thread pins nothing at compile time — not even an
    // automated reply, which keeps its class-shaped brief. The runner
    // pins these from the opener's generated subject.
    assert_eq!(job(&jobs, "E91").spec.subject_pinned, None);
    assert_eq!(job(&jobs, "E92").spec.subject_pinned, None);
    assert_eq!(
        job(&jobs, "E92").spec.subject_brief,
        "a brief system notice naming the event"
    );

    // A thread-level pin: the opener keeps it verbatim, the reply
    // carries it with Re: applied exactly once.
    assert_eq!(
        job(&jobs, "E94").spec.subject_pinned.as_deref(),
        Some("Planning meeting Thursday")
    );
    assert_eq!(
        job(&jobs, "E94").spec.subject_brief,
        "Subject pinned by the world: use EXACTLY \"Planning meeting Thursday\""
    );
    assert_eq!(
        job(&jobs, "E95").spec.subject_pinned.as_deref(),
        Some("Re: Planning meeting Thursday")
    );
    assert_eq!(
        job(&jobs, "E95").spec.subject_brief,
        "Subject pinned by the world: use EXACTLY \"Re: Planning meeting Thursday\""
    );

    // Prefix stacking collapses: the reply prefix is applied once over
    // the parent's base subject.
    assert_eq!(
        job(&jobs, "E96").spec.subject_pinned.as_deref(),
        Some("Re: Re: Status sync")
    );
    assert_eq!(
        job(&jobs, "E97").spec.subject_pinned.as_deref(),
        Some("Re: Status sync")
    );

    // Standalone originals are untouched.
    assert_eq!(job(&jobs, "E98").spec.subject_pinned, None);

    // An automated in-thread reply short-circuits to the pin instead
    // of its class-shaped brief, matching real machine replies.
    assert_eq!(
        job(&jobs, "E100").spec.subject_brief,
        "Subject pinned by the world: use EXACTLY \"Re: Planning meeting Thursday\""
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
        e012.spec.body_guidance.iter().any(|line| {
            line
            == "This is issue #1 of Fieldnotes Weekly's bulletin; issue numbers increase over time."
        }),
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
}

const SUBJECT_WORLD: &str = r#"
meta:
  scenario_id: subject-fixture
  title: "Subject brief fixture"
  seed: 31
  span: {start: 2025-01-01, end: 2025-03-01}
  calibration:
    automated_share: {min: 0.0, max: 1.0}
    top10_sender_share: {min: 0.0, max: 1.0}
    senders_appearing_once: {min: 0.0, max: 1.0}
    singleton_thread_share: {min: 0.0, max: 1.0}
    min_span_months: 1
    french_thread_min: 0
    per_class_floor: {personal: 0, newsletter: 0, transactional: 0, notification: 0, calendar: 0, automated: 0}
  taxonomy: [personal, newsletter, transactional, notification, automated]
  flags: [is_otp]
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
  organizations:
    - id: O01
      name: "Fieldnotes Weekly"
      domain: fieldnotes.example
      addresses: ["news@fieldnotes.example", "bureau@fieldnotes.example"]
      aliases:
        - {form: "Fieldnotes", kind: display_name, emails: []}
    - id: O02
      name: "Northbeam"
      domain: northbeam.example
      addresses: ["no-reply@northbeam.example"]
    - id: O03
      name: "Meridian Bank"
      domain: meridian.example
      addresses: ["mailer-daemon@meridian.example"]
personas: []
timeline:
  events: []
matters:
  - id: M01
    name: "Halcyon rebrand"
    summary: "Café rebrand tracking."
    emails:
      - {email: E10, primary: true}
    threads: [T02]
threads:
  - id: T01
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E10]
    structure: null
  - id: T02
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E11]
    structure: null
  - id: T03
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E12]
    structure: null
  - id: T04
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E13]
    structure: null
  - id: T05
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E14]
    structure: null
  - id: T06
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E15]
    structure: null
  - id: T07
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E16]
    structure: null
  - id: T08
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E17]
    structure: null
  - id: T09
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E18]
    structure: null
  - id: T10
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E19]
    structure: null
  - id: T11
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E20]
    structure: null
  - id: T12
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E21]
    structure: null
  - id: T13
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E22]
    structure: null
  - id: T14
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E23]
    structure: null
  - id: T15
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E24, E25]
    structure:
      - {email: E25, parent: E24, omit_references: false}
emails:
  - id: E10
    thread: T01
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Question about the palette variants; mirroring the plan"
  - id: E11
    thread: T02
    date: 2025-01-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    evidence: name
    notes: "Courriel dans un fil en français; filler"
  - id: E12
    thread: T03
    date: 2025-01-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "; intent only"
  - id: E13
    thread: T04
    date: 2025-01-13T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Note __CLAUSE__ here; rest is intent"
  - id: E14
    thread: T05
    date: 2025-01-14T07:00:00Z
    class: newsletter
    flags: {is_mailing_list: true, is_otp: false, spam: false}
    sender: {person: null, organization: O01, alias: "Fieldnotes Weekly", address: "news@fieldnotes.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [160, 240], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Bulletin from the news desk."
  - id: E15
    thread: T06
    date: 2025-01-21T07:00:00Z
    class: newsletter
    flags: {is_mailing_list: true, is_otp: false, spam: false}
    sender: {person: null, organization: O01, alias: "Fieldnotes Weekly", address: "bureau@fieldnotes.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [160, 240], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Bulletin from the bureau desk."
  - id: E16
    thread: T07
    date: 2025-01-28T07:00:00Z
    class: newsletter
    flags: {is_mailing_list: true, is_otp: false, spam: false}
    sender: {person: null, organization: O01, alias: "Fieldnotes Weekly", address: "news@fieldnotes.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [160, 240], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Bulletin from the news desk again."
  - id: E17
    thread: T08
    date: 2025-02-01T08:00:00Z
    class: transactional
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: null, organization: O02, alias: "Northbeam", address: "no-reply@northbeam.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [45, 70], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Purchase confirmation."
  - id: E18
    thread: T09
    date: 2025-02-02T08:00:00Z
    class: transactional
    flags: {is_mailing_list: false, is_otp: true, spam: false}
    sender: {person: null, organization: O02, alias: "Northbeam", address: "no-reply@northbeam.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [20, 35], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    otp: {format: digits6, placement: subject}
    notes: "Login code."
  - id: E19
    thread: T10
    date: 2025-02-03T08:00:00Z
    class: automated
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: null, organization: O03, alias: "Meridian Bank", address: "mailer-daemon@meridian.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [90, 130], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "DSN bounce."
  - id: E20
    thread: T11
    date: 2025-02-04T08:00:00Z
    class: automated
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [25, 35], formality: formal, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "OOO autoreply until Monday."
  - id: E21
    thread: T12
    date: 2025-02-05T08:00:00Z
    class: notification
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: null, organization: O02, alias: "Northbeam", address: "no-reply@northbeam.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [45, 70], formality: neutral, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Mention notice."
  - id: E22
    thread: T13
    date: 2025-02-06T08:00:00Z
    class: automated
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: null, organization: O02, alias: "Northbeam", address: "no-reply@northbeam.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [45, 70], formality: neutral, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "Service notice."
  - id: E23
    thread: T14
    date: 2025-02-07T08:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: fr
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: bonjour, signoff_family: merci, typo_budget: 0, phone_sent: false}
    notes: "Le suivi du budget"
  - id: E24
    thread: T15
    date: 2025-02-08T08:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    notes: "Opening note about the frame order"
  - id: E25
    thread: T15
    date: 2025-02-09T08:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "Thanks for the update"
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 0.6, neutral: 0.2, formal: 0.2}
  greeting_families: [hi_first, none, bonjour]
  signoff_families: [thanks, best, none, merci]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

fn subject_jobs() -> Vec<EmailJob> {
    let world = parse_world(SUBJECT_WORLD).unwrap();
    compile(&world)
}

fn subject_job_with_clause(clause: &str) -> EmailJob {
    let world = parse_world(&SUBJECT_WORLD.replace("__CLAUSE__", clause)).unwrap();
    let jobs = compile(&world);
    job(&jobs, "E13").clone()
}

#[test]
fn personal_subject_briefs_keep_clean_clauses_and_fall_back_on_annotation() {
    let jobs = subject_jobs();
    assert_eq!(
        job(&jobs, "E10").spec.subject_brief,
        "Question about the palette variants",
        "a clean content clause stays the brief"
    );
    assert_eq!(
        job(&jobs, "E11").spec.subject_brief,
        "a short note about Halcyon rebrand",
        "an annotation clause falls back to the email's first linked matter when the evidence is the name"
    );
    let content_world =
        parse_world(&SUBJECT_WORLD.replace("evidence: name", "evidence: content")).unwrap();
    assert_eq!(
        job(&compile(&content_world), "E11").spec.subject_brief,
        "a short note about the Café rebrand tracking work",
        "content evidence refers to the work's substance, never the matter name"
    );
    let chain_world =
        parse_world(&SUBJECT_WORLD.replace("evidence: name", "evidence: chain")).unwrap();
    assert_eq!(
        job(&compile(&chain_world), "E11").spec.subject_brief,
        "a short follow-up note in an ongoing thread",
        "chain evidence keeps the subject to a plain follow-up"
    );
    assert_eq!(
        job(&jobs, "E12").spec.subject_brief,
        "a short personal note",
        "an empty clause (note like '; intent only') uses the bare fallback"
    );
}

#[test]
fn annotation_clause_sniff_covers_every_vocabulary_class() {
    let tainted = [
        "personal",
        "newsletter",
        "transactional",
        "notification",
        "calendar",
        "automated",
        "spam",
        "phishing",
        "pourriel",
        "otp",
        "dsn",
        "bec",
        "OTP",
        "français",
        "french",
        "courriel dans un fil",
        "owner",
        "propriétaire",
        "inbox owner",
        "T12",
        "EV07",
        "PER03",
        "eval",
        "test",
        "vérifie",
        "mirrored",
        "trap",
        "stress",
        "classification",
    ];
    for clause in tainted {
        assert_eq!(
            subject_job_with_clause(clause).spec.subject_brief,
            "a short personal note",
            "'{clause}' is annotation vocabulary and must discard the clause"
        );
    }
    assert_eq!(
        subject_job_with_clause("kiln").spec.subject_brief,
        "Note kiln here",
        "ordinary content words keep the clause"
    );
}

#[test]
fn automated_subject_briefs_derive_from_the_class() {
    let jobs = subject_jobs();
    assert_eq!(
        job(&jobs, "E14").spec.subject_brief,
        "issue #1 of Fieldnotes Weekly's bulletin"
    );
    assert_eq!(
        job(&jobs, "E17").spec.subject_brief,
        "receipt or confirmation naming the concrete thing"
    );
    assert_eq!(
        job(&jobs, "E18").spec.subject_brief,
        "a short verification-code notice (subject names the code's purpose)"
    );
    assert_eq!(
        job(&jobs, "E19").spec.subject_brief,
        "undeliverable mail notice naming the failed recipient"
    );
    assert_eq!(
        job(&jobs, "E20").spec.subject_brief,
        "out-of-office notice naming the return date"
    );
    assert_eq!(
        job(&jobs, "E21").spec.subject_brief,
        "a brief system notice naming the event"
    );
    assert_eq!(
        job(&jobs, "E22").spec.subject_brief,
        "a brief automated system notice"
    );
}

#[test]
fn newsletter_issue_numbers_one_publication_across_org_addresses() {
    let jobs = subject_jobs();
    for (id, issue) in [("E14", 1), ("E15", 2), ("E16", 3)] {
        assert_eq!(
            job(&jobs, id).spec.newsletter_issue,
            Some(issue),
            "{id} numbers within the org's single bulletin sequence, not per address"
        );
    }
    assert!(
        job(&jobs, "E14")
            .spec
            .body_guidance
            .iter()
            .any(|line| line == "This is issue #1 of Fieldnotes Weekly's bulletin; issue numbers increase over time."),
        "the guidance line carries the publication's brand"
    );
}

#[test]
fn subject_annotation_fires_on_authoring_vocabulary_and_stays_quiet_on_real_subjects() {
    let jobs = subject_jobs();
    let e10 = job(&jobs, "E10");

    for (subject, word) in [
        ("Note pour POURRIEL : suivi du colis", "pourriel"),
        (
            "Reçu automatisé (classe Transactional au propriétaire)",
            "transactional",
        ),
        (
            "Reçu automatisé (classe Transactional au propriétaire)",
            "propriétaire",
        ),
        ("OTP code inside", "OTP"),
    ] {
        let findings = validate_email(e10, &envelope(subject, "Body text.", None));
        let hit = findings
            .iter()
            .find(|finding| {
                finding.check == "subject-annotation"
                    && finding.cause().contains(&format!("'{word}'"))
            })
            .unwrap_or_else(|| {
                panic!("'{subject}' must trip the annotation scan on '{word}': {findings:?}")
            });
        assert_eq!(hit.severity, Severity::Error);
    }

    for subject in [
        "Kickoff follow-up for the rebrand",
        "Palette variants round two",
        "Your invoice for March",
        "Feedback on the bec design",
    ] {
        let findings = validate_email(e10, &envelope(subject, "Body text.", None));
        assert!(
            !findings
                .iter()
                .any(|finding| finding.check == "subject-annotation"),
            "'{subject}' is a real subject: {findings:?}"
        );
    }

    let jobs = minimal();
    let mut pinned = job(&jobs, "E008").clone();
    pinned.spec.position_in_thread = 1;
    let findings = validate_email(&pinned, &envelope("spam test subject", "Body text.", None));
    assert!(
        !findings
            .iter()
            .any(|finding| finding.check == "subject-annotation"),
        "a pinned thread's subject is governed by the pin: {findings:?}"
    );
}

#[test]
fn subject_language_flags_mismatched_subjects_in_both_directions() {
    let jobs = subject_jobs();
    let e10 = job(&jobs, "E10");
    let findings = validate_email(
        e10,
        &envelope("Le budget du café pour mars", "Body text.", None),
    );
    assert!(
        findings.iter().any(|f| f.check == "subject-language"
            && f.severity == Severity::Error
            && f.message.contains("3/6")),
        "an English email with a French subject errors: {findings:?}"
    );
    let findings = validate_email(
        e10,
        &envelope("Budget question for March", "Body text.", None),
    );
    assert!(
        !findings.iter().any(|f| f.check == "subject-language"),
        "{findings:?}"
    );

    let e23 = job(&jobs, "E23");
    let findings = validate_email(e23, &envelope("Budget", "Corps du message.", None));
    assert!(
        findings.iter().any(|f| f.check == "subject-language"
            && f.severity == Severity::Warn
            && f.message.contains("French")),
        "a French email with zero French function words warns: {findings:?}"
    );
    let findings = validate_email(
        e23,
        &envelope("Le suivi du budget", "Corps du message.", None),
    );
    assert!(
        !findings.iter().any(|f| f.check == "subject-language"),
        "{findings:?}"
    );

    // A pinned subject is exempt in both directions: a reply inherits
    // its thread opener's line whatever the two languages are.
    let mut fr_pinned_en = e23.clone();
    fr_pinned_en.spec.subject_pinned = Some("Re: Budget question for March".to_string());
    let findings = validate_email(
        &fr_pinned_en,
        &envelope("Re: Budget question for March", "Corps du message.", None),
    );
    assert!(
        !findings.iter().any(|f| f.check == "subject-language"),
        "a French reply pinned to an English thread subject is deliberate: {findings:?}"
    );
    let mut en_pinned_fr = e10.clone();
    en_pinned_fr.spec.subject_pinned = Some("Re: Le budget du café".to_string());
    let findings = validate_email(
        &en_pinned_fr,
        &envelope("Re: Le budget du café", "Body text.", None),
    );
    assert!(
        !findings.iter().any(|f| f.check == "subject-language"),
        "an English reply pinned to a French thread subject is deliberate: {findings:?}"
    );
}

#[test]
fn reply_prefix_is_required_on_unpinned_replies_and_exempt_when_pinned() {
    let jobs = subject_jobs();
    let e25 = job(&jobs, "E25");
    assert_eq!(e25.spec.position_in_thread, 1);
    assert!(e25.spec.subject_pinned.is_none());

    let findings = validate_email(e25, &envelope("Thanks for the update", "Body.", None));
    assert!(
        findings.iter().any(|f| f.check == "reply-prefix"
            && f.severity == Severity::Error
            && f.message.contains("Re:")),
        "a reply without a prefix errors: {findings:?}"
    );
    for subject in [
        "Re: Thanks for the update",
        "RE: Thanks for the update",
        "re: thanks",
        "Fwd: Frame order",
        "FWD: Frame order",
    ] {
        let findings = validate_email(e25, &envelope(subject, "Body.", None));
        assert!(
            !findings.iter().any(|f| f.check == "reply-prefix"),
            "'{subject}' is a legal reply subject: {findings:?}"
        );
    }

    let e24 = job(&jobs, "E24");
    assert_eq!(e24.spec.position_in_thread, 0);
    let findings = validate_email(e24, &envelope("Frame order", "Body.", None));
    assert!(
        !findings.iter().any(|f| f.check == "reply-prefix"),
        "a thread root needs no prefix: {findings:?}"
    );

    let minimal_jobs = minimal();
    let mut pinned = job(&minimal_jobs, "E008").clone();
    pinned.spec.position_in_thread = 1;
    let findings = validate_email(&pinned, &envelope("Meeting notes", "Body.", None));
    assert!(
        !findings.iter().any(|f| f.check == "reply-prefix"),
        "pinned threads are exempt: {findings:?}"
    );
}

const TU_BODY: &str = "Salut Sarah,\n\nEst-ce que tu as vu la nouvelle facture ? Je pense que ton budget tient encore, mais dis-moi si tu préfères qu'on en reparle ensemble. Tes notes sur la livraison m'ont beaucoup aidé, et je crois que tu peux garder le cap cette semaine sans souci.\n\n";
const VOUS_BODY: &str = "Bonjour Sarah,\n\nJe vous écris au sujet de la facture du mois. Vous trouverez le détail ci-dessous, et je vous remercie de votre patience pendant la vérification. Le budget reste tel que convenu ensemble au démarrage du projet.\n\n";

#[test]
fn french_mail_gains_register_guidance_and_the_validator_catches_a_clash() {
    let jobs = subject_jobs();
    let e23 = job(&jobs, "E23");
    assert!(
        e23.spec
            .body_guidance
            .iter()
            .any(|line| line == "Match the closing register to the body — 'Bien à vous'/'Cordialement' only with vous; with tu use 'Merci', 'À bientôt', 'Bise' as fits"),
        "{:?}",
        e23.spec.body_guidance
    );

    let clashing = format!("{TU_BODY}Bien à vous,");
    let findings = validate_email(e23, &envelope("Le suivi du budget", &clashing, None));
    assert!(
        findings.iter().any(|f| f.check == "fr-register"
            && f.severity == Severity::Error
            && f.cause().contains("'bien à vous'")
            && f.cause().contains("'tu'")),
        "tu-body with a vous-closing errors, quoting the clash: {findings:?}"
    );

    let findings = validate_email(
        e23,
        &envelope(
            "Le suivi du budget",
            &format!("{TU_BODY}Merci d'avance,"),
            Some("Bien à vous, Marc"),
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "fr-register" && f.cause().contains("'bien à vous'")),
        "a formal closing inside the signature clashes too: {findings:?}"
    );

    for (name, envelope_case) in [
        (
            "tu with a tu-closing",
            envelope("Le suivi du budget", &format!("{TU_BODY}Merci,"), None),
        ),
        (
            "vous with a vous-closing",
            envelope(
                "Le suivi du budget",
                &format!("{VOUS_BODY}Cordialement,"),
                None,
            ),
        ),
    ] {
        let findings = validate_email(e23, &envelope_case);
        assert!(
            !findings.iter().any(|f| f.check == "fr-register"),
            "{name} is coherent: {findings:?}"
        );
    }

    let findings = validate_email(
        job(&jobs, "E10"),
        &envelope("Question", &format!("{TU_BODY}Bien à vous,"), None),
    );
    assert!(
        !findings.iter().any(|f| f.check == "fr-register"),
        "the register check is French-only: {findings:?}"
    );
}

const ANCHOR_WORLD: &str = r#"
meta:
  scenario_id: anchor-fixture
  title: "Position-0 anchor fixture"
  seed: 41
  span: {start: 2025-01-01, end: 2025-07-01}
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
    - id: EV-old
      date: 2025-01-05
      description: "Winter maintenance week"
      key: null
    - id: EV-recent
      date: 2025-05-15
      description: "Spring review"
      key: null
matters: []
threads:
  - id: T1
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E1, E2]
    structure:
      - {email: E2, parent: E1, omit_references: false}
  - id: T2
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E3]
    structure: null
  - id: T3
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E4, E5]
    structure:
      - {email: E5, parent: E4, omit_references: false}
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
    event_refs: [EV-old]
    value_refs: []
    mentions: []
    notes: "Opens the tabled thread without any value ref."
  - id: E2
    thread: T1
    date: 2025-06-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: [EV-recent]
    value_refs:
      - {thread: T1, key: handover, position: 1}
    mentions: []
    notes: "Reply carrying the position-1 value ref."
  - id: E3
    thread: T2
    date: 2025-06-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: []
    value_refs: []
    mentions: []
    notes: "Thread with no value table."
  - id: E4
    thread: T3
    date: 2025-06-13T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: []
    value_refs:
      - {thread: T3, key: freeze, position: 0}
    mentions: []
    notes: "Thread root whose value ref already carries position 0."
  - id: E5
    thread: T3
    date: 2025-06-14T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    event_refs: []
    value_refs: []
    mentions: []
    notes: "Reply in a tabled thread."
value_tables:
  - thread: T1
    key: handover
    positions:
      - {position: 0, value: {kind: date, date: "2025-06-01"}}
      - {position: 1, value: {kind: date, date: "2025-06-20"}}
  - thread: T3
    key: freeze
    positions:
      - {position: 0, value: {kind: date, date: "2025-05-01"}}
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

fn anchor_jobs() -> Vec<EmailJob> {
    let world = parse_world(ANCHOR_WORLD).unwrap();
    compile(&world)
}

fn value_anchors(job: &EmailJob, thread: &str, key: &str) -> Vec<String> {
    job.spec
        .required
        .iter()
        .filter_map(|anchor| match anchor {
            Anchor::Value {
                key: k,
                thread: t,
                exact,
            } if *k == key && *t == thread => Some(exact.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn thread_opening_emails_gain_the_position0_value_anchor() {
    let jobs = anchor_jobs();
    let e1 = job(&jobs, "E1");
    assert_eq!(e1.spec.position_in_thread, 0);
    assert_eq!(
        value_anchors(e1, "T1", "handover"),
        vec!["2025-06-01".to_string()],
        "the first email anchors the table's position-0 value even with empty value_refs"
    );
    assert!(
        e1.spec.body_guidance.iter().any(|line| line
            == "2025-06-01 is 9 days BEFORE this email — it already happened; use past tense"),
        "the injected anchor gets the standard date-relation guidance: {:?}",
        e1.spec.body_guidance
    );

    let e2 = job(&jobs, "E2");
    assert_eq!(
        value_anchors(e2, "T1", "handover"),
        vec!["2025-06-20".to_string()],
        "only the thread's FIRST email gains the position-0 anchor; the reply keeps its own ref"
    );

    let e3 = job(&jobs, "E3");
    assert!(
        e3.spec
            .required
            .iter()
            .all(|anchor| !matches!(anchor, Anchor::Value { .. })),
        "a thread without a value table gains no anchor: {:?}",
        e3.spec.required
    );

    let e4 = job(&jobs, "E4");
    assert_eq!(
        value_anchors(e4, "T3", "freeze"),
        vec!["2025-05-01".to_string()],
        "an explicit position-0 value ref must not mint a duplicate anchor"
    );

    let minimal_jobs = minimal();
    let e001 = job(&minimal_jobs, "E001");
    assert_eq!(
        value_anchors(e001, "T001", "deadline"),
        vec!["2025-03-20".to_string()]
    );
    assert!(
        e001.spec
            .body_guidance
            .iter()
            .any(|line| line
                == "2025-03-20 is 17 days AFTER this email — discuss it as upcoming/future"),
        "{:?}",
        e001.spec.body_guidance
    );
    let e002 = job(&minimal_jobs, "E002");
    assert_eq!(
        value_anchors(e002, "T001", "deadline"),
        vec!["2025-03-27".to_string()]
    );

    let northlight_jobs = northlight();
    let chain_root = job(&northlight_jobs, "E001");
    assert_eq!(
        value_anchors(chain_root, "T001", "deadline"),
        vec!["2023-12-31".to_string()],
        "the frozen world's chain root anchors its position-0 value"
    );
}

#[test]
fn old_events_get_natural_mention_guidance_and_recent_ones_do_not() {
    let jobs = anchor_jobs();
    let e1 = job(&jobs, "E1");
    assert!(
        e1.spec.body_guidance.iter().any(|line| line
            == "For EV-old: reference it in passing; the month and day without the year reads more natural for an old event"),
        "the event sits 156 days before the send date: {:?}",
        e1.spec.body_guidance
    );
    let e2 = job(&jobs, "E2");
    assert!(
        !e2.spec
            .body_guidance
            .iter()
            .any(|line| line.contains("reads more natural for an old event")),
        "EV-recent is 27 days before its email and keeps full-date guidance: {:?}",
        e2.spec.body_guidance
    );
}

fn ooo_job(send: &str) -> EmailJob {
    let mut j = e1_job();
    j.email.notes = Some("OOO autoreply; away from the studio".to_string());
    j.email.date = send.parse().expect("send date parses");
    j
}

#[test]
fn ooo_return_window_accepts_near_future_dates_and_rejects_the_rest() {
    let ooo_body = |tail: &str| {
        format!("Hello,\n\nI am away from the studio this week and will answer messages when I return. Anything urgent can go to the workshop desk, where the keys and the project archive live for the whole team while I am out.\n\n{tail}")
    };

    let june = ooo_job("2025-06-10T09:00:00Z");
    for tail in [
        "Back on 15 June.",
        "Back on 15 June 2025.",
        "Returning June 17.",
    ] {
        let findings = validate_email(
            &june,
            &envelope("Away from the studio", &ooo_body(tail), None),
        );
        assert!(
            !findings.iter().any(|f| f.check == "ooo-return-window"),
            "'{tail}' lands inside the return window: {findings:?}"
        );
    }

    let november = ooo_job("2025-11-26T09:00:00Z");
    let findings = validate_email(
        &november,
        &envelope(
            "Away from the studio",
            &ooo_body("Returning 14 October."),
            None,
        ),
    );
    let hit = findings
        .iter()
        .find(|f| f.check == "ooo-return-window")
        .expect("a past return date errors");
    assert_eq!(hit.severity, Severity::Error);
    assert!(
        hit.message.contains("'14 October'") && hit.message.contains("2025-11-26"),
        "the error quotes the date and the send date: {}",
        hit.message
    );

    let findings = validate_email(
        &november,
        &envelope("Away from the studio", &ooo_body("Back on 3 March."), None),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "ooo-return-window" && f.message.contains("'3 March'")),
        "a months-out return date errors: {findings:?}"
    );

    let findings = validate_email(
        &november,
        &envelope("Away — back 3 March", &ooo_body("See you then."), None),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "ooo-return-window" && f.message.contains("'3 March'")),
        "the subject counts in the scan: {findings:?}"
    );

    let mut not_ooo = e1_job();
    not_ooo.email.notes = Some("A plain note about the schedule".to_string());
    not_ooo.email.date = "2025-11-26T09:00:00Z".parse().unwrap();
    let findings = validate_email(
        &not_ooo,
        &envelope(
            "Away from the studio",
            &ooo_body("Returning 14 October."),
            None,
        ),
    );
    assert!(
        !findings.iter().any(|f| f.check == "ooo-return-window"),
        "non-OOO mail never hits the window check: {findings:?}"
    );
}

#[test]
fn ooo_jobs_carry_the_return_date_guidance_line() {
    let jobs = subject_jobs();
    let e20 = job(&jobs, "E20");
    assert!(
        e20.spec.body_guidance.iter().any(|line| line
            == "State a return date within a few days to two weeks AFTER this email's send date; never a past date, never months out."),
        "{:?}",
        e20.spec.body_guidance
    );
    assert!(
        !job(&jobs, "E21")
            .spec
            .body_guidance
            .iter()
            .any(|line| line.contains("return date")),
        "non-OOO jobs do not get the line"
    );
}

#[test]
fn stale_notice_dates_fire_on_notifications_and_automated_only() {
    let jobs = subject_jobs();
    let e21 = job(&jobs, "E21").clone();
    assert_eq!(
        e21.email.class,
        anymatter_eval::schema::EmailClass::Notification
    );

    let notice = |sentence: &str| {
        format!("This is an automated account notice. {sentence} No action is required from you at this point, and the record will stay visible in your account activity log until the next review cycle runs.")
    };
    let findings = validate_email(
        &e21,
        &envelope(
            "Account notice",
            &notice("The policy changed on 29 October 2024."),
            None,
        ),
    );
    let hit = findings
        .iter()
        .find(|f| f.check == "stale-notice-date")
        .expect("a 99-day-old dated notice errors");
    assert!(
        hit.message.contains("'29 October 2024'") && hit.message.contains("99 days"),
        "{}",
        hit.message
    );

    for sentence in [
        "The receipts cover September 2024 as planned.",
        "The change takes effect on 1 April 2025.",
        "The tier was revised on 10 January.",
    ] {
        let findings = validate_email(&e21, &envelope("Account notice", &notice(sentence), None));
        assert!(
            !findings.iter().any(|f| f.check == "stale-notice-date"),
            "'{sentence}' is a period, a future date, or near enough: {findings:?}"
        );
    }

    let e22 = job(&jobs, "E22").clone();
    assert_eq!(
        e22.email.class,
        anymatter_eval::schema::EmailClass::Automated
    );
    let findings = validate_email(
        &e22,
        &envelope(
            "Service notice",
            "Scheduled maintenance completed on 2024-10-29 across the region. No further action is required from you at this point and the status page reflects the change.",
            None,
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "stale-notice-date" && f.message.contains("2024-10-29")),
        "ISO dates count as full precision: {findings:?}"
    );
    let findings = validate_email(
        &e22,
        &envelope(
            "Service notice",
            "Scheduled maintenance completed; the tier was revised on 5 September during the window. No further action is required from you at this point and the status page reflects the change.",
            None,
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "stale-notice-date" && f.message.contains("'5 September'")),
        "a yearless mention resolves by the nearest-year rule: {findings:?}"
    );

    let e17 = job(&jobs, "E17").clone();
    assert_eq!(
        e17.email.class,
        anymatter_eval::schema::EmailClass::Transactional
    );
    let findings = validate_email(
        &e17,
        &envelope(
            "Purchase confirmation",
            "Your order from September 2024 was billed again on 29 October 2024 because the earlier receipt period stayed open. This confirmation is the receipt of record for the transaction and the footer restates the reference for your files.",
            None,
        ),
    );
    assert!(
        !findings.iter().any(|f| f.check == "stale-notice-date"),
        "transactional receipts legitimately cover past periods: {findings:?}"
    );
}

#[test]
fn event_date_anchors_accept_french_and_sept_no_year_forms() {
    let mut j = e1_job();
    j.spec.required.push(Anchor::EventDate {
        event_id: "EV-fr".to_string(),
        date: NaiveDate::from_ymd_opt(2025, 6, 10).unwrap(),
    });
    let french = "Salut Marc,\n\nLe point de revision est fixé au 10 juin et devrait durer moins d'une heure. J'ai l'ordre du jour prêt et je l'envoie demain matin pour garder toute la séance aux questions ouvertes sur la campagne de printemps.\n\nSarah";
    let findings = validate_email(&j, &envelope("Review prep", french, None));
    assert!(
        !findings.iter().any(|f| f.check == "anchor-event-date"),
        "'10 juin' satisfies the anchor: {findings:?}"
    );

    let mut sept = e1_job();
    sept.spec.required.push(Anchor::EventDate {
        event_id: "Ev-sept".to_string(),
        date: NaiveDate::from_ymd_opt(2025, 9, 11).unwrap(),
    });
    let body = "Hi Marc,\n\nThe studio closed for the retreat on Sept 11 and reopened the following week with the new palette pinned above the workbench. I will circulate the photos from that week tomorrow morning so the whole team sees where the colors landed.\n\nSarah";
    let findings = validate_email(&sept, &envelope("Retreat recap", body, None));
    assert!(
        !findings.iter().any(|f| f.check == "anchor-event-date"),
        "'Sept 11' satisfies the anchor: {findings:?}"
    );
}

#[test]
fn forbidden_event_date_scan_keeps_catching_bare_full_month_forms() {
    let mut base = e1_job();
    base.spec.forbidden.push(Anchor::EventDate {
        event_id: "EV-later".to_string(),
        date: NaiveDate::from_ymd_opt(2026, 3, 27).unwrap(),
    });
    let body_with = |tail: &str| {
        format!("Hi Marc,\n\nQuick note before the review call on 10 June 2025: I have the agenda drafted and will circulate it tomorrow morning so we can keep the whole hour for the open questions about the spring campaign.\n\n{tail}")
    };
    let findings = validate_email(
        &base,
        &envelope(
            "Review prep",
            &body_with("We can reconvene on 27 March."),
            None,
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "forbidden-event-date" && f.message.contains("2026-03-27")),
        "a bare full-month mention still reveals the post-horizon date: {findings:?}"
    );
}

#[test]
fn bare_month_day_forbidden_forms_are_case_sensitive_but_year_forms_are_not() {
    let with_forbidden_may = || {
        let mut j = e1_job();
        j.spec.forbidden.push(Anchor::EventDate {
            event_id: "Ev-may".to_string(),
            date: NaiveDate::from_ymd_opt(2026, 5, 10).unwrap(),
        });
        j
    };
    let body_with = |tail: &str| {
        format!("Hi Marc,\n\nA note on the packing line before the review call: the schedule holds and I will circulate the agenda tomorrow morning so we can keep the whole hour for the open questions about the spring campaign.\n\n{tail}")
    };

    let findings = validate_email(
        &with_forbidden_may(),
        &envelope(
            "Packing line",
            &body_with(
                "The packing step may 10 percent of the batch end up requeued at the sorter.",
            ),
            None,
        ),
    );
    assert!(
        !findings.iter().any(|f| f.check == "forbidden-event-date"),
        "lowercase 'may 10' is a modal verb, not a date: {findings:?}"
    );

    let findings = validate_email(
        &with_forbidden_may(),
        &envelope(
            "Packing line",
            &body_with("We ship by May 10 at the latest."),
            None,
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "forbidden-event-date" && f.message.contains("2026-05-10")),
        "capitalized 'May 10' still leaks the forbidden date: {findings:?}"
    );

    let findings = validate_email(
        &with_forbidden_may(),
        &envelope(
            "Packing line",
            &body_with("We ship by may 10, 2026 at the latest."),
            None,
        ),
    );
    assert!(
        findings.iter().any(|f| f.check == "forbidden-event-date"),
        "year-bearing forms stay case-insensitive: {findings:?}"
    );
}

#[test]
fn iso_ban_ignores_hyphen_joined_identifiers_but_catches_standalone_dates() {
    let with_invoice = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nInvoice INV-2026-03-12 was settled last week.\n\nThanks,",
    );
    let findings = validate_email(
        &e001_job(),
        &envelope(
            "Kickoff follow-up for the rebrand",
            &with_invoice,
            Some("S. Chen"),
        ),
    );
    assert!(
        !findings.iter().any(|f| f.check == "date-iso-prose"),
        "the ISO run inside the invoice id is not prose: {findings:?}"
    );

    let with_standalone = E001_BODY.replace(
        "\n\nThanks,",
        "\n\nWe closed the books on 2026-03-12.\n\nThanks,",
    );
    let findings = validate_email(
        &e001_job(),
        &envelope(
            "Kickoff follow-up for the rebrand",
            &with_standalone,
            Some("S. Chen"),
        ),
    );
    assert!(
        findings
            .iter()
            .any(|f| f.check == "date-iso-prose" && f.message.contains("2026-03-12")),
        "a standalone ISO date still fires: {findings:?}"
    );
}

#[test]
fn reply_prefix_stripping_survives_case_folding_expansion_in_pinned_subjects() {
    let jobs = minimal();
    let mut pinned = job(&jobs, "E008").clone();
    pinned.spec.subject_pinned = Some("Dİnner plans".to_string());
    pinned.spec.position_in_thread = 2;
    let body = "Hi Devi,\n\nBoth matters now carry their updated status lines after this morning's review pass. The rebrand checklist is current through the signage milestone, and the studio ops ledger reflects the latest invoice dates we reconciled together. Nothing is pending on my side before the weekend, so we can pick the remaining questions up on Monday when the studio reopens.\n\nSarah";
    for subject in [
        "Fwd: Re: Dİnner plans",
        "RE: Dİnner plans",
        "re:   Dİnner plans",
    ] {
        let findings = validate_email(&pinned, &envelope(subject, body, None));
        assert!(
            !findings.iter().any(|f| f.check == "subject-pinned"),
            "'{subject}' strips down to the pinned subject: {findings:?}"
        );
    }
    let findings = validate_email(&pinned, &envelope("Fwd: Re: Wrong topic", body, None));
    assert!(
        findings.iter().any(|f| f.check == "subject-pinned"),
        "{findings:?}"
    );
}

#[test]
fn generator_vintage_is_bumped_past_the_first_generator() {
    assert_eq!(
        GENERATOR_VINTAGE, 3,
        "cached vintage-2 bodies must regenerate"
    );
}

#[test]
fn bare_month_day_with_a_different_year_qualifier_is_not_a_leak() {
    let jobs = northlight();
    let e096 = jobs.iter().find(|j| j.spec.email_id == "E096").unwrap();
    let envelope = BodyEnvelope {
        subject: "Website accessibility audit proposal".into(),
        body: "Things got hectic around the studio after that wire cutoff change on 8 March 2025, so no rush at all.".into(),
        signature: None,
    };
    assert!(
        !validate_email(e096, &envelope)
            .iter()
            .any(|f| f.check == "forbidden-event-date"),
        "8 March 2025 is a legal past reference, not a leak of 2026-03-08"
    );
    let relative = BodyEnvelope {
        subject: "Website accessibility audit proposal".into(),
        body: "Our internal timelines shifted after the banking changes on 8 March last year, so we are keen to engage.".into(),
        signature: None,
    };
    assert!(
        !validate_email(e096, &relative)
            .iter()
            .any(|f| f.check == "forbidden-event-date"),
        "'8 March last year' resolves to 2025 against a 2026 send date"
    );
    let same_year = BodyEnvelope {
        subject: "Website accessibility audit proposal".into(),
        body: "Let us target the retrospective on 8 March.".into(),
        signature: None,
    };
    assert!(
        validate_email(e096, &same_year)
            .iter()
            .any(|f| f.check == "forbidden-event-date"),
        "a bare month-day with no differing qualifier still leaks the post-horizon date"
    );
}
