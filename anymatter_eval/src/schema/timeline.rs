#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    #[serde(default)]
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub date: chrono::NaiveDate,
    pub description: String,
    /// Optional snake_case anchor key the email spec cards reference.
    pub key: Option<String>,
}
