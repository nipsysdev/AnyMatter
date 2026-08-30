//! Strip quoted reply chains and signatures from plain text
//! (vendored EmailReplyParser algorithm, augmented with
//! talon-style splitter rules).

const WROTE_SUFFIXES: [&str; 4] = ["wrote:", "a écrit :", "a écrit:", "schrieb:"];

const HEADER_PREFIXES: [&str; 6] = ["from:", "sent:", "to:", "subject:", "date:", "reply-to:"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LineKind {
    Quoted,
    /// "On ... wrote:"-style attribution preceding a quoted block.
    Attribution,
    /// Outlook header runs and "-----Original Message-----": everything
    /// below is quoted by convention, even without `>` markers.
    StructuralSplitter,
    Signature,
    Empty,
    Text,
}

pub(crate) fn strip_quoted(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let repaired = repair_wrapped_attributions(&normalized);
    let kinds = classify(&repaired);

    let kept = hard_cut_below_structural_splitter(&repaired, &kinds);
    let kept_kinds = kinds[..kept.len()].to_vec();
    let fragments = build_fragments(kept, &kept_kinds);

    let (visible, first_text) = mark_visibility(&fragments);
    let stripped_empty = first_text.is_none();
    let interleave_bail = fragments
        .iter()
        .enumerate()
        .any(|(i, f)| f.has_quoted && matches!(first_text, Some(t) if i > t));

    let mut lines: Vec<&str> = if interleave_bail || stripped_empty && !normalized.trim().is_empty()
    {
        repaired.iter().map(String::as_str).collect()
    } else {
        let mut kept_lines = Vec::new();
        for (i, fragment) in fragments.iter().enumerate().rev() {
            if !visible[i] {
                continue;
            }
            for &idx in fragment.lines.iter().rev() {
                kept_lines.push(repaired[idx].as_str());
            }
        }
        kept_lines
    };
    trim_blank_edges(&mut lines);
    drop_trailing_bare_wrote(&mut lines);
    lines.join("\n")
}

/// Join an attribution whose "On ..." opening continues on following
/// lines ("On <date>\n<author> wrote:") so it classifies as one line.
fn repair_wrapped_attributions(normalized: &str) -> Vec<String> {
    let source: Vec<&str> = normalized.split('\n').collect();
    let mut repaired: Vec<String> = Vec::with_capacity(source.len());
    let mut i = 0;
    while i < source.len() {
        let line = source[i];
        let starts_attribution =
            line.trim().to_ascii_lowercase().starts_with("on ") && !ends_with_wrote_suffix(line);
        if starts_attribution {
            let mut joined = line.trim().to_string();
            let mut matched = false;
            for (j, candidate) in source.iter().enumerate().skip(i + 1).take(5) {
                if candidate.trim_start().starts_with('>') {
                    break;
                }
                joined.push(' ');
                joined.push_str(candidate.trim());
                if ends_with_wrote_suffix(&joined) {
                    repaired.push(joined);
                    i = j;
                    matched = true;
                    break;
                }
            }
            if matched {
                i += 1;
                continue;
            }
        }
        repaired.push(line.to_string());
        i += 1;
    }
    repaired
}

fn classify(lines: &[String]) -> Vec<LineKind> {
    let header_member: Vec<bool> = lines.iter().map(|l| is_header_line(l)).collect();
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            if line.trim().is_empty() {
                LineKind::Empty
            } else if line.trim_start().starts_with('>') {
                LineKind::Quoted
            } else if ends_with_wrote_suffix(line)
                || is_bare_attribution(line)
                || is_verb_before_name_attribution(line)
            {
                LineKind::Attribution
            } else if is_original_message_marker(line) || header_run_member(i, &header_member) {
                LineKind::StructuralSplitter
            } else if is_signature_line(line) {
                LineKind::Signature
            } else {
                LineKind::Text
            }
        })
        .collect()
}

/// A header line only splits when at least one adjacent line is also a
/// header line — a lone "Subject:" in prose stays text.
fn header_run_member(i: usize, header_member: &[bool]) -> bool {
    header_member[i]
        && ((i > 0 && header_member[i - 1])
            || (i + 1 < header_member.len() && header_member[i + 1]))
}

/// Outlook-style splitters introduce quoted copy that carries no `>`
/// markers: drop the splitter and everything below it.
fn hard_cut_below_structural_splitter<'a>(lines: &'a [String], kinds: &[LineKind]) -> &'a [String] {
    match kinds
        .iter()
        .position(|k| *k == LineKind::StructuralSplitter)
    {
        Some(i) => &lines[..i],
        None => lines,
    }
}

struct Fragment {
    /// Line indices, in bottom-up scan order.
    lines: Vec<usize>,
    quoted: bool,
    signature: bool,
    has_text: bool,
    has_quoted: bool,
}

fn build_fragments(lines: &[String], kinds: &[LineKind]) -> Vec<Fragment> {
    let mut fragments: Vec<Fragment> = Vec::new();
    let mut current: Option<Fragment> = None;
    for i in (0..lines.len()).rev() {
        let kind = kinds[i];
        let joins = match &current {
            None => false,
            Some(f) => {
                if f.signature {
                    kind != LineKind::Empty
                } else if f.quoted {
                    matches!(
                        kind,
                        LineKind::Quoted
                            | LineKind::Attribution
                            | LineKind::StructuralSplitter
                            | LineKind::Empty
                    )
                } else {
                    matches!(kind, LineKind::Text | LineKind::Empty | LineKind::Signature)
                }
            }
        };
        if !joins {
            if let Some(f) = current.take() {
                fragments.push(f);
            }
            current = Some(Fragment {
                lines: vec![i],
                quoted: matches!(
                    kind,
                    LineKind::Quoted | LineKind::Attribution | LineKind::StructuralSplitter
                ),
                signature: kind == LineKind::Signature,
                has_text: kind == LineKind::Text,
                has_quoted: kind == LineKind::Quoted,
            });
            continue;
        }
        let f = current.as_mut().expect("joins implies a current fragment");
        if kind == LineKind::Signature {
            f.signature = true;
        }
        f.has_text |= kind == LineKind::Text;
        f.has_quoted |= kind == LineKind::Quoted;
        f.lines.push(i);
    }
    if let Some(f) = current.take() {
        fragments.push(f);
    }
    fragments
}

/// Bottom-up: fragments stay hidden (quoted, signature, blank-only)
/// until the first non-quote, non-signature one carrying real text;
/// it and everything above it is visible. Signature fragments often
/// contain text-shaped lines (names, titles) — they stay hidden.
fn mark_visibility(fragments: &[Fragment]) -> (Vec<bool>, Option<usize>) {
    let mut visible = vec![false; fragments.len()];
    let first_text = fragments
        .iter()
        .position(|f| f.has_text && !f.quoted && !f.signature);
    if let Some(t) = first_text {
        visible[t..].fill(true);
    }
    (visible, first_text)
}

fn ends_with_wrote_suffix(line: &str) -> bool {
    let trimmed = line.trim_end().to_ascii_lowercase();
    WROTE_SUFFIXES.iter().any(|s| trimmed.ends_with(s))
}
fn is_bare_attribution(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.len() <= 80 && trimmed.to_ascii_lowercase().starts_with("on ") && trimmed.contains('@')
}

/// German/French style puts the verb before the name:
/// "Am So, ... schrieb Alice <a@example.com>:". The line-end suffix
/// check misses these, so recognize a wrote-verb plus an address.
fn is_verb_before_name_attribution(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    lower.len() <= 120
        && lower.contains('@')
        && (lower.contains(" schrieb ") || lower.contains(" a écrit "))
}
fn is_original_message_marker(line: &str) -> bool {
    let trimmed: String = line.trim().trim_matches('-').trim().to_ascii_lowercase();
    trimmed == "original message"
}

fn is_header_line(line: &str) -> bool {
    let mut t = line.trim_start();
    if let Some(rest) = t.strip_prefix("**") {
        t = rest.trim_start();
    }
    let lower = t.to_ascii_lowercase();
    HEADER_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn is_signature_line(line: &str) -> bool {
    let t = line.trim();
    t == "--" || t.starts_with("-- ") || t.starts_with("__") || sent_from_mobile(t)
}

fn sent_from_mobile(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("Sent from my ") else {
        return false;
    };
    (1..=3).contains(&rest.split_whitespace().count())
}

fn trim_blank_edges(lines: &mut Vec<&str>) {
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
}

/// iOS Mail splits the attribution across the quote boundary and leaves
/// a dangling "wrote:" line at the end of the surviving text.
fn drop_trailing_bare_wrote(lines: &mut Vec<&str>) {
    if lines
        .last()
        .is_some_and(|l| l.trim().eq_ignore_ascii_case("wrote:"))
    {
        lines.pop();
        trim_blank_edges(lines);
    }
}

#[cfg(test)]
mod tests {
    use super::strip_quoted;

    const CLASSIC_TOP_POST: &str = "Thanks for the review!\n\nOn Sun, Aug 30, 2026 at 9:04 AM Alice <alice@example.com> wrote:\n> Looks good to me.\n> Ship it.\n";

    #[test]
    fn classic_top_post_strips_quote_and_signature() {
        assert_eq!(strip_quoted(CLASSIC_TOP_POST), "Thanks for the review!");
    }

    #[test]
    fn signature_below_blank_line_is_dropped() {
        let input = "Quick reply from the road.\n\nSent from my iPhone\n";
        assert_eq!(strip_quoted(input), "Quick reply from the road.");
    }

    #[test]
    fn signature_delimiter_block_is_dropped() {
        let input = "Thanks for the review!\n\n-- \nAlice Dev\n\nOn Sun, Aug 30, 2026 Alice <alice@example.com> wrote:\n> Looks good.\n";
        assert_eq!(strip_quoted(input), "Thanks for the review!");
    }

    #[test]
    fn go_fish_quote_above_reply_stays_visible() {
        let input = "> old note\nGo fish!\n";
        assert_eq!(strip_quoted(input), "> old note\nGo fish!");
    }

    #[test]
    fn interleaved_quoting_is_preserved() {
        let input = "First point.\n\n> quote one\n\nMy response.\n\n> quote two\n";
        assert_eq!(strip_quoted(input), input.trim_end());
    }

    #[test]
    fn plain_text_without_quotes_is_unchanged() {
        let input = "Hello there.\n\nSecond paragraph.\n";
        assert_eq!(strip_quoted(input), "Hello there.\n\nSecond paragraph.");
    }

    #[test]
    fn crlf_input_is_normalized() {
        let input = "Thanks for the review!\r\n\r\nOn Sun, Aug 30, 2026 Alice <alice@example.com> wrote:\r\n> Looks good.\r\n";
        let out = strip_quoted(input);
        assert_eq!(out, "Thanks for the review!");
        assert!(!out.contains('\r'));
    }

    #[test]
    fn outlook_header_run_without_spaces_is_cut() {
        let input = "New reply on top.\n\nFrom:Alice Example <alice@example.com>\nSent:Sunday, August 30, 2026 9:04 AM\nTo:Bob Sample <bob@example.com>\nSubject:E3 gmail quote test\n\nQuoted body line.\n";
        assert_eq!(strip_quoted(input), "New reply on top.");
    }

    #[test]
    fn bold_header_run_from_html2text_is_cut() {
        let input = "New reply on top.\n\n**From:** Alice Example <alice@example.com>\n**Sent:** Sunday, August 30, 2026\n**To:** Bob Sample <bob@example.com>\n**Subject:** Test\n\nQuoted body line.\n";
        assert_eq!(strip_quoted(input), "New reply on top.");
    }

    #[test]
    fn original_message_marker_cuts_below() {
        let input = "See comments below.\n\n-----Original Message-----\nFrom: Alice <alice@example.com>\nSent: Sunday\n\nOriginal body here.\n";
        assert_eq!(strip_quoted(input), "See comments below.");
    }

    #[test]
    fn lone_subject_line_is_not_a_splitter() {
        let input = "Subject: hello\nSome text follows.\n";
        assert_eq!(strip_quoted(input), "Subject: hello\nSome text follows.");
    }

    #[test]
    fn all_quote_input_returns_input() {
        let input = "> only quotes\n> more of them\n";
        assert_eq!(strip_quoted(input), "> only quotes\n> more of them");
    }

    #[test]
    fn empty_input_returns_empty() {
        assert_eq!(strip_quoted(""), "");
        assert_eq!(strip_quoted("   \n"), "");
    }

    #[test]
    fn trailing_bare_wrote_line_is_trimmed() {
        let input = "> quoted\n\nwrote:\n";
        assert_eq!(strip_quoted(input), "> quoted");
    }

    #[test]
    fn wrapped_attribution_lines_are_joined() {
        let input = "Reply top.\n\nOn Sun, Aug 30, 2026 at 9:04 AM\nAlice <alice@example.com> wrote:\n> Quoted line.\n";
        assert_eq!(strip_quoted(input), "Reply top.");
    }

    #[test]
    fn french_attribution_is_recognized() {
        let input = "Réponse ici.\n\nLe dim. 30 août 2026, Alice <alice@example.com> a écrit :\n> Texte cité.\n";
        assert_eq!(strip_quoted(input), "Réponse ici.");
    }

    #[test]
    fn german_attribution_is_recognized() {
        let input =
            "Antwort hier.\n\nAm So, 30.08.2026 schrieb Alice <alice@example.com>:\n> Zitiert.\n";
        assert_eq!(strip_quoted(input), "Antwort hier.");
    }

    #[test]
    fn blank_line_between_reply_and_quote_separates_fragments() {
        let input = "Reply here.\n\nOn Sun wrote:\n> quote\n";
        assert_eq!(strip_quoted(input), "Reply here.");
    }
}
