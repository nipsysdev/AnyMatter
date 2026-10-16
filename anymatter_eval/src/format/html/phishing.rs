//! Phishing family: button-centric fake-action mail. Hidden preheader,
//! the first authored line in an urgency callout strip, remaining
//! lines as paragraphs, and a large urgency-colored action button. No
//! unsubscribe machinery, no pixel — that absence is the tell.

use super::escape::{escape_attr, html_escape_text};
use super::{authored_blocks, campaign_token, preheader, OrgParams};

/// The fixed urgency red of the callout strip and the button: phishing
/// mail colors its action, it does not inherit a brand palette.
const URGENCY_COLOR: &str = "#c0392b";

pub(super) fn render(subject: &str, body: &str, org: &OrgParams, charset_label: &str) -> String {
    let domain = escape_attr(&org.link_domain);
    let token = campaign_token("action", subject, &org.link_domain);
    let mut out = String::with_capacity(3 * 1024);
    out.push_str("<!DOCTYPE html>\n<html>\n<head>\n");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Type\" content=\"text/html; charset={charset_label}\">\n"
    ));
    out.push_str(&format!(
        "<title>{}</title>\n</head>\n",
        html_escape_text(subject)
    ));
    out.push_str("<body style=\"margin:0;padding:0;background-color:#ffffff;\">\n");
    out.push_str(&format!(
        "<div style=\"display:none;max-height:0;overflow:hidden;font-size:1px;line-height:1px;color:#ffffff;\">{}</div>\n",
        html_escape_text(&preheader(subject, body))
    ));
    out.push_str("<div style=\"font-family:Arial,Helvetica,sans-serif;max-width:520px;margin:0 auto;padding:24px 16px;color:#222222;font-size:15px;line-height:1.6;\">\n");
    let mut blocks = authored_blocks(body).into_iter();
    if let Some(first) = blocks.next() {
        out.push_str(&format!(
            "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"border-left:4px solid {URGENCY_COLOR};padding:12px 16px;background-color:#fdecea;\">{}</td></tr>\n</table>\n",
            html_escape_text(first)
        ));
    }
    for line in blocks {
        out.push_str(&format!(
            "<p style=\"margin:0 0 14px;\">{}</p>\n",
            html_escape_text(line)
        ));
    }
    out.push_str(&format!(
        "<p style=\"margin:20px 0;\"><a href=\"https://{domain}/secure/{token}/confirm\" style=\"display:inline-block;padding:14px 30px;background-color:{URGENCY_COLOR};color:#ffffff;font-size:16px;font-weight:bold;text-decoration:none;border-radius:4px;\">Confirmer maintenant</a></p>\n"
    ));
    out.push_str("</div>\n</body>\n</html>");
    out
}
