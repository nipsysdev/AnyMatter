//! The shared-body crate pins its conversion dependencies to the
//! exact lines src-tauri uses: the app and the eval harness must
//! convert through byte-identical dependency versions. This test
//! reads both manifests from the repo root and fails loudly when one
//! side's pin drifts.

use std::path::Path;

fn pinned_dependency_lines(manifest: &str) -> Vec<String> {
    ["html2text", "mail-parser", "scraper"]
        .iter()
        .map(|dependency| {
            manifest
                .lines()
                .find(|line| line.trim_start().starts_with(&format!("{dependency} =")))
                .unwrap_or_else(|| panic!("{dependency} pin missing from a Cargo.toml"))
                .trim()
                .to_string()
        })
        .collect()
}

#[test]
fn shared_body_pins_match_the_app_manifest() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("anymatter_body sits directly under the repo root");
    let body_manifest = std::fs::read_to_string(repo_root.join("anymatter_body/Cargo.toml"))
        .expect("anymatter_body/Cargo.toml reads");
    let app_manifest = std::fs::read_to_string(repo_root.join("src-tauri/Cargo.toml"))
        .expect("src-tauri/Cargo.toml reads");
    assert_eq!(
        pinned_dependency_lines(&body_manifest),
        pinned_dependency_lines(&app_manifest),
        "html2text/mail-parser/scraper pins must be identical in anymatter_body and src-tauri"
    );
}
