use anymatter_eval::realify::{effective_intensity, realify, RealifyContext, Severity};
use anymatter_eval::schema::StyleSlot;
use chrono::{TimeZone, Utc};

fn slot(typo_budget: u32, phone_sent: bool) -> StyleSlot {
    StyleSlot {
        length_words: (40, 80),
        formality: "neutral".to_string(),
        greeting_family: "hi".to_string(),
        signoff_family: "regards".to_string(),
        typo_budget,
        phone_sent,
        subject_shape: "words_3_5".to_string(),
    }
}

fn ctx<'a>(
    body_parent: Option<&'a str>,
    style: &'a StyleSlot,
    severity: Severity,
    seed: u64,
) -> RealifyContext<'a> {
    RealifyContext {
        parent_body: body_parent,
        parent_alias: Some("Sarah Chen"),
        parent_date: Some(Utc.with_ymd_and_hms(2026, 3, 14, 9, 30, 0).unwrap()),
        style,
        severity,
        seed,
        protected: Vec::new(),
        signature: None,
    }
}

fn seed_with_intensity(severity: Severity, wanted: u8) -> u64 {
    let mut seed = 0;
    while effective_intensity(severity, seed) != wanted {
        seed += 1;
    }
    seed
}

fn count_word_diffs(before: &str, after: &str) -> usize {
    let old: Vec<&str> = before.split_whitespace().collect();
    let new: Vec<&str> = after.split_whitespace().collect();
    old.iter().zip(new.iter()).filter(|(a, b)| a != b).count() + old.len().abs_diff(new.len())
}

const LONG_BODY: &str = "Thanks for walking me through the pipeline status yesterday. \
There are three open questions about the migration window and I would like to close them \
before the end of the month. The first question concerns the backup schedule, the second \
concerns the rollback plan, and the third concerns the notification cadence for customers.";

#[test]
fn severity_none_is_byte_identical_passthrough() {
    let style = slot(3, false);
    let context = ctx(None, &style, Severity::None, 42);
    assert_eq!(realify(LONG_BODY, &context), LONG_BODY);
}

#[test]
fn same_seed_same_output() {
    let style = slot(2, false);
    let context = ctx(None, &style, Severity::Heavy, 7);
    assert_eq!(realify(LONG_BODY, &context), realify(LONG_BODY, &context));
}

#[test]
fn different_seed_different_typos() {
    let style = slot(3, false);
    let left = realify(LONG_BODY, &ctx(None, &style, Severity::Heavy, 11));
    let right = realify(LONG_BODY, &ctx(None, &style, Severity::Heavy, 12));
    assert_ne!(left, right);
}

#[test]
fn protected_strings_survive_heavy() {
    let body =
        "Sarah Chen confirmed that Meridian Bank moved the wire cutoff to 482913 on 14 March.";
    let style = slot(5, false);
    let context = RealifyContext {
        protected: vec![
            "Sarah Chen".to_string(),
            "Meridian Bank".to_string(),
            "482913".to_string(),
            "14 March".to_string(),
        ],
        ..ctx(None, &style, Severity::Heavy, 99)
    };
    let out = realify(body, &context);
    for needle in &context.protected {
        assert!(out.contains(needle.as_str()), "lost {needle} in:\n{out}");
    }
}

#[test]
fn quote_chain_full_at_moderate() {
    let parent = "First paragraph line one and it keeps going with plenty of words.\n\nSecond paragraph arrives here.\n\nThird and final paragraph.";
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Moderate, 2);
    let out = realify(
        "My reply arrives now.",
        &ctx(Some(parent), &style, Severity::Moderate, seed),
    );
    let gmail = "On Sat, Mar 14, 2026 at 9:30 AM, Sarah Chen wrote:\n";
    let plain = "On 2026-03-14, Sarah Chen wrote:\n";
    assert!(
        out.starts_with(gmail) || out.starts_with(plain),
        "one of the two English attribution shapes: {:?}",
        out.split('\n').next().unwrap()
    );
    for line in parent.lines() {
        assert!(out.contains(&format!("> {line}")), "missing quoted {line}");
    }
    assert!(out.ends_with("\n\nMy reply arrives now."));
}

#[test]
fn quote_attribution_varies_by_language_and_roll() {
    let parent = "Parent paragraph with words to quote.";
    let style = slot(0, false);
    let mut english_shapes = std::collections::BTreeSet::new();
    for seed in 0..40 {
        let intensity = effective_intensity(Severity::Moderate, seed);
        if intensity == 0 {
            continue;
        }
        let out = realify(
            "My reply arrives now.",
            &ctx(Some(parent), &style, Severity::Moderate, seed),
        );
        let first = out.split('\n').next().unwrap();
        assert!(first.contains("Sarah Chen wrote:"), "{first}");
        if first.starts_with("On Sat, Mar 14, 2026 at 9:30 AM") {
            english_shapes.insert("gmail");
        } else if first.starts_with("On 2026-03-14") {
            english_shapes.insert("plain");
        } else {
            panic!("unknown English attribution shape: {first}");
        }
    }
    assert_eq!(
        english_shapes,
        ["gmail", "plain"].into_iter().collect(),
        "both English shapes appear across rolls"
    );

    let mut french = slot(0, false);
    french.greeting_family = "bonjour".to_string();
    let seed = seed_with_intensity(Severity::Moderate, 2);
    let out = realify(
        "Ma réponse arrive.",
        &ctx(Some(parent), &french, Severity::Moderate, seed),
    );
    assert!(
        out.starts_with("Le 14 mars 2026 à 09:30, Sarah Chen a écrit :\n"),
        "French attribution: {:?}",
        out.split('\n').next().unwrap()
    );

    // Accent-free families still land French via the prose
    // backstop: the detector reads the replying body's accents.
    let mut bare = slot(0, false);
    bare.greeting_family = "none".to_string();
    bare.signoff_family = "none".to_string();
    let out = realify(
        "Merci beaucoup pour le croquis — c'est prêt.",
        &ctx(Some(parent), &bare, Severity::Light, seed),
    );
    assert!(
        out.starts_with("Le 14 mars 2026 à 09:30, Sarah Chen a écrit :"),
        "accent backstop: {:?}",
        out.split('\n').next().unwrap()
    );
}

#[test]
fn quote_nesting_deepens_over_parent_quotes() {
    let parent = "parent text\n> earlier quote line";
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Light, 1);
    let out = realify(
        "child text",
        &ctx(Some(parent), &style, Severity::Light, seed),
    );
    assert!(out.contains("\n> > earlier quote line"));
}

#[test]
fn heavy_quotes_only_a_portion_and_mangles_one_prefix() {
    let parent: String = (0..6)
        .map(|i| format!("parent paragraph number {i} with several words here"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Heavy, 3);
    let out = realify(
        "child text",
        &ctx(Some(&parent), &style, Severity::Heavy, seed),
    );
    let rest = out.split_once('\n').map(|(_, rest)| rest).unwrap_or("");
    let quote_text = rest.split("\n\nchild text").next().unwrap_or("");
    let quote_lines: Vec<&str> = quote_text.lines().collect();
    assert!(
        quote_lines.len() < parent.lines().count(),
        "expected a portion, got all {} lines",
        quote_lines.len()
    );
    let malformed = quote_lines
        .iter()
        .filter(|line| **line != ">" && !line.starts_with("> "))
        .count();
    assert_eq!(
        malformed, 1,
        "expected exactly one mangled prefix in {quote_lines:?}"
    );
}

#[test]
fn no_parent_never_gains_a_quote() {
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Heavy, 3);
    let out = realify(LONG_BODY, &ctx(None, &style, Severity::Heavy, seed));
    assert!(!out.lines().any(|line| line.starts_with('>')));
    assert!(!out.contains("wrote:"));
}

#[test]
fn typo_budget_exact_and_quote_free() {
    let style = slot(3, false);
    let seed = seed_with_intensity(Severity::Moderate, 2);
    let out = realify(LONG_BODY, &ctx(None, &style, Severity::Moderate, seed));
    assert_eq!(count_word_diffs(LONG_BODY, &out), 3);
}

#[test]
fn budget_zero_no_edits_even_at_heavy() {
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Heavy, 3);
    let out = realify(LONG_BODY, &ctx(None, &style, Severity::Heavy, seed));
    assert_eq!(count_word_diffs(LONG_BODY, &out), 0);
}

#[test]
fn rewrap_respects_width_bounds() {
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Light, 1);
    let out = realify(LONG_BODY, &ctx(None, &style, Severity::Light, seed));
    let max_width = out
        .lines()
        .filter(|line| !line.starts_with('>') && !line.is_empty())
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0);
    assert!(max_width <= 100, "line of {max_width} chars");
    assert!(out.lines().count() > 1, "expected the paragraph to wrap");
}

#[test]
fn signature_separator_keeps_trailing_space() {
    let style = slot(0, false);
    let seed = seed_with_intensity(Severity::Light, 1);
    let mut context = ctx(None, &style, Severity::Light, seed);
    context.signature = Some("Marc Tremblay");
    let out = realify(LONG_BODY, &context);
    assert!(out.contains("\n-- \nMarc Tremblay"));
}

#[test]
fn phone_footer_only_for_phone_sent_above_threshold() {
    let on_phone = slot(0, true);
    let off_phone = slot(0, false);
    let seed_two = seed_with_intensity(Severity::Moderate, 2);
    let seed_one = seed_with_intensity(Severity::Light, 1);
    let with = realify(
        LONG_BODY,
        &ctx(None, &on_phone, Severity::Moderate, seed_two),
    );
    assert!(with.contains("Sent from my iPhone"));
    let below_threshold = realify(LONG_BODY, &ctx(None, &on_phone, Severity::Light, seed_one));
    assert!(!below_threshold.contains("Sent from my iPhone"));
    let not_phone = realify(LONG_BODY, &ctx(None, &off_phone, Severity::Heavy, seed_two));
    assert!(!not_phone.contains("Sent from my iPhone"));
}

#[test]
fn output_is_lf_only() {
    let style = slot(2, true);
    let seed = seed_with_intensity(Severity::Heavy, 3);
    let out = realify(LONG_BODY, &ctx(None, &style, Severity::Heavy, seed));
    assert!(!out.contains('\r'));
}

#[test]
fn intensity_stays_within_one_step_of_dial() {
    for seed in 0..50u64 {
        assert_eq!(effective_intensity(Severity::None, seed), 0);
        assert!((1..=2).contains(&effective_intensity(Severity::Light, seed)));
        assert!((1..=3).contains(&effective_intensity(Severity::Moderate, seed)));
        assert!((2..=3).contains(&effective_intensity(Severity::Heavy, seed)));
    }
}
