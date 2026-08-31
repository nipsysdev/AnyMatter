//! The built-in French/English kit: the lexicon and Latin-script name
//! conventions behind [`LanguageKit`] — salutation and sign-off cues,
//! honorifics, name particles, and the reply/forward noise lines mail
//! clients stuff into display-name fields. Entries match on trimmed,
//! case-folded text; the typographic variants are deliberate.

use super::LanguageKit;
use unicode_normalization::UnicodeNormalization;

const KIT_ID: &str = "builtin-fr-en-v1";

const PARTICLES: [&str; 9] = ["de", "du", "del", "della", "van", "von", "da", "la", "le"];

const HONORIFICS: [&str; 15] = [
    "madame",
    "monsieur",
    "messieurs",
    "sir",
    "madam",
    "team",
    "équipe",
    "all",
    "tous",
    "à tous",
    "tous les deux",
    "both",
    "mr",
    "mme",
    "dr",
];

const SALUTATION_CUES: [&str; 12] = [
    "bonjour", "bonsoir", "salut", "coucou", "hello", "hey", "hi", "cher", "chère", "chers",
    "chères", "dear",
];

const SIGNOFF_CUES: [&str; 13] = [
    "cordialement",
    "bien cordialement",
    "bien à vous",
    "bonne journée",
    "amitiés",
    "bises",
    "best",
    "best regards",
    "regards",
    "thanks",
    "cheers",
    "sincerely",
    "warm regards",
];

const SALUTATION_MAX_NAME_TOKENS: usize = 4;
const SIGNATURE_TAIL_LINES: usize = 4;

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// NFC + casefold for matching keys; `str::to_lowercase` is the
/// closest std has to a full casefold and is exact for name-shaped
/// text.
fn fold(s: &str) -> String {
    s.nfc().collect::<String>().to_lowercase()
}

/// The shared person-shape guard: 1–4 tokens of 2–20 letters
/// (Unicode), hyphens, or apostrophes, at least one capitalized token,
/// no address/http noise, not an honorific, and not the bare local
/// part or domain of `address`.
fn person_shaped(name: &str, address: &str) -> bool {
    let normalized = nfc(name);
    let trimmed = normalized.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed.contains('/')
        || fold(trimmed).contains("http")
    {
        return false;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if !(1..=4).contains(&tokens.len()) {
        return false;
    }
    for (i, token) in tokens.iter().enumerate() {
        let count = token.chars().count();
        if !(2..=20).contains(&count) {
            return false;
        }
        if !token
            .chars()
            .all(|c| c.is_alphabetic() || c == '-' || c == '\'' || c == '’')
        {
            return false;
        }
        if i == 0 && PARTICLES.contains(&token.to_lowercase().as_str()) {
            return false;
        }
    }
    if !tokens
        .iter()
        .any(|t| t.chars().next().is_some_and(|c| c.is_uppercase()))
    {
        return false;
    }
    let folded = fold(trimmed);
    if HONORIFICS.contains(&folded.as_str()) {
        return false;
    }
    if let Some((local, domain)) = address.split_once('@') {
        if folded == local.to_lowercase() || folded == domain.to_lowercase() {
            return false;
        }
    }
    true
}

/// Drop quoted-reply header lines a mail client may have stuffed into
/// a display-name field: EN "On … wrote", FR "Le … a écrit", and the
/// "De : … / Envoyé : …" forward-header block (one line or several),
/// plus '>'-quoted lines.
fn strip_quoted_reply_prefix(raw: &str) -> String {
    let kept: Vec<&str> = raw
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            let lower = trimmed.to_lowercase();
            !(trimmed.starts_with('>')
                || (lower.starts_with("on ") && lower.contains("wrote"))
                || (lower.starts_with("le ")
                    && (lower.contains("a écrit") || lower.contains("a ecrit")))
                || lower.starts_with("de :")
                || lower.starts_with("de:")
                || lower.starts_with("envoyé :")
                || lower.starts_with("envoyé:")
                || lower.starts_with("envoyé "))
        })
        .collect();
    kept.join(" ").trim().to_string()
}

fn is_signoff_cue(line: &str) -> bool {
    let stripped = line
        .trim()
        .trim_end_matches(|c: char| ".,;:!…?".contains(c))
        .trim_end();
    SIGNOFF_CUES.contains(&stripped.to_lowercase().as_str())
}

/// The name after the last sign-off cue among already-filtered
/// content lines: within the first few lines after the cue, the first
/// line that is itself a person-shaped name.
fn signature_name_from(tail_lines: &[&str], address: &str) -> Option<String> {
    let last_cue = tail_lines.iter().rposition(|line| is_signoff_cue(line))?;
    let mut scanned = 0;
    for line in tail_lines.iter().skip(last_cue + 1) {
        scanned += 1;
        if scanned > SIGNATURE_TAIL_LINES {
            break;
        }
        let name = nfc(line.trim_end_matches(|c: char| ",.;".contains(c)));
        if person_shaped(&name, address) {
            return Some(name);
        }
    }
    None
}

/// The greeted name from a salutation line: leading cue word, then up
/// to 4 tokens ending at a comma/colon/semicolon/!/¿/. boundary (a
/// bare newline ends the no-comma form). Honorifics — as the whole
/// name or as its first token ("Monsieur Dupont") — yield nothing.
fn salutation_name(line: &str, address: &str) -> Option<String> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let cue = tokens
        .first()?
        .trim_end_matches(|c: char| ".,;:!?".contains(c))
        .to_lowercase();
    if !SALUTATION_CUES.contains(&cue.as_str()) {
        return None;
    }
    let mut name_tokens: Vec<&str> = Vec::new();
    for token in tokens.iter().skip(1) {
        if name_tokens.len() == SALUTATION_MAX_NAME_TOKENS {
            break;
        }
        if let Some(boundary) = token.find(|c: char| ",:;!?.".contains(c)) {
            let head = &token[..boundary];
            if !head.is_empty() {
                name_tokens.push(head);
            }
            break;
        }
        name_tokens.push(token);
    }
    if name_tokens.is_empty() {
        return None;
    }
    let name = nfc(&name_tokens.join(" "));
    if HONORIFICS.contains(&fold(&name).as_str())
        || HONORIFICS.contains(&fold(name_tokens[0]).as_str())
    {
        return None;
    }
    if !person_shaped(&name, address) {
        return None;
    }
    Some(name)
}

/// The first [`LanguageKit`]: French and English greeting/sign-off
/// lexicon and Latin name conventions.
pub(crate) struct FrEnKit;

impl LanguageKit for FrEnKit {
    fn id(&self) -> &'static str {
        KIT_ID
    }

    fn clean_sender_display_name(&self, raw: &str) -> String {
        strip_quoted_reply_prefix(raw)
    }

    fn person_name_plausible(&self, name: &str, address: &str) -> bool {
        person_shaped(name, address)
    }

    fn salutation_name(&self, line: &str, address: &str) -> Option<String> {
        salutation_name(line, address)
    }

    fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String> {
        signature_name_from(tail_lines, address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn person_shape_accepts_french_armor() {
        let kit = FrEnKit;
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
        let kit = FrEnKit;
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
        let kit = FrEnKit;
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
        let kit = FrEnKit;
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
}
