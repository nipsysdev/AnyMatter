use anymatter_eval::lookup::{self, LookupError, Value, Views};
use anymatter_eval::parse_world;
use anymatter_eval::schema::ValueAt as TableEntry;
use anymatter_eval::schema::{
    Lookup, LookupStep, Matter, MatterEmail, ProjectField, Query, TieBreak, TieBreakRule,
    TypedValue, ValueTable, World,
};

fn minimal() -> World {
    parse_world(include_str!("fixtures/minimal.yaml")).expect("minimal fixture parses")
}

fn typed_date(day: chrono::NaiveDate) -> Value {
    Value::Typed(TypedValue::Date { date: day })
}

fn typed_number(number: f64) -> Value {
    Value::Typed(TypedValue::Number { number })
}

fn typed_text(text: &str) -> Value {
    Value::Typed(TypedValue::Text {
        text: text.to_owned(),
    })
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
        Ok(typed_date(
            chrono::NaiveDate::from_ymd_opt(2025, 3, 20).unwrap()
        ))
    );
    assert_eq!(
        run(&world, vec![at(1)]),
        Ok(typed_date(
            chrono::NaiveDate::from_ymd_opt(2025, 3, 27).unwrap()
        ))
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
                value: TypedValue::Number { number: 500.0 },
            },
            TableEntry {
                position: 2,
                value: TypedValue::Number { number: 700.0 },
            },
        ],
    });
    let at = |position: usize| LookupStep::ValueAt {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        position,
    };
    assert_eq!(run(&world, vec![at(1)]), Ok(typed_number(500.0)));
    // Beyond the last entry it stays in force.
    assert_eq!(run(&world, vec![at(5)]), Ok(typed_number(700.0)));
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
                value: TypedValue::Number { number: 500.0 },
            },
            TableEntry {
                position: 4,
                value: TypedValue::Number { number: 700.0 },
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
fn value_at_reads_text_values_verbatim() {
    let mut world = minimal();
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "stage".to_owned(),
        positions: vec![
            TableEntry {
                position: 0,
                value: TypedValue::Text {
                    text: "discovery".to_owned(),
                },
            },
            TableEntry {
                position: 2,
                value: TypedValue::Text {
                    text: "final delivery".to_owned(),
                },
            },
        ],
    });
    let at = |position: usize| LookupStep::ValueAt {
        thread: "T002".to_owned(),
        key: "stage".to_owned(),
        position,
    };
    assert_eq!(run(&world, vec![at(0)]), Ok(typed_text("discovery")));
    // Position 1 sits in the position-0 entry's range.
    assert_eq!(run(&world, vec![at(1)]), Ok(typed_text("discovery")));
    assert_eq!(run(&world, vec![at(2)]), Ok(typed_text("final delivery")));
}

#[test]
fn value_changed_lists_text_changes_with_their_dates() {
    let mut world = minimal();
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "stage".to_owned(),
        positions: vec![
            TableEntry {
                position: 0,
                value: TypedValue::Text {
                    text: "discovery".to_owned(),
                },
            },
            TableEntry {
                position: 2,
                value: TypedValue::Text {
                    text: "final delivery".to_owned(),
                },
            },
        ],
    });
    let steps = vec![LookupStep::ValueChanged {
        thread: "T002".to_owned(),
        key: "stage".to_owned(),
    }];
    // The change email is T002's third email E005.
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![change(
            "2025-03-05T16:45:00+00:00",
            "final delivery"
        )]))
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
            got: "table value"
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
fn people_of_matter_dedupes_participants_in_corpus_order() {
    let world = minimal();
    let steps = vec![LookupStep::PeopleOfMatter {
        matter: "M01".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![
            entity("P01"),
            entity("P02"),
            entity("P03")
        ]))
    );
}

#[test]
fn people_of_matter_skips_organization_participants() {
    let mut world = minimal();
    world.matters.push(Matter {
        id: "M03".to_owned(),
        name: "Machine mail matter".to_owned(),
        summary: String::new(),
        emails: vec![MatterEmail {
            email: "E011".to_owned(),
            primary: true,
        }],
        threads: vec![],
        evidence_profile: None,
    });
    let steps = vec![LookupStep::PeopleOfMatter {
        matter: "M03".to_owned(),
    }];
    // E011 is sent by the Meridian Bank organization to P01: only the
    // human participant counts.
    assert_eq!(run(&world, steps), Ok(Value::List(vec![entity("P01")])));
}

#[test]
fn people_of_matter_unknown_matter_errors() {
    let world = minimal();
    let steps = vec![LookupStep::PeopleOfMatter {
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
fn emails_of_person_lists_sent_and_received_in_date_order() {
    let world = minimal();
    let steps = vec![LookupStep::EmailsOfPerson {
        person: "P02".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![
            email("E001"),
            email("E009"),
            email("E002"),
            email("E010")
        ]))
    );
}

#[test]
fn emails_of_person_unknown_or_non_person_errors() {
    let world = minimal();
    let unknown = vec![LookupStep::EmailsOfPerson {
        person: "P99".to_owned(),
    }];
    assert_eq!(
        run(&world, unknown),
        Err(LookupError::UnknownRef {
            what: "person",
            id: "P99".to_owned()
        })
    );
    let organization = vec![LookupStep::EmailsOfPerson {
        person: "O02".to_owned(),
    }];
    assert_eq!(
        run(&world, organization),
        Err(LookupError::UnknownRef {
            what: "person",
            id: "O02".to_owned()
        })
    );
}

#[test]
fn latest_by_date_picks_the_most_recent_email() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::LatestByDate,
    ];
    assert_eq!(run(&world, steps), Ok(email("E002")));
}

#[test]
fn latest_by_date_rejects_non_email_lists() {
    let world = minimal();
    let steps = vec![
        LookupStep::ThreadsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::LatestByDate,
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::StepMismatch {
            step: "latest_by_date",
            got: "list"
        })
    );
}

#[test]
fn latest_by_date_rejects_empty_list() {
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
        LookupStep::LatestByDate,
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::StepMismatch {
            step: "latest_by_date",
            got: "empty list"
        })
    );
}

fn change(date: &str, value: &str) -> Value {
    let mut fields = std::collections::BTreeMap::new();
    fields.insert("date".to_owned(), date.to_owned());
    fields.insert("value".to_owned(), value.to_owned());
    Value::Fields(fields)
}

#[test]
fn value_changed_lists_changes_with_their_dates() {
    let world = minimal();
    let steps = vec![LookupStep::ValueChanged {
        thread: "T001".to_owned(),
        key: "deadline".to_owned(),
    }];
    // Position 1 is a change (03-20 -> 03-27); the announcing email is
    // T001's second email E002.
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![change(
            "2025-03-12T14:02:00+00:00",
            "2025-03-27"
        )]))
    );
}

#[test]
fn value_changed_skips_reasserted_values() {
    let mut world = minimal();
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        positions: vec![
            TableEntry {
                position: 0,
                value: TypedValue::Number { number: 500.0 },
            },
            TableEntry {
                position: 1,
                value: TypedValue::Number { number: 500.0 },
            },
            TableEntry {
                position: 2,
                value: TypedValue::Number { number: 700.0 },
            },
        ],
    });
    let steps = vec![LookupStep::ValueChanged {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
    }];
    // Position 1 reasserts 500, so only position 2 is a change; the
    // date comes from T002's third email E005.
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![change(
            "2025-03-05T16:45:00+00:00",
            "700"
        )]))
    );
}

#[test]
fn value_changed_unknown_table_errors() {
    let world = minimal();
    let steps = vec![LookupStep::ValueChanged {
        thread: "T999".to_owned(),
        key: "deadline".to_owned(),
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
fn before_date_keeps_only_earlier_emails() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::BeforeDate {
            date: "2025-03-12".to_owned(),
        },
    ];
    // The boundary day itself is excluded: E002 is dated 2025-03-12.
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![email("E001"), email("E008")]))
    );
}

#[test]
fn after_date_keeps_only_later_emails() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::AfterDate {
            date: "2025-03-11".to_owned(),
        },
    ];
    // E008 sits on the boundary day and is excluded.
    assert_eq!(run(&world, steps), Ok(Value::List(vec![email("E002")])));
}

#[test]
fn date_filters_reject_malformed_dates_and_non_lists() {
    let world = minimal();
    let steps = vec![
        LookupStep::EmailsOfMatter {
            matter: "M01".to_owned(),
        },
        LookupStep::BeforeDate {
            date: "March 3".to_owned(),
        },
    ];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::InvalidDate {
            date: "March 3".to_owned()
        })
    );
    let entity_input = vec![
        LookupStep::ResolveAlias {
            form: "S. Chen".to_owned(),
        },
        LookupStep::AfterDate {
            date: "2025-03-11".to_owned(),
        },
    ];
    assert_eq!(
        run(&world, entity_input),
        Err(LookupError::StepMismatch {
            step: "after_date",
            got: "entity"
        })
    );
}

#[test]
fn quiet_since_lists_persons_silent_before_the_day() {
    let world = minimal();
    let steps = vec![LookupStep::QuietSince {
        date: "2025-03-15".to_owned(),
    }];
    // Last participation: P02 03-13, P04 03-07 (both quiet); P01 03-21,
    // P03 03-22, P07 03-18 (all active). P05 and P06 never participate
    // and never qualify.
    assert_eq!(
        run(&world, steps),
        Ok(Value::List(vec![entity("P02"), entity("P04")]))
    );
}

#[test]
fn quiet_since_rejects_malformed_dates() {
    let world = minimal();
    let steps = vec![LookupStep::QuietSince {
        date: "summer".to_owned(),
    }];
    assert_eq!(
        run(&world, steps),
        Err(LookupError::InvalidDate {
            date: "summer".to_owned()
        })
    );
}

#[test]
fn mentions_in_lists_the_entities_named_in_prose() {
    let world = minimal();
    let steps = vec![LookupStep::MentionsIn {
        email: "E001".to_owned(),
    }];
    assert_eq!(run(&world, steps), Ok(Value::List(vec![entity("O05")])));
}

#[test]
fn mentions_in_drops_trap_mentions() {
    let world = minimal();
    // E012's only mention is the trap editor; trap mentions are refusal
    // probes, never answers.
    let steps = vec![LookupStep::MentionsIn {
        email: "E012".to_owned(),
    }];
    assert_eq!(run(&world, steps), Ok(Value::List(vec![])));
}

#[test]
fn mentions_in_unknown_email_errors() {
    let world = minimal();
    let steps = vec![LookupStep::MentionsIn {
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
fn answer_key_gate_passes_new_verb_queries() {
    let mut world = minimal();
    world.queries = vec![
        query(
            "QP",
            vec![
                LookupStep::PeopleOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query(
            "QQ",
            vec![
                LookupStep::EmailsOfPerson {
                    person: "P04".to_owned(),
                },
                LookupStep::LatestByDate,
            ],
            false,
        ),
        query(
            "QR",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::AfterDate {
                    date: "2025-03-11".to_owned(),
                },
                LookupStep::FirstByDate,
            ],
            false,
        ),
    ];
    assert_eq!(lookup::answer_key_gate(&world), Vec::<String>::new());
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
        difficulty: None,
        drawer: false,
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
        difficulty: None,
        drawer: false,
    }
}
