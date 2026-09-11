//! Pure mboxrd container reader (no chrono, no fs): split a byte
//! stream into messages on valid `From ` envelope lines, strip one
//! `>` from `^>+From `-escaped body lines, and normalize each message
//! to exactly one trailing LF. A line qualifies as a delimiter only
//! when its remainder parses as `sender + asctime date`, so prose
//! like "From the desk of…" stays body text. A trailing CR (CRLF
//! files) is accepted on delimiters for the check only — message
//! bytes keep their bytes as-is.

use super::ImportError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MboxMessage {
    pub(crate) envelope_sender: String,
    /// Full RFC 5322 bytes (headers, blank line, body), unescaped,
    /// ending in exactly one LF.
    pub(crate) bytes: Vec<u8>,
}

pub(crate) fn read_mboxrd(data: &[u8]) -> Result<Vec<MboxMessage>, ImportError> {
    let mut messages = Vec::new();
    let mut current: Option<(String, Vec<u8>)> = None;
    for line in lines_inclusive(data) {
        if let Some(sender) = parse_from_line(line) {
            if let Some((sender, bytes)) = current.take() {
                push_nonblank(&mut messages, sender, bytes);
            }
            current = Some((sender.to_string(), Vec::new()));
        } else if let Some((_, bytes)) = current.as_mut() {
            bytes.extend_from_slice(unescape_from_line(line));
        } else if !line.iter().all(|&byte| byte == b'\n') {
            return Err(ImportError::LeadingGarbage);
        }
    }
    if let Some((sender, bytes)) = current {
        push_nonblank(&mut messages, sender, bytes);
    }
    Ok(messages)
}

/// A trailing delimiter with nothing after it, back-to-back
/// delimiters, or nothing but blank lines between them is not a
/// message: emit nothing instead of an all-NULL row.
fn push_nonblank(messages: &mut Vec<MboxMessage>, envelope_sender: String, bytes: Vec<u8>) {
    let message = finish(envelope_sender, bytes);
    if message.bytes.iter().any(|byte| !byte.is_ascii_whitespace()) {
        messages.push(message);
    }
}

fn finish(envelope_sender: String, bytes: Vec<u8>) -> MboxMessage {
    let mut bytes = bytes;
    while bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    bytes.push(b'\n');
    MboxMessage {
        envelope_sender,
        bytes,
    }
}

/// Strip exactly one `>` from every line matching `^>+From `.
fn unescape_from_line(line: &[u8]) -> &[u8] {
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

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A delimiter From_ line: `From {sender} {Wkd Mon DD HH:MM:SS YYYY}`.
/// At least six tokens — sender plus the five date fields — so bare
/// prose never matches. A single trailing CR (CRLF files) is part of
/// the line ending, not the year token.
fn parse_from_line(line: &[u8]) -> Option<&str> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let rest = std::str::from_utf8(line.strip_prefix(b"From ")?).ok()?;
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.len() < 6 {
        return None;
    }
    let date = &tokens[1..6];
    let valid_day = matches!(date[2].parse::<u32>(), Ok(day) if (1..=31).contains(&day))
        && date[2].len() <= 2
        && date[2].bytes().all(|b| b.is_ascii_digit());
    let valid_time = {
        let parts: Vec<&str> = date[3].split(':').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit()))
    };
    let valid_year = date[4].len() == 4 && date[4].bytes().all(|b| b.is_ascii_digit());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mbox(content: &str) -> Vec<u8> {
        content.as_bytes().to_vec()
    }

    #[test]
    fn splits_multiple_messages_and_keeps_envelope_senders() {
        let data = mbox(
            "From alice@example.test Thu Feb 20 14:04:05 2025\n\
             Subject: one\n\nbody one\n\
             From bob@example.test Fri Feb 21 09:00:00 2025\n\
             Subject: two\n\nbody two\n",
        );
        let messages = read_mboxrd(&data).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].envelope_sender, "alice@example.test");
        assert_eq!(messages[1].envelope_sender, "bob@example.test");
        assert_eq!(messages[0].bytes, b"Subject: one\n\nbody one\n".to_vec());
        assert_eq!(messages[1].bytes, b"Subject: two\n\nbody two\n".to_vec());
    }

    /// The `>>From ` quirk: a body line quoted as `>From x` is stored
    /// escaped as `>>From x`, and the reader strips exactly one `>`.
    #[test]
    fn from_escaped_lines_round_trip() {
        let data = mbox(
            "From alice@example.test Thu Feb 20 14:04:05 2025\n\
             Subject: quirk\n\n\
             >From the record\n\
             >>From deeper\n\
             plain From line with no date is not special\n",
        );
        let messages = read_mboxrd(&data).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].bytes,
            b"Subject: quirk\n\n\
              From the record\n\
              >From deeper\n\
              plain From line with no date is not special\n"
                .to_vec()
        );
    }

    #[test]
    fn prose_from_line_is_not_a_delimiter() {
        let data = mbox(
            "From alice@example.test Thu Feb 20 14:04:05 2025\n\
             Subject: prose\n\n\
             From the desk of my accountant, warm regards\n\
             From alpha Mon Feb 20 10:00 2026\n",
        );
        let messages = read_mboxrd(&data).unwrap();
        assert_eq!(messages.len(), 1);
        assert!(messages[0]
            .bytes
            .windows(b"From the desk".len())
            .any(|w| w == b"From the desk"));
        assert!(messages[0]
            .bytes
            .windows(b"From alpha".len())
            .any(|w| w == b"From alpha"));
    }

    #[test]
    fn delimiter_requires_wellformed_asctime_date() {
        let sender = |rest: &str| {
            let line = format!("From {rest}\n");
            parse_from_line(line.as_bytes()).map(str::to_string)
        };
        assert_eq!(
            sender("alice@example.test Thu Feb 20 14:04:05 2025"),
            Some("alice@example.test".to_string())
        );
        assert_eq!(
            sender("alice@example.test Sun Feb  1 09:05:06 2026"),
            Some("alice@example.test".to_string())
        );
        assert_eq!(sender("the desk of someone"), None);
        assert_eq!(sender("alice@example.test Fed 20 14:04:05 2025"), None);
        assert_eq!(sender("alice@example.test Thu Xxy 20 14:04:05 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 200 14:04:05 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 0 14:04:05 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 00 14:04:05 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 32 14:04:05 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 20 14:04 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 20 14:04:0x 2025"), None);
        assert_eq!(sender("alice@example.test Thu Feb 20 14:04:05 25"), None);
    }

    #[test]
    fn content_before_first_from_line_is_an_error() {
        let data = mbox("random leading junk\n\nFrom a@x.test Thu Feb 20 14:04:05 2025\n\nbody\n");
        assert_eq!(read_mboxrd(&data), Err(ImportError::LeadingGarbage));
    }

    #[test]
    fn blank_leading_lines_are_ignored() {
        let data = mbox("\n\nFrom a@x.test Thu Feb 20 14:04:05 2025\n\nbody\n");
        let messages = read_mboxrd(&data).unwrap();
        assert_eq!(messages.len(), 1);
    }

    #[test]
    fn trailing_newlines_normalize_to_exactly_one_lf() {
        let data = mbox(
            "From a@x.test Thu Feb 20 14:04:05 2025\n\
             Subject: pad\n\nbody\n\n\n\n",
        );
        let messages = read_mboxrd(&data).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].bytes, b"Subject: pad\n\nbody\n".to_vec());
    }

    #[test]
    fn unterminated_final_line_is_kept_and_normalized() {
        let data = mbox("From a@x.test Thu Feb 20 14:04:05 2025\n\nbody without newline");
        let messages = read_mboxrd(&data).unwrap();
        // The blank line after the delimiter is message content (an
        // empty header block), so it survives inside the message.
        assert_eq!(messages[0].bytes, b"\nbody without newline\n".to_vec());
    }

    #[test]
    fn empty_input_is_no_messages() {
        assert!(read_mboxrd(b"").unwrap().is_empty());
        assert!(read_mboxrd(b"\n\n\n").unwrap().is_empty());
    }

    /// A trailing delimiter with nothing after it, back-to-back
    /// delimiters, or only blank lines between delimiters yield no
    /// phantom empty message.
    #[test]
    fn blank_messages_are_skipped() {
        let trailing = mbox(
            "From a@x.test Thu Feb 20 14:04:05 2025\n\
             Subject: one\n\nbody one\n\
             From b@x.test Fri Feb 21 09:00:00 2025\n",
        );
        let messages = read_mboxrd(&trailing).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].envelope_sender, "a@x.test");

        let consecutive = mbox(
            "From a@x.test Thu Feb 20 14:04:05 2025\n\
             Subject: one\n\nbody one\n\
             From b@x.test Fri Feb 21 09:00:00 2025\n\
             From c@x.test Sat Feb 22 10:00:00 2025\n\
             Subject: three\n\nbody three\n",
        );
        let messages = read_mboxrd(&consecutive).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].envelope_sender, "a@x.test");
        assert_eq!(messages[1].envelope_sender, "c@x.test");

        let blanks_only = mbox("From a@x.test Thu Feb 20 14:04:05 2025\n\n\n\n");
        assert!(read_mboxrd(&blanks_only).unwrap().is_empty());
    }

    /// CRLF files: the delimiter check tolerates the CR, and message
    /// bytes keep their CRs for the RFC 5322 parser.
    #[test]
    fn crlf_delimiters_split_and_message_bytes_keep_crs() {
        let data = mbox(
            "From alice@example.test Thu Feb 20 14:04:05 2025\r\n\
             Subject: one\r\n\r\nbody one\r\n\
             From bob@example.test Fri Feb 21 09:00:00 2025\r\n\
             Subject: two\r\n\r\nbody two\r\n",
        );
        let messages = read_mboxrd(&data).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].envelope_sender, "alice@example.test");
        assert_eq!(messages[1].envelope_sender, "bob@example.test");
        assert_eq!(
            messages[0].bytes,
            b"Subject: one\r\n\r\nbody one\r\n".to_vec()
        );
        assert_eq!(
            messages[1].bytes,
            b"Subject: two\r\n\r\nbody two\r\n".to_vec()
        );
    }
}
