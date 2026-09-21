//! Source-neutral fused one-liner: after a caller-side selection
//! picks candidate rows, ONE completion per picked row returns a
//! STRICT relevance verdict plus ONE descriptive line — rows judged
//! irrelevant drop downstream. The caller hands in an
//! already-rendered digest block and a criterion; this module knows
//! nothing about where rows come from. Replies climb the shared JSON
//! ladder with lenient field coercion; a reply that stays unparseable
//! after ONE corrective retry fails closed (irrelevant, no line). A
//! reply whose generation stopped at the token limit is unparseable
//! whatever its content — truncated evidence never becomes a verdict
//! without the same one retry. The line is sanitized and
//! digit-fenced: a digit anywhere in the line drops the line but
//! keeps the row. A transport failure is the honest Unavailable
//! terminal and never retries; the caller abandons the whole
//! verification on it.

use std::time::Duration;

use crate::ask::fixed::sanitize_line;
use crate::ask::form::Lang;
use crate::mlx::complete::{complete_with_messages, CompletionOutcome};
use crate::mlx::json::{parse_model_json, LadderRung};

/// One short line plus a tiny JSON envelope — generous headroom for
/// fences, never enough to wander.
pub(crate) const ONELINER_MAX_TOKENS: u32 = 128;
/// One-liner replies are tiny; a wedged call must fail honestly in
/// seconds instead of stalling the answer.
const ONELINER_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// The one corrective retry, sent back with the failed reply when the
/// answer is not the required JSON object.
pub(crate) const ONELINER_CORRECTIVE_INSTRUCTION: &str = "That reply is not the required JSON object. Reply again with ONLY {\"relevant\": true|false, \"line\": \"...\"} — no other text.";

// ---- prompt ----

/// The display word for the line's output language.
pub(crate) fn language_word(lang: Lang) -> &'static str {
    match lang {
        Lang::En => "English",
        Lang::Fr => "French",
    }
}

pub(crate) fn one_liner_system_prompt(lang: Lang) -> String {
    format!(
        "You verify one row against a criterion.\n\
         \n\
         Judge relevance STRICTLY: the row is relevant ONLY if it clearly matches the criterion. If the criterion names a specific word, the row is relevant only if that word appears on its own as a whole word — a longer word or compound that merely contains it does NOT match ('lofty' and 'LOFT-STORAGE' do not match the word 'loft'). When in doubt, judge it NOT relevant.\n\
         \n\
         If the row is relevant, \"line\" is ONE short sentence describing what the row is about. Describe only what the digest shows — no dates, no numbers, no addresses, no claims beyond the digest. Write the line in {}.\n\
         \n\
         If the row is not relevant, \"line\" is the empty string.\n\
         \n\
         Reply with ONLY this JSON object and nothing else:\n\
         {{\"relevant\": true|false, \"line\": \"...\"}}",
        language_word(lang)
    )
}

pub(crate) fn one_liner_user_prompt(criterion: &str, digest: &str) -> String {
    format!("Criterion: {criterion}\n\nRow digest: {digest}")
}

// ---- verdict parsing (strict → lenient → repaired ladder, then
//      lenient field coercion) ----

/// Parsed one-liner verdict. `rung` records which ladder rung won so
/// discipline slippage stays measurable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OneLinerVerdict {
    pub(crate) relevant: bool,
    pub(crate) line: String,
    pub(crate) rung: LadderRung,
}

/// The ladder handles the JSON envelope (fences, think spans,
/// repair); field-level leniency lives here because serde cannot
/// coerce "yes" into a bool at any rung.
fn coerce_bool(value: &serde_json::Value) -> Option<bool> {
    match value {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true),
            "false" | "no" => Some(false),
            _ => None,
        },
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(1) => Some(true),
            Some(0) => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Parse a one-liner reply. `None` when the ladder finds no JSON
/// object or "relevant" is absent/non-coercible. A missing, null, or
/// non-string "line" reads as the empty line.
pub(crate) fn parse_one_liner(raw: &str) -> Option<OneLinerVerdict> {
    let (value, rung) = parse_model_json::<serde_json::Value>(raw)?;
    let relevant = coerce_bool(value.get("relevant")?)?;
    let line = value
        .get("line")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Some(OneLinerVerdict {
        relevant,
        line,
        rung,
    })
}

// ---- digit fence ----

pub(crate) fn line_has_digit(line: &str) -> bool {
    line.chars().any(|c| c.is_ascii_digit())
}

/// The line that survives for a parsed verdict: sanitized, then
/// digit-fenced. `None` when the verdict is irrelevant, the line is
/// empty, or the line carries a digit; the fence flag is set only in
/// the digit case (the row's own relevance never changes).
pub(crate) fn surviving_line(verdict: &OneLinerVerdict) -> (Option<String>, bool) {
    if !verdict.relevant {
        return (None, false);
    }
    let sanitized = sanitize_line(&verdict.line);
    if sanitized.is_empty() {
        return (None, false);
    }
    if line_has_digit(&sanitized) {
        return (None, true);
    }
    (Some(sanitized), false)
}

// ---- completion seam ----

/// One one-liner completion per picked row: this module's only LLM
/// seam, shaped like the picker's — `None` is the first shot;
/// `Some((failed, instruction))` sends the failed assistant reply
/// back for one correction under the given instruction. Injected so
/// tests can script outcomes.
pub(crate) trait OneLinerSelector {
    fn describe(
        &mut self,
        system: &str,
        user: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String>;
}

/// The live selector over the non-tools completion path: temperature
/// 0, `enable_thinking: false`, non-streaming, bounded tokens, short
/// read timeout. Errors are the completion layer's FIXED STRINGS (PII
/// rule: nothing logged, nothing echoed).
pub(crate) struct MlxOneLinerSelector {
    agent: ureq::Agent,
    base_url: String,
    model: String,
}

impl MlxOneLinerSelector {
    pub(crate) fn new(base_url: &str, model: &str) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(10))
                .timeout_read(ONELINER_READ_TIMEOUT)
                .build(),
            base_url: base_url.to_string(),
            model: model.to_string(),
        }
    }
}

impl OneLinerSelector for MlxOneLinerSelector {
    fn describe(
        &mut self,
        system: &str,
        user: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String> {
        let mut messages: Vec<(&str, &str)> = vec![("system", system), ("user", user)];
        if let Some((failed, instruction)) = corrective_for {
            messages.push(("assistant", failed.content.as_str()));
            messages.push(("user", instruction));
        }
        complete_with_messages(
            &self.agent,
            &self.base_url,
            &self.model,
            &messages,
            ONELINER_MAX_TOKENS,
            0.0,
            false,
        )
    }
}

// ---- outcome ----

/// A finished fused verdict for one row. `Judged` is the answer to
/// act on: an irrelevant row drops; a relevant row keeps its seat,
/// with a line unless the fence dropped it. `Unavailable` means a
/// completion call failed at the transport level — never retried;
/// the caller treats it as a terminal for the whole verification,
/// never as a verdict-less row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OneLinerOutcome {
    Judged {
        relevant: bool,
        line: Option<String>,
        retried: bool,
        fence_rejected: bool,
    },
    Unavailable,
}

/// A reply whose generation stopped at the token limit is cut
/// evidence: never a verdict, whatever JSON it happens to contain.
fn truncated(outcome: &CompletionOutcome) -> bool {
    outcome.finish_reason.as_deref() == Some("length")
}

/// Verify one picked row against `criterion`: one fused call, at most
/// one corrective retry, then the fence. `digest` is the caller's
/// already-rendered row description — this module never renders one.
pub(crate) fn describe_row(
    digest: &str,
    criterion: &str,
    lang: Lang,
    selector: &mut dyn OneLinerSelector,
) -> OneLinerOutcome {
    let system = one_liner_system_prompt(lang);
    let user = one_liner_user_prompt(criterion, digest);
    let first = match selector.describe(&system, &user, None) {
        Ok(outcome) => outcome,
        Err(_) => return OneLinerOutcome::Unavailable,
    };
    if !truncated(&first) {
        if let Some(verdict) = parse_one_liner(&first.content) {
            return judged(verdict, false);
        }
    }
    let retry = match selector.describe(
        &system,
        &user,
        Some((&first, ONELINER_CORRECTIVE_INSTRUCTION)),
    ) {
        Ok(outcome) => outcome,
        Err(_) => return OneLinerOutcome::Unavailable,
    };
    match (!truncated(&retry))
        .then(|| parse_one_liner(&retry.content))
        .flatten()
    {
        Some(verdict) => judged(verdict, true),
        None => OneLinerOutcome::Judged {
            relevant: false,
            line: None,
            retried: true,
            fence_rejected: false,
        },
    }
}

fn judged(verdict: OneLinerVerdict, retried: bool) -> OneLinerOutcome {
    let (line, fence_rejected) = surviving_line(&verdict);
    OneLinerOutcome::Judged {
        relevant: verdict.relevant,
        line,
        retried,
        fence_rejected,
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
    /// evidence, treated as unparseable whatever JSON it contains.
    fn cut_off(content: &str) -> CompletionOutcome {
        CompletionOutcome {
            content: content.to_string(),
            finish_reason: Some("length".to_string()),
            tool_calls: None,
        }
    }

    /// Test-only scripted selector: pops one reply per call, recording
    /// every prompt and how the corrective retry was framed.
    struct FakeSelector {
        replies: Vec<Result<CompletionOutcome, String>>,
        calls: usize,
        systems: Vec<String>,
        users: Vec<String>,
        corrective_instructions: Vec<&'static str>,
        echoed_attempts: Vec<String>,
    }

    impl FakeSelector {
        fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
            Self {
                replies,
                calls: 0,
                systems: Vec::new(),
                users: Vec::new(),
                corrective_instructions: Vec::new(),
                echoed_attempts: Vec::new(),
            }
        }
    }

    impl OneLinerSelector for FakeSelector {
        fn describe(
            &mut self,
            system: &str,
            user: &str,
            corrective_for: Option<(&CompletionOutcome, &'static str)>,
        ) -> Result<CompletionOutcome, String> {
            self.calls += 1;
            self.systems.push(system.to_string());
            self.users.push(user.to_string());
            if let Some((failed, instruction)) = corrective_for {
                self.corrective_instructions.push(instruction);
                self.echoed_attempts.push(failed.content.clone());
            }
            if self.replies.is_empty() {
                return Err(format!(
                    "no scripted replies left: call #{} wanted {}",
                    self.calls,
                    if corrective_for.is_some() {
                        "a corrective retry"
                    } else {
                        "a first one-liner call"
                    }
                ));
            }
            self.replies.remove(0)
        }
    }

    // ---- prompt bytes ----

    #[test]
    fn system_prompt_states_strictness_line_rules_and_language() {
        let p = one_liner_system_prompt(Lang::En);
        assert!(p.contains("You verify one row against a criterion."));
        assert!(p.contains("STRICTLY"));
        assert!(p.contains("ONLY if it clearly matches"));
        assert!(p.contains("When in doubt, judge it NOT relevant"));
        assert!(p.contains(
            "If the criterion names a specific word, the row is relevant only if that word appears on its own as a whole word"
        ));
        assert!(p.contains("'lofty' and 'LOFT-STORAGE' do not match the word 'loft'"));
        assert!(p.contains("no dates, no numbers, no addresses"));
        assert!(p.contains("no claims beyond the digest"));
        assert!(p.contains("in English"));
        assert!(p.contains("{\"relevant\": true|false, \"line\": \"...\"}"));
        assert!(one_liner_system_prompt(Lang::Fr).contains("in French"));
    }

    #[test]
    fn user_prompt_pairs_criterion_with_digest() {
        let p = one_liner_user_prompt("The subject mentions loft", "{\"display\":\"A B\"}");
        assert!(p.contains("Criterion: The subject mentions loft"));
        assert!(p.contains("{\"display\":\"A B\"}"));
        assert!(one_liner_user_prompt("Le sujet mentionne loft", "d")
            .contains("Le sujet mentionne loft"));
    }

    #[test]
    fn corrective_instruction_demands_only_the_json_object() {
        assert!(ONELINER_CORRECTIVE_INSTRUCTION.contains("not the required JSON object"));
        assert!(ONELINER_CORRECTIVE_INSTRUCTION
            .contains("ONLY {\"relevant\": true|false, \"line\": \"...\"}"));
    }

    // ---- verdict parsing ----

    #[test]
    fn parse_accepts_plain_bool_json_strict() {
        let v = parse_one_liner(r#"{"relevant": true, "line": "a loft note"}"#).unwrap();
        assert!(v.relevant);
        assert_eq!(v.line, "a loft note");
        assert_eq!(v.rung, LadderRung::Strict);
    }

    #[test]
    fn parse_coerces_yes_no_and_numeric_booleans() {
        for (raw, relevant) in [
            (r#"{"relevant": "yes", "line": ""}"#, true),
            (r#"{"relevant": "No", "line": ""}"#, false),
            (r#"{"relevant": 1, "line": ""}"#, true),
            (r#"{"relevant": 0, "line": ""}"#, false),
        ] {
            let v = parse_one_liner(raw).unwrap_or_else(|| panic!("no parse: {raw}"));
            assert_eq!(v.relevant, relevant, "{raw}");
        }
    }

    #[test]
    fn parse_survives_fences_think_spans_and_repair() {
        let fenced = "```json\n{\"relevant\": true, \"line\": \"x\"}\n```";
        assert_eq!(parse_one_liner(fenced).unwrap().rung, LadderRung::Lenient);
        let thought = "<think>hmm</think>{\"relevant\": false, \"line\": \"\"}";
        assert_eq!(parse_one_liner(thought).unwrap().rung, LadderRung::Lenient);
        let repaired = r#"{'relevant': true, 'line': 'x'}"#;
        assert_eq!(
            parse_one_liner(repaired).unwrap().rung,
            LadderRung::Repaired
        );
    }

    #[test]
    fn parse_missing_or_bad_relevant_is_none() {
        assert!(parse_one_liner(r#"{"line": "x"}"#).is_none());
        assert!(parse_one_liner(r#"{"relevant": "maybe", "line": "x"}"#).is_none());
        assert!(parse_one_liner("no json at all").is_none());
        assert!(parse_one_liner("").is_none());
    }

    #[test]
    fn parse_treats_missing_null_or_nonstring_line_as_empty() {
        assert_eq!(parse_one_liner(r#"{"relevant": true}"#).unwrap().line, "");
        assert_eq!(
            parse_one_liner(r#"{"relevant": true, "line": null}"#)
                .unwrap()
                .line,
            ""
        );
        assert_eq!(
            parse_one_liner(r#"{"relevant": true, "line": 3}"#)
                .unwrap()
                .line,
            ""
        );
        assert_eq!(
            parse_one_liner("{\"relevant\": true, \"line\": \"  \"}")
                .unwrap()
                .line,
            ""
        );
    }

    // ---- digit fence + sanitize ----

    #[test]
    fn fence_drops_only_digit_bearing_lines() {
        let mk = |relevant: bool, line: &str| OneLinerVerdict {
            relevant,
            line: line.to_string(),
            rung: LadderRung::Strict,
        };
        let (line, fenced) = surviving_line(&mk(true, "a note about a loft"));
        assert_eq!(line.as_deref(), Some("a note about a loft"));
        assert!(!fenced);
        for digit_line in [
            "3 lofts",
            "loft v2",
            "updated on 2026-01-05",
            "shipped on Sep 18",
            "the 23rd attempt",
            "version 2026 of the plan",
        ] {
            let (line, fenced) = surviving_line(&mk(true, digit_line));
            assert!(line.is_none(), "digit line must drop: {digit_line}");
            assert!(fenced, "digit line sets the fence flag: {digit_line}");
        }
        let (line, fenced) = surviving_line(&mk(true, ""));
        assert!(
            line.is_none() && !fenced,
            "empty line is no line, not a fence"
        );
        let (line, fenced) = surviving_line(&mk(false, "has 3 digits"));
        assert!(line.is_none() && !fenced, "irrelevant never carries a line");
    }

    #[test]
    fn fence_sanitizes_control_chars_and_the_delimiter() {
        let mk = |line: &str| OneLinerVerdict {
            relevant: true,
            line: line.to_string(),
            rung: LadderRung::Strict,
        };
        let (line, _) = surviving_line(&mk("row\u{0007}one\n\ttwo"));
        assert_eq!(line.as_deref(), Some("row one  two"));
        let (line, _) = surviving_line(&mk("  RETRIEVED_MAIL body  "));
        assert_eq!(line.as_deref(), Some("RETRIEVED MAIL body"));
        let (line, _) = surviving_line(&mk(" \u{0000}\u{001f} "));
        assert!(line.is_none(), "control-only line sanitizes to empty");
    }

    // ---- describe_row flow ----

    #[test]
    fn clean_relevant_reply_judges_with_line() {
        let mut selector = FakeSelector::new(vec![Ok(reply(
            r#"{"relevant": true, "line": "a thread about the loft"}"#,
        ))]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: true,
                line: Some("a thread about the loft".to_string()),
                retried: false,
                fence_rejected: false,
            }
        );
        assert_eq!(selector.calls, 1);
        assert!(selector.corrective_instructions.is_empty());
        assert!(selector.systems[0].contains("in English"));
        assert_eq!(
            selector.users[0],
            "Criterion: criterion\n\nRow digest: digest"
        );
    }

    #[test]
    fn clean_irrelevant_reply_judges_without_line() {
        let mut selector = FakeSelector::new(vec![Ok(reply(r#"{"relevant": false, "line": ""}"#))]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: false,
                line: None,
                retried: false,
                fence_rejected: false,
            }
        );
    }

    #[test]
    fn unparseable_first_reply_gets_one_corrective_retry_that_can_succeed() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("sure, this row is relevant!")),
            Ok(reply(r#"{"relevant": true, "line": "a loft note"}"#)),
        ]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: true,
                line: Some("a loft note".to_string()),
                retried: true,
                fence_rejected: false,
            }
        );
        assert_eq!(selector.calls, 2);
        assert_eq!(
            selector.corrective_instructions,
            vec![ONELINER_CORRECTIVE_INSTRUCTION]
        );
        assert_eq!(
            selector.echoed_attempts,
            vec!["sure, this row is relevant!".to_string()]
        );
    }

    #[test]
    fn unparseable_twice_fails_closed() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("maybe relevant")),
            Ok(reply("still not json")),
        ]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: false,
                line: None,
                retried: true,
                fence_rejected: false,
            }
        );
        assert_eq!(selector.calls, 2, "exactly one corrective retry");
    }

    #[test]
    fn transport_failure_is_unavailable_and_never_retried() {
        let mut selector = FakeSelector::new(vec![Err("completion request failed".to_string())]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(outcome, OneLinerOutcome::Unavailable);
        assert_eq!(selector.calls, 1);
        assert!(selector.corrective_instructions.is_empty());
    }

    #[test]
    fn transport_failure_on_the_retry_is_unavailable() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("garbled prose")),
            Err("completion request failed".to_string()),
        ]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(outcome, OneLinerOutcome::Unavailable);
        assert_eq!(selector.calls, 2);
    }

    /// A length-truncated reply never becomes a verdict, even when
    /// its content is valid JSON — the retry runs, and a clean retry
    /// recovers.
    #[test]
    fn length_truncated_first_reply_retries_once_and_can_recover() {
        let mut selector = FakeSelector::new(vec![
            Ok(cut_off(r#"{"relevant": true, "line": "a loft note"}"#)),
            Ok(reply(r#"{"relevant": true, "line": "a loft note"}"#)),
        ]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: true,
                line: Some("a loft note".to_string()),
                retried: true,
                fence_rejected: false,
            }
        );
        assert_eq!(selector.calls, 2);
        assert_eq!(
            selector.corrective_instructions,
            vec![ONELINER_CORRECTIVE_INSTRUCTION]
        );
    }

    /// A retry that also stopped at the token limit fails closed:
    /// irrelevant, no line — never a verdict built on cut output.
    #[test]
    fn length_truncated_retry_fails_closed() {
        let mut selector = FakeSelector::new(vec![
            Ok(reply("garbled prose")),
            Ok(cut_off(r#"{"relevant": true, "line": "a loft note"}"#)),
        ]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: false,
                line: None,
                retried: true,
                fence_rejected: false,
            }
        );
        assert_eq!(selector.calls, 2);
    }

    #[test]
    fn digit_bearing_line_keeps_the_row_but_drops_the_line() {
        let mut selector = FakeSelector::new(vec![Ok(reply(
            r#"{"relevant": true, "line": "shipped on Sep 18"}"#,
        ))]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: true,
                line: None,
                retried: false,
                fence_rejected: true,
            }
        );
    }

    #[test]
    fn relevant_with_empty_line_judged_without_line() {
        let mut selector = FakeSelector::new(vec![Ok(reply(r#"{"relevant": true, "line": ""}"#))]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        assert_eq!(
            outcome,
            OneLinerOutcome::Judged {
                relevant: true,
                line: None,
                retried: false,
                fence_rejected: false,
            }
        );
    }

    #[test]
    fn french_lang_stamps_the_system_prompt() {
        let mut selector = FakeSelector::new(vec![Ok(reply(r#"{"relevant": false, "line": ""}"#))]);
        let _ = describe_row("digest", "criterion", Lang::Fr, &mut selector);
        assert!(selector.systems[0].contains("in French"));
        assert_eq!(language_word(Lang::Fr), "French");
        assert_eq!(language_word(Lang::En), "English");
    }

    #[test]
    fn lenient_fenced_reply_flows_through_describe_row() {
        let mut selector = FakeSelector::new(vec![Ok(reply(
            "```json\n{\"relevant\": \"yes\", \"line\": \"a loft note\"}\n```",
        ))]);
        let outcome = describe_row("digest", "criterion", Lang::En, &mut selector);
        let OneLinerOutcome::Judged {
            relevant,
            line,
            retried,
            ..
        } = outcome
        else {
            panic!("expected a judged outcome, got {outcome:?}");
        };
        assert!(relevant && !retried);
        assert_eq!(line.as_deref(), Some("a loft note"));
        assert_eq!(selector.calls, 1, "lenient parses never retry");
    }
}
