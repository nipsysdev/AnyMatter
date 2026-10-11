//! Run-card reader, second-start gate, stale sweep, and poll-tick
//! change detection, driven against a temp runs dir — no Tauri app,
//! no engine, no real state dir.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

use anymatter_eval_gui_lib::runcards::{
    self, first_alive, poll_tick, read_cards, sweep_stale_cards, RunCard, CARD_SCHEMA,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "anymatter-eval-gui-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("temp runs dir created");
        TempDir { path }
    }

    fn write_card(&self, file_name: &str, alive_at_unix_ms: u64) {
        let card = json!({
            "schema": CARD_SCHEMA,
            "v": 1,
            "run_id": file_name.trim_end_matches(".json"),
            "scenario": "northlight-machine",
            "owner": "terminal",
            "started_at_unix_ms": alive_at_unix_ms - 60_000,
            "alive_at_unix_ms": alive_at_unix_ms,
            "repeats": 1,
            "repeat": 0,
            "phase": "extracting",
            "done": 3,
            "total": 149,
            "rate_per_sec": 1.5,
            "eta_ms": 90_000,
            "elapsed_ms": 2_000,
            "events": ["line one", "line two"],
        });
        std::fs::write(self.path.join(file_name), card.to_string()).expect("card written");
    }

    fn has(&self, file_name: &str) -> bool {
        self.path.join(file_name).exists()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn the_reader_parses_cards_and_flags_the_stale_ones() {
    let dir = TempDir::new("reader");
    let now = runcards::now_ms();
    dir.write_card("fresh.json", now - 10_000);
    dir.write_card("stale.json", now - 40_000);
    std::fs::write(dir.path.join("broken.json"), "{not json").expect("junk written");
    std::fs::write(
        dir.path.join("foreign.json"),
        json!({ "unrelated": true }).to_string(),
    )
    .expect("foreign json written");

    let cards = read_cards(&dir.path, now);
    assert_eq!(cards.len(), 2, "broken and foreign files are skipped");

    let fresh = cards
        .iter()
        .find(|c| c.run_id == "fresh")
        .expect("fresh card");
    assert!(!fresh.dead);
    assert_eq!(fresh.scenario, "northlight-machine");
    assert_eq!(fresh.owner, "terminal");
    assert_eq!(fresh.events, vec!["line one", "line two"]);

    let stale = cards
        .iter()
        .find(|c| c.run_id == "stale")
        .expect("stale card");
    assert!(stale.dead);
    assert_eq!(stale.alive_at_unix_ms, now - 40_000, "death time survives");

    assert!(
        cards[0].started_at_unix_ms >= cards[1].started_at_unix_ms,
        "newest-started first"
    );
}

#[test]
fn a_missing_runs_dir_reads_as_no_cards() {
    let nowhere =
        std::env::temp_dir().join(format!("anymatter-eval-gui-absent-{}", std::process::id()));
    assert!(read_cards(&nowhere, runcards::now_ms()).is_empty());
}

#[test]
fn the_gate_blocks_while_a_card_is_fresh_and_opens_once_stale() {
    let dir = TempDir::new("gate");
    let now = runcards::now_ms();

    let open = read_cards(&dir.path, now);
    assert!(first_alive(&open, now).is_none(), "no cards, gate open");

    dir.write_card("dying.json", now - 40_000);
    let stale = read_cards(&dir.path, now);
    assert!(
        first_alive(&stale, now).is_none(),
        "a stale card does not block a start"
    );

    dir.write_card("live.json", now - 5_000);
    let cards = read_cards(&dir.path, now);
    let blocker = first_alive(&cards, now).expect("fresh card blocks");
    assert_eq!(
        runcards::active_run_error(blocker),
        "a run is already active (scenario northlight-machine, started by terminal)"
    );
}

#[test]
fn the_sweep_removes_only_cards_older_than_a_day() {
    let dir = TempDir::new("sweep");
    let now = runcards::now_ms();
    let day_ms = Duration::from_secs(24 * 60 * 60).as_millis() as u64;
    dir.write_card("fresh.json", now - 10_000);
    dir.write_card("recently-dead.json", now - 40_000);
    dir.write_card("ancient.json", now - day_ms - 3_600_000);
    std::fs::write(
        dir.path.join("foreign.json"),
        json!({ "unrelated": true }).to_string(),
    )
    .expect("foreign json written");
    std::fs::write(dir.path.join("broken.json"), "{not json").expect("junk written");

    assert_eq!(sweep_stale_cards(&dir.path, now), 1);
    assert!(!dir.has("ancient.json"), "the ancient card is gone");
    for kept in [
        "fresh.json",
        "recently-dead.json",
        "foreign.json",
        "broken.json",
    ] {
        assert!(dir.has(kept), "{kept} survives the sweep");
    }
    assert_eq!(
        sweep_stale_cards(&dir.path, now),
        0,
        "second sweep is a no-op"
    );
}

#[test]
fn the_poll_tick_emits_only_when_the_card_state_changes() {
    let dir = TempDir::new("poll");
    let now = runcards::now_ms();
    let mut last = None;

    assert!(poll_tick(&mut last, &[]), "startup emits the empty state");
    assert!(!poll_tick(&mut last, &[]), "no cards, no change, no emit");

    dir.write_card("p.json", now);
    let cards = read_cards(&dir.path, now);
    assert_eq!(cards.len(), 1);
    assert!(poll_tick(&mut last, &cards), "new card is a change");
    assert!(!poll_tick(&mut last, &cards), "unchanged, no emit");

    let mut phase_moved = cards.clone();
    phase_moved[0].phase = "scoring".into();
    assert!(
        poll_tick(&mut last, &phase_moved),
        "field change is a change"
    );

    let mut counts_moved = phase_moved.clone();
    counts_moved[0].done += 1;
    assert!(poll_tick(&mut last, &counts_moved), "progress is a change");
    assert!(!poll_tick(&mut last, &counts_moved));

    assert!(poll_tick(&mut last, &[]), "card removal is a change");
}

#[test]
fn cards_missing_optional_fields_still_parse() {
    let dir = TempDir::new("lenient");
    let now = runcards::now_ms();
    std::fs::write(
        dir.path.join("sparse.json"),
        json!({
            "schema": CARD_SCHEMA,
            "run_id": "sparse",
            "alive_at_unix_ms": now,
        })
        .to_string(),
    )
    .expect("sparse card written");

    let cards = read_cards(&dir.path, now);
    let card: &RunCard = cards.first().expect("sparse card parsed");
    assert_eq!(card.run_id, "sparse");
    assert!(!card.dead);
    assert_eq!(card.phase, "");
}

/// The engine serializes a missing time estimate as JSON null (ask
/// phase, pre-first-tick) — the reader must keep that card, not drop
/// it on a u64 parse failure.
#[test]
fn a_card_with_no_eta_estimate_still_parses() {
    let dir = TempDir::new("null-eta");
    let now = runcards::now_ms();
    let card = json!({
        "schema": CARD_SCHEMA,
        "v": 1,
        "run_id": "asking",
        "scenario": "northlight-machine",
        "owner": "terminal",
        "started_at_unix_ms": now - 60_000,
        "alive_at_unix_ms": now,
        "repeats": 1,
        "repeat": 1,
        "phase": "ask",
        "done": 0,
        "total": 0,
        "rate_per_sec": 0.0,
        "eta_ms": null,
        "elapsed_ms": 500,
        "events": [],
    });
    std::fs::write(dir.path.join("asking.json"), card.to_string()).expect("card written");

    let cards = read_cards(&dir.path, now);
    let parsed = cards.first().expect("null-eta card parsed");
    assert_eq!(parsed.eta_ms, None);
}
