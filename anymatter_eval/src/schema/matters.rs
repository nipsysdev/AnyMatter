#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Matter {
    pub id: String,
    pub name: String,
    pub summary: String,
    /// Many-to-many: one email may inform several matters.
    pub emails: Vec<MatterEmail>,
    /// Denormalized matter_threads; the lint checks each listed thread
    /// contains at least one email of this matter.
    #[serde(default)]
    pub threads: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct MatterEmail {
    pub email: String,
    #[serde(default)]
    pub primary: bool,
}
