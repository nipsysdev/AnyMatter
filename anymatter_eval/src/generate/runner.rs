//! The generation loop: thread-sequential email generation behind a
//! shared work queue, an on-disk body cache that makes reruns resume,
//! repair rounds driven by validator findings, a diversity-repair
//! round that fires only when a repairable corpus verdict fails, and
//! the corpus pass. One failing email is flagged and the run continues
//! — but a model endpoint that kills every attempt of enough
//! consecutive emails aborts the run.

use super::compile::compile;
use super::corpus::{self, CorpusReport};
use super::envelope::parse_envelope;
use super::exemplars::{dir_for, ExemplarPack};
use super::prompt::{dossier_for, render, PromptInputs};
use super::spec::{
    gen_error, pinned_subject_brief, BodyEnvelope, EmailJob, GenFinding, Severity, SpecCard,
};
use super::validate::{reply_subject_prefix, strip_all_reply_prefixes, validate_email};
use super::GENERATOR_VINTAGE;
use crate::glm::GlmClient;
use crate::schema::World;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many emails the single diversity-repair round regenerates: the
/// worst same-sender echoes, length misses, and shared-subject members,
/// kept to a small share of any real corpus.
const DIVERSITY_REPAIR_K: usize = 8;

/// The corpus verdicts a paid diversity round can plausibly repair by
/// regenerating offenders. Trap leaks, persona bleeds, answer-gate
/// failures, and distinct-2 drift are integrity or slow-drift signals
/// the round's prompt does not target — they must not fund spend.
const REPAIRABLE_VERDICTS: &[&str] = &[
    "length-fidelity",
    "nn-similarity",
    "greeting-variety",
    "subject-echo",
];

/// Check id for a failed model call — an endpoint problem, never a
/// defect in a draft, so it never drives a repair section.
const MODEL_CALL_CHECK: &str = "model-call";

/// Aborts the run after this many consecutive emails whose every
/// attempt died on a model call: an endpoint-wide outage (bad key,
/// dead gateway) must not burn the whole corpus's attempt budget.
const MODEL_DEAD_LIMIT: usize = 8;

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub concurrency: usize,
    pub max_attempts: usize,
    pub temperature: f64,
    pub thinking: bool,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        RunnerConfig {
            concurrency: 4,
            max_attempts: 3,
            temperature: 0.9,
            thinking: false,
        }
    }
}

#[derive(Debug)]
pub enum RunError {
    Io(String),
    ModelEndpoint(String),
    Worker(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Io(message) => write!(f, "{message}"),
            RunError::ModelEndpoint(message) => write!(f, "model endpoint: {message}"),
            RunError::Worker(message) => write!(f, "generation worker panicked: {message}"),
        }
    }
}

impl std::error::Error for RunError {}

/// One persisted body: the accepted (or last-draft) envelope plus the
/// accounting the resume path and the index need.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CachedBody {
    pub envelope: BodyEnvelope,
    pub attempts: usize,
    pub flagged: bool,
    #[serde(default)]
    pub findings: Vec<CachedFinding>,
    #[serde(default)]
    pub vintage: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CachedFinding {
    pub check: String,
    pub message: String,
    #[serde(default)]
    pub severity: String,
}

impl CachedFinding {
    fn from_gen(finding: &GenFinding) -> Self {
        CachedFinding {
            check: finding.check.to_string(),
            message: finding.message.clone(),
            severity: severity_word(finding.severity).to_string(),
        }
    }

    pub fn cause(&self) -> String {
        format!("[{}] {}", self.check, self.message)
    }
}

fn severity_word(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "error",
        Severity::Warn => "warn",
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct EmailSummary {
    pub attempts: usize,
    pub flagged: bool,
    pub reused: bool,
    pub warns: usize,
}

pub struct RunReport {
    pub generated: usize,
    pub reused: usize,
    pub flagged: Vec<String>,
    pub flagged_findings: BTreeMap<String, Vec<String>>,
    pub attempts_histogram: BTreeMap<usize, usize>,
    pub per_email: BTreeMap<String, EmailSummary>,
    pub elapsed: Duration,
    pub corpus: CorpusReport,
    pub diversity_round: bool,
}

impl RunReport {
    pub fn ok(&self) -> bool {
        self.flagged.is_empty() && self.corpus.ok()
    }
}

#[derive(Clone)]
struct EmailRecord {
    email_id: String,
    attempts: usize,
    reused: bool,
    flagged: bool,
    findings: Vec<CachedFinding>,
    envelope: Option<BodyEnvelope>,
    /// The endpoint's last error, set when every attempt of this email
    /// died on a model call; None for any other outcome.
    model_call_dead: Option<String>,
}

impl EmailRecord {
    fn accepted(&self) -> bool {
        !self.flagged && self.envelope.is_some()
    }

    fn into_summary(self) -> EmailSummary {
        EmailSummary {
            attempts: self.attempts,
            flagged: self.flagged,
            reused: self.reused,
            warns: self
                .findings
                .iter()
                .filter(|finding| finding.severity == "warn")
                .count(),
        }
    }
}

struct ThreadWork {
    jobs: Vec<(EmailJob, Option<CachedBody>)>,
}

/// Shared consecutive-failure breaker: workers report each finished
/// email; the Nth straight email that died entirely on model calls
/// trips the circuit and every worker aborts.
#[derive(Default)]
struct ModelCircuit {
    consecutive: AtomicUsize,
    tripped: Mutex<Option<String>>,
}

impl ModelCircuit {
    fn note(&self, record: &EmailRecord) {
        if record.accepted() {
            self.consecutive.store(0, Ordering::SeqCst);
            return;
        }
        let Some(error) = &record.model_call_dead else {
            return;
        };
        let count = self.consecutive.fetch_add(1, Ordering::SeqCst) + 1;
        if count >= MODEL_DEAD_LIMIT {
            let mut tripped = self.tripped.lock().expect("model circuit");
            if tripped.is_none() {
                *tripped = Some(error.clone());
            }
        }
    }

    fn tripped(&self) -> Option<String> {
        self.tripped.lock().expect("model circuit").clone()
    }
}

pub fn run(
    world: &World,
    out_dir: &Path,
    client: Arc<dyn GlmClient>,
    config: &RunnerConfig,
) -> Result<RunReport, RunError> {
    let started = Instant::now();
    let jobs = compile(world);
    let bodies_dir = out_dir.join("bodies");
    std::fs::create_dir_all(&bodies_dir)
        .map_err(|err| RunError::Io(format!("cannot create {}: {err}", bodies_dir.display())))?;
    let pack = ExemplarPack::load().map_err(RunError::Io)?;
    let groups = thread_groups(&jobs, &bodies_dir);

    let queue = Mutex::new(VecDeque::from(groups));
    let workers = config
        .concurrency
        .max(1)
        .min(queue.lock().expect("queue").len().max(1));
    let circuit = Arc::new(ModelCircuit::default());
    let outcomes = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    worker_loop(
                        world,
                        &pack,
                        client.as_ref(),
                        config,
                        &queue,
                        &bodies_dir,
                        &circuit,
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().map_err(panic_message).flatten())
            .collect::<Vec<_>>()
    });

    if let Some(error) = circuit.tripped() {
        return Err(RunError::ModelEndpoint(error));
    }
    let mut records: BTreeMap<String, EmailRecord> = BTreeMap::new();
    for outcome in outcomes {
        for record in outcome? {
            records.insert(record.email_id.clone(), record);
        }
    }

    let envelopes = accepted_envelopes(&records);
    let mut corpus = corpus::check(world, &jobs, &envelopes);
    let mut diversity_round = false;
    if corpus
        .verdicts
        .iter()
        .any(|verdict| !verdict.pass && REPAIRABLE_VERDICTS.contains(&verdict.name))
    {
        diversity_round = true;
        diversity_repair_round(
            world,
            &jobs,
            &mut records,
            &pack,
            client.as_ref(),
            config,
            &bodies_dir,
        )?;
        let envelopes = accepted_envelopes(&records);
        corpus = corpus::check(world, &jobs, &envelopes);
    }
    Ok(report(records, corpus, started.elapsed(), diversity_round))
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> RunError {
    let message = if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        String::from("unknown panic payload")
    };
    RunError::Worker(message)
}

fn worker_loop(
    world: &World,
    pack: &ExemplarPack,
    client: &dyn GlmClient,
    config: &RunnerConfig,
    queue: &Mutex<VecDeque<ThreadWork>>,
    bodies_dir: &Path,
    circuit: &ModelCircuit,
) -> Result<Vec<EmailRecord>, RunError> {
    let mut records = Vec::new();
    while let Some(work) = pop_group(queue) {
        if let Some(error) = circuit.tripped() {
            return Err(RunError::ModelEndpoint(error));
        }
        let mut previous: Option<BodyEnvelope> = None;
        let mut opener: Option<BodyEnvelope> = None;
        for (mut job, cached) in work.jobs {
            let is_opener = job.spec.position_in_thread == 0;
            if !is_opener {
                if let Some(opener_envelope) = &opener {
                    pin_reply_to_opener(&mut job.spec, opener_envelope);
                }
            }
            let record = match cached {
                Some(cached) => EmailRecord {
                    email_id: job.spec.email_id.clone(),
                    attempts: cached.attempts,
                    reused: true,
                    flagged: false,
                    findings: cached.findings,
                    envelope: Some(cached.envelope),
                    model_call_dead: None,
                },
                None => {
                    let record =
                        generate_email(world, pack, client, config, &job, previous.as_ref(), None);
                    write_cache(bodies_dir, &job, &record)?;
                    record
                }
            };
            circuit.note(&record);
            if let Some(error) = circuit.tripped() {
                return Err(RunError::ModelEndpoint(error));
            }
            if is_opener && record.accepted() {
                opener = record.envelope.clone();
            }
            previous = if record.accepted() {
                record.envelope.clone()
            } else {
                None
            };
            records.push(record);
        }
    }
    Ok(records)
}

/// The mechanical reply subject (the thread realism law: real mail
/// keeps one subject line per thread): a spec card for an in-thread
/// reply without a world pin is pinned here to "Re: " over the thread
/// opener's base subject, applied exactly once. The model never
/// authors a reply subject; the opener's own line stays model-written.
/// A flagged opener leaves the reply with the compile-time brief and
/// the reply-prefix validator as the guard. An opener whose subject is
/// deliberately empty (the empty subject shape) still pins its replies
/// to a bare "Re: " — every reply in the thread shares one line.
fn pin_reply_to_opener(spec: &mut SpecCard, opener: &BodyEnvelope) {
    if spec.subject_pinned.is_some() {
        return;
    }
    let base = strip_all_reply_prefixes(&opener.subject);
    // "Re:" without trailing space: the pinned check compares against
    // the trimmed subject.
    let pin = if base.is_empty() {
        "Re:".to_string()
    } else {
        reply_subject_prefix(&base)
    };
    spec.subject_pinned = Some(pin.clone());
    spec.subject_brief = pinned_subject_brief(&pin);
}

fn pop_group(queue: &Mutex<VecDeque<ThreadWork>>) -> Option<ThreadWork> {
    queue.lock().expect("generation queue").pop_front()
}

fn generate_email(
    world: &World,
    pack: &ExemplarPack,
    client: &dyn GlmClient,
    config: &RunnerConfig,
    job: &EmailJob,
    previous: Option<&BodyEnvelope>,
    appendix: Option<&str>,
) -> EmailRecord {
    let base = render(&PromptInputs {
        job,
        sender_dossier: dossier_for(world, job),
        exemplar: pack.pick(dir_for(job), &job.spec.email_id),
        previous_email: previous,
    });
    let attempts = config.max_attempts.max(1);
    let mut last_findings: Vec<GenFinding> = Vec::new();
    let mut last_envelope: Option<BodyEnvelope> = None;
    let mut retry_same_prompt = false;
    let mut dead_by_model_call = true;
    let mut last_model_error = String::new();
    for attempt in 1..=attempts {
        let mut user = base.user.clone();
        if let Some(extra) = appendix {
            user.push_str(extra);
        }
        if attempt > 1 && !retry_same_prompt {
            user.push_str(&repair_section(&last_findings, last_envelope.as_ref()));
        }
        let round =
            match client.complete_json(&base.system, &user, config.temperature, config.thinking) {
                Err(err) => {
                    last_model_error = err.to_string();
                    retry_same_prompt = true;
                    Err(model_call_finding(job, &last_model_error))
                }
                Ok(raw) => parse_envelope(&raw).map_err(|err| parse_finding(job, &err)),
            };
        match round {
            Err(finding) => {
                if finding.check != MODEL_CALL_CHECK {
                    dead_by_model_call = false;
                    retry_same_prompt = false;
                }
                last_findings = vec![finding];
            }
            Ok(envelope) => {
                dead_by_model_call = false;
                retry_same_prompt = false;
                let findings = validate_email(job, &envelope);
                let clean = findings
                    .iter()
                    .all(|finding| finding.severity != Severity::Error);
                last_envelope = Some(envelope);
                if clean {
                    return EmailRecord {
                        email_id: job.spec.email_id.clone(),
                        attempts: attempt,
                        reused: false,
                        flagged: false,
                        findings: findings.iter().map(CachedFinding::from_gen).collect(),
                        envelope: last_envelope,
                        model_call_dead: None,
                    };
                }
                last_findings = findings;
            }
        }
    }
    EmailRecord {
        email_id: job.spec.email_id.clone(),
        attempts,
        reused: false,
        flagged: true,
        findings: last_findings.iter().map(CachedFinding::from_gen).collect(),
        envelope: last_envelope,
        model_call_dead: dead_by_model_call.then_some(last_model_error),
    }
}

fn repair_section(findings: &[GenFinding], previous: Option<&BodyEnvelope>) -> String {
    let mut out = String::from("\n## Problems with your previous draft\n");
    for finding in findings {
        out.push_str(&format!("- {}\n", finding.cause()));
    }
    if let Some(envelope) = previous {
        out.push_str(&format!(
            "\n### Previous draft\nSubject: {}\n\n{}\n",
            envelope.subject, envelope.body
        ));
    }
    out
}

fn diversity_section(neighbor_bodies: &[String]) -> String {
    let mut out = String::from(
        "\n## Write differently from these similar emails (do not echo their phrasing)\n\
         These bodies are too close to yours. Keep every required fact, but change your \
         opening, your sentence order, and the wording you use for each fact — overlap of \
         three-word sequences with these neighbors must drop sharply.\n",
    );
    for body in neighbor_bodies {
        out.push_str(&format!("\n---\n{body}\n"));
    }
    out
}

fn model_call_finding(job: &EmailJob, error: &str) -> GenFinding {
    gen_error(
        MODEL_CALL_CHECK,
        job.spec.email_id.clone(),
        format!("the model call failed ({error}); retrying"),
    )
}

fn parse_finding(job: &EmailJob, err: &str) -> GenFinding {
    gen_error(
        "parse",
        job.spec.email_id.clone(),
        format!("the response was not a valid envelope ({err}); output only the JSON object with subject, body and signature"),
    )
}

/// One extra regeneration round over the corpus's worst offenders:
/// same-sender near-duplicates and length misses, prompted with their
/// nearest neighbors to break the echo. Runs only after a corpus
/// verdict failed; a flagged replacement keeps the old envelope and
/// its cache entry untouched.
fn diversity_repair_round(
    world: &World,
    jobs: &[EmailJob],
    records: &mut BTreeMap<String, EmailRecord>,
    pack: &ExemplarPack,
    client: &dyn GlmClient,
    config: &RunnerConfig,
    bodies_dir: &Path,
) -> Result<(), RunError> {
    let envelopes = accepted_envelopes(records);
    for email_id in corpus::worst_offenders(world, jobs, &envelopes, DIVERSITY_REPAIR_K) {
        let Some(compile_job) = jobs.iter().find(|job| job.spec.email_id == email_id) else {
            continue;
        };
        let mut job = compile_job.clone();
        if job.spec.position_in_thread > 0 {
            if let Some(opener) = opener_envelope(jobs, records, &job) {
                pin_reply_to_opener(&mut job.spec, opener);
            }
        } else if job.spec.subject_pinned.is_none()
            && world
                .threads
                .iter()
                .any(|thread| thread.id == job.spec.thread_id && thread.emails.len() > 1)
        {
            // A rewritten opener must keep the subject its replies are
            // already pinned to, or the thread splits lines mid-story.
            if let Some(record) = records.get(&email_id) {
                if record.accepted() {
                    let held = record
                        .envelope
                        .as_ref()
                        .map(|envelope| envelope.subject.clone());
                    if let Some(subject) = held {
                        job.spec.subject_brief = pinned_subject_brief(&subject);
                        job.spec.subject_pinned = Some(subject);
                    }
                }
            }
        }
        let neighbors = corpus::nearest_same_sender(jobs, &envelopes, &email_id);
        let neighbor_bodies: Vec<String> = neighbors
            .iter()
            .filter_map(|id| envelopes.get(id))
            .map(|envelope| envelope.body.clone())
            .collect();
        let appendix = (!neighbor_bodies.is_empty()).then(|| diversity_section(&neighbor_bodies));
        let previous = previous_envelope(jobs, records, &job);
        let replacement = generate_email(
            world,
            pack,
            client,
            config,
            &job,
            previous.as_ref(),
            appendix.as_deref(),
        );
        if replacement.flagged {
            continue;
        }
        let Some(record) = records.get_mut(&email_id) else {
            continue;
        };
        record.attempts += replacement.attempts;
        record.flagged = false;
        record.findings = replacement.findings;
        record.envelope = replacement.envelope;
        let snapshot = record.clone();
        write_cache(bodies_dir, &job, &snapshot)?;
    }
    Ok(())
}

fn previous_envelope(
    jobs: &[EmailJob],
    records: &BTreeMap<String, EmailRecord>,
    job: &EmailJob,
) -> Option<BodyEnvelope> {
    if job.spec.position_in_thread == 0 {
        return None;
    }
    jobs.iter()
        .find(|other| {
            other.spec.thread_id == job.spec.thread_id
                && other.spec.position_in_thread + 1 == job.spec.position_in_thread
        })
        .and_then(|other| records.get(&other.spec.email_id))
        .filter(|record| record.accepted())
        .and_then(|record| record.envelope.clone())
}

/// The accepted envelope of the thread's earliest email — the subject
/// source for the diversity round's reply pins, mirroring what the
/// worker loop tracks live.
fn opener_envelope<'a>(
    jobs: &[EmailJob],
    records: &'a BTreeMap<String, EmailRecord>,
    job: &EmailJob,
) -> Option<&'a BodyEnvelope> {
    let opener_id = jobs
        .iter()
        .find(|other| {
            other.spec.thread_id == job.spec.thread_id && other.spec.position_in_thread == 0
        })
        .map(|other| other.spec.email_id.as_str())?;
    records
        .get(opener_id)
        .filter(|record| record.accepted())
        .and_then(|record| record.envelope.as_ref())
}

fn thread_groups(jobs: &[EmailJob], bodies_dir: &Path) -> Vec<ThreadWork> {
    let mut order: Vec<String> = Vec::new();
    let mut by_thread: BTreeMap<String, Vec<(EmailJob, Option<CachedBody>)>> = BTreeMap::new();
    for job in jobs {
        let cached = load_cached(bodies_dir, job);
        by_thread
            .entry(job.spec.thread_id.clone())
            .or_insert_with(|| {
                order.push(job.spec.thread_id.clone());
                Vec::new()
            })
            .push((job.clone(), cached));
    }
    order
        .into_iter()
        .map(|thread_id| {
            let mut jobs = by_thread.remove(&thread_id).unwrap_or_default();
            jobs.sort_by_key(|(job, _)| job.spec.position_in_thread);
            ThreadWork { jobs }
        })
        .collect()
}

/// A cache entry is reusable only when its vintage matches the current
/// generator, it parses, is not flagged, and still validates without
/// errors; anything else is regenerated.
fn load_cached(bodies_dir: &Path, job: &EmailJob) -> Option<CachedBody> {
    let path = cache_path(bodies_dir, job);
    let raw = std::fs::read_to_string(path).ok()?;
    let cached: CachedBody = serde_json::from_str(&raw).ok()?;
    if cached.vintage != GENERATOR_VINTAGE {
        return None;
    }
    if cached.flagged {
        return None;
    }
    let has_errors = validate_email(job, &cached.envelope)
        .iter()
        .any(|finding| finding.severity == Severity::Error);
    if has_errors {
        return None;
    }
    Some(cached)
}

fn write_cache(bodies_dir: &Path, job: &EmailJob, record: &EmailRecord) -> Result<(), RunError> {
    let cached = CachedBody {
        envelope: record.envelope.clone().unwrap_or(BodyEnvelope {
            subject: String::new(),
            body: String::new(),
            signature: None,
        }),
        attempts: record.attempts,
        flagged: record.flagged,
        findings: record.findings.clone(),
        vintage: GENERATOR_VINTAGE,
    };
    let path = cache_path(bodies_dir, job);
    let json = serde_json::to_string_pretty(&cached)
        .map_err(|err| RunError::Io(format!("cannot serialize {}: {err}", path.display())))?;
    write_atomic(&path, &json)
        .map_err(|err| RunError::Io(format!("cannot write {}: {err}", path.display())))
}

/// Same-dir temp file plus rename: a crash mid-write never strands a
/// truncated entry where a paid-for body used to be.
fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("entry.json"));
    let suffix = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!("{name}.tmp-{}-{suffix}", std::process::id()));
    std::fs::write(&temp, contents)?;
    std::fs::rename(&temp, path)
}

fn cache_path(bodies_dir: &Path, job: &EmailJob) -> PathBuf {
    bodies_dir.join(format!("{}.json", job.spec.email_id))
}

fn accepted_envelopes(records: &BTreeMap<String, EmailRecord>) -> BTreeMap<String, BodyEnvelope> {
    let mut out = BTreeMap::new();
    for record in records.values().filter(|record| record.accepted()) {
        if let Some(envelope) = &record.envelope {
            out.insert(record.email_id.clone(), envelope.clone());
        }
    }
    out
}

fn report(
    records: BTreeMap<String, EmailRecord>,
    corpus: CorpusReport,
    elapsed: Duration,
    diversity_round: bool,
) -> RunReport {
    let flagged: Vec<String> = records
        .values()
        .filter(|record| record.flagged)
        .map(|record| record.email_id.clone())
        .collect();
    let flagged_findings = records
        .values()
        .filter(|record| record.flagged)
        .map(|record| {
            (
                record.email_id.clone(),
                record
                    .findings
                    .iter()
                    .map(CachedFinding::cause)
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    let mut attempts_histogram = BTreeMap::new();
    for record in records.values() {
        *attempts_histogram.entry(record.attempts).or_default() += 1;
    }
    let generated = records
        .values()
        .filter(|record| !record.reused && !record.flagged)
        .count();
    let reused = records.values().filter(|record| record.reused).count();
    let per_email = records
        .into_iter()
        .map(|(id, record)| (id, record.into_summary()))
        .collect();
    RunReport {
        generated,
        reused,
        flagged,
        flagged_findings,
        attempts_histogram,
        per_email,
        elapsed,
        corpus,
        diversity_round,
    }
}
