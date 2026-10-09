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
    "un",
    "une",
    "des",
    "du",
    "de",
    "et",
    "en",
    "dans",
    "à",
    "au",
    "aux",
    "ce",
    "cette",
    "ces",
    "il",
    "elle",
    "pas",
    "sur",
    "par",
    "mais",
    "ou",
    "où",
    "qui",
    "que",
];
/// Authoring-note vocabulary: class labels (plus the French "pourriel"),
/// language/ownership words, and eval terms that mark text as generator
/// bookkeeping rather than content. Shared by the compile-side clause
/// guard and the subject validator.
pub(crate) const ANNOTATION_CLASS_LABELS: &[&str] = &[
    "personal",
    "newsletter",
    "transactional",
    "notification",
    "calendar",
    "automated",
    "spam",
    "phishing",
    "pourriel",
];
/// Acronym labels: in subjects they only fire uppercase ("bec" is a
/// French word); inside note clauses they match case-insensitively.
pub(crate) const ANNOTATION_ACRONYMS: &[&str] = &["otp", "dsn", "bec"];
pub(crate) const ANNOTATION_LANGUAGE_WORDS: &[&str] = &[
    "français",
    "french",
    "courriel dans un fil",
    "owner",
    "propriétaire",
    "inbox owner",
];
pub(crate) const ANNOTATION_EVAL_WORDS: &[&str] = &[
    "eval",
    "test",
    "vérifie",
    "mirrored",
    "trap",
    "stress",
    "classification",
];
/// French stopword share of an English subject above which the subject
/// reads as French mail mislabeled English.
const SUBJECT_FRENCH_RATIO_CAP: f64 = 0.25;
const TU_FORMS: &[&str] = &["tu", "toi", "ton", "ta", "tes", "t'es", "as-tu", "es-tu"];
const FORMAL_FRENCH_CLOSINGS: &[&str] = &["bien à vous", "cordialement"];
const SUBJECT_MAX_CHARS: usize = 120;
/// How far a transactional body's stated date may sit BEHIND the
/// mail's own send date: receipts confirm recent events, never
/// months-old ones.
const TRANSACTIONAL_DATE_WINDOW_DAYS: i64 = 45;
/// How far a stated date may sit AHEAD of the send date: obligations
/// legitimately reference far-future events (annual renewals,
/// next-billing dates, warranty expiry), so the future band is wide.
const TRANSACTIONAL_DATE_FUTURE_WINDOW_DAYS: i64 = 400;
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
    subject_annotation(job, envelope, &mut findings);
    reply_prefix(job, envelope, &mut findings);
    iso_date_scan(job, envelope, &mut findings);
    ooo_return_window(job, envelope, &mut findings);
    stale_notice_date(job, envelope, &mut findings);
    transactional_date_agreement(job, envelope, &mut findings);
    cold_shape_scan(job, envelope, &mut findings);
    newsletter_scan(job, envelope, &mut findings);
    unsubscribe_consistency(job, envelope, &mut findings);
    envelope_shape(&job.email, envelope, &mut findings);
    language_check(&job.email, envelope, &mut findings);
    subject_language(job, envelope, &mut findings);
    fr_register(&job.email, envelope, &mut findings);
    style_check(job, envelope, &mut findings);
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
                let present = event_date_present(&text, *date, automated);
                if !present {
                    let message = if automated {
                        format!(
                            "the date of {event_id} ({date}) never appears; use the ISO form '{date}', a prose form like '{}', or the bare month and day like '{}'",
                            prose_dates(*date).first().cloned().unwrap_or_default(),
                            bare_month_day_forms(*date).first().cloned().unwrap_or_default()
                        )
                    } else {
                        format!(
                            "the date of {event_id} ({date}) never appears; write it as words like '{}' or '{}', or just the month and day — ISO digits are banned in human prose",
                            prose_dates(*date).first().cloned().unwrap_or_default(),
                            bare_month_day_forms(*date).first().cloned().unwrap_or_default()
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
                    "the {} {} is never named in the draft; use the exact form '{}' at least once, verbatim — e.g. mention it inside a sentence ('{} says the proofs are ready') or use that exact form as the signature",
                    directive.role.as_str(),
                    directive.entity_id,
                    directive.display,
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
    let send = job.email.date.date_naive();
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
                    Ok(date) => forbidden_date_present(&text, exact, date, send),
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
                if forbidden_date_present(&text, &iso, *date, send) {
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

/// Whether a date-shaped literal leaks in the text: the exact string
/// (the ISO form), a year-bearing prose rendering, or a bare month-day
/// mention. Bare forms match case-sensitively so the modal "may" in
/// "may 10 percent" never reads as a date; year-bearing forms stay
/// case-insensitive. A bare month-day followed by a DIFFERENT year —
/// explicit ("8 March 2025") or relative ("8 March last year" against
/// the send date) — is a legal past reference, not a leak of this date.
fn forbidden_date_present(text: &str, exact: &str, date: NaiveDate, send: NaiveDate) -> bool {
    if term_present(text, exact, true) {
        return true;
    }
    if prose_dates(date)
        .iter()
        .any(|form| term_present(text, form, true))
    {
        return true;
    }
    bare_month_day_forms(date)
        .iter()
        .any(|form| bare_form_leaks(text, form, date, send))
}

/// A bare month-day hit leaks only when nothing after it pins the
/// mention to a different year.
fn bare_form_leaks(text: &str, form: &str, date: NaiveDate, send: NaiveDate) -> bool {
    let hay: Vec<char> = text.chars().collect();
    let needle: Vec<char> = form.chars().collect();
    if needle.is_empty() || hay.len() < needle.len() {
        return false;
    }
    (0..=hay.len() - needle.len())
        .filter(|start| {
            hay[*start..*start + needle.len()] == needle[..]
                && word_bounded(&hay, *start, needle.len())
                && year_after_mentions(&hay[*start + needle.len()..], date, send)
        })
        .count()
        > 0
}

/// Scan up to two tokens after a bare month-day for a year qualifier.
/// An explicit year differing from the target's, or "last/next year"
/// resolving (against the send date) to a differing year, clears the
/// hit; the target year itself, and no qualifier at all, keep it.
fn year_after_mentions(tail: &[char], date: NaiveDate, send: NaiveDate) -> bool {
    let tail: String = tail.iter().collect();
    let tokens: Vec<String> = tail
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|token| !token.is_empty())
        .take(3)
        .map(|token| {
            token
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_string()
        })
        .collect();
    for token in tokens.iter().take(2) {
        if let Ok(year) = token.parse::<i32>() {
            if (1000..=9999).contains(&year) {
                return year == date.year();
            }
        }
        if token == "last" || token == "next" {
            let relative = if token == "last" {
                send.year() - 1
            } else {
                send.year() + 1
            };
            return relative == date.year();
        }
    }
    true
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

/// Case-insensitive Re:/Fwd: prefix plus its trailing whitespace. The
/// match runs on the original characters, never on a lowercased copy:
/// characters that expand under case folding (İ) would otherwise shift
/// the returned slice.
pub(crate) fn strip_reply_prefix(line: &str) -> Option<&str> {
    for prefix in ["re:", "fwd:"] {
        let prefix_chars = prefix.chars().count();
        if line.chars().count() < prefix_chars {
            continue;
        }
        let matches = line
            .chars()
            .zip(prefix.chars())
            .all(|(c, p)| c.eq_ignore_ascii_case(&p));
        if matches {
            let consumed: usize = line.chars().take(prefix_chars).map(char::len_utf8).sum();
            return Some(line[consumed..].trim_start());
        }
    }
    None
}

/// Peel every leading Re:/Fwd: prefix (case-insensitive) plus trailing
/// whitespace, so a parent subject collapses to its base before the
/// reply prefix is applied exactly once ("Re: Re: X" → "X").
pub(crate) fn strip_all_reply_prefixes(subject: &str) -> String {
    let mut rest = subject.trim();
    while let Some(tail) = strip_reply_prefix(rest) {
        rest = tail;
    }
    rest.to_string()
}

/// The mechanical reply subject: the parent's base subject with the
/// Re: prefix applied exactly once. Real mail keeps threads on one
/// subject line this way, so replies never author their own subject.
pub(crate) fn reply_subject_prefix(parent_subject: &str) -> String {
    format!("Re: {}", strip_all_reply_prefixes(parent_subject))
}

/// True when text carries authoring annotation: class labels,
/// language/ownership words, eval vocabulary, or id-shaped tokens. The
/// compile-side subject-brief guard runs note clauses through this so a
/// bookkeeping clause can never become a subject.
pub(crate) fn is_annotation_clause(clause: &str) -> bool {
    let folded = clause.to_lowercase();
    ANNOTATION_CLASS_LABELS
        .iter()
        .chain(ANNOTATION_ACRONYMS)
        .chain(ANNOTATION_LANGUAGE_WORDS)
        .chain(ANNOTATION_EVAL_WORDS)
        .any(|word| folded.contains(word))
        || annotation_id_token(clause).is_some()
}

/// A word-bounded id-shaped token: thread/matter/org/query ids like
/// T12, event ids like EV07, persona ids like PER03. Email ids (E01…)
/// are deliberately excluded — they prefix real authoring notes as
/// traceability markers, not annotations.
fn annotation_id_token(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let digit_run = |start: usize| {
        let mut end = start;
        while end < chars.len() && chars[end].is_ascii_digit() {
            end += 1;
        }
        end
    };
    let bounded = |start: usize, end: usize| {
        (start == 0 || !chars[start - 1].is_alphanumeric())
            && (end >= chars.len() || !chars[end].is_alphanumeric())
    };
    for i in 0..chars.len() {
        for (prefix, digits_wanted) in [(&['E', 'V'][..], 2usize), (&['P', 'E', 'R'][..], 2)] {
            if chars[i..].starts_with(prefix) {
                let start = i + prefix.len();
                let end = digit_run(start);
                if end - start == digits_wanted && bounded(i, end) {
                    return Some(chars[i..end].iter().collect());
                }
            }
        }
        if "TPOQM".contains(chars[i]) {
            let end = digit_run(i + 1);
            let digits = end - (i + 1);
            if (2..=3).contains(&digits) && bounded(i, end) {
                return Some(chars[i..end].iter().collect());
            }
        }
    }
    None
}

/// The subject must read as mail, not as the authoring note it came
/// from. Pinned subjects are exempt — the world chose them verbatim.
fn subject_annotation(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if job.spec.subject_pinned.is_some() {
        return;
    }
    let subject = envelope.subject.trim();
    let mut flag = |word: &str| {
        findings.push(gen_error(
            "subject-annotation",
            format!("{}/{}", job.spec.email_id, word),
            format!(
                "the subject contains '{word}', authoring-note vocabulary; write a subject that names the email's actual content"
            ),
        ));
    };
    for word in ANNOTATION_CLASS_LABELS
        .iter()
        .chain(ANNOTATION_LANGUAGE_WORDS)
        .chain(ANNOTATION_EVAL_WORDS)
    {
        if term_present(subject, word, true) {
            flag(word);
        }
    }
    for acronym in ANNOTATION_ACRONYMS {
        let uppercase = acronym.to_uppercase();
        if term_present(subject, &uppercase, false) {
            flag(&uppercase);
        }
    }
}

/// A reply continues its thread's subject: an unpinned subject at
/// position > 0 must carry the Re:/Fwd: prefix a mail client adds.
fn reply_prefix(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if job.spec.position_in_thread == 0 || job.spec.subject_pinned.is_some() {
        return;
    }
    let subject = envelope.subject.trim();
    if strip_reply_prefix(subject).is_none() {
        findings.push(gen_error(
            "reply-prefix",
            job.spec.email_id.clone(),
            format!(
                "this reply's subject \"{subject}\" carries no Re: (or Fwd:) prefix; continue the thread like a mail client would, e.g. \"Re: {subject}\""
            ),
        ));
    }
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

/// Out-of-office notices name a return date a few days to two weeks
/// out. Every month-day date in the subject or body must be able to
/// land inside the 45-day window after the send date: yearless dates
/// resolve toward the nearest candidate inside it, dated dates sit
/// where they sit.
fn ooo_return_window(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let notes = job
        .email
        .notes
        .as_deref()
        .map(str::to_lowercase)
        .unwrap_or_default();
    if !compile::is_ooo_tone(&notes) {
        return;
    }
    let send = job.email.date.date_naive();
    let scan_text = format!("{}\n{}", envelope.subject, envelope.body);
    for mention in mentioned_dates(&scan_text) {
        let delta_in_window = |date: NaiveDate| {
            let delta = (date - send).num_days();
            (0..=45).contains(&delta)
        };
        let lands = match mention.year {
            Some(year) => NaiveDate::from_ymd_opt(year, mention.month, mention.day)
                .filter(|date| delta_in_window(*date)),
            None => nearest_year_candidates(send, mention.month, mention.day)
                .into_iter()
                .find(|date| delta_in_window(*date)),
        };
        if lands.is_none() {
            let nearest = nearest_year_date(send, mention.month, mention.day)
                .map(|date| date.to_string())
                .unwrap_or_else(|| "no calendar date".to_string());
            findings.push(gen_error(
                "ooo-return-window",
                format!("{}/{}", job.spec.email_id, mention.text),
                format!(
                    "this out-of-office notice writes '{}' (nearest reading {}, send date {send}), which cannot land within 45 days after sending; state a return date a few days to two weeks after the send date — never a past date, never months out",
                    mention.text, nearest
                ),
            ));
        }
    }
}

/// System notices carry current dates: for notification and automated
/// mail only (transactional receipts legitimately cover past periods),
/// any full-precision date resolving more than 45 days before the
/// send date is stale. Bare month-years ("September 2024") are
/// periods, not points, and never parse.
fn stale_notice_date(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if !matches!(
        job.email.class,
        EmailClass::Notification | EmailClass::Automated
    ) {
        return;
    }
    let send = job.email.date.date_naive();
    let scan_text = format!("{}\n{}", envelope.subject, envelope.body);
    for mention in mentioned_dates(&scan_text) {
        let resolved = match mention.year {
            Some(year) => NaiveDate::from_ymd_opt(year, mention.month, mention.day),
            None => nearest_year_date(send, mention.month, mention.day),
        };
        let Some(resolved) = resolved else {
            continue;
        };
        let age = (send - resolved).num_days();
        if age > 45 {
            findings.push(gen_error(
                "stale-notice-date",
                format!("{}/{}", job.spec.email_id, mention.text),
                format!(
                    "the notice writes '{}' ({}), {age} days before the send date {send}; system notices name current dates, nothing weeks old",
                    mention.text, resolved
                ),
            ));
        }
    }
}

/// Transactional mail confirms events that sit close to the send
/// date: a receipt whose body dates its event months away from the
/// mail's own Date header contradicts itself. For transactional-class
/// mail, every body-stated date must fall within 45 days behind the
/// send date or 400 days ahead of it (legitimately future-dated
/// obligations: annual renewals, next billing, warranty expiry);
/// yearless mentions resolve to their nearest reading. Bare years and
/// month-year periods ("December 2024") never parse as dates, and
/// calendar event times are not dates, so neither can trip the scan.
fn transactional_date_agreement(
    job: &EmailJob,
    envelope: &BodyEnvelope,
    findings: &mut Vec<GenFinding>,
) {
    if job.email.class != EmailClass::Transactional {
        return;
    }
    let send = job.email.date.date_naive();
    let scan_text = format!("{}\n{}", envelope.subject, envelope.body);
    for mention in mentioned_dates(&scan_text) {
        let resolved = match mention.year {
            Some(year) => NaiveDate::from_ymd_opt(year, mention.month, mention.day),
            None => nearest_year_date(send, mention.month, mention.day),
        };
        let Some(resolved) = resolved else {
            continue;
        };
        let days = (resolved - send).num_days();
        if !(-TRANSACTIONAL_DATE_WINDOW_DAYS..=TRANSACTIONAL_DATE_FUTURE_WINDOW_DAYS)
            .contains(&days)
        {
            findings.push(gen_error(
                "transactional-date-agreement",
                format!("{}/{}", job.spec.email_id, mention.text),
                format!(
                    "the receipt writes '{}' ({resolved}), {days} days from the send date \
                     {send}; a transactional confirmation must date its event within \
                     {TRANSACTIONAL_DATE_WINDOW_DAYS} days before sending or \
                     {TRANSACTIONAL_DATE_FUTURE_WINDOW_DAYS} days after — fix the stated \
                     date or the contradiction",
                    mention.text
                ),
            ));
        }
    }
}

/// Standalone YYYY-MM-DD runs in the text, deduplicated.
fn iso_dates_in(text: &str) -> Vec<NaiveDate> {
    let mut found: Vec<NaiveDate> = Vec::new();
    for (_, date) in iso_runs(&text.chars().collect::<Vec<char>>()) {
        if !found.contains(&date) {
            found.push(date);
        }
    }
    found
}

/// Standalone YYYY-MM-DD runs with their literal text. A run is
/// standalone when the flanking characters are neither alphanumeric
/// nor a hyphen joining another word character, so identifiers like
/// INV-2026-03-12 never read as dates. Only real calendar dates
/// return.
fn iso_runs(chars: &[char]) -> Vec<(String, NaiveDate)> {
    let is_digit = |c: char| c.is_ascii_digit();
    let digits = |slice: &[char]| slice.iter().all(|c| is_digit(*c));
    let mut found = Vec::new();
    let mut i = 0;
    while i + 10 <= chars.len() {
        let seg = &chars[i..i + 10];
        if digits(&seg[0..4])
            && seg[4] == '-'
            && digits(&seg[5..7])
            && seg[7] == '-'
            && digits(&seg[8..10])
            && iso_flank_bounded(chars, i, i + 10)
        {
            let candidate: String = seg.iter().collect();
            if let Ok(date) = NaiveDate::parse_from_str(&candidate, "%Y-%m-%d") {
                found.push((candidate, date));
            }
            i += 10;
        } else {
            i += 1;
        }
    }
    found
}

/// Flanks of a date run: alphanumeric characters block, and so does a
/// hyphen that continues into one — the hyphen joins identifiers, it
/// does not separate words.
fn iso_flank_bounded(chars: &[char], start: usize, end: usize) -> bool {
    let mut left = start;
    while left > 0 && chars[left - 1] == '-' {
        left -= 1;
    }
    let left_ok = left == 0 || !chars[left - 1].is_alphanumeric();
    let mut right = end;
    while right < chars.len() && chars[right] == '-' {
        right += 1;
    }
    let right_ok = right >= chars.len() || !chars[right].is_alphanumeric();
    left_ok && right_ok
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
                    "the body never carries this publication's pinned issue number; write \"issue #{issue}\" in the bulletin"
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

/// Body-footer unsubscribe instructions must agree with the
/// List-Unsubscribe entry emission will mint. A web-URL entry must not
/// coexist with a footer telling the reader to reply to unsubscribe;
/// a mail-only entry must not coexist with a footer telling the reader
/// to click a link. Pointing at the list's address, or linking the
/// list's page, is no instruction and never fires.
fn unsubscribe_consistency(
    job: &EmailJob,
    envelope: &BodyEnvelope,
    findings: &mut Vec<GenFinding>,
) {
    let Some(entry) = list_unsubscribe_entry(&job.email) else {
        return;
    };
    findings.extend(unsubscribe_mismatches(
        &job.spec.email_id,
        entry,
        &envelope.body,
    ));
}

fn unsubscribe_mismatches(email_id: &str, entry: UnsubscribeEntry, body: &str) -> Vec<GenFinding> {
    let mut findings = Vec::new();
    let mut reported: Vec<String> = Vec::new();
    for segment in instruction_segments(body) {
        if reported.contains(&segment) {
            continue;
        }
        let reply = REPLY_TOKENS
            .iter()
            .any(|token| term_present(&segment, token, true));
        let click = CLICK_TOKENS
            .iter()
            .any(|token| term_present(&segment, token, true));
        let unsubscribes = UNSUBSCRIBE_TOKENS
            .iter()
            .any(|token| term_present(&segment, token, true));
        if !unsubscribes {
            continue;
        }
        if entry.https && reply {
            reported.push(segment.clone());
            findings.push(gen_error(
                "unsubscribe-consistency",
                email_id,
                format!(
                    "the footer says \"{segment}\" — replying to unsubscribe — while this email's List-Unsubscribe entry carries a web address (https://…); align the footer with the header's unsubscribe channel, or drop the reply instruction"
                ),
            ));
        }
        if !entry.https && entry.mailto && click {
            reported.push(segment.clone());
            findings.push(gen_error(
                "unsubscribe-consistency",
                email_id,
                format!(
                    "the footer says \"{segment}\" — clicking a link to unsubscribe — while this email's List-Unsubscribe entry is mail-only (mailto:…); align the footer with the header's unsubscribe channel"
                ),
            ));
        }
    }
    findings
}

/// The List-Unsubscribe entry emission mints for this email, mirroring
/// `format/headers.rs` `list_headers`: list-flagged mail and ESP-sent
/// transactional mail both carry the header. Human Mailman lists are
/// mail-only (real Mailman never emits List-Unsubscribe-Post), so a
/// click-the-link footer contradicts them; org-sent bulk mail keeps
/// the web-plus-mailto pair, so a reply-to-unsubscribe footer
/// contradicts it. The transactional gate is wider than the ESP subset
/// the formatter sees — a receipt instructing unsubscribe actions is
/// its own contradiction whatever the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnsubscribeEntry {
    https: bool,
    mailto: bool,
}

fn list_unsubscribe_entry(email: &Email) -> Option<UnsubscribeEntry> {
    let carries = email.flags.is_mailing_list || email.class == EmailClass::Transactional;
    if !carries {
        return None;
    }
    let human_list = email.flags.is_mailing_list && email.sender.person.is_some();
    Some(UnsubscribeEntry {
        https: !human_list,
        mailto: true,
    })
}

/// Footer text split into sentence-sized segments: instruction words
/// must co-occur inside one segment, so "Reply to confirm your
/// attendance." can never pair with a later "Unsubscribe links are in
/// the footer."
fn instruction_segments(text: &str) -> Vec<String> {
    text.split(['.', '!', '?', '\n'])
        .map(|segment| segment.trim().to_lowercase())
        .filter(|segment| !segment.is_empty())
        .collect()
}

const REPLY_TOKENS: &[&str] = &[
    "reply",
    "replies",
    "respond",
    "répondez",
    "répondre",
    "réponse",
];

const CLICK_TOKENS: &[&str] = &["click", "cliquez", "cliquer", "suivez", "suivre", "tap"];

const UNSUBSCRIBE_TOKENS: &[&str] = &[
    "unsubscribe",
    "unsubscribing",
    "unsubscribed",
    "désabonner",
    "désabonnez",
    "désabonnement",
    "désinscrire",
    "désinscrivez",
    "désinscription",
];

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
    // An empty subject is legal exactly when the style allocated the
    // empty shape (compile pins it to the empty string); everywhere
    // else it is a missing subject.
    if envelope.subject.trim().is_empty() && email.style_slot.subject_shape != "empty" {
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

/// The subject's language must match the email's: an English email
/// whose subject is mostly French function words (or a French email
/// whose subject has none) betrays a mislabeled generation. Pinned
/// subjects are exempt — a reply inherits its thread opener's line
/// whatever the two languages are.
fn subject_language(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if job.spec.subject_pinned.is_some() {
        return;
    }
    let email = &job.email;
    let subject = envelope.subject.as_str();
    let words = subject.split_whitespace().count();
    if words == 0 {
        return;
    }
    let hits: usize = FRENCH_STOPWORDS
        .iter()
        .map(|word| occurrences(subject, word))
        .sum();
    match email.language {
        Language::En if hits as f64 / words as f64 >= SUBJECT_FRENCH_RATIO_CAP => {
            findings.push(gen_error(
                "subject-language",
                email.id.clone(),
                format!(
                    "this English email's subject is {hits}/{words} French function words; write the subject in English"
                ),
            ));
        }
        Language::Fr if hits == 0 => {
            findings.push(gen_warn(
                "subject-language",
                email.id.clone(),
                "the subject of this French email carries no French function words; write it in French"
                    .to_string(),
            ));
        }
        _ => {}
    }
}

/// French register coherence: a body that tutoies its reader must not
/// sign off with a vous-register closing.
fn fr_register(email: &Email, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    if email.language != Language::Fr {
        return;
    }
    let Some(tu_form) = TU_FORMS
        .iter()
        .find(|form| term_present(&envelope.body, form, true))
    else {
        return;
    };
    let last_lines: Vec<&str> = envelope
        .body
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(3)
        .collect();
    let mut closing_zone = envelope.signature.clone().unwrap_or_default();
    closing_zone.push('\n');
    closing_zone.push_str(&last_lines.join("\n"));
    let folded = closing_zone.to_lowercase();
    if let Some(closing) = FORMAL_FRENCH_CLOSINGS
        .iter()
        .find(|closing| folded.contains(*closing))
    {
        findings.push(gen_error(
            "fr-register",
            email.id.clone(),
            format!(
                "the body tutoies the reader ('{tu_form}') but closes with '{closing}'; match the closing to the register — with tu use 'Merci', 'À bientôt' or 'Bise'"
            ),
        ));
    }
}

fn style_check(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let email = &job.email;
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
    if email.class == EmailClass::Personal {
        signoff_slot_check(job, envelope, findings);
        if job.spec.position_in_thread == 0 && job.spec.subject_pinned.is_none() {
            subject_shape_check(job, envelope, findings);
        }
    }
}

/// Closer lead words each family accepts at the start of its closing
/// line — natural variants included, mirroring the realism
/// classifier's closer taxonomy so the validator enforces what the
/// verdict measures.
const SIGNOFF_FAMILY_LEADS: &[(&str, &[&str])] = &[
    (
        "thanks",
        &["thanks", "thank you", "thx", "many thanks", "thanks again"],
    ),
    ("best", &["best"]),
    ("cheers", &["cheers"]),
    (
        "regards",
        &["regards", "warm regards", "kind regards", "best regards"],
    ),
    (
        "other",
        &[
            "talk soon",
            "take care",
            "all the best",
            "sincerely",
            "yours",
            "warmly",
            "warm wishes",
            "à bientôt",
            "bise",
        ],
    ),
    ("merci", &["merci", "merci beaucoup", "merci d'avance"]),
    ("bien_a_vous", &["bien à vous"]),
];

/// Every closer lead word, EN and FR — what the none and bare_name
/// families must NOT open their last line with.
const ALL_CLOSER_LEADS: &[&str] = &[
    "thanks",
    "thank you",
    "thx",
    "many thanks",
    "thanks again",
    "best",
    "cheers",
    "regards",
    "warm regards",
    "kind regards",
    "best regards",
    "talk soon",
    "take care",
    "all the best",
    "sincerely",
    "yours",
    "warmly",
    "warm wishes",
    "merci",
    "merci beaucoup",
    "merci d'avance",
    "bien à vous",
    "cordialement",
    "à bientôt",
    "bise",
    "à plus",
];

/// FR closer leads only count on closer-shaped lines: "Merci," is a
/// closer, while a sentence like "Merci infiniment, c'est trop gentil !"
/// is gesture content — the realism classifier never reads FR leads.
const FR_CLOSER_LEADS: &[&str] = &[
    "merci",
    "merci beaucoup",
    "merci d'avance",
    "bien à vous",
    "cordialement",
    "à bientôt",
    "bise",
    "à plus",
];

fn leads_with_closer(line: &str) -> Option<&'static str> {
    let lowered = line.to_lowercase();
    let tokens = line.split_whitespace().count();
    ALL_CLOSER_LEADS.iter().copied().find(|lead| {
        starts_with_lead(&lowered, lead) && (tokens <= 3 || !FR_CLOSER_LEADS.contains(lead))
    })
}

fn starts_with_lead(lowered: &str, lead: &str) -> bool {
    match lowered.strip_prefix(lead) {
        Some(rest) => rest.chars().next().is_none_or(|c| !c.is_alphanumeric()),
        None => false,
    }
}

fn family_leads(family: &str) -> Option<&'static [&'static str]> {
    SIGNOFF_FAMILY_LEADS
        .iter()
        .find(|(candidate, _)| *candidate == family)
        .map(|(_, leads)| *leads)
}

fn first_non_empty_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

/// The body's last non-empty line — or the signature's first line when
/// one is present — must carry the slot's sign-off family. The closer
/// may open the last line directly, or sit on the line above a lone
/// first name ("Thanks,\\nSarah"); a draft that ends against its slot
/// drifts the corpus's closer mix, so a miss is an error the repair
/// round can quote.
fn signoff_slot_check(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let family = job.email.style_slot.signoff_family.as_str();
    let body_lines: Vec<&str> = envelope
        .body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let body_last = body_lines.last().copied();
    let body_penultimate = body_lines
        .len()
        .checked_sub(2)
        .and_then(|index| body_lines.get(index))
        .copied();
    let signature_first = envelope.signature.as_deref().and_then(first_non_empty_line);
    let is_lone_name = |line: Option<&str>| {
        line.is_some_and(|line| {
            let tokens = line.split_whitespace().collect::<Vec<_>>();
            (1..=2).contains(&tokens.len()) && leads_with_closer(line).is_none()
        })
    };
    match family_leads(family) {
        Some(leads) => {
            let opens_with_lead = |leads: &[&str], line: Option<&str>| {
                line.is_some_and(|line| {
                    let lowered = line.to_lowercase();
                    leads.iter().any(|lead| starts_with_lead(&lowered, lead))
                })
            };
            // A closer above a lone name is a short closer line — a
            // full sentence that merely opens with the lead word is
            // body content.
            let lone_name_over_closer = is_lone_name(body_last)
                && body_penultimate.is_some_and(|line| {
                    line.split_whitespace().count() <= 3 && opens_with_lead(leads, body_penultimate)
                });
            let matched = opens_with_lead(leads, body_last)
                || opens_with_lead(leads, signature_first)
                || lone_name_over_closer;
            if !matched {
                findings.push(gen_error(
                    "style-signoff",
                    job.spec.email_id.clone(),
                    format!(
                        "the last line reads \u{201c}{}\u{201d} but the style slot's sign-off family is \
                         '{family}' — the final line must OPEN with a closer like '{lead},' and \
                         your first name may follow it, never stand alone",
                        body_last.unwrap_or("(nothing)"),
                        lead = leads[0].trim_end_matches(',')
                    ),
                ));
            }
        }
        None if family == "bare_name" => {
            let bare = |line: Option<&str>| {
                line.is_some_and(|line| {
                    let tokens = line.split_whitespace().collect::<Vec<_>>();
                    (1..=2).contains(&tokens.len()) && leads_with_closer(line).is_none()
                })
            };
            let closer_above_name = is_lone_name(body_last)
                && body_penultimate.is_some_and(|line| {
                    // A closer line is short; a full sentence that merely
                    // opens with "Thanks" is content, not a sign-off.
                    line.split_whitespace().count() <= 4 && leads_with_closer(line).is_some()
                });
            if !bare(body_last) && !bare(signature_first) || closer_above_name {
                findings.push(gen_error(
                    "style-signoff",
                    job.spec.email_id.clone(),
                    format!(
                        "the last line reads \"{}\" but the style slot's sign-off family is \
                         'bare_name' — end with just your first name on its own line, no closer",
                        body_last.unwrap_or("(nothing)")
                    ),
                ));
            }
        }
        None if family == "none" => {
            let offending = body_last
                .and_then(leads_with_closer)
                .or(signature_first.and_then(leads_with_closer))
                .or(if is_lone_name(body_last) {
                    body_penultimate.and_then(leads_with_closer)
                } else {
                    None
                });
            if let Some(lead) = offending {
                findings.push(gen_error(
                    "style-signoff",
                    job.spec.email_id.clone(),
                    format!(
                        "the last line opens with '{lead}', a sign-off closer, but the style \
                         slot's sign-off family is 'none' — end on the last content line with \
                         no closer"
                    ),
                ));
            }
        }
        None => {}
    }
}

/// An original's unpinned subject must honor its allocated shape;
/// pinned subjects are exact by the pin check and replies carry their
/// thread's line.
fn subject_shape_check(job: &EmailJob, envelope: &BodyEnvelope, findings: &mut Vec<GenFinding>) {
    let shape = job.email.style_slot.subject_shape.as_str();
    let subject = envelope.subject.trim();
    let words = super::realism::subject_words(subject);
    let (ok, want) = match shape {
        "empty" => (subject.is_empty(), "an empty subject line"),
        "le_2_words" => ((1..=2).contains(&words), "a subject of at most two words"),
        "words_3_5" => (
            (3..=5).contains(&words),
            "a plain three-to-five-word subject",
        ),
        "words_6_plus" => (words >= 6, "a subject of six or more words"),
        _ => (true, ""),
    };
    if !ok {
        findings.push(gen_error(
            "style-subject-shape",
            job.spec.email_id.clone(),
            format!(
                "the subject \"{subject}\" carries {words} words but its allocated shape is \
                 '{shape}' — write {want}",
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

/// The bare month-day shapes that pin a date without a year:
/// "March 10", "10 March", and the abbreviated months, plus
/// September's four-letter "Sept". Forbidden scans match these
/// case-sensitively — the month token capitalized exactly — so the
/// modal "may" in "may 10 percent" never reads as a date.
pub fn bare_month_day_forms(date: NaiveDate) -> Vec<String> {
    let month = date.month0() as usize;
    let day = date.day();
    let mut forms = vec![
        format!("{} {day}", ENGLISH_MONTHS[month]),
        format!("{day} {}", ENGLISH_MONTHS[month]),
        format!("{} {day}", ENGLISH_MONTHS_ABBR[month]),
        format!("{day} {}", ENGLISH_MONTHS_ABBR[month]),
    ];
    if month == 8 {
        forms.extend([format!("Sept {day}"), format!("{day} Sept")]);
    }
    forms
}

/// Whether an event-date anchor is satisfied. Human classes accept
/// the prose forms and the bare month-day forms — month and day
/// without the year reads natural for an old event; automated classes
/// keep the ISO form as well. English bare forms match
/// case-sensitively (the modal "may" never satisfies an anchor),
/// French bare forms case-insensitively as they are lowercase in
/// prose.
fn event_date_present(text: &str, date: NaiveDate, automated: bool) -> bool {
    let mut present = prose_dates(date)
        .iter()
        .any(|form| term_present(text, form, true))
        || french_month_day_forms(date)
            .iter()
            .any(|form| term_present(text, form, true))
        || bare_month_day_forms(date)
            .iter()
            .any(|form| term_present(text, form, false));
    if automated {
        let iso = date.to_string();
        present |= term_present(text, &iso, true);
    }
    present
}

/// French bare month-day shapes ("10 mars", "03 septembre"), matched
/// case-insensitively.
fn french_month_day_forms(date: NaiveDate) -> Vec<String> {
    let month = date.month0() as usize;
    let day = date.day();
    [day.to_string(), format!("{day:02}")]
        .into_iter()
        .map(|rendered| format!("{rendered} {}", FRENCH_MONTHS[month]))
        .collect()
}

/// One month-day-precision date found in text: the literal as written
/// and its parts. `year` is None for bare month-day mentions; bare
/// month-years ("September 2024") never parse because their number
/// token is four digits, not a day.
struct MentionedDate {
    text: String,
    month: u32,
    day: u32,
    year: Option<i32>,
}

/// Every date a reader could resolve in the text: ISO runs and prose
/// month/day sequences in both orders, with or without a year. Bare
/// English month tokens must be capitalized exactly — sentence-leading
/// "May 10 percent" stays the residue of a modal verb, not a date.
fn mentioned_dates(text: &str) -> Vec<MentionedDate> {
    let chars: Vec<char> = text.chars().collect();
    let mut mentions: Vec<MentionedDate> = Vec::new();
    let push = |mention: MentionedDate, mentions: &mut Vec<MentionedDate>| {
        if !mentions.iter().any(|m| m.text == mention.text) {
            mentions.push(mention);
        }
    };

    for (literal, date) in iso_runs(&chars) {
        push(
            MentionedDate {
                text: literal,
                month: date.month(),
                day: date.day(),
                year: Some(date.year()),
            },
            &mut mentions,
        );
    }

    let tokens: Vec<(usize, usize)> = runs(&chars, |c| c.is_alphanumeric());
    let token_at = |index: usize| -> Option<String> {
        tokens
            .get(index)
            .map(|&(start, end)| chars[start..end].iter().collect())
    };
    for index in 0..tokens.len() {
        let Some(token) = token_at(index) else {
            continue;
        };
        let following = |offset: usize| token_at(index + offset);
        if let Some(month) = month_index(&token) {
            if let Some(day) = following(1).as_deref().and_then(day_number) {
                if let Some(year) = following(2).as_deref().and_then(year_number) {
                    push(
                        MentionedDate {
                            text: format!("{token} {day}, {year}"),
                            month: month as u32 + 1,
                            day,
                            year: Some(year),
                        },
                        &mut mentions,
                    );
                } else if month_ok_yearless(&token, month) {
                    push(
                        MentionedDate {
                            text: format!("{token} {day}"),
                            month: month as u32 + 1,
                            day,
                            year: None,
                        },
                        &mut mentions,
                    );
                }
            }
        } else if let Some(day) = day_number(&token) {
            if let Some(month_token) = following(1) {
                if let Some(month) = month_index(&month_token) {
                    let year_ok = following(2).as_deref().and_then(year_number);
                    let bare_ok = month_ok_yearless(&month_token, month);
                    if let Some(year) = year_ok {
                        push(
                            MentionedDate {
                                text: format!("{day} {month_token} {year}"),
                                month: month as u32 + 1,
                                day,
                                year: Some(year),
                            },
                            &mut mentions,
                        );
                    } else if bare_ok {
                        push(
                            MentionedDate {
                                text: format!("{day} {month_token}"),
                                month: month as u32 + 1,
                                day,
                                year: None,
                            },
                            &mut mentions,
                        );
                    }
                }
            }
        }
    }
    mentions
}

/// Maximal runs of characters satisfying the predicate, as
/// (start, end) char indices.
fn runs(chars: &[char], keep: impl Fn(char) -> bool) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (index, c) in chars.iter().enumerate() {
        if keep(*c) {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            spans.push((begin, index));
        }
    }
    if let Some(begin) = start {
        spans.push((begin, chars.len()));
    }
    spans
}

fn month_index(token: &str) -> Option<usize> {
    let folded = token.to_lowercase();
    (0..12).find(|&month| {
        folded == ENGLISH_MONTHS[month].to_lowercase()
            || folded == ENGLISH_MONTHS_ABBR[month].to_lowercase()
            || (month == 8 && folded == "sept")
            || folded == FRENCH_MONTHS[month]
    })
}

/// A bare month token reads as a month only in its natural casing:
/// English names capitalized exactly, French names lowercase as they
/// appear in prose. Year-bearing mentions match case-insensitively —
/// the year settles that the token is a date.
fn month_ok_yearless(token: &str, month: usize) -> bool {
    token == ENGLISH_MONTHS[month]
        || token == ENGLISH_MONTHS_ABBR[month]
        || (month == 8 && token == "Sept")
        || token.to_lowercase() == FRENCH_MONTHS[month]
}

fn day_number(token: &str) -> Option<u32> {
    if token.len() > 2 || !token.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    token
        .parse::<u32>()
        .ok()
        .filter(|day| (1..=31).contains(day))
}

fn year_number(token: &str) -> Option<i32> {
    if token.len() != 4 || !token.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    token.parse::<i32>().ok()
}

fn nearest_year_candidates(reference: NaiveDate, month: u32, day: u32) -> Vec<NaiveDate> {
    [reference.year() - 1, reference.year(), reference.year() + 1]
        .into_iter()
        .filter_map(|year| NaiveDate::from_ymd_opt(year, month, day))
        .collect()
}

/// The candidate date, over the reference's neighboring years, that
/// lands nearest the reference.
fn nearest_year_date(reference: NaiveDate, month: u32, day: u32) -> Option<NaiveDate> {
    nearest_year_candidates(reference, month, day)
        .into_iter()
        .min_by_key(|date| (*date - reference).num_days().abs())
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

/// The anchor rule shared with emission: the code must appear as a
/// bare run, not embedded in a longer alnum sequence.
pub fn otp_code_present(text: &str, code: &str, format: OtpFormat) -> bool {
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
/// Masking matches case-insensitively but preserves the original
/// casing of everything it leaves behind — the forbidden scan's bare
/// month-day forms match case-sensitively.
fn mask_pinned_displays(job: &EmailJob, text: &str) -> String {
    let mut chars: Vec<char> = text.chars().collect();
    for display in job.spec.aliases.iter().map(|d| d.display.as_str()) {
        let needle: Vec<char> = display.chars().collect();
        if needle.is_empty() || chars.len() < needle.len() {
            continue;
        }
        for start in 0..=chars.len() - needle.len() {
            let end = start + needle.len();
            let matches = chars[start..end]
                .iter()
                .zip(&needle)
                .all(|(c, n)| c.eq_ignore_ascii_case(n));
            if matches && word_bounded(&chars, start, needle.len()) {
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
pub(crate) fn bounded_hits(haystack: &str, needle: &str, fold_case: bool) -> usize {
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

#[cfg(test)]
mod tests {
    use super::super::spec::{ContextPack, SpecCard};
    use super::strip_reply_prefix;
    use super::*;
    use crate::schema::{Flags, Participant, StyleSlot};

    fn job(class: EmailClass, send: &str, mailing_list: bool) -> EmailJob {
        EmailJob {
            email: Email {
                id: "E901".to_string(),
                thread: "T901".to_string(),
                date: send.parse().unwrap(),
                class,
                flags: Flags {
                    is_mailing_list: mailing_list,
                    ..Flags::default()
                },
                sender: Participant {
                    person: None,
                    organization: Some("Meridian Bank".to_string()),
                    alias: "Meridian Bank".to_string(),
                    address: "bulletin@meridianbank.example".to_string(),
                },
                to: Vec::new(),
                language: Language::En,
                style_slot: StyleSlot {
                    length_words: (40, 60),
                    formality: "formal".to_string(),
                    greeting_family: "none".to_string(),
                    signoff_family: "none".to_string(),
                    typo_budget: 0,
                    phone_sent: false,
                    subject_shape: "words_3_5".to_string(),
                },
                event_refs: Vec::new(),
                value_refs: Vec::new(),
                mentions: Vec::new(),
                cc: Vec::new(),
                reply_to: None,
                attachments: Vec::new(),
                method: None,
                otp: None,
                dsn: None,
                evidence: None,
                notes: None,
            },
            spec: SpecCard {
                email_id: "E901".to_string(),
                thread_id: "T901".to_string(),
                position_in_thread: 0,
                subject_pinned: None,
                cold_shape: false,
                newsletter_issue: None,
                aliases: Vec::new(),
                forbidden_aliases: Vec::new(),
                required: Vec::new(),
                forbidden: Vec::new(),
                otp: None,
                body_guidance: Vec::new(),
                subject_brief: String::new(),
                meta_terms: Vec::new(),
            },
            context: ContextPack {
                cast_directory: Vec::new(),
                matters: Vec::new(),
                timeline: Vec::new(),
                thread_state: Vec::new(),
            },
        }
    }

    fn envelope(subject: &str, body: &str) -> BodyEnvelope {
        BodyEnvelope {
            subject: subject.to_string(),
            body: body.to_string(),
            signature: None,
        }
    }

    #[test]
    fn reply_prefix_strips_through_case_folding_expansion() {
        assert_eq!(strip_reply_prefix("Re: Dİnner plans"), Some("Dİnner plans"));
        assert_eq!(
            strip_reply_prefix("FWD: RE: Dİnner plans"),
            Some("RE: Dİnner plans")
        );
        assert_eq!(strip_reply_prefix("Dİnner plans"), None);
    }

    #[test]
    fn transactional_body_dates_within_window_pass() {
        let job = job(EmailClass::Transactional, "2025-03-01T09:00:00Z", false);
        let envelope = envelope(
            "Payment received",
            "We confirm your payment received on 15 February 2025. \
             Your next statement is due 20 March 2025. Amount paid: $1,480.00.",
        );
        let mut findings = Vec::new();
        transactional_date_agreement(&job, &envelope, &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn transactional_body_date_months_from_send_fails() {
        let job = job(EmailClass::Transactional, "2026-06-15T14:00:00Z", false);
        let envelope = envelope(
            "Transfer confirmed",
            "Your transfer has been completed. The funds left your account \
             on 10 March 2026 and were delivered the same business day.",
        );
        let mut findings = Vec::new();
        transactional_date_agreement(&job, &envelope, &mut findings);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].check, "transactional-date-agreement");
        assert!(findings[0].message.contains("10 March 2026"));
        assert!(findings[0].message.contains("2026-06-15"));
        assert!(findings[0].message.contains("97 days"));
    }

    #[test]
    fn transactional_yearless_dates_resolve_to_the_nearest_year() {
        let stale_job = job(EmailClass::Transactional, "2024-09-11T09:00:00Z", false);
        let stale_body = envelope(
            "Catering order confirmed",
            "This confirms receipt of your catering order for delivery on \
             Friday, June 7. Payment was processed successfully.",
        );
        let mut findings = Vec::new();
        transactional_date_agreement(&stale_job, &stale_body, &mut findings);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].message.contains("2024-06-07"));

        let fresh_job = job(EmailClass::Transactional, "2025-03-01T09:00:00Z", false);
        let fresh_body = envelope("Order confirmed", "Your order ships on February 20.");
        let mut findings = Vec::new();
        transactional_date_agreement(&fresh_job, &fresh_body, &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn transactional_month_years_and_bare_years_are_exempt() {
        let job = job(EmailClass::Transactional, "2024-10-17T13:00:00Z", false);
        let envelope = envelope(
            "Statement confirmed",
            "Your request to download the December 2024 account statement \
             covering the 2024 period has been completed.",
        );
        let mut findings = Vec::new();
        transactional_date_agreement(&job, &envelope, &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn transactional_future_obligations_pass_inside_the_wide_band() {
        // Annual renewal ~10 months out and a next-billing date a
        // year ahead are legitimate future-dated obligations.
        let job = job(EmailClass::Transactional, "2025-06-01T09:00:00Z", false);
        let envelope = envelope(
            "Subscription renewed",
            "Your plan renews on 15 April 2026. Your next billing date \
             is 1 June 2026. Nothing further is owed today.",
        );
        let mut findings = Vec::new();
        transactional_date_agreement(&job, &envelope, &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn transactional_date_far_beyond_the_future_band_fails() {
        let job = job(EmailClass::Transactional, "2025-06-01T09:00:00Z", false);
        let envelope = envelope(
            "Warranty registered",
            "Your extended warranty is registered and expires on 15 July 2028.",
        );
        let mut findings = Vec::new();
        transactional_date_agreement(&job, &envelope, &mut findings);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].check, "transactional-date-agreement");
        assert!(findings[0].message.contains("15 July 2028"));
    }

    #[test]
    fn date_agreement_scans_only_transactional_class() {
        let envelope = envelope(
            "Follow-up",
            "As discussed on 10 March 2026, the deadline moved back.",
        );
        for class in [EmailClass::Personal, EmailClass::Notification] {
            let job = job(class, "2026-06-15T09:00:00Z", false);
            let mut findings = Vec::new();
            transactional_date_agreement(&job, &envelope, &mut findings);
            assert!(findings.is_empty(), "{class:?}: {findings:?}");
        }
    }

    #[test]
    fn unsubscribe_reply_instruction_fails_against_https_entry() {
        let job = job(EmailClass::Newsletter, "2024-12-01T13:00:00Z", true);
        let findings = unsubscribe_mismatches(
            &job.spec.email_id,
            list_unsubscribe_entry(&job.email).unwrap(),
            "You received this from bulletin-list@meridianbank.example. To unsubscribe,\n\
             reply with the subject \"unsubscribe\".",
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].check, "unsubscribe-consistency");
        assert!(findings[0].message.contains("reply with the subject"));
        assert!(findings[0].message.contains("https"));
    }

    #[test]
    fn unsubscribe_french_reply_instruction_fails_against_https_entry() {
        let findings = unsubscribe_mismatches(
            "E901",
            UnsubscribeEntry {
                https: true,
                mailto: true,
            },
            "Merci de votre lecture. Pour vous désabonner, répondez à ce courriel.",
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].message.contains("désabonner"));
    }

    #[test]
    fn unsubscribe_click_instruction_passes_against_https_entry() {
        let findings = unsubscribe_mismatches(
            "E901",
            UnsubscribeEntry {
                https: true,
                mailto: true,
            },
            "Prefer not to hear from us? Click the link below to unsubscribe.",
        );
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn unsubscribe_click_instruction_fails_against_mailto_only_entry() {
        let findings = unsubscribe_mismatches(
            "E901",
            UnsubscribeEntry {
                https: false,
                mailto: true,
            },
            "Visit our preferences page and click here to unsubscribe at any time.",
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].message.contains("mailto"));
    }

    #[test]
    fn unsubscribe_address_pointers_and_question_replies_are_not_instructions() {
        let entry = UnsubscribeEntry {
            https: true,
            mailto: true,
        };
        for body in [
            "Unsubscribe anytime: news-list@fieldnotesweekly.example.",
            "To unsubscribe, email unsubscribe@fieldnotesweekly.example.",
            "To manage your membership, use the link included at the bottom \
             of every list message.",
            "Questions? Reply to this email or write to info@halcyoncafe.example.",
        ] {
            let findings = unsubscribe_mismatches("E901", entry, body);
            assert!(findings.is_empty(), "{body}: {findings:?}");
        }
    }

    #[test]
    fn unsubscribe_needs_the_words_in_one_sentence() {
        let entry = UnsubscribeEntry {
            https: true,
            mailto: true,
        };
        let findings = unsubscribe_mismatches(
            "E901",
            entry,
            "Reply to confirm your attendance. Unsubscribe links are in the footer.",
        );
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn unsubscribe_scans_only_mail_that_carries_the_entry() {
        let job = job(EmailClass::Personal, "2026-01-17T09:00:00Z", false);
        let envelope = envelope("Note", "To unsubscribe, reply with the word stop.");
        let mut findings = Vec::new();
        unsubscribe_consistency(&job, &envelope, &mut findings);
        assert!(findings.is_empty(), "{findings:?}");
    }

    #[test]
    fn validate_email_registers_both_new_checks() {
        let job = job(EmailClass::Transactional, "2026-06-15T14:00:00Z", true);
        let envelope = envelope(
            "Transfer confirmed",
            "The funds left your account on 10 March 2026. To unsubscribe,\n\
             reply with the subject \"unsubscribe\".",
        );
        let checks: Vec<&str> = validate_email(&job, &envelope)
            .iter()
            .map(|finding| finding.check)
            .collect();
        assert!(
            checks.contains(&"transactional-date-agreement"),
            "{checks:?}"
        );
        assert!(checks.contains(&"unsubscribe-consistency"), "{checks:?}");
    }
}
