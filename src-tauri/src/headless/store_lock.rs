//! Single-instance store lock for the headless CLI: an exclusive,
//! non-blocking flock on a `<db-path>.cli-lock` file next to the
//! canonicalized database path. Two CLI sessions on one store would
//! otherwise adopt the same sidecar, and the second session's exit
//! would tear the sidecar down for both. Only the CLI takes this
//! lock — the GUI, the eval GUI, and the front door keep their own
//! sidecar sharing. The kernel releases the flock when the holding
//! process dies, and the lockfile is never unlinked (a re-created
//! inode would hand later openers an independent flock), so a stale
//! file cannot wedge the store.
//!
//! PRIVACY: errors are fixed codes only — never the db path.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum StoreLockError {
    /// Another CLI session holds the store.
    Contended,
    /// The lockfile (hence the store location) cannot be used.
    Unavailable,
}

/// Process-lifetime handle: the flock releases when this drops or
/// when the process dies, whichever comes first.
#[derive(Debug)]
pub struct StoreLock {
    _file: File,
}

impl StoreLock {
    /// Acquire the CLI's exclusive hold on the store at `db_path`.
    /// Contention returns immediately — never waits.
    pub fn acquire(db_path: &Path) -> Result<Self, StoreLockError> {
        let lock_path = lock_path_for(db_path).map_err(|_| StoreLockError::Unavailable)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|_| StoreLockError::Unavailable)?;
        // .mode(0o600) applies only at creation; a lockfile left by an
        // earlier run keeps its old permissions, so every acquire
        // re-tightens it to owner-only.
        if file
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .is_err()
        {
            return Err(StoreLockError::Unavailable);
        }
        let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if held {
            return Ok(Self { _file: file });
        }
        match io::Error::last_os_error().raw_os_error() {
            Some(libc::EWOULDBLOCK) => Err(StoreLockError::Contended),
            _ => Err(StoreLockError::Unavailable),
        }
    }
}

/// The lockfile sits next to the database, named after the
/// canonicalized db path so two spellings of the same store (symlinked
/// temp dirs, relative vs absolute) map to one lock. A database that
/// does not exist yet canonicalizes through its parent directory.
fn lock_path_for(db_path: &Path) -> io::Result<PathBuf> {
    let canonical = match db_path.canonicalize() {
        Ok(path) => path,
        Err(_) => {
            let parent = db_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let name = db_path
                .file_name()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            parent.canonicalize()?.join(name)
        }
    };
    let mut path = canonical.into_os_string();
    path.push(".cli-lock");
    Ok(PathBuf::from(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::testutil::scratch;
    use std::os::unix::fs::PermissionsExt;

    /// Acquire, contend, release, re-acquire — the lock must be free
    /// again after the holder drops. The db file does not exist yet,
    /// so the lockfile path goes through the parent-canonicalize seam.
    #[test]
    fn second_acquire_contends_then_release_frees_the_lock() {
        let dir = scratch("store-lock");
        let db = dir.join("m.db");
        let first = StoreLock::acquire(&db).expect("first acquire");
        match StoreLock::acquire(&db) {
            Err(StoreLockError::Contended) => {}
            other => panic!("second acquire must contend, got {other:?}"),
        }
        drop(first);
        StoreLock::acquire(&db).expect("acquire after release");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// With the db file present, the lockfile lands next to it under
    /// the `.cli-lock` suffix and still guards exclusively. The temp
    /// dir path itself is non-canonical on macOS (/var → /private/var),
    /// so both acquires here also pin that they map to one lock.
    #[test]
    fn existing_db_gets_a_lockfile_next_to_it() {
        let dir = scratch("store-lock-existing");
        let db = dir.join("m.db");
        std::fs::write(&db, b"").unwrap();
        let first = StoreLock::acquire(&db).expect("first acquire");
        assert!(
            dir.join("m.db.cli-lock").is_file(),
            "lockfile sits next to the db"
        );
        assert!(matches!(
            StoreLock::acquire(&db),
            Err(StoreLockError::Contended)
        ));
        drop(first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A lockfile left behind by an older run may carry loose
    /// permissions; every acquire re-tightens it to owner-only.
    #[test]
    fn preexisting_lockfile_is_tightened_to_owner_only() {
        let dir = scratch("store-lock-perms");
        let db = dir.join("m.db");
        let lock_path = dir.join("m.db.cli-lock");
        std::fs::write(&lock_path, b"").unwrap();
        std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let _guard = StoreLock::acquire(&db).expect("acquire over the loose lockfile");
        let mode = std::fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
