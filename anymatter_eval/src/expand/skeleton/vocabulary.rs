//! The sanctioned cross-reference vocabulary (docs/reference-
//! vocabulary.md §6): the exact shape set real-mail study D3 pinned for
//! how corpus-v2 mail refers to ongoing work. The machine-facing yaml
//! block in the doc and the const list below are compared by test, so
//! the doc and the code cannot drift apart.

use crate::schema::Language;

pub type Lang = Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// Body-anchor evidence route: the shape carries the matter name.
    Matter,
    /// Thread-connection route: a back-reference with no name.
    Chain,
}

#[derive(Debug, Clone, Copy)]
pub struct RefShape {
    pub template: &'static str,
    pub kind: RefKind,
    pub lang: Lang,
}

/// The 35 sanctioned shapes in doc order: EN matter, EN chain, FR
/// matter, FR chain. `<X>` is the matter-name slot; the other slots
/// (`<note>`, `<call>`, `<date>`) stay for the note briefings to pin.
const SHAPES: &[RefShape] = &[
    RefShape {
        template: "the <X> deal",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "the <X> project",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "the <X> contract",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "the <X> proposal",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "the <X> case",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "about <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "regarding <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "in regard to <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "following up on <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "circling back on <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "wrt <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "back to <X>",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "<X> — quick update",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "for <X> review",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "the <X> team",
        kind: RefKind::Matter,
        lang: Lang::En,
    },
    RefShape {
        template: "following up",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "as discussed",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "per our <call>",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "your <note> of <date>",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "the <note> below",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "circling back",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "wrt that",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "<date>'s <call>",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "the attached",
        kind: RefKind::Chain,
        lang: Lang::En,
    },
    RefShape {
        template: "le dossier <X>",
        kind: RefKind::Matter,
        lang: Lang::Fr,
    },
    RefShape {
        template: "le projet <X>",
        kind: RefKind::Matter,
        lang: Lang::Fr,
    },
    RefShape {
        template: "à propos de <X>",
        kind: RefKind::Matter,
        lang: Lang::Fr,
    },
    RefShape {
        template: "pour suivre sur <X>",
        kind: RefKind::Matter,
        lang: Lang::Fr,
    },
    RefShape {
        template: "pour revenir à <X>",
        kind: RefKind::Matter,
        lang: Lang::Fr,
    },
    RefShape {
        template: "comme convenu",
        kind: RefKind::Chain,
        lang: Lang::Fr,
    },
    RefShape {
        template: "comme discuté",
        kind: RefKind::Chain,
        lang: Lang::Fr,
    },
    RefShape {
        template: "suite à notre <call>",
        kind: RefKind::Chain,
        lang: Lang::Fr,
    },
    RefShape {
        template: "ton <note> de <date>",
        kind: RefKind::Chain,
        lang: Lang::Fr,
    },
    RefShape {
        template: "le <note> ci-dessous",
        kind: RefKind::Chain,
        lang: Lang::Fr,
    },
    RefShape {
        template: "pour faire suite",
        kind: RefKind::Chain,
        lang: Lang::Fr,
    },
];

/// Trailing matter type words name the work's kind, not the work
/// itself — the reference form readers and questions quote — so the
/// sanctioned short form strips them greedily while at least two words
/// remain. Shared by query wording, the anchoring dial's note briefs,
/// and the evidence surface set.
const MATTER_TYPE_WORDS: [&str; 10] = [
    "rebrand", "refresh", "report", "project", "plan", "booking", "inquiry", "request", "review",
    "annual",
];

/// "Halcyon rebrand" -> "Halcyon", "Fondation Rivière annual report" ->
/// "Fondation Rivière". A name with no trailing type word, or a
/// single-word name, comes back unchanged.
pub(crate) fn short_matter_name(matter_name: &str) -> String {
    let mut words: Vec<&str> = matter_name.split_whitespace().collect();
    while words.len() >= 2 {
        let is_type_word = MATTER_TYPE_WORDS
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(words[words.len() - 1]));
        if !is_type_word {
            break;
        }
        words.pop();
    }
    words.join(" ")
}

/// The surfaces that evidence a matter by name: the full name plus its
/// sanctioned short form. A reader counting the matter may find either.
pub(crate) fn matter_surfaces(matter_name: &str) -> Vec<String> {
    let short = short_matter_name(matter_name);
    let mut surfaces = vec![matter_name.to_string()];
    if !short.is_empty() && !short.eq_ignore_ascii_case(matter_name) {
        surfaces.push(short);
    }
    surfaces
}

pub fn matter_shapes(lang: Lang) -> Vec<RefShape> {
    SHAPES
        .iter()
        .copied()
        .filter(|shape| shape.kind == RefKind::Matter && shape.lang == lang)
        .collect()
}

pub fn chain_shapes(lang: Lang) -> Vec<RefShape> {
    SHAPES
        .iter()
        .copied()
        .filter(|shape| shape.kind == RefKind::Chain && shape.lang == lang)
        .collect()
}

/// Fill the `<X>` slot with the anchor (the matter name or its
/// sanctioned short form); every other slot stays for the note
/// briefing to pin.
pub fn render(shape: RefShape, anchor: &str) -> String {
    shape.template.replace("<X>", anchor)
}

/// A short noun-ish phrase naming the work's substance, taken from the
/// head of the matter summary. Content-evidenced mail refers to the
/// work through this phrase instead of the matter name; the same
/// derivation runs in the note briefings and the compiler's subject
/// fallback, so both name the same substance. Leading gerunds and
/// interior articles/conjunctions are skipped; the phrase holds up to
/// three content words and stops at the first relational word.
pub(crate) fn distinctive_phrase(summary: &str) -> String {
    const RELATIONAL: &[&str] = &[
        "for", "from", "with", "about", "and", "or", "of", "in", "on", "to", "by", "at", "via",
        "before", "after", "during", "between", "through", "pending", "per", "as",
    ];
    let words: Vec<&str> = summary.split_whitespace().collect();
    let bare = |word: &str| -> String {
        word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-')
            .to_lowercase()
    };
    let take = |start: usize, allow_and: bool| -> Vec<&str> {
        let mut phrase: Vec<&str> = Vec::new();
        let mut content = 0usize;
        for &word in &words[start..] {
            let token = bare(word);
            if token == "the" || token == "a" || token == "an" {
                continue;
            }
            if token == "and" && allow_and && content > 0 {
                phrase.push(word);
                continue;
            }
            if RELATIONAL.contains(&token.as_str()) || content >= 3 {
                break;
            }
            phrase.push(word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-'));
            content += 1;
        }
        phrase
    };
    let gerund_head = words.len() > 1 && bare(words[0]).ends_with("ing");
    let mut phrase = take(usize::from(gerund_head), false);
    if phrase.len() < 2 {
        // A gerund-only head ("Rebranding and packaging update") still
        // names the work once the conjunction joins it to its object.
        phrase = take(0, true);
        if phrase.is_empty() {
            phrase = take(0, false);
        }
    }
    phrase.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The doc's machine-facing yaml block is the source of truth for
    /// the shape set; this const list must mirror it exactly — template
    /// for template, kind for kind, in order. The doc lists EN shapes
    /// first, FR second, each split matter-then-chain.
    #[test]
    fn const_shapes_match_the_doc_yaml_block() {
        const DOC: &str = include_str!("../../../docs/reference-vocabulary.md");
        let start = DOC
            .find("```yaml\nsanctioned_shapes:")
            .expect("doc carries the machine-facing yaml fence");
        let end = DOC[start..]
            .find("\n```")
            .map(|offset| start + offset)
            .expect("yaml fence closes");
        let mut doc_entries: Vec<(String, RefKind)> = Vec::new();
        for line in DOC[start..end].lines().skip(1) {
            let line = line.trim();
            if line.is_empty() || line == "sanctioned_shapes:" {
                continue;
            }
            let template = line
                .strip_prefix("- ")
                .and_then(|rest| rest.split_once('"'))
                .and_then(|(_, tail)| tail.split_once('"'))
                .map(|(template, _)| template)
                .unwrap_or_else(|| panic!("unparseable list line: {line}"));
            let kind = match line.rsplit('#').next().unwrap_or_default().trim() {
                "matter" => RefKind::Matter,
                "chain" => RefKind::Chain,
                other => panic!("unknown class comment {other:?} on {line}"),
            };
            doc_entries.push((template.to_string(), kind));
        }
        assert_eq!(
            doc_entries.len(),
            35,
            "the doc pins exactly 35 sanctioned shapes"
        );
        let expected = [
            matter_shapes(Lang::En),
            chain_shapes(Lang::En),
            matter_shapes(Lang::Fr),
            chain_shapes(Lang::Fr),
        ]
        .concat();
        assert_eq!(expected.len(), doc_entries.len());
        for (shape, (template, kind)) in expected.iter().zip(&doc_entries) {
            assert_eq!(shape.template, template);
            assert_eq!(shape.kind, *kind);
        }
        assert_eq!(matter_shapes(Lang::En).len(), 15);
        assert_eq!(chain_shapes(Lang::En).len(), 9);
        assert_eq!(matter_shapes(Lang::Fr).len(), 5);
        assert_eq!(chain_shapes(Lang::Fr).len(), 6);
    }

    #[test]
    fn render_fills_only_the_anchor_slot() {
        let shape = matter_shapes(Lang::En)[0];
        assert_eq!(render(shape, "Halcyon rebrand"), "the Halcyon rebrand deal");
        let chain = chain_shapes(Lang::En)[3];
        assert_eq!(render(chain, "X"), "your <note> of <date>");
    }

    #[test]
    fn distinctive_phrase_takes_the_summary_subject_head() {
        assert_eq!(
            distinctive_phrase(
                "Refreshing the seasonal menu collateral and window signage for Halcyon Café."
            ),
            "seasonal menu collateral"
        );
        assert_eq!(
            distinctive_phrase(
                "Rebranding and packaging update for Kestrel Robotics' education kit line."
            ),
            "Rebranding and packaging update"
        );
        assert_eq!(
            distinctive_phrase("Chase on a delayed invoice routed through vendor contact."),
            "Chase"
        );
    }
}
