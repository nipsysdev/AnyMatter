//! The English kit: English greeting and sign-off lexicon over the
//! shared Latin-script machinery.

use super::lexicon::{Lexicon, ReplyPrefixRule, LATIN_PARTICLES};
use super::LanguageKit;

pub(crate) struct EnglishKit;

impl EnglishKit {
    pub(crate) const LEXICON: Lexicon = Lexicon {
        salutation_cues: &["hello", "hey", "hi", "dear"],
        signoff_cues: &[
            "best",
            "best regards",
            "regards",
            "thanks",
            "cheers",
            "sincerely",
            "warm regards",
        ],
        honorifics: &["sir", "madam", "madame", "team", "all", "both", "mr", "dr"],
        particles: LATIN_PARTICLES,
        reply_prefix_rules: &[ReplyPrefixRule {
            prefix: "on ",
            contains_any: &["wrote"],
        }],
    };
}

impl LanguageKit for EnglishKit {
    fn id(&self) -> &'static str {
        "en-v1"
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
    fn english_kit_reads_english_not_french() {
        let kit = EnglishKit;
        let addr = "contact@corp.example";
        assert_eq!(
            kit.salutation_name("Hello Roch,", addr).as_deref(),
            Some("Roch")
        );
        assert_eq!(
            kit.signature_name(&["Best,", "Roch Dupont"], addr)
                .as_deref(),
            Some("Roch Dupont")
        );
        assert_eq!(
            kit.clean_sender_display_name("On 1 Jan 2026 Roch wrote:"),
            ""
        );
        assert_eq!(kit.salutation_name("Bonjour Roch,", addr), None);
        assert_eq!(
            kit.signature_name(&["Cordialement", "Roch Dupont"], addr),
            None
        );
        assert!(!kit
            .clean_sender_display_name("Le 1 janvier, Roch a écrit :")
            .is_empty());
    }
}
