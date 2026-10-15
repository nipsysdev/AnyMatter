//! The run card: a live status file per eval run at
//! `<state_dir>/runs/<run_id>.json`, written so a reader (the eval
//! GUI) can watch runs it did not start. The run_id matches the run
//! record's file stem in the repo runs dir. Writes are atomic
//! (temp file + rename in the same dir); `alive_at_unix_ms` is the
//! heartbeat — readers treat a card whose alive_at is older than
//! [`ALIVE_STALE_AFTER_MS`] as dead. The file is deleted on a clean
//! finish and deliberately left behind on abnormal death, where the
//! frozen alive_at is the death signal.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::client::docs::{AskFormValueDoc, FactTailDoc, LastEmailDoc};
use crate::client::session::POLL_INTERVAL;

pub const RUN_CARD_SCHEMA: &str = "anymatter.eval.runcard";
pub const RUN_CARD_VERSION: u32 = 1;
/// The event-log tail the card keeps for a log-tail view.
pub const EVENT_TAIL_LEN: usize = 8;
/// The live fact tail the card mirrors from the pipeline poll: the
/// last completed email's rows.
pub const EMAIL_FACTS_CAP: usize = 16;
/// The subjects kept for the matter last filed into.
pub const MATTER_EMAILS_CAP: usize = 30;
/// Reader-side staleness contract: a card whose alive_at is older
/// than this belongs to a dead run.
pub const ALIVE_STALE_AFTER_MS: u64 = 30_000;
/// Sweep age: cards this old at run start are leftovers from dead
/// runs and get deleted.
const SWEEP_AFTER_MS: u64 = 24 * 60 * 60 * 1000;
const INITIAL_PHASE: &str = "starting";

/// The state dir the rest of this repo's cross-process state uses
/// (`anymatter_door::FrontDoor::from_env`): the env override, else
/// `~/.anymatter`.
pub fn resolve_state_dir() -> PathBuf {
    std::env::var("ANYMATTER_MLX_STATE_DIR")
        .ok()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join(".anymatter"))
}

pub fn runs_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("runs")
}

pub fn card_path(runs_dir: &Path, run_id: &str) -> PathBuf {
    runs_dir.join(format!("{run_id}.json"))
}

/// Who started the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CardOwner {
    Terminal,
    Gui,
}

impl CardOwner {
    pub fn as_str(self) -> &'static str {
        match self {
            CardOwner::Terminal => "terminal",
            CardOwner::Gui => "gui",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "terminal" => Some(CardOwner::Terminal),
            "gui" => Some(CardOwner::Gui),
            _ => None,
        }
    }
}

/// The ask phase's in-flight question: set when a question starts,
/// cleared when the phase ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunCardAsk {
    pub qid: String,
    pub question: String,
}

/// The freshest completed ask pair: overwritten only when the next
/// answer lands, never cleared mid-run — unlike the ask marker it
/// survives the ask-loop exit and every later phase until the card
/// dies with the run. `value` reuses the ask form's typed-value
/// shape (kind + exactly the matching date/number/text payload).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunCardAskLast {
    pub qid: String,
    pub question: String,
    pub answer: Option<String>,
    pub value: Option<AskFormValueDoc>,
    pub tool: String,
    pub lang: Option<String>,
}

/// The card document. Field order in the JSON follows declaration
/// order; the envelope leads so a reader can identify the file before
/// reading further.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunCardDoc {
    pub schema: String,
    pub v: u32,
    pub run_id: String,
    pub scenario: String,
    pub owner: CardOwner,
    /// The writer's process id. A GUI-spawned engine leads its own
    /// process group, so this doubles as the pgid a later app
    /// instance needs to stop an orphaned run; other starters only
    /// ever treat it as informational.
    #[serde(default)]
    pub pid: Option<u32>,
    pub started_at_unix_ms: u64,
    pub alive_at_unix_ms: u64,
    pub repeats: usize,
    /// Current repeat, 1-based.
    pub repeat: usize,
    /// Verbatim phase from the run-event/progress vocabulary; the
    /// last-known phase survives pauses between stages.
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub rate_per_sec: f64,
    pub eta_ms: Option<u64>,
    pub elapsed_ms: u64,
    /// The last [`EVENT_TAIL_LEN`] raw --json-events output lines.
    pub events: Vec<String>,
    /// Live-fact mirrors from the latest pipeline_status poll: the
    /// lens on the last completed unit plus the run-long counters the
    /// GUI renders as its count badges.
    #[serde(default)]
    pub last_email: Option<LastEmailDoc>,
    /// The last completed email's facts, oldest to newest; the writer
    /// enforces the cap.
    #[serde(default)]
    pub email_facts: Vec<FactTailDoc>,
    /// Total facts the pipeline wrote so far this run.
    #[serde(default)]
    pub facts_total: u64,
    /// Total messages filed so far this run.
    #[serde(default)]
    pub filings_total: u64,
    #[serde(default)]
    pub last_matter: Option<String>,
    /// The subjects filed into the last matter, in filing order,
    /// capped at [`MATTER_EMAILS_CAP`]; the writer enforces the cap.
    #[serde(default)]
    pub matter_emails: Vec<String>,
    /// The ask phase's in-flight question, or None outside the phase.
    #[serde(default)]
    pub ask: Option<RunCardAsk>,
    /// The last-answered ask pair, or None before the first answer.
    #[serde(default)]
    pub ask_last: Option<RunCardAskLast>,
}

/// The fields that change while the run lives; shared between the run
/// path (quick sets) and the heartbeat task (snapshot + write).
#[derive(Debug, Default)]
struct Live {
    stopping: bool,
    repeat: usize,
    phase: String,
    done: u64,
    total: u64,
    rate_per_sec: f64,
    eta_ms: Option<u64>,
    last_email: Option<LastEmailDoc>,
    email_facts: Vec<FactTailDoc>,
    facts_total: u64,
    filings_total: u64,
    last_matter: Option<String>,
    matter_emails: Vec<String>,
    ask: Option<RunCardAsk>,
    ask_last: Option<RunCardAskLast>,
    events: VecDeque<String>,
}

impl Live {
    fn snapshot(&self, identity: &Identity, now_ms: u64) -> RunCardDoc {
        let mut card = RunCardDoc {
            schema: RUN_CARD_SCHEMA.to_string(),
            v: RUN_CARD_VERSION,
            run_id: identity.run_id.clone(),
            scenario: identity.scenario.clone(),
            owner: identity.owner,
            pid: Some(identity.pid),
            started_at_unix_ms: identity.started_at_unix_ms,
            alive_at_unix_ms: now_ms,
            repeats: identity.repeats,
            repeat: self.repeat,
            phase: self.phase.clone(),
            done: self.done,
            total: self.total,
            rate_per_sec: self.rate_per_sec,
            eta_ms: self.eta_ms,
            // Whole-run wall clock, derived centrally: the run path
            // feeds phase-scoped progress whose ask shape reports zero
            // elapsed, which would freeze the card at 0 for minutes.
            elapsed_ms: now_ms.saturating_sub(identity.started_at_unix_ms),
            events: self.events.iter().cloned().collect(),
            last_email: self.last_email.clone(),
            email_facts: self.email_facts.clone(),
            facts_total: self.facts_total,
            filings_total: self.filings_total,
            last_matter: self.last_matter.clone(),
            matter_emails: self.matter_emails.clone(),
            ask: self.ask.clone(),
            ask_last: self.ask_last.clone(),
        };
        bound_strings(&mut card);
        card
    }
}

/// Upper bound for any single string a card carries — the writer's
/// own mirror of the GUI reader's cap. Row counts alone cannot bound
/// the file: one pathological model value must never push the card
/// past the reader's 1 MiB file gate and make a live run invisible.
const MAX_STRING_BYTES: usize = 4 * 1024;

/// Truncate a string to [`MAX_STRING_BYTES`] without splitting a
/// multi-byte character.
fn cap_string(value: &mut String) {
    if value.len() <= MAX_STRING_BYTES {
        return;
    }
    let mut end = MAX_STRING_BYTES;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
}

fn bound_strings(card: &mut RunCardDoc) {
    cap_string(&mut card.run_id);
    cap_string(&mut card.scenario);
    cap_string(&mut card.phase);
    if let Some(email) = &mut card.last_email {
        cap_string(&mut email.sender);
        cap_string(&mut email.subject);
    }
    if let Some(matter) = &mut card.last_matter {
        cap_string(matter);
    }
    if let Some(ask) = &mut card.ask {
        cap_string(&mut ask.qid);
        cap_string(&mut ask.question);
    }
    if let Some(ask_last) = &mut card.ask_last {
        cap_string(&mut ask_last.qid);
        cap_string(&mut ask_last.question);
        if let Some(answer) = &mut ask_last.answer {
            cap_string(answer);
        }
        if let Some(value) = &mut ask_last.value {
            if let Some(kind) = &mut value.kind {
                cap_string(kind);
            }
            if let Some(date) = &mut value.date {
                cap_string(date);
            }
            if let Some(text) = &mut value.text {
                cap_string(text);
            }
        }
        cap_string(&mut ask_last.tool);
        if let Some(lang) = &mut ask_last.lang {
            cap_string(lang);
        }
    }
    for event in &mut card.events {
        cap_string(event);
    }
    for fact in &mut card.email_facts {
        cap_string(&mut fact.kind);
        cap_string(&mut fact.subject);
        cap_string(&mut fact.predicate);
        cap_string(&mut fact.value);
    }
    for matter in &mut card.matter_emails {
        cap_string(matter);
    }
}

#[derive(Debug, Clone)]
struct Identity {
    run_id: String,
    scenario: String,
    owner: CardOwner,
    pid: u32,
    repeats: usize,
    started_at_unix_ms: u64,
}

/// Cloneable view of the card's live fields for the run path.
#[derive(Debug, Clone)]
pub struct RunCardHandle {
    live: Arc<Mutex<Live>>,
}

impl RunCardHandle {
    /// Set the current repeat (1-based).
    pub fn set_repeat(&self, repeat: usize) {
        self.locked().repeat = repeat;
    }

    /// One progress sample, verbatim from the pipeline poll tick or
    /// the ask loop ("ask" carries zero rate and no eta — the ask
    /// Progress-event shape). Elapsed is not fed: the snapshot derives
    /// it from started_at so it always covers the whole run.
    pub fn set_progress(
        &self,
        phase: &str,
        done: u64,
        total: u64,
        rate_per_sec: f64,
        eta_ms: Option<u64>,
    ) {
        let mut live = self.locked();
        live.phase = phase.to_string();
        live.done = done;
        live.total = total;
        live.rate_per_sec = rate_per_sec;
        live.eta_ms = eta_ms;
    }

    /// Feed one raw --json-events output line into the tail.
    pub fn push_event_line(&self, line: &str) {
        let mut live = self.locked();
        if live.events.len() == EVENT_TAIL_LEN {
            live.events.pop_front();
        }
        live.events.push_back(line.to_string());
    }

    /// One live-facts sample, verbatim from a pipeline_status poll.
    /// The lens replaces wholesale: the last completed email's facts
    /// keep at most [`EMAIL_FACTS_CAP`] rows and the last matter's
    /// subjects at most [`MATTER_EMAILS_CAP`], each oldest to newest.
    pub fn set_pipeline_facts(
        &self,
        last_email: Option<LastEmailDoc>,
        email_facts: Vec<FactTailDoc>,
        facts_total: u64,
        last_matter: Option<String>,
        matter_emails: Vec<String>,
        filings_total: u64,
    ) {
        let mut live = self.locked();
        live.last_email = last_email;
        let mut email_facts = email_facts;
        if email_facts.len() > EMAIL_FACTS_CAP {
            email_facts.drain(..email_facts.len() - EMAIL_FACTS_CAP);
        }
        live.email_facts = email_facts;
        live.facts_total = facts_total;
        live.last_matter = last_matter;
        let mut matter_emails = matter_emails;
        if matter_emails.len() > MATTER_EMAILS_CAP {
            matter_emails.drain(..matter_emails.len() - MATTER_EMAILS_CAP);
        }
        live.matter_emails = matter_emails;
        live.filings_total = filings_total;
    }

    /// Mark the ask phase's in-flight question.
    pub fn set_ask(&self, qid: &str, question: &str) {
        self.locked().ask = Some(RunCardAsk {
            qid: qid.to_string(),
            question: question.to_string(),
        });
    }

    /// Clear the ask marker at the end of the ask phase.
    pub fn clear_ask(&self) {
        self.locked().ask = None;
    }

    /// Record the last-answered ask pair: called once per landed
    /// answer, and deliberately outside the AskGuard's reach — the
    /// pair must survive the ask-loop exit and later phases until
    /// the card's own death.
    pub fn set_ask_answer(&self, ask_last: RunCardAskLast) {
        self.locked().ask_last = Some(ask_last);
    }

    fn locked(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Clears the ask marker when dropped — every exit from the ask loop
/// (error, timeout, panic, completion) leaves the card clean, so a
/// failed run never keeps "Asking" forever.
#[derive(Debug, Clone)]
pub(crate) struct AskGuard(RunCardHandle);

impl AskGuard {
    pub(crate) fn arm(card: &RunCardHandle) -> Self {
        Self(card.clone())
    }
}

impl Drop for AskGuard {
    fn drop(&mut self) {
        self.0.clear_ask();
    }
}

/// A live run card: written at run start, refreshed by a heartbeat
/// task, deleted by [`RunCard::finish`]. Dropping without finishing
/// stops the heartbeat but leaves the file (the abnormal-death shape).
pub struct RunCard {
    path: PathBuf,
    live: Arc<Mutex<Live>>,
    heartbeat: tokio::task::JoinHandle<()>,
}

impl RunCard {
    /// Sweep stale cards, write the initial card, start the
    /// heartbeat. Errors mean the runs dir is unusable; the caller
    /// downgrades that to a warning, never a failed run.
    pub fn start(
        runs_dir: &Path,
        run_id: &str,
        scenario: &str,
        owner: CardOwner,
        repeats: usize,
    ) -> Result<RunCard, String> {
        std::fs::create_dir_all(runs_dir)
            .map_err(|err| format!("cannot create {}: {err}", runs_dir.display()))?;
        sweep_stale(runs_dir, now_ms());
        let identity = Identity {
            run_id: run_id.to_string(),
            scenario: scenario.to_string(),
            owner,
            pid: std::process::id(),
            repeats,
            started_at_unix_ms: now_ms(),
        };
        let live = Arc::new(Mutex::new(Live {
            repeat: 1,
            phase: INITIAL_PHASE.to_string(),
            ..Live::default()
        }));
        let path = card_path(runs_dir, run_id);
        {
            let guard = lock(&live);
            let card = guard.snapshot(&identity, now_ms());
            write_card(&path, &card)
                .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
        }
        let ticker_live = Arc::clone(&live);
        let ticker_path = path.clone();
        let ticker_identity = identity.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL_INTERVAL).await;
                heartbeat_step(&ticker_path, &ticker_live, &ticker_identity);
            }
        });
        Ok(RunCard {
            path,
            live,
            heartbeat,
        })
    }

    pub fn handle(&self) -> RunCardHandle {
        RunCardHandle {
            live: Arc::clone(&self.live),
        }
    }

    /// Clean finish: stop the heartbeat, delete the card. Normal end
    /// and graceful stop both count as clean.
    pub fn finish(self) {
        self.stop_heartbeat();
        let _ = std::fs::remove_file(&self.path);
    }

    fn stop_heartbeat(&self) {
        lock(&self.live).stopping = true;
        self.heartbeat.abort();
    }
}

impl Drop for RunCard {
    fn drop(&mut self) {
        self.stop_heartbeat();
    }
}

/// One heartbeat step: snapshot the live fields and write the card.
/// The lock is held across the write so finish() can never delete the
/// file between the stopping check and the write that would resurrect
/// it. Factored out so tests drive it without timing races.
fn heartbeat_step(path: &Path, live: &Mutex<Live>, identity: &Identity) {
    let guard = lock(live);
    if guard.stopping {
        return;
    }
    let card = guard.snapshot(identity, now_ms());
    let _ = write_card(path, &card);
}

/// Leftovers of dead runs: cards whose alive_at is older than
/// [`SWEEP_AFTER_MS`], and `*.tmp-<pid>` temp files a killed writer
/// left mid-rename, judged by modified time alone. Unparsable card
/// files are left alone.
pub fn sweep_stale(runs_dir: &Path, now_ms: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(runs_dir) else {
        return 0;
    };
    let cutoff = now_ms.saturating_sub(SWEEP_AFTER_MS);
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let stale = if name.contains(".tmp-") {
            modified_ms(&path).is_some_and(|modified| modified < cutoff)
        } else if path.extension().is_none_or(|ext| ext != "json") {
            false
        } else {
            read_card(&path)
                .map(|card| card.alive_at_unix_ms < cutoff)
                .unwrap_or(false)
        };
        if stale && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn modified_ms(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_millis() as u64)
}

pub fn read_card(path: &Path) -> std::io::Result<RunCardDoc> {
    let text = std::fs::read_to_string(path)?;
    serde_json::from_str(&text)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

pub fn write_card(path: &Path, card: &RunCardDoc) -> std::io::Result<()> {
    let json = serde_json::to_vec(card)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    atomic_write(path, &json)
}

/// Temp file + rename in the same directory: a reader sees either the
/// previous card or the new one, never a torn one.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_file_name(format!(
        "{}.tmp-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id()
    ));
    std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, path))
}

/// A real event line is never this long; a writer that never sends a
/// newline must not grow `pending` without bound.
const MAX_PENDING_BYTES: usize = 64 * 1024;

/// Forwards every byte to an inner writer and feeds complete lines to
/// the card's event tail — the sink --json-events runs use so the
/// card carries the raw event lines.
pub struct EventLineTee<W> {
    inner: W,
    card: RunCardHandle,
    pending: Vec<u8>,
}

impl<W: Write> EventLineTee<W> {
    pub fn new(inner: W, card: RunCardHandle) -> Self {
        Self {
            inner,
            card,
            pending: Vec::new(),
        }
    }
}

impl<W: Write> Write for EventLineTee<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.pending.extend_from_slice(&buf[..written]);
        while let Some(pos) = self.pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            self.card
                .push_event_line(&String::from_utf8_lossy(&line[..line.len() - 1]));
        }
        if self.pending.len() > MAX_PENDING_BYTES {
            self.pending.clear();
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn lock(live: &Mutex<Live>) -> std::sync::MutexGuard<'_, Live> {
    live.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact identity start() wrote, rebuilt from the stored card
    /// so tests can drive heartbeat steps without owning RunCard
    /// internals.
    fn stored_identity(path: &Path) -> Identity {
        let doc = read_card(path).unwrap();
        Identity {
            run_id: doc.run_id,
            scenario: doc.scenario,
            owner: doc.owner,
            pid: doc.pid.unwrap_or_else(std::process::id),
            repeats: doc.repeats,
            started_at_unix_ms: doc.started_at_unix_ms,
        }
    }

    fn fresh_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-eval-runcard-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn backdate_mtime(path: &Path, at_unix_ms: u64) {
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_millis(at_unix_ms);
        let file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
    }

    fn sample_card() -> RunCardDoc {
        RunCardDoc {
            schema: RUN_CARD_SCHEMA.to_string(),
            v: RUN_CARD_VERSION,
            run_id: "northlight-machine-20261011T040000Z-abc1234".to_string(),
            scenario: "northlight-machine".to_string(),
            owner: CardOwner::Gui,
            pid: Some(4242),
            started_at_unix_ms: 1_760_000_000_000,
            alive_at_unix_ms: 1_760_000_000_500,
            repeats: 3,
            repeat: 2,
            phase: "extracting".to_string(),
            done: 34,
            total: 149,
            rate_per_sec: 2.1,
            eta_ms: Some(90_000),
            elapsed_ms: 12_000,
            events: vec![r#"{"event":"run_start"}"#.to_string()],
            last_email: Some(LastEmailDoc {
                sender: "sarah@northlightstudio.example".to_string(),
                subject: "Contract renewal".to_string(),
            }),
            email_facts: vec![FactTailDoc {
                kind: "contact_name".to_string(),
                subject: "sarah@northlightstudio.example".to_string(),
                predicate: "display_name".to_string(),
                value: "Sarah Chen".to_string(),
            }],
            facts_total: 218,
            filings_total: 41,
            last_matter: Some("Halcyon rebrand".to_string()),
            matter_emails: vec!["Contract renewal".to_string()],
            ask: Some(RunCardAsk {
                qid: "Q05".to_string(),
                question: "When is the Halcyon deadline?".to_string(),
            }),
            ask_last: None,
        }
    }

    /// The envelope is self-describing and leads; every field name is
    /// pinned because a GUI in another process reads the raw JSON.
    #[test]
    fn envelope_serializes_with_the_pinned_field_names() {
        let json = serde_json::to_string(&sample_card()).unwrap();
        assert_eq!(
            json,
            "{\"schema\":\"anymatter.eval.runcard\",\"v\":1,\
              \"run_id\":\"northlight-machine-20261011T040000Z-abc1234\",\
               \"scenario\":\"northlight-machine\",\"owner\":\"gui\",\"pid\":4242,\
              \"started_at_unix_ms\":1760000000000,\
              \"alive_at_unix_ms\":1760000000500,\"repeats\":3,\"repeat\":2,\
              \"phase\":\"extracting\",\"done\":34,\"total\":149,\
              \"rate_per_sec\":2.1,\"eta_ms\":90000,\"elapsed_ms\":12000,\
              \"events\":[\"{\\\"event\\\":\\\"run_start\\\"}\"],\
              \"last_email\":{\"sender\":\"sarah@northlightstudio.example\",\"subject\":\"Contract renewal\"},\
              \"email_facts\":[{\"kind\":\"contact_name\",\"subject\":\"sarah@northlightstudio.example\",\"predicate\":\"display_name\",\"value\":\"Sarah Chen\"}],\
              \"facts_total\":218,\"filings_total\":41,\
              \"last_matter\":\"Halcyon rebrand\",\
              \"matter_emails\":[\"Contract renewal\"],\
              \"ask\":{\"qid\":\"Q05\",\"question\":\"When is the Halcyon deadline?\"},\
              \"ask_last\":null}"
        );
    }

    #[test]
    fn envelope_round_trips_through_json() {
        let card = sample_card();
        assert_eq!(
            serde_json::from_str::<RunCardDoc>(&serde_json::to_string(&card).unwrap()).unwrap(),
            card
        );
    }

    #[test]
    fn card_path_sits_in_the_runs_dir() {
        assert_eq!(
            card_path(Path::new("/s/.anymatter/runs"), "run-1"),
            PathBuf::from("/s/.anymatter/runs/run-1.json")
        );
        assert_eq!(
            runs_dir(Path::new("/s/.anymatter")),
            PathBuf::from("/s/.anymatter/runs")
        );
    }

    #[test]
    fn owner_labels_map_exactly() {
        assert_eq!(CardOwner::from_label("terminal"), Some(CardOwner::Terminal));
        assert_eq!(CardOwner::from_label("gui"), Some(CardOwner::Gui));
        assert_eq!(CardOwner::from_label("bot"), None);
        assert_eq!(CardOwner::Terminal.as_str(), "terminal");
        assert_eq!(CardOwner::Gui.as_str(), "gui");
    }

    /// Create, refresh, delete: the initial card carries the identity
    /// and the starting phase, a refresh after handle mutations lands
    /// verbatim, and finish removes the file for good.
    #[tokio::test]
    async fn create_refresh_delete_round_trip() {
        let dir = fresh_dir("roundtrip");
        let runs = runs_dir(&dir);
        let card =
            RunCard::start(&runs, "run-1", "northlight-machine", CardOwner::Terminal, 2).unwrap();
        let path = card_path(&runs, "run-1");
        let initial = read_card(&path).unwrap();
        assert_eq!(initial.run_id, "run-1");
        assert_eq!(initial.scenario, "northlight-machine");
        assert_eq!(initial.owner, CardOwner::Terminal);
        assert_eq!(initial.pid, Some(std::process::id()));
        assert_eq!(initial.repeats, 2);
        assert_eq!(initial.repeat, 1);
        assert_eq!(initial.phase, "starting");
        assert!(initial.events.is_empty());
        assert_eq!(initial.ask_last, None, "a fresh card has no answered pair");

        card.handle().set_progress("filing", 7, 42, 0.5, None);
        card.handle().push_event_line(r#"{"event":"progress"}"#);
        heartbeat_step(&path, &card.live, &stored_identity(&path));
        let refreshed = read_card(&path).unwrap();
        assert_eq!(refreshed.phase, "filing");
        assert_eq!(refreshed.done, 7);
        assert_eq!(refreshed.total, 42);
        assert_eq!(refreshed.eta_ms, None);
        assert_eq!(refreshed.events, vec![r#"{"event":"progress"}"#]);
        assert!(
            refreshed.alive_at_unix_ms >= refreshed.started_at_unix_ms,
            "alive_at advances"
        );
        assert_eq!(
            refreshed.elapsed_ms,
            refreshed.alive_at_unix_ms - refreshed.started_at_unix_ms,
            "elapsed is the whole-run wall clock derived in the snapshot"
        );

        card.finish();
        assert!(!path.exists(), "a clean finish deletes the card");
        tokio::time::sleep(POLL_INTERVAL).await;
        assert!(
            !path.exists(),
            "the stopped heartbeat cannot resurrect the card"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The heartbeat keeps alive_at advancing on its own — a reader
    /// watching mid-run sees life even between stages.
    #[tokio::test]
    async fn heartbeat_advances_alive_at_between_polls() {
        let dir = fresh_dir("heartbeat");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-2", "s", CardOwner::Gui, 1).unwrap();
        let path = card_path(&runs, "run-2");
        let before = read_card(&path).unwrap().alive_at_unix_ms;
        tokio::time::sleep(POLL_INTERVAL * 2).await;
        let after = read_card(&path).unwrap().alive_at_unix_ms;
        assert!(after > before, "alive_at {before} must advance to {after}");
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Pathological string values stay bounded on the writer side:
    /// one huge model value must not push the card past the reader's
    /// 1 MiB file gate and make the run invisible.
    #[tokio::test]
    async fn oversized_string_values_are_capped_in_the_written_card() {
        let dir = fresh_dir("string-caps");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-caps", "s", CardOwner::Gui, 1).unwrap();
        let path = card_path(&runs, "run-caps");
        let huge = "x".repeat(2 * 1024 * 1024);
        let handle = card.handle();
        handle.set_progress(&huge, 1, 2, 1.0, None);
        handle.set_pipeline_facts(
            Some(LastEmailDoc {
                sender: huge.clone(),
                subject: huge.clone(),
            }),
            vec![FactTailDoc {
                kind: huge.clone(),
                subject: huge.clone(),
                predicate: huge.clone(),
                value: huge.clone(),
            }],
            1,
            Some(huge.clone()),
            vec![huge.clone()],
            1,
        );
        handle.set_ask("Q05", &huge);
        handle.set_ask_answer(RunCardAskLast {
            qid: "Q05".to_string(),
            question: huge.clone(),
            answer: Some(huge.clone()),
            value: Some(AskFormValueDoc {
                kind: Some(huge.clone()),
                date: Some(huge.clone()),
                number: None,
                text: Some(huge.clone()),
            }),
            tool: huge.clone(),
            lang: Some(huge.clone()),
        });
        handle.push_event_line(&huge);
        heartbeat_step(&path, &card.live, &stored_identity(&path));

        let written = std::fs::metadata(&path).unwrap().len();
        assert!(
            written <= 1024 * 1024,
            "the card stays under the reader's file gate, got {written} bytes"
        );
        let parsed = read_card(&path).unwrap();
        assert_eq!(parsed.phase.len(), MAX_STRING_BYTES);
        assert_eq!(
            parsed.last_email.as_ref().unwrap().sender.len(),
            MAX_STRING_BYTES
        );
        assert_eq!(parsed.email_facts[0].value.len(), MAX_STRING_BYTES);
        assert_eq!(
            parsed.last_matter.as_deref().unwrap().len(),
            MAX_STRING_BYTES
        );
        assert_eq!(parsed.matter_emails[0].len(), MAX_STRING_BYTES);
        assert_eq!(
            parsed.ask.as_ref().unwrap().question.len(),
            MAX_STRING_BYTES
        );
        let ask_last = parsed.ask_last.expect("the answered pair is present");
        assert_eq!(ask_last.answer.as_deref().unwrap().len(), MAX_STRING_BYTES);
        assert_eq!(ask_last.question.len(), MAX_STRING_BYTES);
        assert_eq!(ask_last.tool.len(), MAX_STRING_BYTES);
        assert_eq!(ask_last.lang.as_deref().unwrap().len(), MAX_STRING_BYTES);
        let value = ask_last.value.as_ref().unwrap();
        assert_eq!(value.kind.as_deref().unwrap().len(), MAX_STRING_BYTES);
        assert_eq!(value.date.as_deref().unwrap().len(), MAX_STRING_BYTES);
        assert_eq!(value.text.as_deref().unwrap().len(), MAX_STRING_BYTES);
        assert_eq!(parsed.events[0].len(), MAX_STRING_BYTES);
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A failed ask (the envelope carries no answer — the headless
    /// warming/timeout shapes) still lands its pair with the tool
    /// label, and the written JSON carries explicit `null`s for the
    /// answer and language: String-typed readers reject a null, so
    /// the emission shape is pinned at the source.
    #[tokio::test]
    async fn a_failed_ask_writes_the_pair_with_an_explicit_null_answer() {
        let dir = fresh_dir("failed-ask");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-failed-ask", "s", CardOwner::Gui, 1).unwrap();
        let path = card_path(&runs, "run-failed-ask");
        let handle = card.handle();
        handle.set_ask("Q05", "When is the Halcyon deadline?");
        handle.set_ask_answer(RunCardAskLast {
            qid: "Q05".to_string(),
            question: "When is the Halcyon deadline?".to_string(),
            answer: None,
            value: None,
            tool: "no_match".to_string(),
            lang: None,
        });
        heartbeat_step(&path, &card.live, &stored_identity(&path));

        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let pair = written["ask_last"]
            .as_object()
            .expect("the failed pair is written");
        assert!(
            pair["answer"].is_null(),
            "the answer is an explicit null, got {:?}",
            pair["answer"]
        );
        assert!(
            pair["lang"].is_null(),
            "the language is an explicit null, got {:?}",
            pair["lang"]
        );
        assert_eq!(
            pair["tool"], "no_match",
            "the tool label survives on a failed ask"
        );

        let parsed = read_card(&path).unwrap();
        let ask_last = parsed.ask_last.expect("the pair survives the round trip");
        assert_eq!(ask_last.answer, None);
        assert_eq!(ask_last.lang, None);
        assert_eq!(ask_last.tool, "no_match");
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The ask guard clears the marker on every exit, including the
    /// early one: a failed ask must never leave the card asking
    /// forever.
    #[tokio::test]
    async fn the_ask_guard_clears_the_marker_when_the_ask_loop_exits_early() {
        let dir = fresh_dir("ask-guard");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-guard", "s", CardOwner::Gui, 1).unwrap();
        let path = card_path(&runs, "run-guard");

        async fn failing_ask_phase(card: &RunCard) -> Result<(), String> {
            let _guard = AskGuard::arm(&card.handle());
            card.handle().set_ask("Q05", "why?");
            Err("ask failed".to_string())
        }
        failing_ask_phase(&card).await.unwrap_err();
        heartbeat_step(&path, &card.live, &stored_identity(&path));

        let parsed = read_card(&path).unwrap();
        assert_eq!(
            parsed.ask, None,
            "a failed ask leaves no marker on the card"
        );
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Atomic replace: a concurrent reader never observes a torn
    /// card, and no temp files survive.
    #[tokio::test]
    async fn atomic_replace_survives_a_concurrent_reader() {
        let dir = fresh_dir("atomic");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-3", "s", CardOwner::Terminal, 1).unwrap();
        let path = card_path(&runs, "run-3");
        let reader = {
            let path = path.clone();
            std::thread::spawn(move || {
                let mut reads = 0;
                while reads < 200 {
                    if let Ok(parsed) = read_card(&path) {
                        assert_eq!(parsed.schema, RUN_CARD_SCHEMA);
                        reads += 1;
                    }
                }
            })
        };
        for done in 0..300 {
            card.handle()
                .set_progress("extracting", done, 300, 1.0, None);
            heartbeat_step(&path, &card.live, &stored_identity(&path));
        }
        reader.join().unwrap();
        let final_card = read_card(&path).unwrap();
        assert_eq!(final_card.done, 299);
        let leftovers: Vec<_> = std::fs::read_dir(&runs)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files must not survive a rename: {leftovers:?}"
        );
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Sweep deletes only cards whose alive_at is older than 24h.
    #[test]
    fn sweep_deletes_only_cards_older_than_24h() {
        let dir = fresh_dir("sweep");
        let runs = runs_dir(&dir);
        std::fs::create_dir_all(&runs).unwrap();
        let now = 1_760_000_000_000u64;
        let backdate = |run_id: &str, age_ms: u64| {
            let mut card = sample_card();
            card.run_id = run_id.to_string();
            card.alive_at_unix_ms = now - age_ms;
            write_card(&card_path(&runs, run_id), &card).unwrap();
        };
        backdate("stale", 25 * 60 * 60 * 1000);
        backdate("fresh", 23 * 60 * 60 * 1000);
        backdate("just-now", 0);
        assert_eq!(sweep_stale(&runs, now), 1, "only the 25h-old card dies");
        assert!(!card_path(&runs, "stale").exists());
        assert!(card_path(&runs, "fresh").exists());
        assert!(card_path(&runs, "just-now").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Temp files a killed writer left mid-rename (`*.tmp-<pid>`)
    /// carry no parseable state, so the sweep judges them by modified
    /// time: older than 24h dies, younger survives.
    #[test]
    fn sweep_removes_tmp_leftovers_older_than_24h_by_mtime() {
        let dir = fresh_dir("sweep-tmp");
        let runs = runs_dir(&dir);
        std::fs::create_dir_all(&runs).unwrap();
        let now = 1_760_000_000_000u64;
        let stale_tmp = runs.join("run-9.json.tmp-4242");
        std::fs::write(&stale_tmp, b"partial card js").unwrap();
        backdate_mtime(&stale_tmp, now - 25 * 60 * 60 * 1000);
        let fresh_tmp = runs.join("run-8.json.tmp-4242");
        std::fs::write(&fresh_tmp, b"partial card js").unwrap();
        backdate_mtime(&fresh_tmp, now - 60 * 1000);
        assert_eq!(sweep_stale(&runs, now), 1);
        assert!(!stale_tmp.exists());
        assert!(fresh_tmp.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Run start sweeps first: a leftover from a dead run is gone
    /// once a new run starts in the same runs dir.
    #[tokio::test]
    async fn start_sweeps_stale_cards_first() {
        let dir = fresh_dir("start-sweep");
        let runs = runs_dir(&dir);
        std::fs::create_dir_all(&runs).unwrap();
        let now = now_ms();
        let mut leftover = sample_card();
        leftover.run_id = "leftover".to_string();
        leftover.alive_at_unix_ms = now - 25 * 60 * 60 * 1000;
        write_card(&card_path(&runs, "leftover"), &leftover).unwrap();
        let card = RunCard::start(&runs, "run-4", "s", CardOwner::Terminal, 1).unwrap();
        assert!(!card_path(&runs, "leftover").exists());
        assert!(card_path(&runs, "run-4").exists());
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The heartbeat task start() spawns needs a runtime even for a
    /// synchronous-looking test body.
    #[tokio::test]
    async fn event_tail_keeps_the_last_eight_lines() {
        let dir = fresh_dir("tail");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-5", "s", CardOwner::Terminal, 1).unwrap();
        for index in 0..10 {
            card.handle().push_event_line(&format!("line-{index}"));
        }
        heartbeat_step(
            &card_path(&runs, "run-5"),
            &card.live,
            &stored_identity(&card_path(&runs, "run-5")),
        );
        let stored = read_card(&card_path(&runs, "run-5")).unwrap();
        let expected: Vec<String> = (2..10).map(|index| format!("line-{index}")).collect();
        assert_eq!(stored.events, expected);
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Cards written before the live-fact fields existed decode with
    /// the additive defaults, so a reader watching an older card
    /// never breaks. The pre-lens dual-tail keys drop silently.
    #[test]
    fn old_shape_card_decodes_with_default_live_facts() {
        let old: RunCardDoc = serde_json::from_str(
            r#"{"schema":"anymatter.eval.runcard","v":1,"run_id":"run-1",
                "scenario":"s","owner":"gui","started_at_unix_ms":1,
                "alive_at_unix_ms":2,"repeats":1,"repeat":1,
                "phase":"extracting","done":0,"total":0,"rate_per_sec":0.0,
                "eta_ms":null,"elapsed_ms":0,"events":[]}"#,
        )
        .unwrap();
        assert_eq!(old.last_email, None);
        assert_eq!(old.last_matter, None);
        assert!(old.email_facts.is_empty());
        assert!(old.matter_emails.is_empty());
        assert_eq!(old.facts_total, 0);
        assert_eq!(old.filings_total, 0);
        assert_eq!(old.ask, None);
        assert_eq!(old.ask_last, None);

        let dual_tail: RunCardDoc = serde_json::from_str(
            r#"{"schema":"anymatter.eval.runcard","v":1,"run_id":"run-1",
                "scenario":"s","owner":"gui","started_at_unix_ms":1,
                "alive_at_unix_ms":2,"repeats":1,"repeat":1,
                "phase":"extracting","done":0,"total":0,"rate_per_sec":0.0,
                "eta_ms":null,"elapsed_ms":0,"events":[],
                "current_email":{"sender":"a@b.example","subject":"old"},
                "current_matter":"Old matter",
                "facts_tail":[{"kind":"k","subject":"s","predicate":"p","value":"v"}],
                "matters_tail":["Old matter"]}"#,
        )
        .unwrap();
        assert_eq!(dual_tail.last_email, None);
        assert_eq!(dual_tail.last_matter, None);
        assert!(dual_tail.email_facts.is_empty());
        assert!(dual_tail.matter_emails.is_empty());
    }

    /// The writer caps the last email's facts at the newest sixteen
    /// rows, oldest to newest.
    #[tokio::test]
    async fn email_facts_cap_at_the_newest_sixteen_rows() {
        let dir = fresh_dir("email-facts");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-11", "s", CardOwner::Terminal, 1).unwrap();
        let path = card_path(&runs, "run-11");
        let fact = |kind: String| FactTailDoc {
            kind,
            subject: "sarah@northlightstudio.example".to_string(),
            predicate: "display_name".to_string(),
            value: "Sarah Chen".to_string(),
        };
        card.handle().set_pipeline_facts(
            None,
            (0..35).map(|index| fact(format!("k{index}"))).collect(),
            35,
            None,
            vec![],
            0,
        );
        heartbeat_step(&path, &card.live, &stored_identity(&path));
        let stored = read_card(&path).unwrap();
        assert_eq!(stored.email_facts.len(), EMAIL_FACTS_CAP);
        assert_eq!(
            stored.email_facts[0].kind, "k19",
            "the oldest kept row survives the cap"
        );
        assert_eq!(stored.email_facts[15].kind, "k34", "the newest row");
        assert_eq!(stored.facts_total, 35);
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The writer caps the last matter's subjects at the newest
    /// thirty, in filing order.
    #[tokio::test]
    async fn matter_emails_cap_at_the_newest_thirty() {
        let dir = fresh_dir("matter-emails");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-13", "s", CardOwner::Terminal, 1).unwrap();
        let path = card_path(&runs, "run-13");
        let subjects: Vec<String> = (0..35).map(|index| format!("m{index}")).collect();
        card.handle()
            .set_pipeline_facts(None, vec![], 0, None, subjects, 35);
        heartbeat_step(&path, &card.live, &stored_identity(&path));
        let stored = read_card(&path).unwrap();
        assert_eq!(stored.matter_emails.len(), MATTER_EMAILS_CAP);
        assert_eq!(
            stored.matter_emails[0], "m5",
            "the oldest kept subject survives the cap"
        );
        assert_eq!(stored.matter_emails[29], "m34", "the newest subject");
        assert_eq!(stored.filings_total, 35);
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The poll mirror, the ask marker, and the answered pair ride
    /// the card through the heartbeat: samples land verbatim, and
    /// clearing the ask at the end of the phase leaves the facts and
    /// the answered pair mirrored.
    #[tokio::test]
    async fn live_facts_and_the_ask_marker_flow_through_the_card() {
        let dir = fresh_dir("live-facts");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-12", "s", CardOwner::Terminal, 1).unwrap();
        let path = card_path(&runs, "run-12");
        let email = LastEmailDoc {
            sender: "sarah@northlightstudio.example".to_string(),
            subject: "Contract renewal".to_string(),
        };
        let facts = vec![FactTailDoc {
            kind: "contact_name".to_string(),
            subject: "sarah@northlightstudio.example".to_string(),
            predicate: "display_name".to_string(),
            value: "Sarah Chen".to_string(),
        }];
        card.handle().set_pipeline_facts(
            Some(email.clone()),
            facts,
            12,
            Some("Halcyon rebrand".to_string()),
            vec!["Contract renewal".to_string()],
            3,
        );
        card.handle()
            .set_ask("Q05", "When is the Halcyon deadline?");
        card.handle().set_ask_answer(RunCardAskLast {
            qid: "Q05".to_string(),
            question: "When is the Halcyon deadline?".to_string(),
            answer: Some("3 January 2024".to_string()),
            value: Some(AskFormValueDoc {
                kind: Some("date".to_string()),
                date: Some("2024-01-03".to_string()),
                number: None,
                text: None,
            }),
            tool: "facts".to_string(),
            lang: Some("en".to_string()),
        });
        heartbeat_step(&path, &card.live, &stored_identity(&path));
        let stored = read_card(&path).unwrap();
        assert_eq!(stored.last_email, Some(email));
        assert_eq!(stored.last_matter.as_deref(), Some("Halcyon rebrand"));
        assert_eq!(stored.facts_total, 12);
        assert_eq!(stored.filings_total, 3);
        assert_eq!(stored.email_facts.len(), 1);
        assert_eq!(stored.matter_emails, vec!["Contract renewal"]);
        assert_eq!(
            stored.ask,
            Some(RunCardAsk {
                qid: "Q05".to_string(),
                question: "When is the Halcyon deadline?".to_string(),
            })
        );
        assert_eq!(
            stored.ask_last,
            Some(RunCardAskLast {
                qid: "Q05".to_string(),
                question: "When is the Halcyon deadline?".to_string(),
                answer: Some("3 January 2024".to_string()),
                value: Some(AskFormValueDoc {
                    kind: Some("date".to_string()),
                    date: Some("2024-01-03".to_string()),
                    number: None,
                    text: None,
                }),
                tool: "facts".to_string(),
                lang: Some("en".to_string()),
            })
        );

        card.handle().clear_ask();
        heartbeat_step(&path, &card.live, &stored_identity(&path));
        let stored = read_card(&path).unwrap();
        assert_eq!(stored.ask, None, "the ask marker clears");
        assert!(
            stored.ask_last.is_some(),
            "the answered pair survives the ask clear"
        );
        assert_eq!(
            stored.last_matter.as_deref(),
            Some("Halcyon rebrand"),
            "the mirrored facts survive the ask clear"
        );
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The tee feeds complete lines even when the writer fragments
    /// its bytes.
    #[tokio::test]
    async fn event_tee_feeds_complete_lines_from_fragmented_writes() {
        let dir = fresh_dir("tee");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-6", "s", CardOwner::Terminal, 1).unwrap();
        let mut tee = EventLineTee::new(Vec::new(), card.handle());
        let line = b"{\"event\":\"progress\"}\n";
        tee.write_all(&line[..5]).unwrap();
        tee.write_all(&line[5..]).unwrap();
        tee.write_all(b"{\"event\":\"run_end\"}\n").unwrap();
        heartbeat_step(
            &card_path(&runs, "run-6"),
            &card.live,
            &stored_identity(&card_path(&runs, "run-6")),
        );
        let stored = read_card(&card_path(&runs, "run-6")).unwrap();
        assert_eq!(
            stored.events,
            vec![
                "{\"event\":\"progress\"}".to_string(),
                "{\"event\":\"run_end\"}".to_string(),
            ]
        );
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A writer that never sends a newline cannot grow `pending`
    /// without bound: past 64 KiB the buffer is cleared, and the next
    /// complete line still lands in the tail without the dropped
    /// partial garbage.
    #[tokio::test]
    async fn event_tee_caps_an_unterminated_line() {
        let dir = fresh_dir("tee-cap");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-7", "s", CardOwner::Terminal, 1).unwrap();
        let mut tee = EventLineTee::new(Vec::new(), card.handle());
        tee.write_all(&vec![b'x'; 80 * 1024]).unwrap();
        tee.write_all(b"{\"event\":\"late\"}\n").unwrap();
        heartbeat_step(
            &card_path(&runs, "run-7"),
            &card.live,
            &stored_identity(&card_path(&runs, "run-7")),
        );
        let stored = read_card(&card_path(&runs, "run-7")).unwrap();
        assert_eq!(stored.events, vec!["{\"event\":\"late\"}".to_string()]);
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The card's elapsed covers the whole run, derived from
    /// started_at in the snapshot: the ask phase feeds zero-scoped
    /// progress and the card must still show the run's age, never a
    /// phase-scoped 0.
    #[tokio::test]
    async fn elapsed_ms_is_derived_not_fed() {
        let dir = fresh_dir("elapsed");
        let runs = runs_dir(&dir);
        let card = RunCard::start(&runs, "run-8", "s", CardOwner::Terminal, 1).unwrap();
        let path = card_path(&runs, "run-8");
        card.handle().set_progress("ask", 1, 2, 0.0, None);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        heartbeat_step(&path, &card.live, &stored_identity(&path));
        let stored = read_card(&path).unwrap();
        assert_eq!(stored.phase, "ask");
        assert!(
            stored.elapsed_ms > 0,
            "elapsed derives from started_at, not the fed ask shape"
        );
        assert_eq!(
            stored.elapsed_ms,
            stored.alive_at_unix_ms - stored.started_at_unix_ms
        );
        card.finish();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Env mutation is process-global: the resolution test serializes
    /// on one lock (the same pattern the door's own tests use).
    #[test]
    fn state_dir_resolves_env_override_then_home() {
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap();
        let saved = std::env::var_os("ANYMATTER_MLX_STATE_DIR");
        std::env::set_var("ANYMATTER_MLX_STATE_DIR", "/tmp/state-override");
        assert_eq!(resolve_state_dir(), PathBuf::from("/tmp/state-override"));
        match saved {
            Some(value) => std::env::set_var("ANYMATTER_MLX_STATE_DIR", value),
            None => std::env::remove_var("ANYMATTER_MLX_STATE_DIR"),
        }
        assert_eq!(
            resolve_state_dir(),
            std::env::home_dir().unwrap_or_default().join(".anymatter")
        );
    }
}
