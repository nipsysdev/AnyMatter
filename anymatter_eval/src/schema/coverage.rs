#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Coverage {
    /// The required stress cases; every case id must appear exactly once
    /// and its semantic prerequisites are lint-checked.
    pub stress_cases: Vec<StressCase>,
}

/// Internally tagged by `case` so each entry reads as
/// `{case: same_name_collision, people: [P04, P05]}`.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(tag = "case", rename_all = "snake_case", deny_unknown_fields)]
pub enum StressCase {
    /// Transactional receipt sent via an ESP with a marketing footer:
    /// headers will scream newsletter, truth says transactional.
    EspReceiptMarketingFooter { email: String },
    /// Three emails from one notifications@ address whose classes differ
    /// (receipt / mention / digest); only body verbs differ.
    SameSenderDivergentVerbs { emails: Vec<String> },
    /// OOO autoreply on a personal thread: Auto-Submitted headers, human
    /// sender, class automated.
    HumanOooAutoreply { email: String },
    /// A human posting to a mailing list: full List-* set, human author.
    HumanMailingListPost { email: String },
    /// DSN bounce wrapping a newsletter payload: classify the wrapper.
    DsnBounceWrapper { email: String },
    /// Two distinct people sharing a display name.
    SameNameCollision { people: Vec<String> },
    /// A thread written entirely in French.
    FrenchThread { thread: String },
}
