//! mboxrd container: writer and reader with the classic `>`-escaping
//! duel. Semantics settled here:
//! — writer escapes every message line matching `^>*From ` by
//!   prepending exactly one `>` (headers and body alike);
//! — reader splits only on `From ` lines whose remainder parses as
//!   `sender + asctime-style date`, so prose like "From the desk of…"
//!   stays body text;
//! — reader strips exactly one `>` from lines matching `^>+From `;
//! — exactly one blank line between messages, no Content-Length, LF
//!   endings, message text normalized to a single trailing LF (mbox
//!   cannot otherwise preserve trailing blank lines).

use chrono::{DateTime, Utc};

pub struct MboxEntry<'a> {
    /// Envelope sender — the address Return-Path would carry.
    pub envelope_sender: &'a str,
    pub date: DateTime<Utc>,
    pub message: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MboxMessage {
    pub envelope_sender: String,
    /// Full RFC 5322 bytes (headers, blank line, body), unescaped,
    /// ending in exactly one LF.
    pub bytes: Vec<u8>,
}

/// `From alice@example.com Fri Jan  9 13:07:02 2026` — ctime-style,
/// UTC, space-padded day.
pub fn from_line(envelope_sender: &str, date: DateTime<Utc>) -> String {
    format!(
        "From {} {}",
        envelope_sender,
        date.format("%a %b %e %H:%M:%S %Y")
    )
}

pub fn write_mboxrd(entries: &[MboxEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(from_line(entry.envelope_sender, entry.date).as_bytes());
        out.push(b'\n');
        let mut message = escape_from_lines(entry.message);
        while message.last() == Some(&b'\n') {
            message.pop();
        }
        message.push(b'\n');
        out.extend_from_slice(&message);
    }
    out
}

pub fn read_mboxrd(data: &[u8]) -> Result<Vec<MboxMessage>, String> {
    let mut messages = Vec::new();
    let mut current: Option<(String, Vec<u8>)> = None;
    for line in lines_inclusive(data) {
        if let Some(sender) = parse_from_line(line) {
            if let Some((sender, bytes)) = current.take() {
                messages.push(MboxMessage {
                    envelope_sender: sender,
                    bytes: normalize_final_newline(bytes),
                });
            }
            current = Some((sender.to_string(), Vec::new()));
        } else if let Some((_, bytes)) = current.as_mut() {
            bytes.extend_from_slice(unescape_from_line(line));
        } else if !line.iter().all(|&byte| byte == b'\n') {
            return Err("mbox content before the first From_ line".to_string());
        }
    }
    if let Some((sender, bytes)) = current {
        messages.push(MboxMessage {
            envelope_sender: sender,
            bytes: normalize_final_newline(bytes),
        });
    }
    Ok(messages)
}

fn normalize_final_newline(mut bytes: Vec<u8>) -> Vec<u8> {
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    bytes.push(b'\n');
    bytes
}

/// Prepend exactly one `>` to every line matching `^>*From `.
pub fn escape_from_lines(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len());
    for line in lines_inclusive(message) {
        if starts_after_quote_run(line, b"From ") {
            out.push(b'>');
        }
        out.extend_from_slice(line);
    }
    out
}

/// Strip exactly one `>` from every line matching `^>+From `.
pub fn unescape_from_line(line: &[u8]) -> &[u8] {
    let mut end = 0;
    while end < line.len() && line[end] == b'>' {
        end += 1;
    }
    if end > 0 && line[end..].starts_with(b"From ") {
        &line[1..]
    } else {
        line
    }
}

fn starts_after_quote_run(line: &[u8], prefix: &[u8]) -> bool {
    let mut end = 0;
    while end < line.len() && line[end] == b'>' {
        end += 1;
    }
    line[end..].starts_with(prefix)
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A delimiter From_ line: `From {sender} {Wkd Mon DD HH:MM:SS YYYY}`.
/// At least six tokens — sender plus the five date fields — so bare
/// prose ("From the desk of…") never matches.
fn parse_from_line(line: &[u8]) -> Option<&str> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let rest = line.strip_prefix(b"From ")?;
    let rest = std::str::from_utf8(rest).ok()?;
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() < 6 {
        return None;
    }
    let date = &tokens[1..6];
    let valid_day = matches!(date[2].parse::<u32>(), Ok(day) if (1..=31).contains(&day))
        && date[2].len() <= 2
        && date[2].chars().all(|c| c.is_ascii_digit());
    let valid_time = {
        let parts: Vec<&str> = date[3].split(':').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_digit()))
    };
    let valid_year = date[4].len() == 4 && date[4].chars().all(|c| c.is_ascii_digit());
    (WEEKDAYS.contains(&date[0])
        && MONTHS.contains(&date[1])
        && valid_day
        && valid_time
        && valid_year)
        .then_some(tokens[0])
}

/// Split keeping `\n` terminators; a final unterminated line is kept.
fn lines_inclusive(data: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, &byte) in data.iter().enumerate() {
        if byte == b'\n' {
            lines.push(&data[start..=index]);
            start = index + 1;
        }
    }
    if start < data.len() {
        lines.push(&data[start..]);
    }
    lines
}
