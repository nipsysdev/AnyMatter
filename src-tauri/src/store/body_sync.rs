//! Derivation-version stamps for the message-bodies layer. Message
//! bodies are derived at .mbox import time; there is no body backfill
//! sweep. The version constant is stamped per row in
//! `messages.body_version` on every derived write, and the cursor key
//! remains a `sync_state` key legacy databases may still carry (the
//! rebuild paths clear it).

/// Derivation version of the bodies layer, stamped per row in
/// `messages.body_version` on every derived write. Bump when the body
/// extraction derivation changes shape or meaning (cleaner rewrite,
/// new state machine) — stale rows become claimable again and the
/// existing import path re-derives them, no wipe and no empty window.
/// Rows stamped by a newer build are never touched (a downgrade must
/// not clobber newer-derived content).
pub(crate) const BODIES_DERIVATION_VERSION: u64 = 1;

/// `sync_state` cursor key of the retired body backfill sweep; kept
/// only so the rebuild tests can exercise clearing the row legacy
/// databases carry.
#[cfg(test)]
pub(crate) const BODY_CURSOR_KEY: &str = "body_cursor";
