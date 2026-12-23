use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::account::errors::{ERR_SOURCE_EXISTS, ERR_STORE_UNAVAILABLE};
use crate::account::registry::{active_source, message_count, AccountSource, ActiveSource};
use crate::store::Store;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountStatus {
    pub source: Option<AccountSource>,
    pub message_count: i64,
}

/// The one-account guard: importing is only valid with no active
/// source. Any active source answers `source_exists` — a same-stem
/// retry could otherwise import a different file's contents under the
/// same name. A failed import is not a retry: its rollback removed the
/// row, so the guard passes again. A successful re-import of the same
/// file is a swap by the one-account rule and goes through the wipe.
pub(super) fn source_guard(active: Option<&ActiveSource>) -> Result<(), &'static str> {
    match active {
        None => Ok(()),
        Some(_) => Err(ERR_SOURCE_EXISTS),
    }
}

pub(super) fn account_status_snapshot(app: &AppHandle) -> AccountStatus {
    let store = app.try_state::<Store>();
    if let Some(store) = store.as_ref() {
        if store.reopen_if_closed_on_disk(crate::store::now_unix_ms()) {
            // A failed startup open reads as "no source" and the
            // launch plan spawns nothing; once a later read path
            // reopens the store successfully, the source-dependent
            // actions run here. The spawn-once loop guards make the
            // repeat call safe.
            super::super::startup::run_startup_plan(app);
        }
    }
    let source = store.as_ref().and_then(|store| active_source(store));
    let message_count = store
        .as_ref()
        .map(|store| message_count(store))
        .unwrap_or(0);
    AccountStatus {
        source: source.map(|active| AccountSource {
            kind: active.kind,
            label: active.label,
            address: active.address,
        }),
        message_count,
    }
}

fn ensure_open_or_log(store: &Store) -> Result<(), &'static str> {
    store.ensure_open(crate::store::now_unix_ms()).map_err(|_| {
        eprintln!("[anymatter:account] store open failed");
        ERR_STORE_UNAVAILABLE
    })
}

/// The shared command prologue, one deliberate order: state first,
/// then the one-account guard against the registry as it reads, the
/// disk open last — a rejected command never touches the store files.
pub(super) fn open_guarded_store(app: &AppHandle) -> Result<tauri::State<'_, Store>, String> {
    let store = app
        .try_state::<Store>()
        .ok_or(ERR_STORE_UNAVAILABLE)
        .map_err(|code| code.to_string())?;
    source_guard(active_source(&store).as_ref()).map_err(|code| code.to_string())?;
    ensure_open_or_log(&store).map_err(|code| code.to_string())?;
    Ok(store)
}

#[tauri::command]
pub async fn account_status(app: AppHandle) -> Result<AccountStatus, String> {
    tauri::async_runtime::spawn_blocking(move || account_status_snapshot(&app))
        .await
        .map_err(|error| {
            eprintln!("[anymatter:account] status task failed: {error}");
            ERR_STORE_UNAVAILABLE.to_string()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::registry::SourceKind;

    #[test]
    fn guard_admits_fresh_only() {
        let mbox = ActiveSource {
            kind: SourceKind::Mbox,
            label: "Archive".to_string(),
            address: None,
        };
        assert_eq!(source_guard(None), Ok(()));
        // Any active source blocks: a same-stem retry could import a
        // different file's contents under the same label.
        assert_eq!(source_guard(Some(&mbox)), Err(ERR_SOURCE_EXISTS));
    }
}
