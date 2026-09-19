//! The bilingual fixed-sentence inventory for ask answers: every
//! user-visible sentence a code-rendered answer needs, in English and
//! French, selected by [`Lang`]. English values are byte-pinned to the
//! strings the live pipeline and chat panel use today, so the rewiring
//! stages can adopt them without changing any wording.

#![cfg_attr(not(test), allow(dead_code))]

use super::form::Lang;

pub(crate) fn no_match(lang: Lang) -> String {
    match lang {
        Lang::En => "I couldn't find any matching mail.",
        Lang::Fr => "Je n'ai trouvé aucun message correspondant.",
    }
    .to_string()
}

pub(crate) fn person_refusal(lang: Lang, name: &str) -> String {
    match lang {
        Lang::En => "I don't have any messages with {name}.",
        Lang::Fr => "Je n'ai aucun message avec {name}.",
    }
    .replace("{name}", name)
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

pub(crate) fn no_tool(lang: Lang) -> String {
    match lang {
        Lang::En => "There is currently no way to find this information.",
        Lang::Fr => "Il n'existe actuellement aucun moyen de trouver cette information.",
    }
    .to_string()
}

pub(crate) fn counts(lang: Lang, total: u64, unread: u64) -> String {
    match lang {
        Lang::En => {
            let plural = if total == 1 { "message" } else { "messages" };
            format!("{total} {plural} ({unread} unread) in your indexed mail.")
        }
        Lang::Fr if total == 1 => {
            format!("Vous avez {total} message correspondant, dont {unread} non lu.")
        }
        Lang::Fr => format!("Vous avez {total} messages correspondants, dont {unread} non lus."),
    }
}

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
            counts(Lang::En, 120, 3),
            "120 messages (3 unread) in your indexed mail."
        );
        assert_eq!(
            counts(Lang::En, 1, 0),
            "1 message (0 unread) in your indexed mail."
        );
        assert_eq!(
            counts(Lang::Fr, 120, 3),
            "Vous avez 120 messages correspondants, dont 3 non lus."
        );
        assert_eq!(
            counts(Lang::Fr, 1, 1),
            "Vous avez 1 message correspondant, dont 1 non lu."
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

    /// English values must stay byte-identical to the strings the ask
    /// pipeline and the chat panel render today. When a call site
    /// rewires onto this module, keep the pin in sync or delete it
    /// deliberately.
    #[test]
    fn english_values_pin_the_live_strings() {
        use crate::ask::context::counts_sentence;
        use crate::ask::context::person_refusal as live_person_refusal;

        assert_eq!(no_match(Lang::En), crate::ask::NO_MATCH_REPLY);
        assert_eq!(undecided(Lang::En), crate::ask::ROUTER_UNDECIDED_REPLY);
        assert_eq!(unavailable(Lang::En), crate::ask::ROUTER_UNAVAILABLE_REPLY);
        assert_eq!(
            person_refusal(Lang::En, "Zorblax"),
            live_person_refusal("Zorblax")
        );
        assert_eq!(
            counts(Lang::En, 120, 3),
            counts_sentence(120, 3, None, None, None, false)
        );
        assert_eq!(
            counts(Lang::En, 1, 0),
            counts_sentence(1, 0, None, None, None, false)
        );
        // Chat-panel literals (src/modules/chat/ChatPanel.tsx) — not
        // importable from Rust, pinned as literals.
        assert_eq!(phase_searching(Lang::En), "Searching your mail…");
        assert_eq!(phase_generating(Lang::En), "Generating…");
    }
}
