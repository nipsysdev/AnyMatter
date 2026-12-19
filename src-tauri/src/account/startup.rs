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
    /// Re-create the consent flag for an active apple row that lost
    /// it (crash between the row insert and the flag write, or a
    /// hand-deleted flag): the row is the user's recorded choice.
    pub(crate) restore_consent: bool,
    /// Run the Apple Mail autostart on the (existing or restored)
    /// consent flag. Runs only when `restore_consent` succeeded.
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
            restore_consent: true,
            run_apple_autostart: true,
            ..StartupPlan::default()
        },
        None => StartupPlan::default(),
    }
}

/// Drive one plan through injected side effects, so the executor's
/// one rule — the Apple Mail autostart runs only on a consent flag
/// that exists or was successfully restored — is testable without a
/// live ingest server. A failed restoration logs one line and skips
/// the autostart: running it would present an active apple account
/// that never mirrors anything this launch.
pub(crate) fn drive_startup_plan(
    plan: StartupPlan,
    restore_consent: &mut dyn FnMut() -> Result<(), std::io::ErrorKind>,
    run_apple_autostart: &mut dyn FnMut(),
    spawn_kb_loops: &mut dyn FnMut(),
) {
    if plan.spawn_kb_loops {
        spawn_kb_loops();
    }
    if plan.restore_consent {
        if let Err(error_kind) = restore_consent() {
            eprintln!(
                "[anymatter:account] apple autostart skipped: consent restore failed ({error_kind})"
            );
            return;
        }
    }
    if plan.run_apple_autostart {
        run_apple_autostart();
    }
}

/// The launch-time plan for THIS app state, executed for real. The
/// spawn-once loop guards and the idempotent flag writes make repeat
/// calls safe — the account_status read path runs it again after a
/// successful late reopen, where a failed startup open read as "no
/// source" and spawned nothing.
pub(crate) fn run_startup_plan(app: &tauri::AppHandle) {
    drive_startup_plan(
        startup_plan(active_kind(app), crate::ingest::consent_flag_present(app)),
        &mut || crate::ingest::restore_consent(app).map_err(|error| error.kind()),
        &mut || crate::ingest::autostart(app.clone()),
        &mut || crate::ingest::spawn_kb_loops(app.clone()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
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

    /// An active apple row IS the recorded choice: the crash window
    /// between the registry insert and the consent-flag write (or a
    /// hand-deleted flag) must not leave the app looking alive while
    /// it never mirrors or indexes — the plan restores consent first,
    /// then runs the Apple Mail autostart on the restored flag.
    #[test]
    fn apple_row_without_flag_restores_consent_and_autostarts() {
        assert_eq!(
            startup_plan(Some(SourceKind::Apple), false),
            StartupPlan {
                restore_consent: true,
                run_apple_autostart: true,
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

    /// The autostart runs on a restored flag: the restoration closure
    /// fires before the autostart closure, once each.
    #[test]
    fn a_successful_restoration_precedes_the_autostart() {
        let mut restorations = 0;
        let mut autostarts = 0;
        let mut kb_spawns = 0;
        drive_startup_plan(
            startup_plan(Some(SourceKind::Apple), false),
            &mut || {
                restorations += 1;
                Ok(())
            },
            &mut || autostarts += 1,
            &mut || kb_spawns += 1,
        );
        assert_eq!((restorations, autostarts, kb_spawns), (1, 1, 0));
    }

    /// A failing consent-flag write skips the autostart: the flag is
    /// not on disk, so an autostart run would find nothing to start
    /// and the account would sit active-but-silent until a later
    /// launch. The restoration failure is named in one stderr line.
    #[test]
    fn a_failing_restoration_skips_the_autostart() {
        let mut autostarts = 0;
        let mut restorations = 0;
        drive_startup_plan(
            startup_plan(Some(SourceKind::Apple), false),
            &mut || {
                restorations += 1;
                Err(std::io::ErrorKind::PermissionDenied)
            },
            &mut || autostarts += 1,
            &mut || {},
        );
        assert_eq!(restorations, 1);
        assert_eq!(autostarts, 0);
    }

    /// With the flag already on disk the autostart runs without any
    /// restoration attempt.
    #[test]
    fn an_existing_flag_autostarts_without_restoration() {
        let mut restorations = 0;
        let mut autostarts = 0;
        drive_startup_plan(
            startup_plan(Some(SourceKind::Apple), true),
            &mut || {
                restorations += 1;
                Ok(())
            },
            &mut || autostarts += 1,
            &mut || {},
        );
        assert_eq!(restorations, 0);
        assert_eq!(autostarts, 1);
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
