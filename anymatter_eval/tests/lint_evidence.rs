//! Contract for the fairness-law evidence gate: strict-count matters
//! must be fully evidenced through varied forms, chains must anchor to
//! a name/content thread-mate, content notes must stay name-free, and
//! the gate stays vacuous without strict-count queries or (pre-v2)
//! without the dial.

use anymatter_eval::lint::{self, Finding};
use anymatter_eval::lookup;
use anymatter_eval::parse_world;

const EVIDENCE_WORLD: &str = r#"
meta:
  scenario_id: evidence-fixture
  title: "Evidence fixture"
  seed: 15
  span: {start: 2025-01-01, end: 2025-02-01}
  calibration:
    automated_share: {min: 0.0, max: 1.0}
    top10_sender_share: {min: 0.0, max: 1.0}
    senders_appearing_once: {min: 0.0, max: 1.0}
    singleton_thread_share: {min: 0.0, max: 1.0}
    min_span_months: 1
    french_thread_min: 0
    per_class_floor: {personal: 0, newsletter: 0, transactional: 0, notification: 0, calendar: 0, automated: 0}
  taxonomy: [personal]
  flags: []
cast:
  people:
    - id: P01
      canonical: {name: "Sarah Chen", organization: null, role: "director"}
      addresses: ["sarah@studio.example"]
      aliases:
        - {form: "Sarah Chen", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
    - id: P02
      canonical: {name: "Marc Tremblay", organization: null, role: "owner"}
      addresses: ["marc@cafe.example"]
      aliases:
        - {form: "Marc Tremblay", kind: display_name, emails: []}
      collision_group: null
      trap: false
      appears_in: []
  organizations: []
personas: []
timeline:
  events: []
matters:
  - id: M01
    name: "Ferry Dock Repair"
    summary: "Replacing the ferry dock planks before the winter schedule."
    emails:
      - {email: E001, primary: true}
      - {email: E002, primary: false}
      - {email: E003, primary: false}
    threads: [T001]
    evidence_profile: fully_evidenced
threads:
  - id: T001
    kind: chain
    subject_pinned: null
    collides_with: null
    emails: [E001, E002, E003]
    structure:
      - {email: E002, parent: E001, omit_references: false}
      - {email: E003, parent: E002, omit_references: false}
emails:
  - id: E001
    thread: T001
    date: 2025-01-10T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    evidence: name
    notes: "Opens the Ferry Dock Repair thread."
  - id: E002
    thread: T001
    date: 2025-01-11T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    to:
      - {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    evidence: content
    notes: "Talks plank replacement dates and tide windows only."
  - id: E003
    thread: T001
    date: 2025-01-12T09:00:00Z
    class: personal
    flags: {is_mailing_list: false, is_otp: false, spam: false}
    sender: {person: P01, organization: null, alias: "Sarah Chen", address: "sarah@studio.example"}
    to:
      - {person: P02, organization: null, alias: "Marc Tremblay", address: "marc@cafe.example"}
    language: en
    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}
    evidence: chain
    notes: "Plain thread follow-up."
value_tables: []
style:
  length_histogram: {"40-60": 1.0}
  formality: {casual: 1.0}
  greeting_families: [hi_first]
  signoff_families: [thanks]
  typo_rate: 0.0
queries:
  - id: Q01
    question: "How many emails are about the Ferry Dock Repair?"
    lookup:
      steps:
        - {op: emails_of_matter, matter: M01}
        - {op: count}
    tie_break: {rule: none, entity: null}
    answer_shape: {count: integer}
coverage:
  stress_cases: []
"#;

fn mutated(old: &str, new: &str) -> anymatter_eval::schema::World {
    assert_eq!(
        EVIDENCE_WORLD.matches(old).count(),
        1,
        "mutation anchor must be unique: {old:?}"
    );
    parse_world(&EVIDENCE_WORLD.replacen(old, new, 1)).expect("mutated world must still parse")
}

fn gate(world: &anymatter_eval::schema::World) -> Vec<String> {
    lint::evidence::strict_count_evidence(world)
}

#[test]
fn varied_evidence_on_every_member_passes() {
    let world = parse_world(EVIDENCE_WORLD).expect("fixture parses");
    assert_eq!(gate(&world), Vec::<String>::new());
}

#[test]
fn unevidenced_member_is_named() {
    let world = mutated("    evidence: content\n", "\n");
    let errors = gate(&world);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains("M01") && errors[0].contains("E002"),
        "{}",
        errors[0]
    );
    assert!(
        errors[0].contains("carries no evidence form"),
        "{}",
        errors[0]
    );
}

#[test]
fn chain_member_without_evidenced_thread_mate_is_named() {
    let errors = gate(&chain_isolated_world());
    assert!(
        errors.len() == 1
            && errors[0].contains("E003")
            && errors[0].contains("chain-evidenced")
            && errors[0].contains("shares no thread"),
        "{errors:?}"
    );
}

fn chain_isolated_world() -> anymatter_eval::schema::World {
    let mut yaml = EVIDENCE_WORLD
        .replacen("    threads: [T001]\n", "    threads: [T001, T002]\n", 1)
        .replacen(
            "      - {email: E003, parent: E002, omit_references: false}\n",
            "      - {email: E003, parent: E002, omit_references: false}\n  - id: T002\n    kind: singleton\n    subject_pinned: null\n    collides_with: null\n    emails: [E003]\n    structure: null\n",
            1,
        );
    let pos = yaml.rfind("    thread: T001\n").expect("E003 thread line");
    yaml = format!(
        "{}    thread: T002\n{}",
        &yaml[..pos],
        &yaml[pos + "    thread: T001\n".len()..]
    );
    parse_world(&yaml).expect("mutated world must still parse")
}

#[test]
fn single_form_variety_fails() {
    let errors = gate(&single_form_world());
    assert!(
        errors
            .iter()
            .any(|line| line.contains("needs ≥2") && line.contains("M01")),
        "{errors:?}"
    );
}

fn single_form_world() -> anymatter_eval::schema::World {
    let yaml = EVIDENCE_WORLD
        .replacen("    evidence: chain\n", "    evidence: name\n", 1)
        .replacen("    evidence: content\n", "    evidence: name\n", 1);
    parse_world(&yaml).expect("mutated world must still parse")
}

#[test]
fn content_note_naming_the_matter_is_a_mis_minted_name() {
    let world = mutated(
        "    notes: \"Talks plank replacement dates and tide windows only.\"\n",
        "    notes: \"Names the Ferry Dock Repair work directly.\"\n",
    );
    let errors = gate(&world);
    assert!(
        errors.len() == 1 && errors[0].contains("E002") && errors[0].contains("mis-minted"),
        "{errors:?}"
    );
}

#[test]
fn missing_name_evidence_fails() {
    let world = mutated("    evidence: name\n", "    evidence: content\n");
    let errors = gate(&world);
    assert!(
        errors
            .iter()
            .any(|line| line.contains("no name-evidenced member")),
        "{errors:?}"
    );
}

#[test]
fn no_strict_count_queries_passes_vacuously() {
    let yaml = EVIDENCE_WORLD.replacen(
        "        - {op: emails_of_matter, matter: M01}\n        - {op: count}\n",
        "        - {op: resolve_alias, form: \"Sarah Chen\"}\n        - {op: project, fields: [name]}\n",
        1,
    );
    let world = parse_world(&yaml).expect("mutated world must still parse");
    assert_eq!(gate(&world), Vec::<String>::new());
}

#[test]
fn pre_dial_world_without_any_evidence_stays_silent() {
    let mut yaml = EVIDENCE_WORLD
        .replacen("    evidence: name\n", "\n", 1)
        .replacen("    evidence: content\n", "\n", 1)
        .replacen("    evidence: chain\n", "\n", 1)
        .replacen("    evidence_profile: fully_evidenced\n", "\n", 1);
    yaml = yaml.replace(" \n", "\n");
    let world = parse_world(&yaml).expect("mutated world must still parse");
    assert!(
        world.emails.iter().all(|email| email.evidence.is_none()),
        "fixture must model a pre-dial v1 world"
    );
    assert_eq!(gate(&world), Vec::<String>::new());
}

#[test]
fn gate_is_wired_into_the_lint_run_and_the_answer_key_gate() {
    let world = mutated("    evidence: content\n", "\n");
    let findings = lint::run(&world);
    assert!(
        findings
            .iter()
            .any(|finding: &Finding| finding.check == "strict-evidence"
                && finding.severity == lint::Severity::Error
                && finding.target == "M01/E002"),
        "{findings:?}"
    );
    let lines = lookup::answer_key_gate(&world);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("E002") && line.contains("strict-count evidence")),
        "{lines:?}"
    );
}

/// The projection lane: a [resolve_alias, project(organization)]
/// query must find the entity and its canonical org together in one
/// email, with the org as a designated mention. Findings ship at WARN
/// severity until the skeleton mints org-mention evidence for
/// collision queries — promotion to ERROR happens together with that
/// minting — so these pin the rule's red/green, not lint-run
/// blocking.
mod projection {
    use super::*;

    fn projection_yaml(co_mentioned: bool) -> String {
        let yaml = EVIDENCE_WORLD
            .replacen(
                "        - {op: emails_of_matter, matter: M01}\n        - {op: count}\n",
                "        - {op: resolve_alias, form: \"Marc Tremblay\"}\n        - {op: project, fields: [name, organization]}\n",
                1,
            )
            .replacen(
                "  organizations: []\n",
                "  organizations:\n    - id: O01\n      name: \"Ferry Yard Co\"\n      domain: ferryyard.example\n      addresses: [\"desk@ferryyard.example\"]\n      aliases: []\n",
                1,
            )
            .replacen(
                "      canonical: {name: \"Marc Tremblay\", organization: null, role: \"owner\"}\n",
                "      canonical: {name: \"Marc Tremblay\", organization: O01, role: \"owner\"}\n",
                1,
            );
        if co_mentioned {
            yaml.replacen(
                "    evidence: name\n",
                "    mentions:\n    - O01\n    evidence: name\n",
                1,
            )
        } else {
            yaml
        }
    }

    fn pgate(yaml: &str) -> Vec<String> {
        let world = parse_world(yaml).expect("projection fixture parses");
        lint::evidence::projection_errors(&world)
            .into_iter()
            .map(|(_, line)| line)
            .collect()
    }

    #[test]
    fn projection_query_without_org_co_mention_is_red() {
        let errors = pgate(&projection_yaml(false));
        assert!(
            errors.len() == 1
                && errors[0].contains("Q01")
                && errors[0].contains("P02")
                && errors[0].contains("Marc Tremblay")
                && errors[0].contains("Ferry Yard Co"),
            "{errors:?}"
        );
    }

    #[test]
    fn projection_query_with_org_co_mention_is_green() {
        assert_eq!(pgate(&projection_yaml(true)), Vec::<String>::new());
    }

    #[test]
    fn ambiguous_alias_form_emits_its_own_warning() {
        let yaml = projection_yaml(false).replacen(
            "        - {form: \"Sarah Chen\", kind: display_name, emails: []}\n",
            "        - {form: \"Sarah Chen\", kind: display_name, emails: []}\n        - {form: \"Marc Tremblay\", kind: display_name, emails: []}\n",
            1,
        );
        let errors = pgate(&yaml);
        assert!(
            errors.len() == 1
                && errors[0].contains("Q01")
                && errors[0].contains("Marc Tremblay")
                && errors[0].contains("alias form is ambiguous"),
            "{errors:?}"
        );
    }

    #[test]
    fn unresolvable_alias_form_emits_its_own_warning() {
        let yaml = projection_yaml(false).replacen(
            "        - {op: resolve_alias, form: \"Marc Tremblay\"}\n",
            "        - {op: resolve_alias, form: \"Nobody Atall\"}\n",
            1,
        );
        let errors = pgate(&yaml);
        assert!(
            errors.len() == 1
                && errors[0].contains("Q01")
                && errors[0].contains("Nobody Atall")
                && errors[0].contains("alias form resolves to no entity"),
            "{errors:?}"
        );
    }

    /// The lane warns without blocking: WARN severity in the lint run,
    /// no ERROR-severity projection finding, and nothing from the
    /// projection lane in the answer-key gate.
    #[test]
    fn projection_gate_warns_without_blocking_the_lint_run() {
        let world = parse_world(&projection_yaml(false)).expect("projection fixture parses");
        let findings = lint::run(&world);
        assert!(
            findings
                .iter()
                .any(|finding: &Finding| finding.check == "projection-evidence"
                    && finding.severity == lint::Severity::Warn
                    && finding.target == "Q01"),
            "{findings:?}"
        );
        assert!(
            findings
                .iter()
                .all(|finding: &Finding| !(finding.check == "projection-evidence"
                    && finding.severity == lint::Severity::Error)),
            "{findings:?}"
        );
        let lines = lookup::answer_key_gate(&world);
        assert!(
            lines
                .iter()
                .all(|line| !line.contains("projection evidence")),
            "{lines:?}"
        );
    }
}

/// The mis-mint check reads the matter's full surface set — the full
/// name plus its type-word-stripped short form — while a participant
/// entity whose own name equals a surface masks out first.
mod surface_set {
    use super::*;

    fn world_with_matter_name_and_note(name: &str, note: &str) -> anymatter_eval::schema::World {
        parse_world(
            &EVIDENCE_WORLD
                .replacen(
                    "    name: \"Ferry Dock Repair\"\n",
                    &format!("    name: \"{name}\"\n"),
                    1,
                )
                .replacen(
                    "    notes: \"Talks plank replacement dates and tide windows only.\"\n",
                    &format!("    notes: \"{note}\"\n"),
                    1,
                ),
        )
        .expect("mutated world must still parse")
    }

    #[test]
    fn content_note_naming_the_short_form_is_a_mis_minted_name() {
        let world =
            world_with_matter_name_and_note("Halcyon rebrand", "Names the Halcyon work directly.");
        let errors = gate(&world);
        assert!(
            errors.len() == 1 && errors[0].contains("E002") && errors[0].contains("Halcyon"),
            "{errors:?}"
        );
    }

    #[test]
    fn content_note_free_of_both_surfaces_stays_clean() {
        let world = world_with_matter_name_and_note("Halcyon rebrand", "Talks tide windows only.");
        assert_eq!(gate(&world), Vec::<String>::new());
    }

    /// The production shape: a strict matter whose short form equals
    /// an involved org's name. E002's sender becomes that org, so a
    /// note naming it is participation, not name evidence.
    #[test]
    fn involved_org_named_in_a_note_is_not_a_mis_minted_surface() {
        let yaml = EVIDENCE_WORLD
            .replacen("    name: \"Ferry Dock Repair\"\n", "    name: \"Halcyon rebrand\"\n", 1)
            .replacen(
                "  organizations: []\n",
                "  organizations:\n    - id: O01\n      name: \"Halcyon\"\n      domain: halcyon.example\n      addresses: [\"crew@halcyon.example\"]\n      aliases: []\n",
                1,
            )
            .replacen(
                "    sender: {person: P02, organization: null, alias: \"Marc Tremblay\", address: \"marc@cafe.example\"}\n    to:\n      - {person: P01, organization: null, alias: \"Sarah Chen\", address: \"sarah@studio.example\"}\n    language: en\n    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}\n    evidence: content",
                "    sender: {person: null, organization: O01, alias: \"Halcyon\", address: \"crew@halcyon.example\"}\n    to:\n      - {person: P01, organization: null, alias: \"Sarah Chen\", address: \"sarah@studio.example\"}\n    language: en\n    style_slot: {length_words: [40, 60], formality: casual, greeting_family: hi_first, signoff_family: thanks, typo_budget: 0, phone_sent: false}\n    evidence: content",
                1,
            )
            .replacen(
                "    notes: \"Talks plank replacement dates and tide windows only.\"\n",
                "    notes: \"The Halcyon crew confirms the tide windows only.\"\n",
                1,
            );
        let world = parse_world(&yaml).expect("org world parses");
        assert!(
            world
                .emails
                .iter()
                .any(|email| email.id == "E002"
                    && email.sender.organization.as_deref() == Some("O01")),
            "fixture must hand E002 to the org"
        );
        assert_eq!(gate(&world), Vec::<String>::new());
    }
}
