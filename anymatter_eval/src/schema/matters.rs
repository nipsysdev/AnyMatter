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
    /// How strongly the member emails anchor this matter; assigned by
    /// the evidence dial over the final matters, with strict-count
    /// matters always fully evidenced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_profile: Option<EvidenceProfile>,
}

/// Per-matter anchoring profile (docs/style-guide-realism.md §2):
/// shares of matters fully evidenced / loose / nearly mute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceProfile {
    FullyEvidenced,
    Loose,
    NearlyMute,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct MatterEmail {
    pub email: String,
    #[serde(default)]
    pub primary: bool,
}
