//! Store support shared across the transactional modules: the
//! `SyncError` alias (rusqlite::Error) used by filing, facts, and
//! embedding, and the derivation version the headless label export
//! reports.

/// Derivation version reported in the headless label export
/// (`headless/labels.rs`, consumed by anymatter_eval). No production
/// writer increments it; the value is pinned by the eval export
/// contract — do not change or remove without a coordinated
/// eval-side update.
pub(crate) const MIRROR_DERIVATION_VERSION: u64 = 1;

pub(crate) type SyncError = rusqlite::Error;
