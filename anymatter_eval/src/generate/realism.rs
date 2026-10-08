//! Realism conformance: the corpus's human-mail texture measured
//! against the real-mail yardstick, never against the corpus itself
//! (docs/style-guide-realism.md §3). Pure — no LLM, no filesystem;
//! every verdict reports its measured number, its band, and its n, and
//! every band comes from the style guide.

use super::corpus::{normalize_subject, sender_key, starts_with_word, Verdict};
use super::spec::{BodyEnvelope, EmailJob};
use super::validate::strip_reply_prefix;
use crate::lint::evidence::strict_count_matters;
use crate::schema::{EmailClass, EvidenceProfile, Language, World};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const GREETING_NONE_VOCATIVE: (f64, f64) = (0.45, 0.60);
const GREETING_HI_HEY: (f64, f64) = (0.25, 0.40);
const GREETING_DEAR_MAX: f64 = 0.05;
const SIGNOFF_NONE_BARE: (f64, f64) = (0.55, 0.70);
const SIGNOFF_CLOSER: (f64, f64) = (0.30, 0.45);
const SUBJECT_EMPTY: (f64, f64) = (0.01, 0.03);
const SUBJECT_LE2: (f64, f64) = (0.15, 0.25);
const SUBJECT_MID: (f64, f64) = (0.40, 0.55);
const SUBJECT_SIX: (f64, f64) = (0.22, 0.35);
const SUBJECT_MEAN: (f64, f64) = (4.2, 5.2);
const ORIGINALS_MEDIAN: (f64, f64) = (70.0, 100.0);
const ORIGINALS_LONG_SHARE: (f64, f64) = (0.07, 0.15);
const REPLY_RATIO: (f64, f64) = (1.2, 1.6);
const TYPO_CARRIER: (f64, f64) = (0.05, 0.07);
const VOICE_SPREAD_FLOOR: f64 = 4.0;
const FRENCH_SHARE: (f64, f64) = (0.17, 0.21);
const EVIDENCE_RATE: (f64, f64) = (0.65, 0.88);
const PROFILE_FULLY: (f64, f64) = (0.20, 0.30);
const PROFILE_LOOSE: (f64, f64) = (0.50, 0.65);
const PROFILE_MUTE: (f64, f64) = (0.10, 0.20);
const SOURCE: &str = "(style-guide-realism §3)";
/// The bands are statistical: below this many accepted human emails a
/// corpus cannot express them, so the envelope-side verdicts report
/// vacuous passes instead of noise. The real corpus sits far above.
const MEASUREMENT_FLOOR: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenerKind {
    None,
    Vocative,
    Hi,
    Hey,
    Dear,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignoffKind {
    None,
    BareName,
    Closer,
}

const OTHER_GREETINGS: &[&str] = &[
    "hello",
    "good morning",
    "good afternoon",
    "good evening",
    "greetings",
    "salutations",
    "morning",
    "bonjour",
];

const CLOSER_LEADS: &[&str] = &[
    "thanks",
    "thank you",
    "best",
    "cheers",
    "regards",
    "warm regards",
    "best regards",
    "talk soon",
];

const SENTENCE_PUNCT: &[char] = &['.', '!', '?', ';', '…'];

pub fn check(
    world: &World,
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
) -> Vec<Verdict> {
    let human = accepted(jobs, envelopes)
        .iter()
        .filter(|job| is_human(job))
        .count();
    if human < MEASUREMENT_FLOOR {
        let detail = format!(
            "{human} human emails below the realism measurement floor ({MEASUREMENT_FLOOR}); bands are statistical"
        );
        return [
            "greeting-mix",
            "signoff-mix",
            "subject-shapes",
            "length-originals",
            "reply-ratio",
            "messiness",
            "voice-spread",
            "french-share",
            "thread-law",
        ]
        .into_iter()
        .map(|name| pass(name, &detail))
        .chain([anchoring_band(world)])
        .collect();
    }
    vec![
        greeting_mix(jobs, envelopes),
        signoff_mix(jobs, envelopes),
        subject_shapes(jobs, envelopes),
        length_originals(jobs, envelopes),
        reply_ratio(jobs, envelopes),
        messiness(jobs, envelopes),
        voice_spread(jobs, envelopes),
        french_share(jobs, envelopes),
        anchoring_band(world),
        thread_law(jobs, envelopes),
    ]
}

/// The opener taxonomy for the greeting bands: a greeting word
/// (hi/hey/dear), another known greeting (hello, good morning —
/// other), a bare vocative ("Marc," — a capitalized token ending in a
/// comma within the first three tokens), or no greeting at all (the
/// body opens with content).
pub fn opener_kind(body: &str) -> OpenerKind {
    let Some(first) = body.lines().map(str::trim).find(|line| !line.is_empty()) else {
        return OpenerKind::None;
    };
    let lowered = first.to_lowercase();
    if starts_with_word(&lowered, "hi") {
        return OpenerKind::Hi;
    }
    if starts_with_word(&lowered, "hey") {
        return OpenerKind::Hey;
    }
    if starts_with_word(&lowered, "dear") {
        return OpenerKind::Dear;
    }
    if OTHER_GREETINGS
        .iter()
        .any(|word| starts_with_word(&lowered, word))
    {
        return OpenerKind::Other;
    }
    let vocative = first.split_whitespace().take(3).any(|token| {
        token.ends_with(',')
            && token.chars().next().is_some_and(char::is_uppercase)
            && token.chars().any(char::is_alphabetic)
    });
    if vocative {
        OpenerKind::Vocative
    } else {
        OpenerKind::None
    }
}

/// The sign-off taxonomy over the closing lines: a known closer lead
/// word on the last line — or on the line above a lone capitalized
/// first name ("Thanks,\nSarah"), the shape the slot directives teach —
/// a lone 1–2 token capitalized line with no sentence punctuation (a
/// bare name), or nothing that reads as a sign-off.
pub fn signoff_kind(body: &str) -> SignoffKind {
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(last) = lines.last().copied() else {
        return SignoffKind::None;
    };
    let lowered = last.to_lowercase();
    if CLOSER_LEADS
        .iter()
        .any(|lead| starts_with_word(&lowered, lead))
    {
        return SignoffKind::Closer;
    }
    let tokens: Vec<&str> = last.split_whitespace().collect();
    let bare_name = (1..=2).contains(&tokens.len())
        && tokens[0]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() && c.is_uppercase())
        && !tokens
            .iter()
            .any(|token| token.chars().any(|c| SENTENCE_PUNCT.contains(&c)));
    if bare_name {
        let penultimate_opens_closer = lines
            .len()
            .checked_sub(2)
            .and_then(|index| lines.get(index))
            .is_some_and(|line| {
                // A closing closer line is short; a sentence like
                // "Thanks so much for walking me through it." is body
                // content that merely opens with the lead word.
                line.split_whitespace().count() <= 3 && {
                    let line_lowered = line.to_lowercase();
                    CLOSER_LEADS
                        .iter()
                        .any(|lead| starts_with_word(&line_lowered, lead))
                }
            });
        if penultimate_opens_closer {
            return SignoffKind::Closer;
        }
        SignoffKind::BareName
    } else {
        SignoffKind::None
    }
}

/// Whitespace tokens of a subject after stripping Re:/Fwd: prefixes —
/// the unit of the subject-shape bands.
pub fn subject_words(subject: &str) -> usize {
    let mut rest = subject.trim();
    while let Some(tail) = strip_reply_prefix(rest) {
        rest = tail;
    }
    rest.split_whitespace().count()
}

fn greeting_mix(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let population: Vec<&EmailJob> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| job.email.class == EmailClass::Personal)
        .filter(|job| job.email.language == Language::En)
        .filter(|job| !job.spec.cold_shape)
        .collect();
    if population.is_empty() {
        return pass("greeting-mix", "no EN personal bodies");
    }
    let mut counts = HashMap::new();
    for job in &population {
        *counts
            .entry(opener_kind(&envelopes[&job.spec.email_id].body))
            .or_default() += 1usize;
    }
    let pick = |kind: OpenerKind| counts.get(&kind).copied().unwrap_or(0);
    let n = population.len() as f64;
    let silent = (pick(OpenerKind::None) + pick(OpenerKind::Vocative)) as f64 / n;
    let hi_hey = (pick(OpenerKind::Hi) + pick(OpenerKind::Hey)) as f64 / n;
    let dear = pick(OpenerKind::Dear) as f64 / n;
    Verdict {
        name: "greeting-mix",
        pass: in_band(silent, GREETING_NONE_VOCATIVE)
            && in_band(hi_hey, GREETING_HI_HEY)
            && dear <= GREETING_DEAR_MAX,
        detail: format!(
            "none+vocative {:.2} (band {}), hi+hey {:.2} (band {}), dear {:.2} (≤{:.2}), n={} {}",
            silent,
            band(GREETING_NONE_VOCATIVE),
            hi_hey,
            band(GREETING_HI_HEY),
            dear,
            GREETING_DEAR_MAX,
            population.len(),
            SOURCE
        ),
    }
}

fn signoff_mix(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let population: Vec<&EmailJob> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| job.email.class == EmailClass::Personal)
        .filter(|job| job.email.language == Language::En)
        .filter(|job| !job.spec.cold_shape)
        .collect();
    if population.is_empty() {
        return pass("signoff-mix", "no EN personal bodies");
    }
    let mut counts = HashMap::new();
    for job in &population {
        // A closer may land as the signature block below the body —
        // the same surface the sign-off validator accepts.
        let composed = match &envelopes[&job.spec.email_id].signature {
            Some(signature) => {
                format!("{}\n{}", envelopes[&job.spec.email_id].body, signature)
            }
            None => envelopes[&job.spec.email_id].body.clone(),
        };
        *counts.entry(signoff_kind(&composed)).or_default() += 1usize;
    }
    let pick = |kind: SignoffKind| counts.get(&kind).copied().unwrap_or(0);
    let n = population.len() as f64;
    let none_bare = (pick(SignoffKind::None) + pick(SignoffKind::BareName)) as f64 / n;
    let closer = pick(SignoffKind::Closer) as f64 / n;
    Verdict {
        name: "signoff-mix",
        pass: in_band(none_bare, SIGNOFF_NONE_BARE) && in_band(closer, SIGNOFF_CLOSER),
        detail: format!(
            "none+bare_name {:.2} (band {}), short closers {:.2} (band {}), n={} {}",
            none_bare,
            band(SIGNOFF_NONE_BARE),
            closer,
            band(SIGNOFF_CLOSER),
            population.len(),
            SOURCE
        ),
    }
}

fn subject_shapes(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let population: Vec<&EmailJob> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| is_human(job) && job.spec.position_in_thread == 0)
        .collect();
    if population.is_empty() {
        return pass("subject-shapes", "no original human emails");
    }
    let n = population.len();
    let mut empty = 0;
    let mut le2 = 0;
    let mut mid = 0;
    let mut six = 0;
    let mut total_words = 0usize;
    for job in &population {
        let subject = envelopes[&job.spec.email_id].subject.trim();
        if subject.is_empty() {
            empty += 1;
            continue;
        }
        match subject_words(subject) {
            1..=2 => le2 += 1,
            3..=5 => mid += 1,
            _ => six += 1,
        }
        total_words += subject_words(subject);
    }
    let share = |count: usize| count as f64 / n as f64;
    let mean = total_words as f64 / n as f64;
    Verdict {
        name: "subject-shapes",
        pass: in_band(share(empty), SUBJECT_EMPTY)
            && in_band(share(le2), SUBJECT_LE2)
            && in_band(share(mid), SUBJECT_MID)
            && in_band(share(six), SUBJECT_SIX)
            && in_band(mean, SUBJECT_MEAN),
        detail: format!(
            "empty {:.2} (band {}), ≤2w {:.2} (band {}), 3–5w {:.2} (band {}), 6+w {:.2} (band {}), mean {:.1} (band {:.1}–{:.1}), n={n} {}",
            share(empty),
            band(SUBJECT_EMPTY),
            share(le2),
            band(SUBJECT_LE2),
            share(mid),
            band(SUBJECT_MID),
            share(six),
            band(SUBJECT_SIX),
            mean,
            SUBJECT_MEAN.0,
            SUBJECT_MEAN.1,
            SOURCE
        ),
    }
}

fn length_originals(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let originals = body_lengths(jobs, envelopes, false);
    if originals.is_empty() {
        return pass("length-originals", "no original human emails");
    }
    let median = median(&originals);
    let long = originals.iter().filter(|&&words| words >= 500).count();
    let long_share = long as f64 / originals.len() as f64;
    Verdict {
        name: "length-originals",
        pass: in_band(median, ORIGINALS_MEDIAN) && in_band(long_share, ORIGINALS_LONG_SHARE),
        detail: format!(
            "median {:.0} words (band {:.0}–{:.0}), ≥500-word share {:.2} (band {}), n={} {}",
            median,
            ORIGINALS_MEDIAN.0,
            ORIGINALS_MEDIAN.1,
            long_share,
            band(ORIGINALS_LONG_SHARE),
            originals.len(),
            SOURCE
        ),
    }
}

fn reply_ratio(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let originals = body_lengths(jobs, envelopes, false);
    let replies = body_lengths(jobs, envelopes, true);
    if originals.is_empty() || replies.is_empty() {
        return pass("reply-ratio", "no original+reply pair to compare");
    }
    let original_median = median(&originals);
    let reply_median = median(&replies);
    if original_median == 0.0 {
        return pass("reply-ratio", "originals have no words");
    }
    let ratio = reply_median / original_median;
    Verdict {
        name: "reply-ratio",
        pass: in_band(ratio, REPLY_RATIO),
        detail: format!(
            "reply/original median ratio {:.2} (band {:.1}–{:.1}); replies n={} median {:.0}, originals n={} median {:.0} {}",
            ratio,
            REPLY_RATIO.0,
            REPLY_RATIO.1,
            replies.len(),
            reply_median,
            originals.len(),
            original_median,
            SOURCE
        ),
    }
}

fn messiness(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let population: Vec<&EmailJob> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| is_human(job))
        .collect();
    if population.is_empty() {
        return pass("messiness", "no human emails");
    }
    let carriers = population
        .iter()
        .filter(|job| job.email.style_slot.typo_budget >= 1)
        .count();
    let share = carriers as f64 / population.len() as f64;
    Verdict {
        name: "messiness",
        pass: in_band(share, TYPO_CARRIER),
        detail: format!(
            "typo-carrier share {:.2} (band {}), n={} {}",
            share,
            band(TYPO_CARRIER),
            population.len(),
            SOURCE
        ),
    }
}

fn voice_spread(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let mut by_sender: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for job in accepted(jobs, envelopes) {
        if !is_human(job) {
            continue;
        }
        by_sender.entry(sender_key(job)).or_default().push(
            envelopes[&job.spec.email_id]
                .body
                .split_whitespace()
                .count(),
        );
    }
    let mut medians: Vec<f64> = by_sender
        .values()
        .filter(|lengths| lengths.len() >= 3)
        .map(|lengths| {
            let mut sorted = lengths.clone();
            sorted.sort_unstable();
            median(&sorted)
        })
        .collect();
    medians.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if medians.len() < 2 {
        return pass("voice-spread", "fewer than 2 senders with 3+ human emails");
    }
    let p10 = percentile(&medians, 0.10);
    let p90 = percentile(&medians, 0.90);
    let ratio = if p10 > 0.0 { p90 / p10 } else { f64::INFINITY };
    Verdict {
        name: "voice-spread",
        pass: ratio >= VOICE_SPREAD_FLOOR,
        detail: format!(
            "p90/p10 of per-sender medians {:.1} (floor {:.1}), p10 {:.0} / p90 {:.0}, senders n={} {}",
            ratio,
            VOICE_SPREAD_FLOOR,
            p10,
            p90,
            medians.len(),
            SOURCE
        ),
    }
}

fn french_share(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    // Personal mail only: calendar mail is institution machine mail and
    // never carries the personal-language invariant.
    let population: Vec<&EmailJob> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| job.email.class == EmailClass::Personal)
        .collect();
    if population.is_empty() {
        return pass("french-share", "no personal emails");
    }
    let fr = population
        .iter()
        .filter(|job| job.email.language == Language::Fr)
        .count();
    let share = fr as f64 / population.len() as f64;
    Verdict {
        name: "french-share",
        pass: in_band(share, FRENCH_SHARE),
        detail: format!(
            "FR share of personal mail {:.2} (band {}), n={} {}",
            share,
            band(FRENCH_SHARE),
            population.len(),
            SOURCE
        ),
    }
}

/// World-side anchoring numbers: the overall member-evidence rate, the
/// strict-count matters' rates (the gate enforces 1.00; this verdict
/// reports them), and the evidence-profile shares.
fn anchoring_band(world: &World) -> Verdict {
    let emails: HashMap<&str, &crate::schema::Email> =
        world.emails.iter().map(|e| (e.id.as_str(), e)).collect();
    let memberships: Vec<&crate::schema::Email> = world
        .matters
        .iter()
        .flat_map(|matter| &matter.emails)
        .filter_map(|link| emails.get(link.email.as_str()).copied())
        .collect();
    if memberships.is_empty() {
        return pass("anchoring-band", "no matter memberships");
    }
    let evidenced = memberships
        .iter()
        .filter(|email| email.evidence.is_some())
        .count();
    let rate = evidenced as f64 / memberships.len() as f64;
    let strict = strict_count_matters(&world.queries);
    let strict_matters: Vec<&crate::schema::Matter> = world
        .matters
        .iter()
        .filter(|matter| strict.contains(&matter.id))
        .collect();
    let strict_rate = |matter: &crate::schema::Matter| {
        let members: Vec<&crate::schema::Email> = matter
            .emails
            .iter()
            .filter_map(|link| emails.get(link.email.as_str()).copied())
            .collect();
        if members.is_empty() {
            return 0.0;
        }
        let hit = members
            .iter()
            .filter(|email| email.evidence.is_some())
            .count();
        hit as f64 / members.len() as f64
    };
    let strict_min = strict_matters
        .iter()
        .map(|matter| strict_rate(matter))
        .fold(f64::INFINITY, f64::min);
    let strict_ok = strict_matters.is_empty() || strict_min == 1.0;
    let profiled = world
        .matters
        .iter()
        .filter(|matter| matter.evidence_profile.is_some())
        .count();
    let profile_share = |profile: EvidenceProfile| {
        world
            .matters
            .iter()
            .filter(|matter| matter.evidence_profile == Some(profile))
            .count() as f64
            / profiled as f64
    };
    let (profiles_ok, profiles_detail) = if profiled == 0 {
        (true, "no profiled matters".to_string())
    } else {
        let fully = profile_share(EvidenceProfile::FullyEvidenced);
        let loose = profile_share(EvidenceProfile::Loose);
        let mute = profile_share(EvidenceProfile::NearlyMute);
        (
            in_band(fully, PROFILE_FULLY)
                && in_band(loose, PROFILE_LOOSE)
                && in_band(mute, PROFILE_MUTE),
            format!(
                "profiles fully {:.2}/{}, loose {:.2}/{}, mute {:.2}/{} of {} matters",
                fully,
                band(PROFILE_FULLY),
                loose,
                band(PROFILE_LOOSE),
                mute,
                band(PROFILE_MUTE),
                profiled
            ),
        )
    };
    let strict_detail = if strict_matters.is_empty() {
        "no strict-count matters".to_string()
    } else {
        format!(
            "strict-count min {:.2} over {} matters (must be 1.00)",
            strict_min,
            strict_matters.len()
        )
    };
    Verdict {
        name: "anchoring-band",
        pass: in_band(rate, EVIDENCE_RATE) && strict_ok && profiles_ok,
        detail: format!(
            "member-evidence {:.2} (band {}), {}, {}, {}",
            rate,
            band(EVIDENCE_RATE),
            strict_detail,
            profiles_detail,
            SOURCE
        ),
    }
}

fn thread_law(jobs: &[EmailJob], envelopes: &BTreeMap<String, BodyEnvelope>) -> Verdict {
    let mut by_thread: BTreeMap<&str, Vec<&EmailJob>> = BTreeMap::new();
    for job in accepted(jobs, envelopes) {
        by_thread
            .entry(job.spec.thread_id.as_str())
            .or_default()
            .push(job);
    }
    let mut multi_subject = 0usize;
    let mut offenders = Vec::new();
    for (thread_id, group) in &by_thread {
        let forms: Vec<String> = group
            .iter()
            .map(|job| normalize_subject(&envelopes[&job.spec.email_id].subject))
            .filter(|subject| !subject.is_empty())
            .collect();
        if forms.len() < 2 {
            continue;
        }
        multi_subject += 1;
        let distinct: BTreeSet<&str> = forms.iter().map(String::as_str).collect();
        if distinct.len() > 1 {
            offenders.push(format!(
                "{} carries {} subjects: {}",
                thread_id,
                distinct.len(),
                forms.join(" | ")
            ));
        }
    }
    Verdict {
        name: "thread-law",
        pass: offenders.is_empty(),
        detail: format!(
            "{} of {} multi-subject threads rewrote mid-thread (band 0){} {}",
            offenders.len(),
            multi_subject,
            if offenders.is_empty() {
                String::new()
            } else {
                format!(": {}", offenders.join("; "))
            },
            SOURCE
        ),
    }
}

fn accepted<'a>(
    jobs: &'a [EmailJob],
    envelopes: &'a BTreeMap<String, BodyEnvelope>,
) -> Vec<&'a EmailJob> {
    jobs.iter()
        .filter(|job| envelopes.contains_key(&job.spec.email_id))
        .collect()
}

fn is_human(job: &EmailJob) -> bool {
    !job.email.class.is_automated()
}

/// Sorted body word counts of human accepted emails: originals
/// (thread position 0) when `reply` is false, replies (position > 0)
/// when true.
fn body_lengths(
    jobs: &[EmailJob],
    envelopes: &BTreeMap<String, BodyEnvelope>,
    reply: bool,
) -> Vec<usize> {
    let mut lengths: Vec<usize> = accepted(jobs, envelopes)
        .into_iter()
        .filter(|job| is_human(job))
        .filter(|job| (job.spec.position_in_thread > 0) == reply)
        .map(|job| {
            envelopes[&job.spec.email_id]
                .body
                .split_whitespace()
                .count()
        })
        .collect();
    lengths.sort_unstable();
    lengths
}

fn pass(name: &'static str, detail: &str) -> Verdict {
    Verdict {
        name,
        pass: true,
        detail: detail.to_string(),
    }
}

fn in_band(value: f64, limits: (f64, f64)) -> bool {
    value >= limits.0 && value <= limits.1
}

fn band(limits: (f64, f64)) -> String {
    format!("{:.2}-{:.2}", limits.0, limits.1)
}

fn median(sorted: &[usize]) -> f64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2] as f64
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) as f64 / 2.0
    }
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let n = sorted.len();
    if n == 1 {
        return sorted[0];
    }
    let rank = fraction * (n - 1) as f64;
    let low = rank.floor() as usize;
    let high = rank.ceil() as usize;
    let frac = rank - low as f64;
    sorted[low] + (sorted[high] - sorted[low]) * frac
}

#[cfg(test)]
mod tests {
    use super::{opener_kind, signoff_kind, subject_words, OpenerKind, SignoffKind};

    #[test]
    fn opener_kinds_split_greetings_vocatives_and_content_starts() {
        assert_eq!(opener_kind("Hi Marc,\n\nThe draft landed."), OpenerKind::Hi);
        assert_eq!(opener_kind("Hey Sarah,"), OpenerKind::Hey);
        assert_eq!(opener_kind("Dear Dr Rao,"), OpenerKind::Dear);
        assert_eq!(
            opener_kind("Hello again,\n\nQuick note."),
            OpenerKind::Other
        );
        assert_eq!(opener_kind("Good morning team,"), OpenerKind::Other);
        assert_eq!(opener_kind("Morning all,"), OpenerKind::Other);
        assert_eq!(opener_kind("Bonjour Sarah,\n\n"), OpenerKind::Other);
        assert_eq!(
            opener_kind("Marc,\n\nThanks for the note."),
            OpenerKind::Vocative
        );
        assert_eq!(
            opener_kind("Well Sarah, I think we ship."),
            OpenerKind::Vocative
        );
        assert_eq!(
            opener_kind("The kiln batch cooled overnight."),
            OpenerKind::None
        );
        assert_eq!(
            opener_kind("—thanks for the note; here is where things stand."),
            OpenerKind::None
        );
        assert_eq!(opener_kind(""), OpenerKind::None);
        assert_eq!(opener_kind("hiya, quick one"), OpenerKind::None);
    }

    #[test]
    fn signoff_kinds_split_closers_bare_names_and_none() {
        assert_eq!(signoff_kind("body\n\nThanks,"), SignoffKind::Closer);
        assert_eq!(signoff_kind("body\n\nThank you!"), SignoffKind::Closer);
        assert_eq!(signoff_kind("body\n\nBest regards,"), SignoffKind::Closer);
        assert_eq!(signoff_kind("body\n\nTalk soon,"), SignoffKind::Closer);
        assert_eq!(signoff_kind("body\n\nWarm regards,"), SignoffKind::Closer);
        assert_eq!(signoff_kind("body\n\nMarc"), SignoffKind::BareName);
        assert_eq!(signoff_kind("body\n\nSarah Chen"), SignoffKind::BareName);
        assert_eq!(signoff_kind("body\n\nSee you tomorrow."), SignoffKind::None);
        assert_eq!(
            signoff_kind("body\n\nThe crate arrived without the invoice."),
            SignoffKind::None
        );
        assert_eq!(signoff_kind(""), SignoffKind::None);
        assert_eq!(
            signoff_kind("Thanks so much for walking me through it.\n\nMarc"),
            SignoffKind::BareName
        );
    }

    #[test]
    fn subject_words_strips_prefixes_and_counts_whitespace_tokens() {
        assert_eq!(subject_words("Re: RE: two words"), 2);
        assert_eq!(subject_words("Fwd: a b c d e f g"), 7);
        assert_eq!(subject_words(""), 0);
        assert_eq!(subject_words("   "), 0);
        assert_eq!(subject_words("one"), 1);
    }
}
