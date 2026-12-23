use super::gating::active_kind;
use super::registry::SourceKind;

/// The conditional startup actions for one launch, decided from the
/// active source as the registry reads it once the store is open. The
/// store open is the executor's unconditional prefix — a database on
/// disk must be open before anything reads it — so it is not a plan
/// field. A fresh install (no database file) has no active source and
/// yields the default (false): the first-run dialog blocks.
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
}
