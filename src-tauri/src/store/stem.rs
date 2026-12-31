use std::sync::OnceLock;

use rust_stemmers::{Algorithm, Stemmer};

use crate::store::normalize::normalize_search_text;

fn stemmer() -> &'static Stemmer {
    static STEMMER: OnceLock<Stemmer> = OnceLock::new();
    STEMMER.get_or_init(|| Stemmer::create(Algorithm::French))
}

pub(crate) fn stem_tokens(normalized_text: &str) -> String {
    normalized_text
        .split_whitespace()
        .map(|token| stemmer().stem(token).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The twin-text pipeline: normalize, then stem.
pub(crate) fn stem_normalized(text: &str) -> String {
    stem_tokens(&normalize_search_text(text))
}

#[cfg(test)]
mod tests {
    use super::stem_tokens;
    use crate::store::normalize::normalize_search_text;

    #[test]
    fn french_plural_and_derived_forms_collapse_to_one_stem() {
        let cases = [
            ("facture", "factur"),
            ("factures", "factur"),
            ("facturer", "factur"),
            ("contrats", "contrat"),
            ("marches", "march"),
            ("annees", "anne"),
            ("paiements", "pai"),
            ("demandes", "demand"),
            ("prochaine", "prochain"),
        ];
        for (word, stem) in cases {
            assert_eq!(stem_tokens(word), stem, "{word} stems");
        }
        assert_eq!(
            stem_tokens("facture factures contrats paiements"),
            "factur factur contrat pai",
            "a query built of inflected forms lands on the index's stems"
        );
    }

    #[test]
    fn pairs_the_french_algorithm_keeps_apart() {
        assert_eq!(stem_tokens("travail"), "travail");
        assert_eq!(stem_tokens("travaux"), "traval");
        assert_ne!(
            stem_tokens("travail"),
            stem_tokens("travaux"),
            "the -aux to -al fold does not reach travail"
        );
        assert_eq!(stem_tokens("demandent"), "demandent");
        assert_ne!(
            stem_tokens("demande"),
            stem_tokens("demandent"),
            "-ent verb forms keep their tail"
        );
    }

    #[test]
    fn english_tokens_through_the_french_stemmer() {
        let cases = [
            ("invoice", "invoic"),
            ("invoices", "invoic"),
            ("meetings", "meeting"),
            ("budgets", "budget"),
            ("projects", "project"),
            ("contracts", "contract"),
            ("payments", "payment"),
            ("quarterly", "quarterly"),
            ("attached", "attached"),
            ("regards", "regard"),
            ("please", "pleas"),
            ("update", "updat"),
        ];
        for (word, stem) in cases {
            assert_eq!(stem_tokens(word), stem, "english token {word}");
        }
    }

    #[test]
    fn stemmed_text_stays_a_normalize_search_text_fixed_point() {
        let corpus = [
            "La facture s'élève à 1 250,50 € pour l'œuvre commandée.",
            "The quarterly budget covers three invoices.",
            "Réunion du conseil l'année prochaine.",
        ];
        for text in corpus {
            let stemmed = stem_tokens(&normalize_search_text(text));
            assert_eq!(
                normalize_search_text(&stemmed),
                stemmed,
                "{stemmed:?} is a fixed point"
            );
        }
        assert_eq!(
            stem_tokens(&normalize_search_text(
                "Voici les factures du dernier trimestre pour le projet alpha."
            )),
            "voic le factur du derni trimestr pour le projet alpha",
            "the import and query pipeline's literal output"
        );
    }
}
