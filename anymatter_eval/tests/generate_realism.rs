//! Contract for the realism conformance verdicts and the output side
//! of the fairness gate: every verdict band from
//! docs/style-guide-realism.md §3 passes and fails on synthetic
//! populations built to its exact boundaries, and a strict-count
//! matter's name-evidenced members must carry the matter surface in
//! their accepted envelopes.

use anymatter_eval::generate::realism;
use anymatter_eval::generate::spec::{BodyEnvelope, ContextPack, EmailJob, SpecCard};
use anymatter_eval::generate::{compile, corpus::check};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{Email, EmailClass, Flags, Language, Participant, StyleSlot};
use std::collections::BTreeMap;

const OUT_WORLD: &str = r#"
meta:
  scenario_id: evidence-output-fixture
  title: "Evidence output fixture"
  seed: 16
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
matters:
  - id: M01
    name: "Halcyon rebrand"
    summary: "Replacing the ferry dock planks before the winter schedule."
    emails:
      - {email: E001, primary: true}
      - {email: E002, primary: false}
    threads: [T001]
    evidence_profile: fully_evidenced
threads:
  - id: T001
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E001, E002]
    structure:
      - {email: E002, parent: E001, omit_references: false}
emails:
  - id: E001
    thread: T001
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    evidence: name
    notes: "Opens the Halcyon rebrand thread."
  - id: E002
    thread: T001
    date: 2025-01-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    evidence: content
    notes: "Talks plank replacement dates and tide windows only."
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 1.0}
  greeting_families: [hi_first]
  signoff_families: [thanks]
  typo_rate: 0.0
queries:
  - id: Q01
    question: "How many emails are about the Halcyon rebrand?"
    lookup:
      steps:
        - {op: emails_of_matter, matter: M01}
        - {op: count}
    tie_break: {rule: none, entity: null}
    answer_shape: {count: integer}
coverage:
  stress_cases: []
"#;

fn envelope(subject: &str, body: &str) -> BodyEnvelope {
    BodyEnvelope {
        subject: subject.to_string(),
        body: body.to_string(),
        signature: None,
    }
}

fn verdict<'a>(
    verdicts: &'a [anymatter_eval::generate::Verdict],
    name: &str,
) -> &'a anymatter_eval::generate::Verdict {
    verdicts
        .iter()
        .find(|verdict| verdict.name == name)
        .unwrap_or_else(|| panic!("verdict {name} present"))
}

#[test]
fn strict_evidence_surfaces_fails_when_the_name_member_misses_the_surface() {
    let world = parse_world(OUT_WORLD).expect("fixture parses");
    let jobs = compile(&world);
    let nameless = BTreeMap::from([
        (
            "E001".to_string(),
            envelope(
                "Re: dock work",
                "The plank order is confirmed for Tuesday and the tide window holds through noon.",
            ),
        ),
        (
            "E002".to_string(),
            envelope(
                "Re: dock work",
                "Thanks for the confirmation, the crew is booked for the morning.",
            ),
        ),
    ]);
    let report = check(&world, &jobs, &nameless);
    let surfaces = verdict(&report.verdicts, "strict-evidence-surfaces");
    assert!(!surfaces.pass, "{}", surfaces.detail);
    assert!(
        surfaces.detail.contains("E001") && surfaces.detail.contains("Halcyon"),
        "{}",
        surfaces.detail
    );

    let named = BTreeMap::from([(
        "E001".to_string(),
        envelope(
            "Re: dock work",
            "The Halcyon rebrand planks are ordered; the crew starts Tuesday at low tide.",
        ),
    )]);
    let mut envelopes = nameless.clone();
    envelopes.extend(named);
    let report = check(&world, &jobs, &envelopes);
    let surfaces = verdict(&report.verdicts, "strict-evidence-surfaces");
    assert!(surfaces.pass, "{}", surfaces.detail);
    assert!(surfaces.detail.contains("1/1"), "{}", surfaces.detail);

    // The sanctioned short form ("Halcyon" for the rebrand matter)
    // counts as carrying the surface.
    let short_form = BTreeMap::from([(
        "E001".to_string(),
        envelope(
            "Re: dock work",
            "Back to Halcyon: the planks are ordered and the crew starts Tuesday.",
        ),
    )]);
    let mut envelopes = nameless.clone();
    envelopes.extend(short_form);
    let report = check(&world, &jobs, &envelopes);
    let surfaces = verdict(&report.verdicts, "strict-evidence-surfaces");
    assert!(
        surfaces.pass,
        "a short-form mention satisfies the gate: {}",
        surfaces.detail
    );
}

fn participant(person: &str) -> Participant {
    Participant {
        person: Some(person.to_string()),
        organization: None,
        alias: "Alias".to_string(),
        address: format!("{}@mail.example", person.to_lowercase()),
    }
}

fn job(id: &str, thread: &str, position: usize) -> EmailJob {
    EmailJob {
        email: Email {
            id: id.to_string(),
            thread: thread.to_string(),
            date: "2025-01-10T09:00:00Z".parse().unwrap(),
            class: EmailClass::Personal,
            flags: Flags::default(),
            sender: participant("P01"),
            to: vec![participant("P02")],
            language: Language::En,
            style_slot: StyleSlot {
                length_words: (40, 60),
                formality: "casual".to_string(),
                greeting_family: "hi_first".to_string(),
                signoff_family: "thanks".to_string(),
                typo_budget: 0,
                phone_sent: false,
                subject_shape: "words_3_5".to_string(),
            },
            event_refs: Vec::new(),
            value_refs: Vec::new(),
            mentions: Vec::new(),
            cc: Vec::new(),
            reply_to: None,
            attachments: Vec::new(),
            method: None,
            otp: None,
            evidence: None,
            dsn: None,
            notes: None,
        },
        spec: SpecCard {
            email_id: id.to_string(),
            thread_id: thread.to_string(),
            position_in_thread: position,
            subject_pinned: None,
            cold_shape: false,
            newsletter_issue: None,
            aliases: Vec::new(),
            forbidden_aliases: Vec::new(),
            required: Vec::new(),
            forbidden: Vec::new(),
            otp: None,
            body_guidance: Vec::new(),
            subject_brief: String::new(),
            meta_terms: Vec::new(),
        },
        context: ContextPack {
            cast_directory: Vec::new(),
            matters: Vec::new(),
            timeline: Vec::new(),
            thread_state: Vec::new(),
        },
    }
}

fn envelope_of(body: &str) -> BodyEnvelope {
    envelope("four word subject here", body)
}

fn words(count: usize) -> String {
    ["word"; 64]
        .iter()
        .cycle()
        .take(count)
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

fn realism_verdicts(
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<anymatter_eval::generate::Verdict> {
    let world = parse_world(OUT_WORLD).expect("fixture parses");
    realism::check(&world, jobs, envelopes)
}

fn population(
    pairs: &[(EmailJob, BodyEnvelope)],
) -> (Vec<EmailJob>, BTreeMap<String, BodyEnvelope>) {
    (
        pairs.iter().map(|(job, _)| clone_job(job)).collect(),
        pairs
            .iter()
            .map(|(job, envelope)| (job.spec.email_id.clone(), envelope.clone()))
            .collect(),
    )
}

fn clone_job(job: &EmailJob) -> EmailJob {
    EmailJob {
        email: job.email.clone(),
        spec: job.spec.clone(),
        context: job.context.clone(),
    }
}

const CONTENT_BODY: &str =
    "The plank order cleared and the crew is booked, so the dock work starts on schedule.";

#[test]
fn greeting_mix_passes_at_band_edges_and_fails_when_greetings_dominate() {
    let mut pairs = Vec::new();
    for _ in 0..12 {
        pairs.push(entry(pairs.len(), CONTENT_BODY.to_string()));
    }
    for _ in 0..6 {
        pairs.push(entry(pairs.len(), format!("Marc,\n\n{CONTENT_BODY}")));
    }
    for _ in 0..9 {
        pairs.push(entry(pairs.len(), format!("Hi Marc,\n\n{CONTENT_BODY}")));
    }
    for _ in 0..3 {
        pairs.push(entry(pairs.len(), format!("Hey Marc,\n\n{CONTENT_BODY}")));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let greeting = verdict(&verdicts, "greeting-mix");
    assert!(greeting.pass, "{}", greeting.detail);
    assert!(
        greeting.detail.contains("none+vocative 0.60") && greeting.detail.contains("hi+hey 0.40"),
        "{}",
        greeting.detail
    );

    let stamped: Vec<(EmailJob, BodyEnvelope)> = (0..30)
        .map(|index| entry(index, format!("Hi Marc,\n\n{CONTENT_BODY} {index}")))
        .collect();
    let (jobs, envelopes) = population(&stamped);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let greeting = verdict(&verdicts, "greeting-mix");
    assert!(!greeting.pass, "{}", greeting.detail);
    assert!(
        greeting.detail.contains("none+vocative 0.00"),
        "{}",
        greeting.detail
    );
}

fn entry(id: usize, body: String) -> (EmailJob, BodyEnvelope) {
    (job(&format!("E{id:03}"), "T", 0), envelope_of(&body))
}

#[test]
fn signoff_mix_passes_at_band_edges_and_fails_when_closers_dominate() {
    let mut pairs = Vec::new();
    for _ in 0..12 {
        pairs.push(entry(
            pairs.len(),
            format!("{CONTENT_BODY} and the invoice follows next week."),
        ));
    }
    for _ in 0..9 {
        pairs.push(entry(pairs.len(), format!("{CONTENT_BODY}\n\nMarc")));
    }
    for _ in 0..9 {
        pairs.push(entry(pairs.len(), format!("{CONTENT_BODY}\n\nThanks,")));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let signoff = verdict(&verdicts, "signoff-mix");
    assert!(signoff.pass, "{}", signoff.detail);
    assert!(
        signoff.detail.contains("none+bare_name 0.70") && signoff.detail.contains("closers 0.30"),
        "{}",
        signoff.detail
    );

    let closed: Vec<(EmailJob, BodyEnvelope)> = (0..30)
        .map(|index| entry(index, format!("{CONTENT_BODY} {index}\n\nBest,")))
        .collect();
    let (jobs, envelopes) = population(&closed);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let signoff = verdict(&verdicts, "signoff-mix");
    assert!(!signoff.pass, "{}", signoff.detail);
    assert!(
        signoff.detail.contains("none+bare_name 0.00"),
        "{}",
        signoff.detail
    );
}

#[test]
fn subject_shapes_pass_inside_the_bands_and_fail_on_uniform_long_subjects() {
    let mut pairs = Vec::new();
    let mut subjects = Vec::new();
    subjects.push(String::new());
    subjects.push(String::new());
    for _ in 0..20 {
        subjects.push("two words".to_string());
    }
    for _ in 0..48 {
        subjects.push("four word subject line".to_string());
    }
    for _ in 0..30 {
        subjects.push("seven whole words in this subject line".to_string());
    }
    for (index, subject) in subjects.iter().enumerate() {
        pairs.push((
            job(&format!("E{index:03}"), "T", 0),
            envelope(subject, CONTENT_BODY),
        ));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let shapes = verdict(&verdicts, "subject-shapes");
    assert!(shapes.pass, "{}", shapes.detail);
    assert!(
        shapes.detail.contains("empty 0.02") && shapes.detail.contains("n=100"),
        "{}",
        shapes.detail
    );

    let long: Vec<(EmailJob, BodyEnvelope)> = (0..30)
        .map(|index| {
            (
                job(&format!("E{index:03}"), "T", 0),
                envelope(
                    "one two three four five six seven eight subject words here now",
                    CONTENT_BODY,
                ),
            )
        })
        .collect();
    let (jobs, envelopes) = population(&long);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let shapes = verdict(&verdicts, "subject-shapes");
    assert!(!shapes.pass, "{}", shapes.detail);
}

#[test]
fn length_originals_pass_with_median_and_tail_in_band() {
    let mut pairs = Vec::new();
    for _ in 0..27 {
        pairs.push((
            job(&format!("E{:03}", pairs.len()), "T", 0),
            envelope_of(&words(80)),
        ));
    }
    for _ in 0..3 {
        pairs.push((
            job(&format!("E{:03}", pairs.len()), "T", 0),
            envelope_of(&words(600)),
        ));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let length = verdict(&verdicts, "length-originals");
    assert!(length.pass, "{}", length.detail);
    assert!(
        length.detail.contains("median 80") && length.detail.contains("≥500-word share 0.10"),
        "{}",
        length.detail
    );

    let short: Vec<(EmailJob, BodyEnvelope)> = (0..30)
        .map(|index| {
            (
                job(&format!("E{index:03}"), "T", 0),
                envelope_of(&words(40)),
            )
        })
        .collect();
    let (jobs, envelopes) = population(&short);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let length = verdict(&verdicts, "length-originals");
    assert!(!length.pass, "{}", length.detail);
    assert!(length.detail.contains("median 40"), "{}", length.detail);
}

#[test]
fn reply_ratio_passes_between_1_2_and_1_6() {
    let mut pairs = Vec::new();
    for index in 0..15 {
        pairs.push((
            job(&format!("O{index:03}"), "T", 0),
            envelope_of(&words(80)),
        ));
    }
    for index in 0..15 {
        pairs.push((
            job(&format!("R{index:03}"), "T", 1),
            envelope_of(&words(110)),
        ));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let ratio = verdict(&verdicts, "reply-ratio");
    assert!(ratio.pass, "{}", ratio.detail);
    assert!(ratio.detail.contains("ratio 1.38"), "{}", ratio.detail);

    let terse: Vec<(EmailJob, BodyEnvelope)> = (0..15)
        .flat_map(|index| {
            [
                (
                    job(&format!("O{index:03}"), "T", 0),
                    envelope_of(&words(80)),
                ),
                (
                    job(&format!("R{index:03}"), "T", 1),
                    envelope_of(&words(80)),
                ),
            ]
        })
        .collect();
    let (jobs, envelopes) = population(&terse);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let ratio = verdict(&verdicts, "reply-ratio");
    assert!(!ratio.pass, "{}", ratio.detail);
    assert!(ratio.detail.contains("ratio 1.00"), "{}", ratio.detail);
}

#[test]
fn messiness_passes_at_the_carrier_share_floor() {
    let mut pairs = Vec::new();
    for index in 0..30 {
        let mut entry = job(&format!("E{index:03}"), "T", 0);
        if index < 2 {
            entry.email.style_slot.typo_budget = 1;
        }
        pairs.push((entry, envelope_of(CONTENT_BODY)));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let messiness = verdict(&verdicts, "messiness");
    assert!(messiness.pass, "{}", messiness.detail);
    assert!(
        messiness.detail.contains("0.07 (band 0.05"),
        "{}",
        messiness.detail
    );

    let clean: Vec<(EmailJob, BodyEnvelope)> = (0..30)
        .map(|index| {
            (
                job(&format!("E{index:03}"), "T", 0),
                envelope_of(CONTENT_BODY),
            )
        })
        .collect();
    let (jobs, envelopes) = population(&clean);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    assert!(!verdict(&verdicts, "messiness").pass);
}

#[test]
fn voice_spread_needs_a_fourfold_sender_median_gap() {
    let lengths = [40, 100, 300];
    let mut pairs = Vec::new();
    for (sender, length) in lengths.iter().enumerate() {
        for _ in 0..10 {
            let mut entry_job = job(&format!("E{:03}", pairs.len()), "T", 0);
            entry_job.email.sender = participant(&format!("P{sender:02}"));
            pairs.push((entry_job, envelope_of(&words(*length))));
        }
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let spread = verdict(&verdicts, "voice-spread");
    assert!(spread.pass, "{}", spread.detail);
    assert!(spread.detail.contains("senders n=3"), "{}", spread.detail);

    let uniform: Vec<(EmailJob, BodyEnvelope)> = [80usize, 90, 100]
        .iter()
        .enumerate()
        .flat_map(|(sender, length)| {
            (0..10).map(move |index| {
                let mut entry = job(&format!("E{index:03}"), "T", 0);
                entry.email.sender = participant(&format!("P{sender:02}"));
                (entry, envelope_of(&words(*length)))
            })
        })
        .collect();
    let (jobs, envelopes) = population(&uniform);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let spread = verdict(&verdicts, "voice-spread");
    assert!(!spread.pass, "{}", spread.detail);
}

#[test]
fn french_share_passes_inside_the_invariant_band() {
    let mut pairs = Vec::new();
    for index in 0..30 {
        let mut entry = job(&format!("E{index:03}"), "T", 0);
        if index < 6 {
            entry.email.language = Language::Fr;
        }
        pairs.push((entry, envelope_of(CONTENT_BODY)));
    }
    let (jobs, envelopes) = population(&pairs);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let french = verdict(&verdicts, "french-share");
    assert!(french.pass, "{}", french.detail);
    assert!(
        french.detail.contains("0.20 (band 0.17"),
        "{}",
        french.detail
    );

    let anglophone: Vec<(EmailJob, BodyEnvelope)> = (0..30)
        .map(|index| {
            let mut entry = job(&format!("E{index:03}"), "T", 0);
            if index == 0 {
                entry.email.language = Language::Fr;
            }
            (entry, envelope_of(CONTENT_BODY))
        })
        .collect();
    let (jobs, envelopes) = population(&anglophone);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    assert!(!verdict(&verdicts, "french-share").pass);
}

#[test]
fn thread_law_fails_on_a_mid_thread_subject_rewrite() {
    let mut carried: Vec<(EmailJob, BodyEnvelope)> = vec![
        (job("E000", "T1", 0), envelope("Dock repair", CONTENT_BODY)),
        (
            job("E001", "T1", 1),
            envelope("Re: Dock repair", CONTENT_BODY),
        ),
        (
            job("E002", "T1", 2),
            envelope("Re: dock repair", CONTENT_BODY),
        ),
    ];
    for index in 3..30 {
        carried.push((
            job(&format!("F{index:03}"), "TF", 0),
            envelope("Plank order update", CONTENT_BODY),
        ));
    }
    let (jobs, envelopes) = population(&carried);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let law = verdict(&verdicts, "thread-law");
    assert!(law.pass, "{}", law.detail);
    assert!(law.detail.contains("0 of 2"), "{}", law.detail);

    let mut rewritten: Vec<(EmailJob, BodyEnvelope)> = vec![
        (job("E000", "T1", 0), envelope("Dock repair", CONTENT_BODY)),
        (
            job("E001", "T1", 1),
            envelope("Re: Dock repair", CONTENT_BODY),
        ),
        (
            job("E002", "T1", 2),
            envelope("Re: Dock repair delayed", CONTENT_BODY),
        ),
    ];
    for index in 3..30 {
        rewritten.push((
            job(&format!("F{index:03}"), "TF", 0),
            envelope("Plank order update", CONTENT_BODY),
        ));
    }
    let (jobs, envelopes) = population(&rewritten);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let law = verdict(&verdicts, "thread-law");
    assert!(!law.pass, "{}", law.detail);
    assert!(law.detail.contains("T1"), "{}", law.detail);
}

#[test]
fn thread_law_passes_when_replies_carry_the_pinned_opener_subject() {
    let pinned = |mut pair: (EmailJob, BodyEnvelope), pin: &str| {
        pair.0.spec.subject_pinned = Some(pin.to_string());
        pair
    };
    let mut carried: Vec<(EmailJob, BodyEnvelope)> = vec![
        (job("E000", "T1", 0), envelope("Dock repair", CONTENT_BODY)),
        pinned(
            (
                job("E001", "T1", 1),
                envelope("Re: Dock repair", CONTENT_BODY),
            ),
            "Re: Dock repair",
        ),
        pinned(
            (
                job("E002", "T1", 2),
                envelope("Re: Dock repair", CONTENT_BODY),
            ),
            "Re: Dock repair",
        ),
    ];
    for index in 3..30 {
        carried.push((
            job(&format!("F{index:03}"), "TF", 0),
            envelope("Plank order update", CONTENT_BODY),
        ));
    }
    let (jobs, envelopes) = population(&carried);
    let verdicts = realism_verdicts(&jobs, &envelopes);
    let law = verdict(&verdicts, "thread-law");
    assert!(law.pass, "{}", law.detail);
    assert!(
        law.detail.contains("0 of 2"),
        "pinned replies rewrite nothing: {}",
        law.detail
    );
}

#[test]
fn anchoring_band_passes_on_dial_conformant_shares_and_fails_below_the_rate() {
    let world = parse_world(&anchoring_world(true)).expect("dial world parses");
    let verdicts = realism::check(&world, &[], &BTreeMap::new());
    let anchoring = verdict(&verdicts, "anchoring-band");
    assert!(anchoring.pass, "{}", anchoring.detail);
    assert!(
        anchoring.detail.contains("member-evidence 0.65")
            && anchoring.detail.contains("strict-count min 1.00")
            && anchoring.detail.contains("of 10 matters"),
        "{}",
        anchoring.detail
    );

    let world = parse_world(&anchoring_world(false)).expect("thin world parses");
    let verdicts = realism::check(&world, &[], &BTreeMap::new());
    let anchoring = verdict(&verdicts, "anchoring-band");
    assert!(!anchoring.pass, "{}", anchoring.detail);
    assert!(
        anchoring.detail.contains("member-evidence 0.40"),
        "{}",
        anchoring.detail
    );
}

/// Ten matters over 20 emails: three fully evidenced (the first is
/// the strict-count matter), five loose, two nearly mute. Conformant:
/// loose matters evidence one of two members — overall rate 0.65, the
/// band's inclusive floor. Thin: loose matters evidence none — 0.40,
/// below the band.
fn anchoring_world(conformant: bool) -> String {
    let profiles: [(&str, usize); 10] = [
        ("fully_evidenced", 2),
        ("fully_evidenced", 2),
        ("fully_evidenced", 2),
        ("loose", 1),
        ("loose", 1),
        ("loose", 1),
        ("loose", 1),
        ("loose", 1),
        ("nearly_mute", 1),
        ("nearly_mute", 1),
    ];
    let mut matters = String::new();
    let mut emails = String::new();
    let mut threads = String::new();
    let mut email_no = 1usize;
    for (index, (profile, evidenced)) in profiles.iter().enumerate() {
        let matter_id = format!("M{:02}", index + 1);
        let evidenced = if !conformant && *profile == "loose" {
            0
        } else {
            *evidenced
        };
        let mut links = Vec::new();
        for slot in 0..2 {
            let email_id = format!("E{email_no:03}");
            let thread_id = format!("TH{email_no:03}");
            email_no += 1;
            let evidence = if slot < evidenced {
                "\n    evidence: name"
            } else {
                ""
            };
            emails.push_str(&format!(
                "  - id: {email_id}\n    thread: {thread_id}\n    date: 2025-01-10T09:00:00Z\n    class: personal\n    flags: {{is_mailing_list: false, is_otp: false, spam: false}}\n    sender: {{person: P01, organization: null, alias: \"Sarah Chen\", address: \"sarah@studio.example\"}}\n    to:\n      - {{person: P02, organization: null, alias: \"Marc Tremblay\", address: \"marc@cafe.example\"}}\n    language: en\n    style_slot: {{length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}}{evidence}\n"
            ));
            threads.push_str(&format!(
                "  - id: {thread_id}\n    kind: singleton\n    subject_pinned: null\n    collides_with: null\n    emails: [{email_id}]\n    structure: null\n"
            ));
            links.push(format!("      - {{email: {email_id}, primary: false}}"));
        }
        matters.push_str(&format!(
            "  - id: {matter_id}\n    name: \"Work {}\"\n    summary: \"Summary of work {matter_id}.\"\n    emails:\n{}\n    threads: []\n    evidence_profile: {profile}\n",
            index + 1,
            links.join("\n")
        ));
    }
    format!(
        "meta:\n  scenario_id: anchoring-fixture\n  title: \"Anchoring fixture\"\n  seed: 17\n  span: {{start: 2025-01-01, end: 2025-02-01}}\n  calibration:\n    automated_share: {{min: 0.0, max: 1.0}}\n    top10_sender_share: {{min: 0.0, max: 1.0}}\n    senders_appearing_once: {{min: 0.0, max: 1.0}}\n    singleton_thread_share: {{min: 0.0, max: 1.0}}\n    min_span_months: 1\n    french_thread_min: 0\n    per_class_floor: {{personal: 0, newsletter: 0, transactional: 0, notification: 0, calendar: 0, automated: 0}}\n  taxonomy: [personal]\n  flags: []\ncast:\n  people:\n    - id: P01\n      canonical: {{name: \"Sarah Chen\", organization: null, role: \"director\"}}\n      addresses: [\"sarah@studio.example\"]\n      aliases:\n        - {{form: \"Sarah Chen\", kind: display_name, emails: []}}\n      collision_group: null\n      trap: false\n      appears_in: []\n    - id: P02\n      canonical: {{name: \"Marc Tremblay\", organization: null, role: \"owner\"}}\n      addresses: [\"marc@cafe.example\"]\n      aliases:\n        - {{form: \"Marc Tremblay\", kind: display_name, emails: []}}\n      collision_group: null\n      trap: false\n      appears_in: []\n  organizations: []\npersonas: []\ntimeline:\n  events: []\nmatters:\n{matters}threads:\n{threads}emails:\n{emails}value_tables: []\nstyle:\n  length_histogram: {{\"40-60\": 1.0}}\n  formality: {{casual: 1.0}}\n  greeting_families: [hi_first]\n  signoff_families: [thanks]\n  typo_rate: 0.0\nqueries:\n  - id: Q01\n    question: \"How many emails are about work one?\"\n    lookup:\n      steps:\n        - {{op: emails_of_matter, matter: M01}}\n        - {{op: count}}\n    tie_break: {{rule: none, entity: null}}\n    answer_shape: {{count: integer}}\ncoverage:\n  stress_cases: []\n"
    )
}

#[test]
fn corpus_check_wires_realism_and_surface_verdicts() {
    let world = parse_world(OUT_WORLD).expect("fixture parses");
    let jobs = compile(&world);
    let report = check(&world, &jobs, &BTreeMap::new());
    for name in [
        "strict-evidence-surfaces",
        "greeting-mix",
        "signoff-mix",
        "subject-shapes",
        "length-originals",
        "reply-ratio",
        "messiness",
        "voice-spread",
        "french-share",
        "anchoring-band",
        "thread-law",
    ] {
        assert!(
            report.verdicts.iter().any(|verdict| verdict.name == name),
            "{name} wired into the corpus pass"
        );
    }
}

/// The validator's slot enforcement: a draft whose closing line
/// violates its sign-off family, or whose original subject violates
/// its allocated shape, is an error finding the repair round quotes.
mod slot_enforcement {
    use super::*;
    use anymatter_eval::generate::{validate_email, Severity};

    fn errors_of(job: &EmailJob, envelope: &BodyEnvelope) -> Vec<String> {
        validate_email(job, envelope)
            .into_iter()
            .filter(|finding| finding.severity == Severity::Error)
            .map(|finding| format!("{}/{}", finding.check, finding.message))
            .collect()
    }

    fn personal_job(signoff: &str, shape: &str) -> EmailJob {
        let mut entry = job("E900", "TX", 0);
        entry.email.style_slot.signoff_family = signoff.to_string();
        entry.email.style_slot.subject_shape = shape.to_string();
        entry
    }

    fn body(closing: &str) -> String {
        format!("The plank order cleared and the crew is booked for Tuesday morning.\n\n{closing}")
    }

    #[test]
    fn signoff_family_must_head_the_closing_line() {
        let envelope = |closing: &str| BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: body(closing),
            signature: None,
        };

        let thanks = personal_job("thanks", "words_3_5");
        assert!(errors_of(&thanks, &envelope("Thanks,")).is_empty());
        assert!(errors_of(&thanks, &envelope("Thank you,")).is_empty());
        assert!(errors_of(&thanks, &envelope("Many thanks,")).is_empty());
        assert!(
            errors_of(&thanks, &envelope("Best,"))
                .iter()
                .any(|line| line.starts_with("style-signoff")),
            "a wrong closer is a slot violation"
        );
        assert!(
            errors_of(&thanks, &envelope("See you at the dock."))
                .iter()
                .any(|line| line.starts_with("style-signoff")),
            "no closer at all is a slot violation"
        );

        let regards = personal_job("regards", "words_3_5");
        assert!(errors_of(&regards, &envelope("Warm regards,")).is_empty());
    }

    #[test]
    fn none_family_rejects_any_closer_lead_word() {
        let none = personal_job("none", "words_3_5");
        let envelope = |closing: &str| BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: body(closing),
            signature: None,
        };
        assert!(errors_of(&none, &envelope("Let me know.")).is_empty());
        for closer in [
            "Thanks,",
            "Best,",
            "Merci,",
            "Bien à vous,",
            "Cordialement,",
        ] {
            assert!(
                errors_of(&none, &envelope(closer))
                    .iter()
                    .any(|line| line.starts_with("style-signoff")),
                "'{closer}' must violate the none family"
            );
        }
    }

    #[test]
    fn bare_name_accepts_a_lone_name_line_and_the_signature_carries_it() {
        let bare = personal_job("bare_name", "words_3_5");
        let with_name = BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: body("Marc"),
            signature: None,
        };
        assert!(errors_of(&bare, &with_name).is_empty());

        let with_signature = BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: body("See you tomorrow.").to_string(),
            signature: Some("Marc Tremblay".to_string()),
        };
        assert!(errors_of(&bare, &with_signature).is_empty());

        let with_closer = BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: body("Thanks,"),
            signature: None,
        };
        assert!(errors_of(&bare, &with_closer)
            .iter()
            .any(|line| line.starts_with("style-signoff")));
    }

    #[test]
    fn signature_first_line_may_carry_the_family_closer() {
        let thanks = personal_job("thanks", "words_3_5");
        let envelope = BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: body("See you at the dock.").to_string(),
            signature: Some("Thanks,\nSarah Chen".to_string()),
        };
        assert!(errors_of(&thanks, &envelope).is_empty());
    }

    #[test]
    fn automated_classes_carry_no_signoff_directive_check() {
        let mut entry = job("E901", "TX", 0);
        entry.email.style_slot.signoff_family = "none".to_string();
        entry.email.class = EmailClass::Notification;
        let envelope = BodyEnvelope {
            subject: "four word subject here".to_string(),
            body: "System notice: the queue drained overnight.".to_string(),
            signature: None,
        };
        assert!(errors_of(&entry, &envelope).is_empty());
    }

    #[test]
    fn original_subjects_must_honor_their_allocated_shape() {
        let envelope = |subject: &str| BodyEnvelope {
            subject: subject.to_string(),
            body: body("Thanks,"),
            signature: None,
        };

        let le2 = personal_job("thanks", "le_2_words");
        assert!(errors_of(&le2, &envelope("quick one")).is_empty());
        assert!(errors_of(&le2, &envelope("a three word subject"))
            .iter()
            .any(|line| line.starts_with("style-subject-shape")));

        let mid = personal_job("thanks", "words_3_5");
        assert!(errors_of(&mid, &envelope("dock planks for Tuesday")).is_empty());
        assert!(
            errors_of(&mid, &envelope("planks"))
                .iter()
                .any(|line| line.starts_with("style-subject-shape")),
            "a two-word subject violates the 3-5 shape"
        );
        assert!(errors_of(
            &mid,
            &envelope("a very long subject line that runs on and on")
        )
        .iter()
        .any(|line| line.starts_with("style-subject-shape")));

        let six = personal_job("thanks", "words_6_plus");
        assert!(errors_of(&six, &envelope("a descriptive six or more word subject")).is_empty());
        assert!(errors_of(&six, &envelope("short subject"))
            .iter()
            .any(|line| line.starts_with("style-subject-shape")));
    }

    #[test]
    fn pinned_and_reply_subjects_skip_the_shape_check() {
        let mut reply = personal_job("thanks", "words_3_5");
        reply.spec.position_in_thread = 1;
        let envelope = BodyEnvelope {
            subject: "Re: quick one".to_string(),
            body: body("Thanks,"),
            signature: None,
        };
        assert!(errors_of(&reply, &envelope).is_empty());

        let mut pinned = personal_job("thanks", "empty");
        pinned.spec.subject_pinned = Some(String::new());
        let envelope = BodyEnvelope {
            subject: String::new(),
            body: body("Thanks,"),
            signature: None,
        };
        assert!(
            errors_of(&pinned, &envelope).is_empty(),
            "the pinned empty subject neither flags subject-empty nor the shape check"
        );
    }
}
