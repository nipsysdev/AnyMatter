//! The explicit RFC 5322 message builder: headers pushed in call order,
//! deterministic folding, LF endings, exact output bytes. Headers this
//! core knows about (addresses, subject, threading, MIME text) get
//! their encoding handled here; anything else can be injected raw for
//! later per-type header matrices (List-*, Auto-Submitted, A-R).

use super::dates;
use super::encode::{
    encode_body, encode_body_bytes, encode_words, is_seven_bit_safe, needs_word_encoding,
    TransferEncoding, HARD_LINE_LIMIT, SOFT_LINE_LIMIT,
};
use crate::schema::ZoneId;
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// Display-name surface form exactly as the world pins it.
    pub display: Option<String>,
    pub email: String,
}

impl Address {
    pub fn new(display: impl Into<String>, email: impl Into<String>) -> Self {
        Address {
            display: Some(display.into()),
            email: email.into(),
        }
    }

    pub fn bare(email: impl Into<String>) -> Self {
        Address {
            display: None,
            email: email.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultipartSubtype {
    Mixed,
    Alternative,
    Report,
    Related,
}

impl MultipartSubtype {
    fn as_str(self) -> &'static str {
        match self {
            MultipartSubtype::Mixed => "mixed",
            MultipartSubtype::Alternative => "alternative",
            MultipartSubtype::Report => "report",
            MultipartSubtype::Related => "related",
        }
    }
}

/// One node of a MIME part tree. Leaf bodies are already final text
/// (transfer-encoded where the type demands it); rendering only adds
/// per-part headers, boundaries, and blank-line separators.
#[derive(Debug, Clone)]
pub enum Part {
    Text {
        body: String,
        encoding: TransferEncoding,
    },
    /// Raw bytes of the authored source: utf-8 for the common path,
    /// windows-1252 when the mail renders through that charset. A
    /// `String` field cannot hold non-UTF-8 charsets.
    Html {
        body: Vec<u8>,
        charset: String,
        encoding: TransferEncoding,
    },
    Calendar {
        body: String,
        method: String,
    },
    DeliveryStatus {
        body: String,
    },
    Rfc822 {
        bytes: Vec<u8>,
    },
    Attachment {
        filename: String,
        mime: String,
        payload: Vec<u8>,
    },
    InlineAttachment {
        cid: String,
        filename: String,
        mime: String,
        payload: Vec<u8>,
    },
    Multipart {
        subtype: MultipartSubtype,
        report_type: Option<String>,
        boundary: String,
        parts: Vec<Part>,
    },
}

impl Part {
    fn content_type(&self) -> String {
        match self {
            Part::Text { encoding, .. } => format!(
                "text/plain; charset={}",
                match encoding {
                    TransferEncoding::SevenBit => "us-ascii",
                    _ => "utf-8",
                }
            ),
            Part::Html { charset, .. } => format!("text/html; charset={charset}"),
            Part::Calendar { method, .. } => {
                format!("text/calendar; charset=utf-8; method={method}")
            }
            Part::DeliveryStatus { .. } => "message/delivery-status".to_string(),
            Part::Rfc822 { .. } => "message/rfc822".to_string(),
            Part::Attachment { mime, .. } | Part::InlineAttachment { mime, .. } => mime.clone(),
            Part::Multipart {
                subtype,
                report_type,
                boundary,
                ..
            } => {
                let mut value = format!("multipart/{}; boundary=\"{boundary}\"", subtype.as_str());
                if let Some(report_type) = report_type {
                    value.push_str(&format!("; report-type=\"{report_type}\""));
                }
                if *subtype == MultipartSubtype::Related {
                    // RFC 2387 names the root part's type; the `start`
                    // param is omitted because the root is the first
                    // part.
                    value.push_str("; type=\"text/html\"");
                }
                value
            }
        }
    }

    /// CTE for a leaf part rendered as the message root: its headers
    /// live in the message header block, so the encoding must be
    /// pushed there too (`body_part`). Multipart roots carry none.
    fn root_transfer_encoding(&self) -> Option<&'static str> {
        match self {
            Part::Text { encoding, .. } | Part::Html { encoding, .. } => {
                Some(encoding.header_value())
            }
            Part::Calendar { body, .. } => Some(calendar_encoding(body).header_value()),
            Part::DeliveryStatus { .. } | Part::Rfc822 { .. } => Some("7bit"),
            Part::Attachment { .. } | Part::InlineAttachment { .. } => Some("base64"),
            Part::Multipart { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Message {
    headers: Vec<(String, String)>,
    body: String,
    encoding: TransferEncoding,
    root_part: Option<Box<Part>>,
}

impl Message {
    pub fn new() -> Self {
        Message::default()
    }

    /// `Date:` rendered in the sender's home timezone (cast
    /// geography).
    pub fn date(&mut self, instant: DateTime<Utc>, zone: ZoneId) -> &mut Self {
        self.raw_header("Date", &dates::rfc5322_date(instant, zone))
    }

    pub fn from(&mut self, address: &Address) -> &mut Self {
        self.address_header("From", std::slice::from_ref(address))
    }

    pub fn reply_to(&mut self, address: &Address) -> &mut Self {
        self.address_header("Reply-To", std::slice::from_ref(address))
    }

    pub fn to(&mut self, addresses: &[Address]) -> &mut Self {
        self.address_header("To", addresses)
    }

    pub fn cc(&mut self, addresses: &[Address]) -> &mut Self {
        if !addresses.is_empty() {
            self.address_header("Cc", addresses);
        }
        self
    }

    fn address_header(&mut self, name: &str, addresses: &[Address]) -> &mut Self {
        if !addresses.is_empty() {
            self.raw_header(name, &address_value(addresses));
        }
        self
    }

    /// `Subject:` — non-ASCII text becomes whole-string RFC 2047
    /// encoded-words so decoding returns the exact pinned surface.
    pub fn subject(&mut self, text: &str) -> &mut Self {
        let value = if needs_word_encoding(text) {
            encode_words(text)
        } else {
            text.to_string()
        };
        self.raw_header("Subject", &value)
    }

    pub fn message_id(&mut self, id: &str) -> &mut Self {
        self.raw_header("Message-ID", id)
    }

    pub fn in_reply_to(&mut self, id: &str) -> &mut Self {
        self.raw_header("In-Reply-To", id)
    }

    pub fn references(&mut self, ids: &[String]) -> &mut Self {
        if !ids.is_empty() {
            self.raw_header("References", &ids.join(" "));
        }
        self
    }

    /// The MIME headers for a text body carried with the given
    /// transfer encoding.
    pub fn mime_text(&mut self, encoding: TransferEncoding) -> &mut Self {
        let charset = match encoding {
            TransferEncoding::SevenBit => "us-ascii",
            TransferEncoding::QuotedPrintable | TransferEncoding::Base64 => "utf-8",
        };
        self.raw_header("MIME-Version", "1.0")
            .raw_header("Content-Type", &format!("text/plain; charset={charset}"))
            .raw_header("Content-Transfer-Encoding", encoding.header_value())
    }

    /// Inject a header whose value is already wire-ready ASCII (no
    /// address structuring, no RFC 2047). The value is folded like any
    /// other header, so injected lines still respect the line limits.
    pub fn raw_header(&mut self, name: &str, value: &str) -> &mut Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn text_body(&mut self, text: &str, encoding: TransferEncoding) -> &mut Self {
        assert!(
            encoding != TransferEncoding::SevenBit || is_seven_bit_safe(text),
            "7bit chosen for a body that is not 7bit-safe"
        );
        self.body = text.to_string();
        self.encoding = encoding;
        self
    }

    /// Attach a MIME part tree as the message body. Replaces the
    /// single-part text body; mutually exclusive with `text_body` +
    /// `mime_text`, which keep their exact legacy byte output. A leaf
    /// root part also gets its Content-Transfer-Encoding pushed into
    /// the header block, where `render` expects to find it.
    pub fn body_part(&mut self, part: Part) -> &mut Self {
        assert!(
            self.body.is_empty() && self.encoding == TransferEncoding::SevenBit,
            "body_part cannot replace an already-set text body"
        );
        self.raw_header("MIME-Version", "1.0");
        self.raw_header("Content-Type", &part.content_type());
        if let Some(cte) = part.root_transfer_encoding() {
            self.raw_header("Content-Transfer-Encoding", cte);
        }
        self.root_part = Some(Box::new(part));
        self
    }

    pub fn transfer_encoding(&self) -> TransferEncoding {
        self.encoding
    }

    pub fn render(&self) -> Vec<u8> {
        let mut out = String::new();
        for (name, value) in &self.headers {
            out.push_str(&fold_header(name, value));
            out.push('\n');
        }
        out.push('\n');
        match &self.root_part {
            Some(part) => out.push_str(&render_part(part, true)),
            None => {
                out.push_str(&encode_body(&self.body, self.encoding));
            }
        }
        out.into_bytes()
    }
}

/// Render one part: per-part headers, blank line, body content. Never
/// ends with a trailing LF — the enclosing multipart (or the message
/// container) supplies the line terminator that precedes the next
/// boundary, which keeps decoded bodies byte-exact. The root part's
/// headers live in the message header block (pushed by `body_part`),
/// so the root suppresses its duplicate MIME-preamble copy a real MTA
/// never emits.
fn render_part(part: &Part, root: bool) -> String {
    match part {
        Part::Text { body, encoding } => leaf_part(
            root,
            vec![
                ("Content-Type", part.content_type()),
                (
                    "Content-Transfer-Encoding",
                    encoding.header_value().to_string(),
                ),
            ],
            encode_body(body, *encoding),
        ),
        Part::Html { body, encoding, .. } => leaf_part(
            root,
            vec![
                ("Content-Type", part.content_type()),
                (
                    "Content-Transfer-Encoding",
                    encoding.header_value().to_string(),
                ),
            ],
            encode_body_bytes(trim_trailing_lf_bytes(body), *encoding),
        ),
        Part::Calendar { body, .. } => {
            // A non-ASCII calendar body under implicit 7bit is invalid
            // (RFC 2045 §6.1), so the encoding follows the content.
            let encoding = calendar_encoding(body);
            leaf_part(
                root,
                vec![
                    ("Content-Type", part.content_type()),
                    (
                        "Content-Transfer-Encoding",
                        encoding.header_value().to_string(),
                    ),
                ],
                encode_body(trim_trailing_lf(body), encoding),
            )
        }
        Part::DeliveryStatus { body } => leaf_part(
            root,
            vec![
                ("Content-Type", "message/delivery-status".to_string()),
                ("Content-Transfer-Encoding", "7bit".to_string()),
            ],
            trim_trailing_lf(body).to_string(),
        ),
        Part::Rfc822 { bytes } => leaf_part(
            root,
            vec![
                ("Content-Type", "message/rfc822".to_string()),
                ("Content-Transfer-Encoding", "7bit".to_string()),
            ],
            trim_trailing_lf(&String::from_utf8_lossy(bytes)).to_string(),
        ),
        Part::Attachment {
            filename,
            mime,
            payload,
        } => leaf_part(
            root,
            vec![
                (
                    "Content-Type",
                    format!("{mime}; name={}", quoted_filename(filename)),
                ),
                ("Content-Transfer-Encoding", "base64".to_string()),
                (
                    "Content-Disposition",
                    format!("attachment; filename={}", quoted_filename(filename)),
                ),
            ],
            trim_trailing_lf(&super::encode::base64_wrap(payload)).to_string(),
        ),
        Part::InlineAttachment {
            cid,
            filename,
            mime,
            payload,
        } => leaf_part(
            root,
            vec![
                (
                    "Content-Type",
                    format!("{mime}; name={}", quoted_filename(filename)),
                ),
                ("Content-Transfer-Encoding", "base64".to_string()),
                ("Content-ID", format!("<{cid}>")),
                (
                    "Content-Disposition",
                    format!("inline; filename={}", quoted_filename(filename)),
                ),
            ],
            trim_trailing_lf(&super::encode::base64_wrap(payload)).to_string(),
        ),
        Part::Multipart {
            boundary, parts, ..
        } => {
            let mut out = String::new();
            if !root {
                out.push_str(&format!(
                    "{}\n\n",
                    fold_header("Content-Type", &part.content_type())
                ));
            }
            for child in parts {
                out.push_str(&format!("--{boundary}\n"));
                out.push_str(&render_part(child, false));
                out.push('\n');
            }
            out.push_str(&format!("--{boundary}--"));
            out
        }
    }
}

/// The filename as a quoted-string parameter value: embedded quotes
/// and backslashes are escaped, and line breaks become spaces (a
/// break inside the value would otherwise ride fold_header's
/// sanitizer out of the quoted-string and into the header structure).
fn quoted_filename(name: &str) -> String {
    let mut quoted = String::with_capacity(name.len() + 2);
    quoted.push('"');
    for c in name.chars() {
        match c {
            '\r' | '\n' => quoted.push(' '),
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(c);
            }
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// Leaf part frame: per-part headers, blank line, body — unless the
/// leaf IS the root, whose headers were pushed into the message
/// header block by `body_part`.
fn leaf_part(root: bool, headers: Vec<(&str, String)>, body: String) -> String {
    if root {
        return body;
    }
    let mut frame = String::new();
    for (name, value) in &headers {
        frame.push_str(&fold_header(name, value));
        frame.push('\n');
    }
    frame.push('\n');
    frame.push_str(&body);
    frame
}

/// The one calendar-encoding decision point: 7bit when the body is
/// 7bit-safe, quoted-printable otherwise (a non-ASCII body under
/// implicit 7bit is invalid, RFC 2045 §6.1).
fn calendar_encoding(body: &str) -> TransferEncoding {
    if is_seven_bit_safe(body) {
        TransferEncoding::SevenBit
    } else {
        TransferEncoding::QuotedPrintable
    }
}

fn trim_trailing_lf(text: &str) -> &str {
    text.trim_end_matches('\n')
}

fn trim_trailing_lf_bytes(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
    }
    &bytes[..end]
}

impl Address {
    /// `Display Name <addr>` with the display form kept exactly: bare
    /// atom phrase when strict RFC 5322 allows it, quoted-string when
    /// it contains specials, whole-string encoded-words when non-ASCII.
    pub fn to_header_form(&self) -> String {
        let Some(display) = self.display.as_deref().filter(|d| !d.is_empty()) else {
            return self.email.clone();
        };
        let display_part = if needs_word_encoding(display) {
            encode_words(display)
        } else if is_bare_phrase(display) {
            display.to_string()
        } else {
            quote_phrase(display)
        };
        format!("{display_part} <{}>", self.email)
    }
}

fn address_value(addresses: &[Address]) -> String {
    addresses
        .iter()
        .map(Address::to_header_form)
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_bare_phrase(display: &str) -> bool {
    fn atom_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c)
    }
    let words: Vec<&str> = display.split(' ').collect();
    !display.is_empty()
        && !display.starts_with(' ')
        && !display.ends_with(' ')
        && !display.contains("  ")
        && words.iter().all(|word| word.chars().all(atom_char))
}

fn quote_phrase(display: &str) -> String {
    let mut quoted = String::with_capacity(display.len() + 2);
    quoted.push('"');
    for c in display.chars() {
        if c == '"' || c == '\\' {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

/// Fold `Name: value` to ≤78-char lines where feasible (998 hard cap):
/// continuation lines start with a single space, breaks only at spaces.
/// Encoded-words and msg-ids never split — they are space-free tokens.
pub fn fold_header(name: &str, value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut lines: Vec<String> = Vec::new();
    let mut current = format!("{name}:");
    for token in sanitized.split(' ').filter(|t| !t.is_empty()) {
        if current.len() + 1 + token.len() > HARD_LINE_LIMIT {
            lines.push(std::mem::take(&mut current));
            for chunk in hard_chunks(token) {
                lines.push(chunk);
            }
            current = lines.pop().unwrap_or_default();
        } else if current.len() > name.len() + 1
            && current.len() + 1 + token.len() > SOFT_LINE_LIMIT
        {
            lines.push(std::mem::take(&mut current));
            current = format!(" {token}");
        } else {
            current.push(' ');
            current.push_str(token);
        }
    }
    lines.push(current);
    lines.join("\n")
}

/// Last-resort split of a pathological >996-char token; never reached
/// by this core's own values (encoded-words ≤75, QP lines ≤76).
fn hard_chunks(token: &str) -> Vec<String> {
    token
        .as_bytes()
        .chunks(HARD_LINE_LIMIT - 2)
        .map(|chunk| format!(" {}", String::from_utf8_lossy(chunk)))
        .collect()
}
