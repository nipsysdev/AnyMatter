use anymatter_eval::expand::{Expander, PlanBatch, QueriesAndCoverage, ThreadBatch};

/// Regression corpus: every fixture is a REAL model reply that once failed
/// typed parsing in a live expansion. sanitize() plus the lenient wire
/// shapes must make each one parse — a new model failure mode gets added
/// here before it gets patched, so no live run is needed to reproduce it.
macro_rules! regression {
    ($name:ident, $file:expr, $wire:ty) => {
        #[test]
        fn $name() {
            let raw = include_str!(concat!("fixtures/regression/", $file));
            let sanitized = Expander::sanitize(raw);
            serde_json::from_str::<$wire>(&sanitized).unwrap_or_else(|err| {
                panic!(
                    "regression fixture {} must parse after sanitize: {err}",
                    $file
                )
            });
        }
    };
}

regression!(
    law_thread_subject_pinned_bool,
    "law-thread-failed.json",
    ThreadBatch
);
regression!(
    law_emails_language_key_and_cast_shapes,
    "law-emails-failed.json",
    PlanBatch
);
regression!(
    law_queries_tie_break_string,
    "law-queries-failed.json",
    QueriesAndCoverage
);

/// The plan dump is the pre-lenient-wire shape (a bare array of plan
/// objects); sanitize must at least keep it valid JSON.
#[test]
fn law_plan_dump_stays_valid_json() {
    let raw = include_str!("fixtures/regression/law-plan-failed.json");
    let sanitized = Expander::sanitize(raw);
    assert!(serde_json::from_str::<serde_json::Value>(&sanitized).is_ok());
}
