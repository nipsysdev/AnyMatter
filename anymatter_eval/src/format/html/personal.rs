//! Personal family: Gmail-web-shaped wrapper. The html part is the
//! bare `<div dir="ltr">` stack Gmail emits — no html/head scaffolding,
//! no meta, no tables, no pixel. Reply-quoted lines (leading `>`
//! markers) map onto nested gmail_quote blockquotes: consecutive
//! quoted lines share one blockquote per quote level, and the marker
//! characters become the structure instead of surviving as text.

use super::authored_blocks;
use super::escape::html_escape_text;

pub(super) fn render(body: &str) -> String {
    let lines: Vec<(usize, &str)> = authored_blocks(body)
        .iter()
        .map(|line| split_quote(line))
        .collect();
    let mut out = String::new();
    let mut idx = 0;
    while idx < lines.len() {
        if lines[idx].0 == 0 {
            out.push_str(&format!(
                "<div dir=\"ltr\">{}</div>",
                html_escape_text(lines[idx].1)
            ));
            idx += 1;
        } else {
            let run_end = idx
                + lines[idx..]
                    .iter()
                    .take_while(|(depth, _)| *depth >= 1)
                    .count();
            out.push_str(&quoted_run(&lines[idx..run_end]));
            idx = run_end;
        }
    }
    out
}

/// Quote depth by repeated stripping: every leading `> ` or `>` is
/// one nesting level; the remainder is the quoted text.
fn split_quote(line: &str) -> (usize, &str) {
    let mut depth = 0;
    let mut rest = line;
    loop {
        if let Some(stripped) = rest.strip_prefix("> ").or_else(|| rest.strip_prefix('>')) {
            depth += 1;
            rest = stripped;
        } else {
            return (depth, rest);
        }
    }
}

/// One consecutive quoted run: a single blockquote whose children are
/// the run's lines at this depth — plain divs, plus nested
/// blockquotes for deeper quote levels (each grouped again per
/// consecutive run), the shape Gmail renders for a pasted reply.
fn quoted_run(lines: &[(usize, &str)]) -> String {
    let mut inner = String::new();
    let mut idx = 0;
    while idx < lines.len() {
        if lines[idx].0 == 1 {
            inner.push_str(&format!(
                "<div dir=\"ltr\">{}</div>",
                html_escape_text(lines[idx].1)
            ));
            idx += 1;
        } else {
            let run_end = idx
                + lines[idx..]
                    .iter()
                    .take_while(|(depth, _)| *depth >= 2)
                    .count();
            let stripped: Vec<(usize, &str)> = lines[idx..run_end]
                .iter()
                .map(|(depth, text)| (depth - 1, *text))
                .collect();
            inner.push_str(&quoted_run(&stripped));
            idx = run_end;
        }
    }
    format!(
        "<blockquote class=\"gmail_quote\" style=\"margin:0 0 0 0.8ex;border-left:1px solid #cccccc;padding-left:1ex;\">{inner}</blockquote>"
    )
}
