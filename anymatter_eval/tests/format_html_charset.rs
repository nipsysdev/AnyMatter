//! windows-1252 capability: the encoder, and the wire path — html
//! source with French accents encoded to single-byte windows-1252,
//! quoted-printable on the wire, decoded byte-exact by the same
//! mail-parser version the suite validates with.

use anymatter_eval::format::{
    encode_windows_1252, render_html, Address, HtmlCharset, HtmlFamily, Message, OrgParams, Part,
    TransferEncoding,
};
use mail_parser::MessageParser;

fn org() -> OrgParams {
    OrgParams {
        display_name: "Meridian Banque".to_string(),
        link_domain: "meridianbank.example".to_string(),
        brand_color: "#1a4f8b".to_string(),
    }
}

#[test]
fn latin1_range_maps_identity() {
    let bytes = encode_windows_1252("café Réçu à côté").expect("encodable");
    assert_eq!(
        bytes,
        "café Réçu à côté"
            .chars()
            .map(|ch| ch as u8)
            .collect::<Vec<u8>>()
    );
}

#[test]
fn high_range_maps_specials() {
    let bytes = encode_windows_1252("€ — ‘’ “” …").expect("encodable");
    assert_eq!(
        bytes,
        vec![0x80, 0x20, 0x97, 0x20, 0x91, 0x92, 0x20, 0x93, 0x94, 0x20, 0x85]
    );
}

#[test]
fn unrepresentable_characters_reject() {
    assert!(encode_windows_1252("中文").is_none());
    assert!(
        encode_windows_1252("\u{81}").is_none(),
        "undefined cp1252 slot"
    );
    assert!(
        encode_windows_1252("ok\u{2030}").is_some(),
        "per-mille is in the charset"
    );
}

#[test]
fn windows1252_mail_round_trips_through_mail_parser() {
    let source = render_html(
        HtmlFamily::Receipt,
        "Votre reçu — mai",
        "Reçu de paiement\nMontant: 42,50 EUR\nRéférence: VIR-2026-000431",
        &org(),
        HtmlCharset::Windows1252,
    );
    let bytes = encode_windows_1252(&source).expect("family dressing is cp1252-encodable");

    let mut message = Message::new();
    message.from(&Address::new(
        "Meridian Banque",
        "no-reply@meridianbank.example",
    ));
    message.to(&[Address::bare("claire@northlight.studio")]);
    message.subject("Votre reçu — mai");
    message.message_id("<r1@meridianbank.example>");
    message.body_part(Part::Html {
        body: bytes.clone(),
        charset: "windows-1252".to_string(),
        encoding: TransferEncoding::QuotedPrintable,
    });
    let wire = message.render();

    let text = String::from_utf8_lossy(&wire);
    assert!(
        text.contains("Content-Type: text/html; charset=windows-1252"),
        "{text}"
    );
    assert!(text.contains("Content-Transfer-Encoding: quoted-printable"));
    assert!(text.contains("=E9"), "é rides the wire as =E9: {text}");

    let parsed = MessageParser::default().parse(&wire).expect("parses");
    assert_eq!(
        parsed.body_html(0).as_deref(),
        Some(source.as_str()),
        "cp1252 decode recovers the authored source byte-exact"
    );
}
