//! Extract and clean message bodies from Apple Mail `.emlx` files.
//!
//! Pipeline: framing split → MIME parse → prefer a genuine `text/plain`
//! part (never `body_text`, which fabricates text from HTML; the
//! reverse also holds — `body_html` fabricates HTML from plain, so the
//! plain branch must run first) → else DOM-cut `body_html(0)` and
//! convert with html2text → strip quoted replies and signatures.
//!
//! Privacy contract: text handled here is message-derived. It lands in
//! the store DB only — never in logs, errors, or events. Log counts,
//! phases, and row ids exclusively.

// The extraction contract the mirror worker builds against; kept even
// while nothing calls it.
#![allow(dead_code)]

pub(crate) mod domcut;
pub(crate) mod framing;
pub(crate) mod reply;

use mail_parser::{ContentType, Message, MessageParser, MimeHeaders};

/// Extract and clean a message body from raw `.emlx` bytes.
/// None = no usable body (malformed framing, unparseable MIME, or
/// blank body) — callers record a terminal "unavailable" state,
/// never an error.
///
/// SAFETY: html2text 0.17.1 has input-driven slicing panics (multibyte
/// characters at wrap boundaries). A poison message unwinds to None
/// here instead of killing the backfill thread.
pub(crate) fn extract_clean_body(emlx: &[u8]) -> Option<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let message_bytes = framing::split(emlx).ok()?;
        let message = MessageParser::default().parse(message_bytes)?;
        let text = first_plain_text(&message).or_else(|| html_body_text(&message))?;
        non_blank(reply::strip_quoted(&text))
    }))
    .ok()
    .flatten()
}

/// Text of the first `text/plain` part carrying non-whitespace
/// content. A missing Content-Type header defaults to text/plain
/// (RFC 2045), which mail-parser honors when classifying bare
/// RFC5322 bodies as text.
fn first_plain_text(message: &Message) -> Option<String> {
    message
        .parts
        .iter()
        .filter(|part| is_plain_text(part.content_type()))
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
/// the surviving markup to text. A conversion failure yields empty
/// text, which the final blank check turns into None.
fn html_body_text(message: &Message) -> Option<String> {
    let html = message.body_html(0)?;
    let kept = domcut::cut(&html).html;
    Some(html2text::from_read(kept.as_bytes(), 1_000_000).unwrap_or_default())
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
    use super::extract_clean_body;
    use crate::body::framing::build_emlx;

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
}
