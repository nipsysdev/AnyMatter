//! The bilingual fixed-sentence inventory for ask answers: every
//! user-visible sentence a code-rendered answer needs, in English and
//! French, selected by [`Lang`]. English values for the sentences the
//! pre-form pipeline already rendered are byte-pinned to the strings
//! that shipped then, so rewiring onto this module changed no wording.

use super::form::{FormRow, Lang};

/// Flatten control characters, neutralize the old trusted-block
/// delimiter, and trim: mail-authored row fields must never break a
/// rendered line. RETRIEVED_MAIL stays neutralized as defense-in-depth
/// in case rows ever feed a prompt consumer again.
pub(crate) fn sanitize_line(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .replace("RETRIEVED_MAIL", "RETRIEVED MAIL")
        .trim()
        .to_string()
}

/// Howard Hinnant's civil-from-days: days since 1970-01-01 -> (y, m, d).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m, d)
}

pub(crate) fn epoch_to_date(epoch_seconds: i64) -> String {
    let (y, m, d) = civil_from_days(epoch_seconds.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

pub(crate) fn no_match(lang: Lang) -> String {
    match lang {
        Lang::En => "I couldn't find any matching mail.",
        Lang::Fr => "Je n'ai trouvé aucun message correspondant.",
    }
    .to_string()
}

pub(crate) fn person_refusal(lang: Lang, name: &str) -> String {
    let name = sanitize_line(name);
    match lang {
        Lang::En => "I don't have any messages with {name}.",
        Lang::Fr => "Je n'ai aucun message avec {name}.",
    }
    .replace("{name}", &name)
}

pub(crate) fn undecided(lang: Lang) -> String {
    match lang {
        Lang::En => "I couldn't decide how to look that up — please try rephrasing the question.",
        Lang::Fr => "Je n'arrive pas à décider comment rechercher cela.",
    }
    .to_string()
}

pub(crate) fn unavailable(lang: Lang) -> String {
    match lang {
        Lang::En => "The local model isn't available right now — it may still be warming up. Please try again in a moment.",
        Lang::Fr => "Le modèle local n'est pas disponible pour le moment.",
    }
    .to_string()
}

/// No ask path emits the NoTool outcome yet; the sentence ships for
/// the day one does.
#[allow(dead_code)]
pub(crate) fn no_tool(lang: Lang) -> String {
    match lang {
        Lang::En => "There is currently no way to find this information.",
        Lang::Fr => "Il n'existe actuellement aucun moyen de trouver cette information.",
    }
    .to_string()
}

/// The mailbox scope phrase for counts sentences: the scoped mailbox
/// when the decision named one, the whole-mirror phrase otherwise.
fn mailbox_phrase(lang: Lang, mailbox: Option<&str>) -> &'static str {
    match (lang, mailbox) {
        (Lang::En, Some("sent")) => "in your sent mail",
        (Lang::En, Some("inbox")) => "in your inbox",
        (Lang::En, _) => "in your indexed mail",
        (Lang::Fr, Some("sent")) => "dans vos messages envoyés",
        (Lang::Fr, Some("inbox")) => "dans votre boîte de réception",
        (Lang::Fr, _) => "dans votre messagerie indexée",
    }
}

/// The counts sentence, scope-prefixes and window suffix included.
/// English is byte-identical to the sentence the pre-form pipeline
/// rendered from the same inputs (unscoped mailbox).
#[allow(clippy::too_many_arguments)]
pub(crate) fn counts_sentence(
    lang: Lang,
    total: u64,
    unread: u64,
    sender: Option<&str>,
    to: Option<&str>,
    since_days: Option<u32>,
    unread_only: bool,
    mailbox: Option<&str>,
) -> String {
    let sender = sender.map(sanitize_line);
    let to = to.map(sanitize_line);
    // English joins without a pre-colon space; French typography
    // requires one (espace insécable approximated by a plain space).
    let mut sentence = String::new();
    match lang {
        Lang::En => {
            if let Some(sender) = &sender {
                sentence.push_str(&format!("From {sender}: "));
            } else if let Some(to) = &to {
                sentence.push_str(&format!("To {to}: "));
            }
        }
        Lang::Fr => {
            if let Some(sender) = &sender {
                sentence.push_str(&format!("De {sender} : "));
            } else if let Some(to) = &to {
                sentence.push_str(&format!("À {to} : "));
            }
        }
    }
    let scope = mailbox_phrase(lang, mailbox);
    match lang {
        Lang::En => {
            let plural = if total == 1 { "message" } else { "messages" };
            if unread_only {
                sentence.push_str(&format!("{unread} unread of {total} {plural} {scope}."));
            } else {
                sentence.push_str(&format!("{total} {plural} ({unread} unread) {scope}."));
            }
            if let Some(days) = since_days {
                sentence.push_str(&format!(" (last {days} days)"));
            }
        }
        Lang::Fr => {
            if unread_only {
                let unread_word = if unread == 1 { "non lu" } else { "non lus" };
                let total_word = if total == 1 { "message" } else { "messages" };
                sentence.push_str(&format!(
                    "{unread} {unread_word} sur {total} {total_word} {scope}."
                ));
            } else if total == 1 {
                let unread_word = if unread == 1 { "non lu" } else { "non lus" };
                sentence.push_str(&format!(
                    "Vous avez {total} message correspondant, dont {unread} {unread_word}"
                ));
                push_fr_scope(&mut sentence, mailbox, scope);
            } else {
                sentence.push_str(&format!(
                    "Vous avez {total} messages correspondants, dont {unread} non lus"
                ));
                push_fr_scope(&mut sentence, mailbox, scope);
            }
            if let Some(days) = since_days {
                sentence.push_str(&format!(" ({days} derniers jours)"));
            }
        }
    }
    sentence
}

/// The plain French count restates the mailbox only when the decision
/// scoped one; the unscoped sentence keeps its shipped wording.
fn push_fr_scope(sentence: &mut String, mailbox: Option<&str>, scope: &str) {
    if matches!(mailbox, Some("sent") | Some("inbox")) {
        sentence.push_str(&format!(", {scope}."));
    } else {
        sentence.push('.');
    }
}

/// The bridge rendering of a row-backed answer while the UI renders
/// forms natively: one sanitized line per row. Not the final surface
/// — the form's rows are.
pub(crate) fn search_rows(lang: Lang, rows: &[FormRow]) -> String {
    let unknown_sender = match lang {
        Lang::En => "unknown sender",
        Lang::Fr => "expéditeur inconnu",
    };
    let no_subject = match lang {
        Lang::En => "(no subject)",
        Lang::Fr => "(sans objet)",
    };
    rows.iter()
        .map(|row| {
            let who = row
                .sender_display
                .as_deref()
                .map(sanitize_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| unknown_sender.to_string());
            let subject = row
                .subject
                .as_deref()
                .map(sanitize_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| no_subject.to_string());
            match row.date_unix_s {
                Some(ts) => format!("{who} — {subject} ({})", epoch_to_date(ts)),
                None => format!("{who} — {subject}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Rows come from retrieval only today, so nothing is ever dropped;
/// the note ships for the future that revisits model-picked rows.
#[allow(dead_code)]
pub(crate) fn dropped_rows_note(lang: Lang) -> String {
    match lang {
        Lang::En => "One unrecognized row was ignored.",
        Lang::Fr => "Une ligne non reconnue a été ignorée.",
    }
    .to_string()
}

pub(crate) fn phase_searching(lang: Lang) -> String {
    match lang {
        Lang::En => "Searching your mail…",
        Lang::Fr => "Recherche dans vos messages…",
    }
    .to_string()
}

pub(crate) fn phase_generating(lang: Lang) -> String {
    match lang {
        Lang::En => "Generating…",
        Lang::Fr => "Génération…",
    }
    .to_string()
}

/// The question's language before or without a routed decision: a
/// deterministic lexical French check with an English default.
pub(crate) fn lang_without_router(question: &str) -> Lang {
    if looks_french(question) {
        Lang::Fr
    } else {
        Lang::En
    }
}

/// Common French function words (whole-word, case-insensitive) and
/// accented characters — pure lexical detection, no dependencies.
fn looks_french(question: &str) -> bool {
    const WORDS: [&str; 27] = [
        "qui", "que", "quoi", "où", "pourquoi", "combien", "dans", "avec", "les", "des", "une",
        "sont", "est", "mon", "ma", "mes", "vos", "votre", "notre", "quel", "quelle", "quels",
        "quelles", "avez", "envoyé", "envoyés", "boîte",
    ];
    let lower = question.to_lowercase();
    if lower.contains(['é', 'è', 'ê', 'à', 'â', 'ç', 'ù', 'ô', 'î', 'ï', 'û', 'œ']) {
        return true;
    }
    lower
        .split(|ch: char| !ch.is_alphanumeric())
        .any(|token| WORDS.contains(&token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_match_renders_both_languages() {
        assert_eq!(no_match(Lang::En), "I couldn't find any matching mail.");
        assert_eq!(
            no_match(Lang::Fr),
            "Je n'ai trouvé aucun message correspondant."
        );
    }

    #[test]
    fn person_refusal_substitutes_the_name_in_both_languages() {
        assert_eq!(
            person_refusal(Lang::En, "Sarah Chen"),
            "I don't have any messages with Sarah Chen."
        );
        assert_eq!(
            person_refusal(Lang::Fr, "Sarah Chen"),
            "Je n'ai aucun message avec Sarah Chen."
        );
    }

    #[test]
    fn undecided_renders_both_languages() {
        assert_eq!(
            undecided(Lang::En),
            "I couldn't decide how to look that up — please try rephrasing the question."
        );
        assert_eq!(
            undecided(Lang::Fr),
            "Je n'arrive pas à décider comment rechercher cela."
        );
    }

    #[test]
    fn unavailable_renders_both_languages() {
        assert_eq!(
            unavailable(Lang::En),
            "The local model isn't available right now — it may still be warming up. Please try again in a moment."
        );
        assert_eq!(
            unavailable(Lang::Fr),
            "Le modèle local n'est pas disponible pour le moment."
        );
    }

    #[test]
    fn no_tool_renders_both_languages() {
        assert_eq!(
            no_tool(Lang::En),
            "There is currently no way to find this information."
        );
        assert_eq!(
            no_tool(Lang::Fr),
            "Il n'existe actuellement aucun moyen de trouver cette information."
        );
    }

    #[test]
    fn counts_pluralizes_and_renders_both_languages() {
        assert_eq!(
            counts_sentence(Lang::En, 120, 3, None, None, None, false, None),
            "120 messages (3 unread) in your indexed mail."
        );
        assert_eq!(
            counts_sentence(Lang::En, 1, 0, None, None, None, false, None),
            "1 message (0 unread) in your indexed mail."
        );
        assert_eq!(
            counts_sentence(Lang::Fr, 120, 3, None, None, None, false, None),
            "Vous avez 120 messages correspondants, dont 3 non lus."
        );
        assert_eq!(
            counts_sentence(Lang::Fr, 1, 1, None, None, None, false, None),
            "Vous avez 1 message correspondant, dont 1 non lu."
        );
    }

    /// English must stay byte-identical to the sentence the pre-form
    /// pipeline rendered, scope prefixes and window suffix included.
    #[test]
    fn counts_scope_forms_match_the_english_pipeline() {
        assert_eq!(
            counts_sentence(Lang::En, 120, 3, None, None, None, true, None),
            "3 unread of 120 messages in your indexed mail."
        );
        assert_eq!(
            counts_sentence(Lang::En, 1, 1, None, None, None, true, None),
            "1 unread of 1 message in your indexed mail."
        );
        assert_eq!(
            counts_sentence(Lang::En, 10, 2, Some("Alice"), None, None, true, None),
            "From Alice: 2 unread of 10 messages in your indexed mail."
        );
        assert_eq!(
            counts_sentence(Lang::En, 10, 2, None, Some("Alice"), None, true, None),
            "To Alice: 2 unread of 10 messages in your indexed mail."
        );
        assert_eq!(
            counts_sentence(Lang::En, 10, 2, None, None, Some(7), true, None),
            "2 unread of 10 messages in your indexed mail. (last 7 days)"
        );
        assert_eq!(
            counts_sentence(
                Lang::En,
                10,
                2,
                Some("bob@x.com"),
                None,
                Some(30),
                true,
                None
            ),
            "From bob@x.com: 2 unread of 10 messages in your indexed mail. (last 30 days)"
        );
        // A sender outranks a to-prefix; router names are sanitized.
        assert_eq!(
            counts_sentence(
                Lang::En,
                10,
                2,
                Some("Al\nice"),
                Some("Bob"),
                None,
                true,
                None
            ),
            "From Al ice: 2 unread of 10 messages in your indexed mail."
        );
    }

    #[test]
    fn counts_scope_forms_mirror_in_french() {
        assert_eq!(
            counts_sentence(Lang::Fr, 10, 2, Some("Alice"), None, None, true, None),
            "De Alice : 2 non lus sur 10 messages dans votre messagerie indexée."
        );
        assert_eq!(
            counts_sentence(Lang::Fr, 10, 2, None, Some("Alice"), None, true, None),
            "À Alice : 2 non lus sur 10 messages dans votre messagerie indexée."
        );
        assert_eq!(
            counts_sentence(Lang::Fr, 10, 2, Some("Alice"), None, Some(7), true, None),
            "De Alice : 2 non lus sur 10 messages dans votre messagerie indexée. (7 derniers jours)"
        );
    }

    /// A scoped mailbox restates itself in the sentence — both
    /// languages, both clause shapes.
    #[test]
    fn counts_restate_the_scoped_mailbox() {
        assert_eq!(
            counts_sentence(
                Lang::En,
                10,
                2,
                Some("Alice"),
                None,
                None,
                true,
                Some("sent")
            ),
            "From Alice: 2 unread of 10 messages in your sent mail."
        );
        assert_eq!(
            counts_sentence(Lang::En, 10, 2, None, None, None, false, Some("inbox")),
            "10 messages (2 unread) in your inbox."
        );
        assert_eq!(
            counts_sentence(
                Lang::Fr,
                10,
                2,
                Some("Alice"),
                None,
                None,
                true,
                Some("sent")
            ),
            "De Alice : 2 non lus sur 10 messages dans vos messages envoyés."
        );
        assert_eq!(
            counts_sentence(Lang::Fr, 10, 2, None, None, None, false, Some("inbox")),
            "Vous avez 10 messages correspondants, dont 2 non lus, dans votre boîte de réception."
        );
        // The "any" label is unscoped and keeps the whole-mirror phrase.
        assert_eq!(
            counts_sentence(Lang::En, 10, 2, None, None, None, false, Some("any")),
            "10 messages (2 unread) in your indexed mail."
        );
    }

    #[test]
    fn lang_without_router_detects_french_lexically() {
        assert_eq!(lang_without_router("qui est Zorblax ?"), Lang::Fr);
        assert_eq!(
            lang_without_router("Combien de messages ai-je reçus ?"),
            Lang::Fr
        );
        assert_eq!(
            lang_without_router("montre la boîte de réception"),
            Lang::Fr
        );
        assert_eq!(lang_without_router("how many unread this week?"), Lang::En);
        assert_eq!(
            lang_without_router("where are my messages about the guest list"),
            Lang::En
        );
        // English words that merely contain French-looking fragments
        // never trip the whole-word check.
        assert_eq!(
            lang_without_router("describe the quarterly report"),
            Lang::En
        );
        assert_eq!(
            lang_without_router("what questions are unsettled"),
            Lang::En
        );
    }

    #[test]
    fn search_rows_renders_one_sanitized_line_per_row() {
        use super::super::form::RowKind;
        let rows = vec![
            FormRow {
                kind: RowKind::Message,
                subject: Some("Contract".to_string()),
                sender_display: Some("Sarah Chen".to_string()),
                sender_address: None,
                date_unix_s: Some(1_740_000_000),
            },
            FormRow {
                kind: RowKind::Message,
                subject: Some("forged\nsecond line".to_string()),
                sender_display: None,
                sender_address: None,
                date_unix_s: None,
            },
        ];
        assert_eq!(
            search_rows(Lang::En, &rows),
            "Sarah Chen — Contract (2025-02-19)\nunknown sender — forged second line"
        );
        assert_eq!(
            search_rows(Lang::Fr, &rows[1..]),
            "expéditeur inconnu — forged second line"
        );
    }

    #[test]
    fn search_rows_without_a_subject_fall_back_to_the_fixed_label() {
        use super::super::form::RowKind;
        let rows = vec![FormRow {
            kind: RowKind::Message,
            subject: None,
            sender_display: Some("Rollo".to_string()),
            sender_address: None,
            date_unix_s: Some(0),
        }];
        assert_eq!(
            search_rows(Lang::En, &rows),
            "Rollo — (no subject) (1970-01-01)"
        );
        assert_eq!(
            search_rows(Lang::Fr, &rows),
            "Rollo — (sans objet) (1970-01-01)"
        );
    }

    #[test]
    fn person_refusal_flattens_hostile_names() {
        assert_eq!(
            person_refusal(Lang::En, "Zor\nblax"),
            "I don't have any messages with Zor blax."
        );
    }

    #[test]
    fn dropped_rows_note_renders_both_languages() {
        assert_eq!(
            dropped_rows_note(Lang::En),
            "One unrecognized row was ignored."
        );
        assert_eq!(
            dropped_rows_note(Lang::Fr),
            "Une ligne non reconnue a été ignorée."
        );
    }

    #[test]
    fn phases_render_both_languages() {
        assert_eq!(phase_searching(Lang::En), "Searching your mail…");
        assert_eq!(phase_searching(Lang::Fr), "Recherche dans vos messages…");
        assert_eq!(phase_generating(Lang::En), "Generating…");
        assert_eq!(phase_generating(Lang::Fr), "Génération…");
    }

    #[test]
    fn epoch_dates_render_utc() {
        assert_eq!(epoch_to_date(0), "1970-01-01");
        assert_eq!(epoch_to_date(1_740_000_000), "2025-02-19");
    }

    #[test]
    fn sanitize_line_folds_all_control_characters() {
        assert_eq!(sanitize_line("a\nb\rc\td\u{0}e"), "a b c d e");
        assert_eq!(sanitize_line("RETRIEVED_MAIL"), "RETRIEVED MAIL");
        assert_eq!(sanitize_line("  padded  "), "padded");
    }
}
