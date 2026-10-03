//! `scenarios`: list every scenario directory with its manifest
//! identity. Discovery mirrors the run command's scan but keeps
//! directories whose manifest is missing or unreadable — the GUI
//! needs to see the broken ones, flagged rather than hidden.

use super::docs::{ScenarioDoc, ScenariosDoc, JSONCMD_SCHEMA_VERSION};
use super::JsonCmdError;
use crate::discovery;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

pub fn scenarios_command(eval_root: &Path) -> Result<ScenariosDoc, JsonCmdError> {
    let entries = discovery::discover_scenario_dirs(eval_root);
    let scenarios = entries
        .iter()
        .map(|entry| scenario_doc(&entry.id, &entry.dir))
        .collect();
    Ok(ScenariosDoc {
        schema_version: JSONCMD_SCHEMA_VERSION,
        scenarios,
    })
}

fn scenario_doc(id: &str, dir: &Path) -> ScenarioDoc {
    let manifest = dir.join("manifest_eval.db");
    let mut doc = ScenarioDoc {
        id: id.to_string(),
        display_name: world_yaml_meta_string(dir, "title"),
        summary: world_yaml_meta_string(dir, "summary"),
        ..ScenarioDoc::default()
    };
    let Some(meta) = read_manifest_meta(&manifest) else {
        return doc;
    };
    doc.corpus_size = Some(meta.emails);
    doc.world_hash = Some(meta.world_hash);
    doc.manifest_sha256 = crate::expected::manifest_sha256(&manifest).ok();
    doc.readable = doc.manifest_sha256.is_some();
    doc
}

struct ManifestMeta {
    world_hash: String,
    emails: u64,
}

/// One read-only connection, two cheap lookups. Any failure (missing
/// file, corrupt database, missing meta row) reads as "not readable"
/// rather than an error: a broken scenario is listing data, not a
/// command failure.
fn read_manifest_meta(manifest: &Path) -> Option<ManifestMeta> {
    if !manifest.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(manifest, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let world_hash: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'world_hash'",
            [],
            |row| row.get(0),
        )
        .ok()?;
    let emails: i64 = conn
        .query_row("SELECT COUNT(*) FROM emails", [], |row| row.get(0))
        .ok()?;
    Some(ManifestMeta {
        world_hash,
        emails: emails.max(0) as u64,
    })
}

/// Read one string from the scenario's world.yaml meta table,
/// tolerantly: any parse failure or missing key reads as None. The
/// strict world schema is not involved — summary is not a schema key
/// today, so this reaches past it on purpose.
fn world_yaml_meta_string(dir: &Path, key: &str) -> Option<String> {
    let yaml = std::fs::read_to_string(dir.join("world.yaml")).ok()?;
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(&yaml).ok()?;
    value
        .get("meta")?
        .get(key)?
        .as_str()
        .map(str::to_string)
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "anymatter-eval-jsoncmd-scen-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scenarios/alpha")).unwrap();
        std::fs::create_dir_all(root.join("scenarios/broken")).unwrap();
        std::fs::create_dir_all(root.join("scenarios/no-manifest")).unwrap();
        root
    }

    fn write_alpha_manifest(root: &Path) {
        let manifest = root.join("scenarios/alpha/manifest_eval.db");
        let conn = Connection::open(&manifest).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO meta VALUES ('scenario_id', 'alpha'), ('world_hash', 'hash-alpha');
             CREATE TABLE emails (id TEXT PRIMARY KEY);
             INSERT INTO emails VALUES ('E1'), ('E2'), ('E3');",
        )
        .unwrap();
        std::fs::write(
            root.join("scenarios/alpha/world.yaml"),
            "meta:\n  scenario_id: alpha\n  title: Alpha Fixture\n",
        )
        .unwrap();
        // A corrupt manifest in the broken scenario.
        std::fs::write(root.join("scenarios/broken/manifest_eval.db"), b"not a db").unwrap();
    }

    #[test]
    fn lists_readable_and_unreadable_scenarios_sorted() {
        let root = fixture_root("list");
        write_alpha_manifest(&root);
        let doc = scenarios_command(&root).unwrap();
        assert_eq!(doc.schema_version, 1);
        let ids: Vec<&str> = doc.scenarios.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "broken", "no-manifest"]);

        let alpha = &doc.scenarios[0];
        assert!(alpha.readable);
        assert_eq!(alpha.display_name.as_deref(), Some("Alpha Fixture"));
        assert_eq!(alpha.summary, None);
        assert_eq!(alpha.corpus_size, Some(3));
        assert_eq!(alpha.world_hash.as_deref(), Some("hash-alpha"));
        assert!(alpha
            .manifest_sha256
            .as_deref()
            .is_some_and(|sha| sha.len() == 64));

        let broken = &doc.scenarios[1];
        assert!(!broken.readable);
        assert_eq!(broken.corpus_size, None);
        assert_eq!(broken.world_hash, None);
        assert_eq!(broken.manifest_sha256, None);

        let no_manifest = &doc.scenarios[2];
        assert!(!no_manifest.readable);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn empty_scenarios_tree_lists_empty() {
        let root = std::env::temp_dir().join(format!(
            "anymatter-eval-jsoncmd-scen-empty-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("scenarios")).unwrap();
        let doc = scenarios_command(&root).unwrap();
        assert!(doc.scenarios.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
