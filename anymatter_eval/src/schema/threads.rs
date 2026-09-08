#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Thread {
    pub id: String,
    pub kind: ThreadKind,
    /// Exact subject line; required for subject_collision (both sides pin
    /// the identical string).
    pub subject_pinned: Option<String>,
    /// The other thread of a subject_collision pair; mutual.
    pub collides_with: Option<String>,
    /// Email ids ordered by date ascending; index = thread position.
    pub emails: Vec<String>,
    /// Required iff kind != singleton; exactly one entry per non-root email.
    pub structure: Option<Vec<StructureEdge>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    Singleton,
    Chain,
    Fork,
    Broken,
    SubjectCollision,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct StructureEdge {
    pub email: String,
    pub parent: String,
    /// Simulate header loss: the truth keeps the parent link but the
    /// References header is omitted downstream.
    #[serde(default)]
    pub omit_references: bool,
}
