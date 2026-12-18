/// Stable error codes for command rejections; the frontend matches
/// the string to branch its flow (e.g. wipe before re-choosing).
pub(crate) const ERR_SOURCE_EXISTS: &str = "source_exists";

/// ImportError → (user-facing copy, stable code). Static strings only.
pub(crate) fn import_error_copy(
    error: &crate::import::ImportError,
) -> (&'static str, &'static str) {
    match error {
        crate::import::ImportError::Read => ("the .mbox file could not be read", "import_read"),
        crate::import::ImportError::TooLarge => {
            ("this .mbox file is too large to import", "import_too_large")
        }
        crate::import::ImportError::LeadingGarbage => (
            "this file does not look like an .mbox export",
            "import_leading_garbage",
        ),
        crate::import::ImportError::NoMessages => {
            ("this .mbox file contains no messages", "import_no_messages")
        }
        crate::import::ImportError::StoreInactive => (
            "the local store is not available — try again",
            "import_store_inactive",
        ),
        crate::import::ImportError::Store => {
            ("the import failed while saving — try again", "import_store")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_error_copy_is_static_and_per_mode() {
        let cases = [
            crate::import::ImportError::Read,
            crate::import::ImportError::TooLarge,
            crate::import::ImportError::LeadingGarbage,
            crate::import::ImportError::NoMessages,
            crate::import::ImportError::StoreInactive,
            crate::import::ImportError::Store,
        ];
        let mut codes = cases
            .iter()
            .map(|error| import_error_copy(error).1)
            .collect::<Vec<_>>();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), cases.len(), "one code per failure mode");
    }
}
