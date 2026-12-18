//! The account flow behind the add-account dialog: exactly ONE active
//! source — Apple Mail or one .mbox file — blocks the app until it
//! exists, and replacing it goes through the full store reset. The
//! registry lives in the store database, so a reset clears it with
//! everything else. The loops it gates are process-lifetime and check
//! the registry every tick: Apple mirror work (poll, body backfill)
//! runs only for an apple source; the knowledge-base sweeps run for
//! any source, so an mbox account is indexed without Apple Mail
//! consent.
//!
//! PRIVACY: the progress event carries phases, counts, and static
//! error strings only — never message content, never file paths.

use std::path::Path;

use rusqlite::params;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::ingest::{IngestPhase, IngestServer};
use crate::jobs::{JobId, JobProgress, JobsServer};
use crate::store::Store;

const ACCOUNT_EVENT: &str = "account://progress";

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Apple,
    Mbox,
}

impl SourceKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Apple => "apple",
            Self::Mbox => "mbox",
        }
    }

    fn from_db(value: &str) -> Option<Self> {
        match value {
            "apple" => Some(Self::Apple),
            "mbox" => Some(Self::Mbox),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ActiveSource {
    pub kind: SourceKind,
    pub label: String,
}

/// Import progress for the dialog. `importing` fires during the write
/// (throttled), the terminal variants once, and `error` carries a
/// static user-facing string plus the stable code the frontend keys
/// its copy on.
#[derive(Clone, Serialize)]
#[serde(
    tag = "phase",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AccountProgress {
    Importing {
        done: u64,
        total: u64,
    },
    ImportDone {
        messages: u64,
        conversations: u64,
        bodies_ready: u64,
        bodies_unavailable: u64,
    },
    Error {
        message: &'static str,
        code: &'static str,
    },
}

/// Stable error codes for command rejections; the frontend matches
/// the string to branch its flow (e.g. wipe before re-choosing).
pub(crate) const ERR_SOURCE_EXISTS: &str = "source_exists";

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSource {
    pub kind: SourceKind,
    pub label: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessStatus {
    pub access: &'static str,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub source: Option<AccountSource>,
    pub message_count: i64,
    pub access: &'static str,
    pub mirror_phase: IngestPhase,
    pub extraction: Option<JobProgress>,
    pub embedding: Option<JobProgress>,
}

// ---- Registry ----

fn active_source(store: &Store) -> Option<ActiveSource> {
    use rusqlite::OptionalExtension;
    store
        .with_conn(|conn| {
            conn.query_row(
                "SELECT kind, label FROM sources WHERE active = 1 LIMIT 1",
                [],
                |row| {
                    Ok(ActiveSource {
                        kind: SourceKind::from_db(&row.get::<_, String>(0)?)
                            .expect("sources.kind is CHECK-constrained"),
                        label: row.get(1)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
        })
        .flatten()
}

fn insert_active(store: &Store, kind: SourceKind, label: &str) -> Result<(), String> {
    let now = crate::store::now_unix_ms();
    let written = store
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES (?1, ?2, 1, ?3)",
                params![kind.as_str(), label, now as i64],
            )
        })
        .ok_or_else(|| "store not open".to_string())?
        .map(|_| ());
    written.map_err(|e| format!("source insert failed: {e}"))
}

/// Remove the registry row a failed import left behind. The guard
/// guarantees the command created it (no same-label retry row is ever
/// deleted here).
fn delete_active_mbox(store: &Store) {
    let _ = store.with_conn(|conn| {
        conn.execute("DELETE FROM sources WHERE active = 1 AND kind = 'mbox'", [])
    });
}

fn set_message_count(store: &Store) -> i64 {
    store
        .with_conn(|conn| conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)))
        .and_then(|count| count.ok())
        .unwrap_or(0)
}

// ---- Upgrade backfill ----

/// (origin, url) for every mailbox row, lowest mail_rowid first.
fn mailbox_origin_urls(store: &Store) -> Vec<(String, String)> {
    store
        .with_conn(|conn| -> rusqlite::Result<Vec<(String, String)>> {
            let mut statement =
                conn.prepare("SELECT origin, url FROM mailboxes ORDER BY mail_rowid")?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .and_then(|rows| rows.ok())
        .unwrap_or_default()
}

/// The pure backfill decision: what an install whose registry is empty
/// but whose data predates it should be registered as. Fresh state
/// (no mailboxes at all) stays unregistered so the dialog blocks as
/// designed; apple rows or the consent flag mean Apple Mail (import
/// rows beside them are kept as residue); import-only rows mean one
/// mbox source labelled with the stem of the first import url.
#[derive(Clone, PartialEq, Eq, Debug)]
struct BackfillDecision {
    source: ActiveSource,
    residue_kept: bool,
}

fn backfill_choice(rows: &[(String, String)], consent: bool) -> Option<BackfillDecision> {
    let has_apple = rows.iter().any(|(origin, _)| origin == "apple");
    let has_import = rows.iter().any(|(origin, _)| origin == "import");
    if !has_apple && !has_import && !consent {
        return None;
    }
    if has_apple || consent {
        return Some(BackfillDecision {
            source: ActiveSource {
                kind: SourceKind::Apple,
                label: "Apple Mail".to_string(),
            },
            residue_kept: has_import,
        });
    }
    let label = rows
        .iter()
        .find(|(origin, _)| origin == "import")
        .map(|(_, url)| url.strip_prefix("mbox-import://").unwrap_or(url))
        .unwrap_or("mbox")
        .to_string();
    Some(BackfillDecision {
        source: ActiveSource {
            kind: SourceKind::Mbox,
            label,
        },
        residue_kept: false,
    })
}

/// Startup repair for installs whose data predates the source
/// registry: with no active source row but mailbox rows on disk,
/// register the source the data belongs to instead of blocking the
/// dialog behind a wipe. Idempotent — the active-source check short-
/// circuits and the partial unique index backstops the insert.
pub(crate) fn backfill_source(store: &Store, data_dir: &Path) {
    if active_source(store).is_some() {
        return;
    }
    let rows = mailbox_origin_urls(store);
    let consent = data_dir.join("ingest.enabled").exists();
    let Some(decision) = backfill_choice(&rows, consent) else {
        return;
    };
    match insert_active(store, decision.source.kind, &decision.source.label) {
        Ok(()) => {
            eprintln!(
                "[anymatter:account] upgrade backfill: active {} source '{}' registered from existing data",
                decision.source.kind.as_str(),
                decision.source.label
            );
            if decision.residue_kept {
                eprintln!(
                    "[anymatter:account] upgrade backfill: pre-registry import mailboxes kept as residue"
                );
            }
        }
        Err(error) => eprintln!("[anymatter:account] upgrade backfill failed: {error}"),
    }
}

// ---- Startup ----

/// The ordered startup actions for one launch, decided from facts read
/// around the store lifecycle: whether the database file exists on
/// disk, the active source as the registry reads it once the store is
/// open (the upgrade backfill included), and whether the Apple Mail
/// consent flag exists. An install without a database file is fresh
/// state: nothing runs and the first-run dialog blocks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StartupAction {
    OpenStore,
    BackfillSource,
    SpawnKbLoops,
    RunAppleAutostart,
}

pub(crate) fn startup_plan(
    db_exists: bool,
    active: Option<SourceKind>,
    consent_flag: bool,
) -> Vec<StartupAction> {
    if !db_exists {
        return Vec::new();
    }
    let mut plan = vec![StartupAction::OpenStore, StartupAction::BackfillSource];
    match active {
        Some(SourceKind::Mbox) => plan.push(StartupAction::SpawnKbLoops),
        Some(SourceKind::Apple) if consent_flag => plan.push(StartupAction::RunAppleAutostart),
        _ => {}
    }
    plan
}

// ---- Gating (called from the ingest loops every tick) ----

pub(crate) fn active_kind(app: &AppHandle) -> Option<SourceKind> {
    let store = app.try_state::<Store>()?;
    active_source(&store).map(|s| s.kind)
}

/// The Apple mirror pair (poll, body backfill) works only for apple.
pub(crate) fn apple_mirror_allowed(app: &AppHandle) -> bool {
    active_kind(app) == Some(SourceKind::Apple)
}

/// The knowledge-base sweeps work for any source.
pub(crate) fn source_active(app: &AppHandle) -> bool {
    active_kind(app).is_some()
}

// ---- Guards ----

/// The choose/import guard: only valid with no active source, or as a
/// retry against the same source (apple retry ignores the label; mbox
/// retry must name the same file stem). Anything else answers
/// `source_exists` so the dialog wipes first.
fn source_guard(
    active: Option<&ActiveSource>,
    wanted: SourceKind,
    label: &str,
) -> Result<(), &'static str> {
    match active {
        None => Ok(()),
        Some(current) => {
            let same =
                current.kind == wanted && (wanted == SourceKind::Apple || current.label == label);
            if same {
                Ok(())
            } else {
                Err(ERR_SOURCE_EXISTS)
            }
        }
    }
}

/// Emission throttle for the importing event: the pre-count, the
/// first message, the last, and every 25th — a 10k-message import
/// must not flood the event bus.
fn progress_emit_due(done: u64, total: u64) -> bool {
    done <= 1 || done == total || done % 25 == 0
}

fn access_label(probe: &crate::ingest::access::AccessProbe) -> &'static str {
    match probe {
        crate::ingest::access::AccessProbe::Granted(_) => "granted",
        crate::ingest::access::AccessProbe::Denied => "denied",
        crate::ingest::access::AccessProbe::MailAbsent => "mail_absent",
    }
}

fn job_slot(app: &AppHandle, id: JobId) -> Option<JobProgress> {
    app.try_state::<JobsServer>().map(|server| server.slot(id))
}

fn account_status_snapshot(app: &AppHandle) -> AccountStatus {
    let store = app.try_state::<Store>();
    if let Some(store) = store.as_ref() {
        store.reopen_if_closed_on_disk(crate::store::now_unix_ms());
    }
    let source = store.as_ref().and_then(|store| active_source(store));
    let probe = crate::ingest::access::probe();
    let message_count = store
        .as_ref()
        .map(|store| set_message_count(store))
        .unwrap_or(0);
    let mirror_phase = app
        .try_state::<IngestServer>()
        .map(|server| server.phase())
        .unwrap_or(IngestPhase::Off);
    AccountStatus {
        source: source.map(|s| AccountSource {
            kind: s.kind,
            label: s.label,
        }),
        message_count,
        access: access_label(&probe),
        mirror_phase,
        extraction: job_slot(app, JobId::ExtractionBackfill),
        embedding: job_slot(app, JobId::EmbeddingBackfill),
    }
}

fn access_status() -> AccessStatus {
    AccessStatus {
        access: access_label(&crate::ingest::access::probe()),
    }
}

// ---- Tauri commands ----

#[tauri::command]
pub async fn account_status(app: AppHandle) -> Result<AccountStatus, String> {
    Ok(account_status_snapshot(&app))
}

#[tauri::command]
pub async fn account_check_access() -> Result<AccessStatus, String> {
    Ok(access_status())
}

#[tauri::command]
pub async fn account_choose_apple_mail(app: AppHandle) -> Result<AccountStatus, String> {
    let store = app
        .try_state::<Store>()
        .ok_or_else(|| "store not managed".to_string())?;
    let label = "Apple Mail";
    source_guard(active_source(&store).as_ref(), SourceKind::Apple, label)
        .map_err(|code| code.to_string())?;
    store.ensure_open(crate::store::now_unix_ms())?;
    if active_source(&store).is_none() {
        insert_active(&store, SourceKind::Apple, label)?;
    }
    crate::ingest::start_with_consent(&app);
    eprintln!("[anymatter:account] source active (kind=apple)");
    Ok(account_status_snapshot(&app))
}

#[tauri::command]
pub async fn account_import_mbox(app: AppHandle, path: String) -> Result<AccountStatus, String> {
    let mbox_path = Path::new(&path);
    let stem = mbox_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .ok_or_else(|| "not a file path".to_string())?;
    let store = app
        .try_state::<Store>()
        .ok_or_else(|| "store not managed".to_string())?;
    source_guard(active_source(&store).as_ref(), SourceKind::Mbox, &stem)
        .map_err(|code| code.to_string())?;
    store.ensure_open(crate::store::now_unix_ms())?;
    let registered = active_source(&store).is_none();
    if registered {
        insert_active(&store, SourceKind::Mbox, &stem)?;
    }

    let import_app = app.clone();
    let import_path = mbox_path.to_path_buf();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let store = import_app.state::<Store>();
        crate::import::import_mbox_with_progress(
            &store,
            &import_path,
            crate::import::MailboxKind::Archive,
            &mut |done, total| {
                if progress_emit_due(done, total) {
                    let _ =
                        import_app.emit(ACCOUNT_EVENT, AccountProgress::Importing { done, total });
                }
            },
        )
    })
    .await
    .map_err(|e| format!("import task failed: {e}"))?;

    match result {
        Ok(report) => {
            crate::ingest::spawn_kb_loops(app.clone());
            let _ = app.emit(
                ACCOUNT_EVENT,
                AccountProgress::ImportDone {
                    messages: report.messages,
                    conversations: report.conversations,
                    bodies_ready: report.bodies_ready,
                    bodies_unavailable: report.bodies_unavailable,
                },
            );
            eprintln!("[anymatter:account] source active (kind=mbox)");
            Ok(account_status_snapshot(&app))
        }
        Err(error) => {
            if registered {
                delete_active_mbox(&store);
            }
            let (message, code) = import_error_copy(&error);
            let _ = app.emit(ACCOUNT_EVENT, AccountProgress::Error { message, code });
            Err(code.to_string())
        }
    }
}

/// ImportError → (user-facing copy, stable code). Static strings only.
fn import_error_copy(error: &crate::import::ImportError) -> (&'static str, &'static str) {
    match error {
        crate::import::ImportError::Read => ("the .mbox file could not be read", "import_read"),
        crate::import::ImportError::TooLarge => {
            ("this .mbox file is too large to import", "import_too_large")
        }
        crate::import::ImportError::LeadingGarbage => (
            "this file does not look like an .mbox export",
            "import_leading_garbage",
        ),
        crate::import::ImportError::NoMessages => {
            ("this .mbox file contains no messages", "import_no_messages")
        }
        crate::import::ImportError::StoreInactive => (
            "the local store is not available — try again",
            "import_store_inactive",
        ),
        crate::import::ImportError::Store => {
            ("the import failed while saving — try again", "import_store")
        }
    }
}

/// Replace-by-wipe support: stop everything, run the full reset (the
/// registry lives in the db, so it clears with the rest), delete the
/// consent flag, leave no active source. The loops keep running and
/// skip their ticks while no source is active.
#[tauri::command]
pub async fn account_clear(
    app: AppHandle,
    window: tauri::WebviewWindow,
) -> Result<AccountStatus, String> {
    if !crate::store::reset_allowed_from(window.label()) {
        return Err("account clear is not allowed from this window".to_string());
    }
    crate::ingest::forget_consent(&app);
    let store = app
        .try_state::<Store>()
        .ok_or_else(|| "store not managed".to_string())?;
    store.reset(crate::store::now_unix_ms())?;
    crate::jobs::reset(&app);
    eprintln!("[anymatter:account] source cleared");
    Ok(account_status_snapshot(&app))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::import::testdata::two_message_mbox;
    use crate::store::testutil::scratch;

    fn open_store(tag: &str) -> (Store, PathBuf) {
        let dir = scratch(tag);
        let store = Store::new(dir.join("anymatter.db"));
        store.ensure_open(1_000).unwrap();
        (store, dir)
    }

    #[test]
    fn fresh_db_has_no_active_source() {
        let (store, dir) = open_store("registry-empty");
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn insert_then_read_round_trips_the_source() {
        let (store, dir) = open_store("registry-roundtrip");
        insert_active(&store, SourceKind::Mbox, "Archive 2024").unwrap();
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Archive 2024");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn second_active_row_is_rejected_by_code_and_by_index() {
        let (store, dir) = open_store("registry-one-active");
        insert_active(&store, SourceKind::Apple, "Apple Mail").unwrap();
        assert!(insert_active(&store, SourceKind::Mbox, "Archive").is_err());
        // The partial unique index backstops a bypass of the check.
        let duplicate = store.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sources (kind, label, active, created_at_unix_ms)
                 VALUES ('mbox', 'Archive', 1, 1)",
                [],
            )
        });
        assert!(duplicate.unwrap().is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reset_wipes_the_registry() {
        let (store, dir) = open_store("registry-reset");
        insert_active(&store, SourceKind::Apple, "Apple Mail").unwrap();
        store.reset(2_000).unwrap();
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn guard_admits_fresh_and_same_source_only() {
        let apple = ActiveSource {
            kind: SourceKind::Apple,
            label: "Apple Mail".to_string(),
        };
        let mbox = ActiveSource {
            kind: SourceKind::Mbox,
            label: "Archive".to_string(),
        };
        assert_eq!(source_guard(None, SourceKind::Apple, "Apple Mail"), Ok(()));
        assert_eq!(source_guard(None, SourceKind::Mbox, "Archive"), Ok(()));
        // Retry cases.
        assert_eq!(
            source_guard(Some(&apple), SourceKind::Apple, "Apple Mail"),
            Ok(())
        );
        assert_eq!(
            source_guard(Some(&mbox), SourceKind::Mbox, "Archive"),
            Ok(())
        );
        // Any cross-state must wipe first.
        assert_eq!(
            source_guard(Some(&mbox), SourceKind::Apple, "Apple Mail"),
            Err(ERR_SOURCE_EXISTS)
        );
        assert_eq!(
            source_guard(Some(&apple), SourceKind::Mbox, "Archive"),
            Err(ERR_SOURCE_EXISTS)
        );
        assert_eq!(
            source_guard(Some(&mbox), SourceKind::Mbox, "Other"),
            Err(ERR_SOURCE_EXISTS)
        );
    }

    #[test]
    fn import_progress_emits_first_last_and_every_25th() {
        assert!(progress_emit_due(0, 100));
        assert!(progress_emit_due(1, 100));
        assert!(progress_emit_due(25, 100));
        assert!(progress_emit_due(50, 100));
        assert!(progress_emit_due(100, 100));
        assert!(!progress_emit_due(24, 100));
        assert!(!progress_emit_due(26, 100));
        assert!(!progress_emit_due(99, 100));
    }

    #[test]
    fn import_error_copy_is_static_and_per_mode() {
        let cases = [
            crate::import::ImportError::Read,
            crate::import::ImportError::TooLarge,
            crate::import::ImportError::LeadingGarbage,
            crate::import::ImportError::NoMessages,
            crate::import::ImportError::StoreInactive,
            crate::import::ImportError::Store,
        ];
        let mut codes = cases
            .iter()
            .map(|error| import_error_copy(error).1)
            .collect::<Vec<_>>();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), cases.len(), "one code per failure mode");
    }

    #[test]
    fn import_reports_live_progress_counts() {
        let (store, dir) = open_store("import-progress");
        let mbox = dir.join("Fixture Export.mbox");
        std::fs::write(&mbox, two_message_mbox()).unwrap();
        let mut calls: Vec<(u64, u64)> = Vec::new();
        let report = crate::import::import_mbox_with_progress(
            &store,
            &mbox,
            crate::import::MailboxKind::Archive,
            &mut |done, total| calls.push((done, total)),
        )
        .unwrap();
        assert_eq!(report.messages, 2);
        assert_eq!(
            calls.first(),
            Some(&(0, 2)),
            "pre-count fires before writing"
        );
        assert_eq!(calls.last(), Some(&(2, 2)), "final call reports the total");
        assert_eq!(calls.iter().map(|(done, _)| *done).max(), Some(2));
        let done_sequence: Vec<u64> = calls.iter().map(|(done, _)| *done).collect();
        assert_eq!(
            done_sequence,
            vec![0, 1, 2],
            "done advances one per message"
        );
        assert_eq!(set_message_count(&store), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleting_a_failed_import_leaves_no_source() {
        let (store, dir) = open_store("import-rollback");
        insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        delete_active_mbox(&store);
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- Upgrade backfill ----

    fn insert_mailbox(store: &Store, mail_rowid: i64, url: &str, origin: &str) {
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind, change_identifier, origin)
                     VALUES (?1, ?2, '', ?3, 'inbox', NULL, ?4)",
                    params![mail_rowid, url, url, origin],
                )
            })
            .unwrap()
            .unwrap();
    }

    fn write_consent_flag(dir: &Path) {
        std::fs::write(dir.join("ingest.enabled"), b"").unwrap();
    }

    #[test]
    fn fresh_store_stays_unregistered() {
        let (store, dir) = open_store("backfill-fresh");
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apple_rows_register_apple_mail() {
        let (store, dir) = open_store("backfill-apple");
        insert_mailbox(&store, 1, "file:///Mail/Inbox.mbox", "apple");
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Apple);
        assert_eq!(active.label, "Apple Mail");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn consent_flag_alone_registers_apple_mail() {
        let (store, dir) = open_store("backfill-consent");
        write_consent_flag(&dir);
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Apple);
        assert_eq!(active.label, "Apple Mail");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_rows_register_mbox_with_the_url_stem() {
        let (store, dir) = open_store("backfill-import");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Fixture Export");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mixed_data_goes_apple_and_keeps_the_import_residue() {
        let (store, dir) = open_store("backfill-mixed");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        insert_mailbox(&store, 2, "file:///Mail/Inbox.mbox", "apple");
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Apple);
        assert_eq!(active.label, "Apple Mail");
        assert_eq!(
            backfill_choice(&mailbox_origin_urls(&store), false).unwrap(),
            BackfillDecision {
                source: active,
                residue_kept: true,
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_only_data_with_consent_still_reads_apple() {
        let (store, dir) = open_store("backfill-consent-import");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        write_consent_flag(&dir);
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store).unwrap().kind, SourceKind::Apple);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backfill_is_idempotent_and_never_overrides_a_live_registry() {
        let (store, dir) = open_store("backfill-idempotent");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        backfill_source(&store, &dir);
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store).unwrap().label, "Fixture Export");
        // A registry the user (or an earlier run) already chose wins.
        store.reset(2_000).unwrap();
        insert_mailbox(&store, 2, "file:///Mail/Inbox.mbox", "apple");
        insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store).unwrap().label, "Fixture Export");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- Startup order ----

    #[test]
    fn startup_plan_without_a_db_file_is_empty() {
        assert_eq!(startup_plan(false, None, false), Vec::new());
        assert_eq!(startup_plan(false, None, true), Vec::new());
    }

    #[test]
    fn startup_plan_opens_backfills_and_spawns_kb_loops_for_mbox() {
        let expected = vec![
            StartupAction::OpenStore,
            StartupAction::BackfillSource,
            StartupAction::SpawnKbLoops,
        ];
        assert_eq!(startup_plan(true, Some(SourceKind::Mbox), false), expected);
        // A stale consent flag never routes an mbox account into the
        // Apple Mail autostart.
        assert_eq!(startup_plan(true, Some(SourceKind::Mbox), true), expected);
    }

    #[test]
    fn startup_plan_runs_the_apple_autostart_only_with_consent() {
        assert_eq!(
            startup_plan(true, Some(SourceKind::Apple), true),
            vec![
                StartupAction::OpenStore,
                StartupAction::BackfillSource,
                StartupAction::RunAppleAutostart,
            ]
        );
        assert_eq!(
            startup_plan(true, Some(SourceKind::Apple), false),
            vec![StartupAction::OpenStore, StartupAction::BackfillSource]
        );
    }

    #[test]
    fn startup_plan_for_a_db_without_rows_opens_only() {
        assert_eq!(
            startup_plan(true, None, false),
            vec![StartupAction::OpenStore, StartupAction::BackfillSource]
        );
    }

    #[test]
    fn backfill_reads_rows_only_after_the_store_is_opened() {
        let dir = scratch("startup-closed-store");
        let db_path = dir.join("anymatter.db");
        {
            let seeded = Store::new(db_path.clone());
            seeded.ensure_open(1_000).unwrap();
            insert_mailbox(&seeded, 1, "file:///Mail/Inbox.mbox", "apple");
        }
        let store = Store::new(db_path);
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store), None, "closed store reads as empty");
        store.ensure_open(2_000).unwrap();
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store).unwrap().kind, SourceKind::Apple);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn relaunch_with_an_active_mbox_source_reads_it_back() {
        let dir = scratch("startup-mbox-relaunch");
        let db_path = dir.join("anymatter.db");
        {
            let first_run = Store::new(db_path.clone());
            first_run.ensure_open(1_000).unwrap();
            insert_active(&first_run, SourceKind::Mbox, "corpus").unwrap();
        }
        // The launch order: open the existing database, run the upgrade
        // backfill, then read the registry.
        let store = Store::new(db_path);
        assert_eq!(active_source(&store), None, "closed store reads as empty");
        store.ensure_open(2_000).unwrap();
        backfill_source(&store, &dir);
        let active = active_source(&store).expect("mbox account survives a relaunch");
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "corpus");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
