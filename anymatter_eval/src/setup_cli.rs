//! Resolution of the app binary the eval drives: an explicit `--cli`
//! wins, then the standard cargo target candidates, then a one-time
//! automatic build. Also the humanized build-age label for the run's
//! opening line.

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliResolution {
    /// `--cli` was passed — used as given, existence checked by the
    /// caller like every other path argument.
    Explicit(PathBuf),
    Candidate(PathBuf),
    None,
}

#[derive(Debug)]
pub enum BuildError {
    CargoNotFound,
    Failed(String),
}

pub const BUILD_PREAMBLE: &str =
    "building the app binaries first (first run only; can take a few minutes)";

pub fn debug_binary(repo_root: &Path) -> PathBuf {
    repo_root.join("src-tauri/target/debug/anymatter-cli")
}

pub fn release_binary(repo_root: &Path) -> PathBuf {
    repo_root.join("src-tauri/target/release/anymatter-cli")
}

pub fn candidate_binaries(repo_root: &Path) -> Vec<PathBuf> {
    vec![debug_binary(repo_root), release_binary(repo_root)]
}

/// The sidecar watchdog's target-dir candidates, in the same
/// debug-before-release order as the CLI binary.
pub fn watchdog_binaries(repo_root: &Path) -> Vec<PathBuf> {
    vec![
        repo_root.join("src-tauri/target/debug/sidecar-watchdog"),
        repo_root.join("src-tauri/target/release/sidecar-watchdog"),
    ]
}

pub fn resolve_cli_binary(explicit: Option<&Path>, candidates: &[PathBuf]) -> CliResolution {
    if let Some(path) = explicit {
        return CliResolution::Explicit(path.to_path_buf());
    }
    match candidates.iter().find(|path| path.is_file()) {
        Some(path) => CliResolution::Candidate(path.clone()),
        None => CliResolution::None,
    }
}

/// "release" when the binary sits directly inside a release target
/// directory; "debug" otherwise (also where the automatic build
/// lands). Matching only the immediate parent keeps unrelated
/// release-named components from claiming the channel.
pub fn channel_label(path: &Path) -> &'static str {
    let parent_is_release = path
        .parent()
        .and_then(|parent| parent.file_name())
        .is_some_and(|name| name == "release");
    if parent_is_release {
        "release"
    } else {
        "debug"
    }
}

/// Build the app binaries the eval drives — anymatter-cli and the
/// sidecar watchdog, from one workspace manifest (the two bins live in
/// different member crates, so the build selects the workspace, not a
/// package). The compile log stays on stderr for the user; stdout is
/// discarded so a chatty build script can never pollute a stream the
/// caller may have reserved for JSON events. Returns the fresh debug
/// binary path. Not unit-tested: spawning cargo is slower and more
/// fragile than the resolution logic it guards.
pub fn build_cli_binary(repo_root: &Path) -> Result<PathBuf, BuildError> {
    let manifest = repo_root.join("src-tauri/Cargo.toml");
    let status = Command::new("cargo")
        .arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--workspace")
        .arg("--bins")
        .stdout(std::process::Stdio::null())
        .status()
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => BuildError::CargoNotFound,
            other => BuildError::Failed(format!("cannot start cargo: {other}")),
        })?;
    if status.success() {
        Ok(debug_binary(repo_root))
    } else {
        Err(BuildError::Failed(format!(
            "building the app binaries did not succeed: {status}"
        )))
    }
}

/// today | yesterday | N days ago | YYYY-MM-DD when older than 30
/// days, over calendar days so "yesterday" matches the user's clock.
pub fn humanize_age(modified: chrono::NaiveDate, now: chrono::NaiveDate) -> String {
    match (now - modified).num_days() {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        days @ 2..=30 => format!("{days} days ago"),
        _ => modified.format("%Y-%m-%d").to_string(),
    }
}

/// The binary's build age for the opening line; "unknown" when the
/// mtime cannot be read.
pub fn built_label(path: &Path) -> String {
    let Ok(modified) = std::fs::metadata(path).and_then(|meta| meta.modified()) else {
        return "unknown".to_string();
    };
    let modified = chrono::DateTime::<chrono::Local>::from(modified).date_naive();
    humanize_age(modified, chrono::Local::now().date_naive())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("anymatter-eval-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn explicit_cli_wins_even_when_candidates_exist() {
        let dir = scratch("explicit");
        let candidate = dir.join("anymatter-cli");
        std::fs::write(&candidate, b"bin").unwrap();
        assert_eq!(
            resolve_cli_binary(
                Some(Path::new("/custom/cli")),
                std::slice::from_ref(&candidate)
            ),
            CliResolution::Explicit(PathBuf::from("/custom/cli"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn first_existing_candidate_wins_in_order() {
        let dir = scratch("candidates");
        let first = dir.join("first");
        let second = dir.join("second");
        std::fs::write(&second, b"bin").unwrap();
        assert_eq!(
            resolve_cli_binary(None, &[first.clone(), second.clone()]),
            CliResolution::Candidate(second.clone())
        );
        std::fs::write(&first, b"bin").unwrap();
        assert_eq!(
            resolve_cli_binary(None, &[first.clone(), second]),
            CliResolution::Candidate(first)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_existing_candidate_resolves_none() {
        let dir = scratch("none");
        assert_eq!(
            resolve_cli_binary(None, &[dir.join("missing"), dir.join("also-missing")]),
            CliResolution::None
        );
    }

    #[test]
    fn channel_label_splits_debug_and_release() {
        assert_eq!(
            channel_label(Path::new("/repo/src-tauri/target/debug/anymatter-cli")),
            "debug"
        );
        assert_eq!(
            channel_label(Path::new("/repo/src-tauri/target/release/anymatter-cli")),
            "release"
        );
        assert_eq!(
            channel_label(Path::new("/repo/release-notes/anymatter-cli")),
            "debug",
            "only the immediate parent names the channel"
        );
    }

    #[test]
    fn watchdog_candidates_run_debug_before_release() {
        let candidates = watchdog_binaries(Path::new("/repo"));
        assert_eq!(
            candidates,
            vec![
                PathBuf::from("/repo/src-tauri/target/debug/sidecar-watchdog"),
                PathBuf::from("/repo/src-tauri/target/release/sidecar-watchdog"),
            ]
        );
    }

    #[test]
    fn humanize_age_buckets() {
        let day = |text: &str| chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap();
        let now = day("2026-03-15");
        assert_eq!(humanize_age(day("2026-03-15"), now), "today");
        assert_eq!(humanize_age(day("2026-03-14"), now), "yesterday");
        assert_eq!(humanize_age(day("2026-03-10"), now), "5 days ago");
        assert_eq!(humanize_age(day("2026-02-13"), now), "30 days ago");
        assert_eq!(humanize_age(day("2026-02-12"), now), "2026-02-12");
        assert_eq!(humanize_age(day("2024-01-01"), now), "2024-01-01");
    }
}
