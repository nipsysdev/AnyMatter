//! Live run cards: the neutral place where every eval run (GUI,
//! terminal, agent) reports liveness. The engine writes one JSON card
//! per run under `<state_dir>/runs/<run_id>.json` and deletes it on a
//! clean finish; a card whose `alive_at` is older than 30 seconds
//! means its run died. This module reads those cards, decides
//! staleness, sweeps ancient leftovers, and drives the polling thread
//! that emits card changes to the webview.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::Emitter;

/// Schema marker every card carries; files without it are not ours.
pub const CARD_SCHEMA: &str = "anymatter.eval.runcard";

/// The card format version this reader understands. A future version
/// may rename fields — reading it would silently degrade to defaults
/// (alive_at 0 reads as dead), so it is refused outright.
pub const CARD_VERSION: u32 = 1;

/// A card older than this is a dead run, not a live one.
pub const STALE_AFTER: Duration = Duration::from_secs(30);

/// Cards older than this are sweepable leftovers of dead runs.
pub const SWEEP_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the poller re-reads the runs dir.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// A card file larger than this is not a heartbeat — it is skipped
/// unread so garbage in the shared dir cannot bloat the 500ms poll.
const MAX_CARD_FILE_BYTES: u64 = 1024 * 1024;

/// Event-tail entries kept per card, matching the engine's own tail.
const EVENT_TAIL_LEN: usize = 8;

/// Rows kept for the last completed email's facts, matching the
/// engine's own cap.
const EMAIL_FACTS_CAP: usize = 16;

/// Subjects kept for the matter last filed into, matching the
/// engine's own cap.
const MATTER_EMAILS_CAP: usize = 30;

/// Upper bound for any single string a card carries.
const MAX_STRING_BYTES: usize = 4 * 1024;

/// A heartbeat further ahead of our clock than this is a clock step
/// or a corrupt card, not an eternally fresh run.
const FUTURE_SKEW_MS: u64 = 60_000;

/// Tauri event carrying the card list on every change.
pub const LIVE_EVENT: &str = "runs://live";

/// Tauri event carrying the exit outcome of a GUI-spawned run.
pub const OWNED_ENDED_EVENT: &str = "runs://owned-ended";

const STALE_AFTER_MS: u64 = STALE_AFTER.as_millis() as u64;
const SWEEP_AFTER_MS: u64 = SWEEP_AFTER.as_millis() as u64;

/// The last email whose extraction completed.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct CardEmail {
    pub sender: String,
    pub subject: String,
}

/// One extracted fact row of the bounded facts tail.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct CardFact {
    pub kind: String,
    pub subject: String,
    pub predicate: String,
    pub value: String,
}

/// The question the run is currently answering.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct CardAsk {
    pub qid: String,
    pub question: String,
}

/// The typed answer value of the last answered question: the kind
/// names which payload is present.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardAskValue {
    pub kind: Option<String>,
    pub date: Option<String>,
    pub number: Option<f64>,
    pub text: Option<String>,
}

/// The last answered question and its answer. Written once per
/// answered question and never cleared: it survives the ask loop and
/// later phases until the card's own death, unlike the in-flight
/// marker.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardAskLast {
    pub qid: String,
    pub question: String,
    /// The engine writes an explicit `null` answer on a failed or
    /// formless ask; `#[serde(default)]` only covers absent fields,
    /// so this must be an Option or the whole card fails to parse.
    pub answer: Option<String>,
    pub value: Option<CardAskValue>,
    pub tool: String,
    /// Explicit `null` when the ask had no routed language.
    pub lang: Option<String>,
}

/// One live run card, exactly the engine's envelope plus the derived
/// `dead` verdict (never read from the file).
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RunCard {
    pub schema: String,
    pub v: u32,
    pub run_id: String,
    pub scenario: String,
    pub owner: String,
    /// The engine's process id (the process-group id of a GUI-spawned
    /// run); the only handle a later app instance has to an orphaned
    /// run. Absent on cards written before this field existed.
    pub pid: Option<u32>,
    pub started_at_unix_ms: u64,
    pub alive_at_unix_ms: u64,
    pub repeats: u64,
    pub repeat: u64,
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub rate_per_sec: f64,
    pub eta_ms: Option<u64>,
    pub elapsed_ms: u64,
    pub events: Vec<String>,
    /// The last completed email and its facts, the matter last filed
    /// into and the subjects it received, plus the run-long counters
    /// the webview renders as its count badges. Absent on cards
    /// written before the fields existed.
    pub last_email: Option<CardEmail>,
    pub email_facts: Vec<CardFact>,
    pub facts_total: u64,
    pub filings_total: u64,
    pub last_matter: Option<String>,
    pub matter_emails: Vec<String>,
    pub ask: Option<CardAsk>,
    /// The freshest completed answer, overwritten only when the next
    /// answer lands. Absent on cards written before the field existed
    /// and on any run before its first answer.
    pub ask_last: Option<CardAskLast>,
    #[serde(skip_deserializing)]
    pub dead: bool,
}

impl RunCard {
    pub fn is_alive(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.alive_at_unix_ms) <= STALE_AFTER_MS
            && self.alive_at_unix_ms <= now_ms.saturating_add(FUTURE_SKEW_MS)
    }
}

/// The shared eval state dir (`~/.anymatter`, overridable), matching
/// the model front door's resolution so card writers and readers
/// always agree on the location.
pub fn state_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("ANYMATTER_MLX_STATE_DIR") {
        return PathBuf::from(dir);
    }
    std::env::home_dir().unwrap_or_default().join(".anymatter")
}

pub fn runs_dir() -> PathBuf {
    state_dir().join("runs")
}

/// Where a run's card lives: `<runs_dir>/<run_id>.json`, matching the
/// engine's own layout.
pub fn card_path(dir: &Path, run_id: &str) -> PathBuf {
    dir.join(format!("{run_id}.json"))
}

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_card(text: &str) -> Option<RunCard> {
    let card = serde_json::from_str::<RunCard>(text).ok()?;
    (card.schema == CARD_SCHEMA && card.v == CARD_VERSION).then_some(card)
}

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

/// Bound a parsed card to what a well-behaved engine writes: a short
/// event tail of short lines. Oversized content that slipped under
/// the file-size gate must never reach the poller or the webview.
fn bound_card_size(mut card: RunCard) -> RunCard {
    for field in [
        &mut card.run_id,
        &mut card.scenario,
        &mut card.owner,
        &mut card.phase,
    ] {
        cap_string(field);
    }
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
        cap_string(&mut ask_last.tool);
        if let Some(lang) = &mut ask_last.lang {
            cap_string(lang);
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
    }
    if card.events.len() > EVENT_TAIL_LEN {
        let excess = card.events.len() - EVENT_TAIL_LEN;
        card.events.drain(..excess);
    }
    for event in &mut card.events {
        cap_string(event);
    }
    if card.email_facts.len() > EMAIL_FACTS_CAP {
        let excess = card.email_facts.len() - EMAIL_FACTS_CAP;
        card.email_facts.drain(..excess);
    }
    for fact in &mut card.email_facts {
        cap_string(&mut fact.kind);
        cap_string(&mut fact.subject);
        cap_string(&mut fact.predicate);
        cap_string(&mut fact.value);
    }
    if card.matter_emails.len() > MATTER_EMAILS_CAP {
        let excess = card.matter_emails.len() - MATTER_EMAILS_CAP;
        card.matter_emails.drain(..excess);
    }
    for matter in &mut card.matter_emails {
        cap_string(matter);
    }
    card
}

/// A card file within the size bound is worth reading; an unreadable
/// or oversized one is not.
fn readable_card_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.len() <= MAX_CARD_FILE_BYTES)
        .unwrap_or(false)
}

fn card_paths(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_none_or(|ext| ext == "json"))
        .filter(|path| path.is_file())
        .collect()
}

/// List every parseable card, newest-started first, with the dead
/// verdict applied against `now_ms`. An unreadable, oversized, or
/// foreign file is skipped; a missing dir simply means no runs.
pub fn read_cards(dir: &Path, now_ms: u64) -> Vec<RunCard> {
    let mut cards: Vec<RunCard> = card_paths(dir)
        .iter()
        .filter(|path| readable_card_file(path))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter_map(|text| parse_card(&text))
        .map(bound_card_size)
        .collect();
    for card in &mut cards {
        card.dead = !card.is_alive(now_ms);
    }
    cards.sort_by(|a, b| {
        b.started_at_unix_ms
            .cmp(&a.started_at_unix_ms)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });
    cards
}

/// The first live card in the list, if any — this is what blocks a
/// second engine from spawning.
pub fn first_alive(cards: &[RunCard], now_ms: u64) -> Option<&RunCard> {
    cards.iter().find(|card| card.is_alive(now_ms))
}

/// The refusal shown when a second start hits a live run.
pub fn active_run_error(card: &RunCard) -> String {
    format!(
        "a run is already active (scenario {}, started by {})",
        card.scenario, card.owner
    )
}

/// Delete card files whose run has been dead for over a day, plus
/// rename-failure leftovers (`*.tmp-*`) older than a day. Returns how
/// many files were removed.
pub fn sweep_stale_cards(dir: &Path, now_ms: u64) -> usize {
    swept_dead_cards(dir, now_ms) + swept_tmp_leftovers(dir, now_ms)
}

fn swept_dead_cards(dir: &Path, now_ms: u64) -> usize {
    let mut swept = 0;
    for path in card_paths(dir) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some(card) = parse_card(&text) else {
            continue;
        };
        if now_ms.saturating_sub(card.alive_at_unix_ms) > SWEEP_AFTER_MS
            && std::fs::remove_file(&path).is_ok()
        {
            swept += 1;
        }
    }
    swept
}

/// The engine's atomic writes stage every card as `<name>.tmp-<pid>`;
/// a failed rename strands the temp file in the shared runs dir.
/// Leftovers never parse as cards, so their age comes from the file's
/// modification time.
fn swept_tmp_leftovers(dir: &Path, now_ms: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut swept = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_leftover = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(".tmp-"));
        if !path.is_file() || !is_leftover {
            continue;
        }
        let modified_ms = entry
            .metadata()
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|age| age.as_millis() as u64);
        let older_than_a_day = modified_ms
            .and_then(|modified| now_ms.checked_sub(modified))
            .is_some_and(|age| age > SWEEP_AFTER_MS);
        if older_than_a_day && std::fs::remove_file(&path).is_ok() {
            swept += 1;
        }
    }
    swept
}

/// One poller tick: serialize the card list, compare it to the last
/// emitted snapshot (updated in place), and report whether the state
/// changed and should be emitted.
pub fn poll_tick(last: &mut Option<String>, cards: &[RunCard]) -> bool {
    let snapshot = serde_json::to_string(cards).unwrap_or_default();
    let changed = last.as_deref() != Some(snapshot.as_str());
    if changed {
        *last = Some(snapshot);
    }
    changed
}

/// Background thread that re-reads the runs dir every 500ms and
/// emits `runs://live` with the full card list whenever anything
/// changed (card added, removed, or any field moved). Dies with the
/// process.
pub fn start_poller(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            std::thread::sleep(POLL_INTERVAL);
            let cards = read_cards(&runs_dir(), now_ms());
            if poll_tick(&mut last, &cards) {
                let _ = app.emit(LIVE_EVENT, serde_json::json!({ "cards": cards }));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card_json(ask_last: Option<serde_json::Value>) -> String {
        let mut card = serde_json::json!({
            "schema": CARD_SCHEMA,
            "v": CARD_VERSION,
            "run_id": "run-1",
            "scenario": "northlight-machine",
            "owner": "gui",
            "started_at_unix_ms": 1_000,
            "alive_at_unix_ms": 2_000,
            "repeats": 1,
            "repeat": 1,
            "phase": "ask",
            "done": 2,
            "total": 10,
            "rate_per_sec": 0.0,
            "eta_ms": null,
            "elapsed_ms": 1_000,
            "events": [],
        });
        if let Some(ask_last) = ask_last {
            card["ask_last"] = ask_last;
        }
        card.to_string()
    }

    fn parse(text: &str) -> RunCard {
        bound_card_size(parse_card(text).expect("card parses"))
    }

    #[test]
    fn ask_last_parses_with_the_engine_field_names() {
        let card = parse(&card_json(Some(serde_json::json!({
            "qid": "Q06",
            "question": "When is the Halcyon deadline?",
            "answer": "March 2, 2026.",
            "value": {"kind": "date", "date": "2026-03-02"},
            "tool": "calendar",
            "lang": "fr",
        }))));
        let pair = card.ask_last.expect("the pair rode the card");
        assert_eq!(pair.qid, "Q06");
        assert_eq!(pair.question, "When is the Halcyon deadline?");
        assert_eq!(pair.answer.as_deref(), Some("March 2, 2026."));
        assert_eq!(pair.tool, "calendar");
        assert_eq!(pair.lang.as_deref(), Some("fr"));
        let value = pair.value.expect("the typed value rode along");
        assert_eq!(value.kind.as_deref(), Some("date"));
        assert_eq!(value.date.as_deref(), Some("2026-03-02"));
        assert_eq!(value.number, None);
        assert_eq!(value.text, None);
    }

    #[test]
    fn a_fresh_card_has_no_ask_last() {
        let card = parse(&card_json(None));
        assert_eq!(card.ask_last, None);
    }

    #[test]
    fn a_hostile_long_pair_is_capped_by_the_reader_bounds() {
        let huge = "x".repeat(64 * 1024);
        let card = parse(&card_json(Some(serde_json::json!({
            "qid": huge,
            "question": huge,
            "answer": huge,
            "value": {"kind": huge, "date": huge, "text": huge},
            "tool": huge,
            "lang": huge,
        }))));
        let pair = card.ask_last.expect("present");
        assert_eq!(pair.qid.len(), MAX_STRING_BYTES);
        assert_eq!(pair.question.len(), MAX_STRING_BYTES);
        assert_eq!(pair.answer.as_deref().map(str::len), Some(MAX_STRING_BYTES));
        assert_eq!(pair.tool.len(), MAX_STRING_BYTES);
        assert_eq!(pair.lang.as_deref().map(str::len), Some(MAX_STRING_BYTES));
        let value = pair.value.expect("value present");
        assert_eq!(value.kind.as_deref().map(str::len), Some(MAX_STRING_BYTES));
        assert_eq!(value.date.as_deref().map(str::len), Some(MAX_STRING_BYTES));
        assert_eq!(value.text.as_deref().map(str::len), Some(MAX_STRING_BYTES));
    }

    /// The engine writes an explicit `null` answer and language on a
    /// failed or formless ask. A `String`-typed reader field rejects
    /// the pair and drops the whole card from the live feed, so the
    /// null shape is pinned here exactly as the engine emits it.
    #[test]
    fn a_failed_ask_pair_with_null_answer_and_lang_still_parses() {
        let card = parse(&card_json(Some(serde_json::json!({
            "qid": "Q07",
            "question": "Combien de courriels attendent une réponse ?",
            "answer": null,
            "value": {"kind": "number", "date": null, "number": 42, "text": null},
            "tool": "no_match",
            "lang": null,
        }))));
        let pair = card.ask_last.expect("the failed pair still rides the card");
        assert_eq!(pair.qid, "Q07");
        assert_eq!(pair.answer, None);
        assert_eq!(pair.lang, None);
        assert_eq!(pair.tool, "no_match");
        let value = pair
            .value
            .expect("the typed value survives the null answer");
        assert_eq!(value.kind.as_deref(), Some("number"));
        assert_eq!(value.number, Some(42.0));
    }
}
