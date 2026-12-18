use super::registry::SourceKind;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::backfill::backfill_source;
    use crate::account::registry::{active_source, insert_active};
    use crate::account::test_support::{insert_mailbox, open_store};
    use crate::store::testutil::scratch;
    use crate::store::Store;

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
