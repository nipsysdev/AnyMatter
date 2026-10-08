//! Contract for the generation runner: thread-sequential generation
//! behind the worker pool, the repair ladder, exhaustion flagging,
//! cache resume keyed by generator vintage, model-call retries and
//! their circuit breaker, the diversity round's corpus gate, and
//! reply prompts quoting their parent verbatim — all against a
//! scripted fake client. No test touches the network or reads an
//! API key.

use anymatter_eval::generate::runner::{run, CachedBody, RunError, RunnerConfig};
use anymatter_eval::generate::{
    compile, validate_email, BodyEnvelope, Severity, GENERATOR_VINTAGE,
};
use anymatter_eval::glm::{GlmClient, GlmError};
use anymatter_eval::parse_world;
use anymatter_eval::schema::World;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

const RUNNER_WORLD: &str = r#"
meta:
  scenario_id: runner-fixture
  title: "Runner fixture"
  seed: 11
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
        - {form: "Sadie", kind: nickname, emails: [E04]}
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
    - id: P03
      canonical: {name: "Devi Rao", organization: null, role: "designer"}
      addresses: ["devi@studio.example"]
      aliases:
        - {form: "Devi Rao", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P04
      canonical: {name: "Bob Reyes", organization: null, role: "developer"}
      addresses: ["bob@studio.example"]
      aliases:
        - {form: "Bob Reyes", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P05
      canonical: {name: "Nina Patel", organization: null, role: "framer"}
      addresses: ["nina@frame.example"]
      aliases:
        - {form: "Nina Patel", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P06
      canonical: {name: "Omar Haddad", organization: null, role: "printer"}
      addresses: ["omar@print.example"]
      aliases:
        - {form: "Omar Haddad", kind: display_name, emails: []}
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
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E01, E02]
    structure:
      - {email: E02, parent: E01, omit_references: false}
  - id: T02
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E03]
    structure: null
  - id: T03
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E04]
    structure: null
  - id: T04
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E05]
    structure: null
  - id: T05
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
    notes: "E01 kickoff thanks"
  - id: E02
    thread: T01
    date: 2025-01-11T10:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hello_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E02 schedule confirmation"
  - id: E03
    thread: T02
    date: 2025-01-13T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P03, organization: null, alias: "Devi Rao", address: "devi@studio.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: morning_name, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E03 palette progress"
  - id: E04
    thread: T03
    date: 2025-01-14T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P04, organization: null, alias: "Bob Reyes", address: "bob@studio.example"}
    to:
      - {person: P01, organization: null, alias: "Sadie", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hey, signoff_family: cheers, typo_budget: 0, phone_sent: false}
    notes: "E04 staging preview"
  - id: E05
    thread: T04
    date: 2025-01-15T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P05, organization: null, alias: "Nina Patel", address: "nina@frame.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: dear_full, signoff_family: regards, typo_budget: 0, phone_sent: false}
    notes: "E05 boards arrived"
  - id: E06
    thread: T05
    date: 2025-01-16T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P06, organization: null, alias: "Omar Haddad", address: "omar@print.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: good_morning, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E06 paper stock"
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 0.5, neutral: 0.5}
  greeting_families: [hi_first, hey, dear_full]
  signoff_families: [thanks, best, cheers, regards]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

const E01_BODY: &str = "Hi Marc,\n\nThanks for making time on Monday. The kickoff gave us everything we need to start the rebrand work: I will draft the first mark explorations this week, share them with you for comments, and then we can plan the signage visit together. Does Thursday morning work for a quick call to walk through the direction before anything goes further?\n\nThanks,";
const E02_BODY: &str = "Hello Sarah,\n\nThursday morning works well for me, and the call will help me explain the café side of the schedule. I have the old brand files ready to send over, including the signage drawings from the previous owner. If the studio can keep the invoice timeline we discussed, I will confirm everything by Friday afternoon so the team can move.\n\nBest,";
const E03_BODY: &str = "Morning Sarah,\n\nA quick palette update after the kickoff: the warm option needs one more pass under daylight, mostly because the wall paint at the café changes how the neutrals read in photographs. I will bring printed swatches to the studio on Tuesday so we can compare them against the current colors side by side before anything goes out.\n\nBest,";
const E04_BODY: &str = "Hey Sadie,\n\nThe staging preview for the rebrand is live and ready for review. I pushed the new build last night after fixing the contact form, and the login link now survives a full session without expiring early. Try the preview on your phone before Friday, because I want to close the remaining tickets before the walkthrough next week.\n\nCheers,";
const E05_BODY: &str = "Dear Sarah,\n\nNina Patel from the framing workshop here. The three display boards you ordered arrived this morning, and the mounting hardware matches the specifications you sent in March. I can deliver everything to the studio on Wednesday afternoon, or you can collect the boards yourself if the delivery date conflicts with your production schedule this month.\n\nRegards,";
const E06_BODY: &str = "Good morning Sarah,\n\nOmar Haddad at the print shop here. The paper samples for the new stationery arrived, and the uncoated stock you wanted weighs more than the previous batch, which changes the folding slightly. I will cut a trial set of letterheads tomorrow so you can judge the weight in person before we commit the full order this month.\n\nBest,";

const E04_BAD_BODY: &str = "Hey there,\n\nThe staging preview for the rebrand is live and ready for review. I pushed the new build last night after fixing the contact form, and the login link now survives a full session without expiring early. Try the preview on your phone before Friday, because I want to close the remaining tickets before the walkthrough next week.";
const E05_BAD_BODY: &str = "Dear friend,\n\nThe three display boards you ordered arrived this morning, and the mounting hardware matches the specifications you sent in March. Bob Reyes dropped by the workshop and says the mounting hardware suits the studio walls. I can deliver everything on Wednesday afternoon, or you can collect the boards yourself if the delivery date conflicts with your production schedule this month.";

const E01_LEAK_BODY: &str = "Hi Marc,\n\nBob Reyes asked me to pass along his thanks for making time on Monday. The kickoff gave us everything we need to start the rebrand work, and the first mark explorations will reach you this week before we plan the signage visit together at the studio.";
const E03_SHORT_BODY: &str = "Morning Sarah,\n\nSwatches arrive Tuesday.\n\nBest,";
const E06_SHORT_BODY: &str = "Good morning Sarah,\n\nDone.\n\nBest,";
const E06_LEAK_BODY: &str = "Good morning Sarah,\n\nBob Reyes stopped by the shop this morning and asked about the stationery order, so the paper samples you wanted will wait until he collects his own delivery from us later this week before anything else moves at the studio.";

fn http_401() -> GlmError {
    GlmError::Http {
        status: 401,
        body: "bad key".to_string(),
    }
}

const E01_SUBJECT: &str = "Kickoff follow-up for Marc Tremblay";
/// The runner pins E02's reply subject to the opener's line with Re:
/// applied once, and the prompt's Subject line becomes the pin
/// directive — the fake client keys its scripts on that line.
const E02_PINNED_SUBJECT: &str = "Re: Kickoff follow-up for Marc Tremblay";
const E02_PINNED_KEY: &str =
    "Subject pinned by the world: use EXACTLY \"Re: Kickoff follow-up for Marc Tremblay\"";

const GOOD: &[(&str, &str, &str, &str)] = &[
    ("E01 kickoff thanks", E01_SUBJECT, E01_BODY, "Sarah Chen"),
    (
        E02_PINNED_KEY,
        E02_PINNED_SUBJECT,
        E02_BODY,
        "Marc Tremblay",
    ),
    (
        "E03 palette progress",
        "Palette update for Sarah Chen",
        E03_BODY,
        "Devi Rao",
    ),
    (
        "E04 staging preview",
        "Staging preview for Sadie",
        E04_BODY,
        "Bob Reyes",
    ),
    (
        "E05 boards arrived",
        "Display boards for Sarah Chen",
        E05_BODY,
        "Nina Patel",
    ),
    (
        "E06 paper stock",
        "Paper samples for Sarah Chen",
        E06_BODY,
        "Omar Haddad",
    ),
];

enum Reply {
    Ok(String),
    Err(GlmError),
}

/// Responses are keyed by the spec section's `Subject:` line — the one
/// per-email-unique prompt text fully under fixture control, since
/// email ids never appear in prompts and From/To lines can repeat
/// across emails from the same sender.
struct FakeClient {
    scripts: Mutex<HashMap<String, VecDeque<Reply>>>,
    prompts: Mutex<Vec<(String, String)>>,
    calls: AtomicUsize,
}

impl FakeClient {
    fn new() -> Self {
        FakeClient {
            scripts: Mutex::new(HashMap::new()),
            prompts: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }

    fn script(&self, key: &str, replies: Vec<Reply>) {
        self.scripts
            .lock()
            .unwrap()
            .insert(key.to_string(), replies.into());
    }

    fn script_all_good(&self) {
        for (key, subject, body, signature) in GOOD {
            self.script(
                key,
                vec![Reply::Ok(envelope_json(subject, body, Some(signature)))],
            );
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn prompts_for(&self, key: &str) -> Vec<String> {
        self.prompts
            .lock()
            .unwrap()
            .iter()
            .filter(|(seen, _)| seen == key)
            .map(|(_, user)| user.clone())
            .collect()
    }
}

impl GlmClient for FakeClient {
    fn complete_json(
        &self,
        _system: &str,
        user: &str,
        _temperature: f64,
        _thinking: bool,
    ) -> Result<String, GlmError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let key = spec_subject(user).expect("every generated prompt carries a spec section");
        self.prompts
            .lock()
            .unwrap()
            .push((key.clone(), user.to_string()));
        let mut scripts = self.scripts.lock().unwrap();
        let script = scripts
            .get_mut(&key)
            .unwrap_or_else(|| panic!("no scripted replies for '{key}'"));
        match script
            .pop_front()
            .unwrap_or_else(|| panic!("script for '{key}' exhausted"))
        {
            Reply::Ok(raw) => Ok(raw),
            Reply::Err(err) => Err(err),
        }
    }
}

fn spec_subject(user: &str) -> Option<String> {
    let spec = user.split("## Your spec").nth(1)?;
    spec.lines()
        .find(|line| line.starts_with("Subject: "))
        .map(|line| line["Subject: ".len()..].to_string())
}

fn envelope_json(subject: &str, body: &str, signature: Option<&str>) -> String {
    serde_json::json!({
        "subject": subject,
        "body": body,
        "signature": signature,
    })
    .to_string()
}

fn runner_world() -> World {
    parse_world(RUNNER_WORLD).expect("runner fixture parses")
}

fn temp_out(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anymatter-gen-runner-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp out dir");
    dir
}

fn read_cache(out: &Path, email_id: &str) -> CachedBody {
    let raw = std::fs::read_to_string(out.join("bodies").join(format!("{email_id}.json")))
        .unwrap_or_else(|err| panic!("cache for {email_id}: {err}"));
    serde_json::from_str(&raw).unwrap_or_else(|err| panic!("cache for {email_id} parses: {err}"))
}

#[test]
fn happy_path_generates_every_body_and_passes_the_corpus() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    let out = temp_out("happy");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert_eq!(report.generated, 6);
    assert_eq!(report.reused, 0);
    assert!(report.flagged.is_empty(), "{:?}", report.flagged);
    assert!(report.corpus.ok(), "{:?}", report.corpus);
    assert!(report.ok());
    assert_eq!(fake.calls(), 6, "one call per email, no diversity round");
    assert!(!report.diversity_round);
    assert_eq!(report.attempts_histogram.get(&1), Some(&6));

    let jobs = compile(&world);
    for job in &jobs {
        let cached = read_cache(&out, &job.spec.email_id);
        assert!(!cached.flagged, "{}", job.spec.email_id);
        assert!(
            cached.findings.is_empty(),
            "{}: {:?}",
            job.spec.email_id,
            cached.findings
        );
        let errors: Vec<_> = validate_email(job, &cached.envelope)
            .into_iter()
            .filter(|finding| finding.severity == Severity::Error)
            .collect();
        assert!(errors.is_empty(), "{}: {errors:?}", job.spec.email_id);
    }
}

#[test]
fn reply_prompt_quotes_the_parent_body_verbatim() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    let out = temp_out("thread-order");
    run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    let prompts = fake.prompts_for(E02_PINNED_KEY);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("### Previous email (verbatim)"));
    assert!(
        prompts[0].contains(E01_BODY),
        "the reply prompt must embed the parent's generated body verbatim"
    );
}

const CHAIN3_WORLD: &str = r#"
meta:
  scenario_id: chain3-fixture
  title: "Chain3 fixture"
  seed: 21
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
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E01, E02, E03]
    structure:
      - {email: E02, parent: E01, omit_references: false}
      - {email: E03, parent: E02, omit_references: false}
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
    notes: "E01 opener opens the visit planning"
  - id: E02
    thread: T01
    date: 2025-01-11T10:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: hello_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E02 middle confirms the visit window"
  - id: E03
    thread: T01
    date: 2025-01-12T11:00:00Z
    class: notification
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: neutral, greeting_family: none, signoff_family: none, typo_budget: 0, phone_sent: false}
    notes: "E03 tail posts the sign system status"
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

const E01_CHAIN_BODY: &str = "Hi Marc,\n\nCan we lock the signage visit for the week after next? I want to walk the wall with the measurements in hand before the fabricator starts, and your morning window works best for me. If the café can keep that slot, I will book the survey and send the confirmation right after.\n\nThanks,";
const E02_CHAIN_BODY: &str = "Hello Sarah,\n\nThe week after next works for the signage visit, and mornings stay quiet at the café until the lunch rush. I will have the wall clear and the old sign panel down by then, so the measurements can happen in one pass without waiting on anything from my side.\n\nBest,";
const E03_CHAIN_BODY: &str = "The studio printer reports the toner kit is seated correctly and the queue is empty. The next maintenance window opens on the first Monday of next month, and the tray alignment finished without errors, so no action is needed before the current signage proof run completes at the studio.";

#[test]
fn a_chain_pins_every_reply_subject_to_the_opener_exactly_once() {
    let world = parse_world(CHAIN3_WORLD).expect("chain3 fixture parses");
    let fake = Arc::new(FakeClient::new());
    let pin_key =
        "Subject pinned by the world: use EXACTLY \"Re: Kickoff follow-up for Marc Tremblay\"";
    fake.script(
        "E01 opener opens the visit planning",
        vec![Reply::Ok(envelope_json(
            "Kickoff follow-up for Marc Tremblay",
            E01_CHAIN_BODY,
            Some("Sarah Chen"),
        ))],
    );
    // E02 and E03 share the pinned Subject line, so one script serves
    // both in generation order; E03 is automated and still gets the
    // pinned reply subject.
    fake.script(
        pin_key,
        vec![
            Reply::Ok(envelope_json(
                "Re: Kickoff follow-up for Marc Tremblay",
                E02_CHAIN_BODY,
                Some("Marc Tremblay"),
            )),
            Reply::Ok(envelope_json(
                "Re: Kickoff follow-up for Marc Tremblay",
                E03_CHAIN_BODY,
                None,
            )),
        ],
    );
    let out = temp_out("chain3");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert!(report.flagged.is_empty(), "{:?}", report.flagged);
    assert_eq!(fake.calls(), 3, "every email generates in one attempt");
    assert_eq!(
        read_cache(&out, "E02").envelope.subject,
        "Re: Kickoff follow-up for Marc Tremblay"
    );
    assert_eq!(
        read_cache(&out, "E03").envelope.subject,
        "Re: Kickoff follow-up for Marc Tremblay",
        "an automated in-thread reply carries the pinned subject too"
    );

    let prompts = fake.prompts_for(pin_key);
    assert_eq!(prompts.len(), 2);
    for prompt in &prompts {
        assert!(
            prompt.contains("Subject: Subject pinned by the world: use EXACTLY"),
            "the reply prompt carries the pinned directive: {prompt}"
        );
    }
    assert!(
        prompts[0].contains(E01_CHAIN_BODY),
        "the first reply still sees the opener verbatim in the thread section"
    );
}

#[test]
fn repair_round_fixes_a_draft_that_missed_a_distinctive_alias_pin() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E04 staging preview",
        vec![
            Reply::Ok(envelope_json(
                "Staging preview is live",
                E04_BAD_BODY,
                Some("Bob Reyes"),
            )),
            Reply::Ok(envelope_json(
                "Staging preview for Sadie",
                E04_BODY,
                Some("Bob Reyes"),
            )),
        ],
    );
    let out = temp_out("repair");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert!(report.flagged.is_empty(), "{:?}", report.flagged);
    assert!(report.ok());
    assert_eq!(fake.calls(), 7, "six emails plus one repair round");
    assert_eq!(report.attempts_histogram.get(&1), Some(&5));
    assert_eq!(report.attempts_histogram.get(&2), Some(&1));

    let cached = read_cache(&out, "E04");
    assert_eq!(cached.attempts, 2);
    assert!(!cached.flagged);
    assert!(cached.findings.is_empty());

    let prompts = fake.prompts_for("E04 staging preview");
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("## Problems with your previous draft"),
        "the retry prompt lists the validator causes"
    );
    assert!(prompts[1].contains("[alias-required]"));
    assert!(
        prompts[1].contains(E04_BAD_BODY),
        "the draft is quoted back"
    );
}

#[test]
fn exhaustion_flags_the_email_and_the_run_continues() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E05 boards arrived",
        vec![
            Reply::Ok(envelope_json(
                "Display boards arrived",
                E05_BAD_BODY,
                Some("Nina Patel"),
            )),
            Reply::Ok(envelope_json(
                "Display boards are here",
                E05_BAD_BODY,
                Some("Nina Patel"),
            )),
            Reply::Ok(envelope_json(
                "Display boards wait",
                E05_BAD_BODY,
                Some("Nina Patel"),
            )),
        ],
    );
    let out = temp_out("exhaustion");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert_eq!(report.generated, 5, "the other emails still generate");
    assert_eq!(report.flagged, vec!["E05".to_string()]);
    assert_eq!(
        fake.calls(),
        8,
        "five clean emails plus three failed attempts"
    );
    assert!(
        report.corpus.ok(),
        "corpus floors pass over the accepted five: {:?}",
        report.corpus
    );
    assert!(
        !report.ok(),
        "a flagged email fails the run even with clean floors"
    );
    let causes = report
        .flagged_findings
        .get("E05")
        .expect("findings recorded for the flagged email");
    assert!(
        causes
            .iter()
            .any(|cause| cause.contains("[forbidden-alias]") && cause.contains("Bob Reyes")),
        "{causes:?}"
    );

    let cached = read_cache(&out, "E05");
    assert!(cached.flagged);
    assert_eq!(cached.attempts, 3);
    assert!(cached
        .findings
        .iter()
        .any(|finding| finding.check == "forbidden-alias"));
    for id in ["E01", "E02", "E03", "E04", "E06"] {
        assert!(
            !read_cache(&out, id).flagged,
            "{id} generated despite E05 failing"
        );
    }
}

#[test]
fn a_model_call_failure_retries_the_identical_prompt() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E03 palette progress",
        vec![
            Reply::Err(GlmError::Http {
                status: 401,
                body: "bad key".to_string(),
            }),
            Reply::Ok(envelope_json(
                "Palette update for Sarah Chen",
                E03_BODY,
                Some("Devi Rao"),
            )),
        ],
    );
    let out = temp_out("model-call");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert!(report.ok());
    assert_eq!(report.attempts_histogram.get(&2), Some(&1));
    assert_eq!(read_cache(&out, "E03").attempts, 2);

    let prompts = fake.prompts_for("E03 palette progress");
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[0] == prompts[1],
        "a model-call failure is retried with the same prompt, no repair section"
    );
    assert!(!prompts[1].contains("## Problems with your previous draft"));
    assert!(!prompts[1].contains("[model-call]"));
}

#[test]
fn a_valid_cache_entry_is_reused_without_a_client_call() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    let out = temp_out("resume");
    std::fs::create_dir_all(out.join("bodies")).expect("bodies dir");
    let (_, subject, body, signature) = GOOD
        .iter()
        .find(|(key, _, _, _)| *key == "E06 paper stock")
        .unwrap();
    let preseeded = serde_json::to_string_pretty(&CachedBody {
        envelope: BodyEnvelope {
            subject: subject.to_string(),
            body: (*body).to_string(),
            signature: Some(signature.to_string()),
        },
        attempts: 1,
        flagged: false,
        findings: vec![],
        vintage: GENERATOR_VINTAGE,
    })
    .unwrap();
    std::fs::write(out.join("bodies/E06.json"), preseeded).expect("preseed cache");

    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert_eq!(report.reused, 1);
    assert_eq!(report.generated, 5);
    assert!(report.ok());
    assert_eq!(fake.calls(), 5, "E06 never reaches the client");
    assert!(fake.prompts_for("E06 paper stock").is_empty());
    assert_eq!(
        read_cache(&out, "E06").envelope.body,
        *body,
        "the cache entry is untouched"
    );
}

const BREAKER_WORLD: &str = r#"
meta:
  scenario_id: breaker-fixture
  title: "Breaker fixture"
  seed: 3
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
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E06]
    structure: null
  - id: T07
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E07]
    structure: null
  - id: T08
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E08]
    structure: null
  - id: T09
    kind: singleton
    subject_pinned: null
    collides_with: null
    emails: [E09]
    structure: null
emails:
  - id: E01
    thread: T01
    date: 2025-01-02T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E01 breaker"
  - id: E02
    thread: T02
    date: 2025-01-03T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E02 breaker"
  - id: E03
    thread: T03
    date: 2025-01-04T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E03 breaker"
  - id: E04
    thread: T04
    date: 2025-01-05T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E04 breaker"
  - id: E05
    thread: T05
    date: 2025-01-06T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E05 breaker"
  - id: E06
    thread: T06
    date: 2025-01-07T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E06 breaker"
  - id: E07
    thread: T07
    date: 2025-01-08T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E07 breaker"
  - id: E08
    thread: T08
    date: 2025-01-09T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E08 breaker"
  - id: E09
    thread: T09
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: best, typo_budget: 0, phone_sent: false}
    notes: "E09 breaker"
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 1.0}
  greeting_families: [hi_first]
  signoff_families: [best]
  typo_rate: 0.0
queries: []
coverage:
  stress_cases: []
"#;

fn breaker_world() -> World {
    parse_world(BREAKER_WORLD).expect("breaker fixture parses")
}

#[test]
fn eight_consecutive_model_dead_emails_abort_the_run() {
    let world = breaker_world();
    let fake = Arc::new(FakeClient::new());
    for key in [
        "E01 breaker",
        "E02 breaker",
        "E03 breaker",
        "E04 breaker",
        "E05 breaker",
        "E06 breaker",
        "E07 breaker",
        "E08 breaker",
        "E09 breaker",
    ] {
        fake.script(
            key,
            vec![
                Reply::Err(http_401()),
                Reply::Err(http_401()),
                Reply::Err(http_401()),
            ],
        );
    }
    let out = temp_out("breaker");
    let config = RunnerConfig {
        concurrency: 1,
        ..RunnerConfig::default()
    };
    let error = match run(&world, &out, fake.clone(), &config) {
        Err(error) => error,
        Ok(_) => panic!("expected the run to abort"),
    };

    match error {
        RunError::ModelEndpoint(message) => {
            assert!(message.contains("401"), "names the last error: {message}");
        }
        other => panic!("expected ModelEndpoint, got {other:?}"),
    }
    assert_eq!(
        fake.calls(),
        24,
        "8 dead emails x 3 attempts; the 9th never starts"
    );
}

#[test]
fn the_model_circuit_resets_on_an_accepted_email() {
    let world = breaker_world();
    let fake = Arc::new(FakeClient::new());
    for key in [
        "E01 breaker",
        "E02 breaker",
        "E03 breaker",
        "E04 breaker",
        "E05 breaker",
        "E06 breaker",
        "E07 breaker",
        "E09 breaker",
    ] {
        fake.script(
            key,
            vec![
                Reply::Err(http_401()),
                Reply::Err(http_401()),
                Reply::Err(http_401()),
            ],
        );
    }
    fake.script(
        "E08 breaker",
        vec![Reply::Ok(envelope_json(
            "Breaker check for Sarah Chen",
            E02_BODY,
            Some("Marc Tremblay"),
        ))],
    );
    let out = temp_out("breaker-reset");
    let config = RunnerConfig {
        concurrency: 1,
        ..RunnerConfig::default()
    };
    let report = run(&world, &out, fake.clone(), &config).expect("run completes");

    assert_eq!(report.flagged.len(), 8);
    assert_eq!(
        fake.calls(),
        25,
        "7 dead, one accepted (reset), one more dead: never 8 consecutive"
    );
}

#[test]
fn a_fully_cached_passing_corpus_makes_zero_client_calls_and_skips_diversity() {
    let world = runner_world();
    let warm = Arc::new(FakeClient::new());
    warm.script_all_good();
    let out = temp_out("cached-rerun");
    run(&world, &out, warm.clone(), &RunnerConfig::default()).expect("first run");

    let cold = Arc::new(FakeClient::new());
    let report = run(&world, &out, cold.clone(), &RunnerConfig::default()).expect("rerun");

    assert_eq!(cold.calls(), 0, "a green cached corpus needs no calls");
    assert_eq!(report.reused, 6);
    assert_eq!(report.generated, 0);
    assert!(!report.diversity_round);
    assert!(report.ok(), "{:?}", report.corpus);
}

#[test]
fn a_failing_length_verdict_triggers_the_diversity_round() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E06 paper stock",
        vec![
            Reply::Ok(envelope_json(
                "Paper samples for Sarah Chen",
                E06_SHORT_BODY,
                Some("Omar Haddad"),
            )),
            Reply::Ok(envelope_json(
                "Paper samples for Sarah Chen",
                E06_BODY,
                Some("Omar Haddad"),
            )),
        ],
    );
    let out = temp_out("diversity-run");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert!(report.diversity_round, "{:?}", report.corpus);
    assert_eq!(
        fake.calls(),
        7,
        "six emails plus one diversity regeneration"
    );
    assert!(report.ok(), "{:?}", report.corpus);
    let cached = read_cache(&out, "E06");
    assert_eq!(cached.attempts, 2);
    assert_eq!(cached.envelope.body, E06_BODY);
    assert!(cached.findings.is_empty());
    assert_eq!(report.per_email.get("E06").expect("E06 summary").warns, 0);
}

#[test]
fn a_flagged_diversity_replacement_keeps_the_cached_entry() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E06 paper stock",
        vec![
            Reply::Ok(envelope_json(
                "Paper samples for Sarah Chen",
                E06_SHORT_BODY,
                Some("Omar Haddad"),
            )),
            Reply::Ok(envelope_json(
                "Paper samples for Sarah Chen",
                E06_LEAK_BODY,
                Some("Omar Haddad"),
            )),
            Reply::Ok(envelope_json(
                "Paper samples for Sarah Chen",
                E06_LEAK_BODY,
                Some("Omar Haddad"),
            )),
            Reply::Ok(envelope_json(
                "Paper samples for Sarah Chen",
                E06_LEAK_BODY,
                Some("Omar Haddad"),
            )),
        ],
    );
    let out = temp_out("diversity-flagged");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert!(report.diversity_round);
    assert_eq!(
        fake.calls(),
        9,
        "six emails plus three failed diversity attempts"
    );
    let cached = read_cache(&out, "E06");
    assert_eq!(
        cached.attempts, 1,
        "no attempt churn when the old envelope is kept"
    );
    assert_eq!(cached.envelope.body, E06_SHORT_BODY);
    assert!(!cached.flagged);
    assert!(!report.ok(), "the length verdict still fails");
}

#[test]
fn a_vintage_mismatch_regenerates_the_cached_body() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    let out = temp_out("vintage");
    std::fs::create_dir_all(out.join("bodies")).expect("bodies dir");
    let preseeded = serde_json::to_string_pretty(&CachedBody {
        envelope: BodyEnvelope {
            subject: "Paper samples for Sarah Chen".to_string(),
            body: E06_BODY.to_string(),
            signature: Some("Omar Haddad".to_string()),
        },
        attempts: 1,
        flagged: false,
        findings: vec![],
        vintage: 0,
    })
    .unwrap();
    std::fs::write(out.join("bodies/E06.json"), preseeded).expect("preseed cache");

    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert_eq!(report.reused, 0, "a vintage-0 cache is treated as absent");
    assert_eq!(fake.calls(), 6);
    assert_eq!(fake.prompts_for("E06 paper stock").len(), 1);
    assert_eq!(read_cache(&out, "E06").vintage, GENERATOR_VINTAGE);
}

#[test]
fn a_flagged_parent_is_not_quoted_in_the_child_prompt() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E01 kickoff thanks",
        vec![
            Reply::Ok(envelope_json(
                "Kickoff follow-up for Marc Tremblay",
                E01_LEAK_BODY,
                Some("Sarah Chen"),
            )),
            Reply::Ok(envelope_json(
                "Kickoff follow-up for Marc Tremblay",
                E01_LEAK_BODY,
                Some("Sarah Chen"),
            )),
            Reply::Ok(envelope_json(
                "Kickoff follow-up for Marc Tremblay",
                E01_LEAK_BODY,
                Some("Sarah Chen"),
            )),
        ],
    );
    // The opener never produced an envelope, so the reply stays
    // unpinned and falls back to its compile-time brief.
    fake.script(
        "E02 schedule confirmation",
        vec![Reply::Ok(envelope_json(
            "Re: schedule confirmation for Sarah Chen",
            E02_BODY,
            Some("Marc Tremblay"),
        ))],
    );
    let out = temp_out("flagged-parent");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert_eq!(report.flagged, vec!["E01".to_string()]);
    let prompts = fake.prompts_for("E02 schedule confirmation");
    assert_eq!(prompts.len(), 1, "the child still generates");
    assert!(
        !prompts[0].contains("### Previous email (verbatim)"),
        "a flagged parent must not ground the child: {}",
        prompts[0]
    );
    assert!(!prompts[0].contains(E01_LEAK_BODY));
    assert!(
        prompts[0].contains("## Thread so far"),
        "the world-derived thread state still grounds the child"
    );
    assert!(!report.per_email.get("E02").expect("E02 summary").flagged);
}

#[test]
fn warn_findings_are_counted_in_the_per_email_summary() {
    let world = runner_world();
    let fake = Arc::new(FakeClient::new());
    fake.script_all_good();
    fake.script(
        "E03 palette progress",
        vec![
            Reply::Ok(envelope_json(
                "Palette update for Sarah Chen",
                E03_SHORT_BODY,
                Some("Devi Rao"),
            )),
            Reply::Ok(envelope_json(
                "Palette update for Sarah Chen",
                E03_SHORT_BODY,
                Some("Devi Rao"),
            )),
        ],
    );
    let out = temp_out("warns");
    let report = run(&world, &out, fake.clone(), &RunnerConfig::default()).expect("run completes");

    assert!(report.diversity_round);
    assert_eq!(fake.calls(), 7);
    let summary = report.per_email.get("E03").expect("E03 summary");
    assert_eq!(summary.warns, 1);
    assert!(!summary.flagged);
    assert_eq!(
        report
            .per_email
            .values()
            .filter(|summary| summary.warns > 0)
            .count(),
        1
    );
    let cached = read_cache(&out, "E03");
    assert_eq!(cached.findings.len(), 1);
    assert_eq!(cached.findings[0].check, "style-length");
    assert_eq!(cached.findings[0].severity, "warn");
}

fn run_generate_cli(args: &[&str]) -> (i32, String) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_anymatter_eval"))
        .args(args)
        .output()
        .expect("binary runs");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn generate_rejects_a_missing_out_value() {
    let (code, stderr) = run_generate_cli(&["generate", "w.yaml", "--out"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("--out"), "{stderr}");
    assert!(stderr.contains("usage"), "{stderr}");
}

#[test]
fn generate_rejects_unknown_flags() {
    let (code, stderr) = run_generate_cli(&["generate", "w.yaml", "--nope"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("unknown flag --nope"), "{stderr}");
}

#[test]
fn generate_rejects_out_of_range_and_non_finite_temperatures() {
    for value in ["-1", "2.5", "NaN", "inf"] {
        let (code, stderr) = run_generate_cli(&["generate", "w.yaml", "--temperature", value]);
        assert_eq!(code, 2, "{value}");
        assert!(stderr.contains("--temperature"), "{value}: {stderr}");
    }
}
