use anymatter_eval::lookup::{self, LookupError, Value, Views};
use anymatter_eval::parse_world;
use anymatter_eval::schema::ValueAt as TableEntry;
use anymatter_eval::schema::{
    Lookup, LookupStep, Matter, MatterEmail, ProjectField, Query, TieBreak, TieBreakRule,
    ValueTable, World,
};

fn minimal() -> World {
    parse_world(include_str!("fixtures/minimal.yaml")).expect("minimal fixture parses")
}

fn run(world: &World, steps: Vec<LookupStep>) -> Result<Value, LookupError> {
    exec_with_tie(world, steps, no_tie())
}

fn exec_with_tie(
    world: &World,
    steps: Vec<LookupStep>,
    tie: TieBreak,
) -> Result<Value, LookupError> {
    lookup::exec(&Views::from_world(world), &Lookup { steps }, &tie)
}

fn no_tie() -> TieBreak {
    TieBreak {
        rule: TieBreakRule::None,
        entity: None,
    }
}

fn explicit_tie(entity: &str) -> TieBreak {
    TieBreak {
        rule: TieBreakRule::Explicit,
        entity: Some(entity.to_owned()),
    }
}

fn alias(form: &str) -> LookupStep {
    LookupStep::ResolveAlias {
        form: form.to_owned(),
    }
}

fn project(fields: &[ProjectField]) -> LookupStep {
    LookupStep::Project {
        fields: fields.to_vec(),
    }
}

fn entity(id: &str) -> Value {
    Value::Entity(id.to_owned())
}

fn email(id: &str) -> Value {
    Value::Email(id.to_owned())
}

fn matter_mut<'a>(world: &'a mut World, id: &str) -> &'a mut Matter {
    world
        .matters
        .iter_mut()
        .find(|matter| matter.id == id)
        .expect("matter exists")
}

#[test]
fn resolve_alias_matches_unique_form() {
    let world = minimal();
    assert_eq!(run(&world, vec![alias("S. Chen")]), Ok(entity("P01")));
}

#[test]
fn canonical_name_repeated_as_alias_stays_single_candidate() {
    let world = minimal();
    assert_eq!(run(&world, vec![alias("Sarah Chen")]), Ok(entity("P01")));
}

#[test]
fn resolve_alias_matches_address_surface() {
    let world = minimal();
    assert_eq!(
        run(&world, vec![alias("sarah@northlight.studio")]),
        Ok(entity("P01"))
    );
}

#[test]
fn collision_without_tie_break_is_ambiguous() {
    let world = minimal();
    assert_eq!(
        run(&world, vec![alias("Bob Reyes")]),
        Err(LookupError::AmbiguousAlias {
            form: "Bob Reyes".to_owned(),
            candidates: vec!["P04".to_owned(), "P05".to_owned()]
        })
    );
}

#[test]
fn explicit_tie_break_resolves_collision() {
    let world = minimal();
    assert_eq!(
        exec_with_tie(&world, vec![alias("Bob Reyes")], explicit_tie("P05")),
        Ok(entity("P05"))
    );
}

#[test]
fn explicit_tie_break_outside_candidates_stays_ambiguous() {
    let world = minimal();
    assert_eq!(
        exec_with_tie(&world, vec![alias("Bob Reyes")], explicit_tie("P01")),
        Err(LookupError::AmbiguousAlias {
            form: "Bob Reyes".to_owned(),
            candidates: vec!["P04".to_owned(), "P05".to_owned()]
        })
    );
}

#[test]
fn unresolvable_alias_errors() {
    let world = minimal();
    assert_eq!(
        run(&world, vec![alias("Nobody McUnknowable")]),
        Err(LookupError::UnresolvableAlias {
            form: "Nobody McUnknowable".to_owned()
        })
    );
}

#[test]
fn trap_alias_short_circuits_the_chain() {
    let world = minimal();
    let steps = vec![alias("Jean Perron"), project(&[ProjectField::Name])];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::TrapResolved {
            entity: "P06".to_owned()
        })
    );
}

#[test]
fn sender_of_yields_sender_entity() {
    let world = minimal();
    let person_sent = vec![LookupStep::SenderOf {
        email: "E001".to_owned(),
    }];
    assert_eq!(run(&world, person_sent), Ok(entity("P01")));
    let org_sent = vec![LookupStep::SenderOf {
        email: "E011".to_owned(),
    }];
    assert_eq!(run(&world, org_sent), Ok(entity("O02")));
}

#[test]
fn sender_of_unknown_email_errors() {
    let world = minimal();
    let steps = vec![LookupStep::SenderOf {
        email: "E999".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::UnknownRef {
            what: "email",
            id: "E999".to_owned()
        })
    );
}

#[test]
fn emails_of_matter_dedupes_and_keeps_world_order() {
    let mut world = minimal();
    matter_mut(&mut world, "M01").emails.push(MatterEmail {
        email: "E001".to_owned(),
        primary: false,
    });
    let steps = vec![LookupStep::EmailsOfMatter {
        matter: "M01".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![
            email("E001"),
            email("E002"),
            email("E008")
        ]))
    );
}

#[test]
fn email_informing_two_matters_lists_once_per_matter() {
    let world = minimal();
    let steps = vec![LookupStep::EmailsOfMatter {
        matter: "M02".to_owned(),
    }];
    assert_eq!(run(&world, steps), Ok(Value::List(vec![email("E008")])));
}

#[test]
fn emails_of_matter_unknown_matter_errors() {
    let world = minimal();
    let steps = vec![LookupStep::EmailsOfMatter {
        matter: "M99".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::UnknownRef {
            what: "matter",
            id: "M99".to_owned()
        })
    );
}

#[test]
fn threads_of_matter_lists_joined_threads() {
    let world = minimal();
    let steps = vec![LookupStep::ThreadsOfMatter {
        matter: "M01".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![
            Value::Thread("T001".to_owned()),
            Value::Thread("T004".to_owned())
        ]))
    );
}

#[test]
fn value_at_reads_explicit_positions() {
    let world = minimal();
    let at = |position: usize| LookupStep::ValueAt {
        thread: "T001".to_owned(),
        key: "deadline".to_owned(),
        position,
    };
    assert_eq!(
        run(&world, vec![at(0)]),
        Ok(Value::Str("2025-03-20".into()))
    );
    assert_eq!(
        run(&world, vec![at(1)]),
        Ok(Value::Str("2025-03-27".into()))
    );
}

#[test]
fn value_at_unknown_table_errors() {
    let world = minimal();
    let steps = vec![LookupStep::ValueAt {
        thread: "T999".to_owned(),
        key: "deadline".to_owned(),
        position: 0,
    }];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::UnknownRef {
            what: "value_table",
            id: "T999/deadline".to_owned()
        })
    );
}

#[test]
fn value_at_gap_position_yields_the_applicable_value() {
    // A table entry applies from its position until the next change:
    // position 1 sits in the position-0 entry's range.
    let mut world = minimal();
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        positions: vec![
            TableEntry {
                position: 0,
                value: "500".to_owned(),
            },
            TableEntry {
                position: 2,
                value: "700".to_owned(),
            },
        ],
    });
    let at = |position: usize| LookupStep::ValueAt {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        position,
    };
    assert_eq!(run(&world, vec![at(1)]), Ok(Value::Str("500".into())));
    // Beyond the last entry it stays in force.
    assert_eq!(run(&world, vec![at(5)]), Ok(Value::Str("700".into())));
}

#[test]
fn value_at_before_every_entry_errors() {
    let mut world = minimal();
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        positions: vec![
            TableEntry {
                position: 2,
                value: "500".to_owned(),
            },
            TableEntry {
                position: 4,
                value: "700".to_owned(),
            },
        ],
    });
    let steps = vec![LookupStep::ValueAt {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        position: 1,
    }];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::NoValueAt {
            thread: "T002".to_owned(),
            key: "budget".to_owned(),
            position: 1
        })
    );
}

#[test]
fn count_counts_a_list() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::Count,
    ];
    assert_eq!(run(&world, steps), Ok(Value::Count(3)));
}

#[test]
fn count_rejects_non_list_input() {
    let world = minimal();
    let steps = vec![
        LookupStep::ValueAt {
            thread: "T001".to_owned(),
            key: "deadline".to_owned(),
            position: 0,
        },
        LookupStep::Count,
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::StepMismatch {
            step: "count",
            got: "string"
        })
    );
}

#[test]
fn first_by_date_picks_the_earliest_email() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::FirstByDate,
    ];
    assert_eq!(run(&world, steps), Ok(email("E001")));
}

#[test]
fn first_by_date_rejects_non_email_lists() {
    let world = minimal();
    let steps = vec![
        LookupStep::ThreadsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::FirstByDate,
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::StepMismatch {
            step: "first_by_date",
            got: "list"
        })
    );
}

#[test]
fn first_by_date_rejects_empty_list() {
    let mut world = minimal();
    world.matters.push(Matter {
        id: "M99".to_owned(),
        name: "Empty matter".to_owned(),
        summary: String::new(),
        emails: vec![],
        threads: vec![],
        evidence_profile: None,
    });
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M99".to_owned(),
        },
        LookupStep::FirstByDate,
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::StepMismatch {
            step: "first_by_date",
            got: "empty list"
        })
    );
}

#[test]
fn project_renders_person_fields() {
    let world = minimal();
    let steps = vec![
        alias("S. Chen"),
        project(&[
            ProjectField::Name,
            ProjectField::Organization,
            ProjectField::Role,
        ]),
    ];
    let mut expected = std::collections::BTreeMap::new();
    expected.insert("name".to_owned(), "Sarah Chen".to_owned());
    expected.insert("organization".to_owned(), "Northlight Studio".to_owned());
    expected.insert("role".to_owned(), "Studio Director".to_owned());
    assert_eq!(run(&world, steps), Ok(Value::Fields(expected)));
}

#[test]
fn project_is_total_for_organizations_and_orgless_people() {
    let world = minimal();
    let org_steps = vec![
        alias("Meridian Bank"),
        project(&[
            ProjectField::Name,
            ProjectField::Organization,
            ProjectField::Role,
        ]),
    ];
    let mut org_fields = std::collections::BTreeMap::new();
    org_fields.insert("name".to_owned(), "Meridian Bank".to_owned());
    org_fields.insert("organization".to_owned(), String::new());
    org_fields.insert("role".to_owned(), String::new());
    assert_eq!(run(&world, org_steps), Ok(Value::Fields(org_fields)));

    let orgless_steps = vec![
        alias("IT Helpdesk"),
        project(&[ProjectField::Organization, ProjectField::Role]),
    ];
    let mut orgless = std::collections::BTreeMap::new();
    orgless.insert("organization".to_owned(), String::new());
    orgless.insert("role".to_owned(), String::new());
    assert_eq!(run(&world, orgless_steps), Ok(Value::Fields(orgless)));
}

#[test]
fn project_rejects_non_entity_input() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        project(&[ProjectField::Name]),
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::StepMismatch {
            step: "project",
            got: "list"
        })
    );
}

#[test]
fn empty_lookup_errors() {
    let world = minimal();
    assert_eq!(
        run(&world, vec![]),
        Err(LookupError::StepMismatch {
            step: "lookup",
            got: "no steps"
        })
    );
}

#[test]
fn answer_key_gate_passes_the_minimal_fixture() {
    let world = minimal();
    assert_eq!(lookup::answer_key_gate(&world), Vec::<String>::new());
}

#[test]
fn answer_key_gate_collects_failures_per_query() {
    let mut world = minimal();
    world.queries = vec![
        query("Q01", vec![alias("Jean Perron")], false),
        query("Q02", vec![alias("S. Chen")], true),
        query("Q03", vec![alias("Nobody McUnknowable")], false),
        query("Q04", vec![alias("Jean Perron")], true),
    ];
    let failures = lookup::answer_key_gate(&world);
    assert_eq!(
        failures.len(),
        3,
        "one line per failing query: {failures:?}"
    );
    assert!(
        failures[0].starts_with("Q01 question about Q01: resolved trap entity P06"),
        "{}",
        failures[0]
    );
    assert!(
        failures[1]
            .starts_with("Q02 question about Q02: expected a refusal but the lookup resolved"),
        "{}",
        failures[1]
    );
    assert!(
        failures[2].starts_with("Q03 question about Q03: alias 'Nobody McUnknowable'"),
        "{}",
        failures[2]
    );
}

#[test]
fn answer_key_gate_truncates_long_questions() {
    let mut world = minimal();
    let long_question = "x".repeat(80);
    world.queries = vec![Query {
        id: "Q01".to_owned(),
        question: long_question,
        lookup: Lookup {
            steps: vec![alias("Nobody McUnknowable")],
        },
        tie_break: no_tie(),
        answer_shape: None,
        expected_refusal: false,
    }];
    let failures = lookup::answer_key_gate(&world);
    assert_eq!(failures.len(), 1);
    let question_part = failures[0].split(": ").next().expect("prefix present");
    assert!(question_part.ends_with('…'), "{}", failures[0]);
    assert_eq!(question_part.chars().count(), 4 + 48 + 1);
}

#[test]
fn frozen_northlight_answer_key_gate_passes() {
    let world = parse_world(include_str!("../scenarios/northlight-machine/world.yaml")).unwrap();
    let failures = lookup::answer_key_gate(&world);
    assert!(
        failures.is_empty(),
        "answer-key gate failures:\n{}",
        failures.join("\n")
    );
}

fn query(id: &str, steps: Vec<LookupStep>, expected_refusal: bool) -> Query {
    Query {
        id: id.to_owned(),
        question: format!("question about {id}"),
        lookup: Lookup { steps },
        tie_break: no_tie(),
        answer_shape: None,
        expected_refusal,
    }
}
