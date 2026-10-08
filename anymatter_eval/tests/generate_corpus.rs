//! Contract for the corpus-level checks: trap surfaces stay inside
//! their designated emails, persona writing samples do not bleed into
//! other senders' bodies, each diversity floor reports its numbers, and
//! worst_offenders ranks the planted echo pair. Pure inputs — no LLM,
//! no filesystem, no network.

use anymatter_eval::generate::corpus::{check, worst_offenders};
use anymatter_eval::generate::{compile, BodyEnvelope};
use anymatter_eval::parse_world;
use std::collections::BTreeMap;

const DIVERSITY_WORLD: &str = r#"
meta:
  scenario_id: diversity-fixture
  title: "Diversity fixture"
  seed: 12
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
      persona: PER01
    - id: P02
      canonical: {name: "Marc Tremblay", organization: null, role: "owner"}
      addresses: ["marc@cafe.example"]
      aliases:
        - {form: "Marc Tremblay", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
  organizations: []
personas:
  - id: PER01
    facts:
      - "Runs the studio"
    writing_samples:
      - "The kiln schedule slipped again after maintenance week, so the glaze firing moves to Thursday morning sharp."
timeline:
  events: []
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
  - id: T03
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E03]
    structure: null
  - id: T04
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E04]
    structure: null
  - id: T05
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E05]
    structure: null
  - id: T06
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E06]
    structure: null
emails:
  - id: E01
    thread: T01
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E02
    thread: T02
    date: 2025-01-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E03
    thread: T03
    date: 2025-01-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E04
    thread: T04
    date: 2025-01-13T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E05
    thread: T05
    date: 2025-01-14T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
  - id: E06
    thread: T06
    date: 2025-01-15T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 0.5, neutral: 0.5}
  greeting_families: [hi_first]
  signoff_families: [thanks, best]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

const TRAP_WORLD: &str = r#"
meta:
  scenario_id: trap-fixture
  title: "Trap fixture"
  seed: 13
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
      canonical: {name: "Bob Reyes", organization: null, role: "developer"}
      addresses: ["bob@studio.example"]
      aliases:
        - {form: "Bob Reyes", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P06
      canonical: {name: "Jean Perron", organization: null, role: "editor"}
      addresses: ["jean@fieldnotes.example"]
      aliases:
        - {form: "Jean Perron", kind: display_name, emails: []}
      collision_group: null
      trap: true
      appears_in: [E02]
  organizations: []
personas: []
timeline:
  events: []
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
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Bob Reyes", address: "bob@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E02
    thread: T02
    date: 2025-01-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Bob Reyes", address: "bob@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    mentions: [P06]
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 1.0}
  greeting_families: [hi_first]
  signoff_families: [thanks]
  typo_rate: 0.0
queries:
  - id: Q01
    question: "Who is Nobody Form?"
    lookup:
      steps:
        - {op: resolve_alias, form: "Nobody Form"}
    tie_break: {rule: none, entity: null}
coverage:
  stress_cases: []
"#;

const BODY_A: &str = "The quarterly review slides need one more pass before Friday: the revenue chart still carries last year's axis labels, and the summary bullet about retention contradicts the table two pages later. I will fix both tonight and drop the corrected deck in the shared folder so nobody presents the stale numbers tomorrow morning.";
const BODY_A2: &str = "The quarterly review slides need one more pass before Friday: the revenue chart still carries last year's axis labels, and the summary bullet about retention contradicts the table two pages later. I will fix both before dinner and drop the corrected deck in the shared folder so nobody presents the stale numbers tomorrow morning.";
const BODY_C: &str = "Coffee order for the studio kitchen: the dark roast tin is empty again, the filters are down to the last sleeve, and somebody finished the oat milk without writing it on the list. I will place the usual order on Monday unless someone wants to change the beans we have been drinking since spring started this year.";
const BODY_D: &str = "The printer lease quote arrived with two options: the faster machine costs more per month but halves the wait during deadline weeks, while the compact unit fits the corner by the window and stays quiet enough for calls. I lean toward the compact one because the noise bothered everyone during the last campaign crunch we ran together.";
const BLEED_SENTENCE: &str =
    "The kiln schedule slipped again after maintenance week, so the glaze firing moves to Thursday morning sharp.";
const BODY_BLEED_PLANT: &str = "Hello, quick note from the café: the kiln schedule slipped again after maintenance week, so the glaze firing moves to Thursday morning sharp. Meanwhile the pastry order doubled since the review, and I need the revised invoice before month end to close the books properly with the accountant this quarter.";
const BODY_CLEAN_FROM_P02: &str = "The delivery driver left the crate of cups by the side door this morning, and nobody saw it before noon. I can come by tomorrow after closing to check the condition of the boxes and sign the delivery slip with the courier if you would rather settle everything quickly this week.";

fn envelopes(entries: &[(&str, &str)]) -> BTreeMap<String, BodyEnvelope> {
    entries
        .iter()
        .map(|(id, body)| {
            (
                id.to_string(),
                BodyEnvelope {
                    subject: format!("subject {id}"),
                    body: (*body).to_string(),
                    signature: None,
                },
            )
        })
        .collect()
}

fn envelopes_with_subjects(entries: &[(&str, &str, &str)]) -> BTreeMap<String, BodyEnvelope> {
    entries
        .iter()
        .map(|(id, subject, body)| {
            (
                id.to_string(),
                BodyEnvelope {
                    subject: (*subject).to_string(),
                    body: (*body).to_string(),
                    signature: None,
                },
            )
        })
        .collect()
}

fn diversity_world() -> anymatter_eval::schema::World {
    parse_world(DIVERSITY_WORLD).expect("diversity fixture parses")
}

fn trap_world() -> anymatter_eval::schema::World {
    parse_world(TRAP_WORLD).expect("trap fixture parses")
}

fn verdict<'a>(
    report: &'a anymatter_eval::generate::CorpusReport,
    name: &str,
) -> &'a anymatter_eval::generate::Verdict {
    report
        .verdicts
        .iter()
        .find(|verdict| verdict.name == name)
        .unwrap_or_else(|| panic!("verdict {name} present"))
}

#[test]
fn trap_surfaces_leak_only_outside_designated_emails() {
    let world = trap_world();
    let jobs = compile(&world);
    let with_trap_named = "Hi Bob, the newsletter pitch from Jean Perron arrived this morning and it reads well against the plan we sketched last month for the spring issue, so please look it over before the editorial call tomorrow afternoon.";
    let envelopes = envelopes(&[("E01", with_trap_named), ("E02", with_trap_named)]);
    let report = check(&world, &jobs, &envelopes);

    assert_eq!(report.trap_leaks.len(), 1, "{:?}", report.trap_leaks);
    assert!(
        report.trap_leaks[0].contains("E01") && report.trap_leaks[0].contains("Jean Perron"),
        "{}",
        report.trap_leaks[0]
    );
    assert!(
        !report.trap_leaks.iter().any(|line| line.contains("E02")),
        "E02 designates the trap via its mention, so the surface is legal there"
    );
    assert!(
        !report.gate_lines.is_empty(),
        "the answer-key gate is wired in"
    );
    assert!(
        report.gate_lines.iter().any(|line| line.contains("Q01")),
        "{:?}",
        report.gate_lines
    );
    assert!(!report.ok());
}

#[test]
fn trap_email_addresses_are_contained_like_name_surfaces() {
    let world = trap_world();
    let jobs = compile(&world);
    let addresses_only = "Hi Bob, the pitch arrived this morning from jean@fieldnotes.example and it reads well against the plan we sketched last month for the spring issue, so please look it over before the editorial call tomorrow afternoon.";
    let envelopes = envelopes(&[("E01", addresses_only), ("E02", addresses_only)]);
    let report = check(&world, &jobs, &envelopes);

    assert_eq!(report.trap_leaks.len(), 1, "{:?}", report.trap_leaks);
    assert!(
        report.trap_leaks[0].contains("E01")
            && report.trap_leaks[0].contains("jean@fieldnotes.example"),
        "the trap's address is identity, not just its names: {}",
        report.trap_leaks[0]
    );
    assert!(
        !report.trap_leaks.iter().any(|line| line.contains("E02")),
        "the designated email may carry the trap's address"
    );
}

#[test]
fn persona_bleed_fires_on_planted_sample_grams_only() {
    let world = diversity_world();
    let jobs = compile(&world);
    let owner_echo = format!("{BLEED_SENTENCE} {BODY_A}");
    let envelopes = envelopes(&[
        ("E01", owner_echo.as_str()),
        ("E05", BODY_BLEED_PLANT),
        ("E06", BODY_CLEAN_FROM_P02),
    ]);
    let report = check(&world, &jobs, &envelopes);

    assert_eq!(
        report.persona_bleeds.len(),
        1,
        "{:?}",
        report.persona_bleeds
    );
    let line = &report.persona_bleeds[0];
    assert!(
        line.contains("E05") && line.contains("PER01") && line.contains("P02"),
        "{line}"
    );
    assert!(
        !line.contains("E01"),
        "the persona's owner echoing their own samples is not a bleed: {line}"
    );
    assert!(
        !report
            .persona_bleeds
            .iter()
            .any(|line| line.contains("E06")),
        "unrelated phrasing from the same other sender stays quiet"
    );
}

#[test]
fn length_floor_fails_on_uniform_too_short_bodies() {
    let world = diversity_world();
    let jobs = compile(&world);
    let short = "Thanks for the update today.";
    let envelopes = envelopes(&[
        ("E01", short),
        ("E02", short),
        ("E03", short),
        ("E04", short),
        ("E05", short),
        ("E06", short),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let length = verdict(&report, "length-fidelity");

    assert!(!length.pass);
    assert!(
        length.detail.contains("0/6"),
        "the detail shows the numbers: {}",
        length.detail
    );
}

#[test]
fn distinct2_floor_fails_on_repetitive_same_sender_bodies() {
    let world = diversity_world();
    let jobs = compile(&world);
    let repetitive = "The status line stays green while the nightly build churns through the suite again and again tonight."
        .repeat(4);
    let envelopes = envelopes(&[
        ("E01", &repetitive),
        ("E02", &repetitive),
        ("E03", &repetitive),
        ("E04", &repetitive),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let distinct = verdict(&report, "distinct-2");

    assert!(!distinct.pass);
    assert!(
        distinct.detail.contains("0.") && distinct.detail.contains("1 senders"),
        "{}",
        distinct.detail
    );
}

#[test]
fn nn_similarity_names_the_planted_near_duplicates() {
    let world = diversity_world();
    let jobs = compile(&world);
    let envelopes = envelopes(&[
        ("E01", BODY_A),
        ("E02", BODY_A2),
        ("E03", BODY_C),
        ("E04", BODY_D),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let nn = verdict(&report, "nn-similarity");

    assert!(!nn.pass, "{}", nn.detail);
    assert!(
        nn.detail.contains("E01") && nn.detail.contains("E02"),
        "the offending pair is named: {}",
        nn.detail
    );
}

const OPEN_HI: &str = "Hi Bob,\n\n";
const OPEN_HELLO: &str = "Hello Sarah,\n\n";
const OPEN_HEY: &str = "Hey Sarah,\n\n";
const OPEN_DEAR: &str = "Dear Sarah,\n\n";
const OPEN_BONJOUR: &str = "Bonjour Sarah,\n\n";
const OPEN_MORNING: &str = "Morning Sarah,\n\n";
const OPEN_NONE: &str = "—thanks for the note; here is where things stand.\n\n";

fn greeted(prefix: &str, body: &str) -> String {
    format!("{prefix}{body}")
}

#[test]
fn greeting_variety_measures_accepted_body_openers_not_world_families() {
    let world = diversity_world();
    let jobs = compile(&world);
    assert!(
        jobs.iter()
            .all(|job| job.email.style_slot.greeting_family == "hi_first"),
        "the fixture stamps one world family on every email, so only output can vary"
    );

    let stamped = envelopes(&[
        ("E01", &greeted(OPEN_HI, BODY_A)),
        ("E02", &greeted(OPEN_HI, BODY_A2)),
        ("E03", &greeted(OPEN_HI, BODY_C)),
        ("E04", &greeted(OPEN_HI, BODY_D)),
        ("E05", &greeted(OPEN_HI, BODY_CLEAN_FROM_P02)),
        ("E06", &greeted(OPEN_HI, BODY_BLEED_PLANT)),
    ]);
    let report = check(&world, &jobs, &stamped);
    let greeting_verdict = verdict(&report, "greeting-variety");
    assert!(!greeting_verdict.pass);
    assert!(
        greeting_verdict.detail.contains("1 distinct")
            && greeting_verdict.detail.contains("hi 6")
            && greeting_verdict.detail.contains("6/6"),
        "six identical openers read as one stamped greeting: {}",
        greeting_verdict.detail
    );

    let varied = envelopes(&[
        ("E01", &greeted(OPEN_HI, BODY_A)),
        ("E02", &greeted(OPEN_HELLO, BODY_A2)),
        ("E03", &greeted(OPEN_MORNING, BODY_C)),
        ("E04", &greeted(OPEN_HEY, BODY_D)),
        ("E05", &greeted(OPEN_DEAR, BODY_CLEAN_FROM_P02)),
        ("E06", &greeted(OPEN_BONJOUR, BODY_BLEED_PLANT)),
    ]);
    let report = check(&world, &jobs, &varied);
    let greeting_verdict = verdict(&report, "greeting-variety");
    assert!(greeting_verdict.pass, "{}", greeting_verdict.detail);
    assert!(
        greeting_verdict.detail.contains("6 distinct")
            && greeting_verdict.detail.contains("bonjour 1")
            && greeting_verdict.detail.contains("1/6"),
        "distinct openers count even under one world family: {}",
        greeting_verdict.detail
    );
}

#[test]
fn greeting_variety_fails_when_one_opener_dominates() {
    let world = diversity_world();
    let jobs = compile(&world);
    let envelopes = envelopes(&[
        ("E01", &greeted(OPEN_HI, BODY_A)),
        ("E02", &greeted(OPEN_HI, BODY_A2)),
        ("E03", &greeted(OPEN_HI, BODY_C)),
        ("E04", &greeted(OPEN_HI, BODY_D)),
        ("E05", &greeted(OPEN_HEY, BODY_CLEAN_FROM_P02)),
        ("E06", &greeted(OPEN_DEAR, BODY_BLEED_PLANT)),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let greeting_verdict = verdict(&report, "greeting-variety");

    assert!(!greeting_verdict.pass);
    assert!(
        greeting_verdict.detail.contains("4/6") && greeting_verdict.detail.contains("3 distinct"),
        "a dominant opener fails even beside distinct wordings: {}",
        greeting_verdict.detail
    );
}

#[test]
fn greeting_variety_buckets_no_greeting_openers_of_their_own() {
    let world = diversity_world();
    let jobs = compile(&world);
    let envelopes = envelopes(&[
        ("E01", &greeted(OPEN_HI, BODY_A)),
        ("E02", &greeted(OPEN_HELLO, BODY_A2)),
        ("E03", &greeted(OPEN_HEY, BODY_C)),
        ("E04", &greeted(OPEN_DEAR, BODY_D)),
        ("E05", &greeted(OPEN_BONJOUR, BODY_CLEAN_FROM_P02)),
        ("E06", &greeted(OPEN_NONE, BODY_BLEED_PLANT)),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let greeting_verdict = verdict(&report, "greeting-variety");

    assert!(greeting_verdict.pass, "{}", greeting_verdict.detail);
    assert!(
        greeting_verdict.detail.contains("none 1"),
        "a body with no greeting word is its own bucket: {}",
        greeting_verdict.detail
    );
}

#[test]
fn greeting_variety_excludes_cold_shape_jobs() {
    let world = diversity_world();
    let mut jobs = compile(&world);
    jobs.iter_mut()
        .find(|job| job.spec.email_id == "E06")
        .unwrap()
        .spec
        .cold_shape = true;
    let envelopes = envelopes(&[
        ("E01", &greeted(OPEN_HI, BODY_A)),
        ("E02", &greeted(OPEN_HELLO, BODY_A2)),
        ("E03", &greeted(OPEN_MORNING, BODY_C)),
        ("E04", &greeted(OPEN_HEY, BODY_D)),
        ("E05", &greeted(OPEN_DEAR, BODY_CLEAN_FROM_P02)),
        ("E06", &greeted("Salutations,\n\n", BODY_BLEED_PLANT)),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let greeting_verdict = verdict(&report, "greeting-variety");

    assert!(greeting_verdict.pass, "{}", greeting_verdict.detail);
    assert!(
        !greeting_verdict.detail.contains("salutations")
            && greeting_verdict.detail.contains("1/5")
            && greeting_verdict.detail.contains("5 distinct"),
        "the cold-shape job carries no greeting by design and never counts: {}",
        greeting_verdict.detail
    );
}

#[test]
fn worst_offenders_ranks_the_echo_pair_and_length_misses() {
    let world = diversity_world();
    let jobs = compile(&world);

    let echo_pair = envelopes(&[
        ("E01", BODY_A),
        ("E02", BODY_A2),
        ("E03", BODY_C),
        ("E04", BODY_D),
    ]);
    assert_eq!(
        worst_offenders(&world, &jobs, &echo_pair, 2),
        vec!["E01".to_string(), "E02".to_string()],
        "the near-duplicate pair outranks everything"
    );
    assert!(worst_offenders(&world, &jobs, &echo_pair, 1)
        .first()
        .is_some_and(|id| id == "E01" || id == "E02"));

    let with_length_miss = envelopes(&[
        ("E01", BODY_A),
        ("E02", BODY_A2),
        ("E03", "Thanks for the update today."),
    ]);
    // The near-duplicate pair carries the raw similarity plus the
    // at-cap twin boost, so it outranks a plain length miss — the
    // repair round must spend its slots on the echo first.
    assert_eq!(
        worst_offenders(&world, &jobs, &with_length_miss, 1),
        vec!["E01".to_string()],
        "the near-duplicate pair outranks an out-of-band body"
    );
    assert_eq!(
        worst_offenders(&world, &jobs, &with_length_miss, 3),
        vec!["E01".to_string(), "E02".to_string(), "E03".to_string()],
        "the length miss still rides the list behind the twins"
    );

    let clean = envelopes(&[("E01", BODY_A), ("E03", BODY_C)]);
    assert!(
        worst_offenders(&world, &jobs, &clean, 2).is_empty(),
        "diverse in-band bodies produce no offenders"
    );
}

#[test]
fn worst_offenders_target_persona_bleed_offenders() {
    let world = diversity_world();
    let jobs = compile(&world);
    // E05 (P02's email) lifts PER01's sample sentence; nothing else
    // ails. The bleed alone must fund a repair slot.
    let planted = envelopes(&[
        ("E01", BODY_A),
        ("E03", BODY_C),
        ("E04", BODY_D),
        ("E05", BODY_BLEED_PLANT),
    ]);
    let offenders = worst_offenders(&world, &jobs, &planted, 4);
    assert!(
        offenders.iter().any(|id| id == "E05"),
        "the bleed offender rides the list: {offenders:?}"
    );
    assert_eq!(offenders.first(), Some(&"E05".to_string()));
    assert!(
        worst_offenders(&world, &jobs, &planted, 1) == vec!["E05".to_string()],
        "with one slot the bleed takes it"
    );
}

#[test]
fn persona_bleed_ignores_one_common_phrase_but_flags_a_lifted_sentence() {
    let world = diversity_world();
    let jobs = compile(&world);
    let idiom = "I want to make sure we are aligned on the dates before anything ships out to the venue this week.";
    let idiom_set = envelopes(&[
        ("E01", BODY_A),
        ("E05", idiom),
        ("E06", BODY_CLEAN_FROM_P02),
    ]);
    let report = check(&world, &jobs, &idiom_set);
    assert!(
        report.persona_bleeds.is_empty(),
        "a single generic phrase is not a bleed: {:?}",
        report.persona_bleeds
    );

    let lifted = format!("{idiom} {BLEED_SENTENCE}");
    let lifted_set = envelopes(&[
        ("E01", BODY_A),
        ("E05", lifted.as_str()),
        ("E06", BODY_CLEAN_FROM_P02),
    ]);
    let report = check(&world, &jobs, &lifted_set);
    assert_eq!(
        report.persona_bleeds.len(),
        1,
        "{:?}",
        report.persona_bleeds
    );
}

const ECHO_WORLD: &str = r#"
meta:
  scenario_id: echo-fixture
  title: "Subject echo fixture"
  seed: 14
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
  - id: T03
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E03]
    structure: null
  - id: T04
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E04]
    structure: null
  - id: T05
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E05]
    structure: null
  - id: T06
    kind: subject_collision
    subject_pinned: "RE: Meeting"
    collides_with: T07
    emails: [E06]
    structure: null
  - id: T07
    kind: subject_collision
    subject_pinned: "RE: Meeting"
    collides_with: T06
    emails: [E07]
    structure: null
  - id: T08
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E08, E09, E10, E11]
    structure:
      - {email: E09, parent: E08, omit_references: false}
      - {email: E10, parent: E09, omit_references: false}
      - {email: E11, parent: E10, omit_references: false}
emails:
  - id: E01
    thread: T01
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E02
    thread: T02
    date: 2025-01-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hey, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E03
    thread: T03
    date: 2025-01-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_full, signoff_family: best, typo_budget: 0, phone_sent: false}
  - id: E04
    thread: T04
    date: 2025-01-13T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: dear_full, signoff_family: regards, typo_budget: 0, phone_sent: false}
  - id: E05
    thread: T05
    date: 2025-01-14T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: none, signoff_family: cheers, typo_budget: 0, phone_sent: false}
  - id: E06
    thread: T06
    date: 2025-01-15T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E07
    thread: T07
    date: 2025-01-16T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hey, signoff_family: best, typo_budget: 0, phone_sent: false}
  - id: E08
    thread: T08
    date: 2025-01-17T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E09
    thread: T08
    date: 2025-01-18T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hello_first, signoff_family: best, typo_budget: 0, phone_sent: false}
  - id: E10
    thread: T08
    date: 2025-01-19T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
  - id: E11
    thread: T08
    date: 2025-01-20T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hello_first, signoff_family: best, typo_budget: 0, phone_sent: false}
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 0.6, neutral: 0.4}
  greeting_families: [hi_first, hey, hi_full, dear_full, none]
  signoff_families: [thanks, best, regards, cheers]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

fn echo_world() -> anymatter_eval::schema::World {
    parse_world(ECHO_WORLD).expect("echo fixture parses")
}

#[test]
fn subject_echo_fails_past_two_accepts_and_exempts_pinned_pairs() {
    let world = echo_world();
    let jobs = compile(&world);
    let envelopes = envelopes_with_subjects(&[
        ("E01", "Re: Weekly status update", BODY_A),
        ("E02", "RE: weekly status update", BODY_C),
        ("E03", "Weekly Status Update", BODY_D),
        ("E04", "Fwd: weekly status update", BODY_BLEED_PLANT),
        ("E05", "weekly status update", BODY_CLEAN_FROM_P02),
        ("E06", "RE: Meeting", BODY_A2),
        ("E07", "RE: Meeting", BODY_D),
    ]);
    let report = check(&world, &jobs, &envelopes);
    let echo = verdict(&report, "subject-echo");

    assert!(!echo.pass, "{}", echo.detail);
    for id in ["E01", "E02", "E03", "E04", "E05"] {
        assert!(
            echo.detail.contains(id),
            "the offender set names {id}: {}",
            echo.detail
        );
    }
    assert!(
        echo.detail.contains("weekly status update"),
        "the detail carries the normalized subject: {}",
        echo.detail
    );
    assert!(
        !echo.detail.contains("E06") && !echo.detail.contains("E07"),
        "the pinned subject-collision pair is exempt: {}",
        echo.detail
    );
}

#[test]
fn subject_echo_ignores_a_thread_sharing_its_own_subject() {
    let world = echo_world();
    let jobs = compile(&world);
    // One 4-email thread carrying its opener's subject on every reply:
    // the thread law in action, never an echo.
    let envelopes = envelopes_with_subjects(&[
        ("E08", "Weekly status update", BODY_A),
        ("E09", "Re: Weekly status update", BODY_C),
        ("E10", "RE: weekly status update", BODY_D),
        ("E11", "Fwd: weekly status update", BODY_BLEED_PLANT),
    ]);
    let report = check(&world, &jobs, &envelopes);
    assert!(
        verdict(&report, "subject-echo").pass,
        "a thread repeating its own subject is not an echo"
    );

    // Three unrelated singleton threads join the subject: four distinct
    // threads on one line trips the cap.
    let mut crowded = envelopes.clone();
    crowded.extend(envelopes_with_subjects(&[
        ("E01", "Re: Weekly status update", BODY_A),
        ("E02", "RE: weekly status update", BODY_C),
        ("E03", "Weekly Status Update", BODY_D),
    ]));
    let report = check(&world, &jobs, &crowded);
    let echo = verdict(&report, "subject-echo");
    assert!(!echo.pass, "{}", echo.detail);
    for id in ["E08", "E09", "E01", "E02", "E03"] {
        assert!(
            echo.detail.contains(id),
            "every thread member on the echoed subject is named: {id}: {}",
            echo.detail
        );
    }
}

#[test]
fn subject_echo_passes_at_two_shared_subjects() {
    let world = echo_world();
    let jobs = compile(&world);
    let envelopes = envelopes_with_subjects(&[
        ("E01", "Re: Weekly status update", BODY_A),
        ("E02", "RE: weekly status update", BODY_C),
        ("E06", "RE: Meeting", BODY_A2),
        ("E07", "RE: Meeting", BODY_D),
    ]);
    let report = check(&world, &jobs, &envelopes);
    assert!(
        verdict(&report, "subject-echo").pass,
        "two sharers plus the exempt pinned pair stay legal"
    );

    let envelopes = envelopes_with_subjects(&[
        ("E01", "Re: Weekly status update", BODY_A),
        ("E02", "RE: weekly status update", BODY_C),
        ("E03", "Weekly Status Update", BODY_D),
    ]);
    let report = check(&world, &jobs, &envelopes);
    assert!(
        !verdict(&report, "subject-echo").pass,
        "the third sharer trips the verdict"
    );
}

#[test]
fn worst_offenders_include_subject_echo_members() {
    let world = echo_world();
    let jobs = compile(&world);
    let envelopes = envelopes_with_subjects(&[
        ("E01", "Re: Weekly status update", BODY_A),
        ("E02", "RE: weekly status update", BODY_C),
        ("E03", "Weekly Status Update", BODY_D),
        ("E04", "Fwd: weekly status update", BODY_BLEED_PLANT),
        ("E05", "weekly status update", BODY_CLEAN_FROM_P02),
    ]);
    let offenders = worst_offenders(&world, &jobs, &envelopes, 10);
    for id in ["E01", "E02", "E03", "E04", "E05"] {
        assert!(
            offenders.iter().any(|offender| offender == id),
            "{id} rides the echo into the offender list: {offenders:?}"
        );
    }

    let distinct = envelopes_with_subjects(&[
        ("E01", "Re: Weekly status update", BODY_A),
        ("E02", "Print schedule this week", BODY_C),
        ("E03", "Palette feedback", BODY_D),
    ]);
    assert!(
        worst_offenders(&world, &jobs, &distinct, 5).is_empty(),
        "distinct in-band subjects produce no offenders"
    );
}
