//! Newsletter family: LinkedIn/ameli-shaped digest mail. Hidden
//! preheader, 600px presentation table scaffold, nav row, one lead
//! block, per-section bordered content tables with spacer tables
//! between them, bulletproof-style button, unsubscribe/view-online
//! footer, and a 1x1 tracking pixel. Real specimens carry 30-60+
//! tables; the scaffold reproduces that density programmatically —
//! the fixed chrome contributes 18 tables and each authored section
//! adds three (spacer, wrapper, inner content).

use super::escape::{escape_attr, html_escape_text};
use super::{authored_blocks, campaign_token, preheader, OrgParams};

const DOCTYPE: &str = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">";

pub(super) fn render(subject: &str, body: &str, org: &OrgParams, charset_label: &str) -> String {
    let blocks = authored_blocks(body);
    let brand = escape_attr(&org.brand_color);
    let domain = escape_attr(&org.link_domain);
    let org_name = html_escape_text(&org.display_name);
    let view_token = campaign_token("view", subject, &org.link_domain);
    let unsub_token = campaign_token("unsub", subject, &org.link_domain);
    let pixel_token = campaign_token("pixel", subject, &org.link_domain);
    let action_token = campaign_token("cta", subject, &org.link_domain);

    let mut out = String::with_capacity(16 * 1024);
    out.push_str(DOCTYPE);
    out.push_str("\n<html>\n<head>\n");
    out.push_str(&format!(
        "<meta http-equiv=\"Content-Type\" content=\"text/html; charset={charset_label}\">\n"
    ));
    out.push_str("<meta name=\"viewport\" content=\"width=device-width\">\n");
    out.push_str(&format!(
        "<title>{}</title>\n</head>\n",
        html_escape_text(subject)
    ));
    out.push_str("<body style=\"margin:0;padding:0;background-color:#f4f4f4;\">\n");
    out.push_str(&format!(
        "<div style=\"display:none;max-height:0;overflow:hidden;font-size:1px;line-height:1px;color:#f4f4f4;\">{}</div>\n",
        html_escape_text(&preheader(subject, body))
    ));

    out.push_str("<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"background-color:#f4f4f4;\">\n<tr><td align=\"center\" style=\"padding:24px 12px;\">\n");
    out.push_str("<table role=\"presentation\" width=\"600\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"background-color:#ffffff;\">\n<tr><td>\n");

    out.push_str(&header_block(&brand, &org_name));
    out.push_str(&nav_block(&brand, &domain));
    out.push_str(&lead_block(blocks.first().copied()));

    for &section in blocks.iter().skip(1) {
        out.push_str(&spacer_table());
        out.push_str(&section_block(section));
    }

    out.push_str(&spacer_table());
    out.push_str(&cta_block(&brand, &domain, &action_token));

    out.push_str(&divider_block());
    out.push_str(&social_block(&domain));
    out.push_str(&footer_links_block(&domain, &view_token, &unsub_token));
    out.push_str(&format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td align=\"center\" style=\"padding:0 24px 20px;font-size:11px;color:#888888;\">Vous recevez cet e-mail parce que vous êtes abonné aux communications de {org_name}.</td></tr>\n</table>\n"
    ));
    out.push_str(&format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"font-size:0;line-height:0;\"><img src=\"https://{domain}/o/{pixel_token}.png\" width=\"1\" height=\"1\" alt=\"\" style=\"display:block;border:0;\"></td></tr>\n</table>\n"
    ));

    out.push_str("</td></tr>\n</table>\n</td></tr>\n</table>\n</body>\n</html>");
    out
}

fn header_block(brand: &str, org_name: &str) -> String {
    format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"background-color:{brand};padding:20px 24px;\">\n<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"color:#ffffff;font-size:20px;font-weight:bold;\">{org_name}</td></tr>\n</table>\n</td></tr>\n</table>\n"
    )
}

fn nav_block(brand: &str, domain: &str) -> String {
    let link = |path: &str, label: &str| {
        format!(
            "<td style=\"padding-right:18px;font-size:13px;\"><a href=\"https://{domain}/n/{path}\" style=\"color:{brand};text-decoration:none;\">{label}</a></td>"
        )
    };
    format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"padding:10px 24px;border-bottom:1px solid #dddddd;\">\n<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr>{}{}{}{}</tr>\n</table>\n</td></tr>\n</table>\n",
        link("actualites", "Actualités"),
        link("compte", "Compte"),
        link("services", "Services"),
        link("aide", "Aide"),
    )
}

fn lead_block(text: Option<&str>) -> String {
    let content = text.map(html_escape_text).unwrap_or_default();
    format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"padding:20px 24px;font-size:16px;line-height:1.5;color:#333333;\">{content}</td></tr>\n</table>\n"
    )
}

fn spacer_table() -> String {
    "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"font-size:0;line-height:0;height:16px;\">&nbsp;</td></tr>\n</table>\n".to_string()
}

fn section_block(text: &str) -> String {
    format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"padding:0 24px;\">\n<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" style=\"border:1px solid #dddddd;\">\n<tr><td style=\"padding:14px 16px;font-size:14px;line-height:1.5;color:#333333;\">{}</td></tr>\n</table>\n</td></tr>\n</table>\n",
        html_escape_text(text)
    )
}

fn cta_block(brand: &str, domain: &str, token: &str) -> String {
    format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td align=\"center\" style=\"padding:24px;\">\n<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"background-color:{brand};\"><a href=\"https://{domain}/a/{token}\" style=\"display:inline-block;padding:12px 28px;background-color:{brand};color:#ffffff;font-size:15px;font-weight:bold;text-decoration:none;\">Lire l'article</a></td></tr>\n</table>\n</td></tr>\n</table>\n"
    )
}

fn divider_block() -> String {
    "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"margin:0 24px;padding:0 24px;border-top:1px solid #dddddd;font-size:0;line-height:0;\">&nbsp;</td></tr>\n</table>\n".to_string()
}

fn social_block(domain: &str) -> String {
    let icon = |path: &str, label: &str| {
        format!(
            "<td style=\"padding:0 6px;\">\n<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td style=\"background-color:#eeeeee;\"><a href=\"https://{domain}/s/{path}\" style=\"display:inline-block;padding:6px 10px;font-size:12px;color:#888888;text-decoration:none;\">{label}</a></td></tr>\n</table>\n</td>"
        )
    };
    format!(
        "<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\" align=\"center\">\n<tr>{}{}{}</tr>\n</table>\n",
        icon("web", "Web"),
        icon("blog", "Blog"),
        icon("contact", "Contact"),
    )
}

fn footer_links_block(domain: &str, view_token: &str, unsub_token: &str) -> String {
    format!(
        "<table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" border=\"0\">\n<tr><td align=\"center\" style=\"padding:12px 24px;font-size:12px;color:#888888;\"><a href=\"https://{domain}/view/{view_token}\" style=\"color:#888888;\">Voir dans le navigateur</a>&nbsp;|&nbsp;<a href=\"https://{domain}/unsub/{unsub_token}\" style=\"color:#888888;\">Se désabonner</a></td></tr>\n</table>\n"
    )
}
