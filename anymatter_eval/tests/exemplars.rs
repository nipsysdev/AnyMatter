//! Contract for the exemplar pack (story #91): every file under
//! exemplars/ is a self-describing, prompt-safe reference email.
//! Provenance must be recorded in X-AnyMatter-Exemplar-* headers,
//! safe-usage must be one of the three legal modes, and no real
//! address or URL domain may appear anywhere in a file — exemplars
//! are injected into generation prompts, so a single real domain is
//! a PII leak, not a style issue.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Floors are pinned to the shipped inventory: any deletion from a
/// type must be a deliberate decision that updates this table.
const EXPECTED_TYPES: &[(&str, usize)] = &[
    ("spam", 10),
    ("phishing", 6),
    ("mailing_list", 5),
    ("transactional", 6),
    ("calendar", 6),
    ("notification", 6),
    ("otp", 13),
    ("personal", 12),
];

const LEGAL_MODES: &[&str] = &["verbatim", "anonymized", "structure-only"];

const PROVENANCE_HEADERS: &[&str] = &[
    "x-anymatter-exemplar-type",
    "x-anymatter-exemplar-source",
    "x-anymatter-exemplar-license",
    "x-anymatter-exemplar-safe-usage",
    "x-anymatter-exemplar-notes",
];

const CORE_HEADERS: &[&str] = &["from", "to", "date", "subject", "message-id"];

/// Domain labels that mark a whitespace token as domain-like; such
/// tokens must then resolve to a fictional domain. Curated to the
/// common TLDs a mined exemplar would carry, so dotted filenames
/// ("pdf.zip") and decimals stay out of scope.
const REAL_TLDS: &[&str] = &[
    "com", "net", "org", "io", "co", "fr", "ca", "de", "eu", "uk", "info", "biz", "xyz", "app",
    "dev", "tv", "cc", "ru", "cn", "nl", "it", "es", "se", "ch", "at", "be", "pl", "au", "jp",
    "br", "us", "store", "shop", "online", "site", "live", "me", "ai", "in", "is", "to", "no",
    "fi", "dk", "pro", "edu", "gov", "ly", "sh", "gg", "cloud", "tech", "link", "zone", "email",
    "design", "tools",
];

struct Exemplar {
    path: PathBuf,
    type_dir: String,
    headers: BTreeMap<String, String>,
    body: String,
    content: String,
}

fn exemplar_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("exemplars")
}

fn fictional_domain(domain: &str) -> bool {
    let d = domain
        .trim()
        .trim_end_matches(['.', '>', ')', ',', ';', ':', '"', '\''])
        .to_ascii_lowercase();
    d == "example.com"
        || d == "example.net"
        || d == "example.org"
        || d.ends_with(".example")
        || d.ends_with(".example.com")
        || d.ends_with(".test")
        || d.ends_with(".invalid")
        || d.ends_with(".localhost")
}

fn is_local_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._%+-".contains(c)
}

fn is_host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || ".-".contains(c)
}

fn is_domain_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || ".-_".contains(c)
}

/// Domains of every token that reads as local@domain — addresses in
/// headers, mailto: links, and userinfo URLs all land here because
/// the walk from '@' stops at ':' on the left and non-host chars on
/// the right.
fn address_domains(content: &str) -> Vec<String> {
    let chars: Vec<char> = content.chars().collect();
    let mut found = Vec::new();
    for (idx, &c) in chars.iter().enumerate() {
        if c != '@' || idx == 0 || idx + 1 >= chars.len() {
            continue;
        }
        let mut start = idx;
        while start > 0 && is_local_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = idx + 1;
        while end < chars.len() && is_host_char(chars[end]) {
            end += 1;
        }
        if start == idx || end == idx + 1 {
            continue;
        }
        let domain: String = chars[idx + 1..end].iter().collect();
        if domain.contains('.') {
            found.push(domain);
        }
    }
    found
}

/// Hosts of every http(s) URL, with userinfo and port stripped —
/// the credentials-in-URL phish trick must still expose its host.
fn url_hosts(content: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut rest = content;
    while let Some(pos) = rest.find("://") {
        rest = &rest[pos + 3..];
        let auth_end = rest
            .find(|c: char| c == '/' || c.is_whitespace() || "\"'<>)]}".contains(c))
            .unwrap_or(rest.len());
        let authority = &rest[..auth_end];
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        // Dotless fragments aren't registrable domains — the spaced/
        // broken-URL phishing tell ("https://paxcoin. example/")
        // survives the scan on purpose.
        if host.contains('.') {
            hosts.push(host.to_string());
        }
    }
    hosts
}

/// Whitespace tokens shaped like a domain whose last label is a real
/// TLD — "billing.example.com" passes the later fictional check,
/// "billing.acme.com" does not.
fn bare_real_tld_domains(content: &str) -> Vec<String> {
    content
        .split_whitespace()
        .filter_map(|raw| {
            let token = raw.trim_matches(|c: char| !is_domain_token_char(c));
            let lower = token.to_ascii_lowercase();
            if !lower.chars().all(is_domain_token_char) || !lower.contains('.') {
                return None;
            }
            let last = lower.rsplit('.').next()?;
            REAL_TLDS.contains(&last).then_some(lower)
        })
        .collect()
}

fn split_head_body(content: &str) -> (&str, &str) {
    // Calendar parts carry CRLF; hand-written files are usually LF —
    // accept either, splitting at whichever blank line comes first.
    let split = [
        content.find("\r\n\r\n").map(|p| (p, 4)),
        content.find("\n\n").map(|p| (p, 2)),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|(pos, _)| *pos);
    match split {
        Some((pos, len)) => (&content[..pos], &content[pos + len..]),
        None => (content, ""),
    }
}

/// The message with provenance header lines (and their folded
/// continuations) removed from the HEADER BLOCK only. Provenance
/// must quote real upstream URLs for traceability, but those lines
/// are stripped before prompt injection — the PII scans police the
/// injectable payload. Body lines are never exempt, so a body line
/// posing as a provenance header cannot hide from the scan.
fn prompt_payload(content: &str) -> String {
    let (head, body) = split_head_body(content);
    let mut kept = Vec::new();
    let mut skipping = false;
    for line in head.lines() {
        let is_provenance = line
            .to_ascii_lowercase()
            .starts_with("x-anymatter-exemplar-");
        let is_continuation = skipping && (line.starts_with(' ') || line.starts_with('\t'));
        if is_provenance || is_continuation {
            skipping = true;
            continue;
        }
        skipping = false;
        kept.push(line);
    }
    format!("{}\n\n{}", kept.join("\n"), body)
}

fn parse_message(content: &str, path: &Path) -> (BTreeMap<String, String>, String) {
    let (head, body) = split_head_body(content);
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    let mut last_name = String::new();
    for line in head.lines() {
        if let Some(value) = line.strip_prefix([' ', '\t']) {
            if let Some(existing) = headers.get_mut(&last_name) {
                existing.push(' ');
                existing.push_str(value.trim());
            }
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        last_name = name.trim().to_ascii_lowercase();
        headers.insert(last_name.clone(), value.trim().to_string());
    }
    assert!(
        !headers.is_empty(),
        "{}: no header block before blank line",
        path.display()
    );
    (headers, body.to_string())
}

fn load_all() -> Vec<Exemplar> {
    let root = exemplar_root();
    assert!(root.is_dir(), "exemplar pack missing: {}", root.display());
    let type_names: Vec<&str> = EXPECTED_TYPES.iter().map(|(t, _)| *t).collect();

    let mut errors = Vec::new();
    let mut exemplars = Vec::new();
    for entry in fs::read_dir(&root).expect("read exemplars dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "README.md" {
            continue;
        }
        let path = entry.path();
        if !type_names.contains(&name.as_str()) {
            errors.push(format!("unknown type directory: {}", path.display()));
            continue;
        }
        for file in fs::read_dir(&path).expect("read type dir") {
            let file = file.expect("dir entry");
            let fname = file.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') {
                continue;
            }
            if !fname.ends_with(".eml") {
                errors.push(format!("non-eml file in pack: {}", file.path().display()));
                continue;
            }
            let content = fs::read_to_string(file.path())
                .unwrap_or_else(|e| panic!("{}: not valid UTF-8 ({e})", file.path().display()));
            let (headers, body) = parse_message(&content, &file.path());
            exemplars.push(Exemplar {
                path: file.path(),
                type_dir: name.clone(),
                headers,
                body,
                content,
            });
        }
    }
    assert!(
        errors.is_empty(),
        "exemplar pack shape errors:\n{}",
        errors.join("\n")
    );
    exemplars
}

#[test]
fn every_exemplar_carries_provenance_headers() {
    let problems: Vec<String> = load_all()
        .iter()
        .flat_map(|e| {
            PROVENANCE_HEADERS
                .iter()
                .copied()
                .filter(|h| e.headers.get(*h).is_none_or(|v| v.is_empty()))
                .map(|h| format!("{}: missing {}", e.path.display(), h))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn safe_usage_modes_are_legal() {
    let problems: Vec<String> = load_all()
        .iter()
        .filter_map(|e| {
            let mode = e.headers.get("x-anymatter-exemplar-safe-usage")?;
            if LEGAL_MODES.contains(&mode.as_str()) {
                None
            } else {
                Some(format!("{}: illegal mode {mode:?}", e.path.display()))
            }
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn type_headers_match_their_directory() {
    let problems: Vec<String> = load_all()
        .iter()
        .filter_map(|e| {
            let declared = e.headers.get("x-anymatter-exemplar-type")?;
            (declared != &e.type_dir).then(|| {
                format!(
                    "{}: says {declared}, lives in {}",
                    e.path.display(),
                    e.type_dir
                )
            })
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn core_headers_present() {
    let problems: Vec<String> = load_all()
        .iter()
        .flat_map(|e| {
            CORE_HEADERS
                .iter()
                .copied()
                .filter(|h| e.headers.get(*h).is_none_or(|v| v.is_empty()))
                .map(|h| format!("{}: missing {}", e.path.display(), h))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn bodies_stay_readable_not_encoded() {
    let problems: Vec<String> = load_all()
        .iter()
        .filter_map(|e| {
            let cte = e.headers.get("content-transfer-encoding")?;
            if matches!(cte.as_str(), "7bit" | "8bit" | "binary") {
                None
            } else {
                Some(format!("{}: opaque encoding {cte:?}", e.path.display()))
            }
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn no_real_email_domains_anywhere() {
    let problems: Vec<String> = load_all()
        .iter()
        .flat_map(|e| {
            address_domains(&prompt_payload(&e.content))
                .iter()
                .filter(|d| !fictional_domain(d))
                .map(|d| format!("{}: real address domain {d}", e.path.display()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn no_real_url_hosts_anywhere() {
    let problems: Vec<String> = load_all()
        .iter()
        .flat_map(|e| {
            url_hosts(&prompt_payload(&e.content))
                .iter()
                .filter(|h| !fictional_domain(h))
                .map(|h| format!("{}: real URL host {h}", e.path.display()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn no_real_bare_domains_anywhere() {
    let problems: Vec<String> = load_all()
        .iter()
        .flat_map(|e| {
            bare_real_tld_domains(&prompt_payload(&e.content))
                .iter()
                .filter(|d| !fictional_domain(d))
                .map(|d| format!("{}: real domain token {d}", e.path.display()))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn per_type_counts_meet_floors() {
    let exemplars = load_all();
    for (type_dir, floor) in EXPECTED_TYPES {
        let count = exemplars.iter().filter(|e| &e.type_dir == type_dir).count();
        assert!(
            count >= *floor,
            "type {type_dir}: {count} exemplars < floor {floor}"
        );
    }
}

/// Files citing the real-correspondence corpora must declare the
/// anonymized transformation — a mined source shipping "verbatim"
/// would leak its originals straight into prompts.
#[test]
fn mined_sources_must_be_anonymized() {
    const MINED_HOSTS: &[&str] = &["monkey.org", "spamassassin", "apache.org"];
    let problems: Vec<String> = load_all()
        .iter()
        .filter_map(|e| {
            let source = e.headers.get("x-anymatter-exemplar-source")?;
            let mode = e.headers.get("x-anymatter-exemplar-safe-usage")?;
            let mined = MINED_HOSTS.iter().any(|h| source.contains(h));
            (mined && mode != "anonymized").then(|| {
                format!(
                    "{}: mined source {source:?} shipped {mode:?}",
                    e.path.display()
                )
            })
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn notification_pack_contains_same_sender_trio() {
    let mut senders: BTreeMap<String, u32> = BTreeMap::new();
    for e in load_all().iter().filter(|e| e.type_dir == "notification") {
        if let Some(from) = e.headers.get("from") {
            *senders.entry(from.clone()).or_default() += 1;
        }
    }
    assert!(
        senders.values().any(|count| *count >= 3),
        "no notifications@ sender with 3+ exemplars: {senders:?}"
    );
}

#[test]
fn otp_bodies_stay_short() {
    let problems: Vec<String> = load_all()
        .iter()
        .filter(|e| e.type_dir == "otp")
        .filter_map(|e| {
            let words = e.body.split_whitespace().count();
            (words > 75).then(|| format!("{}: {words} body words", e.path.display()))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
