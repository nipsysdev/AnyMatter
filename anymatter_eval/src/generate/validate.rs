use super::spec::{
    gen_error, gen_warn, Anchor, BodyEnvelope, EmailJob, GenFinding, ParticipantRole, Severity,
    META_TERMS, META_TERMS_CASE_SENSITIVE,
};
use crate::schema::{Email, EmailClass, Language, OtpFormat, OtpPlacement};
use chrono::{Datelike, NaiveDate};

const FRENCH_STOPWORDS: &[&str] = &[
    "le", "la", "les", "je", "nous", "vous", "est", "pour", "avec", "chez", "bonjour",
];
const SUBJECT_MAX_CHARS: usize = 120;
const STYLE_TOLERANCE: f64 = 0.25;
const FRENCH_MIN_HITS: usize = 3;

/// Check one generated envelope against its spec card. Pure: no LLM, no
/// filesystem; findings arrive in fixed check order.
pub fn validate_email(job: &EmailJob, envelope: &BodyEnvelope) -> Vec<GenFinding> {
    let mut findings = Vec::new();
    anchor_presence(job, envelope, &mut findings);
    forbidden_scan(job, envelope, &mut findings);
    meta_scan(envelope, &mut findings);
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
                if !term_present(&text, exact, true) {
                    findings.push(gen_error(
                        "anchor-value",
                        format!("{}/{}/{}", job.spec.email_id, thread, key),
                        format!(
                            "the draft never states the exact value '{exact}' for {thread}/{key}; write the string verbatim"
                        ),
                    ));
                }
            }
            Anchor::EventDate { event_id, date } => {
                if !date_present(&text, *date) {
                    findings.push(gen_error(
                        "anchor-event-date",
                        format!("{}/{}", job.spec.email_id, event_id),
                        format!(
                            "the date of {event_id} ({date}) never appears; use the ISO form '{date}' or a prose form like '{}'",
                            prose_dates(*date).first().cloned().unwrap_or_default()
                        ),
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
                if term_present(&text, exact, true) {
                    findings.push(gen_error(
                        "forbidden-value",
                        format!("{}/{}/{}", job.spec.email_id, thread, key),
                        format!(
                            "the draft reveals '{exact}', a future value of {thread}/{key}; it must not appear yet"
                        ),
                    ));
                }
            }
            Anchor::EventDate { event_id, date } if date_present(&text, *date) => {
                findings.push(gen_error(
                    "forbidden-event-date",
                    format!("{}/{}", job.spec.email_id, event_id),
                    format!(
                        "the draft reveals the post-horizon date of {event_id} ({date}); events after the email date must not appear"
                    ),
                ));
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

/// Canonical prose renderings of a date: non-padded and zero-padded
/// English "10 March 2026" plus the French "10 mars 2026" forms.
pub fn prose_dates(date: NaiveDate) -> Vec<String> {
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
    let month = date.month0() as usize;
    let year = date.year();
    let day = date.day();
    [
        format!("{day} {} {year}", ENGLISH_MONTHS[month]),
        format!("{day:02} {} {year}", ENGLISH_MONTHS[month]),
        format!("{day} {} {year}", FRENCH_MONTHS[month]),
        format!("{day:02} {} {year}", FRENCH_MONTHS[month]),
    ]
    .into_iter()
    .collect()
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
