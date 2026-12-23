use super::gating::active_kind;
use super::registry::SourceKind;

/// The conditional startup actions for one launch, decided from the
/// active source as the registry reads it once the store is open (the
/// upgrade backfill included). The store open and the upgrade backfill
/// are the executor's unconditional prefix — a database on disk must
/// be open before anything reads it — so they are not plan fields. A
/// fresh install (no database file) has no active source and yields
/// the default (false): the first-run dialog blocks.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct StartupPlan {
    pub(crate) spawn_kb_loops: bool,
}

pub(crate) fn startup_plan(active: Option<SourceKind>) -> StartupPlan {
    match active {
        Some(_) => StartupPlan {
            spawn_kb_loops: true,
        },
        None => StartupPlan::default(),
    }
}

/// Drive one plan through the injected side effect, so the executor's
/// one rule — the sweeps spawn only for an active source — is testable
/// without a live app.
pub(crate) fn drive_startup_plan(plan: StartupPlan, spawn_kb_loops: &mut dyn FnMut()) {
    if plan.spawn_kb_loops {
        spawn_kb_loops();
    }
}

/// The launch-time plan for this app state, executed for real. The
/// spawn-once loop guard makes repeat calls safe — the account_status
/// read path runs it again after a successful late reopen, where a
/// failed startup open read as "no source" and spawned nothing.
pub(crate) fn run_startup_plan(app: &tauri::AppHandle) {
    drive_startup_plan(startup_plan(active_kind(app)), &mut || {
        crate::ingest::spawn_kb_loops(app.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::account::backfill::backfill_source;
    use crate::account::registry::active_source;
    use crate::store::testutil::scratch;
    use crate::store::Store;

    #[test]
    fn startup_plan_spawns_kb_loops_for_an_active_source() {
        assert_eq!(
            startup_plan(Some(SourceKind::Mbox)),
            StartupPlan {
                spawn_kb_loops: true,
            }
        );
        // A legacy apple row keeps its mirrored data readable: the
        // sweeps run over it too, though nothing re-mirrors.
        assert_eq!(
            startup_plan(Some(SourceKind::Apple)),
            StartupPlan {
                spawn_kb_loops: true,
            }
        );
    }

    #[test]
    fn startup_plan_without_an_active_source_is_empty() {
        // Covers the fresh install: no database file reads as no
        // active source, so nothing runs and the first-run dialog
        // blocks.
        assert_eq!(startup_plan(None), StartupPlan::default());
    }

    #[test]
    fn the_plan_drives_only_the_kb_spawn() {
        let mut kb_spawns = 0;
        drive_startup_plan(startup_plan(Some(SourceKind::Mbox)), &mut || kb_spawns += 1);
        drive_startup_plan(startup_plan(None), &mut || kb_spawns += 1);
        assert_eq!(kb_spawns, 1);
    }

    #[test]
    fn backfill_reads_rows_only_after_the_store_is_opened() {
        let dir = scratch("startup-closed-store");
        let db_path = dir.join("anymatter.db");
        {
            let seeded = Store::new(db_path.clone());
            seeded.ensure_open(1_000).unwrap();
            crate::account::test_support::insert_mailbox(
                &seeded,
                1,
                "mbox-import://Archive",
                "import",
            );
        }
        let store = Store::new(db_path);
        backfill_source(&store);
        assert_eq!(active_source(&store), None, "closed store reads as empty");
        store.ensure_open(2_000).unwrap();
        backfill_source(&store);
        assert_eq!(active_source(&store).unwrap().kind, SourceKind::Mbox);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The owner's real store shape: an install whose data predates
    /// the registry carries import mailbox rows only. After a relaunch
    /// the upgrade backfill must re-register the mbox source from
    /// those rows — the account comes back without the dialog, and a
    /// 175-row store is the acceptance shape.
    #[test]
    fn a_relaunch_with_many_import_rows_reads_the_source_back() {
        let dir = scratch("startup-import-relaunch");
        let db_path = dir.join("anymatter.db");
        {
            let first_run = Store::new(db_path.clone());
            first_run.ensure_open(1_000).unwrap();
            for row in 1..=175 {
                crate::account::test_support::insert_mailbox(
                    &first_run,
                    row,
                    &format!("mbox-import://Export {row}.mbox"),
                    "import",
                );
            }
        }
        let store = Store::new(db_path);
        assert_eq!(active_source(&store), None, "closed store reads as empty");
        store.ensure_open(2_000).unwrap();
        backfill_source(&store);
        let active = active_source(&store).expect("the import store survives a relaunch");
        assert_eq!(active.kind, SourceKind::Mbox);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
