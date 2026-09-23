//! RFC 5322 message bytes → the import row fields, matching the
//! parity shapes the Apple mirror writes (sync.rs): bare sender
//! address, space-joined To+Cc recipients in header order, to_names
//! JSON keyed by To-address in insertion order, unix-seconds dates
//! from the Date header, plus the mids in-app threading consumes.
//! Unparseable bytes yield an empty row — the message still imports,
//! with NULL columns and a body the cleaning layer will reject.

use mail_parser::{Address, MessageParser};
use serde_json::{Map, Value};

use super::threading::ThreadMessage;
use crate::store::filing::automated::SniffHeaders;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedMessage {
    pub subject: Option<String>,
    pub sender: Option<String>,
    pub sender_name: Option<String>,
    pub recipients: Option<String>,
    pub to_names: String,
    pub date_sent: Option<i64>,
    pub threading: ThreadMessage,
    pub sniff: SniffHeaders,
}

impl Default for ParsedMessage {
    fn default() -> Self {
        Self {
            subject: None,
            sender: None,
            sender_name: None,
            recipients: None,
            to_names: "{}".to_string(),
            date_sent: None,
            threading: ThreadMessage::default(),
            sniff: SniffHeaders::default(),
        }
    }
}

pub(crate) fn parse_message(raw: &[u8]) -> ParsedMessage {
    // The header scan runs even when the MIME parse fails: headers are
    // a separate concern from body parseability.
    let sniff = SniffHeaders::from_raw_message(raw);
    let Some(message) = MessageParser::default().parse(raw) else {
        return ParsedMessage {
            sniff,
            ..ParsedMessage::default()
        };
    };
    let from = addresses(message.from())
        .into_iter()
        .find(|addr| addr.address.is_some());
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
    ParsedMessage {
        subject: message.subject().map(str::to_string),
        sender: from.and_then(|addr| addr.address.as_deref().map(str::to_string)),
        sender_name: from.and_then(|addr| addr.name.as_deref().map(str::to_string)),
        recipients,
        to_names: to_names_json(&to),
        date_sent: message.date().map(|date| date.to_timestamp()),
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
    }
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

/// JSON object mapping To-address → display name or null, insertion
/// order preserved (serde_json preserve_order) — the shape the Apple
/// mirror's `json_group_object` subquery writes.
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
        let parsed = parse_message(MESSAGE.as_bytes());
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
        let parsed =
            parse_message(b"From: a@x.test\nDate: Thu, 20 Feb 2025 15:04:05 +0100\n\nbody\n");
        assert_eq!(parsed.date_sent, Some(1_740_060_245));
    }

    #[test]
    fn date_half_hour_offset_converts() {
        let parsed =
            parse_message(b"From: a@x.test\nDate: Thu, 20 Feb 2025 14:34:45 +0530\n\nbody\n");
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
        );
        assert_eq!(parsed.sender.as_deref(), Some("marc@x.test"));
        assert_eq!(parsed.sender_name.as_deref(), Some("Tremblay, Marc"));
        assert_eq!(parsed.to_names, r#"{"jane@y.test":"Smith, Jane"}"#);
    }

    #[test]
    fn multi_address_from_takes_first() {
        let parsed = parse_message(b"From: Ann One <ann@x.test>, Ben Two <ben@x.test>\n\nbody\n");
        assert_eq!(parsed.sender.as_deref(), Some("ann@x.test"));
        assert_eq!(parsed.sender_name.as_deref(), Some("Ann One"));
    }

    #[test]
    fn thread_mids_come_through_bracketless() {
        let parsed = parse_message(MESSAGE.as_bytes());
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
        let parsed = parse_message(b"Subject: bare\n\nbody\n");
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
        let parsed = parse_message(b"\x00\x01\xff garbage");
        assert_eq!(parsed, ParsedMessage::default());
    }

    /// The sniff capture rides the same raw bytes the parity parse
    /// consumes — independent of whether the MIME parse succeeds.
    #[test]
    fn sniff_capture_scans_raw_headers() {
        let parsed = parse_message(MESSAGE.as_bytes());
        assert_eq!(parsed.sniff.from_local.as_deref(), Some("ann"));
        assert_eq!(
            parsed.sniff.content_type, None,
            "MESSAGE has no Content-Type"
        );

        let headers_only =
            b"From: MAILER-DAEMON@relay.example.test\nAuto-Submitted: auto-generated\n\n";
        let parsed = parse_message(headers_only);
        assert_eq!(parsed.sniff.from_local.as_deref(), Some("mailer-daemon"));
        assert_eq!(
            parsed.sniff.auto_submitted.as_deref(),
            Some("auto-generated")
        );
    }
}
