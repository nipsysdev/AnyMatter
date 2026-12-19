use super::registry::SourceKind;

/// The conditional startup actions for one launch, decided from the
/// active source as the registry reads it once the store is open (the
/// upgrade backfill included) and whether the Apple Mail consent flag
/// exists. The store open and the upgrade backfill are the executor's
/// unconditional prefix — a database on disk must be open before
/// anything reads it — so they are not plan actions. A fresh install
/// (no database file) has no active source and yields nothing: the
/// first-run dialog blocks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StartupAction {
    SpawnKbLoops,
    /// Re-create the consent flag for an active apple row that lost
    /// it (crash between the row insert and the flag write, or a
    /// hand-deleted flag): the row is the user's recorded choice.
    RestoreConsent,
    RunAppleAutostart,
}

pub(crate) fn startup_plan(active: Option<SourceKind>, consent_flag: bool) -> Vec<StartupAction> {
    match active {
        Some(SourceKind::Mbox) => vec![StartupAction::SpawnKbLoops],
        Some(SourceKind::Apple) if consent_flag => vec![StartupAction::RunAppleAutostart],
        Some(SourceKind::Apple) => {
            vec![
                StartupAction::RestoreConsent,
                StartupAction::RunAppleAutostart,
            ]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::backfill::backfill_source;
    use crate::account::registry::{active_source, insert_active};
    use crate::account::test_support::{insert_mailbox, open_store};
    use crate::store::testutil::scratch;
    use crate::store::Store;

    #[test]
    fn startup_plan_spawns_kb_loops_for_mbox() {
        assert_eq!(
            startup_plan(Some(SourceKind::Mbox), false),
            vec![StartupAction::SpawnKbLoops]
        );
        // A stale consent flag never routes an mbox account into the
        // Apple Mail autostart.
        assert_eq!(
            startup_plan(Some(SourceKind::Mbox), true),
            vec![StartupAction::SpawnKbLoops]
        );
    }

    #[test]
    fn startup_plan_runs_the_apple_autostart_only_with_consent() {
        assert_eq!(
            startup_plan(Some(SourceKind::Apple), true),
            vec![StartupAction::RunAppleAutostart]
        );
    }

    /// An active apple row IS the recorded choice: the crash window
    /// between the registry insert and the consent-flag write (or a
    /// hand-deleted flag) must not leave the app looking alive while
    /// it never mirrors or indexes — the plan restores consent first,
    /// then runs the Apple Mail autostart on the restored flag.
    #[test]
    fn apple_row_without_flag_restores_consent_and_autostarts() {
        assert_eq!(
            startup_plan(Some(SourceKind::Apple), false),
            vec![
                StartupAction::RestoreConsent,
                StartupAction::RunAppleAutostart
            ]
        );
    }

    #[test]
    fn startup_plan_without_an_active_source_is_empty() {
        // Covers the fresh install: no database file reads as no
        // active source, so nothing runs and the first-run dialog
        // blocks.
        assert_eq!(startup_plan(None, false), Vec::new());
        assert_eq!(startup_plan(None, true), Vec::new());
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
