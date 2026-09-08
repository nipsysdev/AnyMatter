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
    /// Free-form authoring note; never manifest material.
    #[serde(default)]
    pub notes: Option<String>,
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
    pub value: String,
}
