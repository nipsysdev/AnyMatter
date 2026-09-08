use std::collections::BTreeMap;

/// Corpus-level style targets; per-email slots are sampled against these
/// and the lint checks the sampled aggregate stays near the targets.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Style {
    /// Bucket keys are "lo-hi" inclusive word ranges, e.g. "40-80".
    pub length_histogram: BTreeMap<String, f64>,
    pub formality: BTreeMap<String, f64>,
    pub greeting_families: Vec<String>,
    pub signoff_families: Vec<String>,
    pub typo_rate: f64,
}
