//! The scoring IR: what the pipeline predicted and what the manifest says
//! is true, normalized so every dimension scorer is a pure function over
//! these types. Adapters produce them; nothing here touches I/O.

use std::collections::HashSet;

/// The three yes/no flags graded alongside email classification. They are
/// trust-signal decisions, not peer classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flags {
    pub is_mailing_list: bool,
    pub is_otp: bool,
    pub spam: bool,
}

/// One email as the pipeline labeled it, joined to truth by the bare RFC
/// Message-ID (local@domain, angle brackets stripped).
#[derive(Debug, Clone)]
pub struct PredictedMessage {
    pub rfc_message_id: String,
    pub conversation_id: i64,
    pub class: Option<String>,
    pub flags: Option<Flags>,
}

/// The in-text surface a predicted mention was reported on, mapped
/// from the fact kind (salutation_name → greeting, signature_name →
/// sign_off; the pipeline emits no prose mentions yet). Aggregate
/// facts (contact names) carry None: they are not message-bound and
/// never join the scored key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PredictedSurface {
    Prose,
    Greeting,
    SignOff,
}

/// A person/org name the pipeline surfaced. `message` is the bare RFC
/// Message-ID it came from; None marks aggregate facts not tied to one
/// message (e.g. contact display names).
#[derive(Debug, Clone)]
pub struct PredictedMention {
    pub message: Option<String>,
    pub name: String,
    pub surface: Option<PredictedSurface>,
}

/// The graded subset of the typed answer form the CLI attaches to ask
/// envelopes: how the ask ended, the language it rendered in, the
/// count total it claims, and the sender display names its rows
/// carry. The wire form holds more (tool, notes, ...); the adapter
/// keeps only what scoring reads.
#[derive(Debug, Clone)]
pub struct AskForm {
    pub outcome: String,
    pub lang: Option<String>,
    pub counts: Option<AskFormCounts>,
    pub rows: Vec<AskFormRow>,
}

#[derive(Debug, Clone)]
pub struct AskFormCounts {
    pub total: i64,
}

#[derive(Debug, Clone)]
pub struct AskFormRow {
    pub sender_display: Option<String>,
}

/// One ask query as the pipeline answered it.
#[derive(Debug, Clone)]
pub struct PredictedAsk {
    pub query_id: String,
    pub answer: Option<String>,
    /// false when the ask never produced an answer text (transport failure,
    /// model unavailable) — the no-path bucket.
    pub answered: bool,
    /// The typed answer form when the CLI emitted one; None on old
    /// records, which grade through the string heuristics.
    pub form: Option<AskForm>,
}

/// Predicted matter membership once the pipeline emits matters; None until
/// then, which is the card's dash.
#[derive(Debug, Clone)]
pub struct PredictedMatter {
    pub key: String,
    pub emails: HashSet<String>,
}

/// Predicted alias-to-person grouping once the person book lands; None
/// until then (the card's dash).
#[derive(Debug, Clone)]
pub struct PredictedResolution {
    pub mention: PredictedMention,
    pub canonical_id: String,
}

/// Everything one repeat of one run predicted.
#[derive(Debug, Clone, Default)]
pub struct Predictions {
    pub messages: Vec<PredictedMessage>,
    pub mentions: Vec<PredictedMention>,
    pub matters: Option<Vec<PredictedMatter>>,
    pub resolutions: Option<Vec<PredictedResolution>>,
    pub asks: Vec<PredictedAsk>,
}

/// One ground-truth email.
#[derive(Debug, Clone)]
pub struct TruthEmail {
    pub id: String,
    pub rfc_message_id: String,
    pub class: String,
    pub flags: Flags,
    pub thread_id: String,
}

/// One ground-truth thread; kind is singleton | chain | fork | broken |
/// subject_collision (broken threads omit References on purpose — the app
/// cannot recover them from headers, and no scorer special-cases them).
#[derive(Debug, Clone)]
pub struct TruthThread {
    pub id: String,
    pub kind: String,
    pub emails: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TruthMatter {
    pub id: String,
    pub emails: HashSet<String>,
}

/// One entity's gold mention rows from `email_mentions`, grouped by
/// surface. Only the in-text surfaces (prose, greeting, sign_off) join
/// the scored key; header rows are tagged but never scored.
#[derive(Debug, Clone, Default)]
pub struct MentionSurfaces {
    pub prose: HashSet<String>,
    pub greeting: HashSet<String>,
    pub sign_off: HashSet<String>,
    pub header: HashSet<String>,
}

impl MentionSurfaces {
    /// Email ids on the scored in-text surfaces; header stays out of
    /// every scored set.
    pub fn in_text(&self) -> HashSet<&str> {
        self.prose
            .iter()
            .chain(&self.greeting)
            .chain(&self.sign_off)
            .map(String::as_str)
            .collect()
    }

    /// Whether the entity is gold-mentioned in `email` on any in-text
    /// surface — the pair-level gold rule for spurious accounting.
    pub fn in_text_contains(&self, email: &str) -> bool {
        self.prose.contains(email) || self.greeting.contains(email) || self.sign_off.contains(email)
    }
}

/// One ground-truth entity. `mentioned_in` holds the email ids where
/// the entity is gold-mentioned, per surface, from the manifest's
/// `email_mentions` rows.
#[derive(Debug, Clone)]
pub struct TruthEntity {
    pub canonical_id: String,
    pub entity_type: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub trap: bool,
    pub mentioned_in: MentionSurfaces,
}

/// One manifest query with the parts the strict tiers grade: the expected
/// integer for count-shaped answers, and the refusal flag. Everything else
/// stays prose (recorded, unscored) until the structured envelope lands.
#[derive(Debug, Clone)]
pub struct TruthQuery {
    pub query_id: String,
    pub refusal: bool,
    pub expected_count: Option<i64>,
    pub answer_json: Option<serde_json::Value>,
}

/// The manifest's ground truth, fingerprinted against the run record
/// before any scoring is allowed.
#[derive(Debug, Clone)]
pub struct Truth {
    pub scenario_id: String,
    pub world_hash: String,
    pub manifest_sha256: String,
    pub emails: Vec<TruthEmail>,
    pub threads: Vec<TruthThread>,
    pub matters: Vec<TruthMatter>,
    pub entities: Vec<TruthEntity>,
    pub queries: Vec<TruthQuery>,
}

/// Name normalization shared by both sides of mention matching: trim,
/// case-fold, collapse inner whitespace. Never used for addresses.
pub fn normalize_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
