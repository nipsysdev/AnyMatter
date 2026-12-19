//! Ingest poll loop: a 2s tick that re-probes access (one cheap
//! File::open), keeps a persistent read-only connection, and re-reads
//! counts only when the fingerprints (main+wal) or PRAGMA data_version
//! changed since the last read — a quiet database costs four stats and
//! one pragma. Errors: BUSY/LOCKED skips the tick silently; anything
//! else sets the Error phase and retries next tick; a lost permission
//! demotes to NeedsPermission. Threads die with the process.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use rusqlite::Connection;
use tauri::{AppHandle, Emitter, Manager};

use super::access::{self, AccessProbe};
use super::envelope::{self, Fingerprint};
use super::{
    apply_access_probe, set_phase, status_of, IngestPhase, IngestServer, IngestStats, INGEST_EVENT,
};
use crate::account::{apple_mirror_allowed, SourceKind};
use crate::jobs::{self, JobId};
use crate::store::sync::{mirror_progress, sync_tick, SyncTick};
use crate::store::Store;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Pure tick decisions, pinned by tests without a Tauri app. The
/// source gate is evaluated FIRST and without touching the disk: an
/// mbox or missing source takes the Apple mirror out of scope
/// entirely, so the Envelope Index path is never read for an account
/// that may not mirror. Only an apple source reaches the access
/// probe, which is the only branch that can mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MirrorScope {
    AppleSource,
    NotMirroring,
}

fn mirror_scope(source: Option<SourceKind>) -> MirrorScope {
    match source {
        Some(SourceKind::Apple) => MirrorScope::AppleSource,
        None | Some(SourceKind::Mbox) => MirrorScope::NotMirroring,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MirrorTick {
    Mirror,
    Wait,
}

fn mirror_tick(probe: &AccessProbe) -> MirrorTick {
    match probe {
        AccessProbe::Granted(_) => MirrorTick::Mirror,
        AccessProbe::Denied | AccessProbe::MailAbsent => MirrorTick::Wait,
    }
}

/// Cached read state: the persistent RO connection plus the change
/// detectors that let a tick skip all work.
struct Reader {
    path: PathBuf,
    conn: Connection,
    fp_main: Fingerprint,
    fp_wal: Option<Fingerprint>,
    data_version: i64,
    /// Set on (re)open — forces one read even if the detectors look idle.
    dirty: bool,
}

/// Open error, distinguished so BUSY can skip silently while schema
/// and other failures surface as the Error phase.
enum ReadError {
    Sqlite(rusqlite::Error),
    Schema(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Sqlite(e) => e.fmt(f),
            ReadError::Schema(why) => f.write_str(why),
        }
    }
}

pub(super) fn spawn(app: AppHandle) {
    thread::spawn(move || {
        let mut reader: Option<Reader> = None;
        loop {
            thread::sleep(POLL_INTERVAL);
            tick(&app, &mut reader);
        }
    });
}

fn tick(app: &AppHandle, reader: &mut Option<Reader>) {
    // The source gate runs BEFORE the access probe: probing reads the
    // Envelope Index path, which an mbox account must never touch.
    if mirror_scope(crate::account::active_kind(app)) == MirrorScope::NotMirroring {
        *reader = None;
        return;
    }
    let probe = access::probe();
    match mirror_tick(&probe) {
        MirrorTick::Mirror => {
            apply_access_probe(app, &probe);
            if let AccessProbe::Granted(path) = probe {
                read_tick(app, &path, reader);
            }
        }
        MirrorTick::Wait => {
            apply_access_probe(app, &probe);
            // The path may be rebuilt or replaced before access returns.
            *reader = None;
        }
    }
}

fn read_tick(app: &AppHandle, path: &Path, reader: &mut Option<Reader>) {
    let Some(fp_main) = envelope::file_fingerprint(path) else {
        return; // vanished between probe and now; next tick reclassifies
    };
    // Reopen on any main-file fingerprint change (rebuild, move, or
    // in-place checkpoint rewrite) — stat()-only, never opened
    // directly while a connection is alive. A rebuilt or moved file
    // additionally resets the store mirror before the resync below.
    let reopen = match reader {
        Some(r) => r.path != path || r.fp_main != fp_main,
        None => true,
    };
    let mirror_rebuild = rebuild_detected(reader.as_ref(), path, &fp_main);
    if reopen {
        match open_reader(path, fp_main) {
            Ok(fresh) => {
                *reader = Some(fresh);
                if mirror_rebuild {
                    if let Some(store) = app.try_state::<Store>() {
                        crate::store::sync::on_mail_rebuild(&store);
                    }
                }
            }
            Err(e) => {
                if !handle_read_error(app, &e) {
                    *reader = None;
                }
                return;
            }
        }
    }
    let Some(r) = reader.as_mut() else {
        return;
    };
    let data_version = match envelope::data_version(&r.conn) {
        Ok(dv) => dv,
        Err(e) => {
            if !handle_read_error(app, &ReadError::Sqlite(e)) {
                *reader = None;
            }
            return;
        }
    };
    let fp_wal = envelope::file_fingerprint(&wal_path(path));
    if !r.dirty && fp_wal == r.fp_wal && data_version == r.data_version {
        return;
    }
    match envelope::read_snapshot(&r.conn) {
        Ok(stats) => {
            r.fp_wal = fp_wal;
            r.data_version = data_version;
            r.dirty = false;
            apply_stats(app, stats);
            // The mail data just changed — mirror it. Self-heals a
            // closed store. The gate is re-checked after the read:
            // a clear that landed mid-tick must not write mirror rows
            // into the fresh store.
            if apple_mirror_allowed(app) {
                if let Some(store) = app.try_state::<Store>() {
                    match sync_tick(&store, path) {
                        SyncTick::Ran(stats) => {
                            let (phase, processed, total) = mirror_progress(&stats);
                            jobs::update(app, JobId::MirrorSync, phase, processed, total);
                        }
                        SyncTick::Failed => jobs::report_error(app, JobId::MirrorSync),
                        SyncTick::Skipped => {}
                    }
                }
            }
        }
        Err(e) => {
            if !handle_read_error(app, &ReadError::Sqlite(e)) {
                *reader = None;
            }
        }
    }
}

fn open_reader(path: &Path, fp_main: Fingerprint) -> Result<Reader, ReadError> {
    let conn = envelope::open_read_only(path).map_err(ReadError::Sqlite)?;
    envelope::schema_check(&conn).map_err(ReadError::Schema)?;
    let data_version = envelope::data_version(&conn).map_err(ReadError::Sqlite)?;
    Ok(Reader {
        path: path.to_path_buf(),
        conn,
        fp_main,
        fp_wal: None,
        data_version,
        dirty: true,
    })
}

/// Fold a read error into the phase state. Returns whether the caller
/// should keep the reader for the next tick.
fn handle_read_error(app: &AppHandle, e: &ReadError) -> bool {
    let ReadError::Sqlite(se) = e else {
        set_phase(
            app,
            IngestPhase::Error,
            &e.to_string(),
            &format!("poll error ({e}) — retrying"),
        );
        return false;
    };
    if is_busy(se) {
        return true; // transient writer contention; retry silently
    }
    if se.to_string().to_lowercase().contains("permission denied") {
        set_phase(
            app,
            IngestPhase::NeedsPermission,
            "",
            "permission lost — needs Full Disk Access",
        );
        return false;
    }
    set_phase(
        app,
        IngestPhase::Error,
        &se.to_string(),
        &format!("poll error ({se}) — retrying"),
    );
    false
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _,
        )
    )
}

/// Write a successful snapshot under the lock: stats always land (the
/// lastSync timestamp rides along) and the event fires; the sync log is
/// change-only on the counts.
fn apply_stats(app: &AppHandle, stats: IngestStats) {
    if let Some(s) = app.try_state::<IngestServer>() {
        let mut g = s.0.lock().unwrap();
        let counts_changed = counts_of(&g.stats) != counts_of(&stats);
        g.stats = stats;
        if counts_changed {
            eprintln!(
                "[anymatter:ingest] sync ({} msgs, {} mailboxes, {} convos)",
                stats.message_count, stats.mailbox_count, stats.conversation_count
            );
        }
        let _ = app.emit(INGEST_EVENT, status_of(&g));
    }
}

fn counts_of(s: &IngestStats) -> (u64, u64, u64, u64) {
    (
        s.message_count,
        s.mailbox_count,
        s.conversation_count,
        s.address_count,
    )
}

fn wal_path(db: &Path) -> PathBuf {
    let mut wal = db.as_os_str().to_os_string();
    wal.push("-wal");
    PathBuf::from(wal)
}

/// A rebuild replaces the file (dev/ino change) or moves it; an
/// in-place mtime/size change is a checkpoint, not a rebuild — the
/// mirror must survive those.
fn rebuild_detected(reader: Option<&Reader>, path: &Path, fp_main: &Fingerprint) -> bool {
    match reader {
        Some(r) => r.path != path || (r.fp_main.0, r.fp_main.1) != (fp_main.0, fp_main.1),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader_with(fp: Fingerprint) -> Reader {
        Reader {
            path: PathBuf::from("/tmp/mail/Envelope Index"),
            conn: Connection::open_in_memory().unwrap(),
            fp_main: fp,
            fp_wal: None,
            data_version: 0,
            dirty: true,
        }
    }

    #[test]
    fn rebuild_detected_only_on_identity_or_path_change() {
        let path = Path::new("/tmp/mail/Envelope Index");
        let fp = (1, 2, 3, 4);
        assert!(!rebuild_detected(None, path, &fp));
        let r = reader_with(fp);
        assert!(!rebuild_detected(Some(&r), path, &fp));
        // Checkpoint: same file rewritten, mtime/size moved.
        assert!(!rebuild_detected(Some(&r), path, &(1, 2, 90, 90)));
        // Rebuild: new inode, same device.
        assert!(rebuild_detected(Some(&r), path, &(1, 7, 3, 4)));
        // Replaced from another volume/device.
        assert!(rebuild_detected(Some(&r), path, &(9, 2, 3, 4)));
        // Moved.
        assert!(rebuild_detected(
            Some(&r),
            Path::new("/tmp/mail/Other"),
            &fp
        ));
    }

    fn granted() -> AccessProbe {
        AccessProbe::Granted(PathBuf::from("/tmp/mail/V10/MailData/Envelope Index"))
    }

    /// The source gate is decided without any disk access: only an
    /// apple source can mirror; mbox and missing sources are out of
    /// scope before the access probe would read the Envelope Index
    /// path.
    #[test]
    fn the_source_gate_runs_before_the_probe_and_gates_hard() {
        assert_eq!(
            mirror_scope(Some(SourceKind::Apple)),
            MirrorScope::AppleSource
        );
        assert_eq!(
            mirror_scope(Some(SourceKind::Mbox)),
            MirrorScope::NotMirroring
        );
        assert_eq!(mirror_scope(None), MirrorScope::NotMirroring);
    }

    /// On an apple source, granted access mirrors while every denied
    /// or missing-mail probe waits.
    #[test]
    fn mirror_tick_requires_granted_access() {
        assert_eq!(mirror_tick(&granted()), MirrorTick::Mirror);
        assert_eq!(mirror_tick(&AccessProbe::Denied), MirrorTick::Wait);
        assert_eq!(mirror_tick(&AccessProbe::MailAbsent), MirrorTick::Wait);
    }
}
