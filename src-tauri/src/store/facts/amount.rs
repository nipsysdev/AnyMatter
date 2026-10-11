//! Amount typing for the typed-facts pass: canonical decimal text
//! from a raw value phrase. Pure string canonicalization — no float
//! arithmetic. Anything ambiguous refuses (precision over recall):
//! mixed separator families, multi-dot runs, and standalone
//! year-shaped four-digit numerals.

pub(crate) struct ParsedAmount {
    pub(crate) number: String,
    pub(crate) currency: Option<&'static str>,
}

/// (thousands separator, decimal separator) per supported family;
/// the first match wins, so EN `,`+`.` grouping is tried before the
/// FR `,`-decimal reading of the same token.
const FAMILIES: &[(char, char)] = &[
    (',', '.'),
    (' ', ','),
    ('\u{a0}', ','),
    ('\u{202f}', ','),
    ('\'', '.'),
];

pub(crate) fn parse_amount(text: &str) -> Option<ParsedAmount> {
    let trimmed = text.trim();
    let (negative, signed_off) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let (numeral, currency) = split_currency(signed_off.trim())?;
    if numeral.starts_with('-') || numeral.starts_with('+') {
        return None;
    }
    if is_year_like(&numeral) {
        return None;
    }
    let mut number = FAMILIES
        .iter()
        .find_map(|&(thousands, decimal)| canonical_in_family(&numeral, thousands, decimal))?;
    if negative {
        number.insert(0, '-');
    }
    Some(ParsedAmount { number, currency })
}

/// A standalone four-digit numeral in the year window — refused even
/// beside a currency marker, since the marker does not make the
/// numeral larger.
fn is_year_like(body: &str) -> bool {
    body.len() == 4
        && body.chars().all(|c| c.is_ascii_digit())
        && body
            .parse::<i64>()
            .is_ok_and(|year| (1900..=2100).contains(&year))
}

fn canonical_in_family(body: &str, thousands: char, decimal: char) -> Option<String> {
    let mut parts = body.split(decimal);
    let integer = parts.next()?;
    let decimals = match parts.next() {
        None => None,
        Some(dec) => {
            if parts.next().is_some() || dec.is_empty() || !dec.chars().all(|c| c.is_ascii_digit())
            {
                return None;
            }
            Some(dec)
        }
    };
    let mut digits = if integer.contains(thousands) {
        let mut digits = String::new();
        for (index, group) in integer.split(thousands).enumerate() {
            let group_ok = group.chars().all(|c| c.is_ascii_digit())
                && if index == 0 {
                    (1..=3).contains(&group.len())
                } else {
                    group.len() == 3
                };
            if !group_ok {
                return None;
            }
            digits.push_str(group);
        }
        digits
    } else {
        if integer.is_empty() || !integer.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        integer.to_string()
    };
    if let Some(dec) = decimals {
        digits.push('.');
        digits.push_str(dec);
    }
    Some(digits)
}

/// Split a leading/trailing currency marker off the numeral. Symbols
/// may sit flush against the digits; codes require their own token.
/// Two currency markers refuse.
fn split_currency(text: &str) -> Option<(String, Option<&'static str>)> {
    let mut currency: Option<&'static str> = None;
    let mut rest = text;
    if let Some((remainder, code)) = strip_symbol(rest, false) {
        currency = Some(code);
        rest = remainder.trim_start();
    }
    if let Some((remainder, code)) = strip_symbol(rest, true) {
        if currency.replace(code).is_some() {
            return None;
        }
        rest = remainder.trim_end();
    }
    let mut tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() >= 2 {
        if let Some(code) = code_currency(tokens[0]) {
            if currency.replace(code).is_some() {
                return None;
            }
            tokens.remove(0);
        } else if let Some(code) = code_currency(tokens[tokens.len() - 1]) {
            if currency.replace(code).is_some() {
                return None;
            }
            tokens.pop();
        }
    }
    let numeral = tokens.join(" ");
    if numeral.is_empty() {
        None
    } else {
        Some((numeral, currency))
    }
}

fn strip_symbol(text: &str, at_end: bool) -> Option<(&str, &'static str)> {
    let symbol = if at_end {
        text.chars().next_back()?
    } else {
        text.chars().next()?
    };
    let code = symbol_currency(symbol)?;
    let remainder = if at_end {
        &text[..text.len() - symbol.len_utf8()]
    } else {
        &text[symbol.len_utf8()..]
    };
    Some((remainder, code))
}

fn symbol_currency(symbol: char) -> Option<&'static str> {
    match symbol {
        '$' => Some("USD"),
        '€' => Some("EUR"),
        '£' => Some("GBP"),
        _ => None,
    }
}

fn code_currency(token: &str) -> Option<&'static str> {
    match token {
        "EUR" => Some("EUR"),
        "USD" => Some("USD"),
        "GBP" => Some("GBP"),
        "CHF" => Some("CHF"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> (String, Option<&'static str>) {
        let parsed = parse_amount(text).unwrap_or_else(|| panic!("refused: {text}"));
        (parsed.number, parsed.currency)
    }

    /// Symbol prefix or suffix, flush or spaced, maps USD/EUR/GBP
    /// and canonicalizes EN thousands + dot decimals.
    #[test]
    fn symbols_map_currencies_and_canonicalize() {
        assert_eq!(typed("$1,840.00"), ("1840.00".to_string(), Some("USD")));
        assert_eq!(typed("$ 1,840.00"), ("1840.00".to_string(), Some("USD")));
        assert_eq!(typed("1 250,50 €"), ("1250.50".to_string(), Some("EUR")));
        assert_eq!(typed("£2,010"), ("2010".to_string(), Some("GBP")));
    }

    /// Codes ride as their own token; a flush code is not a marker.
    #[test]
    fn codes_require_a_space() {
        assert_eq!(typed("2'300 CHF"), ("2300".to_string(), Some("CHF")));
        assert_eq!(typed("EUR 1.5"), ("1.5".to_string(), Some("EUR")));
        assert!(parse_amount("2300CHF").is_none());
        assert!(parse_amount("CHF2300").is_none());
    }

    /// The separator families canonicalize: EN comma-thousands, FR
    /// space/NBSP/narrow-NBSP thousands + comma decimals, CHF
    /// apostrophe thousands, and ungrouped digits; mixed families
    /// refuse.
    #[test]
    fn separator_families_canonicalize() {
        assert_eq!(typed("1,840"), ("1840".to_string(), None));
        assert_eq!(typed("1 250,50"), ("1250.50".to_string(), None));
        assert_eq!(typed("1\u{a0}250,50"), ("1250.50".to_string(), None));
        assert_eq!(typed("1\u{202f}250,50"), ("1250.50".to_string(), None));
        assert_eq!(typed("2'300"), ("2300".to_string(), None));
        assert_eq!(typed("1840.00"), ("1840.00".to_string(), None));
        assert_eq!(typed("1250,50"), ("1250.50".to_string(), None));
        assert!(parse_amount("1'250,50").is_none());
        assert!(parse_amount("980 12").is_none());
    }

    /// The modern French narrow no-break space is a full family
    /// member, including in front of the currency symbol.
    #[test]
    fn narrow_no_break_space_thousands_parse() {
        assert_eq!(
            typed("1\u{202f}250,50\u{202f}€"),
            ("1250.50".to_string(), Some("EUR"))
        );
    }

    /// Signs: leading '-' is kept, '+' is stripped; bare integers
    /// pass without currency.
    #[test]
    fn signs_and_bare_integers() {
        assert_eq!(typed("980"), ("980".to_string(), None));
        assert_eq!(typed("-$320"), ("-320".to_string(), Some("USD")));
        assert_eq!(typed("+49"), ("49".to_string(), None));
        assert_eq!(typed("-1 250,50 €"), ("-1250.50".to_string(), Some("EUR")));
    }

    /// Year-shaped four-digit numerals and phone-shaped multi-dot
    /// runs refuse even with a currency marker.
    #[test]
    fn year_like_and_phone_shaped_numerals_refuse() {
        assert!(parse_amount("2026").is_none());
        assert!(parse_amount("2026 CHF").is_none());
        assert!(parse_amount("1900").is_none());
        assert!(parse_amount("06.12.34.56.78").is_none());
        assert!(parse_amount("2,026.00").is_some(), "decimals un-year it");
    }
}
