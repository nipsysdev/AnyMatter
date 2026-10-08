use crate::schema::{Email, OtpFormat, OtpPlacement};

/// Leak terms banned from generated bodies, matched case-insensitively at
/// word boundaries. `META_TERMS_CASE_SENSITIVE` carries the terms whose
/// casing is part of the leak ("AI" must not fire on "said").
pub const META_TERMS: &[&str] = &[
    "synthetic",
    "benchmark",
    "fictional",
    "scenario",
    "language model",
    "artificial intelligence",
    "LLM",
    "dataset",
    "corpus",
    "eval",
];
pub const META_TERMS_CASE_SENSITIVE: &[&str] = &["AI"];

/// One email's generation contract: the cloned manifest email, the
/// checkable spec card handed to the model, and the world-derived context
/// pack that grounds it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailJob {
    pub email: Email,
    pub spec: SpecCard,
    pub context: ContextPack,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecCard {
    pub email_id: String,
    pub thread_id: String,
    pub position_in_thread: usize,
    /// The exact subject line the world pins for this thread; the
    /// generated subject must reproduce it verbatim.
    #[serde(default)]
    pub subject_pinned: Option<String>,
    /// Machine-toned mail (OTP, bounce/DSN): no greeting, no signoff,
    /// no recipient salutation.
    #[serde(default)]
    pub cold_shape: bool,
    /// 1-based issue number of this newsletter within its publication —
    /// every address of the sender organization numbers one bulletin;
    /// person-sent bulletins key on the sender address.
    #[serde(default)]
    pub newsletter_issue: Option<usize>,
    pub aliases: Vec<AliasDirective>,
    pub forbidden_aliases: Vec<ForbiddenAlias>,
    pub required: Vec<Anchor>,
    pub forbidden: Vec<Anchor>,
    pub otp: Option<OtpDirective>,
    pub body_guidance: Vec<String>,
    pub subject_brief: String,
    pub meta_terms: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    Sender,
    To,
    Cc,
    ReplyTo,
}

impl ParticipantRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ParticipantRole::Sender => "sender",
            ParticipantRole::To => "to",
            ParticipantRole::Cc => "cc",
            ParticipantRole::ReplyTo => "reply_to",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AliasDirective {
    pub role: ParticipantRole,
    pub entity_id: String,
    pub display: String,
    pub address: String,
    /// True when the pinned form is a distinctive alias kind (nickname,
    /// typo, initials, formal) — the body-level entity-resolution
    /// material. Canonical display names belong to the RFC 5322
    /// headers, not the prose.
    pub distinctive: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForbiddenAlias {
    pub surface: String,
    pub entity_id: String,
    pub reason: ForbiddenReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForbiddenReason {
    WrongFormForParticipant,
    CollisionTwin,
    CastLeakage,
    TrapNotDesignated,
}

impl ForbiddenReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ForbiddenReason::WrongFormForParticipant => "wrong form for this participant",
            ForbiddenReason::CollisionTwin => "collision-twin form",
            ForbiddenReason::CastLeakage => {
                "a cast entity that is NOT a participant of this email — remove the name and rephrase without naming or inventing any organization"
            }
            ForbiddenReason::TrapNotDesignated => "trap entity not designated for this email",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Anchor {
    Value {
        key: String,
        thread: String,
        exact: String,
    },
    EventDate {
        event_id: String,
        date: chrono::NaiveDate,
    },
    OtpCode {
        code: String,
    },
    AttachmentName {
        filename: String,
    },
    Mention {
        entity_id: String,
        accepted_forms: Vec<String>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtpDirective {
    pub code: String,
    pub format: OtpFormat,
    pub placement: OtpPlacement,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextPack {
    pub cast_directory: Vec<String>,
    pub matters: Vec<String>,
    pub timeline: Vec<String>,
    pub thread_state: Vec<String>,
}

/// The model-facing envelope of one generated email: subject, body, and
/// an optional signature block.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyEnvelope {
    pub subject: String,
    pub body: String,
    /// Absent key and explicit null are the same thing: no signature.
    #[serde(default)]
    pub signature: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
}

/// One named, targeted generation defect. The check id and the
/// cause-bearing message drive the repair round; findings mirror the
/// lint gate's shape so tooling treats them uniformly.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GenFinding {
    pub severity: Severity,
    pub check: &'static str,
    pub target: String,
    pub message: String,
}

impl GenFinding {
    /// The repair-prompt line for this finding: the message already
    /// carries every particular the model needs to fix the defect.
    pub fn cause(&self) -> String {
        format!("[{}] {}", self.check, self.message)
    }
}

/// The prompt line for a spec-pinned subject: one wording shared by
/// the compile-side world pins and the runner-side reply pins, so the
/// model sees a single directive style.
pub fn pinned_subject_brief(pin: &str) -> String {
    format!("Subject pinned by the world: use EXACTLY \"{pin}\"")
}

pub fn gen_error(check: &'static str, target: impl Into<String>, message: String) -> GenFinding {
    GenFinding {
        severity: Severity::Error,
        check,
        target: target.into(),
        message,
    }
}

pub fn gen_warn(check: &'static str, target: impl Into<String>, message: String) -> GenFinding {
    GenFinding {
        severity: Severity::Warn,
        check,
        target: target.into(),
        message,
    }
}
