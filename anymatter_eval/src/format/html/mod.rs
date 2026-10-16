//! The deterministic HTML dressing step: authored plain-text bodies
//! plus per-org dressing parameters -> family-shaped HTML source, the
//! string `BodyShape::HtmlAlternative`/`HtmlOnly` carry onto the
//! wire. Same inputs always produce identical bytes: no wall-clock,
//! no HashMap iteration, and every campaign id is a stable hash over
//! the subject and org domain. Authored text is preserved verbatim
//! (HTML-escaped) in text nodes; template dressing adds structural
//! text around it the way real senders' templates do.

mod charset;
mod escape;
mod newsletter;
mod ops;
mod otp;
mod personal;
mod phishing;
mod receipt;

pub use charset::encode_windows_1252;

/// The sender family a mail renders as. Each family mirrors a
/// real-mail structure class: LinkedIn/ameli-style digests, Wise/bred
/// minimal ops mail, receipts, OTP code mail, phishing action mail,
/// and Gmail-web personal wrappers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlFamily {
    Newsletter,
    Ops,
    Receipt,
    Otp,
    Phishing,
    Personal,
}

/// The charset an HTML part declares: the MIME charset param and the
/// template's meta line derive from the same value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlCharset {
    Utf8,
    Windows1252,
}

impl HtmlCharset {
    pub fn label(self) -> &'static str {
        match self {
            HtmlCharset::Utf8 => "UTF-8",
            HtmlCharset::Windows1252 => "windows-1252",
        }
    }
}

/// Fixed per-org dressing parameters supplied by the caller; nothing
/// here is derived at render time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgParams {
    pub display_name: String,
    pub link_domain: String,
    pub brand_color: String,
}

/// Render one mail as its family's HTML. The subject feeds the hidden
/// preheader fallback and the campaign ids; the authored body maps
/// onto the family's content blocks; every authored line survives
/// into the output.
pub fn render(
    family: HtmlFamily,
    subject: &str,
    body: &str,
    org: &OrgParams,
    charset: HtmlCharset,
) -> String {
    match family {
        HtmlFamily::Newsletter => newsletter::render(subject, body, org, charset.label()),
        HtmlFamily::Ops => ops::render(subject, body, org, charset.label()),
        HtmlFamily::Receipt => receipt::render(subject, body, org, charset.label()),
        HtmlFamily::Otp => otp::render(subject, body, charset.label()),
        HtmlFamily::Phishing => phishing::render(subject, body, org, charset.label()),
        HtmlFamily::Personal => personal::render(body),
    }
}

/// The authored body's content lines: whitespace-only lines separate
/// blocks and carry no tokens, so they never become markup.
pub(crate) fn authored_blocks(body: &str) -> Vec<&str> {
    body.lines()
        .filter(|line| !line.trim().is_empty())
        .collect()
}

/// The body's first sentence (up to sentence punctuation followed by
/// whitespace or the end), the hidden-preheader text.
pub(crate) fn first_sentence(text: &str) -> &str {
    let trimmed = text.trim_start();
    let bytes = trimmed.as_bytes();
    for (idx, &byte) in bytes.iter().enumerate() {
        if matches!(byte, b'.' | b'!' | b'?')
            && (idx + 1 == bytes.len() || bytes[idx + 1] == b' ' || bytes[idx + 1] == b'\n')
        {
            return &trimmed[..=idx];
        }
    }
    trimmed
}

/// The hidden preheader: the body's first sentence, the subject when
/// the body is blank.
pub(crate) fn preheader(subject: &str, body: &str) -> String {
    let sentence = first_sentence(body).trim_end();
    if sentence.is_empty() {
        subject.trim().to_string()
    } else {
        sentence.to_string()
    }
}

/// Deterministic per-campaign path token over the subject and org
/// domain: pixel, view-online, and action urls differ per mail but
/// stay byte-stable across renders.
pub(crate) fn campaign_token(salt: &str, subject: &str, domain: &str) -> String {
    format!(
        "{:016x}",
        crate::generate::stable_hash(&["html-dressing", salt, subject, domain])
    )
}
