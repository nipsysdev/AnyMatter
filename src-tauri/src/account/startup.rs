use super::gating::active_kind;
use super::registry::SourceKind;

/// The conditional startup actions for one launch, decided from the
/// active source as the registry reads it once the store is open (the
/// upgrade backfill included) and whether the Apple Mail consent flag
/// exists. The store open and the upgrade backfill are the executor's
/// unconditional prefix — a database on disk must be open before
/// anything reads it — so they are not plan fields. A fresh install
/// (no database file) has no active source and yields the default
/// (all false): the first-run dialog blocks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct StartupPlan {
    /// Surface that consent is required: an active apple row whose
    /// consent flag is gone. Consent is a user decision, so nothing
    /// re-creates the flag — reading stays blocked until the user
    /// grants it again through the app's own consent ask.
    pub(crate) surface_consent_required: bool,
    /// Run the Apple Mail autostart, only on a consent flag that
    /// exists on disk.
    pub(crate) run_apple_autostart: bool,
    pub(crate) spawn_kb_loops: bool,
}

pub(crate) fn startup_plan(active: Option<SourceKind>, consent_flag: bool) -> StartupPlan {
    match active {
        Some(SourceKind::Mbox) => StartupPlan {
            spawn_kb_loops: true,
            ..StartupPlan::default()
        },
        Some(SourceKind::Apple) if consent_flag => StartupPlan {
            run_apple_autostart: true,
            ..StartupPlan::default()
        },
        Some(SourceKind::Apple) => StartupPlan {
            surface_consent_required: true,
            ..StartupPlan::default()
        },
        None => StartupPlan::default(),
    }
}

/// Drive one plan through injected side effects, so the executor's
/// one rule — the Apple Mail autostart runs only on a consent flag
/// that exists, and a missing flag is surfaced, never re-created — is
/// testable without a live ingest server.
pub(crate) fn drive_startup_plan(
    plan: StartupPlan,
    surface_consent_required: &mut dyn FnMut(),
    run_apple_autostart: &mut dyn FnMut(),
    spawn_kb_loops: &mut dyn FnMut(),
) {
    if plan.spawn_kb_loops {
        spawn_kb_loops();
    }
    if plan.surface_consent_required {
        surface_consent_required();
    }
    if plan.run_apple_autostart {
        run_apple_autostart();
    }
}

/// The launch-time plan for this app state, executed for real. The
/// spawn-once loop guards and the idempotent flag writes make repeat
/// calls safe — the account_status read path runs it again after a
/// successful late reopen, where a failed startup open read as "no
/// source" and spawned nothing.
pub(crate) fn run_startup_plan(app: &tauri::AppHandle) {
    drive_startup_plan(
        startup_plan(active_kind(app), crate::ingest::consent_flag_present(app)),
        &mut || crate::ingest::surface_consent_required(app),
        &mut || crate::ingest::autostart(app.clone()),
        &mut || crate::ingest::spawn_kb_loops(app.clone()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Manager;

    use crate::account::backfill::backfill_source;
    use crate::account::registry::{active_source, insert_active};
    use crate::account::test_support::insert_mailbox;
    use crate::store::testutil::scratch;
    use crate::store::Store;

    fn plan_with(spawn_kb_loops: bool) -> StartupPlan {
        StartupPlan {
            spawn_kb_loops,
            ..StartupPlan::default()
        }
    }

    #[test]
    fn startup_plan_spawns_kb_loops_for_mbox() {
        assert_eq!(startup_plan(Some(SourceKind::Mbox), false), plan_with(true));
        // A stale consent flag never routes an mbox account into the
        // Apple Mail autostart.
        assert_eq!(startup_plan(Some(SourceKind::Mbox), true), plan_with(true));
    }

    #[test]
    fn startup_plan_runs_the_apple_autostart_only_with_consent() {
        assert_eq!(
            startup_plan(Some(SourceKind::Apple), true),
            StartupPlan {
                run_apple_autostart: true,
                ..StartupPlan::default()
            }
        );
    }

    /// An active apple row with a lost consent flag never reads and
    /// never gets the flag back: the plan only surfaces that consent
    /// is required (the frontend's consent ask is the only writer of
    /// a new flag), and no autostart runs.
    #[test]
    fn apple_row_without_a_flag_surfaces_consent_required_and_autostarts_nothing() {
        assert_eq!(
            startup_plan(Some(SourceKind::Apple), false),
            StartupPlan {
                surface_consent_required: true,
                ..StartupPlan::default()
            }
        );
    }

    #[test]
    fn startup_plan_without_an_active_source_is_empty() {
        // Covers the fresh install: no database file reads as no
        // active source, so nothing runs and the first-run dialog
        // blocks.
        assert_eq!(startup_plan(None, false), StartupPlan::default());
        assert_eq!(startup_plan(None, true), StartupPlan::default());
    }

    /// A missing flag surfaces consent-required and nothing else: the
    /// surface closure fires once, the autostart never does.
    #[test]
    fn a_missing_flag_surfaces_consent_required_without_autostart() {
        let mut surfaces = 0;
        let mut autostarts = 0;
        let mut kb_spawns = 0;
        drive_startup_plan(
            startup_plan(Some(SourceKind::Apple), false),
            &mut || surfaces += 1,
            &mut || autostarts += 1,
            &mut || kb_spawns += 1,
        );
        assert_eq!((surfaces, autostarts, kb_spawns), (1, 0, 0));
    }

    /// With the flag already on disk the autostart runs without any
    /// consent-required surface.
    #[test]
    fn an_existing_flag_autostarts_without_touching_consent() {
        let mut surfaces = 0;
        let mut autostarts = 0;
        drive_startup_plan(
            startup_plan(Some(SourceKind::Apple), true),
            &mut || surfaces += 1,
            &mut || autostarts += 1,
            &mut || {},
        );
        assert_eq!(surfaces, 0);
        assert_eq!(autostarts, 1);
    }

    /// A startup with an active apple account whose consent flag is
    /// missing must not re-create the flag: nothing on the startup
    /// path writes it — the user grants again through the consent ask.
    /// The plan is computed from the same reads `run_startup_plan`
    /// performs, and driven with the real consent-required surface.
    #[test]
    fn a_startup_with_a_missing_flag_never_recreates_it() {
        let app = tauri::test::mock_app();
        let (store, dir) = crate::account::test_support::open_store("startup-no-restore");
        insert_active(&store, SourceKind::Apple, "Apple Mail").unwrap();
        app.manage(store);
        app.manage(crate::ingest::IngestServer::new(
            crate::ingest::consent_flag_path(&dir),
        ));
        assert!(!crate::ingest::consent_flag_present(app.handle()));
        let plan = startup_plan(
            active_kind(app.handle()),
            crate::ingest::consent_flag_present(app.handle()),
        );
        drive_startup_plan(
            plan,
            &mut || crate::ingest::surface_consent_required(app.handle()),
            &mut || {},
            &mut || {},
        );
        assert!(
            !crate::ingest::consent_flag_path(&dir).exists(),
            "startup must not re-create a missing consent flag"
        );
        assert_eq!(active_kind(app.handle()), Some(SourceKind::Apple));
        assert_eq!(
            app.state::<crate::ingest::IngestServer>().phase(),
            crate::ingest::IngestPhase::Off,
            "reading is surfaced as off (the consent ask), never silently restarted"
        );
        std::fs::remove_dir_all(&dir).unwrap();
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
