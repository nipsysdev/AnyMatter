//! Extract and clean message bodies from email bytes — the single
//! conversion both AnyMatter and its eval harness run.
//!
//! Pipeline: framing split (`.emlx`) → MIME parse → prefer a genuine
//! `text/plain` part (never `body_text`, which fabricates text from
//! HTML; the reverse also holds — `body_html` fabricates HTML from
//! plain, so the plain branch must run first) → else DOM-cut
//! `body_html(0)` and convert with html2text → strip quoted replies
//! and signatures.
//!
//! This crate has no app dependencies so the eval harness can consume
//! the exact same conversion code instead of a lookalike.
//!
//! Privacy contract: text handled here is message-derived. It lands
//! in the store DB only — never in logs, errors, or events. Log
//! counts, phases, and row ids exclusively.

mod domcut;
pub mod framing;
pub mod reply;

use mail_parser::{ContentType, Message, MessageParser, MimeHeaders};

pub use reply::strip_quoted;

/// Stored bodies are capped: beyond this the tail is noise for search,
/// grounding, and extraction alike.
const MAX_BODY_CHARS: usize = 100_000;

/// html2text renders recursively; hostile nesting deeper than this
/// would overflow the stack (which no catch_unwind survives). Deeply
/// nested mail falls back to mail-parser's flat converter instead.
const MAX_DOM_DEPTH: usize = 512;

/// Extract and clean a message body from raw `.emlx` bytes.
/// None = no usable body (malformed framing, unparseable MIME, or
/// blank body) — callers record a terminal "unavailable" state,
/// never an error.
///
/// SAFETY: html2text 0.17.1 has input-driven slicing panics (multibyte
/// characters at wrap boundaries). A poison message unwinds to None
/// here instead of killing the backfill thread.
pub fn extract_clean_body(emlx: &[u8]) -> Option<String> {
    let message_bytes = framing::split(emlx).ok()?;
    clean_message_bytes(message_bytes)
}

/// Extract and clean a body from raw RFC 5322 message bytes (no emlx
/// length prefix) — the seam non-Apple ingestion providers share with
/// the `.emlx` path.
///
/// SAFETY: same poison-message containment as [`extract_clean_body`].
pub fn clean_message_bytes(raw: &[u8]) -> Option<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let message = MessageParser::default().parse(raw)?;
        let text = first_plain_text(&message).or_else(|| html_body_text(&message))?;
        non_blank(reply::strip_quoted(&text)).map(truncate_chars)
    }))
    .ok()
    .flatten()
}

/// Truncate on a char boundary — bodies can contain multi-byte text.
fn truncate_chars(text: String) -> String {
    match text.char_indices().nth(MAX_BODY_CHARS) {
        Some((idx, _)) => text[..idx].to_string(),
        None => text,
    }
}

/// Text of the first `text/plain` part carrying non-whitespace
/// content. Parts marked as attachments are skipped — a `notes.txt`
/// attached to an HTML mail is not the body. A missing Content-Type
/// header defaults to text/plain (RFC 2045), which mail-parser honors
/// when classifying bare RFC5322 bodies as text.
pub fn first_plain_text(message: &Message<'_>) -> Option<String> {
    message
        .parts
        .iter()
        .filter(|part| {
            is_plain_text(part.content_type())
                && part
                    .content_disposition()
                    .is_none_or(|d| !d.is_attachment())
        })
        .find_map(|part| part.text_contents().filter(|text| !text.trim().is_empty()))
        .map(str::to_owned)
}

fn is_plain_text(content_type: Option<&ContentType>) -> bool {
    match content_type {
        Some(ct) => {
            ct.c_type.eq_ignore_ascii_case("text")
                && ct
                    .c_subtype
                    .as_deref()
                    .is_some_and(|subtype| subtype.eq_ignore_ascii_case("plain"))
        }
        None => true,
    }
}

/// HTML branch: cut client quote structures in the DOM, then convert
/// the surviving markup to text. Hostile nesting beyond
/// [`MAX_DOM_DEPTH`] uses mail-parser's flat converter (naive but
/// non-recursive) rather than risk html2text's stack. A conversion
/// failure yields empty text, which the final blank check turns into
/// None.
pub fn html_body_text(message: &Message<'_>) -> Option<String> {
    let html = message.body_html(0)?;
    let kept = domcut::cut(&html).html;
    if dom_depth_exceeds(&kept, MAX_DOM_DEPTH) {
        return Some(message.body_text(0).unwrap_or_default().to_string());
    }
    Some(html2text::from_read(kept.as_bytes(), 1_000_000).unwrap_or_default())
}

/// Iterative max-depth probe with early exit — parsing itself is
/// stack-safe in html5ever; only our traversal must avoid recursion.
fn dom_depth_exceeds(html: &str, limit: usize) -> bool {
    let doc = scraper::Html::parse_document(html);
    let root = doc.root_element();
    let mut stack = vec![(root, 0usize)];
    while let Some((el, depth)) = stack.pop() {
        if depth > limit {
            return true;
        }
        for child in el.children() {
            if let Some(child_el) = scraper::ElementRef::wrap(child) {
                stack.push((child_el, depth + 1));
            }
        }
    }
    false
}

fn non_blank(text: String) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use crate::extract_clean_body;
    use crate::framing::build_emlx;

    const PLIST: &[u8] = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict></dict></plist>";

    fn emlx(message: &str) -> Vec<u8> {
        build_emlx(message.as_bytes(), PLIST)
    }

    #[test]
    fn plain_text_message_cleans_to_body() {
        let file = emlx(
            "Content-Type: text/plain; charset=utf-8\r\n\
            \r\n\
            Thanks!\r\n\
            \r\n\
            On Sun wrote:\r\n\
            > quote\r\n",
        );
        assert_eq!(extract_clean_body(&file), Some("Thanks!".to_string()));
    }

    #[test]
    fn html_message_cuts_quote_and_converts() {
        let file = emlx(
            "Content-Type: text/html; charset=utf-8\r\n\
            \r\n\
            <html><body><p>Thanks for the review, I pushed the fix.</p>\
            <div class=\"gmail_quote\"><div class=\"gmail_attr\">On Tuesday, Alice wrote:</div>\
            <blockquote class=\"gmail_quote\"><p>Please update the config file.</p></blockquote>\
            </div></body></html>",
        );
        let body = extract_clean_body(&file);
        assert_eq!(
            body.as_deref(),
            Some("Thanks for the review, I pushed the fix.")
        );
    }

    #[test]
    fn multipart_alternative_prefers_plain_part() {
        let file = emlx(
            "Content-Type: multipart/alternative; boundary=BOUND\r\n\
            \r\n\
            --BOUND\r\n\
            Content-Type: text/plain; charset=utf-8\r\n\
            \r\n\
            PLAIN MARKER\r\n\
            --BOUND\r\n\
            Content-Type: text/html; charset=utf-8\r\n\
            \r\n\
            <p>HTML MARKER</p>\r\n\
            --BOUND--\r\n",
        );
        let body = extract_clean_body(&file).expect("plain branch used");
        assert!(body.contains("PLAIN MARKER"), "{body}");
        assert!(!body.contains("HTML MARKER"), "{body}");
    }

    #[test]
    fn text_plain_attachment_is_not_the_body() {
        let file = emlx(
            "Content-Type: multipart/mixed; boundary=BOUND\r\n\
            \r\n\
            --BOUND\r\n\
            Content-Type: text/html; charset=utf-8\r\n\
            \r\n\
            <p>The real body lives here.</p>\r\n\
            --BOUND\r\n\
            Content-Type: text/plain; name=notes.txt\r\n\
            Content-Disposition: attachment; filename=notes.txt\r\n\
            \r\n\
            ATTACHED NOTES MARKER\r\n\
            --BOUND--\r\n",
        );
        let body = extract_clean_body(&file).expect("html body used");
        assert!(body.contains("The real body lives here."), "{body}");
        assert!(!body.contains("ATTACHED NOTES MARKER"), "{body}");
    }

    #[test]
    fn deeply_nested_html_falls_back_to_flat_conversion() {
        let mut html = String::from("<html><body>");
        for _ in 0..5_000 {
            html.push_str("<div>");
        }
        html.push_str("innermost text");
        for _ in 0..5_000 {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        let file = emlx(&format!(
            "Content-Type: text/html; charset=utf-8\r\n\r\n{html}"
        ));
        let body = extract_clean_body(&file).expect("fallback conversion used");
        assert!(body.contains("innermost text"), "{body}");
    }

    #[test]
    fn oversized_body_is_truncated_on_a_char_boundary() {
        let body_text = "é".repeat(super::MAX_BODY_CHARS + 500);
        let file = emlx(&format!(
            "Content-Type: text/plain; charset=utf-8\r\n\r\n{body_text}"
        ));
        let cleaned = extract_clean_body(&file).expect("parses");
        assert_eq!(cleaned.chars().count(), super::MAX_BODY_CHARS);
        assert!(cleaned.ends_with('é'));
    }

    #[test]
    fn headers_only_returns_none() {
        let file = emlx("Subject: sync test\r\nFrom: a@example.org\r\n");
        assert_eq!(extract_clean_body(&file), None);
    }

    #[test]
    fn empty_body_returns_none() {
        let file = emlx("Subject: sync test\r\nContent-Type: text/plain\r\n\r\n");
        assert_eq!(extract_clean_body(&file), None);
    }

    #[test]
    fn garbage_bytes_return_none() {
        assert_eq!(extract_clean_body(b"\x00\x01\x02garbage-no-newline"), None);
        assert_eq!(extract_clean_body(b"xyz\nnot-a-length-line"), None);
    }

    #[test]
    fn crlf_plain_text_normalized() {
        let file = emlx(
            "Content-Type: text/plain; charset=utf-8\r\n\
            \r\n\
            Line one.\r\n\
            Line two.\r\n\
            \r\n\
            On Sun wrote:\r\n\
            > q\r\n",
        );
        let body = extract_clean_body(&file).expect("parses");
        assert_eq!(body, "Line one.\nLine two.");
        assert!(!body.contains('\r'));
    }

    #[test]
    fn whitespace_plain_part_falls_back_to_html() {
        let file = emlx(
            "Content-Type: multipart/alternative; boundary=BOUND\r\n\
            \r\n\
            --BOUND\r\n\
            Content-Type: text/plain; charset=utf-8\r\n\
            \r\n\
            \r\n   \r\n\
            --BOUND\r\n\
            Content-Type: text/html; charset=utf-8\r\n\
            \r\n\
            <p>HTML body here.</p>\r\n\
            --BOUND--\r\n",
        );
        let body = extract_clean_body(&file).expect("html fallback used");
        assert!(body.contains("HTML body here."), "{body}");
    }

    #[test]
    fn windows_1252_labeled_html_decodes_accented_french() {
        let html = "<html><body><p>Résumé du compte: café à côté.</p></body></html>";
        let bytes: Vec<u8> = html
            .chars()
            .map(|ch| u8::try_from(ch as u32).expect("latin-1 range"))
            .collect();
        let mut raw = "Content-Type: text/html; charset=windows-1252\r\n\r\n"
            .as_bytes()
            .to_vec();
        raw.extend_from_slice(&bytes);
        let file = build_emlx(&raw, PLIST);
        let cleaned = extract_clean_body(&file).expect("1252 html converts");
        assert!(
            cleaned.contains("Résumé du compte: café à côté."),
            "accents survive the 1252 decode: {cleaned}"
        );
    }
}
