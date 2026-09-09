pub mod compile;
pub mod spec;
pub mod validate;

pub use compile::compile;
pub use spec::{
    gen_error, gen_warn, AliasDirective, Anchor, BodyEnvelope, ContextPack, EmailJob,
    ForbiddenAlias, ForbiddenReason, GenFinding, OtpDirective, ParticipantRole, Severity, SpecCard,
    META_TERMS, META_TERMS_CASE_SENSITIVE,
};
pub use validate::{prose_dates, validate_email};
