//! Ops family: bred.fr/Wise transfer-mail-shaped. Deliberately the
//! simplest template — no tables, a single-column div of paragraphs,
//! meta charset, and a small sender footer. Authored lines map one to
//! one onto paragraphs.

use super::authored_blocks;
use super::escape::html_escape_text;
use super::OrgParams;

pub(super) fn render(subject: &str, body: &str, org: &OrgParams, charset_label: &str) -> String {
    let org_name = html_escape_text(&org.display_name);
    let mut out = String::with_capacity(4 * 1024);
    out.push_str("<!DOCTYPE html>\n<html>\n<head>\n");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Type\" content=\"text/html; charset={charset_label}\">\n"
    ));
    out.push_str(&format!(
        "<title>{}</title>\n</head>\n",
        html_escape_text(subject)
    ));
    out.push_str("<body style=\"margin:0;padding:0;background-color:#ffffff;\">\n");
    out.push_str("<div style=\"font-family:Arial,Helvetica,sans-serif;max-width:560px;margin:0 auto;padding:24px 16px;color:#222222;font-size:14px;line-height:1.6;\">\n");
    for line in authored_blocks(body) {
        out.push_str(&format!(
            "<p style=\"margin:0 0 14px;\">{}</p>\n",
            html_escape_text(line)
        ));
    }
    out.push_str(&format!(
        "<p style=\"margin:24px 0 0;padding-top:14px;border-top:1px solid #e6e6e6;font-size:12px;color:#777777;\">{org_name}</p>\n"
    ));
    out.push_str("</div>\n</body>\n</html>");
    out
}
