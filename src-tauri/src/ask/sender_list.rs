//! The sender-list answer path over the rollup: the digest-line
//! renderer and the two answer shapes behind the `list_senders`
//! action. The plain question (no terms) answers deterministically —
//! every person row plus the automated-mail sentence, zero model
//! calls. Terms narrow the answer through the source-neutral picker
//! and one-liner: every picked row is verified exactly once,
//! verdict-dropped rows (off-topic or fail-closed) filter out and are
//! counted, and any transport failure abandons the whole run — a
//! partially verified list is never presented. Mail vocabulary
//! (names, addresses, subjects, counts) is rendered HERE — the picker
//! and one-liner stay source-neutral.

use crate::ask::fixed;
use crate::ask::form::{FormRow, Lang, NoteLine, RowKind};
use crate::ask::oneliner::{self, OneLinerOutcome, OneLinerSelector};
use crate::ask::picker::{self, SectionSelector, Selection};
use crate::ask::senders::rollup::{SenderRollup, SenderRow};

/// One person row per human sender: the rollup row's summary rendered
/// as a typed form row, sanitized at construction like every other
/// row source.
fn person_row(sender: &SenderRow) -> FormRow {
    FormRow {
        kind: RowKind::Person,
        subject: (!sender.latest_subject.is_empty())
            .then(|| fixed::sanitize_line(&sender.latest_subject)),
        sender_display: Some(fixed::sanitize_line(&sender.display)),
        sender_address: Some(fixed::sanitize_line(&sender.address)),
        date_unix_s: Some(sender.latest_date_unix),
        message_count: Some(sender.message_count),
        group: Some(sender.group),
    }
}

/// Person rows for the plain path: every human sender, uncapped.
pub(crate) fn person_rows(rollup: &SenderRollup) -> Vec<FormRow> {
    rollup.people.iter().map(person_row).collect()
}

/// The neutral digest line for one sender — everything the picker
/// handout and the one-liner verdict may see, on a single line.
pub(crate) fn digest_line(sender: &SenderRow) -> String {
    let plural = if sender.message_count == 1 {
        "message"
    } else {
        "messages"
    };
    let subject = if sender.latest_subject.is_empty() {
        "(no subject)"
    } else {
        &sender.latest_subject
    };
    format!(
        "{} <{}>, {} {}, latest: {} ({})",
        fixed::sanitize_line(&sender.display),
        fixed::sanitize_line(&sender.address),
        sender.message_count,
        plural,
        fixed::sanitize_line(subject),
        fixed::epoch_to_date(sender.latest_date_unix)
    )
}

/// What the narrowed path concluded; ask_once maps each terminal to
/// its outcome form and fixed sentence.
pub(crate) enum Narrowed {
    /// Verified rows, their note lines, the picker's
    /// invented/duplicate drop count, and the verification counts:
    /// `picked` rows entered the one-liner, verdicts `filtered` the
    /// rest out.
    Answer {
        rows: Vec<FormRow>,
        notes: Vec<NoteLine>,
        dropped_rows: u32,
        picked: u32,
        filtered: u32,
    },
    /// Every section answered NONE, or every picked row dropped as
    /// irrelevant: the honest empty answer, carrying the same
    /// verification counts.
    NoMatch {
        dropped_rows: u32,
        picked: u32,
        filtered: u32,
    },
    /// A section's reply stayed unparseable after its one corrective
    /// retry — no partial selection is ever presented as complete.
    Unusable,
    /// A completion call failed at the transport level — at the
    /// picker, or at any picked row's one-liner call.
    Unavailable,
}

/// The narrowed sender list: render digest lines, let the picker
/// select by `criterion`, then verify each picked row with the
/// one-liner. Rows the verdicts drop (off-topic, or a reply that
/// never became parseable) filter out and count into `filtered`; a
/// verified row keeps its seat with its line as a note unless the
/// digit fence dropped it; ANY transport failure — picker or
/// one-liner — abandons the run as Unavailable, so verified and
/// unverified rows never mix. Note indices anchor into the RETURNED
/// rows, after verdict drops.
pub(crate) fn narrowed(
    rollup: &SenderRollup,
    criterion: &str,
    lang: Lang,
    selector: &mut dyn SectionSelector,
    oneliner: &mut dyn OneLinerSelector,
) -> Narrowed {
    let lines: Vec<String> = rollup.people.iter().map(digest_line).collect();
    match picker::select_rows(&lines, criterion, lang, selector) {
        Selection::Unavailable => Narrowed::Unavailable,
        Selection::Unusable { .. } => Narrowed::Unusable,
        Selection::Empty { dropped_rows, .. } => Narrowed::NoMatch {
            dropped_rows: dropped_rows as u32,
            picked: 0,
            filtered: 0,
        },
        Selection::Selected {
            rows: picked,
            dropped_rows,
            ..
        } => {
            let total_picked = picked.len() as u32;
            let mut rows: Vec<FormRow> = Vec::new();
            let mut notes: Vec<NoteLine> = Vec::new();
            for index in picked {
                match oneliner::describe_row(&lines[index], criterion, lang, oneliner) {
                    OneLinerOutcome::Unavailable => return Narrowed::Unavailable,
                    OneLinerOutcome::Judged {
                        relevant: false, ..
                    } => {}
                    verdict => {
                        let note = match verdict {
                            OneLinerOutcome::Judged {
                                line: Some(line), ..
                            } => Some(line),
                            _ => None,
                        };
                        let row_index = rows.len() as u32;
                        rows.push(person_row(&rollup.people[index]));
                        if let Some(text) = note {
                            notes.push(NoteLine { row_index, text });
                        }
                    }
                }
            }
            let filtered = total_picked - rows.len() as u32;
            if rows.is_empty() {
                Narrowed::NoMatch {
                    dropped_rows: dropped_rows as u32,
                    picked: total_picked,
                    filtered,
                }
            } else {
                Narrowed::Answer {
                    rows,
                    notes,
                    dropped_rows: dropped_rows as u32,
                    picked: total_picked,
                    filtered,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(address: &str, display: &str, count: u32, subject: &str, date: i64) -> SenderRow {
        SenderRow {
            address: address.to_string(),
            display: display.to_string(),
            message_count: count,
            latest_subject: subject.to_string(),
            latest_date_unix: date,
            group: 0,
        }
    }

    #[test]
    fn digest_line_carries_name_address_count_subject_and_date() {
        assert_eq!(
            digest_line(&row(
                "noa@humans.example",
                "Noa Sender",
                3,
                "Loft plans",
                1_740_000_000
            )),
            "Noa Sender <noa@humans.example>, 3 messages, latest: Loft plans (2025-02-19)"
        );
        assert_eq!(
            digest_line(&row(
                "solo@humans.example",
                "Solo Sender",
                1,
                "note",
                1_740_000_000
            )),
            "Solo Sender <solo@humans.example>, 1 message, latest: note (2025-02-19)"
        );
        assert_eq!(
            digest_line(&row("bare@humans.example", "bare@humans.example", 1, "", 0)),
            "bare@humans.example <bare@humans.example>, 1 message, latest: (no subject) (1970-01-01)"
        );
    }

    /// The digest is the model's only view of a sender: a forged
    /// newline in any field folds before the line reaches a prompt.
    #[test]
    fn digest_line_sanitizes_every_field() {
        assert_eq!(
            digest_line(&row(
                "a@x.test\ninjected",
                "Ev\nil",
                2,
                "sub\nject",
                1_740_000_000
            )),
            "Ev il <a@x.test injected>, 2 messages, latest: sub ject (2025-02-19)"
        );
    }

    #[test]
    fn person_rows_render_every_sender_as_a_counted_person_row() {
        let rollup = SenderRollup {
            people: vec![
                SenderRow {
                    group: 1,
                    ..row(
                        "noa@humans.example",
                        "Noa Sender",
                        3,
                        "Loft plans",
                        1_740_000_000,
                    )
                },
                row(
                    "bare@humans.example",
                    "bare@humans.example",
                    1,
                    "",
                    1_740_000_100,
                ),
            ],
            automated: Vec::new(),
        };
        assert_eq!(
            person_rows(&rollup),
            vec![
                FormRow {
                    kind: RowKind::Person,
                    subject: Some("Loft plans".to_string()),
                    sender_display: Some("Noa Sender".to_string()),
                    sender_address: Some("noa@humans.example".to_string()),
                    date_unix_s: Some(1_740_000_000),
                    message_count: Some(3),
                    group: Some(1),
                },
                FormRow {
                    kind: RowKind::Person,
                    subject: None,
                    sender_display: Some("bare@humans.example".to_string()),
                    sender_address: Some("bare@humans.example".to_string()),
                    date_unix_s: Some(1_740_000_100),
                    message_count: Some(1),
                    group: Some(0),
                },
            ]
        );
    }
}
