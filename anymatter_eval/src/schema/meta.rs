#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Meta {
    pub scenario_id: String,
    pub title: String,
    pub seed: u64,
    pub span: Span,
    pub calibration: Calibration,
    /// Fixed taxonomy; the lint asserts the exact list and order.
    pub taxonomy: Vec<String>,
    /// Fixed flag set; the lint asserts the exact list and order.
    pub flags: Vec<String>,
    /// The fictional brand stamping the receiver trace layer
    /// (`mx.<brand>.example`, `submission.<brand>.example`). Absent
    /// means the stable default provider, so every world authored
    /// before the seam exists keeps its existing trace branding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_provider: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Span {
    pub start: chrono::NaiveDate,
    pub end: chrono::NaiveDate,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Range {
    pub min: f64,
    pub max: f64,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    pub automated_share: Range,
    pub top10_sender_share: Range,
    pub senders_appearing_once: Range,
    pub singleton_thread_share: Range,
    pub min_span_months: u32,
    pub french_thread_min: u32,
    pub per_class_floor: PerClassFloor,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PerClassFloor {
    pub personal: usize,
    pub newsletter: usize,
    pub transactional: usize,
    pub notification: usize,
    pub calendar: usize,
    pub automated: usize,
}
