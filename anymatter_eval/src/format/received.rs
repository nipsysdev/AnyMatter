//! The receiver layer wrapped around every message: Return-Path,
//! Delivered-To, the Received chain, and the receiving provider's
//! Authentication-Results. The receiving provider is the scenario's
//! authored brand (stable fictional default: `mx.northmail.example`,
//! submission host in the Gmail-derived line shapes, fictional
//! protection servers in the Exchange-derived shape); the field
//! grammar is real. Every choice is a stable hash over the scenario
//! and email — never the wall clock — and every IP comes from the
//! RFC 5737/3849 documentation ranges so no real host is ever
//! asserted.

use super::dates::rfc5322_date;
use super::emit::Mailbox;
use super::headers::{esp_pick, is_dsn};
use crate::generate::stable_hash;
use crate::schema::{Email, World, ZoneId};
use chrono::{DateTime, Utc};

const DEFAULT_PROVIDER: &str = "northmail";
const TLS13_NOTE: &str = "(version=TLS1_3 cipher=TLS_AES_256_GCM_SHA384 bits=256/256)";

/// The trace-layer hostnames of the scenario's receiving provider:
/// `mx.<brand>.example` for the receiver, `submission.<brand>.example`
/// for the owner's client-submission hop. The brand comes from world
/// meta when a scenario authors one, else the stable default.
pub struct ReceiverHosts {
    pub receiver: String,
    pub submission: String,
}

pub fn receiver_hosts(world: &World) -> ReceiverHosts {
    let brand = world
        .meta
        .mail_provider
        .as_deref()
        .unwrap_or(DEFAULT_PROVIDER);
    ReceiverHosts {
        receiver: format!("mx.{brand}.example"),
        submission: format!("submission.{brand}.example"),
    }
}

/// The headers stamped on or above the original message, in trace
/// order: Return-Path, Delivered-To, Received (newest first), then
/// the receiver's Authentication-Results.
pub struct TraceLayer {
    pub return_path: Option<String>,
    pub delivered_to: Option<String>,
    pub received: Vec<String>,
    pub auth_results: Option<String>,
}

impl TraceLayer {
    pub fn push_into(&self, message: &mut super::message::Message) {
        if let Some(return_path) = &self.return_path {
            message.raw_header("Return-Path", return_path);
        }
        if let Some(delivered_to) = &self.delivered_to {
            message.raw_header("Delivered-To", delivered_to);
        }
        for hop in &self.received {
            message.raw_header("Received", hop);
        }
        if let Some(auth_results) = &self.auth_results {
            message.raw_header("Authentication-Results", auth_results);
        }
    }
}

/// The home zone of an email's sender — the ONE rule the Date header
/// and the skeleton's sending windows share: a persona's organization
/// wins when they have one (mail is sent from the workplace), else
/// the persona's own zone; an org sender carries the org's zone;
/// everything else resolves to the dense local default.
pub fn sender_zone(world: &World, email: &Email) -> ZoneId {
    if let Some(person_id) = &email.sender.person {
        if let Some(person) = world.cast.people.iter().find(|p| &p.id == person_id) {
            if let Some(zone) = person
                .canonical
                .organization
                .as_deref()
                .and_then(|org_id| org_zone_opt(world, org_id))
            {
                return zone;
            }
            return ZoneId::resolve(person.zone);
        }
    }
    if let Some(zone) = email
        .sender
        .organization
        .as_deref()
        .and_then(|org_id| org_zone_opt(world, org_id))
    {
        return zone;
    }
    ZoneId::Montreal
}

/// Mint the trace layer for one message: the final envelope sender
/// (already resolved, override map included), and the mailbox it
/// lands in.
pub fn trace_for(
    world: &World,
    email: &Email,
    envelope_sender: &str,
    mailbox: Mailbox,
) -> TraceLayer {
    let scenario = world.meta.scenario_id.as_str();
    let hosts = receiver_hosts(world);
    if mailbox == Mailbox::Sent {
        // The stored copy of mail the owner sent: one client ->
        // submission hop, nothing else. No Return-Path, no
        // Delivered-To, no receiver verdicts.
        return TraceLayer {
            return_path: None,
            delivered_to: None,
            received: vec![submission_hop(&hosts, scenario, email)],
            auth_results: None,
        };
    }

    let mut received = chain_hops(world, email, scenario, &hosts);
    received.reverse();

    TraceLayer {
        return_path: Some(if is_dsn(email) {
            "<>".to_string()
        } else {
            format!("<{envelope_sender}>")
        }),
        delivered_to: delivered_to(world, email),
        received,
        auth_results: Some(receiver_auth_results(
            &hosts,
            scenario,
            email,
            envelope_sender,
        )),
    }
}

/// One hop per chain link, oldest first; the caller reverses to the
/// wire order (newest on top, RFC 5321 §4.4).
fn chain_hops(world: &World, email: &Email, scenario: &str, hosts: &ReceiverHosts) -> Vec<String> {
    let from_domain = super::threading::sender_domain(&email.sender.address).to_string();
    let mut stamps = hop_stamps(scenario, email);

    fn receiver_hop(
        from_host: &str,
        zone: ZoneId,
        stamps: &mut Vec<DateTime<Utc>>,
        scenario: &str,
        email: &Email,
        hosts: &ReceiverHosts,
    ) -> String {
        relay_line(
            from_host,
            &hosts.receiver,
            "ESMTPS",
            stamps,
            scenario,
            email,
            zone,
            hosts,
        )
    }

    if is_dsn(email) {
        // The remote party's mailer-daemon handed the bounce straight
        // to the receiver.
        return vec![receiver_hop(
            &format!("mail.{from_domain}"),
            ZoneId::Montreal,
            &mut stamps,
            scenario,
            email,
            hosts,
        )];
    }

    let esp_orgs = super::headers::esp_org_ids(world);
    let sender_org = email.sender.organization.as_deref();

    if email.flags.spam {
        // Phish leaves from unrelated infrastructure, not the
        // spoofed From domain.
        let token = format!("{:08x}", stable_hash(&["phish-relay", scenario, &email.id]));
        return vec![receiver_hop(
            &format!("out-{token}.mta-svc.example"),
            ZoneId::Montreal,
            &mut stamps,
            scenario,
            email,
            hosts,
        )];
    }

    if let Some(org_id) = sender_org {
        let org_domain = world
            .cast
            .organizations
            .iter()
            .find(|org| org.id == org_id)
            .map(|org| org.domain.clone())
            .unwrap_or_else(|| from_domain.clone());
        if esp_orgs.contains(org_id) {
            // ESP-fronted: originating MTA -> fictional ESP relay ->
            // receiver, with the relay matching the envelope split's
            // ESP pick.
            let esp = esp_pick(scenario, &org_domain);
            let esp_host = format!(
                "mta-gw{:02}.{esp}.example",
                1 + stable_hash(&["esp-gw", scenario, &org_domain]) % 90
            );
            let mut hops = vec![relay_line(
                &format!("mta1.{org_domain}"),
                &esp_host,
                "ESMTP",
                &mut stamps,
                scenario,
                email,
                ZoneId::Montreal,
                hosts,
            )];
            hops.push(receiver_hop(
                &esp_host,
                ZoneId::Montreal,
                &mut stamps,
                scenario,
                email,
                hosts,
            ));
            return hops;
        }
        if ms_org_id(world, scenario).as_deref() == Some(org_id) {
            // The one Exchange-derived cast member: the org's edge
            // protection server stamps the Frontend Transport hop,
            // then the receiver takes it.
            let edge = format!(
                "mx{:02}.protection.{org_domain}",
                1 + stable_hash(&["msx-edge", scenario, &org_domain]) % 90
            );
            let origin = format!("mail.{org_domain}");
            let id = microsoft_id(scenario, email);
            let stamp = rfc5322_date(stamps.pop().expect("first stamp"), org_zone(world, org_id));
            let mut hops = vec![format!(
                "from {origin} ({origin}. [{ip}]) by {edge} with Microsoft SMTP Server \
                 (version=TLS1_2, cipher=TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384) id {id} \
                 via Frontend Transport; {stamp}",
                ip = doc_ip(&origin)
            )];
            hops.push(receiver_hop(
                &edge,
                ZoneId::Montreal,
                &mut stamps,
                scenario,
                email,
                hosts,
            ));
            return hops;
        }
        return vec![receiver_hop(
            &format!("mail.{from_domain}"),
            org_zone(world, org_id),
            &mut stamps,
            scenario,
            email,
            hosts,
        )];
    }

    if email.flags.is_mailing_list {
        // A human post through a Mailman list: the poster's MTA hands
        // to the list server, which relays to the receiver.
        let list_domain = list_domain_of(email).unwrap_or_else(|| from_domain.clone());
        let sender_mta = format!("mail.{from_domain}");
        let list_mta = format!("mail.{list_domain}");
        let mut hops = vec![relay_line(
            &sender_mta,
            &list_mta,
            "ESMTP",
            &mut stamps,
            scenario,
            email,
            sender_zone(world, email),
            hosts,
        )];
        hops.push(receiver_hop(
            &list_mta,
            ZoneId::Montreal,
            &mut stamps,
            scenario,
            email,
            hosts,
        ));
        return hops;
    }

    vec![receiver_hop(
        &format!("mail.{from_domain}"),
        sender_zone(world, email),
        &mut stamps,
        scenario,
        email,
        hosts,
    )]
}

/// The Gmail-derived relay line both endpoint hops share; only the
/// receiver hop carries the TLS note.
#[allow(clippy::too_many_arguments)]
fn relay_line(
    from_host: &str,
    by_host: &str,
    with: &str,
    stamps: &mut Vec<DateTime<Utc>>,
    scenario: &str,
    email: &Email,
    zone: ZoneId,
    hosts: &ReceiverHosts,
) -> String {
    let instant = stamps.pop().expect("a stamp per hop");
    let token = smtp_token(scenario, email, by_host);
    let tls_note = if by_host == hosts.receiver {
        format!(" {TLS13_NOTE}")
    } else {
        String::new()
    };
    format!(
        "from {from_host} ({from_host}. [{ip}]) by {by_host} with {with} id {token}{tls_note}; {date}",
        ip = doc_ip(from_host),
        date = rfc5322_date(instant, zone)
    )
}

/// One stamp per hop, newest last: the send instant plus a 0-2s
/// deterministic delay per boundary.
fn hop_stamps(scenario: &str, email: &Email) -> Vec<DateTime<Utc>> {
    let hop_count = 3;
    let mut stamps = Vec::with_capacity(hop_count);
    let mut instant = email.date;
    for hop in 0..hop_count {
        let delay = stable_hash(&["hop-delay", scenario, &email.id, &hop.to_string()]) % 3;
        instant += chrono::Duration::seconds(delay as i64);
        stamps.push(instant);
    }
    stamps.reverse();
    stamps
}

/// The client -> submission hop on the owner's stored sent copy.
fn submission_hop(hosts: &ReceiverHosts, scenario: &str, email: &Email) -> String {
    let ip = doc_ip(&format!("owner-client-{scenario}"));
    let token = smtp_token(scenario, email, &hosts.submission);
    format!(
        "from [{ip}] by {} with ESMTPSA id {token} (authenticated); {date}",
        hosts.submission,
        date = rfc5322_date(email.date, ZoneId::Montreal)
    )
}

/// The receiver's verdict line. A null envelope (DSN bounce) carries
/// no MAIL FROM for SPF to evaluate, so RFC 7208 §2.4 records
/// `spf=none`; DKIM/DMARC still report on the daemon's own domain.
/// Phish fails all three; everything else passes.
fn receiver_auth_results(
    hosts: &ReceiverHosts,
    scenario: &str,
    email: &Email,
    envelope_sender: &str,
) -> String {
    let from_domain = super::threading::sender_domain(&email.sender.address);
    let verdict = if email.flags.spam { "fail" } else { "pass" };
    let spf = if is_dsn(email) { "none" } else { verdict };
    let selector = ["s1", "s2", "selector1", "selector2"]
        [(stable_hash(&["dkim-selector", scenario, from_domain]) % 4) as usize];
    let b_token = base64ish(stable_hash(&["dkim-b", scenario, &email.id]), 24);
    format!(
        "{}; spf={spf} smtp.mailfrom=<{envelope_sender}>; dkim={verdict} \
         header.d={from_domain} header.s={selector} header.b={b_token}; dmarc={verdict} \
         (p=NONE) header.from={from_domain}",
        hosts.receiver
    )
}

/// The mailbox owner's address as the receiver recorded delivery for:
/// her participant surface on this email when present, else her
/// first registered address. When neither resolves there is nothing
/// truthful to assert, so the header is omitted rather than stamped
/// empty.
fn delivered_to(world: &World, email: &Email) -> Option<String> {
    let owner = world.owner_person_id()?;
    email
        .to
        .iter()
        .chain(email.cc.iter())
        .find(|participant| participant.person.as_deref() == Some(owner))
        .map(|participant| participant.address.clone())
        .or_else(|| {
            world
                .cast
                .people
                .iter()
                .find(|person| person.id == owner)
                .and_then(|person| person.addresses.first().cloned())
        })
}

/// The one org cast member whose outbound mail carries the
/// Exchange-derived protection-server chain, excluding ESP-fronted
/// orgs (their chain is the ESP relay instead).
pub fn ms_org_id(world: &World, scenario: &str) -> Option<String> {
    let esp_orgs = super::headers::esp_org_ids(world);
    let mut senders: Vec<&str> = world
        .emails
        .iter()
        .filter_map(|email| email.sender.organization.as_deref())
        .filter(|org_id| !esp_orgs.contains(*org_id))
        .collect();
    senders.sort_unstable();
    senders.dedup();
    if senders.is_empty() {
        return None;
    }
    let pick = (stable_hash(&["msx-org", scenario]) % senders.len() as u64) as usize;
    senders.into_iter().nth(pick).map(str::to_string)
}

fn org_zone_opt(world: &World, org_id: &str) -> Option<ZoneId> {
    world
        .cast
        .organizations
        .iter()
        .find(|org| org.id == org_id)
        .and_then(|org| org.zone)
}

fn org_zone(world: &World, org_id: &str) -> ZoneId {
    ZoneId::resolve(org_zone_opt(world, org_id))
}

fn list_domain_of(email: &Email) -> Option<String> {
    let list = email
        .to
        .iter()
        .find(|to| to.organization.is_some())
        .or_else(|| email.to.first())?;
    Some(
        list.address
            .rsplit_once('@')
            .map(|(_, domain)| domain.to_string())
            .unwrap_or_else(|| list.address.clone()),
    )
}

/// A documentation IP stable per host: 15% IPv6 out of 2001:db8::
/// (compressed `2001:db8:<g>::<h>` form), the rest one host octet
/// inside the three RFC 5737 /24 ranges.
fn doc_ip(host: &str) -> String {
    let hash = stable_hash(&["doc-ip", host]);
    if hash % 20 < 3 {
        let group = 1 + (hash >> 8) % 0x9ffe;
        let host_part = 1 + (hash >> 24) % 0x9ffe;
        format!("[2001:db8:{group:x}::{host_part:x}]")
    } else {
        let subnet = ["203.0.113", "198.51.100", "192.0.2"][((hash >> 4) % 3) as usize];
        format!("{subnet}.{}", 1 + (hash >> 8) % 254)
    }
}

/// A Gmail-style ESMTP id: lowercase alphanumeric, dot, two digits.
fn smtp_token(scenario: &str, email: &Email, host: &str) -> String {
    let hash = stable_hash(&["smtp-id", scenario, &email.id, host]);
    let alphabet = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut token = String::new();
    for index in 0..16 {
        let byte = (hash >> (index % 16)) ^ (hash.wrapping_mul(index + 1) >> 3);
        token.push(alphabet[(byte % 36) as usize] as char);
    }
    format!("{token}.{}", 10 + hash % 90)
}

/// The Exchange build id on the protection hop: `15.20.x.y`.
fn microsoft_id(scenario: &str, email: &Email) -> String {
    let hash = stable_hash(&["msx-id", scenario, &email.id]);
    format!("15.20.{}.{}", 1000 + hash % 9000, 10 + (hash >> 16) % 90)
}

/// Deterministic base64-alphabet filler for DKIM b= fragments.
fn base64ish(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut stream = seed;
    (0..len)
        .map(|_| {
            stream = stream
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ALPHABET[((stream >> 33) % 64) as usize] as char
        })
        .collect()
}
