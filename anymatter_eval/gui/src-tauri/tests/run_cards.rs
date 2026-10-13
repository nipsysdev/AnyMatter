//! Run-card reader, second-start gate, stale sweep, and poll-tick
//! change detection, driven against a temp runs dir — no Tauri app,
//! no engine, no real state dir.

use std::path::{Path, PathBuf};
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
            "v": 1,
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

/// A future version may rename fields; reading it would silently
/// degrade to defaults (alive_at 0 = dead), so it is refused outright.
#[test]
fn a_future_card_version_is_rejected() {
    let dir = TempDir::new("version");
    let now = runcards::now_ms();
    std::fs::write(
        dir.path.join("v2.json"),
        json!({
            "schema": CARD_SCHEMA,
            "v": 2,
            "run_id": "v2",
            "alive_at_unix_ms": now,
        })
        .to_string(),
    )
    .expect("v2 card written");

    assert!(
        read_cards(&dir.path, now).is_empty(),
        "a v:2 card is a foreign format, not a degraded read"
    );
}

/// Cards are tiny heartbeats; a bloated file in the shared dir must
/// never reach the 500ms poll.
#[test]
fn an_oversized_card_file_is_skipped_unread() {
    let dir = TempDir::new("oversize");
    let now = runcards::now_ms();
    let card = json!({
        "schema": CARD_SCHEMA,
        "v": 1,
        "run_id": "bloated",
        "alive_at_unix_ms": now,
        "phase": "x".repeat(2 * 1024 * 1024),
    });
    std::fs::write(dir.path.join("bloated.json"), card.to_string())
        .expect("oversized card written");

    assert!(
        read_cards(&dir.path, now).is_empty(),
        "a file over the size bound is skipped even when it parses"
    );
}

/// Whatever slipped under the size gate is bounded before it reaches
/// the poller or the webview: only the newest event entries, short.
#[test]
fn a_long_event_tail_is_cut_to_its_last_entries() {
    let dir = TempDir::new("event-tail");
    let now = runcards::now_ms();
    let events: Vec<String> = (0..12).map(|index| format!("event {index}")).collect();
    let card = json!({
        "schema": CARD_SCHEMA,
        "v": 1,
        "run_id": "chatty",
        "alive_at_unix_ms": now,
        "events": events,
    });
    std::fs::write(dir.path.join("chatty.json"), card.to_string()).expect("card written");

    let cards = read_cards(&dir.path, now);
    let card: &RunCard = cards.first().expect("chatty card parsed");
    assert_eq!(card.events.len(), 8);
    assert_eq!(card.events[0], "event 4", "the newest entries survive");
    assert_eq!(card.events[7], "event 11");
}

/// A heartbeat far ahead of our clock is a clock step or a corrupt
/// card; reading it as alive would block starts forever.
#[test]
fn a_heartbeat_far_in_the_future_reads_as_dead() {
    let dir = TempDir::new("future");
    let now = runcards::now_ms();
    dir.write_card("slightly-ahead.json", now + 30_000);
    dir.write_card("time-traveler.json", now + 61_000);

    let cards = read_cards(&dir.path, now);
    let slightly = cards
        .iter()
        .find(|card| card.run_id == "slightly-ahead")
        .expect("slightly-ahead card parsed");
    assert!(!slightly.dead, "a small clock skew still reads alive");
    let traveler = cards
        .iter()
        .find(|card| card.run_id == "time-traveler")
        .expect("time-traveler card parsed");
    assert!(traveler.dead, "a clock step must not read forever-alive");
    let blockers: Vec<&RunCard> = cards.iter().filter(|card| !card.dead).collect();
    assert_eq!(
        blockers.len(),
        1,
        "only the small-skew card reads alive, never the far-future one"
    );
    std::fs::remove_file(dir.path.join("slightly-ahead.json")).expect("card removed");
    assert!(
        first_alive(&read_cards(&dir.path, now), now).is_none(),
        "the far-future card never blocks a start"
    );
}

#[test]
fn a_card_with_current_work_and_facts_decodes_them() {
    let dir = TempDir::new("live-facts");
    let now = runcards::now_ms();
    let card = json!({
        "schema": CARD_SCHEMA,
        "v": 1,
        "run_id": "live",
        "alive_at_unix_ms": now,
        "last_email": { "sender": "ada@example.com", "subject": "kickoff" },
        "last_matter": "Meridian Bank Migration",
        "ask": { "qid": "Q07", "question": "who approved the transfer?" },
        "matter_emails": ["Meridian Bank Migration", "Halcyon rebrand"],
        "email_facts": [
            {
                "kind": "person",
                "subject": "Ada Lovelace",
                "predicate": "works_for",
                "value": "Meridian Bank",
            },
            {
                "kind": "money",
                "subject": "E045",
                "predicate": "amount",
                "value": "$12,000",
            },
        ],
        "facts_total": 218,
        "filings_total": 41,
    });
    std::fs::write(dir.path.join("live.json"), card.to_string()).expect("card written");

    let cards = read_cards(&dir.path, now);
    let parsed: &RunCard = cards.first().expect("live-facts card parsed");
    let email = parsed.last_email.as_ref().expect("last email");
    assert_eq!(email.sender, "ada@example.com");
    assert_eq!(email.subject, "kickoff");
    assert_eq!(
        parsed.last_matter.as_deref(),
        Some("Meridian Bank Migration")
    );
    let ask = parsed.ask.as_ref().expect("ask");
    assert_eq!(ask.qid, "Q07");
    assert_eq!(ask.question, "who approved the transfer?");
    assert_eq!(parsed.facts_total, 218);
    assert_eq!(parsed.filings_total, 41);
    assert_eq!(parsed.email_facts.len(), 2);
    assert_eq!(parsed.email_facts[0].kind, "person");
    assert_eq!(parsed.email_facts[0].subject, "Ada Lovelace");
    assert_eq!(parsed.email_facts[0].predicate, "works_for");
    assert_eq!(parsed.email_facts[0].value, "Meridian Bank");
    assert_eq!(parsed.email_facts[1].value, "$12,000");
    assert_eq!(
        parsed.matter_emails,
        vec![
            "Meridian Bank Migration".to_string(),
            "Halcyon rebrand".to_string()
        ]
    );
}

/// Whatever slipped under the size gate is bounded: the last email's
/// facts keep only their newest rows and every string in the new
/// fields is capped like the rest of the card.
#[test]
fn a_long_email_facts_list_and_oversized_strings_are_bounded() {
    let dir = TempDir::new("facts-tail");
    let now = runcards::now_ms();
    let mut facts: Vec<serde_json::Value> = (0..40)
        .map(|index| {
            json!({
                "kind": "person",
                "subject": format!("fact {index}"),
                "predicate": "works_for",
                "value": "Meridian Bank",
            })
        })
        .collect();
    facts[28]["value"] = json!("v".repeat(2 * 4096));
    let card = json!({
        "schema": CARD_SCHEMA,
        "v": 1,
        "run_id": "chatty",
        "alive_at_unix_ms": now,
        "last_matter": "m".repeat(2 * 4096),
        "matter_emails": (0..40)
            .map(|index| {
                let mut name = format!("matter {index}");
                if index == 15 {
                    name.push_str(&"x".repeat(2 * 4096));
                }
                json!(name)
            })
            .collect::<Vec<_>>(),
        "email_facts": facts,
    });
    std::fs::write(dir.path.join("chatty.json"), card.to_string()).expect("card written");

    let cards = read_cards(&dir.path, now);
    let parsed: &RunCard = cards.first().expect("chatty card parsed");
    assert_eq!(parsed.email_facts.len(), 16);
    assert_eq!(
        parsed.email_facts[0].subject, "fact 24",
        "the newest rows survive"
    );
    assert_eq!(parsed.email_facts[15].subject, "fact 39");
    let bounded = parsed
        .email_facts
        .iter()
        .find(|fact| fact.subject == "fact 28")
        .expect("kept fact row");
    assert_eq!(bounded.value.len(), 4096);
    let matter = parsed.last_matter.as_deref().expect("matter");
    assert_eq!(matter.len(), 4096);
    assert_eq!(parsed.matter_emails.len(), 30);
    assert_eq!(
        parsed.matter_emails[0], "matter 10",
        "the newest rows survive"
    );
    assert_eq!(parsed.matter_emails[29], "matter 39");
    let bounded_name = parsed
        .matter_emails
        .iter()
        .find(|name| name.starts_with("matter 15"))
        .expect("kept matter name");
    assert_eq!(bounded_name.len(), 4096);
}

fn set_modified(path: &Path, time: SystemTime) {
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("leftover opened");
    file.set_times(std::fs::FileTimes::new().set_modified(time))
        .expect("mtime set");
}

/// Rename-failure leftovers (`*.tmp-*`) share the runs dir; old ones
/// are swept by mtime since they never parse as cards.
#[test]
fn the_sweep_also_removes_old_rename_leftovers() {
    let dir = TempDir::new("tmp-sweep");
    let now = runcards::now_ms();
    let day_ago = SystemTime::now() - Duration::from_secs(25 * 60 * 60);

    let old = dir.path.join("ancient.json.tmp-4242");
    std::fs::write(&old, b"partial write").expect("old leftover written");
    set_modified(&old, day_ago);

    let fresh = dir.path.join("fresh.json.tmp-4242");
    std::fs::write(&fresh, b"partial write").expect("fresh leftover written");

    dir.write_card("recently-dead.json", now - 40_000);

    assert_eq!(sweep_stale_cards(&dir.path, now), 1);
    assert!(!old.exists(), "the old leftover is gone");
    assert!(
        fresh.exists(),
        "a fresh leftover still belongs to a live writer"
    );
    assert!(dir.has("recently-dead.json"));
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
