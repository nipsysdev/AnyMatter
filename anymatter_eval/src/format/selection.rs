//! The per-mail HTML-selection phase: the world's per-org
//! `html_shape` config resolved per mail into emission `BodyShape`
//! overrides. Keys on observable truth only — class, flags, otp,
//! sender kind/address — never on notes.
//!
//! Resolution, in order (DSNs and attachment-bearing mail never
//! override; the HTML+attachment pair has no shape yet):
//! 1. spam-flagged mail -> phishing, html-only (fake action button).
//! 2. org-sent mail whose org carries a shape: OTP mail -> otp,
//!    newsletter-class -> newsletter/alternative (digests stay
//!    two-format regardless of the org's base mode), receipt-desk
//!    senders (invoices/billing local parts) -> receipt with the
//!    org's mode (the sender-level split — one desk, one mode),
//!    ops-family orgs -> ops html-only. The org's charset rides only
//!    onto its own base family, so the windows-1252 band stays within
//!    the ops family.
//! 3. a small deterministic pick of personal mail from org-domain
//!    personas -> personal/alternative (Gmail-style wrapper). The
//!    pick is mail-level (3..=5 mails), a few mails per world.
//!
//! Everything else — personal mail, DSNs, calendar, mailing lists,
//! school/signage machine mail — stays plain. The two rule-driven
//! families (phishing, personal pick) arm only when the world carries
//! org-level config at all: the skeleton mints the family set as one
//! unit, so "any org carries a shape" is the world's opt-in.
//!
//! Authored body text is never changed: alternative mails keep
//! body_text(0) = the composed text, and the html embeds the same
//! text verbatim (HTML-escaped) inside the family template.

use super::emit::{composed_bodies, FrozenBody};
use super::headers::{is_dsn, BodyShape};
use super::html::{self, encode_windows_1252, OrgParams};
use super::threading::{sender_domain, subject_plan};
use crate::generate::stable_hash;
use crate::schema::{Email, EmailClass, HtmlFamily, HtmlMode, HtmlShape, HtmlShapeCharset, World};
use std::collections::BTreeMap;

/// The fixed brand palette for template headers/buttons: one color per
/// org, picked deterministically from the org domain.
const BRAND_COLORS: [&str; 6] = [
    "#1a73e8", "#0b8043", "#c5221f", "#8430ce", "#e37400", "#3f51b5",
];

/// The sender local parts whose mail is receipt-desk material.
const RECEIPT_LOCALS: [&str; 2] = ["invoices", "billing"];

/// One mail's resolved HTML dressing before template rendering.
/// Mails absent from the resolution map stay plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedShape {
    pub family: HtmlFamily,
    pub mode: HtmlMode,
    pub charset: HtmlShapeCharset,
}

/// The per-mail resolution: email id -> family/mode/charset for every
/// mail the config dresses. Shared by the override builder and
/// freeze-time reporting so both name the same shape set.
pub fn resolved_shapes(world: &World) -> BTreeMap<String, ResolvedShape> {
    let scenario = world.meta.scenario_id.as_str();
    let enabled = world
        .cast
        .organizations
        .iter()
        .any(|org| org.html_shape.is_some());
    let mut resolved = BTreeMap::new();
    for email in &world.emails {
        if is_dsn(email) || !email.attachments.is_empty() {
            continue;
        }
        if email.flags.spam && enabled {
            resolved.insert(
                email.id.clone(),
                ResolvedShape {
                    family: HtmlFamily::Phishing,
                    mode: HtmlMode::Only,
                    charset: HtmlShapeCharset::Utf8,
                },
            );
            continue;
        }
        let Some(org) = org_of(world, email) else {
            continue;
        };
        let Some(shape) = org.html_shape else {
            continue;
        };
        let Some((family, mode, charset)) = resolve_org_mail(email, &shape) else {
            continue;
        };
        resolved.insert(
            email.id.clone(),
            ResolvedShape {
                family,
                mode,
                charset,
            },
        );
    }
    for email in personal_pick(world, scenario, enabled) {
        resolved.insert(
            email.id.clone(),
            ResolvedShape {
                family: HtmlFamily::Personal,
                mode: HtmlMode::Alternative,
                charset: HtmlShapeCharset::Utf8,
            },
        );
    }
    resolved
}

/// The per-mail shape map: email id -> BodyShape override for every
/// mail the config dresses.
pub fn shape_overrides(
    world: &World,
    bodies: &BTreeMap<String, FrozenBody>,
) -> BTreeMap<String, BodyShape> {
    let subjects = subject_plan(world, bodies);
    let composed = composed_bodies(bodies);
    let mut overrides = BTreeMap::new();
    for (email_id, resolved) in resolved_shapes(world) {
        let Some(email) = world.emails.iter().find(|email| email.id == email_id) else {
            continue;
        };
        let params = match resolved.family {
            HtmlFamily::Phishing => org_params(None, sender_domain(&email.sender.address)),
            HtmlFamily::Personal => org_params(None, ""),
            _ => {
                let org = org_of(world, email).expect("resolved org mail has its org");
                org_params(Some(&org.name), &org.domain)
            }
        };
        let subject = planned_subject(&subjects, email);
        let text = composed.get(&email.id).map(String::as_str).unwrap_or("");
        overrides.insert(
            email.id.clone(),
            dressed_shape(
                resolved.family,
                resolved.mode,
                resolved.charset,
                &subject,
                text,
                &params,
            ),
        );
    }
    overrides
}

/// One org mail's resolved family/mode/charset from its org shape.
fn resolve_org_mail(
    email: &Email,
    shape: &HtmlShape,
) -> Option<(HtmlFamily, HtmlMode, HtmlShapeCharset)> {
    if email.otp.is_some() {
        return Some((HtmlFamily::Otp, HtmlMode::Only, HtmlShapeCharset::Utf8));
    }
    if email.class == EmailClass::Newsletter {
        return Some((
            HtmlFamily::Newsletter,
            HtmlMode::Alternative,
            HtmlShapeCharset::Utf8,
        ));
    }
    if receipt_signaled(&email.sender.address) && shape.family == HtmlFamily::Receipt {
        return Some((HtmlFamily::Receipt, shape.mode, shape.charset));
    }
    if shape.family == HtmlFamily::Ops {
        return Some((HtmlFamily::Ops, HtmlMode::Only, shape.charset));
    }
    None
}

fn receipt_signaled(address: &str) -> bool {
    let local = address.split_once('@').map_or(address, |(local, _)| local);
    RECEIPT_LOCALS.contains(&local)
}

/// The org a mail is sent by, if any.
fn org_of<'a>(world: &'a World, email: &Email) -> Option<&'a crate::schema::Organization> {
    let org_id = email.sender.organization.as_deref()?;
    world.cast.organizations.iter().find(|org| org.id == org_id)
}

/// The personal pick: 3..=5 personal-class mails from cast persons
/// writing on a cast org's domain (corporate personas), owner excluded
/// (her mail lives in sent.mbox). The org loop's guard applies here
/// too: mail with attachments, a calendar method, or a DSN never
/// dresses — those shapes belong to their own families. Deterministic:
/// the count and the member set are stable-hash draws over the
/// scenario.
fn personal_pick<'a>(world: &'a World, scenario: &str, enabled: bool) -> Vec<&'a Email> {
    if !enabled {
        return Vec::new();
    }
    let domains: std::collections::BTreeSet<&str> = world
        .cast
        .organizations
        .iter()
        .map(|org| org.domain.as_str())
        .collect();
    let owner = world.owner_person_id();
    let mut eligible: Vec<&Email> = world
        .emails
        .iter()
        .filter(|email| {
            email.class == EmailClass::Personal
                && !email.flags.spam
                && !is_dsn(email)
                && email.attachments.is_empty()
                && email.method.is_none()
                && email.sender.person.is_some()
                && email.sender.person.as_deref() != owner
                && email.sender.organization.is_none()
                && domains.contains(sender_domain(&email.sender.address))
        })
        .collect();
    eligible.sort_by(|a, b| a.id.cmp(&b.id));
    let count = 3 + (stable_hash(&["personal-html-count", scenario]) % 3) as usize;
    let mut ranked: Vec<(u64, &Email)> = eligible
        .into_iter()
        .map(|email| (stable_hash(&["personal-html", scenario, &email.id]), email))
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.id.cmp(&b.1.id)));
    ranked
        .into_iter()
        .take(count)
        .map(|(_, email)| email)
        .collect()
}

fn dressed_shape(
    family: HtmlFamily,
    mode: HtmlMode,
    charset: HtmlShapeCharset,
    subject: &str,
    composed: &str,
    params: &OrgParams,
) -> BodyShape {
    let template_family = match family {
        HtmlFamily::Newsletter => html::HtmlFamily::Newsletter,
        HtmlFamily::Ops => html::HtmlFamily::Ops,
        HtmlFamily::Receipt => html::HtmlFamily::Receipt,
        HtmlFamily::Otp => html::HtmlFamily::Otp,
        HtmlFamily::Phishing => html::HtmlFamily::Phishing,
        HtmlFamily::Personal => html::HtmlFamily::Personal,
    };
    let mut shape_charset = charset;
    let mut template_charset = match charset {
        HtmlShapeCharset::Utf8 => html::HtmlCharset::Utf8,
        HtmlShapeCharset::Windows1252 => html::HtmlCharset::Windows1252,
    };
    let mut source = html::render(template_family, subject, composed, params, template_charset);
    if template_charset == html::HtmlCharset::Windows1252 && encode_windows_1252(&source).is_none()
    {
        // The source holds a character windows-1252 cannot encode:
        // downgrade before the render so the encoded bytes, the MIME
        // label, and the in-document meta all declare utf-8.
        shape_charset = HtmlShapeCharset::Utf8;
        template_charset = html::HtmlCharset::Utf8;
        source = html::render(template_family, subject, composed, params, template_charset);
    }
    match mode {
        HtmlMode::Alternative => BodyShape::HtmlAlternative {
            html: source,
            charset: shape_charset,
        },
        HtmlMode::Only => BodyShape::HtmlOnly {
            html: source,
            charset: shape_charset,
        },
    }
}

fn org_params(org_name: Option<&str>, org_domain: &str) -> OrgParams {
    OrgParams {
        display_name: org_name.unwrap_or_default().to_string(),
        link_domain: org_domain.to_string(),
        brand_color: brand_color(org_domain),
    }
}

fn brand_color(domain: &str) -> String {
    BRAND_COLORS[(stable_hash(&["html-brand", domain]) % BRAND_COLORS.len() as u64) as usize]
        .to_string()
}

fn planned_subject(subjects: &BTreeMap<String, String>, email: &Email) -> String {
    subjects.get(&email.id).cloned().unwrap_or_default()
}
