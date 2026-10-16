//! Per-sender HTML dressing config (story #151 D1): the world declares
//! WHICH senders render HTML and as WHAT family, emission resolves the
//! per-mail shapes from it. The skeleton mints the field; hand-authored
//! worlds may set it; absent = the org's mail stays plain.

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HtmlFamily {
    Newsletter,
    Ops,
    Receipt,
    Otp,
    Phishing,
    Personal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HtmlMode {
    /// multipart/alternative over the authored plain text.
    Alternative,
    /// a single text/html part.
    Only,
}

/// The charset an HTML part declares. Absent serializes nothing and
/// means utf-8; windows-1252 is allowed only inside the html-only
/// subset (the lint enforces the pairing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, serde::Serialize)]
pub enum HtmlShapeCharset {
    #[default]
    #[serde(rename = "utf-8")]
    Utf8,
    #[serde(rename = "windows-1252")]
    Windows1252,
}

impl HtmlShapeCharset {
    pub fn is_utf8(&self) -> bool {
        *self == HtmlShapeCharset::Utf8
    }

    /// The MIME charset parameter label for a text/html part.
    pub fn mime_label(self) -> &'static str {
        match self {
            HtmlShapeCharset::Utf8 => "utf-8",
            HtmlShapeCharset::Windows1252 => "windows-1252",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct HtmlShape {
    pub family: HtmlFamily,
    pub mode: HtmlMode,
    #[serde(default, skip_serializing_if = "HtmlShapeCharset::is_utf8")]
    pub charset: HtmlShapeCharset,
}
