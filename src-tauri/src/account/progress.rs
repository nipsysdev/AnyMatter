use serde::Serialize;

pub(crate) const ACCOUNT_EVENT: &str = "account://progress";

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

/// Emission throttle for the importing event: the pre-count, the
/// first message, the last, and every 25th — a 10k-message import
/// must not flood the event bus.
pub(crate) fn progress_emit_due(done: u64, total: u64) -> bool {
    done <= 1 || done == total || done.is_multiple_of(25)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_progress_emits_first_last_and_every_25th() {
        assert!(progress_emit_due(0, 100));
        assert!(progress_emit_due(1, 100));
        assert!(progress_emit_due(25, 100));
        assert!(progress_emit_due(50, 100));
        assert!(progress_emit_due(100, 100));
        assert!(!progress_emit_due(24, 100));
        assert!(!progress_emit_due(26, 100));
        assert!(!progress_emit_due(99, 100));
    }
}
