#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Email {
    pub id: String,
    pub thread: String,
    pub date: chrono::DateTime<chrono::Utc>,
    pub class: EmailClass,
    pub flags: Flags,
    pub sender: Participant,
    pub to: Vec<Participant>,
    pub language: Language,
    pub style_slot: StyleSlot,
    #[serde(default)]
    pub event_refs: Vec<String>,
    #[serde(default)]
    pub value_refs: Vec<ValueRef>,
    /// Other entities appearing in this email (entity-resolution ground
    /// truth). Trap entities may be mentioned only in their designated
    /// emails.
    #[serde(default)]
    pub mentions: Vec<String>,
    /// Carbon copies; the same integrity rules as `to` apply.
    #[serde(default)]
    pub cc: Vec<Participant>,
    /// When present with an address different from the sender's, this is
    /// the reply-to divergence phishing tell.
    #[serde(default)]
    pub reply_to: Option<Participant>,
    /// Manifest attachments — ground-truth material for classification
    /// (e.g. the invoice zip). Empty means no attachments.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// iCalendar METHOD (RFC 5545) carried by calendar-class mail:
    /// `request` for invites, `cancel` for cancellations. Ground truth
    /// for the invite/cancel classification pair.
    #[serde(default)]
    pub method: Option<CalendarMethod>,
    /// Structured OTP code shape — the material the generator must render (code
    /// format and where it appears); requires flags.is_otp.
    #[serde(default)]
    pub otp: Option<OtpShape>,
    /// The sanctioned anchoring form this email carries for the work it
    /// belongs to: the matter's name, its unmistakable substance, or a
    /// thread back-reference. None = the email anchors nothing (the
    /// matter stays loose there). World-authored by the evidence dial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    /// Delivery-status ground truth for a mailer-daemon bounce: the
    /// owner-sent message it returns (which arrived in her sent set
    /// minutes to hours before the bounce came back), the external
    /// party the delivery failed to reach, and the RFC 3463 status
    /// code. The emission layer renders Final-Recipient, Status, and
    /// Diagnostic-Code from these fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsn: Option<DsnFacts>,
    /// Free-form authoring note; never manifest material.
    #[serde(default)]
    pub notes: Option<String>,
}

/// The coherent bounce fiction: Sarah sent mail to an external party,
/// that delivery failed, and the remote MTA returned it to her.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct DsnFacts {
    /// Email id of the owner-sent message the bounce wraps.
    pub wrapped_sent: String,
    /// The external fictional address delivery failed to reach.
    pub final_recipient: String,
    /// RFC 3463 status code (e.g. "5.1.1").
    pub status_code: String,
}

/// How a member email evidences the matters it informs (the corpus-v2
/// anchoring classification; docs/reference-vocabulary.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    /// Carries the matter name (or a sanctioned short form) in a
    /// sanctioned matter-referring shape.
    Name,
    /// Carries the work's unmistakable substance without the name.
    Content,
    /// Anchors only through its thread (a reply to an evidenced
    /// message).
    Chain,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CalendarMethod {
    Request,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct OtpShape {
    pub format: OtpFormat,
    pub placement: OtpPlacement,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OtpFormat {
    Digits6,
    Alnum8,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OtpPlacement {
    Subject,
    Body,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Attachment {
    pub filename: String,
    pub mime: String,
    pub size_kb: u32,
    /// Ground truth for classification stress: an attachment the eval
    /// expects to be treated with suspicion (archive-as-invoice etc.).
    #[serde(default)]
    pub suspicious: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailClass {
    Personal,
    Newsletter,
    Transactional,
    Notification,
    Calendar,
    Automated,
}

impl EmailClass {
    /// The machine-sent classes counted by every census share and
    /// spread cap — one predicate shared by the generator, the lint,
    /// and the census.
    pub fn is_automated(self) -> bool {
        matches!(
            self,
            EmailClass::Newsletter
                | EmailClass::Transactional
                | EmailClass::Notification
                | EmailClass::Automated
        )
    }
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Flags {
    #[serde(default)]
    pub is_mailing_list: bool,
    #[serde(default)]
    pub is_otp: bool,
    #[serde(default)]
    pub spam: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    En,
    Fr,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Participant {
    /// Exactly one of person/organization is set; the lint enforces it.
    pub person: Option<String>,
    pub organization: Option<String>,
    /// The exact surface form this email must use for the participant.
    pub alias: String,
    pub address: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct StyleSlot {
    pub length_words: (u32, u32),
    pub formality: String,
    pub greeting_family: String,
    pub signoff_family: String,
    #[serde(default)]
    pub typo_budget: u32,
    #[serde(default)]
    pub phone_sent: bool,
    /// One of the Style.subject_shapes keys; replies keep the default
    /// because they inherit their thread's subject. The default never
    /// serializes so pre-v2 worlds keep their exact bytes.
    #[serde(
        default = "default_subject_shape",
        skip_serializing_if = "is_default_subject_shape"
    )]
    pub subject_shape: String,
}

fn default_subject_shape() -> String {
    "words_3_5".to_string()
}

fn is_default_subject_shape(shape: &str) -> bool {
    shape == "words_3_5"
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ValueRef {
    pub thread: String,
    pub key: String,
    pub position: usize,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ValueTable {
    pub thread: String,
    pub key: String,
    /// Sorted by position ascending; a value applies from its position
    /// until the next change. Position 0 is required.
    pub positions: Vec<ValueAt>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ValueAt {
    pub position: usize,
    pub value: TypedValue,
}

/// A value-table entry's typed payload: date, text, or number.
/// Internally tagged by `kind` so the YAML form states the type
/// explicitly (`{kind: date, date: 2023-12-31}`) and both lookup
/// substrates reconstruct the same typed value.
#[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TypedValue {
    Date { date: chrono::NaiveDate },
    Text { text: String },
    Number { number: f64 },
}

impl TypedValue {
    /// The manifest storage kind ("date" | "text" | "number").
    pub fn kind(&self) -> &'static str {
        match self {
            TypedValue::Date { .. } => "date",
            TypedValue::Text { .. } => "text",
            TypedValue::Number { .. } => "number",
        }
    }

    /// The canonical string form every consumer (prompts, protected
    /// body text, answer keys, change entries) renders: ISO dates,
    /// verbatim text, integral numbers without a trailing .0.
    pub fn canonical(&self) -> String {
        match self {
            TypedValue::Date { date } => date.format("%Y-%m-%d").to_string(),
            TypedValue::Text { text } => text.clone(),
            TypedValue::Number { number } => {
                if number.is_finite() && number.fract() == 0.0 && number.abs() < 1e15 {
                    format!("{}", *number as i64)
                } else {
                    format!("{number}")
                }
            }
        }
    }

    /// Rebuild a typed value from its manifest (kind, value) pair;
    /// None for any kind label or literal the writer cannot have
    /// produced.
    pub fn parse(kind: &str, value: &str) -> Option<TypedValue> {
        match kind {
            "date" => chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d")
                .ok()
                .map(|date| TypedValue::Date { date }),
            "text" => Some(TypedValue::Text {
                text: value.to_owned(),
            }),
            "number" => value
                .parse::<f64>()
                .ok()
                .map(|number| TypedValue::Number { number }),
            _ => None,
        }
    }
}
