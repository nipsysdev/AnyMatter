//! Store support shared across the transactional modules: the
//! `SyncError` alias (rusqlite::Error) used by filing, facts, and
//! embedding, and the mirror derivation version the headless label
//! export reports. No mirror layer exists in production; the
//! constant survives only as the label-export contract value
//! (`headless/labels.rs`, consumed by anymatter_eval).

/// Derivation version reported for the mirror layer in the headless
/// label export. No mirror writer exists; the value is pinned by the
/// eval export contract (parked decision — do not change or remove
/// without a coordinated eval-side update).
pub(crate) const MIRROR_DERIVATION_VERSION: u64 = 1;

pub(crate) type SyncError = rusqlite::Error;
