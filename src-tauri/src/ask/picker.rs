//! Source-neutral sectioned selection: the model picks rows from a
//! numbered list. The caller hands in already-rendered digest lines
//! and a criterion; this module knows nothing about where the lines
//! came from — email is the first source, not the frame. Lines go to
//! the model one section at a time under per-section numbering
//! (1..=K per section); each reply passes through the pure validator
//! this module owns (shared with the pick-stress battery). Invented
//! and duplicate numbers drop silently into a counter — drop, don't
//! redo; only a fully-unparseable reply earns ONE corrective retry;
//! a transport failure is the honest Unavailable terminal and never
//! retries; NONE is a valid empty selection.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::ask::form::Lang;
use crate::mlx::complete::{complete_with_messages, CompletionOutcome};

/// Rows per selection section; 40 is the value the pick-stress
/// battery validated.
pub(crate) const SECTION_SIZE: usize = 40;
/// Reply budget: up to 40 in-range numbers plus separators.
pub(crate) const PICK_MAX_TOKENS: u32 = 256;
/// Selection prefill is ~1k tokens with a short decode; the battery's
/// p95 stayed under 5.1s. Generous headroom that still fails honestly
/// instead of freezing the chat panel.
const SECTION_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// The one corrective retry, sent back with the failed reply when a
/// section's answer is not a list of row numbers at all.
pub(crate) const CORRECTIVE_INSTRUCTION: &str = "That reply is not a list of row numbers. Reply again with ONLY the row numbers of the matching rows, separated by commas — no other text. If no rows match, reply NONE.";

// ---- pure reply validator (shared with the pick-stress battery) ----

/// Classification of one model reply against one section's number
/// range. NONE and a clean number list are the two valid shapes;
/// everything else is catalogued, not guessed at.
#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct PickValidation {
    /// In-range numbers, deduped, ascending.
    pub(crate) picks: Vec<u32>,
    /// In-range numbers in first-appearance order, deduped — the
    /// order rows enter the selection.
    pub(crate) appearance: Vec<u32>,
    /// Integers outside [min, max] — one entry per occurrence.
    pub(crate) invented: Vec<i64>,
    /// One entry per DROPPED repeat of an in-range number ("12,12,12"
    /// keeps one pick and counts two drops).
    pub(crate) duplicates: Vec<u32>,
    /// Tokens that are not integers at all.
    pub(crate) garbage: Vec<String>,
    pub(crate) none_reply: bool,
    pub(crate) empty: bool,
}

impl PickValidation {
    /// A reply worth a fixture: any format failure (garbage tokens or
    /// an empty reply) or any invented/duplicate number. Consumed by
    /// the pick-stress battery and the validator tests only.
    #[cfg(test)]
    pub(crate) fn is_failure(&self) -> bool {
        self.empty
            || !self.garbage.is_empty()
            || !self.invented.is_empty()
            || !self.duplicates.is_empty()
    }

    /// Parsed on the first pass: no garbage tokens, not empty. NONE
    /// and clean lists both count; fences are stripped, not failed.
    pub(crate) fn parsed_first_pass(&self) -> bool {
        !self.empty && self.garbage.is_empty()
    }
}

/// Strip surrounding whitespace and a markdown code fence wrapping the
/// whole reply (a leading ``` line and a trailing one).
fn strip_fences(raw: &str) -> String {
    let mut lines: Vec<&str> = raw.trim().lines().collect();
    if lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with("```"))
    {
        lines.remove(0);
        if lines
            .last()
            .is_some_and(|l| l.trim_start().starts_with("```"))
        {
            lines.pop();
        }
    }
    lines.join("\n").trim().to_string()
}

/// Tokenize a stripped reply: split on commas, newlines, tabs, and
/// spaces; a standalone "and" (case-insensitive) separates numbers
/// too ("3 and 7") and is dropped. Empty tokens (trailing commas) are
/// skipped, not garbage.
fn number_tokens(text: &str) -> Vec<String> {
    text.split([',', '\n', '\r', '\t', ' '])
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case("and"))
        .map(str::to_string)
        .collect()
}

pub(crate) fn validate_reply(raw: &str, min: u32, max: u32) -> PickValidation {
    let mut out = PickValidation::default();
    let text = strip_fences(raw);
    if text.is_empty() {
        out.empty = true;
        return out;
    }
    if text.eq_ignore_ascii_case("none") {
        out.none_reply = true;
        return out;
    }
    let mut occurrences: BTreeMap<u32, usize> = BTreeMap::new();
    for token in number_tokens(&text) {
        match token.parse::<i64>() {
            Ok(n) if (min as i64..=max as i64).contains(&n) => {
                let count = occurrences.entry(n as u32).or_insert(0);
                if *count == 0 {
                    out.appearance.push(n as u32);
                }
                *count += 1;
            }
            Ok(n) => out.invented.push(n),
            Err(_) => out.garbage.push(token),
        }
    }
    for (number, count) in occurrences {
        out.picks.push(number);
        for _ in 1..count {
            out.duplicates.push(number);
        }
    }
    out
}

// ---- prompt ----

/// Number the section's digest lines 1..=K. Lines arrive
/// already-rendered; the picker owns only the numbers.
fn numbered_handout(section: &[String]) -> String {
    let mut out = String::new();
    for (pos, line) in section.iter().enumerate() {
        out.push_str(&format!("{}. {}\n", pos + 1, line));
    }
    out
}

/// Single user message, no system role (router seam convention).
/// `max` is the section's top displayed number; per-section
/// numbering always starts at 1.
fn selection_prompt(criterion: &str, max: u32, handout: &str) -> String {
    format!(
        "You are selecting rows from a numbered list.\n\
         \n\
         Select every row that matches this criterion: {criterion}. If the criterion names a specific word, a row matches only if that word appears on its own as a whole word — a longer word or compound that merely contains it does NOT match ('lofty' and 'LOFT-STORAGE' do not match the word 'loft').\n\
         \n\
         Reply with ONLY the row numbers of the matching rows, separated by commas.\n\
         Do not explain. Do not output 0 or any number outside 1 to {max}.\n\
         If no rows match, reply NONE.\n\
         \n\
         {handout}"
    )
}

// ---- completion seam ----

/// One selection completion per section: the picker's only LLM seam,
/// shaped like the router seam — `None` is the first shot;
/// `Some((failed, instruction))` sends the failed assistant reply
/// back for one correction under the given instruction. Injected so
/// tests can script outcomes.
pub(crate) trait SectionSelector {
    fn select(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String>;
}

/// The live selector over the non-tools completion path: temperature
/// 0, `enable_thinking: false`, non-streaming, bounded tokens.
/// Errors are the completion layer's FIXED STRINGS (PII rule:
/// nothing logged, nothing echoed).
pub(crate) struct MlxSectionSelector {
    agent: ureq::Agent,
    base_url: String,
    model: String,
}

impl MlxSectionSelector {
    pub(crate) fn new(base_url: &str, model: &str) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(10))
                .timeout_read(SECTION_READ_TIMEOUT)
                .build(),
            base_url: base_url.to_string(),
            model: model.to_string(),
        }
    }
}

impl SectionSelector for MlxSectionSelector {
    fn select(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String> {
        let mut messages: Vec<(&str, &str)> = vec![("user", prompt)];
        if let Some((failed, instruction)) = corrective_for {
            messages.push(("assistant", failed.content.as_str()));
            messages.push(("user", instruction));
        }
        complete_with_messages(
            &self.agent,
            &self.base_url,
            &self.model,
            &messages,
            PICK_MAX_TOKENS,
            0.0,
            false,
        )
    }
}

// ---- outcome ----

/// Diagnostics for one section's selection call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SectionReport {
    /// Caller-global index of the section's first row.
    pub(crate) first_row: usize,
    /// How many rows the section covered.
    pub(crate) row_count: usize,
    /// The first reply was unparseable and one corrective retry ran.
    pub(crate) retried: bool,
    /// The section's final reply was NONE.
    pub(crate) none_reply: bool,
}

/// A finished selection. `Selected`/`Empty` carry the request's
/// language so the answer form folds without extra context. The two
/// terminals are honest: a section that stayed unparseable, or a
/// transport failure, abandons the whole run — a partial selection is
/// never presented as complete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    Selected {
        /// Caller-global row indices, deduped, order of appearance.
        rows: Vec<usize>,
        /// Invented or duplicate numbers dropped across all sections.
        dropped_rows: usize,
        sections: Vec<SectionReport>,
        lang: Lang,
    },
    /// Every section answered NONE, or every emitted number dropped
    /// as invented — a valid empty selection.
    Empty {
        dropped_rows: usize,
        sections: Vec<SectionReport>,
        lang: Lang,
    },
    /// A section's reply stayed unparseable after its one corrective
    /// retry; the run stopped at that section.
    Unusable { sections: Vec<SectionReport> },
    /// A completion call failed at the transport level; never retried.
    Unavailable,
}

/// A reply is unusable as a selection when it never parsed OR its
/// generation stopped at the token limit — a truncated number list is
/// cut evidence, never a complete selection, whatever it happens to
/// contain.
fn truncated(outcome: &CompletionOutcome) -> bool {
    outcome.finish_reason.as_deref() == Some("length")
}

/// Run the sectioned selection over `lines`: one completion per
/// section, per-section numbers mapped back to caller-global row
/// indices.
pub(crate) fn select_rows(
    lines: &[String],
    criterion: &str,
    lang: Lang,
    selector: &mut dyn SectionSelector,
) -> Selection {
    let mut sections: Vec<SectionReport> = Vec::new();
    let mut rows: Vec<usize> = Vec::new();
    let mut dropped_rows = 0usize;
    for (index, section) in lines.chunks(SECTION_SIZE).enumerate() {
        let offset = index * SECTION_SIZE;
        let max = section.len() as u32;
        let prompt = selection_prompt(criterion, max, &numbered_handout(section));
        let first = match selector.select(&prompt, None) {
            Ok(outcome) => outcome,
            Err(_) => return Selection::Unavailable,
        };
        let mut validation = validate_reply(&first.content, 1, max);
        let mut retried = false;
        if !validation.parsed_first_pass() || truncated(&first) {
            retried = true;
            let retry = match selector.select(&prompt, Some((&first, CORRECTIVE_INSTRUCTION))) {
                Ok(outcome) => outcome,
                Err(_) => return Selection::Unavailable,
            };
            validation = validate_reply(&retry.content, 1, max);
            if !validation.parsed_first_pass() || truncated(&retry) {
                sections.push(SectionReport {
                    first_row: offset,
                    row_count: section.len(),
                    retried,
                    none_reply: false,
                });
                return Selection::Unusable { sections };
            }
        }
        dropped_rows += validation.invented.len() + validation.duplicates.len();
        for pick in &validation.appearance {
            rows.push(offset + *pick as usize - 1);
        }
        sections.push(SectionReport {
            first_row: offset,
            row_count: section.len(),
            retried,
            none_reply: validation.none_reply,
        });
    }
    if rows.is_empty() {
        Selection::Empty {
            dropped_rows,
            sections,
            lang,
        }
    } else {
        Selection::Selected {
            rows,
            dropped_rows,
            sections,
            lang,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(content: &str) -> CompletionOutcome {
        CompletionOutcome {
            content: content.to_string(),
            finish_reason: None,
            tool_calls: None,
        }
    }

    /// A reply whose generation stopped at the token limit: cut
    /// evidence, treated as unparseable whatever its content says.
    fn cut_off(content: &str) -> CompletionOutcome {
        CompletionOutcome {
            content: content.to_string(),
            finish_reason: Some("length".to_string()),
            tool_calls: None,
        }
    }

    fn lines(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("digest line {i}")).collect()
    }

    /// Test-only scripted selector: pops one reply per call, recording
    /// every prompt and how the corrective retry was framed.
    struct FakeSelector {
        replies: Vec<Result<CompletionOutcome, String>>,
        calls: usize,
        prompts: Vec<String>,
        corrective_instructions: Vec<&'static str>,
    }

    impl FakeSelector {
        fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
            Self {
                replies,
                calls: 0,
                prompts: Vec::new(),
                corrective_instructions: Vec::new(),
            }
        }
    }

    impl SectionSelector for FakeSelector {
        fn select(
            &mut self,
            prompt: &str,
            corrective_for: Option<(&CompletionOutcome, &'static str)>,
        ) -> Result<CompletionOutcome, String> {
            self.calls += 1;
            self.prompts.push(prompt.to_string());
            if let Some((_, instruction)) = corrective_for {
                self.corrective_instructions.push(instruction);
            }
            if self.replies.is_empty() {
                // Shape-only message: naming the call class pinpoints
                // which seam ran out of script.
                return Err(format!(
                    "no scripted replies left: call #{} wanted {}",
                    self.calls,
                    if corrective_for.is_some() {
                        "a corrective retry"
                    } else {
                        "a first section call"
                    }
                ));
            }
            self.replies.remove(0)
        }
    }

    // ---- validator classification ----

    #[test]
    fn validator_clean_mixed_list_parses_all() {
        let v = validate_reply("3, 7, 12", 1, 40);
        assert_eq!(v.picks, vec![3, 7, 12]);
        assert!(v.invented.is_empty() && v.duplicates.is_empty() && v.garbage.is_empty());
        assert!(v.parsed_first_pass());
    }

    #[test]
    fn validator_invented_numbers_are_out_of_range_integers() {
        let v = validate_reply("3, 45, 0, -2", 1, 40);
        assert_eq!(v.picks, vec![3]);
        assert_eq!(v.invented, vec![45, 0, -2]);
        assert!(v.duplicates.is_empty() && v.garbage.is_empty());
    }

    #[test]
    fn validator_duplicates_count_every_dropped_repeat() {
        let v = validate_reply("5, 5, 9, 12, 12, 12", 1, 40);
        assert_eq!(v.picks, vec![5, 9, 12]);
        assert_eq!(v.duplicates, vec![5, 12, 12]);
        assert!(v.invented.is_empty() && v.garbage.is_empty());
    }

    #[test]
    fn validator_prose_and_punctuated_numbers_are_garbage() {
        let v = validate_reply("The matching rows are 3 and 7.", 1, 40);
        assert_eq!(v.picks, vec![3]);
        assert_eq!(v.garbage, vec!["The", "matching", "rows", "are", "7."]);
        assert!(!v.parsed_first_pass());
        assert!(v.is_failure());
    }

    #[test]
    fn validator_none_is_a_valid_reply() {
        let v = validate_reply("NONE", 1, 40);
        assert!(v.none_reply);
        assert!(v.picks.is_empty());
        assert!(v.parsed_first_pass());
        assert!(!v.is_failure());
        assert!(validate_reply("none", 1, 40).none_reply);
    }

    #[test]
    fn validator_empty_and_blank_replies_are_empty() {
        assert!(validate_reply("", 1, 40).empty);
        assert!(validate_reply("  \n\t", 1, 40).empty);
        assert!(!validate_reply("", 1, 40).parsed_first_pass());
    }

    #[test]
    fn validator_strips_markdown_fences() {
        let v = validate_reply("```\n1, 2, 3\n```", 1, 40);
        assert_eq!(v.picks, vec![1, 2, 3]);
        assert!(v.garbage.is_empty() && v.parsed_first_pass());
    }

    #[test]
    fn validator_newline_and_and_separated_lists_parse() {
        let v = validate_reply("4\n5\n6", 1, 40);
        assert_eq!(v.picks, vec![4, 5, 6]);
        let v = validate_reply("3 and 8 AND 11", 1, 40);
        assert_eq!(v.picks, vec![3, 8, 11]);
        assert!(v.garbage.is_empty());
    }

    #[test]
    fn validator_word_bearing_and_is_not_a_separator() {
        // "Anderson" contains "and" but is one token — garbage, not split.
        let v = validate_reply("2, Anderson", 1, 40);
        assert_eq!(v.picks, vec![2]);
        assert_eq!(v.garbage, vec!["Anderson"]);
    }

    #[test]
    fn validator_range_basics_at_boundaries() {
        let v = validate_reply("1, 40", 1, 40);
        assert_eq!(v.picks, vec![1, 40]);
        let v = validate_reply("41, 80", 41, 80);
        assert_eq!(v.picks, vec![41, 80]);
        assert!(v.invented.is_empty());
        let v = validate_reply("5, 39", 41, 80);
        assert_eq!(v.invented, vec![5, 39]);
        assert!(v.picks.is_empty());
    }

    #[test]
    fn validator_appearance_keeps_first_seen_order() {
        let v = validate_reply("9, 3, 9, 7", 1, 40);
        assert_eq!(v.picks, vec![3, 7, 9]);
        assert_eq!(v.appearance, vec![9, 3, 7]);
        assert_eq!(v.duplicates, vec![9]);
        assert!(validate_reply("NONE", 1, 40).appearance.is_empty());
    }

    // ---- prompt bytes ----

    #[test]
    fn handout_numbers_lines_per_section() {
        let handout = numbered_handout(&lines(3));
        assert_eq!(
            handout,
            "1. digest line 0\n2. digest line 1\n3. digest line 2\n"
        );
    }

    #[test]
    fn prompt_states_criterion_range_and_prohibitions() {
        let p = selection_prompt("the subject mentions loft", 40, "1. A B\n");
        assert!(p.contains("You are selecting rows from a numbered list."));
        assert!(p.contains("matches this criterion: the subject mentions loft"));
        assert!(p.contains(
            "If the criterion names a specific word, a row matches only if that word appears on its own as a whole word"
        ));
        assert!(p.contains("'lofty' and 'LOFT-STORAGE' do not match the word 'loft'"));
        assert!(p.contains("ONLY the row numbers"));
        assert!(p.contains("Do not explain. Do not output 0 or any number outside 1 to 40."));
        assert!(p.contains("If no rows match, reply NONE."));
    }

    #[test]
    fn corrective_instruction_demands_only_row_numbers() {
        assert!(CORRECTIVE_INSTRUCTION.contains("not a list of row numbers"));
        assert!(CORRECTIVE_INSTRUCTION.contains("ONLY the row numbers"));
        assert!(CORRECTIVE_INSTRUCTION.contains("no other text"));
        assert!(CORRECTIVE_INSTRUCTION.contains("reply NONE"));
    }

    // ---- sectioning boundaries ----

    #[test]
    fn exactly_forty_rows_stay_one_section() {
        let mut selector = FakeSelector::new(vec![Ok(reply("1"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        assert!(matches!(selection, Selection::Selected { .. }));
        assert_eq!(selector.calls, 1);
        assert!(selector.prompts[0].contains("outside 1 to 40."));
        assert!(selector.prompts[0].contains("40. digest line 39\n"));
    }

    #[test]
    fn forty_one_rows_split_into_a_one_row_second_section() {
        let mut selector = FakeSelector::new(vec![Ok(reply("1")), Ok(reply("NONE"))]);
        let selection = select_rows(&lines(41), "c", Lang::En, &mut selector);
        assert!(matches!(selection, Selection::Selected { .. }));
        assert_eq!(selector.calls, 2);
        assert!(selector.prompts[1].contains("outside 1 to 1."));
        assert!(selector.prompts[1].contains("1. digest line 40\n"));
    }

    #[test]
    fn eighty_rows_are_two_full_sections() {
        let mut selector = FakeSelector::new(vec![Ok(reply("NONE")), Ok(reply("NONE"))]);
        let selection = select_rows(&lines(80), "c", Lang::En, &mut selector);
        assert!(matches!(selection, Selection::Empty { .. }));
        assert_eq!(selector.calls, 2);
        assert!(selector.prompts[0].contains("outside 1 to 40."));
        assert!(selector.prompts[1].contains("outside 1 to 40."));
    }

    // ---- selection flow ----

    #[test]
    fn per_section_numbers_map_to_global_rows_across_sections() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("1, 40")),
            Ok(reply("2, 5")),
            Ok(reply("NONE")),
        ]);
        let selection = select_rows(&lines(85), "c", Lang::Fr, &mut selector);
        let Selection::Selected {
            rows,
            dropped_rows,
            sections,
            lang,
        } = selection
        else {
            panic!("expected a selected outcome, got {selection:?}");
        };
        assert_eq!(rows, vec![0, 39, 41, 44]);
        assert_eq!(dropped_rows, 0);
        assert_eq!(lang, Lang::Fr);
        assert_eq!(
            sections,
            vec![
                SectionReport {
                    first_row: 0,
                    row_count: 40,
                    retried: false,
                    none_reply: false
                },
                SectionReport {
                    first_row: 40,
                    row_count: 40,
                    retried: false,
                    none_reply: false
                },
                SectionReport {
                    first_row: 80,
                    row_count: 5,
                    retried: false,
                    none_reply: true
                },
            ]
        );
        // Per-section numbering: every handout restarts at 1.
        assert!(selector.prompts[1].contains("1. digest line 40"));
        assert!(selector.prompts[2].contains("1. digest line 80"));
        assert!(selector.corrective_instructions.is_empty());
    }

    #[test]
    fn invented_numbers_drop_and_count() {
        let mut selector = FakeSelector::new(vec![Ok(reply("3, 45, 0"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Selected {
            rows, dropped_rows, ..
        } = selection
        else {
            panic!("expected a selected outcome, got {selection:?}");
        };
        assert_eq!(rows, vec![2]);
        assert_eq!(dropped_rows, 2);
        assert_eq!(selector.calls, 1, "invented numbers drop, never redo");
    }

    #[test]
    fn duplicate_numbers_dedup_and_count_every_extra_occurrence() {
        let mut selector = FakeSelector::new(vec![Ok(reply("5, 5, 9, 12, 12, 12"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Selected {
            rows, dropped_rows, ..
        } = selection
        else {
            panic!("expected a selected outcome, got {selection:?}");
        };
        assert_eq!(rows, vec![4, 8, 11]);
        assert_eq!(dropped_rows, 3, "one extra 5 plus two extra 12s");
    }

    #[test]
    fn rows_keep_order_of_appearance() {
        let mut selector = FakeSelector::new(vec![Ok(reply("9, 3, 9"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Selected {
            rows, dropped_rows, ..
        } = selection
        else {
            panic!("expected a selected outcome, got {selection:?}");
        };
        assert_eq!(rows, vec![8, 2]);
        assert_eq!(dropped_rows, 1);
    }

    #[test]
    fn garbage_reply_gets_one_corrective_retry_that_can_succeed() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("The matching rows are 3 and 7.")),
            Ok(reply("3, 7")),
        ]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Selected { rows, sections, .. } = selection else {
            panic!("expected a selected outcome, got {selection:?}");
        };
        assert_eq!(rows, vec![2, 6]);
        assert_eq!(selector.calls, 2);
        assert_eq!(
            selector.corrective_instructions,
            vec![CORRECTIVE_INSTRUCTION]
        );
        assert!(sections[0].retried);
    }

    #[test]
    fn garbage_twice_is_unusable_with_no_second_retry() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("maybe these ones")),
            Ok(reply("still not numbers")),
        ]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Unusable { sections } = selection else {
            panic!("expected an unusable outcome, got {selection:?}");
        };
        assert_eq!(selector.calls, 2, "exactly one corrective retry");
        assert_eq!(sections.len(), 1);
        assert!(sections[0].retried);
        assert!(!sections[0].none_reply);
    }

    /// A length-truncated reply is unparseable even when its content
    /// looks like a clean list: the cut means evidence is missing, so
    /// the corrective retry runs — and a clean retry recovers.
    #[test]
    fn length_truncated_first_reply_retries_once_and_can_recover() {
        let mut selector = FakeSelector::new(vec![Ok(cut_off("1, 2, 3")), Ok(reply("1, 2"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Selected { rows, sections, .. } = selection else {
            panic!("expected a selected outcome, got {selection:?}");
        };
        assert_eq!(rows, vec![0, 1]);
        assert_eq!(selector.calls, 2);
        assert_eq!(
            selector.corrective_instructions,
            vec![CORRECTIVE_INSTRUCTION]
        );
        assert!(sections[0].retried);
    }

    /// A retry that also stopped at the token limit stays unparseable:
    /// the honest Unusable terminal, never a selection built on cut
    /// output.
    #[test]
    fn length_truncated_retry_is_unusable() {
        let mut selector = FakeSelector::new(vec![Ok(cut_off("1, 2")), Ok(cut_off("1, 2"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        assert!(matches!(selection, Selection::Unusable { .. }));
        assert_eq!(selector.calls, 2, "exactly one corrective retry");
    }

    #[test]
    fn transport_failure_is_unavailable_and_never_retried() {
        let mut selector = FakeSelector::new(vec![Err("completion request failed".to_string())]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        assert_eq!(selection, Selection::Unavailable);
        assert_eq!(selector.calls, 1);
        assert!(selector.corrective_instructions.is_empty());
    }

    #[test]
    fn transport_failure_on_the_retry_is_unavailable() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("garbled prose")),
            Err("completion request failed".to_string()),
        ]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        assert_eq!(selection, Selection::Unavailable);
        assert_eq!(selector.calls, 2);
    }

    #[test]
    fn none_reply_is_a_valid_empty_selection() {
        let mut selector = FakeSelector::new(vec![Ok(reply("NONE"))]);
        let selection = select_rows(&lines(40), "c", Lang::Fr, &mut selector);
        let Selection::Empty {
            dropped_rows,
            sections,
            lang,
        } = selection
        else {
            panic!("expected an empty outcome, got {selection:?}");
        };
        assert_eq!(dropped_rows, 0);
        assert_eq!(lang, Lang::Fr);
        assert_eq!(sections.len(), 1);
        assert!(sections[0].none_reply);
        assert!(!sections[0].retried);
        assert_eq!(selector.calls, 1);
    }

    #[test]
    fn a_reply_of_only_invented_numbers_is_empty_with_drops() {
        let mut selector = FakeSelector::new(vec![Ok(reply("0, 99"))]);
        let selection = select_rows(&lines(40), "c", Lang::En, &mut selector);
        let Selection::Empty { dropped_rows, .. } = selection else {
            panic!("expected an empty outcome, got {selection:?}");
        };
        assert_eq!(dropped_rows, 2);
        assert_eq!(selector.calls, 1, "parseable replies never retry");
    }

    #[test]
    fn no_lines_answer_empty_without_any_call() {
        let mut selector = FakeSelector::new(vec![]);
        let selection = select_rows(&[], "c", Lang::En, &mut selector);
        let Selection::Empty {
            dropped_rows,
            sections,
            ..
        } = selection
        else {
            panic!("expected an empty outcome, got {selection:?}");
        };
        assert_eq!(dropped_rows, 0);
        assert!(sections.is_empty());
        assert_eq!(selector.calls, 0);
    }

    #[test]
    fn an_unusable_section_stops_the_run() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("2")),
            Ok(reply("nope")),
            Ok(reply("still nope")),
        ]);
        let selection = select_rows(&lines(85), "c", Lang::En, &mut selector);
        let Selection::Unusable { sections } = selection else {
            panic!("expected an unusable outcome, got {selection:?}");
        };
        assert_eq!(
            selector.calls, 3,
            "sections after the unusable one never run"
        );
        assert_eq!(sections.len(), 2);
        assert!(!sections[0].retried);
        assert!(sections[1].retried);
        assert_eq!(sections[1].first_row, 40);
    }
}
