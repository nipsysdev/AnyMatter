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
        "      - {position: 1, value: {kind: date, date: \"2025-03-27\"}}",
        "      - {position: 9, value: {kind: date, date: \"2025-03-27\"}}",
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

#[test]
fn ids_beyond_their_own_namespace_prefix_are_errors() {
    let findings = lint_mutated("  - id: Q02", "  - id: X02");
    assert_check(&findings, "id-prefix");
}

#[test]
fn alias_forms_may_not_be_empty() {
    let findings = lint_mutated(
        "- {form: \"Scar\", kind: nickname, emails: []}",
        "- {form: \"\", kind: nickname, emails: []}",
    );
    assert_check(&findings, "alias-empty");
}

#[test]
fn alias_forms_may_not_repeat_within_one_entity() {
    // Duplicated on P04: the bob-reyes collision group already legalizes
    // the shared form, so only the duplicate is reported.
    let findings = lint_mutated(
        "- {form: \"Bob Reyes\", kind: display_name, emails: []}\n      persona: PER04",
        "- {form: \"Bob Reyes\", kind: display_name, emails: []}\n        - {form: \"Bob Reyes\", kind: display_name, emails: []}\n      persona: PER04",
    );
    assert_check(&findings, "alias-duplicate");
}

#[test]
fn participants_must_reference_declared_people() {
    let findings = lint_mutated(
        "      - {person: P02, organization: null, alias: \"Marc Tremblay\", address: \"marc@halcyon.example\"}",
        "      - {person: P99, organization: null, alias: \"Marc Tremblay\", address: \"marc@halcyon.example\"}",
    );
    assert_check(&findings, "participant-ref");
}

#[test]
fn thread_email_lists_must_match_declared_threads() {
    // E005 keeps its structure edge in T002 and has no value_refs, so
    // the re-declaration trips nothing but membership.
    let findings = lint_mutated(
        "  - id: E005\n    thread: T002",
        "  - id: E005\n    thread: T001",
    );
    assert_check(&findings, "thread-membership");
}

#[test]
fn emails_must_be_listed_back_by_their_declared_thread() {
    // Reverse direction: E005 keeps declaring T002 but T002's list drops
    // it. The leftover structure edge fires its own coverage finding;
    // only the membership error is asserted.
    let findings = lint_mutated(
        "    emails: [E003, E004, E005]\n",
        "    emails: [E003, E004]\n",
    );
    assert_check(&findings, "thread-membership");
    assert!(findings
        .iter()
        .any(|f| f.check == "thread-membership" && f.message.contains("declares thread T002")));
}

#[test]
fn structure_parents_must_precede_their_children() {
    // A self-parent edge: the parent's date can never be before the
    // child's own date.
    let findings = lint_mutated(
        "      - {email: E007, parent: E006, omit_references: true}",
        "      - {email: E007, parent: E007, omit_references: true}",
    );
    assert_check(&findings, "thread-cycle");
}

#[test]
fn event_refs_must_reference_declared_events() {
    let findings = lint_mutated("    event_refs: [EV01]", "    event_refs: [EV99]");
    assert_check(&findings, "horizon-ref");
}

#[test]
fn value_tables_may_not_be_declared_twice() {
    let findings = lint_mutated(
        "  - thread: T001\n    key: deadline\n    positions:\n      - {position: 0, value: {kind: date, date: \"2025-03-20\"}}\n      - {position: 1, value: {kind: date, date: \"2025-03-27\"}}",
        "  - thread: T001\n    key: deadline\n    positions:\n      - {position: 0, value: {kind: date, date: \"2025-03-20\"}}\n      - {position: 1, value: {kind: date, date: \"2025-03-27\"}}\n  - thread: T001\n    key: deadline\n    positions:\n      - {position: 0, value: {kind: date, date: \"2025-03-20\"}}\n      - {position: 1, value: {kind: date, date: \"2025-03-27\"}}",
    );
    assert_check(&findings, "value-table-duplicate");
}

#[test]
fn value_tables_must_reference_declared_threads() {
    // Re-pointing the table (not the ref) keeps the change-announced
    // warn quiet; E002's dangling ref reports the same check id.
    let findings = lint_mutated(
        "thread: T001\n    key: deadline",
        "thread: T999\n    key: deadline",
    );
    assert_check(&findings, "value-table-ref");
}

#[test]
fn value_table_text_values_may_not_be_empty() {
    let findings = lint_mutated(
        "      - {position: 0, value: {kind: date, date: \"2025-03-20\"}}",
        "      - {position: 0, value: {kind: text, text: \"   \"}}",
    );
    assert_check(&findings, "value-table-value");
}

#[test]
fn value_table_numbers_must_be_finite() {
    // .nan parses as a YAML float, so only the lint can reject it.
    let findings = lint_mutated(
        "      - {position: 0, value: {kind: date, date: \"2025-03-20\"}}",
        "      - {position: 0, value: {kind: number, number: .nan}}",
    );
    assert_check(&findings, "value-table-value");
}

#[test]
fn value_changes_without_an_announcing_ref_warn() {
    // Pointing E002's value_ref at position 0 leaves the table's
    // position-1 change unannounced.
    let findings = lint_mutated(
        "      - {thread: T001, key: deadline, position: 1}",
        "      - {thread: T001, key: deadline, position: 0}",
    );
    assert_check(&findings, "value-table-change-ref");
    assert!(findings
        .iter()
        .any(|f| f.check == "value-table-change-ref" && f.severity == lint::Severity::Warn));
}

#[test]
fn matters_need_at_least_one_email() {
    let findings = lint_mutated(
        "emails:\n      - {email: E008, primary: false}\n\nthreads:",
        "emails: []\n\nthreads:",
    );
    assert_check(&findings, "matter-empty");
}

#[test]
fn matter_thread_links_must_reference_declared_threads() {
    let findings = lint_mutated("    threads: [T001, T004]", "    threads: [T001, T999]");
    assert_check(&findings, "matter-ref");
}

#[test]
fn traps_need_designated_appears_in_emails() {
    let findings = lint_mutated("appears_in: [E012]", "appears_in: []");
    assert_check(&findings, "trap-empty");
}

#[test]
fn trap_designations_must_reference_real_emails() {
    // E012 stays listed so the trap's involvement there stays legal;
    // only the unknown E999 is reported.
    let findings = lint_mutated("appears_in: [E012]", "appears_in: [E012, E999]");
    assert_check(&findings, "trap-ref");
}

#[test]
fn queries_need_lookup_steps() {
    let findings = lint_mutated(
        "steps:\n        - {op: resolve_alias, form: \"Bob Reyes\"}\n        - {op: project, fields: [name, organization]}",
        "steps: []",
    );
    assert_check(&findings, "query-empty");
}

#[test]
fn worlds_without_emails_are_reported() {
    let mut world = parse_world(MINIMAL).expect("minimal fixture must parse");
    world.emails.clear();
    let findings = lint::run(&world);
    assert_check(&findings, "calibration-empty");
}

#[test]
fn automated_share_must_stay_in_range() {
    // 8 of 20 emails are automated-class (share 0.40); min 0.5 excludes it.
    let findings = lint_mutated(
        "automated_share: {min: 0.2, max: 0.6}",
        "automated_share: {min: 0.5, max: 0.6}",
    );
    assert_check(&findings, "calibration-automated-share");
}

#[test]
fn top10_sender_share_must_stay_in_range() {
    // 9 distinct senders carry all 20 emails (share 1.0); max 0.9 excludes it.
    let findings = lint_mutated(
        "top10_sender_share: {min: 0.5, max: 1.0}",
        "top10_sender_share: {min: 0.5, max: 0.9}",
    );
    assert_check(&findings, "calibration-top10-sender-share");
}

#[test]
fn senders_appearing_once_share_must_stay_in_range() {
    // 4 of 9 distinct senders appear exactly once (share 0.444); min 0.5
    // excludes it.
    let findings = lint_mutated(
        "senders_appearing_once: {min: 0.2, max: 0.7}",
        "senders_appearing_once: {min: 0.5, max: 0.7}",
    );
    assert_check(&findings, "calibration-senders-once");
}

#[test]
fn singleton_thread_share_must_stay_in_range() {
    // 13 of 16 threads hold one email (share 0.8125); min 0.9 excludes it.
    let findings = lint_mutated(
        "singleton_thread_share: {min: 0.7, max: 1.0}",
        "singleton_thread_share: {min: 0.9, max: 1.0}",
    );
    assert_check(&findings, "calibration-singleton-share");
}

#[test]
fn spans_shorter_than_the_minimum_months_are_reported() {
    // 2025-03-01..2025-04-15 is ~1.5 months; min 2 excludes it.
    let findings = lint_mutated("    min_span_months: 1", "    min_span_months: 2");
    assert_check(&findings, "calibration-span");
}

#[test]
fn fewer_french_threads_than_the_minimum_is_reported() {
    // Only T006 is fully French; min 2 excludes it.
    let findings = lint_mutated("french_thread_min: 1", "french_thread_min: 2");
    assert_check(&findings, "calibration-french");
}

#[test]
fn class_counts_below_their_floors_are_reported() {
    // The fixture holds exactly 2 newsletter emails; floor 3 excludes it.
    let findings = lint_mutated("newsletter: 2", "newsletter: 3");
    assert_check(&findings, "calibration-class-floor");
}

#[test]
fn length_buckets_must_be_numeric_lo_hi_ranges() {
    let findings = lint_mutated("\"150-300\": 0.05", "\"150-3x\": 0.05");
    assert_check(&findings, "style-bucket");
}

#[test]
fn sampled_lengths_must_track_the_targets() {
    // 11 personal emails: 7 midpoints land in 40-80 (0.636 vs 0.80) and
    // 3 in 20-40 (0.273 vs 0.0) — both off by more than the ±0.15 band.
    // The histogram still sums to 1.0 so style-sum stays quiet.
    let findings = lint_mutated(
        "\"20-40\": 0.25, \"40-80\": 0.55",
        "\"20-40\": 0.0, \"40-80\": 0.80",
    );
    assert_check(&findings, "style-length");
}

#[test]
fn taxonomy_must_match_the_fixed_class_list() {
    let findings = lint_mutated(
        "  taxonomy: [personal, newsletter, transactional, notification, calendar, automated]",
        "  taxonomy: [personal, newsletter, transactional, notification, calendar]",
    );
    assert_check(&findings, "meta-taxonomy");
}

#[test]
fn persona_links_must_reference_declared_personas() {
    let findings = lint_mutated("      persona: PER01", "      persona: PER99");
    assert_check(&findings, "persona-ref");
}

#[test]
fn personas_need_facts() {
    let findings = lint_mutated(
        "    facts:\n      - \"Joined Northlight in 2023\"\n      - \"Off grid Friday afternoons\"",
        "    facts: []",
    );
    assert_check(&findings, "persona-facts");
}

#[test]
fn persona_relationships_must_reference_declared_people() {
    let findings = lint_mutated(
        "      - {with: P03, label: \"mentors\"}",
        "      - {with: P99, label: \"mentors\"}",
    );
    assert_check(&findings, "persona-relationship");
}

#[test]
fn personal_mail_participants_without_a_persona_warn() {
    // P04 sends and receives personal mail; dropping the persona link
    // must warn (traps are exempt, P04 is not one).
    let findings = lint_mutated(
        "      persona: PER04\n      collision_group: bob-reyes",
        "      collision_group: bob-reyes",
    );
    assert_check(&findings, "persona-coverage");
    assert!(findings
        .iter()
        .any(|f| f.check == "persona-coverage" && f.severity == lint::Severity::Warn));
}

#[test]
fn surface_forms_nested_inside_other_entities_are_errors() {
    // "Marc" (new nickname on P04) word-bound-nests inside P02's
    // canonical "Marc Tremblay": masking would hide the leak the
    // forbidden-alias scan exists to catch.
    let findings = lint_mutated(
        "        - {form: \"Bob Reyes\", kind: display_name, emails: []}\n      persona: PER04",
        "        - {form: \"Bob Reyes\", kind: display_name, emails: []}\n        - {form: \"Marc\", kind: nickname, emails: []}\n      persona: PER04",
    );
    assert_check(&findings, "surface-nesting");
    assert!(findings.iter().any(|f| f.check == "surface-nesting"
        && f.message.contains("'Marc'")
        && f.message.contains("'Marc Tremblay'")));
}

#[test]
fn shared_first_names_without_surface_nesting_stay_clean() {
    // P03 renamed "Sarah Chenberg": "Sarah Chen" (P01) shares the first
    // name but the flank after "Chen" is alphanumeric, so the
    // word-boundary rule must not flag it.
    let findings = lint_mutated(
        "canonical: {name: \"Devi Rao\", organization: O01, role: \"Designer\"}",
        "canonical: {name: \"Sarah Chenberg\", organization: O01, role: \"Designer\"}",
    );
    assert!(
        !findings.iter().any(|f| f.check == "surface-nesting"),
        "unexpected findings: {findings:#?}"
    );
}

#[test]
fn collision_twins_sharing_an_identical_form_stay_clean() {
    // P04/P05 legally share the exact form "Bob Reyes"; equality is not
    // containment.
    let world = parse_world(MINIMAL).expect("minimal fixture must parse");
    assert!(!lint::run(&world)
        .iter()
        .any(|f| f.check == "surface-nesting"));
}

#[test]
fn people_of_matter_references_real_matters() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: people_of_matter, matter: M99}",
    );
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("people_of_matter references unknown matter M99")));
}

#[test]
fn emails_of_person_references_real_people() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: emails_of_person, person: P999}",
    );
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("emails_of_person references unknown person P999")));
}

#[test]
fn mentions_in_references_real_emails() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: mentions_in, email: E999}",
    );
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("mentions_in references unknown email E999")));
}

#[test]
fn value_changed_references_real_tables() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: value_changed, thread: T999, key: deadline}",
    );
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("value_changed references unknown table T999/deadline")));
}

#[test]
fn value_changed_positions_must_land_on_thread_emails() {
    let mutated = MINIMAL
        .replacen(
            "      - {position: 1, value: {kind: date, date: \"2025-03-27\"}}",
            "      - {position: 9, value: {kind: date, date: \"2025-03-27\"}}",
            1,
        )
        .replacen(
            "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
            "- {op: value_changed, thread: T001, key: deadline}",
            1,
        );
    let world = parse_world(&mutated).expect("mutated world must still parse");
    let findings = lint::run(&world);
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("value_changed position 9 is beyond thread T001's 2 emails")));
}

#[test]
fn date_parameters_must_be_iso_dates() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: quiet_since, date: summer}",
    );
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("quiet_since date 'summer' is not a YYYY-MM-DD date")));

    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: before_date, date: \"March 3\"}",
    );
    assert_check(&findings, "query-ref");
    assert!(findings.iter().any(|f| f
        .message
        .contains("before_date date 'March 3' is not a YYYY-MM-DD date")));
}

#[test]
fn email_set_steps_require_a_preceding_email_list() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: latest_by_date}",
    );
    assert_check(&findings, "query-chain");
    assert!(findings.iter().any(|f| f
        .message
        .contains("latest_by_date needs a preceding email-list step")));

    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: before_date, date: \"2025-03-01\"}",
    );
    assert_check(&findings, "query-chain");
    assert!(findings.iter().any(|f| f
        .message
        .contains("before_date needs a preceding email-list step")));
}

#[test]
fn chained_email_set_steps_pass_the_lint() {
    let findings = lint_mutated(
        "- {op: resolve_alias, form: \"S. Chen\"}\n        - {op: project, fields: [name, organization]}",
        "- {op: emails_of_matter, matter: M01}\n        - {op: after_date, date: \"2025-03-11\"}\n        - {op: latest_by_date}",
    );
    assert!(
        !findings.iter().any(|f| f.check == "query-chain"),
        "a valid email-set chain must stay clean: {findings:#?}"
    );
}
