use serde::Serialize;

pub(crate) const ACCOUNT_EVENT: &str = "account://progress";

/// The importing event's emission cadence: the pre-count, the first
/// message, the last, and every PROGRESS_EVERY_NTH — a 10k-message
/// import must not flood the event bus.
pub(crate) const PROGRESS_EVERY_NTH: u64 = 25;

/// Import progress for the dialog. `importing` fires during the write
/// (throttled); flow control rides the importMbox promise, so the
/// event carries no terminal variants.
#[derive(Clone, Serialize)]
#[serde(
    tag = "phase",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AccountProgress {
    Importing { done: u64, total: u64 },
}

pub(crate) fn progress_emit_due(done: u64, total: u64) -> bool {
    done <= 1 || done == total || done.is_multiple_of(PROGRESS_EVERY_NTH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_progress_emits_first_last_and_every_25th() {
        assert!(progress_emit_due(0, 100));
        assert!(progress_emit_due(1, 100));
        assert!(progress_emit_due(PROGRESS_EVERY_NTH, 100));
        assert!(progress_emit_due(2 * PROGRESS_EVERY_NTH, 100));
        assert!(progress_emit_due(100, 100));
        assert!(!progress_emit_due(PROGRESS_EVERY_NTH - 1, 100));
        assert!(!progress_emit_due(PROGRESS_EVERY_NTH + 1, 100));
        assert!(!progress_emit_due(99, 100));
    }

    /// Rust↔TS drift guard: the account progress event name the
    /// backend emits must appear literally in the frontend's ipc
    /// mirror, or the dialog silently receives nothing.
    #[test]
    fn the_account_event_is_pinned_in_the_frontend_ipc_mirror() {
        const FRONTEND_IPC: &str = include_str!("../../../src/modules/ipc.ts");
        assert!(
            FRONTEND_IPC.contains(&format!("\"{ACCOUNT_EVENT}\"")),
            "ACCOUNT_EVENT {ACCOUNT_EVENT:?} is missing from src/modules/ipc.ts"
        );
    }
}
