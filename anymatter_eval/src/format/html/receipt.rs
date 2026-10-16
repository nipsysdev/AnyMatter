//! Receipt family: mid-complexity transactional mail. Brand-colored
//! header block, a bordered summary table whose rows are the authored
//! lines (a label-like `label: value` line becomes a two-cell
//! key/value row, anything else a full-width cell), and a small-print
//! footer.

use super::escape::{escape_attr, html_escape_text};
use super::{authored_blocks, OrgParams};

const DOCTYPE: &str = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">";

pub(super) fn render(subject: &str, body: &str, org: &OrgParams, charset_label: &str) -> String {
    let brand = escape_attr(&org.brand_color);
    let org_name = html_escape_text(&org.display_name);
    let mut out = String::with_capacity(6 * 1024);
    out.push_str(DOCTYPE);
    out.push_str("\n<html>\n<head>\n");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Type\" content=\"text/html; charset={charset_label}\">\n"
    ));
    out.push_str(&format!(
        "<title>{}</title>\n</head>\n",
        html_escape_text(subject)
    ));
    out.push_str("<body style=\"margin:0;padding:0;background-color:#f4f4f4;\">\n");
    out.push_str("<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"background-color:#f4f4f4;\">\n<tr><td align=\"center\" style=\"padding:24px 12px;\">\n");
    out.push_str("<table role=\"presentation\" width=\"560\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"background-color:#ffffff;\">\n");

    out.push_str(&format!(
        "<tr><td>\n<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"background-color:{brand};padding:16px 24px;color:#ffffff;font-size:18px;font-weight:bold;\">{org_name}</td></tr>\n</table>\n</td></tr>\n"
    ));

    out.push_str("<tr><td style=\"padding:20px 24px;\">\n<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"border:1px solid #dddddd;\">\n");
    for line in authored_blocks(body) {
        out.push_str(&summary_row(line));
    }
    out.push_str("</table>\n</td></tr>\n");

    out.push_str(&format!(
        "<tr><td>\n<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"padding:14px 24px;font-size:11px;color:#888888;border-top:1px solid #dddddd;\">{org_name} — e-mail automatique, ne pas répondre.</td></tr>\n</table>\n</td></tr>\n"
    ));

    out.push_str("</table>\n</td></tr>\n</table>\n</body>\n</html>");
    out
}

/// A line splits into a two-cell key/value row only when the
/// pre-colon segment is a clean label: no digit in it, or a space
/// right after the colon. A time inside the line ("Rendez-vous
/// 14:30") is body text, not a key — it stays one full-width cell.
fn summary_row(line: &str) -> String {
    match line.split_once(':').filter(splits_into_cells) {
        Some((label, value)) => format!(
            "<tr><td style=\"padding:10px 14px;font-size:13px;color:#666666;border-bottom:1px solid #eeeeee;\" width=\"40%\">{}</td><td style=\"padding:10px 14px;font-size:13px;color:#222222;border-bottom:1px solid #eeeeee;\">{}</td></tr>\n",
            html_escape_text(&format!("{label}:")),
            html_escape_text(value)
        ),
        None => format!(
            "<tr><td colspan=\"2\" style=\"padding:10px 14px;font-size:13px;color:#222222;border-bottom:1px solid #eeeeee;\">{}</td></tr>\n",
            html_escape_text(line)
        ),
    }
}

fn splits_into_cells((label, value): &(&str, &str)) -> bool {
    !label.chars().any(|ch| ch.is_ascii_digit()) || value.starts_with(' ')
}
