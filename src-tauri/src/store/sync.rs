//! The production remainder of the mirror engine: the error alias the
//! store's transactional modules share and the derivation version the
//! open-time heal gate stamps against. The engine's executable body
//! (attach, bounded ticks, reconciles) left the tree with the Apple
//! Mail poll loop — imports write their rows directly — and the
//! test-seeding form of that body lives in `store::test_support`,
//! compiled only under `cfg(test)`.
//!
//! PRIVACY: log lines carry phases and counts only — never
//! message-derived text.

/// Derivation version of the mirror layer; stamp values in `meta`
/// are decimal integers as text. Bump when the mirror derivation
/// changes shape or meaning in a way rows written by older builds
/// can't serve (column semantics, classification inputs) — an older
/// stamp wipes the mirror at open time, a newer stamp is a downgrade
/// served as-is.
pub(crate) const MIRROR_DERIVATION_VERSION: u64 = 1;

pub(crate) type SyncError = rusqlite::Error;
