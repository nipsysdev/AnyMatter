use tauri::{AppHandle, Manager};

use super::registry::{active_source, SourceKind};
use crate::store::Store;

pub(crate) fn active_kind(app: &AppHandle) -> Option<SourceKind> {
    let store = app.try_state::<Store>()?;
    active_source(&store).map(|active| active.kind)
}

/// The Apple mirror pair (poll, body backfill) works only for apple.
pub(crate) fn apple_mirror_allowed(app: &AppHandle) -> bool {
    active_kind(app) == Some(SourceKind::Apple)
}

/// The knowledge-base sweeps work for any source.
pub(crate) fn source_active(app: &AppHandle) -> bool {
    active_kind(app).is_some()
}
