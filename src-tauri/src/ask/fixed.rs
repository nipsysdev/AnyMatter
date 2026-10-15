//! The bilingual fixed-sentence inventory for ask answers: every
//! user-visible sentence a code-rendered answer needs, in English and
//! French, selected by [`Lang`]. English values for the sentences the
//! pre-form pipeline already rendered are byte-pinned to the strings
//! that shipped then, so rewiring onto this module changed no wording.

use super::form::{FormRow, Lang, NoteLine};
use super::senders::rollup::AutomatedSenderCount;
use crate::store::facts::layer1::{
    TYPED_KIND_AMOUNT, TYPED_KIND_DEADLINE, TYPED_KIND_PROMISE, TYPED_KIND_STATUS,
};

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

/// The knowledge-base voice: the answer speaks as what AnyMatter
/// knows, never as a mail search. A caught-up empty search means the
/// knowledge simply does not contain it.
pub(crate) fn no_match(lang: Lang) -> String {
    match lang {
        Lang::En => "I don't have anything on that.",
        Lang::Fr => "Je n'ai rien à ce sujet.",
    }
    .to_string()
}

/// The empty-search answer while the mirror still has an import gap:
/// report the miss, the live progress, and that re-asking later is
/// worthwhile — never a gate on import completion. The counts make
/// the sentence honest at every stage of the import.
pub(crate) fn no_match_still_reading(lang: Lang, mirrored: u64, total: u64) -> String {
    match lang {
        Lang::En => format!(
            "I haven't found anything on that — and I'm still reading your mail \
             ({mirrored} of {total} messages so far), so it may just not have \
             reached me. It's worth asking again later."
        ),
        Lang::Fr => format!(
            "Je n'ai rien trouvé à ce sujet — je suis encore en train de lire \
             vos messages ({mirrored} sur {total} pour le moment), il est donc \
             possible que cela ne me soit pas encore parvenu. Cela vaut la \
             peine de redemander plus tard."
        ),
    }
}

/// The same import-gap caveat as a standalone line, appended to the
/// person- and sender-shaped empty answers whose first sentence is
/// not the generic no-match.
pub(crate) fn still_reading_note(lang: Lang, mirrored: u64, total: u64) -> String {
    match lang {
        Lang::En => format!(
            "I'm still reading your mail ({mirrored} of {total} messages so \
             far) — it may just not have reached me. It's worth asking again \
             later."
        ),
        Lang::Fr => format!(
            "Je suis encore en train de lire vos messages ({mirrored} sur \
             {total} pour le moment) — il est possible que cela ne me soit pas \
             encore parvenu. Cela vaut la peine de redemander plus tard."
        ),
    }
}

/// The sender-list empty answer: a person-shaped sentence, not the
/// search no-match — the question asked who wrote, and the honest
/// answer is that no one did.
pub(crate) fn sender_no_match(lang: Lang) -> String {
    match lang {
        Lang::En => "No one has written to you in this window.",
        Lang::Fr => "Personne ne vous a écrit pendant cette période.",
    }
    .to_string()
}

/// The narrowed no-match: people did write in the window, none
/// matched the topic — the plain no-match sentence would be false
/// here.
pub(crate) fn narrowed_sender_no_match(lang: Lang) -> String {
    match lang {
        Lang::En => "None of the people who wrote to you match that.",
        Lang::Fr => "Aucune des personnes qui vous ont écrit ne correspond à cela.",
    }
    .to_string()
}

/// The fact-layer hit: the answer names its source — the stored fact
/// layer — and carries only the value line code picked from it.
pub(crate) fn facts_sentence(lang: Lang, value_line: &str) -> String {
    let value_line = sanitize_line(value_line);
    match lang {
        Lang::En => format!("From the fact layer: {value_line}."),
        Lang::Fr => format!("D'après la couche de faits : {value_line}."),
    }
}

/// The previous-value answer: the same fact-layer voice, marked as
/// the value that came before — the two versions must never read
/// identically.
pub(crate) fn facts_previous_sentence(lang: Lang, value_line: &str) -> String {
    let value_line = sanitize_line(value_line);
    match lang {
        Lang::En => format!("Previous value from the fact layer: {value_line}."),
        Lang::Fr => format!("Valeur précédente d'après la couche de faits : {value_line}."),
    }
}

/// The one note row of a Current fact answer: the kind label, then
/// the source conversation's subject and date when the fact carries
/// one.
pub(crate) fn facts_note(
    lang: Lang,
    kind: &str,
    source_subject: Option<&str>,
    source_date_unix_s: Option<i64>,
) -> String {
    let label = fact_kind_label(lang, kind);
    let source = source_subject.map(sanitize_line).filter(|s| !s.is_empty());
    match (source, source_date_unix_s) {
        (Some(subject), Some(date)) => format!("{label} — {subject} ({})", epoch_to_date(date)),
        (Some(subject), None) => format!("{label} — {subject}"),
        (None, _) => label.to_string(),
    }
}

/// The Previous fact answer's note: the same provenance line behind a
/// clear history marker, so the note itself distinguishes the
/// previous value from the current one alongside the distinct
/// sentence.
pub(crate) fn facts_previous_note(
    lang: Lang,
    kind: &str,
    source_subject: Option<&str>,
    source_date_unix_s: Option<i64>,
) -> String {
    let marker = match lang {
        Lang::En => "Previous value — ",
        Lang::Fr => "Valeur précédente — ",
    };
    format!(
        "{marker}{}",
        facts_note(lang, kind, source_subject, source_date_unix_s)
    )
}

/// Appended to a fact answer's note when the matched grain holds a
/// `user_rejected` row of the kind newer than the served one:
/// rejections never serve, but the note tells the truth about the
/// newer value the user dismissed.
pub(crate) fn rejected_newer_note(lang: Lang) -> &'static str {
    match lang {
        Lang::En => "a newer value on file was dismissed as wrong",
        Lang::Fr => "une valeur plus récente a été écartée comme erronée",
    }
}

fn fact_kind_label(lang: Lang, kind: &str) -> &'static str {
    match (lang, kind) {
        (Lang::En, TYPED_KIND_DEADLINE) => "Deadline",
        (Lang::En, TYPED_KIND_AMOUNT) => "Amount",
        (Lang::En, TYPED_KIND_PROMISE) => "Promise",
        (Lang::En, TYPED_KIND_STATUS) => "Status",
        (Lang::Fr, TYPED_KIND_DEADLINE) => "Échéance",
        (Lang::Fr, TYPED_KIND_AMOUNT) => "Montant",
        (Lang::Fr, TYPED_KIND_PROMISE) => "Promesse",
        (Lang::Fr, TYPED_KIND_STATUS) => "Statut",
        (Lang::En, _) => "Fact",
        (Lang::Fr, _) => "Fait",
    }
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

/// The model spent too long finishing background work before this
/// question could run — distinct from warming up: the server was up
/// and busy, and the wait ran past its cap.
pub(crate) fn busy(lang: Lang) -> String {
    match lang {
        Lang::En => "The model was busy finishing a background task for too long — please try again in a moment.",
        Lang::Fr => "Le modèle a mis trop de temps à finir une tâche en arrière-plan — veuillez réessayer dans un instant.",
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

/// The bare day-window phrase every sender-list surface states, so
/// the count lead and the window note never disagree on
/// pluralization ("1 day", "ce dernier jour").
fn day_window(lang: Lang, days: u32) -> String {
    let day_word = if days == 1 { "day" } else { "days" };
    match lang {
        Lang::En => format!("the last {days} {day_word}"),
        Lang::Fr if days == 1 => "ce dernier jour".to_string(),
        Lang::Fr => format!("ces {days} derniers jours"),
    }
}

/// The window phrase with its first letter capitalized, as the French
/// count lead opens with it.
fn capitalized_day_window(lang: Lang, days: u32) -> String {
    let window = day_window(lang, days);
    let mut chars = window.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => window,
    }
}

/// How many people wrote in the sender-list window, stated up front
/// of the plain bridge: the window leads and a colon opens the rows.
pub(crate) fn people_count_lead(lang: Lang, people: u64, days: u32) -> String {
    match lang {
        Lang::En if people == 1 => {
            format!(
                "In {}, 1 person has written to you:",
                day_window(lang, days)
            )
        }
        Lang::En => format!(
            "In {}, {people} people have written to you:",
            day_window(lang, days)
        ),
        Lang::Fr => {
            let window = capitalized_day_window(lang, days);
            if people == 1 {
                format!("{window}, 1 personne vous a écrit :")
            } else {
                format!("{window}, {people} personnes vous ont écrit :")
            }
        }
    }
}

/// The window statement appended to a narrowed sender-list bridge:
/// the candidate list the picker saw, scoped to the window actually
/// used. Shares the count lead's window phrase.
pub(crate) fn sender_window_note(lang: Lang, days: u32) -> String {
    match lang {
        Lang::En => format!("People who wrote to you in {}.", day_window(lang, days)),
        Lang::Fr => format!("Personnes qui vous ont écrit {}.", day_window(lang, days)),
    }
}

/// The bridge rendering of a row-backed answer while the UI renders
/// forms natively: one sanitized line per row. Not the final surface
/// — the form's rows are.
pub(crate) fn search_rows(lang: Lang, rows: &[FormRow]) -> String {
    rows.iter()
        .map(|row| row_line(lang, row))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One sanitized bridge line for one row — the unit shared by the
/// search and sender-list renderings.
fn row_line(lang: Lang, row: &FormRow) -> String {
    let unknown_sender = match lang {
        Lang::En => "unknown sender",
        Lang::Fr => "expéditeur inconnu",
    };
    let no_subject = match lang {
        Lang::En => "(no subject)",
        Lang::Fr => "(sans objet)",
    };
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
}

/// How many automated senders the sender-list bridge names before the
/// "+K more" suffix takes over.
const AUTOMATED_LINE_CAP: usize = 5;

/// The automated-mail sentence of a sender-list answer: counted
/// labels in the rollup's volume order, capped at
/// [`AUTOMATED_LINE_CAP`] names with a "+K more" suffix for the rest.
/// `None` when no automated sender wrote in the window.
pub(crate) fn automated_counts_line(lang: Lang, counts: &[AutomatedSenderCount]) -> Option<String> {
    if counts.is_empty() {
        return None;
    }
    let mut sentence = match lang {
        Lang::En => String::from("Plus automated mail: "),
        Lang::Fr => String::from("Plus de messages automatiques : "),
    };
    let shown = counts.len().min(AUTOMATED_LINE_CAP);
    let labels = counts[..shown]
        .iter()
        .map(|c| format!("{} ×{}", sanitize_line(&c.display), c.message_count));
    sentence.push_str(&labels.collect::<Vec<_>>().join(", "));
    if counts.len() > shown {
        let hidden = counts.len() - shown;
        let hidden_messages: u32 = counts[shown..].iter().map(|c| c.message_count).sum();
        let plural = if hidden_messages == 1 {
            "message"
        } else {
            "messages"
        };
        match lang {
            Lang::En => {
                sentence.push_str(&format!(", +{hidden} more ({hidden_messages} {plural})"));
            }
            Lang::Fr => {
                sentence.push_str(&format!(", +{hidden} autres ({hidden_messages} {plural})"));
            }
        }
    }
    sentence.push('.');
    Some(sentence)
}

/// The bridge rendering of a sender-list answer: one sanitized row
/// line per person, each followed by its indented note line, then the
/// automated-mail sentence (plain path) or the dropped-rows note when
/// either exists.
pub(crate) fn sender_list_bridge(
    lang: Lang,
    rows: &[FormRow],
    notes: &[NoteLine],
    tail: Option<&str>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        lines.push(row_line(lang, row));
        if let Some(note) = notes
            .iter()
            .find(|note| note.row_index as usize == index)
            .filter(|note| !note.text.is_empty())
        {
            lines.push(format!("  {}", sanitize_line(&note.text)));
        }
    }
    if let Some(tail) = tail {
        lines.push(tail.to_string());
    }
    lines.join("\n")
}

/// Appended to a sender-list answer when the picker dropped invented
/// or duplicate row numbers: the count of model output that never
/// became a row — nothing of the user's was ignored.
pub(crate) fn dropped_entries_note(lang: Lang, count: u32) -> String {
    match (lang, count) {
        (Lang::En, 1) => "1 invalid entry in the model's reply was discarded.".to_string(),
        (Lang::En, _) => format!("{count} invalid entries in the model's reply were discarded."),
        (Lang::Fr, 1) => "1 entrée non valide dans la réponse du modèle a été ignorée.".to_string(),
        (Lang::Fr, _) => {
            format!("{count} entrées non valides dans la réponse du modèle ont été ignorées.")
        }
    }
}

/// Appended to a narrowed sender-list bridge when the one-liner's
/// verdicts (off-topic, or a reply that never became parseable)
/// filtered picked rows out of the answer.
pub(crate) fn filtered_picks_note(lang: Lang, count: u32) -> String {
    match (lang, count) {
        (Lang::En, 1) => "1 off-topic row was filtered from the picks.".to_string(),
        (Lang::En, _) => format!("{count} off-topic rows were filtered from the picks."),
        (Lang::Fr, 1) => "1 ligne hors sujet a été filtrée des résultats.".to_string(),
        (Lang::Fr, _) => format!("{count} lignes hors sujet ont été filtrées des résultats."),
    }
}

pub(crate) fn phase_searching(lang: Lang) -> String {
    match lang {
        Lang::En => "Looking through what I know…",
        Lang::Fr => "Je parcours ce que je sais…",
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

pub(crate) fn phase_waiting_model(lang: Lang) -> String {
    match lang {
        Lang::En => "Finishing a background task…",
        Lang::Fr => "Je termine une tâche en arrière-plan…",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_match_renders_both_languages() {
        assert_eq!(no_match(Lang::En), "I don't have anything on that.");
        assert_eq!(no_match(Lang::Fr), "Je n'ai rien à ce sujet.");
    }

    /// The import-gap no-match states the miss, the live counts, and
    /// the invitation to re-ask — without gating on completion.
    #[test]
    fn no_match_still_reading_renders_both_languages_with_counts() {
        assert_eq!(
            no_match_still_reading(Lang::En, 2_300, 18_000),
            "I haven't found anything on that — and I'm still reading your mail (2300 of 18000 messages so far), so it may just not have reached me. It's worth asking again later."
        );
        assert_eq!(
            no_match_still_reading(Lang::Fr, 2_300, 18_000),
            "Je n'ai rien trouvé à ce sujet — je suis encore en train de lire vos messages (2300 sur 18000 pour le moment), il est donc possible que cela ne me soit pas encore parvenu. Cela vaut la peine de redemander plus tard."
        );
    }

    #[test]
    fn still_reading_note_renders_both_languages_with_counts() {
        assert_eq!(
            still_reading_note(Lang::En, 2_300, 18_000),
            "I'm still reading your mail (2300 of 18000 messages so far) — it may just not have reached me. It's worth asking again later."
        );
        assert_eq!(
            still_reading_note(Lang::Fr, 2_300, 18_000),
            "Je suis encore en train de lire vos messages (2300 sur 18000 pour le moment) — il est possible que cela ne me soit pas encore parvenu. Cela vaut la peine de redemander plus tard."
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

    /// The busy sentence never borrows the warming-up wording — the
    /// two failure causes must stay distinguishable to the user.
    #[test]
    fn busy_is_distinct_from_unavailable_in_both_languages() {
        assert_eq!(
            busy(Lang::En),
            "The model was busy finishing a background task for too long — please try again in a moment."
        );
        assert_eq!(
            busy(Lang::Fr),
            "Le modèle a mis trop de temps à finir une tâche en arrière-plan — veuillez réessayer dans un instant."
        );
        assert_ne!(busy(Lang::En), unavailable(Lang::En));
        assert_ne!(busy(Lang::Fr), unavailable(Lang::Fr));
        assert_eq!(
            phase_waiting_model(Lang::En),
            "Finishing a background task…"
        );
        assert_eq!(
            phase_waiting_model(Lang::Fr),
            "Je termine une tâche en arrière-plan…"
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
    fn search_rows_renders_one_sanitized_line_per_row() {
        use super::super::form::RowKind;
        let rows = vec![
            FormRow {
                kind: RowKind::Message,
                subject: Some("Contract".to_string()),
                sender_display: Some("Sarah Chen".to_string()),
                sender_address: None,
                date_unix_s: Some(1_740_000_000),
                message_count: None,
                group: None,
            },
            FormRow {
                kind: RowKind::Message,
                subject: Some("forged\nsecond line".to_string()),
                sender_display: None,
                sender_address: None,
                date_unix_s: None,
                message_count: None,
                group: None,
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
            message_count: None,
            group: None,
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
    fn dropped_entries_note_pluralizes_both_languages() {
        assert_eq!(
            dropped_entries_note(Lang::En, 1),
            "1 invalid entry in the model's reply was discarded."
        );
        assert_eq!(
            dropped_entries_note(Lang::En, 2),
            "2 invalid entries in the model's reply were discarded."
        );
        assert_eq!(
            dropped_entries_note(Lang::Fr, 1),
            "1 entrée non valide dans la réponse du modèle a été ignorée."
        );
        assert_eq!(
            dropped_entries_note(Lang::Fr, 2),
            "2 entrées non valides dans la réponse du modèle ont été ignorées."
        );
    }

    #[test]
    fn filtered_picks_note_pluralizes_both_languages() {
        assert_eq!(
            filtered_picks_note(Lang::En, 1),
            "1 off-topic row was filtered from the picks."
        );
        assert_eq!(
            filtered_picks_note(Lang::En, 2),
            "2 off-topic rows were filtered from the picks."
        );
        assert_eq!(
            filtered_picks_note(Lang::Fr, 1),
            "1 ligne hors sujet a été filtrée des résultats."
        );
        assert_eq!(
            filtered_picks_note(Lang::Fr, 2),
            "2 lignes hors sujet ont été filtrées des résultats."
        );
    }

    /// The sender-list lead, byte-pinned in both languages including
    /// the 1-person and 1-day shapes: the lead opens with the window
    /// and a colon, days pluralize in English, and the French
    /// singular window drops the numeral. The narrowed window note
    /// shares the same window phrase, so day 1 agrees on both
    /// surfaces.
    #[test]
    fn sender_list_lead_and_window_sentences_render_both_languages() {
        assert_eq!(
            people_count_lead(Lang::En, 23, 14),
            "In the last 14 days, 23 people have written to you:"
        );
        assert_eq!(
            people_count_lead(Lang::En, 1, 1),
            "In the last 1 day, 1 person has written to you:"
        );
        assert_eq!(
            people_count_lead(Lang::Fr, 23, 14),
            "Ces 14 derniers jours, 23 personnes vous ont écrit :"
        );
        assert_eq!(
            people_count_lead(Lang::Fr, 1, 7),
            "Ces 7 derniers jours, 1 personne vous a écrit :"
        );
        assert_eq!(
            people_count_lead(Lang::Fr, 2, 1),
            "Ce dernier jour, 2 personnes vous ont écrit :"
        );
        assert_eq!(
            sender_window_note(Lang::En, 14),
            "People who wrote to you in the last 14 days."
        );
        assert_eq!(
            sender_window_note(Lang::En, 1),
            "People who wrote to you in the last 1 day."
        );
        assert_eq!(
            sender_window_note(Lang::Fr, 14),
            "Personnes qui vous ont écrit ces 14 derniers jours."
        );
        assert_eq!(
            sender_window_note(Lang::Fr, 1),
            "Personnes qui vous ont écrit ce dernier jour."
        );
    }

    #[test]
    fn sender_no_match_renders_both_languages() {
        assert_eq!(
            sender_no_match(Lang::En),
            "No one has written to you in this window."
        );
        assert_eq!(
            sender_no_match(Lang::Fr),
            "Personne ne vous a écrit pendant cette période."
        );
    }

    #[test]
    fn narrowed_sender_no_match_renders_both_languages() {
        assert_eq!(
            narrowed_sender_no_match(Lang::En),
            "None of the people who wrote to you match that."
        );
        assert_eq!(
            narrowed_sender_no_match(Lang::Fr),
            "Aucune des personnes qui vous ont écrit ne correspond à cela."
        );
    }

    /// The fact-layer hit sentence names its source in both languages
    /// and sanitizes the value line like every row field.
    #[test]
    fn facts_sentence_renders_both_languages() {
        assert_eq!(
            facts_sentence(Lang::En, "2026-11-15"),
            "From the fact layer: 2026-11-15."
        );
        assert_eq!(
            facts_sentence(Lang::Fr, "1,450.00 EUR"),
            "D'après la couche de faits : 1,450.00 EUR."
        );
        assert_eq!(
            facts_sentence(Lang::En, "hostile\nvalue"),
            "From the fact layer: hostile value."
        );
    }

    /// The previous-value sentence reads differently from the current
    /// one in both languages — the two versions must never be
    /// confusable — and sanitizes its value line the same way.
    #[test]
    fn previous_fact_sentence_is_distinct_from_current() {
        for lang in [Lang::En, Lang::Fr] {
            assert_ne!(
                facts_sentence(lang, "2026-01-10"),
                facts_previous_sentence(lang, "2026-01-10")
            );
        }
        assert_eq!(
            facts_previous_sentence(Lang::En, "2026-01-10"),
            "Previous value from the fact layer: 2026-01-10."
        );
        assert_eq!(
            facts_previous_sentence(Lang::Fr, "2026-01-10"),
            "Valeur précédente d'après la couche de faits : 2026-01-10."
        );
        assert_eq!(
            facts_previous_sentence(Lang::En, "hostile\nvalue"),
            "Previous value from the fact layer: hostile value."
        );
    }

    /// The fact note carries the kind label plus the source line;
    /// without a source it is the label alone.
    #[test]
    fn facts_note_carries_the_kind_label_and_source_line() {
        assert_eq!(
            facts_note(
                Lang::En,
                "deadline",
                Some("Entrance fascia project"),
                Some(1_740_000_000)
            ),
            "Deadline — Entrance fascia project (2025-02-19)"
        );
        assert_eq!(
            facts_note(Lang::Fr, "amount", Some("Facture Meridian"), None),
            "Montant — Facture Meridian"
        );
        assert_eq!(facts_note(Lang::En, "promise", None, None), "Promise");
        assert_eq!(facts_note(Lang::Fr, "status", None, None), "Statut");
        assert_eq!(facts_note(Lang::Fr, "hostile\nkind", None, None), "Fait");
    }

    /// The Previous note opens with the history marker in both
    /// languages, so the provenance line itself distinguishes history
    /// from the current note, which carries no marker.
    #[test]
    fn facts_previous_note_opens_with_the_history_marker() {
        assert_eq!(
            facts_previous_note(
                Lang::En,
                "deadline",
                Some("Entrance fascia project"),
                Some(1_740_000_000)
            ),
            "Previous value — Deadline — Entrance fascia project (2025-02-19)"
        );
        assert_eq!(
            facts_previous_note(Lang::Fr, "status", Some("Chantier public"), None),
            "Valeur précédente — Statut — Chantier public"
        );
        assert_eq!(
            facts_previous_note(Lang::En, "promise", None, None),
            "Previous value — Promise"
        );
        assert_ne!(
            facts_note(Lang::En, "promise", None, None),
            facts_previous_note(Lang::En, "promise", None, None)
        );
        assert_ne!(
            facts_note(Lang::Fr, "promise", None, None),
            facts_previous_note(Lang::Fr, "promise", None, None)
        );
    }

    /// The rejected-newer annotation renders in both languages.
    #[test]
    fn rejected_newer_note_renders_both_languages() {
        assert_eq!(
            rejected_newer_note(Lang::En),
            "a newer value on file was dismissed as wrong"
        );
        assert_eq!(
            rejected_newer_note(Lang::Fr),
            "une valeur plus récente a été écartée comme erronée"
        );
    }

    fn automated(display: &str, count: u32) -> AutomatedSenderCount {
        AutomatedSenderCount {
            display: display.to_string(),
            message_count: count,
        }
    }

    #[test]
    fn automated_counts_line_renders_both_languages() {
        let counts = [
            automated("service@brand.example", 5),
            automated("noreply@machines.example", 2),
        ];
        assert_eq!(
            automated_counts_line(Lang::En, &counts).as_deref(),
            Some("Plus automated mail: service@brand.example ×5, noreply@machines.example ×2.")
        );
        assert_eq!(
            automated_counts_line(Lang::Fr, &counts).as_deref(),
            Some("Plus de messages automatiques : service@brand.example ×5, noreply@machines.example ×2.")
        );
        assert_eq!(automated_counts_line(Lang::En, &[]), None);
    }

    /// Past five names the sentence truncates with a "+K more"
    /// suffix carrying the hidden senders' message total; a hostile
    /// display name sanitizes inside its label.
    #[test]
    fn automated_counts_line_caps_at_five_with_a_more_suffix() {
        let counts: Vec<_> = (0..7)
            .map(|i| automated(&format!("bot{i}@machines.example"), i + 1))
            .collect();
        assert_eq!(
            automated_counts_line(Lang::En, &counts).as_deref(),
            Some("Plus automated mail: bot0@machines.example ×1, bot1@machines.example ×2, bot2@machines.example ×3, bot3@machines.example ×4, bot4@machines.example ×5, +2 more (13 messages).")
        );
        assert_eq!(
            automated_counts_line(Lang::Fr, &counts).as_deref(),
            Some("Plus de messages automatiques : bot0@machines.example ×1, bot1@machines.example ×2, bot2@machines.example ×3, bot3@machines.example ×4, bot4@machines.example ×5, +2 autres (13 messages).")
        );
        // A single hidden message spells the singular label.
        let mut one_hidden_message = counts;
        one_hidden_message.truncate(5);
        one_hidden_message.push(automated("bot9@machines.example", 1));
        assert_eq!(
            automated_counts_line(Lang::En, &one_hidden_message).as_deref(),
            Some("Plus automated mail: bot0@machines.example ×1, bot1@machines.example ×2, bot2@machines.example ×3, bot3@machines.example ×4, bot4@machines.example ×5, +1 more (1 message).")
        );
        let hostile = [automated("line\nbreak", 1)];
        assert_eq!(
            automated_counts_line(Lang::En, &hostile).as_deref(),
            Some("Plus automated mail: line break ×1.")
        );
    }

    /// The sender-list bridge renders row lines with indented notes
    /// and the tail sentence on its own line.
    #[test]
    fn sender_list_bridge_renders_rows_notes_and_tail() {
        use super::super::form::{NoteLine, RowKind};
        let rows = vec![
            FormRow {
                kind: RowKind::Person,
                subject: Some("Loft plans".to_string()),
                sender_display: Some("Noa Sender".to_string()),
                sender_address: Some("noa@humans.example".to_string()),
                date_unix_s: Some(1_740_000_000),
                message_count: Some(3),
                group: None,
            },
            FormRow {
                kind: RowKind::Person,
                subject: None,
                sender_display: Some("Bare Sender".to_string()),
                sender_address: Some("bare@humans.example".to_string()),
                date_unix_s: None,
                message_count: None,
                group: None,
            },
        ];
        let notes = vec![NoteLine {
            row_index: 0,
            text: "writes about the loft".to_string(),
        }];
        assert_eq!(
            sender_list_bridge(Lang::En, &rows, &notes, None),
            "Noa Sender — Loft plans (2025-02-19)\n  writes about the loft\nBare Sender — (no subject)"
        );
        assert_eq!(
            sender_list_bridge(Lang::Fr, &rows, &[], Some("tail.")),
            "Noa Sender — Loft plans (2025-02-19)\nBare Sender — (sans objet)\ntail."
        );
        // An empty row set with a tail renders the tail alone.
        assert_eq!(
            sender_list_bridge(Lang::En, &[], &[], Some("tail.")),
            "tail."
        );
    }

    #[test]
    fn phases_render_both_languages() {
        assert_eq!(phase_searching(Lang::En), "Looking through what I know…");
        assert_eq!(phase_searching(Lang::Fr), "Je parcours ce que je sais…");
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
