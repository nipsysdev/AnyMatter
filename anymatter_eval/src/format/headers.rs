//! The per-type header matrix: (Email, World) -> extra headers, MIME
//! body shape, and envelope sender. Keys on observable world truth
//! only — class, flags, sender kind, org address shape — never on
//! notes. One locked decision per header family, fixture-tested in
//! tests/format_headers.rs.

use crate::generate::stable_hash;
use crate::schema::{CalendarMethod, Email, EmailClass, World};
use std::collections::BTreeSet;

/// Fictional ESP names an envelope split can pick from.
const ESP_TABLE: [&str; 3] = ["postgrid", "relayhaus", "mailspan"];
/// Fixed authservid: the corpus mimics mail as stored by Apple Mail.
const AUTHSERVID: &str = "icloud.com";
const DSN_SUBJECT: &str = "Undelivered Mail Returned to Sender";
/// The Postfix-conventional DSN subject line.
pub fn dsn_subject() -> &'static str {
    DSN_SUBJECT
}
const NO_CONFUSION_ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Envelope {
    /// The From address (default).
    Sender,
    /// Minted ESP bounce address for ESP-sent mail.
    Esp(String),
    /// RFC 3464 bounce origin for DSN wrappers.
    Daemon(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubjectRule {
    /// The thread-plan subject verbatim.
    Planned,
    /// `Auto: ` prefixed (OOO autoreply).
    OooPrefix,
    /// The Postfix-conventional DSN subject.
    DsnFixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyShape {
    Plain,
    Calendar(CalendarMethod),
    Attachments,
    CalendarAndAttachments(CalendarMethod),
    /// Delivery-status report wrapping the picked newsletter's id.
    DsnReport {
        wrapped: String,
    },
}

#[derive(Debug, Clone)]
pub struct MailPlan {
    pub extra_headers: Vec<(String, String)>,
    pub envelope: Envelope,
    pub subject: SubjectRule,
    pub shape: BodyShape,
}

/// The orgs that send bulk mail through an ESP: the minting code gives
/// exactly the daemon-operating org (the bank) the `esp` purpose, so
/// "operates a mailer-daemon address" is the world-visible mirror of
/// that roster fact.
pub fn esp_org_ids(world: &World) -> BTreeSet<String> {
    world
        .cast
        .organizations
        .iter()
        .filter(|org| {
            org.addresses
                .iter()
                .any(|address| local_part(address).eq_ignore_ascii_case("mailer-daemon"))
        })
        .map(|org| org.id.clone())
        .collect()
}

fn local_part(address: &str) -> &str {
    address.split_once('@').map_or(address, |(local, _)| local)
}

pub fn is_dsn(email: &Email) -> bool {
    local_part(&email.sender.address).eq_ignore_ascii_case("mailer-daemon")
}

/// OOO autoreply: automated class, human sender.
pub fn is_ooo(email: &Email) -> bool {
    email.class == EmailClass::Automated && email.sender.person.is_some()
}

pub fn is_esp_mail(world: &World, email: &Email) -> bool {
    email.class.is_automated()
        && !is_dsn(email)
        && email
            .sender
            .organization
            .as_deref()
            .is_some_and(|org| esp_org_ids(world).contains(org))
}

fn is_machine_generated(email: &Email) -> bool {
    let org_sent = email.sender.organization.is_some();
    match email.class {
        EmailClass::Transactional | EmailClass::Notification => org_sent,
        EmailClass::Automated => org_sent && !is_dsn(email) && !is_ooo(email),
        _ => false,
    }
}

pub fn plan_for(world: &World, email: &Email) -> MailPlan {
    let scenario = world.meta.scenario_id.as_str();
    if is_dsn(email) {
        let mta_domain = super::threading::sender_domain(&email.sender.address).to_string();
        return MailPlan {
            extra_headers: vec![
                ("Auto-Submitted".into(), "auto-replied".into()),
                ("Return-Path".into(), "<>".into()),
            ],
            envelope: Envelope::Daemon(format!("MAILER-DAEMON@{mta_domain}")),
            subject: SubjectRule::DsnFixed,
            shape: pick_wrapped(world, email).map_or(BodyShape::Plain, |wrapped| {
                BodyShape::DsnReport {
                    wrapped: wrapped.id.clone(),
                }
            }),
        };
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut envelope = Envelope::Sender;
    let mut subject = SubjectRule::Planned;

    if is_ooo(email) {
        headers.push(("Auto-Submitted".into(), "auto-replied".into()));
        subject = SubjectRule::OooPrefix;
    }

    if email.flags.is_mailing_list {
        headers.extend(list_headers(world, email));
    } else if email.class == EmailClass::Newsletter && email.sender.organization.is_some() {
        headers.push(("Precedence".into(), "bulk".into()));
    }

    if is_machine_generated(email) {
        headers.push(("Auto-Submitted".into(), "auto-generated".into()));
    }

    if is_esp_mail(world, email) {
        let bounce = esp_envelope(scenario, email);
        headers.push(("Return-Path".into(), format!("<{bounce}>")));
        envelope = Envelope::Esp(bounce);
        // ESP-sent transactional mail carries a marketing footer: the
        // list-unsubscribe machinery screams newsletter while the truth
        // stays transactional. That trap is the point. list_headers
        // brings Precedence: bulk with it.
        if email.class == EmailClass::Transactional && !email.flags.is_mailing_list {
            headers.extend(list_headers(world, email));
        }
        headers.push(auth_results_header(true));
    } else if email.flags.spam
        && !stable_hash(&["ar-outcome", scenario, &email.id]).is_multiple_of(2)
    {
        headers.push(auth_results_header(false));
    }

    MailPlan {
        extra_headers: headers,
        envelope,
        subject,
        shape: body_shape(email),
    }
}

fn body_shape(email: &Email) -> BodyShape {
    let calendar = email.method;
    let attachments = !email.attachments.is_empty();
    match (calendar, attachments) {
        (Some(method), false) => BodyShape::Calendar(method),
        (Some(method), true) => BodyShape::CalendarAndAttachments(method),
        (None, true) => BodyShape::Attachments,
        (None, false) => BodyShape::Plain,
    }
}

/// The list-header family (RFC 2919 / 2369 / 8058). Human lists are
/// Mailman-shaped (`Precedence: list`, version + era-dependent
/// X-BeenThere); ESP-sent bulk mail is announce-shaped with
/// `Precedence: bulk`. The RFC 8058 value is exactly
/// `List-Unsubscribe=One-Click` — the whole pair, not a bare word.
fn list_headers(world: &World, email: &Email) -> Vec<(String, String)> {
    let scenario = world.meta.scenario_id.as_str();
    let human = email.sender.person.is_some();
    let (list_local, list_domain) = if human {
        email
            .to
            .iter()
            .find(|to| to.organization.is_some())
            .or_else(|| email.to.first())
            .map(|list| {
                let address = &list.address;
                match address.split_once('@') {
                    Some((local, domain)) => (local.to_string(), domain.to_string()),
                    None => (address.clone(), String::new()),
                }
            })
            .unwrap_or_else(|| ("list".to_string(), "lists.example".to_string()))
    } else {
        (
            "announce".to_string(),
            super::threading::sender_domain(&email.sender.address).to_string(),
        )
    };
    let list_id = format!("<{list_local}.{list_domain}>");
    let token = format!("{:016x}", stable_hash(&["unsub", scenario, &list_id]));
    let mailto_local = if human {
        format!("{list_local}-unsubscribe")
    } else {
        "unsubscribe".to_string()
    };
    let mut headers = vec![
        ("List-Id".to_string(), list_id.clone()),
        (
            "List-Unsubscribe".to_string(),
            format!(
                "<https://{list_domain}/unsubscribe?u={token}>, <mailto:{mailto_local}@{list_domain}>"
            ),
        ),
        (
            "List-Unsubscribe-Post".to_string(),
            "List-Unsubscribe=One-Click".to_string(),
        ),
    ];
    if human {
        headers.push(("Precedence".to_string(), "list".to_string()));
        let mailman2 = stable_hash(&["mailman-era", scenario, &list_id]).is_multiple_of(2);
        headers.push((
            "X-Mailman-Version".to_string(),
            if mailman2 {
                "2.1.39".to_string()
            } else {
                "3.3.5".to_string()
            },
        ));
        if mailman2 {
            headers.push((
                "X-BeenThere".to_string(),
                format!("{list_local}@{list_domain}"),
            ));
        }
    } else {
        headers.push(("Precedence".to_string(), "bulk".to_string()));
    }
    headers
}

fn auth_results_header(pass: bool) -> (String, String) {
    let verdict = if pass { "pass" } else { "fail" };
    (
        "Authentication-Results".to_string(),
        format!("{AUTHSERVID}; dkim={verdict}; dmarc={verdict}"),
    )
}

/// The ESP bounce address: deterministic pick of a fictional ESP and
/// one of the two conventional bounce-address forms, stable per org.
pub fn esp_envelope(scenario: &str, email: &Email) -> String {
    let org_domain = super::threading::sender_domain(&email.sender.address).to_string();
    let esp = ESP_TABLE
        [(stable_hash(&["esp-pick", scenario, &org_domain]) % ESP_TABLE.len() as u64) as usize];
    let sender_local = local_part(&email.sender.address);
    if stable_hash(&["esp-form", scenario, &org_domain]).is_multiple_of(2) {
        format!("{sender_local}@bounces.{esp}.example")
    } else {
        format!("bounces+{sender_local}@{esp}.example")
    }
}

/// The wrapped original of a DSN: the latest newsletter sent before
/// the bounce, preferring list-flagged issues (so List-Id survives
/// inside the embedded copy), never spam.
pub fn pick_wrapped<'a>(world: &'a World, dsn: &Email) -> Option<&'a Email> {
    let newsletters = |flagged_only: bool| {
        world
            .emails
            .iter()
            .filter(|candidate| {
                candidate.class == EmailClass::Newsletter
                    && !candidate.flags.spam
                    && candidate.date < dsn.date
                    && (!flagged_only || candidate.flags.is_mailing_list)
            })
            .max_by(|a, b| a.date.cmp(&b.date).then_with(|| a.id.cmp(&b.id)))
    };
    newsletters(true).or_else(|| newsletters(false))
}

/// The message/delivery-status part body (RFC 3462 §4): one
/// per-message block, one per-recipient block.
pub fn delivery_status_body(wrapped: &Email, mta_domain: &str) -> String {
    let recipient = wrapped
        .to
        .first()
        .map(|to| to.address.as_str())
        .unwrap_or_default();
    format!(
        "Reporting-MTA: dns; {mta_domain}\n\nFinal-Recipient: rfc822; {recipient}\nAction: failed\nStatus: 5.1.1\nDiagnostic-Code: smtp; 550 5.1.1 <{recipient}>: recipient address rejected: User unknown in local recipient table\n"
    )
}

/// Deterministic MIME boundary: `stable_hash(["boundary", scenario,
/// email, part-path])`, hex-encoded behind a conventional prefix.
pub fn boundary(scenario: &str, email_id: &str, path: &str) -> String {
    format!(
        "----=_Part_{:016x}",
        stable_hash(&["boundary", scenario, email_id, path])
    )
}

/// Deterministic filler payload of `size_kb` kilobytes.
pub fn attachment_payload(size_kb: u32) -> Vec<u8> {
    let pattern = b"attachment payload ";
    let total = size_kb as usize * 1024;
    let mut payload = Vec::with_capacity(total);
    while payload.len() < total {
        let take = (total - payload.len()).min(pattern.len());
        payload.extend_from_slice(&pattern[..take]);
    }
    payload
}

/// Identical reimplementation of generate::compile::mint_otp (private
/// there): the emission layer must regenerate the exact code the
/// generator baked into frozen bodies.
pub fn mint_otp(scenario_id: &str, email_id: &str, format: crate::schema::OtpFormat) -> String {
    let mut h = stable_hash(&[scenario_id, email_id]);
    match format {
        crate::schema::OtpFormat::Digits6 => format!("{:06}", h % 1_000_000),
        crate::schema::OtpFormat::Alnum8 => {
            let mut code = String::new();
            for _ in 0..8 {
                code.push(
                    NO_CONFUSION_ALPHABET[(h % NO_CONFUSION_ALPHABET.len() as u64) as usize]
                        as char,
                );
                h = h
                    .wrapping_mul(1099511628211)
                    .wrapping_add(0x9e3779b97f4a7c15);
            }
            code
        }
    }
}

/// The generator's anchor rule: the code must appear as a bare run,
/// not embedded in a longer alnum sequence.
pub fn otp_code_present(text: &str, code: &str, format: crate::schema::OtpFormat) -> bool {
    let extends_code = |c: char| match format {
        crate::schema::OtpFormat::Digits6 => c.is_ascii_digit(),
        crate::schema::OtpFormat::Alnum8 => c.is_ascii_alphanumeric(),
    };
    let mut rest = text;
    while let Some(at) = rest.find(code) {
        let before_ok = rest[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !extends_code(c));
        let after = &rest[at + code.len()..];
        let after_ok = after.chars().next().is_none_or(|c| !extends_code(c));
        if before_ok && after_ok {
            return true;
        }
        rest = &rest[at + 1..];
    }
    false
}
