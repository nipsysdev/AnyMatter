use super::spec::BodyEnvelope;

const ENVELOPE_FIELDS: &[&str] = &["subject", "body", "signature"];

/// Parse one model response into a BodyEnvelope. Strict: exactly the
/// three envelope fields, signature a string or null, and every error
/// names the offending field so a repair round can quote it back.
pub fn parse_envelope(raw: &str) -> Result<BodyEnvelope, String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|err| format!("invalid JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "the response is not a JSON object".to_string())?;
    for key in object.keys() {
        if !ENVELOPE_FIELDS.contains(&key.as_str()) {
            return Err(format!(
                "unexpected field '{key}' (only subject, body, signature are allowed)"
            ));
        }
    }
    let string_field = |name: &str| -> Result<String, String> {
        object
            .get(name)
            .ok_or_else(|| format!("missing required field '{name}'"))?
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("field '{name}' must be a string"))
    };
    let signature = match object.get("signature") {
        None => return Err("missing required field 'signature'".to_string()),
        Some(serde_json::Value::Null) => None,
        Some(value) => value
            .as_str()
            .map(|signature| Some(signature.to_string()))
            .ok_or_else(|| "field 'signature' must be a string or null".to_string())?,
    };
    Ok(BodyEnvelope {
        subject: string_field("subject")?,
        body: string_field("body")?,
        signature,
    })
}
