use tauri::{AppHandle, Manager};

use super::registry::{active_source, SourceKind};
use crate::store::Store;

pub(crate) fn active_kind<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<SourceKind> {
    let store = app.try_state::<Store>()?;
    active_source(&store).map(|active| active.kind)
}

/// Whether Apple Mail may be read: an active apple source AND the
/// consent flag on disk. A missing flag blocks every mirror read —
/// nothing re-creates it, the user grants again through the consent
/// ask.
pub(crate) fn apple_mirror_allowed<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    active_kind(app) == Some(SourceKind::Apple) && crate::ingest::consent_flag_present(app)
}

pub(crate) fn source_active<R: tauri::Runtime>(app: &AppHandle<R>) -> bool {
    active_kind(app).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::registry::insert_active;
    use crate::account::test_support::open_store;
    use crate::ingest::IngestServer;

    /// Reading Apple Mail is blocked without the consent flag: the
    /// mirror gate requires an active apple source AND the flag on
    /// disk. The gate itself never writes the flag — the user grants
    /// again through the consent ask.
    #[test]
    fn apple_mirror_requires_the_consent_flag_on_disk() {
        let app = tauri::test::mock_app();
        let (store, dir) = open_store("mirror-gate-consent");
        insert_active(&store, SourceKind::Apple, "Apple Mail").unwrap();
        app.manage(store);
        app.manage(IngestServer::new(crate::ingest::consent_flag_path(&dir)));
        assert!(
            !apple_mirror_allowed(app.handle()),
            "an active apple account without the flag must not read"
        );
        crate::account::test_support::write_consent_flag(&dir);
        assert!(apple_mirror_allowed(app.handle()));
        assert!(
            !crate::ingest::consent_flag_path(&dir)
                .extension()
                .is_none_or(|ext| ext != "enabled"),
            "the gate wrote nothing itself"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The consent gate never widens the source gate: an mbox account
    /// stays out of the Apple mirror even with a stale flag on disk.
    #[test]
    fn an_mbox_account_with_a_flag_still_cannot_mirror() {
        let app = tauri::test::mock_app();
        let (store, dir) = open_store("mirror-gate-mbox");
        insert_active(&store, SourceKind::Mbox, "Archive.mbox").unwrap();
        app.manage(store);
        app.manage(IngestServer::new(crate::ingest::consent_flag_path(&dir)));
        crate::account::test_support::write_consent_flag(&dir);
        assert!(!apple_mirror_allowed(app.handle()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No active source and no IngestServer state reads as blocked,
    /// never as allowed.
    #[test]
    fn the_mirror_gate_defaults_to_blocked() {
        let app = tauri::test::mock_app();
        assert!(!apple_mirror_allowed(app.handle()));
    }
}
