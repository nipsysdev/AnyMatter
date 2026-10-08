/// Per-persona voice traits shared by the skeleton and the prompt
/// layer: the punctuation fingerprint a persona carries in every mail
/// it sends, picked deterministically from the persona id so re-running
/// synthesis never reshuffles anyone's voice.
const FINGERPRINT_CLASSES: [&str; 4] = [
    "exclamatory",
    "inquisitive",
    "plain_declarative",
    "parenthetical",
];

pub(crate) fn persona_voice_fingerprint(persona_id: &str) -> &'static str {
    FINGERPRINT_CLASSES[(super::hash_seed(persona_id) % FINGERPRINT_CLASSES.len() as u64) as usize]
}

/// The short natural instruction a prompt renders for a fingerprint
/// class; unknown classes degrade to the plainest voice.
pub(crate) fn fingerprint_instruction(class: &str) -> &'static str {
    match class {
        "exclamatory" => "this sender uses exclamation marks freely",
        "inquisitive" => "asks lots of short questions",
        "plain_declarative" => "flat declarative sentences, no exclamations",
        "parenthetical" => "adds short parenthetical asides",
        _ => "plain declarative sentences",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_reaches_every_class() {
        let mut seen = std::collections::HashSet::new();
        for index in 0..200 {
            let id = format!("PER{index:03}");
            let fingerprint = persona_voice_fingerprint(&id);
            assert_eq!(fingerprint, persona_voice_fingerprint(&id));
            assert!(
                FINGERPRINT_CLASSES.contains(&fingerprint),
                "{fingerprint} is not a declared class"
            );
            seen.insert(fingerprint);
        }
        assert_eq!(
            seen.len(),
            FINGERPRINT_CLASSES.len(),
            "every fingerprint class appears across the persona ids"
        );
    }
}
