/// A concrete dossier: facts and writing samples hold the voice. No trait
/// adjectives — they drift under generation; samples do not.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Persona {
    pub id: String,
    pub facts: Vec<String>,
    #[serde(default)]
    pub relationships: Vec<Relationship>,
    pub writing_samples: Vec<String>,
}

#[derive(Debug, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    pub with: String,
    pub label: String,
}
