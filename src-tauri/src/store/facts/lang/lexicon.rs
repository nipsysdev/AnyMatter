//! Latin-script matcher machinery: the token counts, capitalization
//! rules, and NFC handling below are conventions of the Latin script,
//! shared by every Latin-language kit — only the word lists differ.

use unicode_normalization::UnicodeNormalization;

/// One language's word lists behind [`super::LanguageKit`] judgments:
/// greeting and sign-off cues, honorifics, name particles, and the
/// reply/forward noise line shapes. Entries match on trimmed,
/// case-folded text; the typographic variants are deliberate.
pub(crate) struct Lexicon {
    pub(crate) salutation_cues: &'static [&'static str],
    pub(crate) signoff_cues: &'static [&'static str],
    pub(crate) honorifics: &'static [&'static str],
    pub(crate) particles: &'static [&'static str],
    pub(crate) reply_prefix_rules: &'static [ReplyPrefixRule],
}

/// A quoted-reply noise line shape: the lowercased prefix a noise
/// line starts with, and the fragments of which at least one must
/// appear later in the line (empty means the prefix alone marks the
/// line).
pub(crate) struct ReplyPrefixRule {
    pub(crate) prefix: &'static str,
    pub(crate) contains_any: &'static [&'static str],
}

/// Latin-script name particles — a convention of the script, shared
/// by every Latin kit.
pub(crate) const LATIN_PARTICLES: &[&str] =
    &["de", "du", "del", "della", "van", "von", "da", "la", "le"];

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

impl Lexicon {
    /// The shared person-shape guard: 1–4 tokens of 2–20 letters
    /// (Unicode), hyphens, or apostrophes, at least one capitalized
    /// token, no address/http noise, not an honorific, and not the
    /// bare local part or domain of `address`.
    pub(crate) fn person_name_plausible(&self, name: &str, address: &str) -> bool {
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
            if i == 0 && self.particles.contains(&token.to_lowercase().as_str()) {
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
        if self.honorifics.contains(&folded.as_str()) {
            return false;
        }
        if let Some((local, domain)) = address.split_once('@') {
            if folded == local.to_lowercase() || folded == domain.to_lowercase() {
                return false;
            }
        }
        true
    }

    /// Drop quoted-reply header lines a mail client may have stuffed
    /// into a display-name field (the lexicon's reply-prefix shapes),
    /// plus '>'-quoted lines.
    pub(crate) fn clean_sender_display_name(&self, raw: &str) -> String {
        let kept: Vec<&str> = raw
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                let lower = trimmed.to_lowercase();
                !(trimmed.starts_with('>')
                    || self.reply_prefix_rules.iter().any(|rule| {
                        lower.starts_with(rule.prefix)
                            && (rule.contains_any.is_empty()
                                || rule
                                    .contains_any
                                    .iter()
                                    .any(|needle| lower.contains(needle)))
                    }))
            })
            .collect();
        kept.join(" ").trim().to_string()
    }

    /// Whether a line is exactly one of the sign-off cues, punctuation
    /// trimmed.
    pub(crate) fn is_signoff_cue(&self, line: &str) -> bool {
        let stripped = line
            .trim()
            .trim_end_matches(|c: char| ".,;:!…?".contains(c))
            .trim_end();
        self.signoff_cues
            .contains(&stripped.to_lowercase().as_str())
    }

    /// The name after the last sign-off cue among already-filtered
    /// content lines: within the first few lines after the cue, the first
    /// line that is itself a person-shaped name.
    pub(crate) fn signature_name(&self, tail_lines: &[&str], address: &str) -> Option<String> {
        let last_cue = tail_lines
            .iter()
            .rposition(|line| self.is_signoff_cue(line))?;
        let mut scanned = 0;
        for line in tail_lines.iter().skip(last_cue + 1) {
            scanned += 1;
            if scanned > SIGNATURE_TAIL_LINES {
                break;
            }
            let name = nfc(line.trim_end_matches(|c: char| ",.;".contains(c)));
            if self.person_name_plausible(&name, address) {
                return Some(name);
            }
        }
        None
    }

    /// The greeted name from a salutation line: leading cue word, then up
    /// to 4 tokens ending at a comma/colon/semicolon/!/¿/. boundary (a
    /// bare newline ends the no-comma form). Honorifics — as the whole
    /// name or as its first token ("Monsieur Dupont") — yield nothing.
    pub(crate) fn salutation_name(&self, line: &str, address: &str) -> Option<String> {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let cue = tokens
            .first()?
            .trim_end_matches(|c: char| ".,;:!?".contains(c))
            .to_lowercase();
        if !self.salutation_cues.contains(&cue.as_str()) {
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
        if self.honorifics.contains(&fold(&name).as_str())
            || self.honorifics.contains(&fold(name_tokens[0]).as_str())
        {
            return None;
        }
        if !self.person_name_plausible(&name, address) {
            return None;
        }
        Some(name)
    }
}
