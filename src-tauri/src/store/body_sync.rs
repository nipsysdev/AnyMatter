//! Derivation-version stamps for the message-bodies layer: bodies are derived at .mbox import
//! time, there is no body backfill sweep, and the version constant is stamped per row on every
//! derived write.

/// Derivation version of the bodies layer, stamped per row on every derived write. Bump when the
/// body derivation changes shape: stale rows become claimable and the import path re-derives
/// them — no wipe, no empty window; newer-build rows are never touched.
pub(crate) const BODIES_DERIVATION_VERSION: u64 = 1;
