use anymatter_eval::format::{
    escape_from_lines, from_line, read_mboxrd, unescape_from_line, write_mboxrd, MboxEntry,
};
use chrono::{TimeZone, Utc};

fn entry<'a>(sender: &'a str, message: &'a [u8]) -> MboxEntry<'a> {
    MboxEntry {
        envelope_sender: sender,
        date: Utc.with_ymd_and_hms(2026, 1, 9, 13, 7, 2).unwrap(),
        message,
    }
}

#[test]
fn from_line_is_ctime_style_utc() {
    // 1970-01-01 was a Thursday; single-digit days are space-padded.
    let epoch = Utc.timestamp_opt(0, 0).unwrap();
    assert_eq!(
        from_line("alice@example.com", epoch),
        "From alice@example.com Thu Jan  1 00:00:00 1970"
    );
    let ninth = Utc.with_ymd_and_hms(2026, 1, 9, 13, 7, 2).unwrap();
    assert_eq!(
        from_line("bob@northlight.studio", ninth),
        "From bob@northlight.studio Fri Jan  9 13:07:02 2026"
    );
}

#[test]
fn from_the_desk_line_survives_the_round_trip() {
    let message = b"Subject: hello\n\nFrom the desk of Marc,\nregards.\n";
    let mbox = write_mboxrd(&[entry("sarah@northlight.studio", message)]);
    let text = std::str::from_utf8(&mbox).unwrap();
    assert!(
        text.contains("\n>From the desk of Marc,"),
        "writer escapes the body From line: {text:?}"
    );
    let read = read_mboxrd(&mbox).expect("parses");
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].bytes, message.as_slice());
}

#[test]
fn quote_chains_reverse_one_level_per_reader_pass() {
    assert_eq!(unescape_from_line(b">From x\n"), b"From x\n");
    assert_eq!(unescape_from_line(b">>From x\n"), b">From x\n");
    assert_eq!(unescape_from_line(b">>>From x\n"), b">>From x\n");
    assert_eq!(
        unescape_from_line(b">Fromx\n"),
        b">Fromx\n",
        "no space, no unescape"
    );
    assert_eq!(unescape_from_line(b"plain\n"), b"plain\n");

    let original = b"From zero\n>From one\n>>From two\n";
    let escaped = escape_from_lines(original);
    assert_eq!(escaped, b">From zero\n>>From one\n>>>From two\n");
    // One writer pass after one read pass is a fixed point.
    let roundtrip = read_mboxrd(&write_mboxrd(&[entry("a@b.example", original)])).unwrap();
    assert_eq!(roundtrip[0].bytes, original.as_slice());
    let once = write_mboxrd(&[entry("a@b.example", original)]);
    let twice = write_mboxrd(&[entry("a@b.example", &read_mboxrd(&once).unwrap()[0].bytes)]);
    assert_eq!(once, twice, "writer output is stable after one escape");
}

#[test]
fn message_without_trailing_newline_gets_one() {
    let mbox = write_mboxrd(&[entry("a@b.example", b"Subject: x\n\nno newline")]);
    assert!(
        mbox.ends_with(b"newline\n"),
        "writer terminates the message"
    );
    let read = read_mboxrd(&mbox).unwrap();
    assert_eq!(read[0].bytes, b"Subject: x\n\nno newline\n");
}

#[test]
fn headers_only_message_round_trips() {
    let message = b"Subject: only headers\n\n";
    let mbox = write_mboxrd(&[entry("a@b.example", message)]);
    let read = read_mboxrd(&mbox).unwrap();
    assert_eq!(read.len(), 1);
    // The header/body separator blank line is indistinguishable from
    // the mbox separator; both layers pin exactly one trailing LF.
    assert_eq!(read[0].bytes, b"Subject: only headers\n");
    let parsed = mail_parser::MessageParser::default().parse(&read[0].bytes);
    assert_eq!(
        parsed.as_ref().and_then(|m| m.subject()),
        Some("only headers")
    );
}

#[test]
fn fake_from_line_without_date_stays_body_text() {
    let mbox = b"From alice@example.com Thu Jan  1 00:00:00 1970\nSubject: hi\n\nFrom the desk of Marc\nFrom coffee we moved to tea\n";
    let read = read_mboxrd(mbox).expect("parses");
    assert_eq!(read.len(), 1, "non-date From lines are not delimiters");
    assert!(read[0].bytes.starts_with(b"Subject: hi\n\n"));
    assert!(read[0].bytes.ends_with(b"From coffee we moved to tea\n"));
}

#[test]
fn dateish_from_line_in_body_is_a_delimiter() {
    // Pinned behavior: a body From line that happens to carry a full
    // ctime tail splits the mbox. The writer's escaping makes this
    // unreachable for generated corpora.
    let mbox = b"From alice@example.com Thu Jan  1 00:00:00 1970\nSubject: hi\n\nFrom bob Thu Jan  1 00:00:00 1970\n";
    let read = read_mboxrd(mbox).expect("parses");
    assert_eq!(read.len(), 2);
    assert_eq!(read[1].envelope_sender, "bob");
}

#[test]
fn exactly_one_blank_line_between_messages() {
    let first = b"Subject: one\n\nbody one\n";
    let second = b"Subject: two\n\nbody two\n";
    let mbox = write_mboxrd(&[entry("a@b.example", first), entry("b@b.example", second)]);
    let text = std::str::from_utf8(&mbox).unwrap();
    assert_eq!(
        text.matches("\n\nFrom ").count(),
        1,
        "one blank separator line, not zero, not two"
    );
    assert!(!text.contains("Content-Length"), "no Content-Length ever");
    let read = read_mboxrd(&mbox).unwrap();
    assert_eq!(read[0].bytes, first.as_slice());
    assert_eq!(read[1].bytes, second.as_slice());
    assert_eq!(read[1].envelope_sender, "b@b.example");
}

#[test]
fn empty_and_degenerate_inputs() {
    assert!(read_mboxrd(b"").unwrap().is_empty());
    let mbox = write_mboxrd(&[]);
    assert!(mbox.is_empty());
    assert!(read_mboxrd(b"stray content\n").is_err());
    // Leading blank lines before the first delimiter are tolerated.
    let read =
        read_mboxrd(b"\n\nFrom a@b.example Thu Jan  1 00:00:00 1970\nSubject: x\n\nb\n").unwrap();
    assert_eq!(read.len(), 1);
}

#[test]
fn trailing_blank_lines_collapse_to_one_final_newline() {
    // The mbox layer cannot preserve body-final blank lines; both
    // writer and reader agree on a single trailing LF.
    let message = b"Subject: x\n\npara\n\n\n";
    let mbox = write_mboxrd(&[entry("a@b.example", message)]);
    let read = read_mboxrd(&mbox).unwrap();
    assert_eq!(read[0].bytes, b"Subject: x\n\npara\n");
}
