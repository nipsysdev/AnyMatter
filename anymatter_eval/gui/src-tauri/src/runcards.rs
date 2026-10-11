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

/// A card older than this is a dead run, not a live one.
pub const STALE_AFTER: Duration = Duration::from_secs(30);

/// Cards older than this are sweepable leftovers of dead runs.
pub const SWEEP_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// How often the poller re-reads the runs dir.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Tauri event carrying the card list on every change.
pub const LIVE_EVENT: &str = "runs://live";

/// Tauri event carrying the exit outcome of a GUI-spawned run.
pub const OWNED_ENDED_EVENT: &str = "runs://owned-ended";

const STALE_AFTER_MS: u64 = STALE_AFTER.as_millis() as u64;
const SWEEP_AFTER_MS: u64 = SWEEP_AFTER.as_millis() as u64;

/// One live run card, exactly the engine's envelope plus the derived
/// `dead` verdict (never read from the file).
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RunCard {
    pub schema: String,
    pub run_id: String,
    pub scenario: String,
    pub owner: String,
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
    #[serde(skip_deserializing)]
    pub dead: bool,
}

impl RunCard {
    pub fn is_alive(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.alive_at_unix_ms) <= STALE_AFTER_MS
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

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_card(text: &str) -> Option<RunCard> {
    let card = serde_json::from_str::<RunCard>(text).ok()?;
    (card.schema == CARD_SCHEMA).then_some(card)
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
/// verdict applied against `now_ms`. An unreadable or foreign file is
/// skipped; a missing dir simply means no runs.
pub fn read_cards(dir: &Path, now_ms: u64) -> Vec<RunCard> {
    let mut cards: Vec<RunCard> = card_paths(dir)
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter_map(|text| parse_card(&text))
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

/// Delete card files whose run has been dead for over a day. Only
/// files that parse as cards are touched. Returns how many were
/// removed.
pub fn sweep_stale_cards(dir: &Path, now_ms: u64) -> usize {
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
