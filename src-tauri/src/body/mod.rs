//! Extract and clean message bodies from Apple Mail `.emlx` files.
//!
//! Privacy contract: text handled here is message-derived. It lands in
//! the store DB only — never in logs, errors, or events. Log counts,
//! phases, and row ids exclusively.

pub(crate) mod domcut;
pub(crate) mod framing;
pub(crate) mod reply;
