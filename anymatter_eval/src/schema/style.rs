use std::collections::BTreeMap;

/// Corpus-level style targets; per-email slots are sampled against these
/// and the lint checks the sampled aggregate stays near the targets.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Style {
    /// Bucket keys are "lo-hi" inclusive word ranges, e.g. "40-80".
    pub length_histogram: BTreeMap<String, f64>,
    pub formality: BTreeMap<String, f64>,
    /// Enumeration fallback for greeting/signoff assignment when the
    /// weight maps are empty (uniform over the non-FR families).
    pub greeting_families: Vec<String>,
    pub signoff_families: Vec<String>,
    /// EN personal-mail family weights (keys must appear in the
    /// matching families list); sum 1.0. Empty means fall back to the
    /// uniform family lists. Absent fields never serialize, so a
    /// pre-v2 world keeps its exact serialized form (world_hash
    /// stability for the frozen corpus).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub greeting_weights: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signoff_weights: BTreeMap<String, f64>,
    /// Subject-shape shares over original human mail; keys are one of
    /// empty, le_2_words, words_3_5, words_6_plus; sum 1.0.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subject_shapes: BTreeMap<String, f64>,
    pub typo_rate: f64,
}
