//! Full Disk Access + Mail-data presence probing for the Envelope
//! Index. One cheap `File::open` (plus the directory listing to find
//! the newest `V*` store): a permission failure means Full Disk Access
//! is missing, a missing path means no Apple Mail data, anything else
//! is treated conservatively as denied.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Result of one access probe.
#[derive(Debug)]
pub(crate) enum AccessProbe {
    Granted(PathBuf),
    Denied,
    MailAbsent,
}

/// Probe the live system database.
pub(crate) fn probe() -> AccessProbe {
    probe_mail_root(&mail_root())
}

/// Resolve the newest database for a one-shot live read (dev probe bin).
pub(crate) fn resolve_envelope_index() -> Option<PathBuf> {
    resolve_envelope_index_in(&mail_root())
}

pub(crate) fn mail_root() -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_default();
    Path::new(&home).join("Library").join("Mail")
}

fn probe_mail_root(mail_root: &Path) -> AccessProbe {
    let entries = match std::fs::read_dir(mail_root) {
        Ok(entries) => entries,
        Err(e) => {
            return match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => AccessProbe::MailAbsent,
                _ => AccessProbe::Denied,
            }
        }
    };
    let candidates = version_dirs(entries);
    candidates
        .iter()
        .map(|v| v.join("MailData").join("Envelope Index"))
        .find(|p| p.is_file())
        .map(|p| probe_file(&p))
        .unwrap_or(AccessProbe::MailAbsent)
}

/// Newest `V*/MailData/Envelope Index` under the Mail root, or None.
fn resolve_envelope_index_in(mail_root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(mail_root).ok()?;
    let candidates = version_dirs(entries);
    candidates
        .iter()
        .map(|v| v.join("MailData").join("Envelope Index"))
        .find(|path| path.is_file())
}

/// Version directories sorted newest-first. Numeric suffix sort —
/// lexicographic would rank V9 above V10.
pub(crate) fn version_dirs(entries: std::fs::ReadDir) -> Vec<PathBuf> {
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('V'))
        })
        .collect();
    versions.sort_by(|a, b| version_key(b).cmp(&version_key(a)).then_with(|| b.cmp(a)));
    versions
}

fn version_key(path: &Path) -> u64 {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix('V'))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn probe_file(path: &Path) -> AccessProbe {
    match File::open(path) {
        Ok(_) => AccessProbe::Granted(path.to_path_buf()),
        Err(e) => match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => AccessProbe::MailAbsent,
            // PermissionDenied and unknown failures alike: retry-worthy
            // only via the user granting access, so surface as denied.
            _ => AccessProbe::Denied,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-ingest-access-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_db(mail_root: &Path, version: &str) -> PathBuf {
        let data = mail_root.join(version).join("MailData");
        fs::create_dir_all(&data).unwrap();
        let db = data.join("Envelope Index");
        fs::write(&db, b"fixture").unwrap();
        db
    }

    #[test]
    fn missing_mail_root_is_mail_absent() {
        let root = scratch("missing");
        assert!(matches!(
            probe_mail_root(&root.join("nope")),
            AccessProbe::MailAbsent
        ));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unreadable_database_is_denied() {
        let root = scratch("denied");
        let db = make_db(&root, "V10");
        fs::set_permissions(&db, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(matches!(probe_mail_root(&root), AccessProbe::Denied));
        fs::set_permissions(&db, fs::Permissions::from_mode(0o644)).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn readable_database_is_granted() {
        let root = scratch("granted");
        let db = make_db(&root, "V10");
        match probe_mail_root(&root) {
            AccessProbe::Granted(p) => assert_eq!(p, db),
            other => panic!("expected Granted, got {other:?}"),
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn newest_version_dir_wins() {
        let root = scratch("versions");
        make_db(&root, "V9");
        let newest = make_db(&root, "V10");
        assert_eq!(resolve_envelope_index_in(&root), Some(newest));
        fs::remove_dir_all(&root).unwrap();
    }
}
