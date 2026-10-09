use super::ZoneId;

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
    /// Meeting window in the organizer's local time ("HH:MM"),
    /// present only on events minted for calendar mail. The single
    /// source both the invitation prose and the DTSTART/DTEND
    /// derivation consume, so stated and machine times agree by
    /// construction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneId>,
}
