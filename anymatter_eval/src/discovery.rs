//! Scenario discovery for `anymatter_eval run`: turns a bare inbox
//! name (or the legacy directory-path form) into the scenario
//! directory to run. A scenario is a subdirectory of `scenarios/`
//! carrying a manifest_eval.db; its id is the directory name.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioEntry {
    pub id: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// The argument was a directory path — separator present or an
    /// existing directory — which is the pre-discovery invocation
    /// form, passed through unchanged.
    ExactDir(PathBuf),
    Matched(ScenarioEntry),
    NoMatches,
    Ambiguous(Vec<ScenarioEntry>),
}

/// All scenario directories under `<root>/scenarios/`, sorted by id so
/// listings are stable — including directories whose manifest is
/// missing or unreadable (the JSON scenarios listing surfaces those as
/// unreadable instead of hiding them).
pub fn discover_scenario_dirs(root: &Path) -> Vec<ScenarioEntry> {
    let Ok(entries) = std::fs::read_dir(root.join("scenarios")) else {
        return Vec::new();
    };
    let mut scenarios: Vec<ScenarioEntry> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| ScenarioEntry {
            id: entry.file_name().to_string_lossy().into_owned(),
            dir: entry.path(),
        })
        .collect();
    scenarios.sort_by(|a, b| a.id.cmp(&b.id));
    scenarios
}

/// All runnable scenarios under `<root>/scenarios/`, sorted by id so
/// listings are stable. Directories without a manifest_eval.db are
/// ignored.
pub fn discover_scenarios(root: &Path) -> Vec<ScenarioEntry> {
    discover_scenario_dirs(root)
        .into_iter()
        .filter(|entry| entry.dir.join("manifest_eval.db").is_file())
        .collect()
}

pub fn resolve_selection(arg: &str, scenarios: &[ScenarioEntry]) -> Selection {
    if arg.contains('/') || arg.contains('\\') {
        return Selection::ExactDir(PathBuf::from(arg));
    }
    // A working-directory directory that is itself a complete
    // scenario (manifest present) is the legacy local-invocation
    // form and wins over the id — anything less (an empty or decoy
    // dir that merely shares the id) would shadow the discovered
    // scenario.
    if Path::new(arg).is_dir() && Path::new(arg).join("manifest_eval.db").is_file() {
        return Selection::ExactDir(PathBuf::from(arg));
    }
    if let Some(entry) = scenarios.iter().find(|entry| entry.id == arg) {
        return Selection::Matched(entry.clone());
    }
    if Path::new(arg).is_dir() {
        return Selection::ExactDir(PathBuf::from(arg));
    }
    let needle = arg.to_lowercase();
    let matches: Vec<ScenarioEntry> = scenarios
        .iter()
        .filter(|entry| entry.id.to_lowercase().contains(&needle))
        .cloned()
        .collect();
    match matches.as_slice() {
        [] => Selection::NoMatches,
        [only] => Selection::Matched(only.clone()),
        _ => Selection::Ambiguous(matches),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// resolve_selection's directory check reads the process-wide
    /// working directory, so every test that depends on (or changes)
    /// it runs under this lock.
    static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A temp scenarios tree: each named subdir gets a
    /// manifest_eval.db, plus a decoy dir without one.
    fn scenario_tree(tag: &str, names: &[&str]) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("anymatter-eval-disc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for name in names {
            let dir = root.join("scenarios").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("manifest_eval.db"), b"db").unwrap();
        }
        std::fs::create_dir_all(root.join("scenarios/no-manifest")).unwrap();
        root
    }

    fn entry(id: &str, dir: &str) -> ScenarioEntry {
        ScenarioEntry {
            id: id.to_string(),
            dir: PathBuf::from(dir),
        }
    }

    #[test]
    fn discovery_keeps_manifest_dirs_and_sorts_by_id() {
        let root = scenario_tree("sort", &["zeta", "alpha", "mid"]);
        let found = discover_scenarios(&root);
        assert_eq!(
            found,
            vec![
                entry("alpha", &root.join("scenarios/alpha").to_string_lossy()),
                entry("mid", &root.join("scenarios/mid").to_string_lossy()),
                entry("zeta", &root.join("scenarios/zeta").to_string_lossy()),
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn discovery_on_missing_root_is_empty() {
        assert!(discover_scenarios(&scenario_tree("missing", &[])).is_empty());
    }

    #[test]
    fn path_separator_form_passes_through_without_fs_lookup() {
        // The scenarios list is empty, so no id can match — the
        // separator alone must still produce a directory passthrough.
        let selection = resolve_selection("scenarios/northlight-machine", &[]);
        assert_eq!(
            selection,
            Selection::ExactDir(PathBuf::from("scenarios/northlight-machine"))
        );
    }

    #[test]
    fn existing_directory_name_passes_through() {
        let _guard = CWD_LOCK.lock().unwrap();
        // Test binaries run from the package root, where `src` always
        // exists — no separator needed for the directory form.
        let selection = resolve_selection("src", &[]);
        assert_eq!(selection, Selection::ExactDir(PathBuf::from("src")));
    }

    #[test]
    fn exact_case_sensitive_id_wins() {
        let _guard = CWD_LOCK.lock().unwrap();
        let scenarios = [entry("Alpha", "/a"), entry("alpine", "/b")];
        assert_eq!(
            resolve_selection("Alpha", &scenarios),
            Selection::Matched(entry("Alpha", "/a"))
        );
    }

    /// An exact scenario id outranks a same-named directory in the
    /// caller's working directory unless that directory is itself a
    /// complete scenario — the discovered scenario is what the user
    /// asked for, not a decoy cwd shadow.
    #[test]
    fn exact_id_wins_over_a_same_named_working_directory() {
        let _guard = CWD_LOCK.lock().unwrap();
        // Test binaries run from the package root, where `src` always
        // exists as a directory but carries no manifest.
        let scenarios = [entry("src", "/discovered/src")];
        assert_eq!(
            resolve_selection("src", &scenarios),
            Selection::Matched(entry("src", "/discovered/src"))
        );
    }

    #[test]
    fn complete_local_scenario_dir_wins_over_the_same_named_id() {
        let _guard = CWD_LOCK.lock().unwrap();
        let root = scenario_tree("localshadow", &[]);
        let local = root.join("northlight-machine");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("manifest_eval.db"), b"db").unwrap();
        // A failing assert before the restore would strand every
        // other test in the temp dir, so restoration rides Drop.
        struct RestoreCwd(std::path::PathBuf);
        impl Drop for RestoreCwd {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.0);
            }
        }
        let _restore = RestoreCwd(std::env::current_dir().unwrap());
        std::env::set_current_dir(&root).unwrap();
        let scenarios = [entry(
            "northlight-machine",
            "/discovered/northlight-machine",
        )];
        assert_eq!(
            resolve_selection("northlight-machine", &scenarios),
            Selection::ExactDir(PathBuf::from("northlight-machine")),
            "a cwd directory with its own manifest is the legacy local form"
        );
        drop(_restore);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unique_substring_matches_case_insensitively() {
        let _guard = CWD_LOCK.lock().unwrap();
        let scenarios = [entry("northlight-machine", "/n"), entry("harbor", "/h")];
        assert_eq!(
            resolve_selection("north", &scenarios),
            Selection::Matched(entry("northlight-machine", "/n"))
        );
        assert_eq!(
            resolve_selection("HARBOR", &scenarios),
            Selection::Matched(entry("harbor", "/h"))
        );
    }

    #[test]
    fn case_insensitive_exact_id_matches_without_case_twin() {
        let _guard = CWD_LOCK.lock().unwrap();
        let scenarios = [entry("Northlight-Machine", "/n")];
        assert_eq!(
            resolve_selection("northlight-machine", &scenarios),
            Selection::Matched(entry("Northlight-Machine", "/n"))
        );
    }

    #[test]
    fn ambiguous_substring_lists_all_matches() {
        let _guard = CWD_LOCK.lock().unwrap();
        let scenarios = [
            entry("northlight-machine", "/n"),
            entry("northern-harbor", "/h"),
        ];
        assert_eq!(
            resolve_selection("north", &scenarios),
            Selection::Ambiguous(vec![
                entry("northlight-machine", "/n"),
                entry("northern-harbor", "/h"),
            ])
        );
    }

    #[test]
    fn zero_matches_reports_nothing() {
        let _guard = CWD_LOCK.lock().unwrap();
        assert_eq!(
            resolve_selection("atlantis", &[entry("northlight-machine", "/n")]),
            Selection::NoMatches
        );
    }
}
