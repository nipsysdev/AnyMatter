use anymatter_eval::parse_world;
use anymatter_eval::realify::Severity;
use anymatter_eval::render::{render, RenderOptions};
use std::path::{Path, PathBuf};

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "anymatter-render-freeze-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn answers_rows(db: &Path) -> Vec<(String, String, i64)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut statement = conn
        .prepare("SELECT query_id, answer, refusal FROM answers ORDER BY query_id")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn meta_rows(db: &Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut statement = conn
        .prepare("SELECT key, value FROM meta ORDER BY key")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn mention_rows(db: &Path) -> Vec<(String, String, String)> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut statement = conn
        .prepare(
            "SELECT email_id, entity_id, surface FROM email_mentions
             ORDER BY email_id, entity_id, surface",
        )
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn frozen_render_is_byte_stable_and_matches_committed_corpus() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    let scenario = PathBuf::from("scenarios/northlight-machine");
    let first = temp_root("a");
    let second = temp_root("b");

    let report_a = render(
        &world,
        &scenario.join("bodies"),
        &first,
        &RenderOptions::default(),
    )
    .unwrap();
    let report_b = render(
        &world,
        &scenario.join("bodies"),
        &second,
        &RenderOptions::default(),
    )
    .unwrap();

    let mbox_a = std::fs::read(&report_a.mbox_path).unwrap();
    let mbox_b = std::fs::read(&report_b.mbox_path).unwrap();
    assert_eq!(
        mbox_a, mbox_b,
        "two renders of identical inputs must match byte for byte"
    );

    let committed = include_bytes!("../scenarios/northlight-machine/corpus.mbox");
    assert_eq!(
        mbox_a,
        committed[..],
        "the committed corpus must be reproducible from world + bodies alone"
    );

    let sent_a = std::fs::read(&report_a.sent_mbox_path).unwrap();
    let sent_b = std::fs::read(&report_b.sent_mbox_path).unwrap();
    assert_eq!(sent_a, sent_b, "the sent mbox is byte-stable too");
    let committed_sent = include_bytes!("../scenarios/northlight-machine/sent.mbox");
    assert_eq!(sent_a, committed_sent[..]);

    // The split: the owner's twenty-one sends (eighteen originals plus
    // the three DSN-wrapped externals) leave the archive for sent.mbox.
    assert_eq!(
        report_a.email_count, 206,
        "the manifest still covers all emails"
    );
    assert_eq!(
        anymatter_eval::format::read_mboxrd(&mbox_a).unwrap().len(),
        185,
        "archive holds the 185 non-owner messages"
    );
    assert_eq!(
        anymatter_eval::format::read_mboxrd(&sent_a).unwrap().len(),
        21,
        "sent.mbox holds the owner's 21 messages"
    );

    // The committed manifest is ratcheted too: an edit that changes
    // answer derivation without touching emission bytes must fail
    // here instead of passing with a stale db. The mention rows are
    // part of the ratchet — the gold key must not drift either.
    let committed_db = scenario.join("manifest_eval.db");
    assert_eq!(
        answers_rows(&report_a.manifest_path),
        answers_rows(&committed_db)
    );
    assert_eq!(
        meta_rows(&report_a.manifest_path),
        meta_rows(&committed_db),
        "observed_as_of is a committed row now — the full meta set ratchets"
    );
    let observed_of = |db: &Path| {
        meta_rows(db)
            .into_iter()
            .find(|(key, _)| key == "observed_as_of")
            .map(|(_, value)| value)
    };
    assert_eq!(
        observed_of(&report_a.manifest_path).as_deref(),
        Some("2026-09-25T00:00:00Z"),
        "the observation date is the day after the corpus's newest email"
    );
    assert_eq!(
        observed_of(&report_a.manifest_path),
        observed_of(&report_b.manifest_path),
        "the observation date is byte-stable across renders"
    );
    assert_eq!(
        mention_rows(&report_a.manifest_path),
        mention_rows(&committed_db)
    );
    assert_eq!(
        answers_rows(&report_a.manifest_path),
        answers_rows(&report_b.manifest_path)
    );
    assert_eq!(
        mention_rows(&report_a.manifest_path),
        mention_rows(&report_b.manifest_path)
    );

    // Exactly one bare RFC 3676 delimiter per message: quoted
    // separators carry the "> " prefix, so "\n-- \n" may appear at
    // most once no matter how deep the quote chain nests.
    let corpus_text = String::from_utf8_lossy(&mbox_a).into_owned();
    for message in corpus_text.split("\nFrom ").skip(1) {
        let delimiters = message.match_indices("\n-- \n").count();
        assert!(
            delimiters <= 1,
            "message carries {delimiters} bare signature delimiters: {}",
            &message[..message.len().min(120)]
        );
    }

    assert_eq!(report_a.email_count, 206);
    assert_eq!(report_a.query_count, 42);

    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}

#[test]
fn severity_none_render_is_stable_passthrough() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    let scenario = PathBuf::from("scenarios/northlight-machine");
    let first = temp_root("none-a");
    let second = temp_root("none-b");
    let options = RenderOptions {
        severity: Severity::None,
    };
    let report_a = render(&world, &scenario.join("bodies"), &first, &options).unwrap();
    let report_b = render(&world, &scenario.join("bodies"), &second, &options).unwrap();
    let mbox_a = std::fs::read(&report_a.mbox_path).unwrap();
    let mbox_b = std::fs::read(&report_b.mbox_path).unwrap();
    assert_eq!(mbox_a, mbox_b);
    assert!(!String::from_utf8_lossy(&mbox_a).contains("\n> On "));
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}
