use std::path::Path;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use super::errors::{import_error_copy, ERR_SOURCE_EXISTS};
use super::progress::{progress_emit_due, AccountProgress, ACCOUNT_EVENT};
use super::registry::{
    active_source, delete_active_mbox, insert_active, message_count, AccountSource, ActiveSource,
    SourceKind,
};
use crate::ingest::{IngestPhase, IngestServer};
use crate::jobs::{JobId, JobProgress, JobsServer};
use crate::store::Store;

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
        .map(|store| message_count(store))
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
    use super::*;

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
}
