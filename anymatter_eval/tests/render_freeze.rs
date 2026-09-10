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

    assert_eq!(
        answers_rows(&report_a.manifest_path),
        answers_rows(&report_b.manifest_path)
    );
    assert_eq!(report_a.email_count, 149);
    assert_eq!(report_a.query_count, 10);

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
