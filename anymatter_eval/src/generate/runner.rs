//! The generation loop: thread-sequential email generation behind a
//! shared work queue, an on-disk body cache that makes reruns resume,
//! repair rounds driven by validator findings, one diversity-repair
//! round, and the corpus pass. One failing email is flagged and the
//! run continues — the corpus is never aborted by a single email.

use super::compile::compile;
use super::corpus::{self, CorpusReport};
use super::envelope::parse_envelope;
use super::exemplars::{dir_for, ExemplarPack};
use super::prompt::{dossier_for, render, PromptInputs};
use super::spec::{gen_error, BodyEnvelope, EmailJob, GenFinding, Severity};
use super::validate::validate_email;
use crate::glm::GlmClient;
use crate::schema::World;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How many emails the single diversity-repair round regenerates: the
/// worst same-sender echoes and length misses, kept to a small share of
/// any real corpus.
const DIVERSITY_REPAIR_K: usize = 8;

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
pub struct RunError(pub String);

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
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
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CachedFinding {
    pub check: String,
    pub message: String,
}

impl CachedFinding {
    fn from_gen(finding: &GenFinding) -> Self {
        CachedFinding {
            check: finding.check.to_string(),
            message: finding.message.clone(),
        }
    }

    pub fn cause(&self) -> String {
        format!("[{}] {}", self.check, self.message)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct EmailSummary {
    pub attempts: usize,
    pub flagged: bool,
    pub reused: bool,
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
        }
    }
}

struct ThreadWork {
    jobs: Vec<(EmailJob, Option<CachedBody>)>,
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
        .map_err(|err| RunError(format!("cannot create {}: {err}", bodies_dir.display())))?;
    let pack = ExemplarPack::load().map_err(RunError)?;
    let groups = thread_groups(&jobs, &bodies_dir);

    let queue = Mutex::new(VecDeque::from(groups));
    let workers = config
        .concurrency
        .max(1)
        .min(queue.lock().expect("queue").len().max(1));
    let outcomes = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    worker_loop(world, &pack, client.as_ref(), config, &queue, &bodies_dir)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("generation worker panicked"))
            .collect::<Vec<_>>()
    });

    let mut records: BTreeMap<String, EmailRecord> = BTreeMap::new();
    for outcome in outcomes {
        for record in outcome? {
            records.insert(record.email_id.clone(), record);
        }
    }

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
    let corpus = corpus::check(world, &jobs, &envelopes);
    Ok(report(records, corpus, started.elapsed()))
}

fn worker_loop(
    world: &World,
    pack: &ExemplarPack,
    client: &dyn GlmClient,
    config: &RunnerConfig,
    queue: &Mutex<VecDeque<ThreadWork>>,
    bodies_dir: &Path,
) -> Result<Vec<EmailRecord>, RunError> {
    let mut records = Vec::new();
    while let Some(work) = pop_group(queue) {
        let mut previous: Option<BodyEnvelope> = None;
        for (job, cached) in work.jobs {
            let record = match cached {
                Some(cached) => EmailRecord {
                    email_id: job.spec.email_id.clone(),
                    attempts: cached.attempts,
                    reused: true,
                    flagged: false,
                    findings: cached.findings,
                    envelope: Some(cached.envelope),
                },
                None => {
                    let record =
                        generate_email(world, pack, client, config, &job, previous.as_ref(), None);
                    write_cache(bodies_dir, &job, &record)?;
                    record
                }
            };
            previous = record.envelope.clone();
            records.push(record);
        }
    }
    Ok(records)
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
    for attempt in 1..=attempts {
        let mut user = base.user.clone();
        if let Some(extra) = appendix {
            user.push_str(extra);
        }
        if attempt > 1 {
            user.push_str(&repair_section(&last_findings, last_envelope.as_ref()));
        }
        let round = client
            .complete_json(&base.system, &user, config.temperature, config.thinking)
            .map_err(|err| transport_finding(job, err))
            .and_then(|raw| parse_envelope(&raw).map_err(|err| parse_finding(job, &err)));
        match round {
            Err(finding) => last_findings = vec![finding],
            Ok(envelope) => {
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
        "\n## Write differently from these similar emails (do not echo their phrasing)\n",
    );
    for body in neighbor_bodies {
        out.push_str(&format!("\n---\n{body}\n"));
    }
    out
}

fn transport_finding(job: &EmailJob, err: crate::glm::GlmError) -> GenFinding {
    gen_error(
        "transport",
        job.spec.email_id.clone(),
        format!("the model call failed ({err}); write the complete email again"),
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
/// nearest neighbors to break the echo. Remaining floor failures stay
/// in the report as non-fatal verdicts.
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
        let Some(job) = jobs.iter().find(|job| job.spec.email_id == email_id) else {
            continue;
        };
        let neighbors = corpus::nearest_same_sender(jobs, &envelopes, &email_id);
        let neighbor_bodies: Vec<String> = neighbors
            .iter()
            .filter_map(|id| envelopes.get(id))
            .map(|envelope| envelope.body.clone())
            .collect();
        let appendix = (!neighbor_bodies.is_empty()).then(|| diversity_section(&neighbor_bodies));
        let previous = previous_envelope(jobs, records, job);
        let replacement = generate_email(
            world,
            pack,
            client,
            config,
            job,
            previous.as_ref(),
            appendix.as_deref(),
        );
        let Some(record) = records.get_mut(&email_id) else {
            continue;
        };
        record.attempts += replacement.attempts;
        if !replacement.flagged {
            record.flagged = false;
            record.findings = replacement.findings;
            record.envelope = replacement.envelope;
        }
        let snapshot = record.clone();
        write_cache(bodies_dir, job, &snapshot)?;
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
        .and_then(|record| record.envelope.clone())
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

/// A cache entry is reusable only when it parses, is not flagged, and
/// still validates without errors; anything else is regenerated.
fn load_cached(bodies_dir: &Path, job: &EmailJob) -> Option<CachedBody> {
    let path = cache_path(bodies_dir, job);
    let raw = std::fs::read_to_string(path).ok()?;
    let cached: CachedBody = serde_json::from_str(&raw).ok()?;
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
    };
    let path = cache_path(bodies_dir, job);
    let json = serde_json::to_string_pretty(&cached)
        .map_err(|err| RunError(format!("cannot serialize {}: {err}", path.display())))?;
    std::fs::write(&path, json)
        .map_err(|err| RunError(format!("cannot write {}: {err}", path.display())))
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
    }
}
