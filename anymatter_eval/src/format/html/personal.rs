//! Personal family: Gmail-web-shaped wrapper. The html part is the
//! bare `<div dir="ltr">` stack Gmail emits — no html/head scaffolding,
//! no meta, no tables, no pixel. Reply-quoted lines (leading `>`) map
//! onto nested gmail_quote blockquotes; the marker characters become
//! the structure instead of surviving as text.

use super::authored_blocks;
use super::escape::escape_text;

pub(super) fn render(body: &str) -> String {
    let blocks: Vec<String> = authored_blocks(body)
        .iter()
        .map(|line| gmail_block(line))
        .collect();
    blocks.join("\n")
}

fn gmail_block(line: &str) -> String {
    let depth = line.chars().take_while(|&ch| ch == '>').count();
    if depth == 0 {
        return format!("<div dir=\"ltr\">{}</div>", escape_text(line));
    }
    let rest = &line[depth..];
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    let inner = format!("<div dir=\"ltr\">{}</div>", escape_text(rest));
    (0..depth).fold(inner, |nested, _| {
        format!(
            "<blockquote class=\"gmail_quote\" style=\"margin:0 0 0 0.8ex;border-left:1px solid #cccccc;padding-left:1ex;\">{nested}</blockquote>"
        )
    })
}
