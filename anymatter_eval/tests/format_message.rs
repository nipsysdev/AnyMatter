use anymatter_eval::format::{
    self, base64_wrap, choose_transfer, encode_words, fold_header, is_seven_bit_safe, Address,
    Message, TransferEncoding,
};
use anymatter_eval::parse_world;
use chrono::{DateTime, Datelike, FixedOffset, TimeZone, Utc};
use mail_parser::MessageParser;
use std::collections::BTreeMap;

fn first_addr<'a>(value: &'a mail_parser::Address<'a>) -> Option<&'a mail_parser::Addr<'a>> {
    match value {
        mail_parser::Address::List(list) => list.first(),
        mail_parser::Address::Group(groups) => {
            groups.first().and_then(|group| group.addresses.first())
        }
    }
}

fn parse_rendered(bytes: &[u8]) -> mail_parser::Message<'_> {
    MessageParser::default()
        .parse(bytes)
        .expect("builder output parses")
}

fn header_lines(bytes: &[u8], name: &str) -> Vec<String> {
    let text = std::str::from_utf8(bytes).expect("builder output is utf-8");
    let mut lines = Vec::new();
    let mut in_header = false;
    for line in text.split('\n') {
        if line.is_empty() {
            break;
        }
        if line.starts_with(&format!("{name}:")) {
            in_header = true;
            lines.push(line.to_string());
        } else if in_header && line.starts_with(' ') {
            lines.push(line.to_string());
        } else {
            in_header = false;
        }
    }
    lines
}

fn unfold(lines: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index == 0 {
            parts.push(line.split_once(": ").unwrap_or(("", line)).1.to_string());
        } else {
            parts.push(line.trim_start().to_string());
        }
    }
    parts.join(" ")
}

#[test]
fn ascii_subject_stays_literal() {
    let mut message = Message::new();
    message.subject("Wire follow-up for the rebrand");
    let bytes = message.render();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.contains("Subject: Wire follow-up for the rebrand"));
    assert!(!text.contains("=?UTF-8?"));
}

#[test]
fn non_ascii_subject_becomes_bounded_encoded_words_decoding_exactly() {
    let subject = "Réunion de l'équipe — décembre ☃ café au lait très accentué répété encore et encore encore";
    let mut message = Message::new();
    message.subject(subject);
    let bytes = message.render();
    let lines = header_lines(&bytes, "Subject");
    assert!(!lines.is_empty(), "subject header emitted");
    let value = unfold(&lines);
    for word in value.split(' ') {
        assert!(
            word.starts_with("=?UTF-8?B?") || word.starts_with("=?UTF-8?Q?"),
            "word {word:?} is an encoded-word"
        );
        assert!(word.ends_with("?="), "word {word:?} terminated");
        assert!(word.len() <= 75, "encoded-word {word:?} exceeds 75 chars");
    }
    assert_eq!(parse_rendered(&bytes).subject(), Some(subject));
}

#[test]
fn encoded_word_choice_is_deterministic_and_uses_both_encodings() {
    let strings: Vec<String> = (0..80)
        .map(|i| format!("accent é {i} ünïcode çafé ßnow"))
        .collect();
    let mut saw_b = false;
    let mut saw_q = false;
    for text in &strings {
        let first = encode_words(text);
        assert_eq!(first, encode_words(text), "stable per string");
        if first.starts_with("=?UTF-8?B?") {
            saw_b = true;
        }
        if first.starts_with("=?UTF-8?Q?") {
            saw_q = true;
        }
    }
    assert!(saw_b, "B appears across the string population");
    assert!(saw_q, "Q appears across the string population");
}

#[test]
fn encoded_words_never_split_a_character() {
    let subject = "é".repeat(60);
    let mut message = Message::new();
    message.subject(&subject);
    let bytes = message.render();
    assert_eq!(parse_rendered(&bytes).subject(), Some(subject.as_str()));
}

#[test]
fn folding_respects_limits_and_unfolds_to_the_value() {
    let addresses: Vec<Address> = (0..12)
        .map(|i| {
            Address::new(
                format!("Person Number {i:02}"),
                format!("person{i:02}@northlight.studio"),
            )
        })
        .collect();
    let mut message = Message::new();
    message.to(&addresses);
    let bytes = message.render();
    for line in header_lines(&bytes, "To") {
        assert!(line.len() <= 998, "line over the hard cap: {line:?}");
    }
    let unfolded = unfold(&header_lines(&bytes, "To"));
    for i in 0..12 {
        assert!(unfolded.contains(&format!("person{i:02}@northlight.studio")));
        assert!(unfolded.contains(&format!("Person Number {i:02}")));
    }
    assert!(
        unfolded.contains(", "),
        "comma separators survive unfolding"
    );
    let parsed = parse_rendered(&bytes);
    assert_eq!(
        first_addr(parsed.to().unwrap()).and_then(|a| a.address.as_deref()),
        Some("person00@northlight.studio")
    );
}

#[test]
fn single_long_token_never_breaks_the_hard_cap() {
    let token = "x".repeat(1200);
    let folded = fold_header("X-Long", &token);
    for line in folded.split('\n') {
        assert!(
            line.len() <= 998,
            "hard cap holds even for pathological tokens"
        );
    }
    let joined: String = folded.chars().filter(|c| !c.is_whitespace()).collect();
    let expected: String = format!("X-Long:{token}")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert_eq!(joined, expected);
    assert!(
        folded.split('\n').count() >= 3,
        "the oversized token was chopped"
    );
}

#[test]
fn display_name_forms_bare_quoted_and_encoded() {
    let mut message = Message::new();
    message.from(&Address::new("Sarah Chen", "sarah@northlight.studio"));
    message.to(&[Address::new("Chen, Sarah", "s.chen@northlight.studio")]);
    message.cc(&[Address::new(
        "Guillaume St-Ongé",
        "guillaume@halcyon.example",
    )]);
    let bytes = message.render();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(
        text.contains("From: Sarah Chen <sarah@northlight.studio>"),
        "atom phrase stays bare: {text}"
    );
    assert!(
        text.contains("\"Chen, Sarah\" <s.chen@northlight.studio>"),
        "specials get quoted: {text}"
    );
    assert!(
        text.contains("=?UTF-8?"),
        "non-ascii display name encoded: {text}"
    );
    let parsed = parse_rendered(&bytes);
    let from = first_addr(parsed.from().expect("from parses")).expect("addr");
    assert_eq!(from.name.as_deref(), Some("Sarah Chen"));
    assert_eq!(from.address.as_deref(), Some("sarah@northlight.studio"));
    let to = first_addr(parsed.to().expect("to parses")).expect("addr");
    assert_eq!(to.name.as_deref(), Some("Chen, Sarah"));
    let cc = first_addr(parsed.cc().expect("cc parses")).expect("addr");
    assert_eq!(
        cc.name.as_deref(),
        Some("Guillaume St-Ongé"),
        "2047 display name decodes exactly"
    );
}

#[test]
fn quoted_printable_wraps_at_76_and_roundtrips() {
    let body = format!(
        "un mot très accentué puis un mot gigantesque {}\net une ligne courte",
        "a".repeat(200)
    );
    let encoded = format::quoted_printable(&body);
    for line in encoded.split('\n') {
        assert!(line.len() <= 76, "QP line over 76: {line:?}");
    }
    let mut message = Message::new();
    message.mime_text(TransferEncoding::QuotedPrintable);
    message.text_body(&body, TransferEncoding::QuotedPrintable);
    let bytes = message.render();
    assert_eq!(
        parse_rendered(&bytes).body_text(0).as_deref(),
        Some(body.as_str())
    );
}

#[test]
fn quoted_printable_protects_trailing_whitespace() {
    let body = "trailing space \nand a tab\t\nend";
    let encoded = format::quoted_printable(body);
    assert!(
        encoded.contains("trailing space=20\n"),
        "space before a hard break: {encoded:?}"
    );
    assert!(
        encoded.contains("tab=09\n"),
        "tab before a hard break: {encoded:?}"
    );
    let mut message = Message::new();
    message.mime_text(TransferEncoding::QuotedPrintable);
    message.text_body(body, TransferEncoding::QuotedPrintable);
    assert_eq!(
        parse_rendered(&message.render()).body_text(0).as_deref(),
        Some(body)
    );
}

#[test]
fn base64_wraps_at_76_and_roundtrips() {
    let body = "Wrap me in base64, s'il vous plaît — dépêche-toi !".repeat(5);
    let encoded = base64_wrap(body.as_bytes());
    for line in encoded.split('\n') {
        assert!(line.len() <= 76);
    }
    let mut message = Message::new();
    message.mime_text(TransferEncoding::Base64);
    message.text_body(&body, TransferEncoding::Base64);
    let bytes = message.render();
    assert_eq!(
        parse_rendered(&bytes).body_text(0).as_deref(),
        Some(body.as_str())
    );
}

#[test]
fn transfer_choice_is_deterministic_and_gates_7bit() {
    let ascii = "plain ascii body";
    let french = "corps avec des accents éàç";
    assert_eq!(
        choose_transfer("scenario", "E001", ascii),
        choose_transfer("scenario", "E001", ascii)
    );
    let mut ascii_encodings = std::collections::BTreeSet::new();
    for i in 0..60 {
        let id = format!("E{i:03}");
        assert_ne!(
            choose_transfer("scenario", &id, french),
            TransferEncoding::SevenBit
        );
        ascii_encodings.insert(choose_transfer("scenario", &id, ascii));
    }
    assert_eq!(
        ascii_encodings.len(),
        3,
        "all three encodings appear for ascii bodies"
    );
}

#[test]
fn seven_bit_safety_rules() {
    assert!(is_seven_bit_safe("plain text\nmultiple lines\n"));
    assert!(!is_seven_bit_safe("accentué"));
    assert!(!is_seven_bit_safe("carriage\rreturn"));
    assert!(is_seven_bit_safe(&format!("{}\n", "a".repeat(988))));
    assert!(!is_seven_bit_safe(&format!("{}\n", "a".repeat(995))));
}

#[test]
fn seven_bit_choice_rejects_unsafe_body() {
    let result = std::panic::catch_unwind(|| {
        Message::new().text_body("not ascii é", TransferEncoding::SevenBit);
    });
    assert!(result.is_err(), "7bit with a non-ascii body must fail fast");
}

#[test]
fn date_header_renders_exact_known_strings() {
    // 1970-01-01 was a Thursday; the instant and offsets are absolute.
    let epoch = Utc.timestamp_opt(0, 0).unwrap();
    let zones = [
        (3600, "Thu, 01 Jan 1970 01:00:00 +0100"),
        (7200, "Thu, 01 Jan 1970 02:00:00 +0200"),
        (-18000, "Wed, 31 Dec 1969 19:00:00 -0500"),
        (-28800, "Wed, 31 Dec 1969 16:00:00 -0800"),
        (19800, "Thu, 01 Jan 1970 05:30:00 +0530"),
    ];
    for (seconds, expected) in zones {
        let domain = domain_mapping_to(seconds);
        assert_eq!(format::rfc5322_date(epoch, &domain), expected);
    }
}

#[test]
fn domain_zone_is_stable_and_spans_the_table() {
    let mut seen = std::collections::BTreeSet::new();
    for i in 0..300 {
        let domain = format!("domain{i}.example");
        let offset = format::domain_offset(&domain);
        assert_eq!(
            offset,
            format::domain_offset(&domain),
            "same domain, same zone"
        );
        seen.insert(offset.local_minus_utc());
    }
    assert_eq!(
        seen.len(),
        5,
        "the weighted table covers all five zones: {seen:?}"
    );
}

fn domain_mapping_to(seconds: i32) -> String {
    (0..2000)
        .map(|i| format!("probe{i}.example"))
        .find(|domain| format::domain_offset(domain).local_minus_utc() == seconds)
        .unwrap_or_else(|| panic!("no probe domain maps to offset {seconds}"))
}

#[test]
fn weekday_is_correct_across_a_date_sweep() {
    let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let domain = domain_mapping_to(3600);
    let zone = FixedOffset::east_opt(3600).unwrap();
    let start = Utc.with_ymd_and_hms(2025, 1, 1, 6, 0, 0).unwrap();
    for day in 0..400 {
        let instant = start + chrono::Duration::days(day);
        let rendered = format::rfc5322_date(instant, &domain);
        let weekday = rendered.split(',').next().unwrap();
        let local = instant.with_timezone(&zone);
        assert_eq!(
            weekday,
            names[local.weekday().num_days_from_monday() as usize]
        );
    }
}

#[test]
fn date_header_roundtrips_the_instant_through_mail_parser() {
    let mut message = Message::new();
    let instant = DateTime::parse_from_rfc3339("2025-03-03T09:14:00Z")
        .unwrap()
        .with_timezone(&Utc);
    message.date(instant, "northlight.studio");
    let bytes = message.render();
    let parsed = parse_rendered(&bytes);
    assert_eq!(parsed.date().unwrap().to_timestamp(), instant.timestamp());
}

#[test]
fn strip_reply_prefix_peels_every_level() {
    assert_eq!(format::strip_reply_prefix("Re: Re: re: RE: wire"), "wire");
    assert_eq!(
        format::strip_reply_prefix(" plain subject"),
        "plain subject"
    );
    assert_eq!(
        format::strip_reply_prefix("report: not a reply"),
        "report: not a reply"
    );
    assert_eq!(format::strip_reply_prefix("Reply: no"), "Reply: no");
    assert_eq!(format::strip_reply_prefix(""), "");
}

#[test]
fn raw_header_injection_keeps_order_and_survives_parsing() {
    let mut message = Message::new();
    message
        .from(&Address::new("Sarah Chen", "sarah@northlight.studio"))
        .subject("list post")
        .mime_text(TransferEncoding::SevenBit);
    message.raw_header("List-Id", "<studio-team.lists.example>");
    message.raw_header("Auto-Submitted", "auto-replied");
    message.text_body("body", TransferEncoding::SevenBit);
    let bytes = message.render();
    let text = std::str::from_utf8(&bytes).unwrap();
    let list_id = text.find("List-Id:").expect("injected header present");
    let auto = text
        .find("Auto-Submitted:")
        .expect("injected header present");
    let cte = text
        .find("Content-Transfer-Encoding:")
        .expect("mime header present");
    assert!(
        cte < list_id && list_id < auto,
        "raw headers land after the MIME block, in push order"
    );
    let parsed = parse_rendered(&bytes);
    // header_raw returns the raw span including fold WSP — trim it.
    assert_eq!(
        parsed.header_raw("Auto-Submitted").map(str::trim),
        Some("auto-replied")
    );
    assert_eq!(
        parsed.header_raw("List-Id").map(str::trim),
        Some("<studio-team.lists.example>")
    );
}

#[test]
fn emitted_header_order_is_stable() {
    let mut message = Message::new();
    message
        .from(&Address::new("A B", "a@b.example"))
        .subject("s")
        .message_id("<x.y@b.example>")
        .mime_text(TransferEncoding::SevenBit);
    message.text_body("b", TransferEncoding::SevenBit);
    let rendered = message.render();
    let text = std::str::from_utf8(&rendered).unwrap();
    let header_block: Vec<&str> = text
        .split("\n\n")
        .next()
        .unwrap()
        .split('\n')
        .map(|l| l.split(':').next().unwrap())
        .collect();
    assert_eq!(
        header_block,
        [
            "From",
            "Subject",
            "Message-ID",
            "MIME-Version",
            "Content-Type",
            "Content-Transfer-Encoding"
        ]
    );
}

#[test]
fn reply_and_fork_subjects_follow_the_plan() {
    let world = parse_world(include_str!("fixtures/minimal.yaml")).expect("minimal fixture parses");
    let mut bodies = BTreeMap::new();
    let subjects = [
        ("E001", "Wire follow-up"),
        ("E002", "Re: Re: Wire follow-up"),
        ("E003", "Palette variants"),
        ("E004", "Re: Palette variants"),
        ("E005", "Something else entirely"),
        ("E006", "Staging preview"),
        ("E007", "Re: Staging preview"),
        ("E008", "ignored by the pin"),
        ("E009", "also ignored"),
        ("E010", "Sujet français accentué"),
    ];
    for (id, subject) in subjects {
        bodies.insert(
            id.to_string(),
            anymatter_eval::format::FrozenBody {
                subject: subject.to_string(),
                body: format!("body of {id}"),
                signature: None,
            },
        );
    }
    let plan = format::subject_plan(&world, &bodies);
    assert_eq!(plan["E001"], "Wire follow-up", "root verbatim");
    assert_eq!(
        plan["E002"], "Re: Wire follow-up",
        "stacked prefixes collapse to one"
    );
    assert_eq!(
        plan["E004"], "Palette variants",
        "fork keeps the parent line"
    );
    assert_eq!(
        plan["E005"], "Palette variants",
        "fork discards its own envelope subject"
    );
    assert_eq!(
        plan["E007"], "Re: Staging preview",
        "broken-thread reply still prefixes once"
    );
    assert_eq!(plan["E008"], "RE: Meeting", "collision pin is verbatim");
    assert_eq!(
        plan["E009"], "RE: Meeting",
        "both collision sides pin identically"
    );
    assert_eq!(
        plan["E010"], "Sujet français accentué",
        "singleton verbatim"
    );
}
