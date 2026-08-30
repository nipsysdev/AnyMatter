//! Split an `.emlx` file into its RFC5322 message bytes and plist
//! trailer: a decimal byte-count line (left-justified in a 10-char
//! space-padded field), exactly that many message bytes (LF line
//! endings), then an ignorable XML plist trailer.
//!
//! Zero-copy: the returned slice borrows from the input. Error strings
//! carry numbers only — never file content — and this module logs
//! nothing.

// The split contract the downstream body stages build against; kept
// even while nothing calls it.
#![allow(dead_code)]

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FramingError {
    NoNewline,
    NotANumber,
    Truncated { claimed: usize, available: usize },
}

impl std::fmt::Display for FramingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FramingError::NoNewline => {
                write!(f, "emlx file has no newline, so no length line")
            }
            FramingError::NotANumber => {
                write!(f, "emlx first line is not a decimal byte count")
            }
            FramingError::Truncated { claimed, available } => write!(
                f,
                "emlx truncated: length line claims {claimed} message bytes, {available} available"
            ),
        }
    }
}

impl std::error::Error for FramingError {}

/// Parse the length line: one or more ASCII digits, optionally
/// padded with trailing spaces (Apple writes the count left-justified
/// in a 10-character field). A digit run too large for `usize` counts
/// as unparsable.
fn parse_length(line: &[u8]) -> Option<usize> {
    let digits: &[u8] = match line.iter().position(|&b| b == b' ') {
        Some(0) | None => line,
        Some(i) => {
            let (digits, pad) = line.split_at(i);
            if pad.iter().all(|&b| b == b' ') {
                digits
            } else {
                return None;
            }
        }
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

pub(crate) fn split(bytes: &[u8]) -> Result<&[u8], FramingError> {
    let line_end = bytes
        .iter()
        .position(|&b| b == b'\n')
        .ok_or(FramingError::NoNewline)?;
    let message_start = line_end + 1;
    let claimed = parse_length(&bytes[..line_end]).ok_or(FramingError::NotANumber)?;
    let available = bytes.len() - message_start;
    if claimed > available {
        return Err(FramingError::Truncated { claimed, available });
    }
    Ok(&bytes[message_start..message_start + claimed])
}

#[cfg(test)]
pub(crate) fn build_emlx(message: &[u8], plist: &[u8]) -> Vec<u8> {
    let mut file = Vec::with_capacity(message.len() + plist.len() + 8);
    file.extend_from_slice(format!("{}\n", message.len()).as_bytes());
    file.extend_from_slice(message);
    file.extend_from_slice(plist);
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLIST: &[u8] = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict></dict></plist>";

    #[test]
    fn valid_roundtrip_returns_message_bytes() {
        let message = b"Subject: sync test\n\nbody line one\nbody line two\n";
        let file = build_emlx(message, PLIST);
        assert_eq!(split(&file).unwrap(), message);
    }

    #[test]
    fn slice_is_zero_copy_at_documented_offsets() {
        let message = b"0123456789AB";
        let file = build_emlx(message, PLIST);
        let line1_len = file.iter().position(|&b| b == b'\n').unwrap();
        assert_eq!(line1_len, 2);
        let message_start = line1_len + 1;
        let trailer_start = message_start + message.len();
        assert_eq!(&file[trailer_start..], PLIST);
        let split_message = split(&file).unwrap();
        assert!(std::ptr::eq(
            split_message.as_ptr(),
            file[message_start..trailer_start].as_ptr()
        ));
    }

    #[test]
    fn exact_length_without_trailer_is_ok() {
        assert_eq!(split(b"5\nhello").unwrap(), b"hello");
    }

    #[test]
    fn space_padded_length_line_is_accepted() {
        // Apple writes the count left-justified in a 10-char field.
        assert_eq!(split(b"5         \nhello").unwrap(), b"hello");
        assert_eq!(split(b"3         \nhi!").unwrap(), b"hi!");
        // Padding must be spaces only, after the digits.
        assert_eq!(split(b"5 x       \nxx"), Err(FramingError::NotANumber));
        assert_eq!(split(b"5\t        \nxx"), Err(FramingError::NotANumber));
        assert_eq!(split(b" 5        \nxx"), Err(FramingError::NotANumber));
    }

    #[test]
    fn empty_message_with_trailer_is_ok() {
        let file = build_emlx(b"", PLIST);
        assert_eq!(split(&file).unwrap(), b"");
    }

    #[test]
    fn empty_message_without_trailer_is_ok() {
        assert_eq!(split(b"0\n").unwrap(), b"");
    }

    #[test]
    fn non_digit_length_lines_are_not_a_number() {
        for file in [
            b"12a\nxx".as_slice(),
            b"not-a-length\nxx".as_slice(),
            b"12\r\nxx".as_slice(),
        ] {
            assert_eq!(split(file), Err(FramingError::NotANumber));
        }
    }

    #[test]
    fn empty_length_line_is_not_a_number() {
        assert_eq!(split(b"\nxx"), Err(FramingError::NotANumber));
    }

    #[test]
    fn overflowing_digit_run_is_not_a_number() {
        assert_eq!(
            split(b"99999999999999999999999999999999\nxx"),
            Err(FramingError::NotANumber)
        );
    }

    #[test]
    fn truncated_reports_claimed_and_available() {
        assert_eq!(
            split(b"100\nabc"),
            Err(FramingError::Truncated {
                claimed: 100,
                available: 3
            })
        );
    }

    #[test]
    fn empty_file_is_no_newline() {
        assert_eq!(split(b""), Err(FramingError::NoNewline));
    }

    #[test]
    fn single_line_without_lf_is_no_newline() {
        assert_eq!(split(b"1234"), Err(FramingError::NoNewline));
    }

    #[test]
    fn message_with_lfs_and_binary_bytes_passes_through() {
        let message: &[u8] = &[
            b'H', b'e', b'a', b'd', b':', b'\n', b'\n', 0x00, 0x01, 0xFF, 0xFE, b'\n', b'%', 0x80,
            b'\r', b'\n',
        ];
        let file = build_emlx(message, PLIST);
        assert_eq!(split(&file).unwrap(), message);
    }

    #[test]
    fn error_display_carries_no_file_content() {
        let truncated = split(b"999\nTOPSECRET").unwrap_err().to_string();
        assert!(!truncated.contains("TOPSECRET"), "{truncated}");
        let not_a_number = split(b"12a\nTOPSECRET").unwrap_err().to_string();
        assert!(!not_a_number.contains("TOPSECRET"), "{not_a_number}");
        assert!(!not_a_number.contains("12a"), "{not_a_number}");
    }

    #[test]
    fn error_trait_is_implemented() {
        let err: Box<dyn std::error::Error> = Box::new(FramingError::NoNewline);
        assert_eq!(
            err.to_string(),
            "emlx file has no newline, so no length line"
        );
    }
}
