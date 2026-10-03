//! One-shot eval-binary invocations plus engine location. Resolution
//! order: an env override (which must exist when set), then the debug
//! build (freshness over a stale release), then release. The working
//! directory is always the eval crate root — `run` discovers the repo
//! root (and with it the runs dir) by walking up from cwd.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct CmdOutcome {
    pub exit: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// The eval crate root this GUI lives in (`gui/` is one level down).
pub fn eval_root() -> PathBuf {
    if let Ok(from_env) = std::env::var("ANYMATTER_EVAL_ROOT") {
        return PathBuf::from(from_env);
    }
    let lexical = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    lexical.canonicalize().unwrap_or(lexical)
}

/// The engine binary, when one is already built. Debug wins over
/// release: it tracks dev edits, where a stale release binary would
/// silently shadow fresh work. An explicit but missing env override
/// errors rather than quietly falling back.
pub fn engine_bin() -> Result<PathBuf, String> {
    if let Ok(from_env) = std::env::var("ANYMATTER_EVAL_BIN") {
        let path = PathBuf::from(from_env);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "ANYMATTER_EVAL_BIN is set but {} does not exist",
            path.display()
        ));
    }
    let root = eval_root();
    ["debug", "release"]
        .iter()
        .map(|profile| root.join("target").join(profile).join("anymatter_eval"))
        .find(|bin| bin.is_file())
        .ok_or_else(|| {
            format!(
                "no engine binary under {} — it will be built on next start",
                root.join("target").display()
            )
        })
}

/// Locate the engine, building it once if no binary exists yet. The
/// app calls this at startup so every later command can assume the
/// binary is there.
pub fn ensure_engine_built() -> Result<PathBuf, String> {
    if let Ok(bin) = engine_bin() {
        return Ok(bin);
    }
    let root = eval_root();
    let manifest = root.join("Cargo.toml");
    if !manifest.is_file() {
        return Err(format!(
            "eval crate not found at {} — set ANYMATTER_EVAL_ROOT",
            root.display()
        ));
    }
    // A set-but-missing env override would waste a full build only to
    // error again on the same check — surface it before building.
    if std::env::var_os("ANYMATTER_EVAL_BIN").is_some() {
        return engine_bin();
    }
    let output = Command::new("cargo")
        .arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .map_err(|e| format!("failed to run cargo for {}: {e}", manifest.display()))?;
    if !output.status.success() {
        return Err(format!(
            "engine build failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    engine_bin()
}

/// Run one engine subcommand to completion and return its captured
/// streams verbatim — the webview owns parsing the JSON contract.
pub fn run_cmd(bin: &Path, args: &[String]) -> CmdOutcome {
    match Command::new(bin)
        .args(args)
        .current_dir(eval_root())
        .output()
    {
        Ok(output) => CmdOutcome {
            exit: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        Err(e) => CmdOutcome {
            exit: None,
            stdout: String::new(),
            stderr: format!("failed to spawn {}: {e}", bin.display()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_binary_reports_spawn_failure_instead_of_panicking() {
        let missing = Path::new("/nonexistent/anymatter_eval");
        let outcome = run_cmd(missing, &["runs".into()]);
        assert_eq!(outcome.exit, None);
        assert!(outcome.stderr.contains("failed to spawn"));
    }
}
