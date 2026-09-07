pub mod lint;
pub mod schema;

use schema::World;

/// Parse a world file. Serde errors carry best-available location info;
/// strict parsing (deny_unknown_fields on every struct) makes schema
/// typos lint errors instead of silent extra keys.
pub fn parse_world(yaml: &str) -> Result<World, serde_yaml_ng::Error> {
    serde_yaml_ng::from_str(yaml)
}
