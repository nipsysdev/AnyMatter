//! RFC 5322 message bytes → the import row fields: bare sender address, space-joined To+Cc
//! recipients, to_names JSON keyed by To-address in insertion order, unix-seconds dates, plus
//! the mids threading consumes. Unparseable bytes yield an empty row — the message still
//! imports, with only the envelope sender kept.

use mail_parser::{Address, DateTime, MessageParser};
use serde_json::{Map, Value};

use super::threading::ThreadMessage;
use crate::store::filing::automated::SniffHeaders;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedMessage {
    pub subject: Option<String>,
    pub sender: Option<String>,
    pub sender_name: Option<String>,
    pub recipients: Option<String>,
    pub to_addresses: Vec<String>,
    pub to_names: String,
    pub date_sent: Option<i64>,
    pub threading: ThreadMessage,
    pub sniff: SniffHeaders,
    pub delivered_to: Option<String>,
}

impl Default for ParsedMessage {
    fn default() -> Self {
        Self {
            subject: None,
            sender: None,
            sender_name: None,
            recipients: None,
            to_addresses: Vec::new(),
            to_names: "{}".to_string(),
            date_sent: None,
            threading: ThreadMessage::default(),
            sniff: SniffHeaders::default(),
            delivered_to: None,
        }
    }
}

pub(crate) fn parse_message(raw: &[u8], envelope_sender: Option<&str>) -> ParsedMessage {
    // The header scan runs even when the MIME parse fails: headers are
    // a separate concern from body parseability.
    let sniff = SniffHeaders::from_raw_message(raw);
    // Delivered-To stamps the receiving mailbox; the raw scan reads it
    // even when the MIME parse rejects the message.
    let delivered_to =
        raw_header(raw, b"Delivered-To").and_then(|value| envelope_address(value.trim()));
    let Some(message) = MessageParser::default().parse(raw) else {
        return ParsedMessage {
            sender: envelope_sender.and_then(envelope_address),
            delivered_to,
            sniff,
            ..ParsedMessage::default()
        };
    };
    let from_addrs = addresses(message.from());
    let from = from_addrs
        .iter()
        .find(|addr| addr.address.is_some())
        .copied();
    let to = addresses(message.to());
    let cc = addresses(message.cc());
    let recipients = {
        let bare: Vec<&str> = to
            .iter()
            .chain(cc.iter())
            .filter_map(|addr| addr.address.as_deref())
            .collect();
        if bare.is_empty() {
            None
        } else {
            Some(bare.join(" "))
        }
    };
    let sender_name = match from {
        Some(addr) => addr.name.as_deref().map(str::to_string),
        None => from_addrs
            .iter()
            .find_map(|addr| addr.name.as_deref())
            .map(str::to_string),
    };
    // When the From: header names no address and no display name, the mbox delivery line's
    // sender stands in — kept only when it is itself an address.
    let sender = from
        .and_then(|addr| addr.address.as_deref().map(str::to_string))
        .or_else(|| {
            if sender_name.is_none() {
                envelope_sender.and_then(envelope_address)
            } else {
                None
            }
        });
    ParsedMessage {
        subject: message.subject().map(str::to_string),
        sender,
        sender_name,
        recipients,
        to_addresses: to
            .iter()
            .filter_map(|addr| addr.address.as_deref().map(str::to_string))
            .collect(),
        to_names: to_names_json(&to),
        date_sent: message.date().and_then(|date| checked_date_sent(date, raw)),
        threading: ThreadMessage {
            message_id: message.message_id().map(str::to_string),
            in_reply_to: message.in_reply_to().as_text().map(str::to_string),
            references: message
                .references()
                .as_text_list()
                .map(|list| list.iter().map(|mid| mid.to_string()).collect())
                .unwrap_or_default(),
        },
        sniff,
        delivered_to,
    }
}

/// The delivery line's sender joins only when it is itself an address: one optional bracket pair
/// around a local@domain token, ≤254 chars, no stray brackets; anything else leaves the sender
/// NULL. C0/C1 control characters are stripped from consideration before validation — an
/// address carrying any never passes.
fn envelope_address(token: &str) -> Option<String> {
    let bare = token
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(token);
    if bare.chars().any(|c| c.is_control()) {
        return None;
    }
    let (local, domain) = bare.rsplit_once('@')?;
    let is_address =
        !local.is_empty() && !domain.is_empty() && !bare.contains(['<', '>']) && bare.len() <= 254;
    is_address.then(|| bare.to_string())
}

fn addresses<'a>(header: Option<&'a Address<'_>>) -> Vec<&'a mail_parser::Addr<'a>> {
    match header {
        Some(Address::List(list)) => list.iter().collect(),
        Some(Address::Group(groups)) => groups
            .iter()
            .flat_map(|group| group.addresses.iter())
            .collect(),
        _ => Vec::new(),
    }
}

/// JSON object mapping To-address → display name or null, insertion order preserved.
fn to_names_json(to: &[&mail_parser::Addr]) -> String {
    let mut map = Map::new();
    for addr in to {
        if let Some(address) = &addr.address {
            let name = addr
                .name
                .as_ref()
                .map(|name| Value::String(name.to_string()))
                .unwrap_or(Value::Null);
            map.insert(address.to_string(), name);
        }
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string())
}

/// The parser accepts impossible dates (Feb 30 rolls forward) and rewrites non-compliant ones
/// into unrelated fields, so the parsed day/month/year are checked against the header's own
/// tokens and the month's length; a header without an extractable triple keeps the parser's
/// verdict.
fn checked_date_sent(date: &DateTime, raw: &[u8]) -> Option<i64> {
    if let Some((day, month, year)) = raw_date_header(raw).as_deref().and_then(date_tokens) {
        if (day, month, year) != (date.day, date.month, date.year)
            || date.day > days_in_month(date.year, date.month)
        {
            return None;
        }
    }
    Some(date.to_timestamp())
}

/// The Date header's raw text with folded lines joined — the parsed value can disagree with
/// exactly these tokens.
fn raw_date_header(raw: &[u8]) -> Option<String> {
    raw_header(raw, b"Date")
}

/// One message header's raw text with folded continuation lines
/// joined, read straight from the message bytes — the parsed value can
/// disagree with exactly these tokens. The first occurrence wins; a
/// folded continuation never opens a header, and any later
/// non-continuation line ends the scan.
fn raw_header(raw: &[u8], name: &[u8]) -> Option<String> {
    let mut value: Option<Vec<u8>> = None;
    for line in raw.split(|byte| *byte == b'\n') {
        // The CR belongs to the line ending: a lone CR is the blank
        // line that ends the header block, not a folded continuation.
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        if line.first().is_some_and(|byte| byte.is_ascii_whitespace()) {
            if let Some(bytes) = value.as_mut() {
                bytes.push(b' ');
                bytes.extend(
                    line.iter()
                        .copied()
                        .skip_while(|byte| byte.is_ascii_whitespace()),
                );
            }
        } else if value.is_some() {
            break;
        } else if line.len() > name.len()
            && line[..name.len()].eq_ignore_ascii_case(name)
            && line[name.len()] == b':'
        {
            value = Some(line[name.len() + 1..].to_vec());
        }
    }
    Some(String::from_utf8_lossy(&value?).into_owned())
}

/// First occurrence of each core date token; both token orders occur (day-month-year and month-day asctime).
fn date_tokens(header: &str) -> Option<(u8, u8, u16)> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut day = None;
    let mut month = None;
    let mut year = None;
    for token in header.split_whitespace() {
        let digits = token.bytes().all(|byte| byte.is_ascii_digit());
        if day.is_none() && digits && (1..=2).contains(&token.len()) {
            day = token.parse().ok();
        } else if month.is_none() && token.len() == 3 {
            if let Some(index) = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(token)) {
                month = Some(index as u8 + 1);
            }
        } else if year.is_none() && digits && token.len() == 4 {
            year = token.parse().ok();
        }
    }
    Some((day?, month?, year?))
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE: &str = "From: Ann One <ann@example.test>\n\
         To: Ben Two <ben@example.test>, cid@example.test\n\
         Cc: Dee Three <dee@example.test>\n\
         Subject: Parity check\n\
         Date: Thu, 20 Feb 2025 14:04:05 +0000\n\
         Message-ID: <root@example.test>\n\
         In-Reply-To: <parent@example.test>\n\
         References: <grand@example.test> <parent@example.test>\n\
         \n\
         The body text.\n";

    #[test]
    fn headers_map_to_parity_fields() {
        let parsed = parse_message(MESSAGE.as_bytes(), None);
        assert_eq!(parsed.subject.as_deref(), Some("Parity check"));
        assert_eq!(parsed.sender.as_deref(), Some("ann@example.test"));
        assert_eq!(parsed.sender_name.as_deref(), Some("Ann One"));
        assert_eq!(
            parsed.recipients.as_deref(),
            Some("ben@example.test cid@example.test dee@example.test")
        );
        assert_eq!(
            parsed.to_names,
            r#"{"ben@example.test":"Ben Two","cid@example.test":null}"#
        );
        assert_eq!(parsed.date_sent, Some(1_740_060_245));
    }

    #[test]
    fn date_offset_converts_to_utc_seconds() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: Thu, 20 Feb 2025 15:04:05 +0100\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, Some(1_740_060_245));
    }

    #[test]
    fn date_half_hour_offset_converts() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: Thu, 20 Feb 2025 14:34:45 +0530\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, Some(1_740_042_285));
    }

    /// A quoted display name with a comma is one display name, not
    /// two addresses; the JSON round-trips it quoted.
    #[test]
    fn quoted_display_names_round_trip() {
        let parsed = parse_message(
            b"From: \"Tremblay, Marc\" <marc@x.test>\n\
               To: \"Smith, Jane\" <jane@y.test>\n\
               Subject: names\n\nbody\n",
            None,
        );
        assert_eq!(parsed.sender.as_deref(), Some("marc@x.test"));
        assert_eq!(parsed.sender_name.as_deref(), Some("Tremblay, Marc"));
        assert_eq!(parsed.to_names, r#"{"jane@y.test":"Smith, Jane"}"#);
    }

    #[test]
    fn multi_address_from_takes_first() {
        let parsed = parse_message(
            b"From: Ann One <ann@x.test>, Ben Two <ben@x.test>\n\nbody\n",
            None,
        );
        assert_eq!(parsed.sender.as_deref(), Some("ann@x.test"));
        assert_eq!(parsed.sender_name.as_deref(), Some("Ann One"));
    }

    #[test]
    fn thread_mids_come_through_bracketless() {
        let parsed = parse_message(MESSAGE.as_bytes(), None);
        assert_eq!(
            parsed.threading.message_id.as_deref(),
            Some("root@example.test")
        );
        assert_eq!(
            parsed.threading.in_reply_to.as_deref(),
            Some("parent@example.test")
        );
        assert_eq!(
            parsed.threading.references,
            vec![
                "grand@example.test".to_string(),
                "parent@example.test".to_string()
            ]
        );
    }

    #[test]
    fn missing_fields_yield_nones_and_empty_to_names() {
        let parsed = parse_message(b"Subject: bare\n\nbody\n", None);
        assert_eq!(parsed.subject.as_deref(), Some("bare"));
        assert_eq!(parsed.sender, None);
        assert_eq!(parsed.sender_name, None);
        assert_eq!(parsed.recipients, None);
        assert_eq!(parsed.to_names, "{}");
        assert_eq!(parsed.date_sent, None);
        assert_eq!(parsed.threading.message_id, None);
    }

    #[test]
    fn garbage_bytes_yield_empty_row() {
        let parsed = parse_message(b"\x00\x01\xff garbage", None);
        assert_eq!(parsed, ParsedMessage::default());
    }

    /// The sniff capture rides the same raw bytes the parity parse
    /// consumes — independent of whether the MIME parse succeeds.
    #[test]
    fn sniff_capture_scans_raw_headers() {
        let parsed = parse_message(MESSAGE.as_bytes(), None);
        assert_eq!(parsed.sniff.from_local.as_deref(), Some("ann"));
        assert_eq!(
            parsed.sniff.content_type, None,
            "MESSAGE has no Content-Type"
        );

        let headers_only =
            b"From: MAILER-DAEMON@relay.example.test\nAuto-Submitted: auto-generated\n\n";
        let parsed = parse_message(headers_only, None);
        assert_eq!(parsed.sniff.from_local.as_deref(), Some("mailer-daemon"));
        assert_eq!(
            parsed.sniff.auto_submitted.as_deref(),
            Some("auto-generated")
        );
    }

    /// A message whose From: header is missing keeps the mbox
    /// delivery line's sender: bare, with no display name.
    #[test]
    fn envelope_sender_fills_missing_from_header() {
        let parsed = parse_message(b"Subject: bare\n\nbody\n", Some("daemon@example.com"));
        assert_eq!(parsed.sender.as_deref(), Some("daemon@example.com"));
        assert_eq!(parsed.sender_name, None);
    }

    /// The fallback fires only when the From: header yields no address — a parsed header sender wins.
    #[test]
    fn header_sender_wins_over_envelope_sender() {
        let parsed = parse_message(b"From: ann@x.test\n\nbody\n", Some("daemon@example.com"));
        assert_eq!(parsed.sender.as_deref(), Some("ann@x.test"));
    }

    /// A display name without an address keeps the header's name and stays sender-less.
    #[test]
    fn display_name_only_header_keeps_name_and_skips_envelope() {
        let parsed = parse_message(b"From: Foo Bar\n\nbody\n", Some("daemon@example.com"));
        assert_eq!(parsed.sender, None);
        assert_eq!(parsed.sender_name.as_deref(), Some("Foo Bar"));
    }

    /// The envelope token stands in only when it is itself an address: bare, or one bracket pair around one.
    #[test]
    fn envelope_sender_kept_only_when_it_is_an_address() {
        let parsed = parse_message(b"Subject: bare\n\nbody\n", Some("<bounce@host.example>"));
        assert_eq!(parsed.sender.as_deref(), Some("bounce@host.example"));

        let parsed = parse_message(b"Subject: bare\n\nbody\n", Some("MAILER-DAEMON"));
        assert_eq!(parsed.sender, None);

        let oversized = format!("{}@host.example", "a".repeat(290));
        let parsed = parse_message(b"Subject: bare\n\nbody\n", Some(oversized.as_str()));
        assert_eq!(parsed.sender, None);

        // Stray or doubled brackets and empty sides are not addresses.
        for token in [
            "<<a@b.example>>",
            "a@b.example>",
            "<a@b.example",
            "<@>",
            "@host.example",
            "local@",
        ] {
            let parsed = parse_message(b"Subject: bare\n\nbody\n", Some(token));
            assert_eq!(
                parsed.sender, None,
                "token {token:?} must not become a sender"
            );
        }

        let exact = format!("{}@host.example", "a".repeat(241));
        let parsed = parse_message(b"Subject: bare\n\nbody\n", Some(exact.as_str()));
        assert_eq!(parsed.sender.as_deref(), Some(exact.as_str()));

        let one_over = format!("{}@host.example", "a".repeat(242));
        let parsed = parse_message(b"Subject: bare\n\nbody\n", Some(one_over.as_str()));
        assert_eq!(parsed.sender, None);
    }

    /// C0/C1 control bytes never pass into a stored address — neither
    /// on the envelope line nor in a crafted Delivered-To header.
    #[test]
    fn an_address_with_control_bytes_is_rejected() {
        for token in [
            "a\u{1}@host.example",
            "a@host\u{7f}.example",
            "\u{00}a@host.example",
            "a@host.example\u{9b}",
            "a@host.example\n",
        ] {
            let parsed = parse_message(b"Subject: bare\n\nbody\n", Some(token));
            assert_eq!(
                parsed.sender, None,
                "token {token:?} must not become a sender"
            );
        }

        let parsed = parse_message(b"Delivered-To: owner\x01@example.test\n\nbody\n", None);
        assert_eq!(parsed.delivered_to, None);
    }

    /// A Feb 30 header and a missing-comma header both yield NULL rather than a wrong date.
    #[test]
    fn impossible_and_noncompliant_dates_are_rejected() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: Thu, 30 Feb 2025 14:04:05 +0000\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, None);

        let parsed = parse_message(
            b"From: a@x.test\nDate: Wed Sep 11 10:00:00 2025 +0200\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, None);
    }

    #[test]
    fn compliant_date_is_unchanged() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: Thu, 20 Feb 2025 14:04:05 +0000\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, Some(1_740_060_245));
    }

    /// Two-digit-year headers carry no 4-digit-year token: the guard
    /// keeps the parser's verdict instead of adding a new NULL.
    #[test]
    fn two_digit_year_date_keeps_parsed_value() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: 13 Feb 26 10:00:00 +0000\n\nbody\n",
            None,
        );
        assert!(parsed.date_sent.is_some());
    }

    /// A folded Date header still yields its tokens through the join.
    #[test]
    fn folded_date_header_keeps_continuation_tokens() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: Thu,\n 20 Feb 2025 14:04:05 +0000\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, Some(1_740_060_245));
    }

    /// CRLF headers: a lone CR is the blank line ending the header block, not a folded continuation.
    #[test]
    fn crlf_blank_line_ends_the_header_scan() {
        let raw =
            b"Date: Thu, 20 Feb 2025 14:04:05 +0000\r\n\r\nDate: Wed Sep 11 10:00:00 2025 +0200\r\n";
        assert_eq!(
            raw_date_header(raw).as_deref(),
            Some(" Thu, 20 Feb 2025 14:04:05 +0000")
        );

        let parsed = parse_message(
            b"From: a@x.test\r\nDate: 13 Feb 26 10:00:00 +0000\r\n\r\n 2025 words\r\n\r\nbody\r\n",
            None,
        );
        assert!(parsed.date_sent.is_some());
    }

    /// Single-digit days are compliant RFC 5322; the guard passes them through unchanged.
    #[test]
    fn single_digit_day_date_is_unchanged() {
        let parsed = parse_message(
            b"From: a@x.test\nDate: Thu, 5 Feb 2025 10:00:00 +0100\n\nbody\n",
            None,
        );
        assert_eq!(parsed.date_sent, Some(1_738_746_000));
    }
}
