pub mod compile;
pub mod corpus;
pub mod envelope;
pub mod exemplars;
pub mod prompt;
pub mod realism;
pub mod runner;
pub mod spec;
pub mod validate;

pub use compile::compile;
pub use corpus::{CorpusReport, Verdict};
pub use envelope::parse_envelope;
pub use exemplars::{dir_for, Exemplar, ExemplarPack};
pub use prompt::{dossier_for, render, PromptInputs};
pub use spec::{
    Anchor, BodyEnvelope, EmailJob, ForbiddenReason, OtpDirective, ParticipantRole, Severity,
};
pub use validate::{bare_month_day_forms, prose_dates, validate_email};

/// Cache vintage stamped on every body the runner writes; a cached
/// entry whose vintage differs is regenerated, never reused. Bump
/// when prompt or validator semantics change so a new generator
/// never resumes an old generator's bodies.
pub const GENERATOR_VINTAGE: u64 = 3;

/// FNV-1a with the same constants as expand::skeleton::hash_seed; that
/// fn is pub(super) and not importable here, and DefaultHasher output
/// is not stable across Rust versions, so every generate submodule
/// shares this one.
pub fn stable_hash(parts: &[&str]) -> u64 {
    let mut h = 1469598103934665603u64;
    for part in parts {
        for byte in part.as_bytes() {
            h = (h ^ *byte as u64).wrapping_mul(1099511628211);
        }
        h = (h ^ 0x1f).wrapping_mul(1099511628211);
    }
    h
}
