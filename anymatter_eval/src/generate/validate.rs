use super::compile;
use super::spec::{
    gen_error, gen_warn, Anchor, BodyEnvelope, EmailJob, GenFinding, ParticipantRole, Severity,
    META_TERMS, META_TERMS_CASE_SENSITIVE,
};
use crate::schema::{Email, EmailClass, Language, OtpFormat, OtpPlacement};
use chrono::{Datelike, NaiveDate};

const FRENCH_STOPWORDS: &[&str] = &[
    "le",
    "la",
    "les",
    "je",
    "nous",
    "vous",
    "est",
    "pour",
    "avec",
    "chez",
    "bonjour",
    "moi",
    "aussi",
    "alors",
    "merci",
    "cordialement",
    "ça",
    "très",
    "bien",
    "oui",
    "non",
];
const SUBJECT_MAX_CHARS: usize = 120;
/// Word-band tolerance shared with corpus's length floor so the two
/// agree on what "in band" means.
pub(crate) const STYLE_TOLERANCE: f64 = 0.25;
const FRENCH_MIN_HITS: usize = 3;
const GREETING_WORDS: &[&str] = &["hi", "hello", "hey", "dear", "bonjour"];
const SIGNOFF_WORDS: &[&str] = &["best", "thanks", "cheers", "regards", "sincerely"];

/// Check one generated envelope against its spec card. Pure: no LLM, no
/// filesystem; findings arrive in fixed check order.
pub fn validate_email(job: &EmailJob, envelope: &BodyEnvelope) -> Vec<GenFinding> {
    let mut findings = Vec::new();
    anchor_presence(job, envelope, &mut findings);
    forbidden_scan(job, envelope, &mut findings);
    meta_scan(envelope, &mut findings);
    subject_pinned_check(job, envelope, &mut findings);
    iso_date_scan(job, envelope, &mut findings);
    cold_shape_scan(job, envelope, &mut findings);
    newsletter_scan(job, envelope, &mut findings);
    envelope_shape(&job.email, envelope, &mut findings);
    language_check(&job.email, envelope, &mut findings);
    style_check(&job.email, envelope, &mut findings);
    findings
}

fn whole_text(envelope: &BodyEnvelope) -> String {
    match &envelope.signature {
        Some(signature) => format!("{}\n{}\n{}", envelope.subject, envelope.body, signature),
        None => format!("{}\n{}", envelope.subject, envelope.body),
    }
}

fn anchor_presence(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let text = whole_text(envelope);
    for anchor in &job.spec.required {
        match anchor {
            Anchor::Value { key, thread, exact } => {
                if !value_present(&text, exact, job.email.class.is_automated()) {
                    let message = match NaiveDate::parse_from_str(exact, "%Y-%m-%d") {
                        Ok(date) if !job.email.class.is_automated() => format!(
                            "the draft never writes the {key} date '{exact}' as words; write it in prose like '{}'",
                            prose_dates(date).first().cloned().unwrap_or_default()
                        ),
                        _ => format!(
                            "the draft never states the exact value '{exact}' for {thread}/{key}; write the string verbatim"
                        ),
                    };
                    findings.push(gen_error(
                        "anchor-value",
                        format!("{}/{}/{}", job.spec.email_id, thread, key),
                        message,
                    ));
                }
            }
            Anchor::EventDate { event_id, date } => {
                let automated = job.email.class.is_automated();
                let present = if automated {
                    date_present(&text, *date)
                } else {
                    prose_dates(*date)
                        .iter()
                        .any(|form| term_present(&text, form, true))
                };
                if !present {
                    let message = if automated {
                        format!(
                            "the date of {event_id} ({date}) never appears; use the ISO form '{date}' or a prose form like '{}'",
                            prose_dates(*date).first().cloned().unwrap_or_default()
                        )
                    } else {
                        format!(
                            "the date of {event_id} ({date}) never appears; write it as words like '{}' — ISO digits are banned in human prose",
                            prose_dates(*date).first().cloned().unwrap_or_default()
                        )
                    };
                    findings.push(gen_error(
                        "anchor-event-date",
                        format!("{}/{}", job.spec.email_id, event_id),
                        message,
                    ));
                }
            }
            Anchor::OtpCode { code } => {
                let placement = job
                    .spec
                    .otp
                    .as_ref()
                    .map(|directive| directive.placement)
                    .unwrap_or(OtpPlacement::Body);
                let format = job
                    .spec
                    .otp
                    .as_ref()
                    .map(|directive| directive.format)
                    .unwrap_or(OtpFormat::Digits6);
                let target = match placement {
                    OtpPlacement::Subject => envelope.subject.as_str(),
                    OtpPlacement::Body => envelope.body.as_str(),
                };
                if !otp_code_present(target, code, format) {
                    findings.push(gen_error(
                        "anchor-otp",
                        job.spec.email_id.clone(),
                        format!(
                            "the OTP code '{code}' is missing or embedded in a longer run in the {placement_word}; place the bare code there",
                            placement_word = placement_word(placement)
                        ),
                    ));
                }
            }
            Anchor::AttachmentName { filename } => {
                if !term_present(&text, filename, true) {
                    findings.push(gen_error(
                        "anchor-attachment",
                        format!("{}/{}", job.spec.email_id, filename),
                        format!(
                            "the attachment '{filename}' is never referenced; mention it by exact filename"
                        ),
                    ));
                }
            }
            Anchor::Mention {
                entity_id,
                accepted_forms,
            } => {
                if !accepted_forms
                    .iter()
                    .any(|form| term_present(&text, form, true))
                {
                    findings.push(gen_error(
                        "anchor-mention",
                        format!("{}/{}", job.spec.email_id, entity_id),
                        format!(
                            "the mentioned entity {entity_id} never appears; use one of its accepted forms: {}",
                            accepted_forms.join(", ")
                        ),
                    ));
                }
            }
        }
    }
    for directive in &job.spec.aliases {
        if directive.distinctive && !term_present(&text, &directive.display, true) {
            let severity = match directive.role {
                ParticipantRole::Sender | ParticipantRole::To => Severity::Error,
                ParticipantRole::Cc | ParticipantRole::ReplyTo => Severity::Warn,
            };
            findings.push(GenFinding {
                severity,
                check: "alias-required",
                target: format!("{}/{}", job.spec.email_id, directive.entity_id),
                message: format!(
                    "the {} {} is never named in the draft; use the exact form '{}' at least once",
                    directive.role.as_str(),
                    directive.entity_id,
                    directive.display
                ),
            });
        }
    }
}

fn placement_word(placement: OtpPlacement) -> &'static str {
    match placement {
        OtpPlacement::Subject => "subject line",
        OtpPlacement::Body => "body",
    }
}

fn forbidden_scan(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let text = mask_pinned_displays(job, &whole_text(envelope));
    for forbidden in &job.spec.forbidden_aliases {
        if term_present(&text, &forbidden.surface, true) {
            let required = job
                .spec
                .aliases
                .iter()
                .find(|directive| directive.entity_id == forbidden.entity_id)
                .map(|directive| directive.display.as_str())
                .unwrap_or("no form of this entity");
            findings.push(gen_error(
                "forbidden-alias",
                format!("{}/{}", job.spec.email_id, forbidden.entity_id),
                format!(
                    "the draft uses '{}', forbidden here ({}); replace it with '{}'",
                    forbidden.surface,
                    forbidden.reason.as_str(),
                    required
                ),
            ));
        }
    }
    for anchor in &job.spec.forbidden {
        match anchor {
            Anchor::Value { key, thread, exact } => {
                let present = match NaiveDate::parse_from_str(exact, "%Y-%m-%d") {
                    Ok(date) => {
                        term_present(&text, exact, true)
                            || forbidden_date_forms(date)
                                .iter()
                                .any(|form| term_present(&text, form, true))
                    }
                    Err(_) => term_present(&text, exact, true),
                };
                if present {
                    findings.push(gen_error(
                        "forbidden-value",
                        format!("{}/{}/{}", job.spec.email_id, thread, key),
                        format!(
                            "the draft reveals '{exact}', a future value of {thread}/{key}; it must not appear yet"
                        ),
                    ));
                }
            }
            Anchor::EventDate { event_id, date } => {
                let iso = date.to_string();
                let present = term_present(&text, &iso, true)
                    || forbidden_date_forms(*date)
                        .iter()
                        .any(|form| term_present(&text, form, true));
                if present {
                    findings.push(gen_error(
                        "forbidden-event-date",
                        format!("{}/{}", job.spec.email_id, event_id),
                        format!(
                            "the draft reveals the post-horizon date of {event_id} ({date}); events after the email date must not appear"
                        ),
                    ));
                }
            }
            _ => {}
        }
    }
}

fn meta_scan(envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let text = whole_text(envelope);
    for term in META_TERMS {
        if term_present(&text, term, true) {
            findings.push(gen_error(
                "meta-leak",
                term.to_string(),
                format!(
                    "the draft leaks the term '{term}' — synthetic-world vocabulary; rewrite the sentence as ordinary email language"
                ),
            ));
        }
    }
    for term in META_TERMS_CASE_SENSITIVE {
        if term_present(&text, term, false) {
            findings.push(gen_error(
                "meta-leak",
                term.to_string(),
                format!(
                    "the draft leaks the term '{term}' — synthetic-world vocabulary; rewrite the sentence as ordinary email language"
                ),
            ));
        }
    }
}

fn subject_pinned_check(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let Some(pinned) = job.spec.subject_pinned.as_deref() else {
        return;
    };
    let subject = envelope.subject.trim();
    let mut rest = subject;
    if job.spec.position_in_thread > 0 {
        // Stop stripping as soon as the pinned subject is reached: the
        // pin itself may start with "RE:".
        while rest != pinned {
            match strip_reply_prefix(rest) {
                Some(tail) => rest = tail,
                None => break,
            }
        }
    }
    if rest != pinned {
        let reply_note = if job.spec.position_in_thread > 0 {
            " (leading Re:/Fwd: prefixes allowed)"
        } else {
            ""
        };
        findings.push(gen_error(
            "subject-pinned",
            job.spec.email_id.clone(),
            format!(
                "the subject line must be exactly \"{pinned}\"{reply_note}; it reads \"{subject}\""
            ),
        ));
    }
}

/// Case-insensitive Re:/Fwd: prefix plus its trailing whitespace.
fn strip_reply_prefix(line: &str) -> Option<&str> {
    let lower = line.to_lowercase();
    for prefix in ["re:", "fwd:"] {
        if let Some(tail) = lower.strip_prefix(prefix) {
            let offset = line.len() - tail.len();
            return Some(line[offset..].trim_start());
        }
    }
    None
}

fn iso_date_scan(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if job.email.class.is_automated() {
        return;
    }
    for date in iso_dates_in(&whole_text(envelope)) {
        let prose = prose_dates(date).first().cloned().unwrap_or_default();
        findings.push(gen_error(
            "date-iso-prose",
            format!("{}/{}", job.spec.email_id, date),
            format!(
                "the draft writes {date} as ISO digits inside human prose; rewrite it as words like \"{prose}\""
            ),
        ));
    }
}

/// Standalone YYYY-MM-DD runs in the text: flanked by non-digits on
/// both sides, and a real calendar date.
fn iso_dates_in(text: &str) -> Vec<NaiveDate> {
    let chars: Vec<char> = text.chars().collect();
    let is_digit = |c: char| c.is_ascii_digit();
    let digits = |slice: &[char]| slice.iter().all(|c| is_digit(*c));
    let mut found = Vec::new();
    let mut i = 0;
    while i + 10 <= chars.len() {
        let seg = &chars[i..i + 10];
        let bounded = (i == 0 || !is_digit(chars[i - 1]))
            && (i + 10 >= chars.len() || !is_digit(chars[i + 10]));
        if bounded
            && digits(&seg[0..4])
            && seg[4] == '-'
            && digits(&seg[5..7])
            && seg[7] == '-'
            && digits(&seg[8..10])
        {
            let candidate: String = seg.iter().collect();
            if let Ok(date) = NaiveDate::parse_from_str(&candidate, "%Y-%m-%d") {
                if !found.contains(&date) {
                    found.push(date);
                }
            }
            i += 10;
        } else {
            i += 1;
        }
    }
    found
}

fn cold_shape_scan(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if !job.spec.cold_shape {
        return;
    }
    let lines: Vec<&str> = envelope
        .body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if let Some(first) = lines.first() {
        let opening: String = first
            .chars()
            .take_while(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        if GREETING_WORDS.contains(&opening.as_str()) {
            findings.push(gen_error(
                "cold-shape",
                job.spec.email_id.clone(),
                format!(
                    "the first line '{first}' opens with a greeting; cold machine mail carries delivery-status/OTP wording only — no greeting, no recipient name"
                ),
            ));
        }
    }
    for line in lines.iter().rev().take(3) {
        let bare = line.strip_suffix(',').unwrap_or(line).trim().to_lowercase();
        if SIGNOFF_WORDS.contains(&bare.as_str()) {
            findings.push(gen_error(
                "cold-shape",
                job.spec.email_id.clone(),
                format!(
                    "the closing line '{line}' reads as a human signoff; cold machine mail ends with machine wording, no signoff"
                ),
            ));
        }
    }
}

fn newsletter_scan(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if job.email.class != EmailClass::Newsletter {
        return;
    }
    if let Some(issue) = job.spec.newsletter_issue {
        if !issue_number_present(&envelope.body, issue) {
            findings.push(gen_error(
                "newsletter-issue",
                job.spec.email_id.clone(),
                format!(
                    "the body never carries this sender's pinned issue number; write \"issue #{issue}\" in the bulletin"
                ),
            ));
        }
    }
    let expected = compile::own_list_address(&job.email.sender.address);
    for found in list_address_tokens(&envelope.body) {
        if found != expected {
            findings.push(gen_error(
                "newsletter-list-address",
                format!("{}/{}", job.spec.email_id, found),
                format!(
                    "the body references the list address '{found}', which is not this sender's own list; only '{expected}' may appear"
                ),
            ));
        }
    }
}

/// `issue #?N` anywhere in the text, case-insensitive, word-bounded.
fn issue_number_present(text: &str, issue: usize) -> bool {
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    let needle: Vec<char> = "issue".chars().collect();
    let is_digit = |c: char| c.is_ascii_digit();
    let needle_at = |start: usize| {
        start + needle.len() <= chars.len() && chars[start..start + needle.len()] == needle[..]
    };
    for start in 0..chars.len() {
        if (start > 0 && chars[start - 1].is_alphanumeric()) || !needle_at(start) {
            continue;
        }
        let after_word = start + needle.len();
        if after_word < chars.len() && chars[after_word].is_alphanumeric() {
            continue;
        }
        let mut i = after_word;
        while i < chars.len() && chars[i] == ' ' {
            i += 1;
        }
        if i < chars.len() && chars[i] == '#' {
            i += 1;
        }
        let digits_start = i;
        while i < chars.len() && is_digit(chars[i]) {
            i += 1;
        }
        if i > digits_start
            && (i >= chars.len() || !chars[i].is_alphanumeric())
            && chars[digits_start..i]
                .iter()
                .collect::<String>()
                .parse::<usize>()
                .is_ok_and(|n| n == issue)
        {
            return true;
        }
    }
    false
}

/// Every `[\w.-]+-list@[\w.-]+` token in the body, deduplicated in
/// first-seen order; trailing sentence dots are stripped so an address
/// closing a sentence still compares cleanly.
fn list_address_tokens(body: &str) -> Vec<String> {
    let chars: Vec<char> = body.chars().collect();
    let is_token_char = |c: char| c.is_alphanumeric() || c == '_' || c == '.' || c == '-';
    let marker: Vec<char> = "-list@".chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i + marker.len() <= chars.len() {
        if chars[i..i + marker.len()] != marker[..] {
            i += 1;
            continue;
        }
        let mut start = i;
        while start > 0 && is_token_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = i + marker.len();
        while end < chars.len() && is_token_char(chars[end]) {
            end += 1;
        }
        let mut token: String = chars[start..end].iter().collect();
        while token.ends_with('.') {
            token.pop();
        }
        if !token.is_empty() && !tokens.contains(&token) {
            tokens.push(token);
        }
        i = end;
    }
    tokens
}

fn envelope_shape(email: &Email, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if envelope.subject.trim().is_empty() {
        findings.push(gen_error(
            "subject-empty",
            email.id.clone(),
            "the subject line is empty; write one".to_string(),
        ));
    }
    let subject_chars = envelope.subject.chars().count();
    if subject_chars > SUBJECT_MAX_CHARS {
        findings.push(gen_error(
            "subject-length",
            email.id.clone(),
            format!(
                "the subject line is {subject_chars} characters; keep it within {SUBJECT_MAX_CHARS}"
            ),
        ));
    }
    if envelope.subject.contains(['\n', '\r']) {
        findings.push(gen_error(
            "subject-newline",
            email.id.clone(),
            "the subject line contains a line break; make it a single line".to_string(),
        ));
    }
    if envelope.body.trim().is_empty() {
        findings.push(gen_error(
            "body-empty",
            email.id.clone(),
            "the body is empty; write the email".to_string(),
        ));
    }
    if email.class.is_automated() && envelope.signature.is_some() {
        let signature = envelope.signature.clone().unwrap_or_default();
        findings.push(gen_error(
            "signature-automated",
            email.id.clone(),
            format!(
                "automated {} mail carries the signature '{signature}'; automated classes take no signature",
                class_word(email)
            ),
        ));
    }
}

fn class_word(email: &Email) -> &'static str {
    match email.class {
        EmailClass::Newsletter => "newsletter",
        EmailClass::Transactional => "transactional",
        EmailClass::Notification => "notification",
        EmailClass::Calendar => "calendar",
        EmailClass::Automated => "automated",
        EmailClass::Personal => "personal",
    }
}

fn language_check(email: &Email, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if email.language != Language::Fr {
        return;
    }
    let hits: usize = FRENCH_STOPWORDS
        .iter()
        .map(|word| occurrences(&envelope.body, word))
        .sum();
    if hits < FRENCH_MIN_HITS {
        findings.push(gen_warn(
            "language-fr",
            email.id.clone(),
            format!(
                "the body of this French email shows {hits} French function words (need at least {FRENCH_MIN_HITS}); write the body in French"
            ),
        ));
    }
}

fn style_check(email: &Email, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let (min, max) = email.style_slot.length_words;
    let words = envelope.body.split_whitespace().count();
    let lower = min as f64 * (1.0 - STYLE_TOLERANCE);
    let upper = max as f64 * (1.0 + STYLE_TOLERANCE);
    if (words as f64) < lower || (words as f64) > upper {
        findings.push(gen_warn(
            "style-length",
            email.id.clone(),
            format!(
                "the body runs {words} words, outside the {min}-{max} word slot by more than 25%; relengthen or trim it"
            ),
        ));
    }
}

const ENGLISH_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const ENGLISH_MONTHS_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const FRENCH_MONTHS: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];

/// Canonical prose renderings of a date: non-padded and zero-padded
/// English "10 March 2026", the French "10 mars 2026", US order
/// "March 10, 2026", and abbreviated months in both orders. These are
/// the forms a required anchor accepts.
pub fn prose_dates(date: NaiveDate) -> Vec<String> {
    let month = date.month0() as usize;
    let year = date.year();
    let day = date.day();
    let full = ENGLISH_MONTHS[month];
    let abbr = ENGLISH_MONTHS_ABBR[month];
    [
        format!("{day} {full} {year}"),
        format!("{day:02} {full} {year}"),
        format!("{day} {} {year}", FRENCH_MONTHS[month]),
        format!("{day:02} {} {year}", FRENCH_MONTHS[month]),
        format!("{full} {day}, {year}"),
        format!("{full} {day} {year}"),
        format!("{abbr} {day}, {year}"),
        format!("{abbr} {day} {year}"),
        format!("{day} {abbr} {year}"),
    ]
    .into_iter()
    .collect()
}

/// The shapes a date can leak in beyond the anchor-acceptable forms:
/// bare month-day mentions that pin the date without a year. Required
/// anchors never accept these; forbidden scans must catch them.
pub fn forbidden_date_forms(date: NaiveDate) -> Vec<String> {
    let month = date.month0() as usize;
    let day = date.day();
    let mut forms = prose_dates(date);
    forms.extend([
        format!("{} {day}", ENGLISH_MONTHS[month]),
        format!("{day} {}", ENGLISH_MONTHS[month]),
        format!("{} {day}", ENGLISH_MONTHS_ABBR[month]),
        format!("{day} {}", ENGLISH_MONTHS_ABBR[month]),
    ]);
    forms
}

/// A value anchor's presence: non-date literals verbatim; ISO dates as
/// prose for human mail (ISO is banned there) and as ISO or prose for
/// machine mail.
fn value_present(text: &str, exact: &str, automated: bool) -> bool {
    let Some(date) = NaiveDate::parse_from_str(exact, "%Y-%m-%d").ok() else {
        return term_present(text, exact, true);
    };
    let prose_hit = prose_dates(date)
        .iter()
        .any(|form| term_present(text, form, true));
    if automated {
        term_present(text, exact, true) || prose_hit
    } else {
        prose_hit
    }
}

fn date_present(text: &str, date: NaiveDate) -> bool {
    let iso = date.to_string();
    std::iter::once(iso.as_str())
        .chain(prose_dates(date).iter().map(String::as_str))
        .any(|form| term_present(text, form, true))
}

fn otp_code_present(text: &str, code: &str, format: OtpFormat) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let needle: Vec<char> = code.chars().collect();
    if needle.is_empty() || chars.len() < needle.len() {
        return false;
    }
    let extends_code = |c: char| match format {
        OtpFormat::Digits6 => c.is_ascii_digit(),
        OtpFormat::Alnum8 => c.is_alphanumeric(),
    };
    (0..=chars.len() - needle.len()).any(|start| {
        if chars[start..start + needle.len()] != needle[..] {
            return false;
        }
        let before = start == 0 || !extends_code(chars[start - 1]);
        let end = start + needle.len();
        let after = end >= chars.len() || !extends_code(chars[end]);
        before && after
    })
}

fn occurrences(haystack: &str, needle: &str) -> usize {
    bounded_hits(haystack, needle, true)
}

pub(crate) fn term_present(haystack: &str, needle: &str, fold_case: bool) -> bool {
    bounded_hits(haystack, needle, fold_case) > 0
}

/// A pinned display may contain a shorter forbidden surface ("Dr
/// Olivier Girard" contains "Olivier Girard"); blank the pinned forms
/// first so only standalone uses of a forbidden surface are flagged.
fn mask_pinned_displays(job: &EmailJob, text: &str) -> String {
    let mut chars = folded(text, true);
    for display in job.spec.aliases.iter().map(|d| d.display.as_str()) {
        let needle = folded(display, true);
        if needle.is_empty() || chars.len() < needle.len() {
            continue;
        }
        for start in 0..=chars.len() - needle.len() {
            let end = start + needle.len();
            if chars[start..end] == needle[..] && word_bounded(&chars, start, needle.len()) {
                for slot in &mut chars[start..end] {
                    *slot = '□';
                }
            }
        }
    }
    chars.into_iter().collect()
}

/// Count substring hits whose flanks are word boundaries, so short forms
/// never fire inside longer words ("Scar" inside "scars").
fn bounded_hits(haystack: &str, needle: &str, fold_case: bool) -> usize {
    let hay = folded(haystack, fold_case);
    let ned = folded(needle, fold_case);
    if ned.is_empty() || hay.len() < ned.len() {
        return 0;
    }
    (0..=hay.len() - ned.len())
        .filter(|start| {
            hay[*start..*start + ned.len()] == ned[..] && word_bounded(&hay, *start, ned.len())
        })
        .count()
}

fn folded(text: &str, fold_case: bool) -> Vec<char> {
    if fold_case {
        text.to_lowercase().chars().collect()
    } else {
        text.chars().collect()
    }
}

fn word_bounded(chars: &[char], start: usize, len: usize) -> bool {
    let before = start == 0 || !chars[start - 1].is_alphanumeric();
    let end = start + len;
    let after = end >= chars.len() || !chars[end].is_alphanumeric();
    before && after
}
