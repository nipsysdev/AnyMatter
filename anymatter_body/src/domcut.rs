//! Structural quote removal for HTML mail: locate the first
//! client-specific quote marker in the DOM, map it to the body child
//! it lives under, and keep only the siblings before that child —
//! the sender's reply, under the usual suffix-quote assumption.
//!
//! A conservatism guard refuses cuts that would leave too little
//! text behind. The no-cut path returns the input verbatim; only an
//! actual cut re-serializes. Message-derived HTML never reaches logs
//! from this module — it logs nothing.

use std::sync::LazyLock;

use scraper::{ElementRef, Html, Node, Selector};

static BODY: LazyLock<Selector> = LazyLock::new(|| Selector::parse("body").unwrap());
static ANY_ELEMENT: LazyLock<Selector> = LazyLock::new(|| Selector::parse("*").unwrap());
static GMAIL_NESTED_QUOTE: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("blockquote.gmail_quote").unwrap());
static GMAIL_ATTRIBUTION: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("div.gmail_attr").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CutRule {
    OutlookHeader,
    GmailQuote,
    CitePrefix,
    Blockquote,
    OtherClient,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CutOutcome {
    pub(crate) html: String,
    pub(crate) rule: Option<CutRule>,
}

pub(crate) fn cut(html: &str) -> CutOutcome {
    let document = Html::parse_document(html);
    let Some(body) = document.select(&BODY).next() else {
        return no_cut(html);
    };
    let Some((marker, rule)) = first_marker(body) else {
        return no_cut(html);
    };
    let Some(cut_child) = top_level_ancestor(marker, body) else {
        return no_cut(html);
    };
    if !guard_passes(body, cut_child) {
        return no_cut(html);
    }
    CutOutcome {
        html: kept_html(body, cut_child),
        rule: Some(rule),
    }
}

fn no_cut(html: &str) -> CutOutcome {
    CutOutcome {
        html: html.to_string(),
        rule: None,
    }
}

/// The first marker element in document order inside the body.
fn first_marker(body: ElementRef) -> Option<(ElementRef, CutRule)> {
    body.select(&ANY_ELEMENT)
        .find_map(|el| classify(el).map(|rule| (el, rule)))
}

fn classify(el: ElementRef) -> Option<CutRule> {
    if is_outlook_header(el) {
        Some(CutRule::OutlookHeader)
    } else if is_gmail_quote(el) {
        Some(CutRule::GmailQuote)
    } else if is_cite_prefix(el) {
        Some(CutRule::CitePrefix)
    } else if el.value().name() == "blockquote" {
        Some(CutRule::Blockquote)
    } else if is_other_client(el) {
        Some(CutRule::OtherClient)
    } else {
        None
    }
}

/// `div#appendonsend` is deliberately absent: it is an empty
/// insertion point near the message top, not a quote boundary.
fn is_outlook_header(el: ElementRef) -> bool {
    let element = el.value();
    match element.name() {
        "div" => matches!(
            element.id(),
            Some("divRplyFwdMsg" | "x_divRplyFwdMsg" | "OLK_SRC_BODY_SECTION")
        ),
        "a" => element.attr("name") == Some("_MailOriginal"),
        "hr" => element.attr("tabindex") == Some("-1"),
        _ => false,
    }
}

/// Gmail also wraps the sender's own reply in `div.gmail_quote`, so
/// the class alone is not enough: require a nested quote structure
/// or an "On … wrote" attribution lead.
fn is_gmail_quote(el: ElementRef) -> bool {
    let element = el.value();
    if element.name() != "div" || !element.classes().any(|class| class == "gmail_quote") {
        return false;
    }
    if el.select(&GMAIL_NESTED_QUOTE).next().is_some()
        || el.select(&GMAIL_ATTRIBUTION).next().is_some()
    {
        return true;
    }
    let text = el.text().collect::<String>().trim().to_lowercase();
    text.starts_with("on ") && text.contains("wrote")
}

fn is_cite_prefix(el: ElementRef) -> bool {
    let element = el.value();
    element.name() == "div" && element.classes().any(|class| class == "moz-cite-prefix")
}

fn is_other_client(el: ElementRef) -> bool {
    let element = el.value();
    matches!(element.id(), Some("tutanota_quote" | "iosymail"))
        || element.classes().any(|class| {
            matches!(
                class,
                "yahoo_quoted" | "protonmail_quote" | "gmail_extra" | "zmail_extra"
            )
        })
}

/// The marker's ancestor that hangs directly off the body — the
/// marker itself when it already is a body child.
fn top_level_ancestor<'a>(marker: ElementRef<'a>, body: ElementRef<'a>) -> Option<ElementRef<'a>> {
    let mut el = marker;
    while let Some(parent) = el.parent() {
        if parent == *body {
            return Some(el);
        }
        el = ElementRef::wrap(parent)?;
    }
    None
}

/// A cut must leave real content behind: the text strictly before
/// the cut child has to be non-empty and at least a tenth of the
/// body's whole visible text.
fn guard_passes(body: ElementRef, cut_child: ElementRef) -> bool {
    let kept = subtree_visible_len(body, Some(cut_child));
    let total = subtree_visible_len(body, None);
    kept > 0 && kept * 10 >= total
}

/// Visible-text length of everything under `el`, stopping at the
/// optional body child (exclusive). Whitespace carries no signal;
/// script and style text is not visible.
/// Visible-text length of a subtree. Iterative with a depth cap: mail
/// HTML can nest arbitrarily deep and recursion would overflow the
/// stack (which no catch_unwind survives). The guard's numerator and
/// denominator use the same rule, so the ratio stays meaningful.
fn subtree_visible_len(el: ElementRef, stop_before: Option<ElementRef>) -> usize {
    const MAX_DEPTH: usize = 256;
    let mut len = 0;
    let mut stack = vec![(el, 0usize)];
    while let Some((el, depth)) = stack.pop() {
        if depth >= MAX_DEPTH || matches!(el.value().name(), "script" | "style") {
            continue;
        }
        for child in el.children() {
            if depth == 0 && stop_before.is_some_and(|cut| ElementRef::wrap(child) == Some(cut)) {
                break;
            }
            match child.value() {
                Node::Text(text) => len += count_visible(text),
                _ => {
                    if let Some(child_el) = ElementRef::wrap(child) {
                        stack.push((child_el, depth + 1));
                    }
                }
            }
        }
    }
    len
}

fn count_visible(text: &str) -> usize {
    text.chars().filter(|c| !c.is_whitespace()).count()
}

/// Concatenate the body children before the cut child: elements as
/// their outer HTML, loose text nodes as their text.
fn kept_html(body: ElementRef, cut_child: ElementRef) -> String {
    let mut kept = String::new();
    for child in body.children() {
        if ElementRef::wrap(child) == Some(cut_child) {
            break;
        }
        match child.value() {
            Node::Text(text) => kept.push_str(text),
            _ => {
                if let Some(el) = ElementRef::wrap(child) {
                    kept.push_str(&el.html());
                }
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    const GMAIL_QUOTED: &str = "<html><body><p>Thanks for the review, I pushed the fix.</p>\
        <div class=\"gmail_quote\"><div class=\"gmail_attr\">On Tuesday, Alice \
        &lt;a@example.org&gt; wrote:</div><blockquote class=\"gmail_quote\"><p>Please update \
        the config file.</p></blockquote></div></body></html>";

    const GMAIL_OWN_REPLY: &str = "<html><body><div class=\"gmail_quote\">\
        <p>Here is my own reply, sent inline.</p><p>Second paragraph of the reply.</p>\
        </div></body></html>";

    const OUTLOOK: &str = "<html><body><p>Reply text before the quote goes here.</p>\
        <div id=\"appendonsend\"></div><hr tabindex=\"-1\">\
        <div id=\"divRplyFwdMsg\"><p>From: Alice</p></div>\
        <p>Quoted body text follows.</p></body></html>";

    const APPLE_MAIL: &str = "<html><body><p>Agreed, let us ship it.</p>wrote:\
        <blockquote type=\"cite\">Earlier message one.</blockquote>wrote:\
        <blockquote type=\"cite\">Earlier message two.</blockquote></body></html>";

    const THUNDERBIRD: &str = "<html><body><p>Reply from the Thunderbird user.</p>\
        <div class=\"moz-cite-prefix\">On 8/29/26 10:00, Alice wrote:</div>\
        <blockquote type=\"cite\">Original message body.</blockquote></body></html>";

    const NEWSLETTER: &str = "<html><head><style>.title { color: #333; }</style></head>\
        <body><div class=\"newsletter\"><h1>Weekly Digest</h1>\
        <p>Issue forty two is out now.</p>\
        <a href=\"https://example.org/read\">Read online</a></div></body></html>";

    const MARKER_FIRST: &str = "<html><body><div class=\"moz-cite-prefix\">\
        On Friday, Alice wrote:</div><p>The reply that follows the marker.</p></body></html>";

    const WRAPPED_TABLE: &str = "<html><body><table><tr><td><hr tabindex=\"-1\">\
        <div id=\"divRplyFwdMsg\">From: Alice</div>Quoted text inside the table.</td></tr>\
        </table></body></html>";

    #[test]
    fn gmail_quote_with_attribution_cuts_at_quote_div() {
        let outcome = cut(GMAIL_QUOTED);
        assert_eq!(outcome.rule, Some(CutRule::GmailQuote));
        assert_eq!(
            outcome.html,
            "<p>Thanks for the review, I pushed the fix.</p>"
        );
    }

    #[test]
    fn gmail_own_reply_wrapper_is_not_cut() {
        let outcome = cut(GMAIL_OWN_REPLY);
        assert_eq!(outcome.rule, None);
        assert_eq!(outcome.html, GMAIL_OWN_REPLY);
    }

    #[test]
    fn outlook_cuts_at_signature_hr() {
        let outcome = cut(OUTLOOK);
        assert_eq!(outcome.rule, Some(CutRule::OutlookHeader));
        assert!(outcome.html.contains("Reply text before the quote"));
        assert!(outcome.html.contains("appendonsend"));
        assert!(!outcome.html.contains("divRplyFwdMsg"));
        assert!(!outcome.html.contains("Quoted body text"));
    }

    #[test]
    fn apple_mail_cuts_at_first_blockquote() {
        let outcome = cut(APPLE_MAIL);
        assert_eq!(outcome.rule, Some(CutRule::Blockquote));
        assert!(outcome.html.contains("Agreed, let us ship it."));
        assert!(!outcome.html.contains("Earlier message one"));
        assert!(!outcome.html.contains("Earlier message two"));
    }

    #[test]
    fn thunderbird_cuts_at_moz_cite_prefix() {
        let outcome = cut(THUNDERBIRD);
        assert_eq!(outcome.rule, Some(CutRule::CitePrefix));
        assert!(outcome.html.contains("Reply from the Thunderbird user."));
        assert!(!outcome.html.contains("Original message body."));
        assert!(!outcome.html.contains("moz-cite-prefix"));
    }

    #[test]
    fn newsletter_without_markers_is_verbatim() {
        let outcome = cut(NEWSLETTER);
        assert_eq!(outcome.rule, None);
        assert_eq!(outcome.html, NEWSLETTER);
    }

    #[test]
    fn marker_as_first_body_child_is_not_cut() {
        let outcome = cut(MARKER_FIRST);
        assert_eq!(outcome.rule, None);
        assert_eq!(outcome.html, MARKER_FIRST);
    }

    #[test]
    fn marker_nested_in_only_child_wrapper_is_not_cut() {
        let outcome = cut(WRAPPED_TABLE);
        assert_eq!(outcome.rule, None);
        assert_eq!(outcome.html, WRAPPED_TABLE);
    }

    #[test]
    fn kept_html_renders_reply_text_via_html2text() {
        let kept = cut(GMAIL_QUOTED).html;
        let text = html2text::from_read(kept.as_bytes(), 1_000_000).unwrap();
        assert!(
            text.contains("Thanks for the review, I pushed the fix."),
            "{text}"
        );
        assert!(!text.contains("Please update the config file."), "{text}");
    }
}
