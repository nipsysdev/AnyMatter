//! Deterministic degradation of generated bodies (the "real-ifier").
//! Pure function over (body, style slot, seed, severity) applied at
//! render time; the frozen `bodies/` JSON files are never rewritten.

use crate::schema::StyleSlot;
use chrono::{DateTime, Datelike, Timelike, Utc};

/// Scenario-level dial. Per-email intensity is sampled around it by
/// [`effective_intensity`]; `None` is a guaranteed byte-identical
/// passthrough.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    None,
    Light,
    Moderate,
    Heavy,
}

pub struct RealifyContext<'a> {
    pub parent_body: Option<&'a str>,
    pub parent_alias: Option<&'a str>,
    pub parent_date: Option<DateTime<Utc>>,
    pub style: &'a StyleSlot,
    pub severity: Severity,
    pub seed: u64,
    /// Strings that must survive verbatim: alias surface forms, OTP
    /// codes, canonical values, required anchors.
    pub protected: Vec<String>,
    pub signature: Option<&'a str>,
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: u64) -> u64 {
        if bound == 0 {
            0
        } else {
            self.next() % bound
        }
    }
}

/// The dial sets the distribution center, not a clamp: each email lands
/// on the dial's intensity 60% of the time, one step up 25%, one step
/// down 15%. Dial `None` never leaves passthrough.
pub fn effective_intensity(severity: Severity, seed: u64) -> u8 {
    let base = severity as u8;
    if base == 0 {
        return 0;
    }
    let mut rng = Rng::new(seed);
    match rng.below(100) {
        0..=59 => base,
        60..=84 => (base + 1).min(3),
        _ => (base - 1).max(1),
    }
}

pub fn realify(body: &str, ctx: &RealifyContext<'_>) -> String {
    if ctx.severity == Severity::None {
        return body.to_string();
    }
    let typo_rng = Rng::new(ctx.seed);
    let intensity = effective_intensity(ctx.severity, ctx.seed);
    let mut text = inject_typos(
        body,
        ctx.style.typo_budget as usize,
        intensity,
        &ctx.protected,
        typo_rng,
    );
    let mut rng = Rng::new(ctx.seed ^ 0x9E37_79B9_7F4A_7C15);
    text = rewrap(&text, ctx.style.phone_sent, &mut rng);
    text.push_str(&signature_block(
        ctx.signature,
        intensity,
        ctx.style.phone_sent,
        &mut rng,
    ));
    match ctx.parent_body {
        Some(parent) if !parent.trim().is_empty() => {
            let mut quote_rng = Rng::new(ctx.seed ^ 0x5177_1EA5_5EED_0FF5);
            let quote = quote_block(
                parent,
                ctx.parent_alias,
                ctx.parent_date,
                intensity,
                is_french(ctx.style, body),
                &mut quote_rng,
            );
            format!("{quote}{text}")
        }
        _ => text,
    }
}

fn protected_spans(body: &str, protected: &[String]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    for needle in protected {
        let mut from = 0;
        while let Some(found) = body[from..].find(needle.as_str()) {
            let start = from + found;
            spans.push((start, start + needle.len()));
            from = start + needle.len().max(1);
        }
    }
    spans
}

fn word_tokens(line: &str) -> Vec<(usize, String)> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    for (index, ch) in line.char_indices() {
        if ch.is_alphanumeric() {
            if start.is_none() {
                start = Some(index);
            }
        } else if let Some(begin) = start.take() {
            tokens.push((begin, line[begin..index].to_string()));
        }
    }
    if let Some(begin) = start {
        tokens.push((begin, line[begin..].to_string()));
    }
    tokens
}

fn overlaps(spans: &[(usize, usize)], start: usize, end: usize) -> bool {
    spans.iter().any(|(s, e)| start < *e && *s < end)
}

fn edit_word(word: &str, rng: &mut Rng) -> String {
    let chars: Vec<char> = word.chars().collect();
    let interior = chars.len() - 2;
    match rng.below(3) {
        0 => {
            let pos = 1 + rng.below(interior as u64) as usize;
            let mut out = chars.clone();
            out.insert(pos, chars[pos]);
            out.into_iter().collect()
        }
        1 => {
            let pos = 1 + rng.below(interior as u64) as usize;
            let mut out = chars.clone();
            out.remove(pos);
            out.into_iter().collect()
        }
        _ => {
            let pos = 1 + rng.below((interior - 1).max(1) as u64) as usize;
            let mut out = chars.clone();
            out.swap(pos, pos + 1);
            out.into_iter().collect()
        }
    }
}

fn inject_typos(
    body: &str,
    budget: usize,
    intensity: u8,
    protected: &[String],
    mut rng: Rng,
) -> String {
    let cap = match intensity {
        0 => 0,
        1 => 1,
        _ => usize::MAX,
    };
    let wanted = budget.min(cap);
    if wanted == 0 {
        return body.to_string();
    }
    let spans = protected_spans(body, protected);
    let mut candidates: Vec<(usize, String)> = Vec::new();
    let mut line_start = 0;
    for line in body.lines() {
        let line_end = line_start + line.len();
        if !line.starts_with('>') {
            for (offset, word) in word_tokens(line) {
                let start = line_start + offset;
                let end = start + word.len();
                if word.chars().count() >= 5 && !overlaps(&spans, start, end) {
                    candidates.push((start, word));
                }
            }
        }
        line_start = line_end + 1;
    }
    for index in (1..candidates.len()).rev() {
        let swap = rng.below((index + 1) as u64) as usize;
        candidates.swap(index, swap);
    }
    let mut chosen: Vec<(usize, String)> = candidates.into_iter().take(wanted).collect();
    chosen.sort_by_key(|(offset, _)| *offset);
    let mut out = body.to_string();
    // Back-to-front so earlier offsets stay valid after each splice.
    for (offset, word) in chosen.iter().rev() {
        let start = *offset;
        let end = start + word.len();
        let edited = edit_word(word, &mut rng);
        out.replace_range(start..end, &edited);
    }
    out
}

fn wrap_line(text: &str, width: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current = word.to_string();
        } else if current.chars().count() + 1 + word.chars().count() <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines.join("\n")
}

const DESKTOP_WIDTH_MIN: u64 = 62;
const DESKTOP_WIDTH_SPAN: u64 = 39;
const PHONE_WIDTH_MIN: u64 = 60;
const PHONE_WIDTH_SPAN: u64 = 11;
/// Chance a phone-sent body has its paragraphs joined (no blank
/// lines) — the run-on look of thumb-typed mail.
const PHONE_JOIN_CHANCE_OUT_OF_TEN: u64 = 3;

fn rewrap(body: &str, phone_sent: bool, rng: &mut Rng) -> String {
    let width = if phone_sent {
        PHONE_WIDTH_MIN + rng.below(PHONE_WIDTH_SPAN)
    } else {
        DESKTOP_WIDTH_MIN + rng.below(DESKTOP_WIDTH_SPAN)
    } as usize;
    let join_paragraphs = phone_sent && rng.below(10) < PHONE_JOIN_CHANCE_OUT_OF_TEN;
    let mut out: Vec<String> = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    for line in body.lines() {
        if line.is_empty() {
            wrap_paragraph(&mut paragraph, &mut out, width);
            out.push(String::new());
        } else if line.starts_with('>') {
            wrap_paragraph(&mut paragraph, &mut out, width);
            out.push(line.to_string());
        } else {
            paragraph.push(line);
        }
    }
    wrap_paragraph(&mut paragraph, &mut out, width);
    let mut text = out.join("\n");
    if join_paragraphs {
        while text.contains("\n\n\n") {
            text = text.replace("\n\n\n", "\n\n");
        }
        text = text.replace("\n\n", "\n");
    }
    text
}

fn wrap_paragraph(paragraph: &mut Vec<&str>, out: &mut Vec<String>, width: usize) {
    if paragraph.is_empty() {
        return;
    }
    let joined = paragraph.join(" ");
    out.push(wrap_line(&joined, width));
    paragraph.clear();
}

fn signature_block(
    signature: Option<&str>,
    intensity: u8,
    phone_sent: bool,
    rng: &mut Rng,
) -> String {
    let mut block = String::new();
    if let Some(sig) = signature {
        let separator = match intensity {
            0 | 1 => "-- ",
            2 => {
                if rng.below(10) < 8 {
                    "-- "
                } else {
                    "--"
                }
            }
            _ => ["-- ", "--", "- "][rng.below(3) as usize],
        };
        block.push('\n');
        block.push_str(separator);
        block.push('\n');
        block.push_str(sig);
    }
    if phone_sent && intensity >= 2 {
        block.push_str("\n\nSent from my iPhone");
    }
    block
}

const MONTHS: [&str; 12] = [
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

/// French month abbreviations as French mail clients render them.
const MOIS: [&str; 12] = [
    "janv.", "févr.", "mars", "avr.", "mai", "juin", "juil.", "août", "sept.", "oct.", "nov.",
    "déc.",
];

/// The replying email's language: world truth via the style slot's
/// French families, plus accented prose as the backstop for the
/// none/none French slots.
fn is_french(style: &StyleSlot, body: &str) -> bool {
    if style.greeting_family == "bonjour" || style.signoff_family == "merci" {
        return true;
    }
    body.chars().any(|c| {
        matches!(
            c,
            'é' | 'è' | 'ê' | 'à' | 'ç' | 'ù' | 'ô' | 'î' | 'â' | 'û' | 'ë' | 'ï' | 'ü' | 'œ'
        )
    })
}

/// Quote attribution in one of three client shapes, picked by the
/// reply's language and a stable roll: the Gmail English form, a
/// plain ISO-date English form, and the French form. The initials
/// and no-date renderings keep their passthrough shapes.
fn attribution(
    alias: Option<&str>,
    date: Option<DateTime<Utc>>,
    french: bool,
    rng: &mut Rng,
) -> String {
    let who = alias.unwrap_or("someone");
    let Some(date) = date else {
        return format!("{who} wrote:");
    };
    let (is_pm, hour12) = date.hour12();
    if french {
        return format!(
            "Le {} {} {} à {:02}:{:02}, {} a écrit :",
            date.day(),
            MOIS[date.month0() as usize],
            date.year(),
            date.hour(),
            date.minute(),
            who
        );
    }
    if rng.below(5) < 3 {
        format!(
            "On {}, {} {}, {} at {}:{:02} {}, {} wrote:",
            weekday(date),
            MONTHS[date.month0() as usize].split_at(3).0.to_owned(),
            date.day(),
            date.year(),
            hour12,
            date.minute(),
            if is_pm { "PM" } else { "AM" },
            who
        )
    } else {
        format!(
            "On {:04}-{:02}-{:02}, {} wrote:",
            date.year(),
            date.month(),
            date.day(),
            who
        )
    }
}

fn weekday(date: DateTime<Utc>) -> &'static str {
    use chrono::Datelike;
    match date.weekday() {
        chrono::Weekday::Mon => "Mon",
        chrono::Weekday::Tue => "Tue",
        chrono::Weekday::Wed => "Wed",
        chrono::Weekday::Thu => "Thu",
        chrono::Weekday::Fri => "Fri",
        chrono::Weekday::Sat => "Sat",
        chrono::Weekday::Sun => "Sun",
    }
}

fn quote_block(
    parent: &str,
    alias: Option<&str>,
    date: Option<DateTime<Utc>>,
    intensity: u8,
    french: bool,
    rng: &mut Rng,
) -> String {
    let mut lines: Vec<&str> = parent.lines().collect();
    if intensity >= 3 && lines.len() > 2 {
        let keep = (lines.len() / 2).max(2);
        if rng.below(2) == 0 {
            lines.truncate(keep);
        } else {
            let drop = lines.len() - keep;
            lines.drain(0..drop);
        }
    }
    let mut quoted: Vec<String> = lines
        .iter()
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect();
    if intensity >= 3 {
        let quotable: Vec<usize> = quoted
            .iter()
            .enumerate()
            .filter(|(_, line)| line.starts_with("> "))
            .map(|(index, _)| index)
            .collect();
        if !quotable.is_empty() {
            let pick = quotable[rng.below(quotable.len() as u64) as usize];
            quoted[pick] = match rng.below(2) {
                0 => quoted[pick]
                    .trim_start_matches('>')
                    .trim_start()
                    .to_string(),
                _ => quoted[pick].replacen("> ", ">", 1),
            };
        }
    }
    let mut block = attribution(alias, date, french, rng);
    block.push('\n');
    block.push_str(&quoted.join("\n"));
    block.push_str("\n\n");
    block
}
