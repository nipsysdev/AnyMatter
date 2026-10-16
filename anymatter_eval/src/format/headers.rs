//! The per-type header matrix: (Email, World) -> extra headers, MIME
//! body shape, and envelope sender. Keys on observable world truth
//! only — class, flags, sender kind, org address shape — never on
//! notes. One locked decision per header family, fixture-tested in
//! tests/format_headers.rs.

use crate::generate::stable_hash;
use crate::schema::{CalendarMethod, DsnFacts, Email, EmailClass, HtmlShapeCharset, World};
use std::collections::BTreeSet;

/// Fictional ESP names an envelope split can pick from.
const ESP_TABLE: [&str; 3] = ["postgrid", "relayhaus", "mailspan"];
/// The Postfix-conventional DSN subject line.
const DSN_SUBJECT: &str = "Undelivered Mail Returned to Sender";
/// The Postfix-conventional DSN subject line.
pub fn dsn_subject() -> &'static str {
    DSN_SUBJECT
}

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
    /// Two-format mail: multipart/alternative over the composed plain
    /// text and an authored HTML rendering.
    HtmlAlternative {
        html: String,
        charset: HtmlShapeCharset,
    },
    /// A single text/html part, no multipart.
    HtmlOnly {
        html: String,
        charset: HtmlShapeCharset,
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
    is_dsn_addr(&email.sender.address)
}

/// The daemon-bounce predicate over a bare address: the local part is
/// the mailer-daemon convention, case-insensitively. The single
/// definition shared by the header matrix and the Message-ID mint.
pub fn is_dsn_addr(from_addr: &str) -> bool {
    local_part(from_addr).eq_ignore_ascii_case("mailer-daemon")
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
        // The world's daemon address verbatim on the wire and in the
        // envelope: the manifest stores the same form, so a harness
        // comparing extracted From to ground truth matches exactly.
        // Return-Path lives in the receiver trace layer.
        return MailPlan {
            extra_headers: vec![("Auto-Submitted".into(), "auto-replied".into())],
            envelope: Envelope::Daemon(email.sender.address.clone()),
            subject: SubjectRule::DsnFixed,
            shape: email
                .dsn
                .as_ref()
                .map(|facts| BodyShape::DsnReport {
                    wrapped: facts.wrapped_sent.clone(),
                })
                .or_else(|| {
                    pick_wrapped(world, email).map(|wrapped| BodyShape::DsnReport {
                        wrapped: wrapped.id.clone(),
                    })
                })
                .unwrap_or(BodyShape::Plain),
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
        envelope = Envelope::Esp(bounce);
        // ESP-sent transactional mail carries a marketing footer: the
        // list-unsubscribe machinery screams newsletter while the truth
        // stays transactional. That trap is the point. list_headers
        // brings Precedence: bulk with it.
        if email.class == EmailClass::Transactional && !email.flags.is_mailing_list {
            headers.extend(list_headers(world, email));
        }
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
/// X-BeenThere) and carry a MAIL-ONLY List-Unsubscribe — real Mailman
/// never emits List-Unsubscribe-Post, so the RFC 8058 pair appears
/// only on ESP-fronted bulk mail, whose web entry varies per sender
/// family. The RFC 8058 value is exactly `List-Unsubscribe=One-Click`
/// — the whole pair, not a bare word.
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
    let mut headers = vec![
        ("List-Id".to_string(), list_id.clone()),
        (
            "List-Unsubscribe".to_string(),
            unsubscribe_entry(world, email, scenario, &list_id, &list_domain),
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
        headers.push((
            "List-Unsubscribe-Post".to_string(),
            "List-Unsubscribe=One-Click".to_string(),
        ));
        headers.push(("Precedence".to_string(), "bulk".to_string()));
    }
    headers
}

/// The List-Unsubscribe entry for org-sent bulk mail: the mailto pair
/// plus one per-sender-family web form — a plain `/u/` path, a
/// click-tracking proxy, or the ESP-operated bank's preference
/// center. Human Mailman lists get the mailto-only entry.
fn unsubscribe_entry(
    world: &World,
    email: &Email,
    scenario: &str,
    list_id: &str,
    list_domain: &str,
) -> String {
    let mailto = format!("<mailto:unsubscribe@{list_domain}>");
    if email.sender.person.is_some() {
        return format!(
            "<mailto:{}-unsubscribe@{list_domain}>",
            list_local_of(list_id)
        );
    }
    let org_is_esp = email
        .sender
        .organization
        .as_deref()
        .is_some_and(|org| esp_org_ids(world).contains(org));
    let web = if org_is_esp {
        format!(
            "https://{list_domain}/communications/preferences?cid={:016x}",
            stable_hash(&["unsub-cid", scenario, list_domain])
        )
    } else if stable_hash(&["unsub-family", scenario, list_domain]).is_multiple_of(2) {
        format!(
            "https://{list_domain}/u/{}",
            base64_urlish(stable_hash(&["unsub-u", scenario, list_id]))
        )
    } else {
        format!(
            "https://links.{list_domain}/wf/click?upn={}",
            base64_urlish(stable_hash(&["unsub-upn", scenario, list_id]))
        )
    };
    format!("{web}, {mailto}")
}

fn list_local_of(list_id: &str) -> &str {
    list_id
        .trim_start_matches('<')
        .split('.')
        .next()
        .unwrap_or("list")
}

/// URL-safe token filler for unsubscribe paths.
fn base64_urlish(seed: u64) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut stream = seed;
    (0..22)
        .map(|_| {
            stream = stream
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ALPHABET[((stream >> 33) % 64) as usize] as char
        })
        .collect()
}

/// The ESP bounce address: deterministic pick of a fictional ESP and
/// one of the two conventional bounce-address forms, stable per org.
pub fn esp_envelope(scenario: &str, email: &Email) -> String {
    let org_domain = super::threading::sender_domain(&email.sender.address).to_string();
    let esp = esp_pick(scenario, &org_domain);
    let sender_local = local_part(&email.sender.address);
    if stable_hash(&["esp-form", scenario, &org_domain]).is_multiple_of(2) {
        format!("{sender_local}@bounces.{esp}.example")
    } else {
        format!("bounces+{sender_local}@{esp}.example")
    }
}

/// The fictional ESP fronting an org — the one pick the envelope
/// split, the Received relay hop, and the unsub URL family share.
pub fn esp_pick(scenario: &str, org_domain: &str) -> &'static str {
    ESP_TABLE[(stable_hash(&["esp-pick", scenario, org_domain]) % ESP_TABLE.len() as u64) as usize]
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
/// per-message block, one per-recipient block. With DSN facts the
/// failed party, status, and diagnostic come from world truth; the
/// legacy path (pre-geography worlds) reports the wrapped copy's
/// first recipient with the classic unknown-user code.
pub fn delivery_status_body(wrapped: &Email, mta_domain: &str, dsn: Option<&DsnFacts>) -> String {
    let Some(dsn) = dsn else {
        let recipient = wrapped
            .to
            .first()
            .map(|to| to.address.as_str())
            .unwrap_or_default();
        return format!(
            "Reporting-MTA: dns; {mta_domain}\n\nFinal-Recipient: rfc822; {recipient}\nAction: failed\nStatus: 5.1.1\nDiagnostic-Code: smtp; 550 5.1.1 <{recipient}>: recipient address rejected: User unknown in local recipient table\n"
        );
    };
    format!(
        "Reporting-MTA: dns; {mta_domain}\n\nFinal-Recipient: rfc822; {}\nAction: failed\nStatus: {}\nDiagnostic-Code: smtp; {}\n",
        dsn.final_recipient,
        dsn.status_code,
        diagnostic_code(&dsn.status_code, &dsn.final_recipient)
    )
}

/// The SMTP diagnostic line paired with each RFC 3463 status. The
/// 5.1.2 wording keeps "timed out" — the generate layer's failure
/// prose matches on it.
fn diagnostic_code(status_code: &str, recipient: &str) -> String {
    match status_code {
        "5.1.1" => format!("550 5.1.1 <{recipient}>: recipient address rejected: User unknown"),
        "5.2.2" => format!("550 5.2.2 <{recipient}>: mailbox is full"),
        "5.1.2" => format!("550 5.1.2 <{recipient}>: delivery to the remote server timed out"),
        other => format!("550 {other} <{recipient}>: delivery permanently failed"),
    }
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
