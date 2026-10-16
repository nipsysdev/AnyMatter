//! Byte-level encoders: RFC 2047 encoded-words for headers and the
//! body transfer encodings (7bit, quoted-printable, base64). Every
//! choice between encodings is a pure function of its inputs.

use crate::generate::stable_hash;

/// Soft target for header lines (RFC 5322 recommendation).
pub const SOFT_LINE_LIMIT: usize = 78;
/// Absolute per-line cap (RFC 5322 requirement).
pub const HARD_LINE_LIMIT: usize = 998;
/// RFC 2047 §2: an encoded-word is at most 75 characters total.
pub const MAX_ENCODED_WORD_LEN: usize = 75;

const WORD_PREFIX_B: &str = "=?UTF-8?B?";
const WORD_PREFIX_Q: &str = "=?UTF-8?Q?";
const WORD_SUFFIX: &str = "?=";
/// 45 payload bytes base64-encode to 60 chars: 10 + 60 + 2 = 72 ≤ 75.
const B_BYTES_PER_WORD: usize = 45;
/// 63 Q chars fit the 75-char cap exactly: 10 + 63 + 2.
const Q_CHARS_PER_WORD: usize = 63;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum TransferEncoding {
    #[default]
    SevenBit,
    QuotedPrintable,
    Base64,
}

impl TransferEncoding {
    pub fn header_value(self) -> &'static str {
        match self {
            TransferEncoding::SevenBit => "7bit",
            TransferEncoding::QuotedPrintable => "quoted-printable",
            TransferEncoding::Base64 => "base64",
        }
    }
}

/// Any non-ASCII codepoint forces RFC 2047 encoding (headers) or a
/// non-7bit transfer encoding (bodies).
pub fn needs_word_encoding(text: &str) -> bool {
    !text.is_ascii()
}

/// 7bit is only legal for pure printable-ASCII text with lines short
/// enough to survive the mboxrd `>`-escape without breaking the 998
/// hard cap.
pub fn is_seven_bit_safe(text: &str) -> bool {
    text.chars()
        .all(|c| matches!(c, '\n' | '\t' | '\u{20}'..='\u{7e}'))
        && text
            .split('\n')
            .all(|line| line.len() <= HARD_LINE_LIMIT - 10)
}

/// Deterministic transfer-encoding pick among the encodings the body
/// is eligible for. The hash ignores the body content: eligibility
/// already encodes it, and a regenerated body of the same shape keeps
/// its encoding.
pub fn choose_transfer(scenario_id: &str, email_id: &str, body: &str) -> TransferEncoding {
    let eligible: &[TransferEncoding] = if is_seven_bit_safe(body) {
        &[
            TransferEncoding::SevenBit,
            TransferEncoding::QuotedPrintable,
            TransferEncoding::Base64,
        ]
    } else {
        &[TransferEncoding::QuotedPrintable, TransferEncoding::Base64]
    };
    eligible[(stable_hash(&[scenario_id, email_id, "transfer-encoding"]) % eligible.len() as u64)
        as usize]
}

pub fn encode_body(body: &str, encoding: TransferEncoding) -> String {
    encode_body_bytes(body.as_bytes(), encoding)
}

/// Byte-level form of [`encode_body`]: text/html parts may carry
/// non-UTF-8 charsets (windows-1252), whose bytes are not a valid
/// Rust `str` at any stage.
pub fn encode_body_bytes(bytes: &[u8], encoding: TransferEncoding) -> String {
    match encoding {
        TransferEncoding::SevenBit => {
            debug_assert!(
                bytes
                    .iter()
                    .all(|&b| matches!(b, b'\n' | b'\t' | 0x20..=0x7e)),
                "7bit-chosen body is not 7bit-safe"
            );
            String::from_utf8_lossy(bytes).into_owned()
        }
        TransferEncoding::QuotedPrintable => quoted_printable_bytes(bytes),
        TransferEncoding::Base64 => base64_wrap(bytes),
    }
}

/// Encode a whole header string as one or more adjacent encoded-words.
/// Whole-string encoding (never mixing raw text beside encoded-words)
/// is what makes the decode contract exact: decoders drop the single
/// WSP between adjacent encoded-words, so decoding yields the original
/// string byte-for-byte.
pub fn encode_words(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    if stable_hash(&["rfc2047", text]).is_multiple_of(2) {
        encode_words_b(text)
    } else {
        encode_words_q(text)
    }
}

fn encode_words_b(text: &str) -> String {
    let mut words = Vec::new();
    let mut chunk = String::new();
    for ch in text.chars() {
        if chunk.len() + ch.len_utf8() > B_BYTES_PER_WORD && !chunk.is_empty() {
            words.push(format!(
                "{WORD_PREFIX_B}{}{WORD_SUFFIX}",
                base64_encode(chunk.as_bytes())
            ));
            chunk.clear();
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        words.push(format!(
            "{WORD_PREFIX_B}{}{WORD_SUFFIX}",
            base64_encode(chunk.as_bytes())
        ));
    }
    words.join(" ")
}

fn q_encoded_len(byte: u8) -> usize {
    if byte == b' ' || q_literal(byte) {
        1
    } else {
        3
    }
}

/// RFC 2047 §4.2 printable literal: 33..=126 except `=`, `?`, `_`.
fn q_literal(byte: u8) -> bool {
    (33..=126).contains(&byte) && byte != b'=' && byte != b'?' && byte != b'_'
}

fn q_push_byte(out: &mut String, byte: u8) {
    match byte {
        b' ' => out.push('_'),
        _ if q_literal(byte) => out.push(byte as char),
        _ => out.push_str(&format!("={byte:02X}")),
    }
}

fn encode_words_q(text: &str) -> String {
    let mut words = Vec::new();
    let mut chunk = String::new();
    let mut encoded_len = 0usize;
    for ch in text.chars() {
        let ch_len: usize = ch.to_string().bytes().map(q_encoded_len).sum();
        if encoded_len + ch_len > Q_CHARS_PER_WORD && !chunk.is_empty() {
            words.push(format!("{WORD_PREFIX_Q}{chunk}{WORD_SUFFIX}"));
            chunk.clear();
            encoded_len = 0;
        }
        for byte in ch.to_string().bytes() {
            q_push_byte(&mut chunk, byte);
        }
        encoded_len += ch_len;
    }
    if !chunk.is_empty() {
        words.push(format!("{WORD_PREFIX_Q}{chunk}{WORD_SUFFIX}"));
    }
    words.join(" ")
}

/// RFC 2045 quoted-printable with LF line breaks: ≤76-char lines,
/// `=\n` soft breaks, trailing WSP before a (hard or soft) break
/// always encoded so no transport can eat it.
pub fn quoted_printable(body: &str) -> String {
    quoted_printable_bytes(body.as_bytes())
}

/// The byte-level quoted-printable encoder behind [`quoted_printable`]:
/// non-UTF-8 charsets (windows-1252) encode their raw bytes.
pub fn quoted_printable_bytes(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut first = true;
    for line in bytes.split(|&b| b == b'\n') {
        if !first {
            out.push('\n');
        }
        first = false;
        encode_qp_line(line, &mut out);
    }
    out
}

fn encode_qp_line(line: &[u8], out: &mut String) {
    // 75 content chars + the trailing '=' of a soft break = 76 per line.
    let mut col = 0usize;
    let mut pending_ws: Vec<u8> = Vec::new();
    for &byte in line {
        if byte == b' ' || byte == b'\t' {
            pending_ws.push(byte);
            continue;
        }
        let piece_len = if qp_literal(byte) { 1 } else { 3 };
        if col + pending_ws.len() + piece_len > 75 {
            for &ws in &pending_ws {
                push_qp_encoded(out, &mut col, ws);
            }
            out.push_str("=\n");
            col = 0;
        } else {
            for &ws in &pending_ws {
                out.push(ws as char);
                col += 1;
            }
        }
        pending_ws.clear();
        if qp_literal(byte) {
            if col == 75 {
                out.push_str("=\n");
                col = 0;
            }
            out.push(byte as char);
            col += 1;
        } else {
            push_qp_encoded(out, &mut col, byte);
        }
    }
    for &ws in &pending_ws {
        push_qp_encoded(out, &mut col, ws);
    }
}

fn push_qp_encoded(out: &mut String, col: &mut usize, byte: u8) {
    if *col + 3 > 75 {
        out.push_str("=\n");
        *col = 0;
    }
    out.push_str(&format!("={byte:02X}"));
    *col += 3;
}

/// RFC 2045 §6.7 literal set: printable ASCII except `=`.
fn qp_literal(byte: u8) -> bool {
    (33..=126).contains(&byte) && byte != b'='
}

const B64_ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bytes = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        out.push(B64_ALPHABET[(n >> 18 & 63) as usize] as char);
        out.push(B64_ALPHABET[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64_ALPHABET[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64_ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// base64 wrapped at the conventional 76 columns, LF line endings.
pub fn base64_wrap(data: &[u8]) -> String {
    let encoded = base64_encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 76 + 1);
    for line in encoded.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ascii"));
        out.push('\n');
    }
    out
}
