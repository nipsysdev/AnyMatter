use tauri::{AppHandle, Manager};

use super::registry::{active_source, SourceKind};
use crate::store::Store;

pub(crate) fn active_kind<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<SourceKind> {
    let store = app.try_state::<Store>()?;
    active_source(&store).map(|active| active.kind)
}

pub(crate) fn source_active<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    active_kind(app).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::registry::insert_active;
    use crate::account::test_support::open_store;

    /// The loop gate reads the registry only: any active source lets
    /// the kb sweeps tick, regardless of its kind.
    #[test]
    fn source_active_reads_the_registry() {
        let app = tauri::test::mock_app();
        assert!(!source_active(app.handle()));

        let (store, dir) = open_store("gate-active-source");
        insert_active(&store, SourceKind::Mbox, "Archive.mbox").unwrap();
        app.manage(store);
        assert!(source_active(app.handle()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No store state reads as inactive, never as active.
    #[test]
    fn the_gate_defaults_to_inactive() {
        let app = tauri::test::mock_app();
        assert!(!source_active(app.handle()));
    }
}
