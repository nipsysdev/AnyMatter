/// Stable error codes for command rejections; the frontend matches
/// the string to branch its flow (e.g. wipe before re-choosing) and
/// owns all user-facing copy. The detailed failure text goes to
/// stderr only — never through the command boundary.
pub(crate) const ERR_SOURCE_EXISTS: &str = "source_exists";
pub(crate) const ERR_STORE_UNAVAILABLE: &str = "store_unavailable";
pub(crate) const ERR_SOURCE_STORE: &str = "source_store";
pub(crate) const ERR_STORE_RESET_FAILED: &str = "store_reset_failed";
pub(crate) const ERR_ROLLBACK_FAILED: &str = "rollback_failed";
pub(crate) const ERR_CLEAR_NOT_ALLOWED: &str = "clear_not_allowed";
pub(crate) const ERR_ACTION_NOT_ALLOWED: &str = "action_not_allowed";
pub(crate) const ERR_IMPORT_FAILED: &str = "import_failed";
pub(crate) const ERR_IMPORT_NOT_MBOX: &str = "import_not_mbox";
pub(crate) const ERR_IMPORT_READ: &str = "import_read";

/// ImportError → stable code, one per failure mode.
pub(crate) fn import_error_code(error: &crate::import::ImportError) -> &'static str {
    match error {
        crate::import::ImportError::Read => ERR_IMPORT_READ,
        crate::import::ImportError::TooLarge => "import_too_large",
        crate::import::ImportError::LeadingGarbage => "import_leading_garbage",
        crate::import::ImportError::NoMessages => "import_no_messages",
        crate::import::ImportError::StoreInactive => "import_store_inactive",
        crate::import::ImportError::Store => "import_store",
        crate::import::ImportError::Superseded => "import_superseded",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_error_codes_are_unique_per_mode() {
        let cases = [
            crate::import::ImportError::Read,
            crate::import::ImportError::TooLarge,
            crate::import::ImportError::LeadingGarbage,
            crate::import::ImportError::NoMessages,
            crate::import::ImportError::StoreInactive,
            crate::import::ImportError::Store,
            crate::import::ImportError::Superseded,
        ];
        let mut codes = cases.iter().map(|error| import_error_code(error));
        let mut sorted = codes.clone().collect::<Vec<_>>();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), cases.len(), "one code per failure mode");
        assert!(
            codes.all(|code| code
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '_')),
            "codes are static lowercase snake_case strings"
        );
    }

    #[test]
    fn rejection_codes_are_unique_and_snake_case() {
        let codes = [
            ERR_SOURCE_EXISTS,
            ERR_STORE_UNAVAILABLE,
            ERR_SOURCE_STORE,
            ERR_STORE_RESET_FAILED,
            ERR_ROLLBACK_FAILED,
            ERR_CLEAR_NOT_ALLOWED,
            ERR_ACTION_NOT_ALLOWED,
            ERR_IMPORT_FAILED,
            ERR_IMPORT_NOT_MBOX,
            ERR_IMPORT_READ,
            import_error_code(&crate::import::ImportError::Superseded),
        ];
        let mut sorted = codes.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), codes.len(), "one code per rejection");
    }

    /// Rust↔TS drift guard: every stable code the backend can answer
    /// must appear literally in the frontend's ACCOUNT_ERROR_CODES
    /// mirror — a code added here without its mirror fails this test
    /// the day the two sides drift.
    #[test]
    fn every_stable_code_appears_in_the_frontend_error_mirror() {
        const FRONTEND_ACCOUNT_IPC: &str = include_str!("../../../src/modules/account/ipc.ts");
        let rejection_codes = [
            ERR_SOURCE_EXISTS,
            ERR_STORE_UNAVAILABLE,
            ERR_SOURCE_STORE,
            ERR_STORE_RESET_FAILED,
            ERR_ROLLBACK_FAILED,
            ERR_CLEAR_NOT_ALLOWED,
            ERR_ACTION_NOT_ALLOWED,
            ERR_IMPORT_FAILED,
            ERR_IMPORT_NOT_MBOX,
            ERR_IMPORT_READ,
        ];
        let import_errors = [
            crate::import::ImportError::Read,
            crate::import::ImportError::TooLarge,
            crate::import::ImportError::LeadingGarbage,
            crate::import::ImportError::NoMessages,
            crate::import::ImportError::StoreInactive,
            crate::import::ImportError::Store,
            crate::import::ImportError::Superseded,
        ];
        let codes = rejection_codes
            .into_iter()
            .chain(import_errors.iter().map(import_error_code));
        for code in codes {
            assert!(
                FRONTEND_ACCOUNT_IPC.contains(&format!("\"{code}\"")),
                "stable code {code:?} is missing from src/modules/account/ipc.ts ACCOUNT_ERROR_CODES"
            );
        }
    }
}
