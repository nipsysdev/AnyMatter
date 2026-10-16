//! OTP family: flat one-column mail whose code gets the prominent
//! treatment — a large centered block. Authored lines map to
//! paragraphs; the first code-shaped token (six digits, or an eight
//! character no-confusion alphanumeric) also renders inside the box,
//! the expected duplication of real code mails.

use super::authored_blocks;
use super::escape::html_escape_text;

pub(super) fn render(subject: &str, body: &str, charset_label: &str) -> String {
    let mut out = String::with_capacity(2 * 1024);
    out.push_str("<!DOCTYPE html>\n<html>\n<head>\n");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Type\" content=\"text/html; charset={charset_label}\">\n"
    ));
    out.push_str(&format!(
        "<title>{}</title>\n</head>\n",
        html_escape_text(subject)
    ));
    out.push_str("<body style=\"margin:0;padding:0;background-color:#ffffff;\">\n");
    out.push_str("<div style=\"font-family:Arial,Helvetica,sans-serif;max-width:480px;margin:0 auto;padding:24px 16px;color:#222222;font-size:14px;line-height:1.6;\">\n");
    for line in authored_blocks(body) {
        out.push_str(&format!(
            "<p style=\"margin:0 0 14px;\">{}</p>\n",
            html_escape_text(line)
        ));
    }
    if let Some(code) = code_in(body) {
        out.push_str(&format!(
            "<div style=\"margin:20px 0;padding:18px 24px;background-color:#f2f2f2;border:1px solid #dddddd;text-align:center;font-size:32px;font-weight:bold;letter-spacing:8px;color:#111111;\">{}</div>\n",
            html_escape_text(&code)
        ));
    }
    out.push_str("</div>\n</body>\n</html>");
    out
}

/// The body's first code-shaped token: exactly six ASCII digits, else
/// exactly eight characters of the no-confusion alphabet. Sentence
/// punctuation after the token is not part of the code.
fn code_in(body: &str) -> Option<String> {
    let mut alnum = None;
    for token in body.split_whitespace() {
        let bare = token.trim_end_matches(['.', '!', '?', ':', ';', ',']);
        if is_six_digits(bare) {
            return Some(bare.to_string());
        }
        if alnum.is_none() && is_alnum_eight(bare) {
            alnum = Some(bare.to_string());
        }
    }
    alnum
}

fn is_six_digits(token: &str) -> bool {
    token.len() == 6 && token.bytes().all(|b| b.is_ascii_digit())
}

fn is_alnum_eight(token: &str) -> bool {
    token.len() == 8
        && token.bytes().all(|b| {
            matches!(b, b'2'..=b'9') || (b.is_ascii_uppercase() && !matches!(b, b'I' | b'L' | b'O'))
        })
}
