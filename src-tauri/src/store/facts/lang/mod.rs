//! The language seam: every language- and script-dependent judgment
//! used by fact mining lives behind [`LanguageKit`]. The mining core
//! owns only structure and arithmetic — line shapes, sighting
//! weights, promotion thresholds — while a kit supplies the words:
//! which greeting cues count, what a person's name looks like, which
//! lines are reply noise.
//!
//! Kits are provenance-stamped: [`LanguageKit::id`] flows into the
//! mining layer's model_id, so each kit's facts supersede only their
//! own rows. Changing a kit's judgments means changing its id — a kit
//! swap is a version bump that re-derives, never a silent change of
//! meaning.

mod english;
mod french;
mod lexicon;

use english::EnglishKit;
use french::FrenchKit;

/// One language's judgments over raw message text — the extension
/// seam for language- and script-dependent mining decisions (CJK
/// tokenization, honorific suffixes, name-shape conventions all
/// belong here, never in the mining core).
///
/// PURITY CONTRACT: implementations are deterministic and pure.
/// Arguments are plain strings, answers are plain judged values
/// (names, booleans); no I/O, no store access, no clocks, no
/// randomness — identical input yields identical output on every
/// call. Anything beyond strings-in, judgment-out is out of
/// contract. This is the load-bearing assumption for any future
/// sandboxed implementation (WASM, subprocess).
pub(crate) trait LanguageKit: Send + Sync {
    /// Stable provenance id of this kit's judgment set; it flows into
    /// the mining layer's model_id stamp, so each kit's facts
    /// supersede only rows derived under the same id. Changing
    /// judgments requires changing the id.
    fn id(&self) -> &'static str;

    /// Strip reply/forward noise lines and '>' quoting from a
    /// display-name field, leaving the name (empty when nothing
    /// name-like remains).
    fn clean_sender_display_name(&self, raw: &str) -> String;

    /// Every script opinion about whether `name` can be a person's
    /// name at `address`: token shape, capitalization, particles,
    /// honorifics, and local-part/domain echo rejection.
    fn person_name_plausible(&self, name: &str, address: &str) -> bool;

    /// The greeted name from a first-body salutation line, or None
    /// when the line greets no one extractable.
    fn salutation_name(&self, line: &str, address: &str) -> Option<String>;

    /// The sender's name from a body tail: `tail_lines` are the last
    /// non-empty, non-'>'-quoted lines in order (the core caps the
    /// window); the kit locates its own sign-off region within them
    /// and returns the first person-shaped name that region bounds,
    /// or None.
    fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String>;
}

const FR_EN_ID: &str = "builtin-fr-en-v1";

fn composite_clean(kits: &[&dyn LanguageKit], raw: &str) -> String {
    kits.iter().fold(raw.to_string(), |text, kit| {
        kit.clean_sender_display_name(&text)
    })
}

fn composite_plausible(kits: &[&dyn LanguageKit], name: &str, address: &str) -> bool {
    kits.iter()
        .all(|kit| kit.person_name_plausible(name, address))
}

fn composite_salutation(kits: &[&dyn LanguageKit], line: &str, address: &str) -> Option<String> {
    kits.iter()
        .filter_map(|kit| kit.salutation_name(line, address))
        .find(|name| composite_plausible(kits, name, address))
}

fn composite_signature(
    kits: &[&dyn LanguageKit],
    tail_lines: &[&str],
    address: &str,
) -> Option<String> {
    kits.iter()
        .filter_map(|kit| kit.signature_name(tail_lines, address))
        .find(|name| composite_plausible(kits, name, address))
}

/// Several kits judged as one. Each member still answers per its own
/// lexicon; the composite merges those answers under one provenance
/// id, so its facts supersede as a single judgment set.
pub(crate) struct MultiKit {
    kits: Vec<Box<dyn LanguageKit>>,
    id: &'static str,
}

impl MultiKit {
    /// The builtin French/English composite.
    pub(crate) fn fr_en() -> Self {
        MultiKit {
            kits: vec![Box::new(FrenchKit), Box::new(EnglishKit)],
            id: FR_EN_ID,
        }
    }

    fn refs(&self) -> Vec<&dyn LanguageKit> {
        self.kits.iter().map(|kit| &**kit).collect()
    }
}

impl LanguageKit for MultiKit {
    fn id(&self) -> &'static str {
        self.id
    }

    /// Sequential application: each kit strips the reply/forward
    /// noise lines it knows from whatever the previous kit kept — the
    /// union of the kits' line filters.
    fn clean_sender_display_name(&self, raw: &str) -> String {
        composite_clean(&self.refs(), raw)
    }

    /// Unanimity: the name is plausible only when every kit's
    /// shape, particle, honorific, and echo judgments accept it.
    fn person_name_plausible(&self, name: &str, address: &str) -> bool {
        composite_plausible(&self.refs(), name, address)
    }

    /// The first kit's proposal is kept only when every kit finds the
    /// proposed name plausible; a single kit's honorific or echo
    /// rejection vetoes it and the next kit's proposal is tried.
    fn salutation_name(&self, line: &str, address: &str) -> Option<String> {
        composite_salutation(&self.refs(), line, address)
    }

    /// The same cross-kit veto as [`MultiKit::salutation_name`], over
    /// the kits' signature proposals.
    fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String> {
        composite_signature(&self.refs(), tail_lines, address)
    }
}

/// The builtin French/English composite as a fixed two-kit stack: the
/// same judgments as [`MultiKit::fr_en`] with no runtime assembly.
pub(crate) struct FrEnKit;

impl LanguageKit for FrEnKit {
    fn id(&self) -> &'static str {
        FR_EN_ID
    }

    fn clean_sender_display_name(&self, raw: &str) -> String {
        composite_clean(&[&FrenchKit, &EnglishKit], raw)
    }

    fn person_name_plausible(&self, name: &str, address: &str) -> bool {
        composite_plausible(&[&FrenchKit, &EnglishKit], name, address)
    }

    fn salutation_name(&self, line: &str, address: &str) -> Option<String> {
        composite_salutation(&[&FrenchKit, &EnglishKit], line, address)
    }

    fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String> {
        composite_signature(&[&FrenchKit, &EnglishKit], tail_lines, address)
    }
}

#[cfg(test)]
mod tests {
    use super::english::EnglishKit;
    use super::french::FrenchKit;
    use super::*;

    #[test]
    fn person_shape_accepts_french_armor() {
        let kit = MultiKit::fr_en();
        for name in [
            "Jean-Pierre",
            "Élodie",
            "Marie-Claire de la Fontaine",
            "Charles d'Artagnan",
            "O'Brien",
        ] {
            assert!(
                kit.person_name_plausible(name, "someone@corp.example"),
                "{name}"
            );
        }
    }

    #[test]
    fn person_shape_rejects_noise() {
        let kit = MultiKit::fr_en();
        for name in [
            "roch dupont",
            "de Roch",
            "Roch dupont@example.test",
            "Jean Pierre/http://x",
            "Http Roch",
            "Team",
            "Monsieur",
            "R",
            "Roch Dupont Fontaine Marie Claire",
            "Roch-Dupont-De-La-Fontaine-Extra-Long",
        ] {
            assert!(
                !kit.person_name_plausible(name, "someone@corp.example"),
                "{name}"
            );
        }
        assert!(
            !kit.person_name_plausible("Roch", "roch@corp.example"),
            "local part"
        );
        assert!(
            !kit.person_name_plausible("Localhost", "a@LOCALHOST"),
            "domain"
        );
    }

    #[test]
    fn quoted_reply_prefixes_are_stripped() {
        let kit = MultiKit::fr_en();
        assert_eq!(kit.clean_sender_display_name("Roch Dupont"), "Roch Dupont");
        assert_eq!(
            kit.clean_sender_display_name("On 1 Jan 2026 Roch wrote:\n"),
            ""
        );
        assert_eq!(
            kit.clean_sender_display_name("Le 1 janvier, Roch a écrit :"),
            ""
        );
        assert_eq!(
            kit.clean_sender_display_name("De : a@x.test\nEnvoyé : hier\nRoch Dupont"),
            "Roch Dupont",
            "multi-line FR forward block"
        );
        assert_eq!(
            kit.clean_sender_display_name("De : a@x.test Envoyé : hier"),
            "",
            "single-line FR forward block"
        );
        assert_eq!(kit.clean_sender_display_name("> Roch Dupont"), "");
    }

    #[test]
    fn salutation_name_extracts_and_filters() {
        let kit = MultiKit::fr_en();
        let addr = "contact@corp.example";
        let extracts = [
            ("Bonjour Roch,", "Roch"),
            ("Salut Roch", "Roch"),
            ("Hi Roch,", "Roch"),
            ("Cher Jean-Pierre,", "Jean-Pierre"),
            ("bonsoir Élodie !", "Élodie"),
        ];
        for (line, expected) in extracts {
            assert_eq!(kit.salutation_name(line, addr).as_deref(), Some(expected));
        }
        for line in [
            "Bonjour Madame,",
            "Bonjour Monsieur Dupont :",
            "Bonjour à tous,",
            "Bonjour,",
            "Voici le dossier.",
        ] {
            assert_eq!(kit.salutation_name(line, addr), None, "{line}");
        }
        assert_eq!(
            kit.salutation_name("Bonjour Roch,", "roch@corp.example"),
            None,
            "the greeted name is the address local part"
        );
    }

    fn is_signoff_cue(line: &str) -> bool {
        FrenchKit::LEXICON.is_signoff_cue(line) || EnglishKit::LEXICON.is_signoff_cue(line)
    }

    #[test]
    fn signoff_cues_match_exact_lines_only() {
        for line in [
            "Cordialement,",
            "Bien à vous !",
            "Best regards,",
            "best",
            "Bien cordialement.",
        ] {
            assert!(is_signoff_cue(line), "{line}");
        }
        for line in ["Merci beaucoup", "Cordialement et merci", "> Cordialement,"] {
            assert!(!is_signoff_cue(line), "{line}");
        }
    }

    #[test]
    fn fr_en_composite_keeps_the_builtin_id() {
        assert_eq!(MultiKit::fr_en().id(), "builtin-fr-en-v1");
        assert_eq!(FrEnKit.id(), MultiKit::fr_en().id());
    }

    /// The runtime-assembled composite and the fixed two-kit stack
    /// are the same judgment set: on a corpus spanning greetings,
    /// sign-offs, honorifics, name shapes, and display-name cleaning,
    /// every method must answer identically.
    #[test]
    fn multi_kit_fr_en_and_frenkit_agree_on_every_judgment() {
        let multi = MultiKit::fr_en();
        let fixed = FrEnKit;
        let addr = "contact@corp.example";
        for line in [
            "Bonjour Roch,",
            "Salut Élodie !",
            "Hi Marie,",
            "Cher Jean-Pierre,",
            "Dear Madame,",
            "Bonjour,",
            "Bonjour à tous,",
            "Voici le dossier.",
        ] {
            assert_eq!(
                multi.salutation_name(line, addr),
                fixed.salutation_name(line, addr),
                "salutation_name disagrees on {line:?}"
            );
        }
        for tail in [
            vec!["Cordialement,", "Roch Dupont"],
            vec!["Best regards,", "Marie Dupont"],
        ] {
            assert_eq!(
                multi.signature_name(&tail, addr),
                fixed.signature_name(&tail, addr),
                "signature_name disagrees on {tail:?}"
            );
        }
        for name in [
            "Roch Dupont",
            "Marie-Claire de la Fontaine",
            "roch dupont",
            "Monsieur",
            "Team",
        ] {
            assert_eq!(
                multi.person_name_plausible(name, addr),
                fixed.person_name_plausible(name, addr),
                "person_name_plausible disagrees on {name:?}"
            );
        }
        for raw in [
            "Roch Dupont",
            "On 1 Jan 2026 Roch wrote:\n",
            "De : a@x.test\nEnvoyé : hier\nRoch Dupont",
            "> Roch Dupont",
        ] {
            assert_eq!(
                multi.clean_sender_display_name(raw),
                fixed.clean_sender_display_name(raw),
                "clean_sender_display_name disagrees on {raw:?}"
            );
        }
    }

    #[test]
    fn cross_kit_veto_rejects_the_other_kits_honorifics() {
        let kit = MultiKit::fr_en();
        let addr = "contact@corp.example";
        assert_eq!(kit.salutation_name("Dear Madame,", addr), None);
        assert_eq!(
            kit.salutation_name("Dear tous,", addr),
            None,
            "English proposes 'tous', French's honorific blacklist vetoes it"
        );
    }

    struct AlphaKit;
    struct BetaKit;

    impl LanguageKit for AlphaKit {
        fn id(&self) -> &'static str {
            "stub-alpha-v1"
        }

        fn clean_sender_display_name(&self, raw: &str) -> String {
            raw.to_string()
        }

        fn person_name_plausible(&self, name: &str, _address: &str) -> bool {
            name != "Alpha"
        }

        fn salutation_name(&self, _line: &str, _address: &str) -> Option<String> {
            Some("Alpha".to_string())
        }

        fn signature_name(&self, _tail_lines: &[&str], _address: &str) -> Option<String> {
            Some("Alpha".to_string())
        }
    }

    impl LanguageKit for BetaKit {
        fn id(&self) -> &'static str {
            "stub-beta-v1"
        }

        fn clean_sender_display_name(&self, raw: &str) -> String {
            raw.to_string()
        }

        fn person_name_plausible(&self, _name: &str, _address: &str) -> bool {
            true
        }

        fn salutation_name(&self, _line: &str, _address: &str) -> Option<String> {
            Some("Beta".to_string())
        }

        fn signature_name(&self, _tail_lines: &[&str], _address: &str) -> Option<String> {
            Some("Beta".to_string())
        }
    }

    #[test]
    fn multi_kit_takes_the_first_proposal_every_kit_accepts() {
        let kit = MultiKit {
            kits: vec![Box::new(AlphaKit), Box::new(BetaKit)],
            id: "stub-multi-v1",
        };
        let addr = "any@corp.example";
        assert_eq!(
            kit.salutation_name("Whatever,", addr).as_deref(),
            Some("Beta"),
            "Alpha's proposal is vetoed, Beta's survives"
        );
        assert_eq!(
            kit.signature_name(&["Whatever,"], addr).as_deref(),
            Some("Beta")
        );
        assert!(!kit.person_name_plausible("Alpha", addr));
        assert!(kit.person_name_plausible("Beta", addr));
        assert_eq!(kit.clean_sender_display_name("Roch Dupont"), "Roch Dupont");
    }
}
