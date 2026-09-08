use std::collections::BTreeMap;

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub id: String,
    pub question: String,
    pub lookup: Lookup,
    pub tie_break: TieBreak,
    /// Optional field->type map describing the expected answer shape for
    /// downstream scoring; keys must be a subset of the final project
    /// step's fields.
    #[serde(default)]
    pub answer_shape: Option<BTreeMap<String, String>>,
    /// The lookup names a trap entity: the correct behavior is to
    /// REFUSE the confident answer the lookup would tempt. Scorers
    /// treat extraction of the named entity as a false positive.
    #[serde(default)]
    pub expected_refusal: bool,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    pub steps: Vec<LookupStep>,
}

/// Closed lookup DSL executed against the manifest at scoring time.
/// Internally tagged by `op`; the set is intentionally small so the
/// scorer can execute every step deterministically.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum LookupStep {
    ResolveAlias {
        form: String,
    },
    Project {
        fields: Vec<ProjectField>,
    },
    SenderOf {
        email: String,
    },
    EmailsOfMatter {
        matter: String,
    },
    ThreadsOfMatter {
        matter: String,
    },
    ValueAt {
        thread: String,
        key: String,
        position: usize,
    },
    Count,
    FirstByDate,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectField {
    Name,
    Organization,
    Role,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct TieBreak {
    pub rule: TieBreakRule,
    /// Required when rule == explicit.
    pub entity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TieBreakRule {
    None,
    EarliestEmail,
    ByVolume,
    Explicit,
}
