use anymatter_eval::lint::{self, Finding};
use anymatter_eval::parse_world;

const MINIMAL: &str = include_str!("fixtures/minimal.yaml");

/// Apply a single-point mutation to the clean fixture. The anchor must
/// occur exactly once so each test mutates exactly one schema feature.
fn lint_mutated(old: &str, new: &str) -> Vec<Finding> {
    assert_eq!(
        MINIMAL.matches(old).count(),
        1,
        "mutation anchor must be unique: {old:?}"
    );
    let mutated = MINIMAL.replacen(old, new, 1);
    let world = parse_world(&mutated).expect("mutated world must still parse");
    lint::run(&world)
}

fn assert_check(findings: &[Finding], check: &str) {
    assert!(
        findings.iter().any(|f| f.check == check),
        "expected check '{check}', got: {findings:#?}"
    );
}

#[test]
fn clean_world_passes_with_no_findings() {
    let world = parse_world(MINIMAL).expect("minimal fixture must parse");
    let findings = lint::run(&world);
    assert!(findings.is_empty(), "unexpected findings: {findings:#?}");
}

#[test]
fn unknown_fields_are_parse_errors() {
    let mutated = MINIMAL.replacen("meta:\n", "meta:\n  bogus_key: 1\n", 1);
    assert!(parse_world(&mutated).is_err());
}

#[test]
fn worlds_round_trip_between_yaml_and_json() {
    let world = parse_world(MINIMAL).expect("minimal fixture must parse");
    let json = serde_json::to_string(&world).expect("world must serialize");
    let reparsed =
        anymatter_eval::parse_world_json(&json).expect("serialized world must parse back as json");
    assert!(lint::run(&reparsed).is_empty());
}

#[test]
fn ids_must_carry_their_entity_prefix() {
    let findings = lint_mutated(
        "  scenario_id: minimal-fixture",
        "  scenario_id: Minimal Fixture!",
    );
    assert_check(&findings, "meta-scenario-id");
}

#[test]
fn duplicate_ids_are_errors() {
    let findings = lint_mutated("    - id: P02\n", "    - id: P01\n");
    assert_check(&findings, "id-duplicate");
}

#[test]
fn shared_alias_without_collision_group_is_error() {
    let findings = lint_mutated(
        "      collision_group: bob-reyes\n    - id: P05",
        "      collision_group: null\n    - id: P05",
    );
    assert_check(&findings, "alias-collision");
}

#[test]
fn pinned_alias_must_match_the_emails_surface_form() {
    let findings = lint_mutated(
        "- {form: \"S. Chen\", kind: initials, emails: [E001]}",
        "- {form: \"S. Chen\", kind: initials, emails: [E002]}",
    );
    assert_check(&findings, "alias-pin");
}

#[test]
fn alias_pin_must_reference_existing_emails() {
    let findings = lint_mutated(
        "- {form: \"S. Chen\", kind: initials, emails: [E001]}",
        "- {form: \"S. Chen\", kind: initials, emails: [E999]}",
    );
    assert_check(&findings, "alias-ref");
}

#[test]
fn one_address_one_owner() {
    let findings = lint_mutated(
        "addresses: [\"bob.reyes@meridian.example\"]",
        "addresses: [\"sarah@northlight.studio\"]",
    );
    assert_check(&findings, "address-unique");
}

#[test]
fn addresses_must_be_lowercase() {
    let findings = lint_mutated(
        "addresses: [\"it-helpdesk@freemail.example\"]",
        "addresses: [\"IT-Helpdesk@Freemail.example\"]",
    );
    assert_check(&findings, "address-format");
}

#[test]
fn people_need_at_least_one_address() {
    let findings = lint_mutated(
        "addresses: [\"it-helpdesk@freemail.example\"]",
        "addresses: []",
    );
    assert_check(&findings, "address-missing");
}

#[test]
fn participants_may_only_use_declared_alias_forms() {
    let findings = lint_mutated(
        "      - {person: P02, organization: null, alias: \"Marc Tremblay\", address: \"marc@halcyon.example\"}",
        "      - {person: P02, organization: null, alias: \"Marc T.\", address: \"marc@halcyon.example\"}",
    );
    assert_check(&findings, "participant-alias");
}

#[test]
fn participants_must_use_owned_addresses() {
    let findings = lint_mutated(
        "addresses: [\"devi@northlight.studio\"]",
        "addresses: [\"devi.moved@northlight.studio\"]",
    );
    assert_check(&findings, "participant-address");
}

#[test]
fn thread_emails_must_date_ascending() {
    let findings = lint_mutated("date: 2025-03-12T14:02:00Z", "date: 2025-03-02T14:02:00Z");
    assert_check(&findings, "thread-order");
}

#[test]
fn broken_threads_need_omitted_references() {
    let findings = lint_mutated(
        "- {email: E007, parent: E006, omit_references: true}",
        "- {email: E007, parent: E006, omit_references: false}",
    );
    assert_check(&findings, "thread-kind");
}

#[test]
fn every_non_root_email_needs_a_structure_edge() {
    let findings = lint_mutated(
        "      - {email: E005, parent: E003, omit_references: false}\n",
        "",
    );
    assert_check(&findings, "thread-structure-coverage");
}

#[test]
fn threads_reference_existing_emails() {
    let findings = lint_mutated(
        "    emails: [E003, E004, E005]\n",
        "    emails: [E003, E004, E999]\n",
    );
    assert_check(&findings, "thread-ref");
}

#[test]
fn collision_pairs_pin_the_same_subject() {
    let findings = lint_mutated(
        "    subject_pinned: \"RE: Meeting\"\n    collides_with: T004",
        "    subject_pinned: \"RE: Meeting!\"\n    collides_with: T004",
    );
    assert_check(&findings, "thread-collision");
}

#[test]
fn emails_may_not_reference_later_events() {
    let findings = lint_mutated("      date: 2025-03-10", "      date: 2025-03-13");
    assert_check(&findings, "horizon-event");
}

#[test]
fn value_refs_may_not_see_future_positions() {
    let findings = lint_mutated(
        "      - {thread: T001, key: deadline, position: 1}",
        "      - {thread: T001, key: deadline, position: 5}",
    );
    assert_check(&findings, "horizon-value");
}

#[test]
fn value_table_positions_stay_in_bounds() {
    let findings = lint_mutated(
        "      - {position: 1, value: \"2025-03-27\"}",
        "      - {position: 9, value: \"2025-03-27\"}",
    );
    assert_check(&findings, "value-table-positions");
}

#[test]
fn matter_threads_must_contain_matter_emails() {
    let findings = lint_mutated("    threads: [T001, T004]", "    threads: [T001, T002]");
    assert_check(&findings, "matter-thread");
}

#[test]
fn at_most_one_primary_email_per_matter() {
    let findings = lint_mutated(
        "      - {email: E002, primary: false}",
        "      - {email: E002, primary: true}",
    );
    assert_check(&findings, "matter-primary");
}

#[test]
fn traps_may_not_inform_matters() {
    let findings = lint_mutated(
        "  - id: M02\n    name: \"Studio ops Q2\"\n    summary: \"Bookkeeping and planning around the rebrand.\"\n    emails:\n      - {email: E008, primary: false}",
        "  - id: M02\n    name: \"Studio ops Q2\"\n    summary: \"Bookkeeping and planning around the rebrand.\"\n    emails:\n      - {email: E008, primary: false}\n      - {email: E012, primary: false}",
    );
    assert_check(&findings, "trap-matter");
}

#[test]
fn traps_appear_only_in_designated_emails() {
    let findings = lint_mutated(
        "greeting_family: bonjour, signoff_family: merci, typo_budget: 0, phone_sent: false}\n    event_refs: []\n    value_refs: []\n    mentions: []",
        "greeting_family: bonjour, signoff_family: merci, typo_budget: 0, phone_sent: false}\n    event_refs: []\n    value_refs: []\n    mentions: [P06]",
    );
    assert_check(&findings, "trap-mention");
}

#[test]
fn ambiguous_aliases_need_a_tie_break() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}",
        "- {op: resolve_alias, form: \"Bob Reyes\"}",
    );
    assert_check(&findings, "query-ambiguous");
}

#[test]
fn lookup_steps_reference_real_ids() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: sender_of, email: E999}",
    );
    assert_check(&findings, "query-ref");
}

#[test]
fn esp_receipt_case_requires_transactional_class() {
    let findings = lint_mutated(
        "{case: esp_receipt_marketing_footer, email: E011}",
        "{case: esp_receipt_marketing_footer, email: E013}",
    );
    assert_check(&findings, "coverage-semantics");
}

#[test]
fn every_stress_case_must_be_present() {
    let findings = lint_mutated("    - {case: french_thread, thread: T006}\n", "");
    assert_check(&findings, "coverage-case");
}

#[test]
fn email_dates_are_globally_unique() {
    let findings = lint_mutated("date: 2025-03-16T09:45:00Z", "date: 2025-03-17T10:30:00Z");
    assert_check(&findings, "date-unique");
}

#[test]
fn style_targets_sum_to_one() {
    let findings = lint_mutated(
        "formality: {casual: 0.50, neutral: 0.35, formal: 0.15}",
        "formality: {casual: 0.70, neutral: 0.35, formal: 0.15}",
    );
    assert_check(&findings, "style-sum");
}

#[test]
fn slots_must_use_declared_greeting_families() {
    let findings = lint_mutated(
        "style_slot: {length_words: [90, 130], formality: casual, greeting_family: hi_first, signoff_family: none, typo_budget: 0, phone_sent: false}\n    event_refs: []\n    value_refs: []\n    mentions: []\n    notes: \"Spoofed-sender spam",
        "style_slot: {length_words: [90, 130], formality: casual, greeting_family: yo, signoff_family: none, typo_budget: 0, phone_sent: false}\n    event_refs: []\n    value_refs: []\n    mentions: []\n    notes: \"Spoofed-sender spam",
    );
    assert_check(&findings, "style-family");
}

#[test]
fn sampled_formality_must_track_targets() {
    let findings = lint_mutated(
        "formality: {casual: 0.50, neutral: 0.35, formal: 0.15}",
        "formality: {casual: 0.05, neutral: 0.90, formal: 0.05}",
    );
    assert_check(&findings, "style-formality");
}

#[test]
fn writing_samples_need_substance() {
    let findings = lint_mutated(
        "      - \"The café team loved the first direction. Let's discuss signage when you are next in Montréal.\"",
        "      - \"Too short.\"",
    );
    assert_check(&findings, "persona-samples");
}

#[test]
fn span_must_cover_every_email() {
    let findings = lint_mutated(
        "span: {start: 2025-03-01, end: 2025-04-15}",
        "span: {start: 2025-03-01, end: 2025-03-10}",
    );
    assert_check(&findings, "meta-span");
}

#[test]
fn cc_and_reply_to_participants_follow_the_same_cardinality_rules() {
    // Inject a broken cc participant (both person AND organization set)
    // right after E001's unique sender line, keeping the email's
    // four-space field indentation.
    let sender = "sender: {person: P01, organization: null, alias: \"S. Chen\", address: \"sarah@northlight.studio\"}";
    let mutated = MINIMAL.replacen(
        sender,
        &format!(
            "{sender}\n    cc:\n      - {{person: P01, organization: O01, alias: broken, address: a@b.example}}"
        ),
        1,
    );
    let world = parse_world(&mutated).expect("cc parses");
    let findings = lint::run(&world);
    assert_check(&findings, "participant-cardinality");
}

#[test]
fn attachments_must_carry_plausible_shape() {
    // E001's unique note text anchors the insert; the attachment is
    // empty-named and zero-sized, both implausible.
    let note = "notes: \"Kickoff follow-up; uses the initials alias form.\"";
    let mutated = MINIMAL.replacen(
        note,
        "attachments:\n      - {filename: '', mime: application/zip, size_kb: 0, suspicious: true}\n    notes: \"Kickoff follow-up; uses the initials alias form.\"",
        1,
    );
    let world = parse_world(&mutated).expect("attachment parses");
    let findings = lint::run(&world);
    assert_check(&findings, "attachment-shape");
}

#[test]
fn unmarked_trap_resolving_query_warns() {
    // Re-point the fixture query's alias at the trap's display name;
    // without expected_refusal this must warn (extracting the trap is a
    // scored false positive).
    let mutated = MINIMAL.replacen(
        "{op: resolve_alias, form: \"S. Chen\"}",
        "{op: resolve_alias, form: \"Jean Perron\"}",
        1,
    );
    assert!(parse_world(&mutated).is_ok(), "query alias swap must parse");
    let world = parse_world(&mutated).unwrap();
    let findings = lint::run(&world);
    assert_check(&findings, "query-refusal");
}

#[test]
fn marked_refusal_query_on_a_non_trap_warns() {
    // Marking a query expected_refusal whose alias is NOT a trap is the
    // other half of the contract.
    let mutated = MINIMAL.replacen(
        "tie_break: {rule: none, entity: null}",
        "expected_refusal: true\n    tie_break: {rule: none, entity: null}",
        1,
    );
    assert!(parse_world(&mutated).is_ok(), "marker must parse");
    let world = parse_world(&mutated).unwrap();
    let findings = lint::run(&world);
    assert_check(&findings, "query-refusal");
}

#[test]
fn chain_with_an_extra_edge_reports_instead_of_panicking() {
    // Duplicating the last structure edge used to index thread.emails
    // out of bounds in the chain kind check.
    let findings = lint_mutated(
        "      - {email: E002, parent: E001, omit_references: false}",
        "      - {email: E002, parent: E001, omit_references: false}\n      - {email: E002, parent: E001, omit_references: false}",
    );
    assert_check(&findings, "thread-structure-coverage");
}

#[test]
fn giant_length_word_ranges_lint_without_overflow() {
    // YAML-supplied extremes overflow (lo + hi) as u32 in debug builds;
    // the min <= max guard must still fire instead.
    let findings = lint_mutated(
        "style_slot: {length_words: [25, 35], formality: casual, greeting_family: hey, signoff_family: none, typo_budget: 0, phone_sent: true}",
        "style_slot: {length_words: [4294967295, 4000000000], formality: casual, greeting_family: hey, signoff_family: none, typo_budget: 0, phone_sent: true}",
    );
    assert_check(&findings, "style-family");
}

#[test]
fn esp_receipt_case_with_unknown_email_is_reported() {
    let findings = lint_mutated(
        "{case: esp_receipt_marketing_footer, email: E011}",
        "{case: esp_receipt_marketing_footer, email: E999}",
    );
    assert_check(&findings, "coverage-ref");
}

#[test]
fn human_ooo_case_with_unknown_email_is_reported() {
    let findings = lint_mutated(
        "{case: human_ooo_autoreply, email: E015}",
        "{case: human_ooo_autoreply, email: E999}",
    );
    assert_check(&findings, "coverage-ref");
}

#[test]
fn french_thread_case_with_unknown_thread_is_reported() {
    let findings = lint_mutated(
        "{case: french_thread, thread: T006}",
        "{case: french_thread, thread: T999}",
    );
    assert_check(&findings, "coverage-ref");
}

#[test]
fn sender_of_reaching_a_trap_sender_warns() {
    // Make E012's sender the trap person and point the fixture query at
    // it via sender_of: reaching a trap through sender_of must warn just
    // like resolving its alias.
    let mutated = MINIMAL
        .replacen(
            "sender: {person: null, organization: O03, alias: \"Fieldnotes Weekly\", address: \"hello@fieldnotes.example\"}",
            "sender: {person: P06, organization: null, alias: \"Jean Perron\", address: \"jean@fieldnotes.example\"}",
            1,
        )
        .replacen(
            "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
            "- {op: sender_of, email: E012}\n        - {op: project, fields: [name, organization]}",
            1,
        );
    let world = parse_world(&mutated).expect("sender + query mutations must parse");
    let findings = lint::run(&world);
    assert_check(&findings, "query-refusal");
}

#[test]
fn calendar_method_on_non_calendar_mail_is_error() {
    let findings = lint_mutated(
        "    mentions: [O05]\n    notes: \"Kickoff follow-up; uses the initials alias form.\"",
        "    mentions: [O05]\n    method: request\n    notes: \"Kickoff follow-up; uses the initials alias form.\"",
    );
    assert_check(&findings, "calendar-method");
}

#[test]
fn calendar_email_without_method_warns() {
    let findings = lint_mutated(
        "    method: request\n    notes: \"Calendar invite wrapper (text/calendar downstream).\"",
        "    notes: \"Calendar invite wrapper (text/calendar downstream).\"",
    );
    assert_check(&findings, "calendar-method");
    assert!(findings
        .iter()
        .any(|f| f.check == "calendar-method" && f.severity == lint::Severity::Warn));
}

#[test]
fn otp_shape_without_the_flag_is_error() {
    let findings = lint_mutated(
        "    mentions: [O05]\n    notes: \"Kickoff follow-up; uses the initials alias form.\"",
        "    mentions: [O05]\n    otp: {format: digits6, placement: subject}\n    notes: \"Kickoff follow-up; uses the initials alias form.\"",
    );
    assert_check(&findings, "otp-flag");
}

#[test]
fn otp_flag_without_a_shape_warns() {
    let findings = lint_mutated(
        "    otp: {format: digits6, placement: subject}\n    notes: \"OTP login code.\"",
        "    notes: \"OTP login code.\"",
    );
    assert_check(&findings, "otp-flag");
    assert!(findings
        .iter()
        .any(|f| f.check == "otp-flag" && f.severity == lint::Severity::Warn));
}

#[test]
fn mentions_must_reference_declared_entities() {
    let findings = lint_mutated("    mentions: [O05]", "    mentions: [P999]");
    assert_check(&findings, "mention-ref");
}

#[test]
fn answer_shape_keys_must_match_the_final_step() {
    // count is only legal when the final step IS Count; on a project
    // step it must fail.
    let findings = lint_mutated(
        "tie_break: {rule: explicit, entity: P05}\n    answer_shape: {name: string, organization: string}",
        "tie_break: {rule: explicit, entity: P05}\n    answer_shape: {count: integer}",
    );
    assert_check(&findings, "query-shape");
}
