//! The French kit: French greeting and sign-off lexicon over the
//! shared Latin-script machinery.

use super::lexicon::{Lexicon, ReplyPrefixRule, LATIN_PARTICLES};
use super::LanguageKit;

pub(crate) struct FrenchKit;

impl FrenchKit {
    pub(crate) const LEXICON: Lexicon = Lexicon {
        salutation_cues: &[
            "bonjour", "bonsoir", "salut", "coucou", "cher", "chère", "chers", "chères",
        ],
        signoff_cues: &[
            "cordialement",
            "bien cordialement",
            "bien à vous",
            "bonne journée",
            "amitiés",
            "bises",
        ],
        honorifics: &[
            "madame",
            "monsieur",
            "messieurs",
            "équipe",
            "tous",
            "à tous",
            "tous les deux",
            "mme",
            "dr",
        ],
        particles: LATIN_PARTICLES,
        reply_prefix_rules: &[
            ReplyPrefixRule {
                prefix: "le ",
                contains_any: &["a écrit", "a ecrit"],
            },
            ReplyPrefixRule {
                prefix: "de :",
                contains_any: &[],
            },
            ReplyPrefixRule {
                prefix: "de:",
                contains_any: &[],
            },
            ReplyPrefixRule {
                prefix: "envoyé :",
                contains_any: &[],
            },
            ReplyPrefixRule {
                prefix: "envoyé:",
                contains_any: &[],
            },
            ReplyPrefixRule {
                prefix: "envoyé ",
                contains_any: &[],
            },
        ],
    };
}

impl LanguageKit for FrenchKit {
    fn id(&self) -> &'static str {
        "fr-v1"
    }

    fn clean_sender_display_name(&self, raw: &str) -> String {
        Self::LEXICON.clean_sender_display_name(raw)
    }

    fn person_name_plausible(&self, name: &str, address: &str) -> bool {
        Self::LEXICON.person_name_plausible(name, address)
    }

    fn salutation_name(&self, line: &str, address: &str) -> Option<String> {
        Self::LEXICON.salutation_name(line, address)
    }

    fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String> {
        Self::LEXICON.signature_name(tail_lines, address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_kit_reads_french_not_english() {
        let kit = FrenchKit;
        let addr = "contact@corp.example";
        assert_eq!(
            kit.salutation_name("Bonjour Rollo,", addr).as_deref(),
            Some("Rollo")
        );
        assert_eq!(
            kit.signature_name(&["Cordialement", "Rollo Dupont"], addr)
                .as_deref(),
            Some("Rollo Dupont")
        );
        assert_eq!(
            kit.clean_sender_display_name("Le 1 janvier, Rollo a écrit :"),
            ""
        );
        assert_eq!(kit.salutation_name("Hello Rollo,", addr), None);
        assert_eq!(kit.signature_name(&["Best,", "Rollo Dupont"], addr), None);
        assert!(!kit
            .clean_sender_display_name("On 1 Jan 2026 Rollo wrote:")
            .is_empty());
    }
}
