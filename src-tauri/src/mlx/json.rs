//! Shared parse ladder for model-produced JSON: local models routinely
//! wrap their answer in markdown fences, prose, or leaked
//! chain-of-thought spans, and sometimes emit almost-JSON. The ladder
//! climbs strict → lenient → repaired and reports which rung won, so
//! callers can instrument how often the model's discipline slips.
//! Nothing here ever sees logged text — parsing is pure and the rung
//! is a code, not content.

use serde::de::DeserializeOwned;

/// Which ladder rung produced a successful parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LadderRung {
    Strict,
    Lenient,
    Repaired,
}

/// Parse model output into `T`: strict first, then a lenient pass
/// (think spans and fences stripped, JSON substring extracted), then a
/// repair pass over the cleaned text. `None` when every rung fails.
pub(crate) fn parse_model_json<T: DeserializeOwned>(raw: &str) -> Option<(T, LadderRung)> {
    let trimmed = raw.trim();
    if let Ok(typed) = serde_json::from_str::<T>(trimmed) {
        return Some((typed, LadderRung::Strict));
    }
    let cleaned = strip_markdown_fences(&strip_think_spans(trimmed));
    if let Some(value) = lenient_value(&cleaned) {
        if let Ok(typed) = serde_json::from_value::<T>(value) {
            return Some((typed, LadderRung::Lenient));
        }
    }
    let repaired = jsonrepair_rs::jsonrepair(&cleaned).ok()?;
    let value: serde_json::Value = serde_json::from_str(&repaired).ok()?;
    let typed = serde_json::from_value::<T>(value).ok()?;
    Some((typed, LadderRung::Repaired))
}

/// First `{` to last `}` of `cleaned`, parsed as JSON; `None` when
/// there is no object-shaped substring or it does not parse.
pub(crate) fn lenient_value(cleaned: &str) -> Option<serde_json::Value> {
    let start = cleaned.find('{')?;
    let end = cleaned.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str(&cleaned[start..=end]).ok()
}

/// Drop a leading and/or trailing ``` / ```lang fence line.
pub(crate) fn strip_markdown_fences(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    if lines.first().is_some_and(|l| l.trim().starts_with("```")) {
        lines.remove(0);
    }
    if lines.last().is_some_and(|l| l.trim().starts_with("```")) {
        lines.pop();
    }
    lines.join("\n")
}

/// Remove `<think>...</think>` spans; an unterminated opening span
/// drops everything after it (the tail is chain-of-thought, not
/// answer).
pub(crate) fn strip_think_spans(text: &str) -> String {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        kept.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        rest = match after.find(CLOSE) {
            Some(end) => &after[end + CLOSE.len()..],
            None => "",
        };
    }
    kept.push_str(rest);
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Widget {
        name: String,
    }

    #[test]
    fn clean_json_parses_strict() {
        let (widget, rung) = parse_model_json::<Widget>(r#"{"name":"cog"}"#).unwrap();
        assert_eq!(widget, Widget { name: "cog".into() });
        assert_eq!(rung, LadderRung::Strict);
    }

    #[test]
    fn fenced_json_parses_lenient() {
        let raw = "```json\n{\"name\":\"cog\"}\n```";
        let (_, rung) = parse_model_json::<Widget>(raw).unwrap();
        assert_eq!(rung, LadderRung::Lenient);
    }

    #[test]
    fn think_span_is_stripped() {
        assert_eq!(strip_think_spans("a<think>x</think>b"), "ab");
        assert_eq!(strip_think_spans("<think>only thinking"), "");
        assert_eq!(strip_think_spans("no spans"), "no spans");
    }

    #[test]
    fn think_wrapped_json_parses_lenient() {
        let raw = "<think>the user wants a widget</think>\n{\"name\":\"cog\"}";
        let (widget, rung) = parse_model_json::<Widget>(raw).unwrap();
        assert_eq!(widget.name, "cog");
        assert_eq!(rung, LadderRung::Lenient);
    }

    #[test]
    fn think_and_fences_together_parse_lenient() {
        let raw = "<think>reasoning</think>\n```json\n{\"name\":\"cog\"}\n```";
        let (widget, rung) = parse_model_json::<Widget>(raw).unwrap();
        assert_eq!(widget.name, "cog");
        assert_eq!(rung, LadderRung::Lenient);
    }

    #[test]
    fn trailing_comma_parses_repaired() {
        let (widget, rung) = parse_model_json::<Widget>(r#"{"name":"cog",}"#).unwrap();
        assert_eq!(widget.name, "cog");
        assert_eq!(rung, LadderRung::Repaired);
    }

    #[test]
    fn single_quotes_parse_repaired() {
        let (widget, rung) = parse_model_json::<Widget>("{'name': 'cog'}").unwrap();
        assert_eq!(widget.name, "cog");
        assert_eq!(rung, LadderRung::Repaired);
    }

    #[test]
    fn json_in_prose_parses_lenient() {
        let raw = "Sure! Here is the object: {\"name\":\"cog\"} — hope it helps.";
        let (widget, rung) = parse_model_json::<Widget>(raw).unwrap();
        assert_eq!(widget.name, "cog");
        assert_eq!(rung, LadderRung::Lenient);
    }

    #[test]
    fn garbage_is_none() {
        assert!(parse_model_json::<Widget>("no json anywhere").is_none());
        assert!(parse_model_json::<Widget>("").is_none());
        assert!(parse_model_json::<Widget>("   \n ").is_none());
        assert!(parse_model_json::<Widget>("<think>never closed").is_none());
    }

    #[test]
    fn wrong_shape_json_is_none() {
        assert!(parse_model_json::<Widget>(r#"{"name":42}"#).is_none());
        assert!(parse_model_json::<Widget>(r#"{"other":"x"}"#).is_none());
    }
}
