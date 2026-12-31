use unicode_normalization::UnicodeNormalization;

const ELISION_ARTICLES: [&str; 13] = [
    "jusqu", "lorsqu", "puisqu", "quoiqu", "qu", "c", "d", "j", "l", "m", "n", "s", "t",
];

const CURRENCY_SYMBOLS: [char; 9] = ['$', '€', '£', '¥', '₹', '₩', '₽', '₿', '¢'];

pub(crate) fn normalize_search_text(text: &str) -> String {
    let composed: String = text.nfc().collect();
    let ascii_apostrophes = composed.replace(['\u{2018}', '\u{2019}'], "'");
    let lowered = ascii_apostrophes.to_lowercase();
    let ligatures_folded = lowered.replace('œ', "oe").replace('æ', "ae");
    let unaccented = fold_accents(&ligatures_folded);
    let elision_stripped = strip_elision_articles(&unaccented);
    fold_numbers_and_punctuation(&elision_stripped)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn fold_accents(text: &str) -> String {
    text.nfd().filter(|c| !is_diacritic(*c)).collect()
}

fn is_diacritic(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F) || matches!(c as u32, 0x1AB0..=0x1AFF)
}

fn strip_elision_articles(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    let mut at_word_start = true;
    while let Some((index, c)) = chars.next() {
        let article_length = at_word_start
            .then(|| {
                ELISION_ARTICLES.iter().find_map(|article| {
                    text[index..]
                        .strip_prefix(article)?
                        .strip_prefix('\'')
                        .map(|_| article.chars().count() + 1)
                })
            })
            .flatten();
        match article_length {
            Some(length) => {
                for _ in 1..length {
                    chars.next();
                }
                out.push(' ');
                at_word_start = false;
            }
            None => {
                out.push(c);
                at_word_start = !c.is_alphanumeric();
            }
        }
    }
    out
}

fn fold_numbers_and_punctuation(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (index, c) in chars.iter().enumerate() {
        if c.is_alphanumeric() || CURRENCY_SYMBOLS.contains(c) {
            out.push(*c);
            continue;
        }
        let digit_before = index > 0 && chars[index - 1].is_ascii_digit();
        let digits_after = chars[index + 1..]
            .iter()
            .take_while(|d| d.is_ascii_digit())
            .count();
        if matches!(c, '.' | ',') && digit_before && digits_after > 0 {
            if digits_after == 3 {
                continue;
            }
            out.push('.');
            continue;
        }
        // Only a three-digit group reads as the French thousands grouping.
        if matches!(c, ' ' | '\u{00A0}' | '\u{202F}') && digit_before && digits_after == 3 {
            continue;
        }
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::normalize_search_text;

    fn assert_normalization(input: &str, expected: &str) {
        let actual = normalize_search_text(input);
        assert_eq!(actual, expected, "{input:?} normalizes to {actual:?}");
    }

    #[test]
    fn uppercase_input_emerges_lowercase() {
        assert_normalization("REUNION DU CONSEIL", "reunion du conseil");
        assert_normalization("Réponse URGENTE", "reponse urgente");
    }

    #[test]
    fn typographic_apostrophes_fold_before_elision_stripping() {
        assert_normalization("L’élève d’Émile", "eleve emile");
        assert_normalization("l‘idée du jour", "idee du jour");
    }

    #[test]
    fn accents_and_ligatures_fold_to_base_letters() {
        assert_normalization("déjà vérifié à côté du café", "deja verifie a cote du cafe");
        assert_normalization("œuvre au cœur du nœud", "oeuvre au coeur du noeud");
        assert_normalization("un café latte at the façade", "un cafe latte at the facade");
    }

    #[test]
    fn every_elision_article_drops_before_an_apostrophe() {
        let cases = [
            ("l'avocat", "avocat"),
            ("d'une", "une"),
            ("j'ai", "ai"),
            ("n'est", "est"),
            ("qu'il", "il"),
            ("s'il", "il"),
            ("c'est", "est"),
            ("m'appelle", "appelle"),
            ("t'as", "as"),
            ("jusqu'au", "au"),
            ("lorsqu'un", "un"),
            ("puisqu'elle", "elle"),
            ("quoiqu'il", "il"),
        ];
        for (input, expected) in cases {
            assert_normalization(input, expected);
        }
    }

    #[test]
    fn words_that_merely_start_with_article_letters_stay_whole() {
        let cases = [
            ("livre", "livre"),
            ("quête", "quete"),
            ("nord", "nord"),
            ("sud", "sud"),
            ("cet avis", "cet avis"),
        ];
        for (input, expected) in cases {
            assert_normalization(input, expected);
        }
    }

    #[test]
    fn hyphens_and_dashes_split_words() {
        assert_normalization("Dupont-Durand", "dupont durand");
        assert_normalization("rendez-vous", "rendez vous");
        assert_normalization("entre 3–5 personnes", "entre 3 5 personnes");
        assert_normalization("urgent—réponse demandée", "urgent reponse demandee");
    }

    #[test]
    fn digit_group_separators_drop_and_decimals_become_periods() {
        let cases = [
            ("1 200 €", "1200 €"),
            ("1\u{00A0}200 €", "1200 €"),
            ("1\u{202F}200 €", "1200 €"),
            ("1,200", "1200"),
            ("1.200,50", "1200.50"),
        ];
        for (input, expected) in cases {
            assert_normalization(input, expected);
        }
    }

    #[test]
    fn a_dot_or_comma_before_exactly_three_digits_reads_as_a_thousands_separator() {
        assert_normalization("1.200", "1200");
        assert_normalization("2,500 pages", "2500 pages");
        assert_normalization("1.5 Go", "1.5 go");
        assert_normalization("3.14159 radians", "3.14159 radians");
        assert_normalization("2,5 cm", "2.5 cm");
    }

    #[test]
    fn punctuation_becomes_token_separators() {
        assert_normalization("Prix : 50 %, à payer.", "prix 50 a payer");
        assert_normalization("facture (finale) !", "facture finale");
    }

    #[test]
    fn digit_group_separators_fold_only_before_exactly_three_digits() {
        let cases = [
            ("1 200", "1200"),
            ("12 400,00 $", "12400.00 $"),
            ("1 200 000", "1200000"),
            ("10 30", "10 30"),
            ("N° 2026-03-14", "n 2026 03 14"),
            ("entre 3–5 personnes", "entre 3 5 personnes"),
        ];
        for (input, expected) in cases {
            assert_normalization(input, expected);
        }
    }

    #[test]
    fn normalizing_a_normalized_copy_changes_nothing() {
        let corpus = [
            "l'avocat d'une société jusqu'au 12 400,00 $",
            "1.200,50 € pour un café à côté",
            "The project's 2027 budget ($1,200,000) covers 3.5 FTEs.",
            "Dupont-Durand — rendez-vous lorsqu'il sera là",
            "N° 2026-03-14",
            "Rendez-vous à 10:30",
            "entre 3–5 personnes",
            "1 200 000",
        ];
        for text in corpus {
            let once = normalize_search_text(text);
            let twice = normalize_search_text(&once);
            assert_eq!(once, twice, "{once:?} is a fixed point");
        }
    }

    #[test]
    fn an_english_sentence_passes_through_with_normalization_only() {
        assert_normalization(
            "The project's 2027 budget ($1,200,000) covers 3.5 FTEs.",
            "the project s 2027 budget $1200000 covers 3.5 ftes",
        );
    }
}
