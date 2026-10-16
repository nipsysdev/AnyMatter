//! windows-1252 encoding for text/html parts: French-accent HTML
//! renders to single bytes, quoted-printable carries them on the
//! wire, and mail-parser's built-in cp1252 decoder recovers the
//! source byte-exact. Bytes 0x81/0x8D/0x8F/0x90/0x9D are undefined in
//! the charset (decoders yield U+FFFD), so their codepoints are not
//! encodable.

/// Encode `text` as windows-1252 bytes, or None when it holds a
/// character outside the charset — the caller falls back to utf-8.
pub fn encode_windows_1252(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        out.push(match ch {
            '\u{20ac}' => 0x80,
            '\u{201a}' => 0x82,
            '\u{0192}' => 0x83,
            '\u{201e}' => 0x84,
            '\u{2026}' => 0x85,
            '\u{2020}' => 0x86,
            '\u{2021}' => 0x87,
            '\u{02c6}' => 0x88,
            '\u{2030}' => 0x89,
            '\u{0160}' => 0x8a,
            '\u{2039}' => 0x8b,
            '\u{0152}' => 0x8c,
            '\u{017d}' => 0x8e,
            '\u{2018}' => 0x91,
            '\u{2019}' => 0x92,
            '\u{201c}' => 0x93,
            '\u{201d}' => 0x94,
            '\u{2022}' => 0x95,
            '\u{2013}' => 0x96,
            '\u{2014}' => 0x97,
            '\u{02dc}' => 0x98,
            '\u{2122}' => 0x99,
            '\u{0161}' => 0x9a,
            '\u{203a}' => 0x9b,
            '\u{0153}' => 0x9c,
            '\u{017e}' => 0x9e,
            '\u{0178}' => 0x9f,
            other if other_u8(other).is_some() => other_u8(other).unwrap(),
            _ => return None,
        });
    }
    Some(out)
}

fn other_u8(ch: char) -> Option<u8> {
    let code = ch as u32;
    if matches!(code, 0x81 | 0x8d | 0x8f | 0x90 | 0x9d) {
        return None;
    }
    u8::try_from(code).ok()
}
