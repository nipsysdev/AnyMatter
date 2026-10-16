use super::html::HtmlShape;
use super::ZoneId;

#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cast {
    pub people: Vec<Person>,
    pub organizations: Vec<Organization>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Person {
    pub id: String,
    pub canonical: Canonical,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<Alias>,
    pub persona: Option<String>,
    pub collision_group: Option<String>,
    #[serde(default)]
    pub trap: bool,
    #[serde(default)]
    pub appears_in: Vec<String>,
    /// Home timezone driving this sender's local sending window.
    /// Absent = the dense local default (America/Montreal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneId>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Organization {
    pub id: String,
    pub name: String,
    pub domain: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub aliases: Vec<Alias>,
    /// Home timezone of the organization's sending infrastructure.
    /// Absent = the dense local default (America/Montreal).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneId>,
    /// Per-sender HTML dressing config (story #151 D1): the family and
    /// shape this org's machine mail renders as at emission. Absent =
    /// the org's mail stays plain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_shape: Option<HtmlShape>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Canonical {
    pub name: String,
    pub organization: Option<String>,
    pub role: Option<String>,
}

/// One exact surface form of an entity. `emails` lists the emails where
/// this form MUST appear (the generation spec card pins it); empty means
/// the form is available but unpinned.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Alias {
    pub form: String,
    pub kind: AliasKind,
    #[serde(default)]
    pub emails: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AliasKind {
    DisplayName,
    Nickname,
    Formal,
    Initials,
    SharedSurname,
    Typo,
}
