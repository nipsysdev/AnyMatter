pub mod census;
pub mod client;
pub mod discovery;
pub mod doorcheck;
pub mod expand;
pub mod expected;
pub mod format;
pub mod generate;
pub mod glm;
pub mod jsoncmd;
pub mod lint;
pub mod lookup;
pub mod manifest;
pub mod model_door;
pub mod realify;
pub mod record;
pub mod render;
pub mod run_card;
pub mod run_events;
pub mod schema;
pub mod score;
pub mod setup_cli;

use schema::World;

/// Parse a world file from YAML (the authoring format). Strict parsing
/// (deny_unknown_fields on every struct) makes schema typos lint errors
/// instead of silent extra keys.
pub fn parse_world(yaml: &str) -> Result<World, serde_yaml_ng::Error> {
    serde_yaml_ng::from_str(yaml)
}

/// Parse a world file from JSON. The schema is format-agnostic; JSON is
/// the machine-generated path (tools emitting worlds programmatically).
pub fn parse_world_json(json: &str) -> Result<World, serde_json::Error> {
    serde_json::from_str(json)
}
