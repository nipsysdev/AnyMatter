use anymatter_eval::format::{composed_bodies, load_bodies_dir};
use anymatter_eval::lookup::{self, LookupError, Value, Views};
use anymatter_eval::manifest::{self, answer_json, ManifestError, ManifestMeta};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{
    Lookup, LookupStep, Participant, ProjectField, Query, TieBreak, TieBreakRule, TypedValue,
    ValueAt, ValueTable, World,
};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn minimal() -> World {
    parse_world(include_str!("fixtures/minimal.yaml")).expect("minimal fixture parses")
}

fn northlight() -> World {
    parse_world(include_str!("../scenarios/northlight-machine/world.yaml"))
        .expect("frozen world parses")
}

/// The frozen corpus's composed bodies: what the manifest scan reads
/// for the northlight world.
fn frozen_bodies() -> BTreeMap<String, String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios/northlight-machine/bodies");
    composed_bodies(&load_bodies_dir(&dir).expect("frozen bodies load"))
}

/// A body per world email that names nobody: no greeting or sign-off
/// row can come out of this text, whatever the world's pins declare.
fn plain_bodies(world: &World) -> BTreeMap<String, String> {
    world
        .emails
        .iter()
        .map(|email| {
            (
                email.id.clone(),
                "Hello,\n\nSome ordinary text about the work.\n\nBye now.".to_owned(),
            )
        })
        .collect()
}

fn temp_db(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "anymatter-eval-manifest-{name}-{}",
        std::process::id()
    ))
}

fn full_meta() -> ManifestMeta {
    ManifestMeta {
        realifier_severity: Some("nominal".to_owned()),
        bodies_vintage: Some("2".to_owned()),
        mail_parser_version: Some("0.11.8".to_owned()),
    }
}

fn no_tie() -> TieBreak {
    TieBreak {
        rule: TieBreakRule::None,
        entity: None,
    }
}

fn alias_step(form: &str) -> LookupStep {
    LookupStep::ResolveAlias {
        form: form.to_owned(),
    }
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

fn write_minimal(path: &Path, subjects: &BTreeMap<String, String>, meta: ManifestMeta) -> World {
    let world = minimal();
    manifest::write(&world, path, subjects, &plain_bodies(&world), meta)
        .expect("minimal manifest writes");
    world
}

fn scalar(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0))
        .expect("scalar query")
}

fn col(conn: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = conn.prepare(sql).expect("prepare");
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query");
    rows.collect::<Result<Vec<_>, _>>().expect("rows")
}

/// Every row of a table as pipe-joined cells in rowid order; NULLs
/// render as the literal NULL, integers as their digits.
fn dump(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
        .expect("prepare dump");
    let columns = stmt.column_count();
    let rows = stmt
        .query_map([], |row| {
            let mut cells = Vec::with_capacity(columns);
            for index in 0..columns {
                let cell = row
                    .get::<_, Option<String>>(index)
                    .ok()
                    .flatten()
                    .or_else(|| {
                        row.get::<_, Option<i64>>(index)
                            .ok()
                            .flatten()
                            .map(|number| number.to_string())
                    })
                    .unwrap_or_else(|| "NULL".to_owned());
                cells.push(cell);
            }
            Ok(cells.join("|"))
        })
        .expect("query dump");
    rows.collect::<Result<Vec<_>, _>>().expect("dump rows")
}

fn meta_value(conn: &Connection, key: &str) -> String {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
        row.get(0)
    })
    .expect("meta row")
}

fn answer_row(conn: &Connection, query_id: &str) -> (serde_json::Value, i64) {
    let (answer, refusal): (String, i64) = conn
        .query_row(
            "SELECT answer, refusal FROM answers WHERE query_id = ?1",
            [query_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("answer row");
    (
        serde_json::from_str(&answer).expect("answer is JSON"),
        refusal,
    )
}

/// For every query of the world: the answer derived from the manifest
/// must equal what world-backed lookup execution yields.
fn assert_manifest_matches_world(conn: &Connection, world: &World) {
    for q in &world.queries {
        let expected = lookup::exec(&Views::from_world(world), &q.lookup, &q.tie_break);
        let (answer, refusal) = answer_row(conn, &q.id);
        match expected {
            Ok(value) => {
                assert_eq!(refusal, 0, "{}", q.id);
                assert_eq!(
                    answer,
                    answer_json(&value, q.answer_shape.as_ref()).expect("shape applies"),
                    "{}",
                    q.id
                );
            }
            Err(LookupError::TrapResolved { entity }) => {
                assert!(q.expected_refusal, "{}", q.id);
                assert_eq!(refusal, 1, "{}", q.id);
                assert_eq!(answer, serde_json::json!({ "entity": entity }), "{}", q.id);
            }
            // The presupposition refusal: world-side execution dead-ends
            // on the missing referent and the manifest answers the
            // refusal.
            Err(
                error @ (LookupError::UnresolvableAlias { .. } | LookupError::UnknownRef { .. }),
            ) => {
                assert!(
                    q.expected_refusal,
                    "{}: unexpected lookup failure {error:?}",
                    q.id
                );
                assert_eq!(refusal, 1, "{}", q.id);
                assert_eq!(answer, serde_json::json!({ "missing": true }), "{}", q.id);
            }
            Err(other) => panic!("{}: unexpected lookup failure {other:?}", q.id),
        }
    }
}

#[test]
fn tables_carry_the_world() {
    let db = temp_db("tables");
    let _ = std::fs::remove_file(&db);
    let world = write_minimal(&db, &BTreeMap::new(), full_meta());
    let conn = Connection::open(&db).expect("open manifest");

    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM emails"),
        world.emails.len() as i64
    );
    let e001: (String, i64, i64, i64, String, String, String, String) = conn
        .query_row(
            "SELECT class, is_mailing_list, is_otp, spam_flag, thread_id, from_addr, to_addrs, subject
             FROM emails WHERE id = 'E001'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )
        .expect("E001 row");
    assert_eq!(
        e001,
        (
            "personal".to_owned(),
            0,
            0,
            0,
            "T001".to_owned(),
            "sarah@northlight.studio".to_owned(),
            "marc@halcyon.example".to_owned(),
            "[unrendered:E001]".to_owned()
        )
    );
    let date: String = conn
        .query_row("SELECT date_utc FROM emails WHERE id = 'E001'", [], |row| {
            row.get(0)
        })
        .expect("date row");
    assert_eq!(date, "2025-03-03T09:14:00+00:00");
    let pinned_subject: String = conn
        .query_row("SELECT subject FROM emails WHERE id = 'E008'", [], |row| {
            row.get(0)
        })
        .expect("subject row");
    assert_eq!(pinned_subject, "RE: Meeting");
    assert_eq!(
        scalar(
            &conn,
            "SELECT is_mailing_list FROM emails WHERE id = 'E012'"
        ),
        1
    );
    assert_eq!(
        scalar(&conn, "SELECT is_otp FROM emails WHERE id = 'E017'"),
        1
    );
    assert_eq!(
        scalar(&conn, "SELECT spam_flag FROM emails WHERE id = 'E016'"),
        1
    );
    // Mailbox truth: the owner's own sends are 'sent', everything
    // else — including org-sent mail to her — is 'archive'.
    assert_eq!(
        col(
            &conn,
            "SELECT mailbox FROM emails WHERE id IN ('E001', 'E002') ORDER BY id"
        ),
        vec!["sent", "archive"]
    );

    assert_eq!(scalar(&conn, "SELECT count(*) FROM matters"), 2);
    assert_eq!(
        col(
            &conn,
            "SELECT email_id || '/' || is_primary FROM matter_emails
             WHERE matter_id = 'M01' ORDER BY rowid"
        ),
        vec!["E001/1", "E002/0", "E008/0"]
    );
    assert_eq!(
        col(
            &conn,
            "SELECT email_id || '/' || is_primary FROM matter_emails
             WHERE matter_id = 'M02' ORDER BY rowid"
        ),
        vec!["E008/0"]
    );
    assert_eq!(
        col(
            &conn,
            "SELECT thread_id FROM matter_threads WHERE matter_id = 'M01' ORDER BY rowid"
        ),
        vec!["T001", "T004"]
    );

    assert_eq!(scalar(&conn, "SELECT count(*) FROM entities"), 13);
    let p01: (String, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT name, type, role, organization_id FROM entities WHERE canonical_id = 'P01'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("P01 row");
    assert_eq!(
        p01,
        (
            "Sarah Chen".to_owned(),
            "person".to_owned(),
            Some("Studio Director".to_owned()),
            Some("O01".to_owned())
        )
    );
    let o01: (String, String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT name, type, role, organization_id FROM entities WHERE canonical_id = 'O01'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("O01 row");
    assert_eq!(
        o01,
        (
            "Northlight Studio".to_owned(),
            "organization".to_owned(),
            None,
            None
        )
    );

    let mut pin_stmt = conn
        .prepare("SELECT entity_id, source_email_id FROM entity_aliases WHERE alias = ?1")
        .expect("prepare pins");
    let s_chen: Vec<(String, Option<String>)> = pin_stmt
        .query_map(["S. Chen"], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query pins")
        .collect::<Result<Vec<_>, _>>()
        .expect("pin rows");
    assert_eq!(s_chen, vec![("P01".to_owned(), Some("E001".to_owned()))]);
    assert_eq!(
        col(
            &conn,
            "SELECT entity_id FROM entity_aliases WHERE alias = 'sarah@northlight.studio'"
        ),
        vec!["P01"]
    );
    assert_eq!(
        col(
            &conn,
            "SELECT entity_id FROM entity_aliases WHERE alias = 'Bob Reyes'
             GROUP BY entity_id ORDER BY MIN(rowid)"
        ),
        vec!["P04", "P05"]
    );

    assert_eq!(col(&conn, "SELECT entity_id FROM traps"), vec!["P06"]);

    assert_eq!(
        col(
            &conn,
            "SELECT position || '=' || kind || '=' || value FROM value_tables
             WHERE thread_id = 'T001' AND key = 'deadline' ORDER BY position"
        ),
        vec!["0=date=2025-03-20", "1=date=2025-03-27"]
    );

    // One fact_gold row per (email, value_ref): the fixture's only
    // value_ref is E002's T001/deadline@1, resolved to the value
    // table's exact-position entry.
    assert_eq!(
        col(
            &conn,
            "SELECT email_id || '/' || thread_id || '/' || position || '/' || key
                 || '/' || kind || '/' || value FROM fact_gold ORDER BY rowid"
        ),
        vec!["E002/T001/1/deadline/date/2025-03-27"]
    );

    let (rule, tie): (String, Option<String>) = conn
        .query_row(
            "SELECT lookup_rule, tie_break FROM queries WHERE id = 'Q01'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("Q01 row");
    assert_eq!(
        rule,
        serde_json::to_string(&world.queries[0].lookup).unwrap()
    );
    assert_eq!(tie, None);
    let tie02: Option<String> = conn
        .query_row(
            "SELECT tie_break FROM queries WHERE id = 'Q02'",
            [],
            |row| row.get(0),
        )
        .expect("Q02 row");
    let parsed_tie: TieBreak =
        serde_json::from_str(&tie02.expect("explicit tie serialized")).unwrap();
    assert_eq!(parsed_tie.entity.as_deref(), Some("P05"));

    for (key, want) in [
        ("scenario_id", "minimal-fixture"),
        ("schema_version", "5"),
        ("generator", "anymatter_eval render"),
        ("realifier_severity", "nominal"),
        ("bodies_vintage", "2"),
        ("mail_parser_version", "0.11.8"),
    ] {
        assert_eq!(meta_value(&conn, key), want, "meta {key}");
    }
    let hash = meta_value(&conn, "world_hash");
    assert_eq!(hash.len(), 16, "world_hash is 16 hex digits: {hash}");
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

    assert_eq!(scalar(&conn, "PRAGMA user_version"), 5);

    assert!(!PathBuf::from(format!("{}-wal", db.display())).exists());
    assert!(!PathBuf::from(format!("{}-shm", db.display())).exists());
    assert!(!PathBuf::from(format!("{}-journal", db.display())).exists());
    let _ = std::fs::remove_file(&db);
}

#[test]
fn answers_match_world_lookups() {
    let db = temp_db("answers");
    let _ = std::fs::remove_file(&db);
    let mut world = minimal();
    world.queries = vec![
        query(
            "QA",
            vec![
                alias_step("S. Chen"),
                LookupStep::Project {
                    fields: vec![ProjectField::Name, ProjectField::Organization],
                },
            ],
            false,
        ),
        query(
            "QB",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query(
            "QC",
            vec![LookupStep::ValueAt {
                thread: "T001".to_owned(),
                key: "deadline".to_owned(),
                position: 1,
            }],
            false,
        ),
        query(
            "QD",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::FirstByDate,
            ],
            false,
        ),
        query(
            "QE",
            vec![
                LookupStep::SenderOf {
                    email: "E011".to_owned(),
                },
                LookupStep::Project {
                    fields: vec![ProjectField::Name],
                },
            ],
            false,
        ),
        query(
            "QF",
            vec![
                LookupStep::ThreadsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query("QG", vec![alias_step("Jean Perron")], true),
    ];
    let report = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect("manifest writes");
    assert_eq!(report.query_count, 7);
    assert_eq!(report.email_count, world.emails.len());
    assert_eq!(report.world_hash.len(), 16);

    let conn = Connection::open(&db).expect("open manifest");
    assert_manifest_matches_world(&conn, &world);

    let ids = col(&conn, "SELECT query_id FROM answers ORDER BY rowid");
    let mut sorted: Vec<&str> = world.queries.iter().map(|q| q.id.as_str()).collect();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);
    let _ = std::fs::remove_file(&db);
}

#[test]
fn frozen_northlight_answers_match_world_lookups() {
    let db = temp_db("northlight");
    let _ = std::fs::remove_file(&db);
    let world = northlight();
    manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &frozen_bodies(),
        ManifestMeta::default(),
    )
    .expect("frozen world manifest writes");
    let conn = Connection::open(&db).expect("open manifest");
    assert_eq!(
        scalar(&conn, "SELECT count(*) FROM answers"),
        world.queries.len() as i64
    );
    assert_manifest_matches_world(&conn, &world);
    assert_eq!(scalar(&conn, "SELECT count(*) FROM meta"), 4);
    let _ = std::fs::remove_file(&db);
}

/// One lookup chain per new verb, derived from the manifest's SQL and
/// from the world-backed views on the same fixture: identical answers
/// are the whole contract of the dual-substrate DSL.
#[test]
fn new_lookup_verbs_answer_identically_on_both_substrates() {
    let db = temp_db("new-verbs");
    let _ = std::fs::remove_file(&db);
    let mut world = minimal();
    world.queries = vec![
        query(
            "QV1",
            vec![
                LookupStep::PeopleOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query(
            "QV2",
            vec![LookupStep::PeopleOfMatter {
                matter: "M01".to_owned(),
            }],
            false,
        ),
        query(
            "QV3",
            vec![LookupStep::EmailsOfPerson {
                person: "P04".to_owned(),
            }],
            false,
        ),
        query(
            "QV4",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::LatestByDate,
            ],
            false,
        ),
        query(
            "QV5",
            vec![LookupStep::ValueChanged {
                thread: "T001".to_owned(),
                key: "deadline".to_owned(),
            }],
            false,
        ),
        query(
            "QV6",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::BeforeDate {
                    date: "2025-03-12".to_owned(),
                },
            ],
            false,
        ),
        query(
            "QV7",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::AfterDate {
                    date: "2025-03-11".to_owned(),
                },
            ],
            false,
        ),
        query(
            "QV8",
            vec![LookupStep::QuietSince {
                date: "2025-03-15".to_owned(),
            }],
            false,
        ),
        query(
            "QV9",
            vec![LookupStep::MentionsIn {
                email: "E001".to_owned(),
            }],
            false,
        ),
    ];
    manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect("manifest writes");
    let conn = Connection::open(&db).expect("open manifest");
    assert_manifest_matches_world(&conn, &world);

    // Pin one answer's exact JSON so the yielded change shape (date +
    // value fields, RFC 3339 timestamp) cannot drift silently.
    let (answer, _) = answer_row(&conn, "QV5");
    assert_eq!(
        answer,
        serde_json::json!({
            "list": [
                { "date": "2025-03-12T14:02:00+00:00", "value": "2025-03-27" }
            ]
        })
    );
    let (quiet, _) = answer_row(&conn, "QV8");
    assert_eq!(
        quiet,
        serde_json::json!({
            "list": [ { "entity": "P02" }, { "entity": "P04" } ]
        })
    );
    let _ = std::fs::remove_file(&db);
}

/// The same per-verb parity check on the frozen corpus's real data:
/// the scenario files stay untouched, the queries are swapped in on the
/// parsed world only.
#[test]
fn frozen_northlight_new_verbs_answer_identically_on_both_substrates() {
    let db = temp_db("frozen-new-verbs");
    let _ = std::fs::remove_file(&db);
    let mut world = northlight();
    let mentioned = world
        .emails
        .iter()
        .find(|email| !email.mentions.is_empty())
        .map(|email| email.id.clone())
        .expect("the frozen corpus names entities in prose");
    world.queries = vec![
        query(
            "QF1",
            vec![
                LookupStep::PeopleOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query(
            "QF2",
            vec![LookupStep::PeopleOfMatter {
                matter: "M01".to_owned(),
            }],
            false,
        ),
        query(
            "QF3",
            vec![LookupStep::EmailsOfPerson {
                person: "P01".to_owned(),
            }],
            false,
        ),
        query(
            "QF4",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::LatestByDate,
            ],
            false,
        ),
        query(
            "QF5",
            vec![LookupStep::ValueChanged {
                thread: "T001".to_owned(),
                key: "deadline".to_owned(),
            }],
            false,
        ),
        query(
            "QF6",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::BeforeDate {
                    date: "2024-07-01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query(
            "QF7",
            vec![
                LookupStep::EmailsOfMatter {
                    matter: "M01".to_owned(),
                },
                LookupStep::AfterDate {
                    date: "2024-07-01".to_owned(),
                },
                LookupStep::Count,
            ],
            false,
        ),
        query(
            "QF8",
            vec![LookupStep::QuietSince {
                date: "2024-07-01".to_owned(),
            }],
            false,
        ),
        query(
            "QF9",
            vec![LookupStep::MentionsIn { email: mentioned }],
            false,
        ),
    ];
    manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &frozen_bodies(),
        ManifestMeta::default(),
    )
    .expect("frozen manifest writes");
    let conn = Connection::open(&db).expect("open manifest");
    assert_manifest_matches_world(&conn, &world);

    // The frozen value table's own shape: positions 2 and 3 both change
    // (position 1 is a gap covered by the position-0 value), announced
    // by the thread's third and fourth emails.
    let (changes, _) = answer_row(&conn, "QF5");
    let items = changes
        .get("list")
        .and_then(|list| list.as_array())
        .expect("value_changed yields a list");
    assert_eq!(items.len(), 2, "{changes}");
    let _ = std::fs::remove_file(&db);
}

/// One value table per kind (date from the fixture, text and number
/// minted here on T002): value_at and value_changed must answer
/// identically on both substrates and serialize each kind to the same
/// canonical string.
#[test]
fn typed_value_tables_answer_identically_on_both_substrates() {
    let db = temp_db("typed-tables");
    let _ = std::fs::remove_file(&db);
    let mut world = minimal();
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "stage".to_owned(),
        positions: vec![
            ValueAt {
                position: 0,
                value: TypedValue::Text {
                    text: "discovery".to_owned(),
                },
            },
            ValueAt {
                position: 2,
                value: TypedValue::Text {
                    text: "final delivery".to_owned(),
                },
            },
        ],
    });
    world.value_tables.push(ValueTable {
        thread: "T002".to_owned(),
        key: "budget".to_owned(),
        positions: vec![
            ValueAt {
                position: 0,
                value: TypedValue::Number { number: 500.0 },
            },
            ValueAt {
                position: 2,
                value: TypedValue::Number { number: 1840.5 },
            },
        ],
    });
    world.queries = vec![
        query(
            "QT1",
            vec![LookupStep::ValueAt {
                thread: "T002".to_owned(),
                key: "stage".to_owned(),
                position: 2,
            }],
            false,
        ),
        query(
            "QT2",
            vec![LookupStep::ValueChanged {
                thread: "T002".to_owned(),
                key: "stage".to_owned(),
            }],
            false,
        ),
        query(
            "QT3",
            vec![LookupStep::ValueAt {
                thread: "T002".to_owned(),
                key: "budget".to_owned(),
                position: 1,
            }],
            false,
        ),
        query(
            "QT4",
            vec![LookupStep::ValueChanged {
                thread: "T002".to_owned(),
                key: "budget".to_owned(),
            }],
            false,
        ),
        query(
            "QT5",
            vec![LookupStep::ValueAt {
                thread: "T001".to_owned(),
                key: "deadline".to_owned(),
                position: 1,
            }],
            false,
        ),
        query(
            "QT6",
            vec![LookupStep::ValueChanged {
                thread: "T001".to_owned(),
                key: "deadline".to_owned(),
            }],
            false,
        ),
    ];
    manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect("manifest writes");
    let conn = Connection::open(&db).expect("open manifest");
    assert_manifest_matches_world(&conn, &world);

    // The stored form carries the kind explicitly.
    assert_eq!(
        col(
            &conn,
            "SELECT position || '=' || kind || '=' || value FROM value_tables
             WHERE thread_id = 'T002' ORDER BY key, position"
        ),
        vec![
            "0=number=500",
            "2=number=1840.5",
            "0=text=discovery",
            "2=text=final delivery"
        ]
    );

    // One exact JSON per kind: value_at yields the canonical string,
    // value_changed pairs it with the change email's RFC 3339 date.
    let (text_at, _) = answer_row(&conn, "QT1");
    assert_eq!(text_at, serde_json::json!({ "value": "final delivery" }));
    let (number_at, _) = answer_row(&conn, "QT3");
    assert_eq!(number_at, serde_json::json!({ "value": "500" }));
    let (date_at, _) = answer_row(&conn, "QT5");
    assert_eq!(date_at, serde_json::json!({ "value": "2025-03-27" }));
    let (number_changes, _) = answer_row(&conn, "QT4");
    assert_eq!(
        number_changes,
        serde_json::json!({
            "list": [
                { "date": "2025-03-05T16:45:00+00:00", "value": "1840.5" }
            ]
        })
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn writing_into_a_used_database_fails() {
    let db = temp_db("used");
    let _ = std::fs::remove_file(&db);
    write_minimal(&db, &BTreeMap::new(), ManifestMeta::default());
    let error = manifest::write(
        &minimal(),
        &db,
        &BTreeMap::new(),
        &plain_bodies(&minimal()),
        ManifestMeta::default(),
    )
    .unwrap_err();
    assert!(matches!(error, ManifestError::TargetNotEmpty(_)));
    assert!(error.to_string().contains("already has tables"));
    let _ = std::fs::remove_file(&db);
}

#[test]
fn derivation_failures_name_the_query_and_step() {
    let db = temp_db("broken");
    let mut world = minimal();

    world.queries = vec![query(
        "QBAD",
        vec![alias_step("Nobody McUnknowable")],
        false,
    )];
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect_err("unresolvable alias must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QBAD")
            && text.contains("resolve_alias")
            && text.contains("Nobody McUnknowable"),
        "{text}"
    );

    world.queries = vec![query("QNOPE", vec![alias_step("S. Chen")], true)];
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect_err("resolving query declared expected_refusal must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QNOPE") && text.contains("expected a refusal"),
        "{text}"
    );

    world.queries = vec![query("QTRAP", vec![alias_step("Jean Perron")], false)];
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect_err("trap without expected_refusal must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QTRAP") && text.contains("trap entity"),
        "{text}"
    );

    world.queries = vec![query("QEMPTY", vec![], false)];
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &plain_bodies(&world),
        ManifestMeta::default(),
    )
    .expect_err("empty lookup must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QEMPTY") && text.contains("no steps"),
        "{text}"
    );

    let _ = std::fs::remove_file(&db);
}

#[test]
fn given_name_gold_refuses_oneoff_role_accounts() {
    let db = temp_db("role-account-gate");
    let _ = std::fs::remove_file(&db);
    let mut world = minimal();
    // P07 is the fixture's role account: machine-class sender of E016,
    // never addressed anywhere. A canonical name whose first token reads
    // as a given name (no honorific, no role-account suffix) plus that
    // bare token in E016's sign-off region is the leak shape the gate
    // exists to catch.
    for person in &mut world.cast.people {
        if person.id == "P07" {
            person.canonical.name = "Accounts Receivable".to_owned();
        }
    }
    let mut bodies = plain_bodies(&world);
    bodies.insert(
        "E016".to_owned(),
        "Hello,\n\nYour invoice is attached.\n\nThanks,\nAccounts".to_owned(),
    );
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &bodies,
        ManifestMeta::default(),
    )
    .expect_err("a role account's given-name row must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("P07") && text.contains("Accounts") && text.contains("role account"),
        "{text}"
    );

    // The same shape addressed by name (a TO-participant) stops being a
    // role account, so the same bare token in a greeting mints normally.
    let mut addressed = minimal();
    for person in &mut addressed.cast.people {
        if person.id == "P02" {
            person.canonical.name = "Accounts Receivable".to_owned();
        }
    }
    let e016 = addressed
        .emails
        .iter_mut()
        .find(|email| email.id == "E016")
        .expect("E016 exists");
    e016.to.clear();
    e016.to.push(Participant {
        person: Some("P02".to_owned()),
        organization: None,
        alias: "Accounts Receivable".to_owned(),
        address: "marc@halcyon.example".to_owned(),
    });
    let mut bodies = plain_bodies(&addressed);
    bodies.insert(
        "E016".to_owned(),
        "Hi Accounts,\n\nYour invoice is attached.\n\nBye now.".to_owned(),
    );
    manifest::write(
        &addressed,
        &db,
        &BTreeMap::new(),
        &bodies,
        ManifestMeta::default(),
    )
    .expect("an addressed human correspondent mints given-name rows");
    let conn = Connection::open(&db).expect("open manifest");
    let surfaces = col(
        &conn,
        "SELECT surface FROM email_mentions WHERE email_id = 'E016' AND entity_id = 'P02'",
    );
    assert_eq!(
        surfaces,
        vec!["greeting".to_owned(), "header".to_owned()],
        "given-name greeting row plus the header display row"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn subject_column_follows_pin_then_envelope_then_placeholder() {
    let db = temp_db("subjects");
    let _ = std::fs::remove_file(&db);
    let mut subjects = BTreeMap::new();
    subjects.insert("E001".to_owned(), "Kickoff follow-up".to_owned());
    subjects.insert(
        "E008".to_owned(),
        "An envelope subject that must not beat the pin".to_owned(),
    );
    write_minimal(&db, &subjects, ManifestMeta::default());
    let conn = Connection::open(&db).expect("open manifest");
    let subject = |id: &str| -> String {
        conn.query_row("SELECT subject FROM emails WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .expect("subject row")
    };
    assert_eq!(subject("E001"), "Kickoff follow-up");
    assert_eq!(subject("E008"), "RE: Meeting");
    assert_eq!(subject("E002"), "[unrendered:E002]");
    let _ = std::fs::remove_file(&db);
}

#[test]
fn rewriting_the_same_world_is_deterministic() {
    let first = temp_db("det-a");
    let second = temp_db("det-b");
    let _ = std::fs::remove_file(&first);
    let _ = std::fs::remove_file(&second);
    let mut subjects = BTreeMap::new();
    subjects.insert("E003".to_owned(), "Palette variants".to_owned());
    let mut world = minimal();
    world.queries.push(query(
        "QX",
        vec![
            LookupStep::EmailsOfMatter {
                matter: "M01".to_owned(),
            },
            LookupStep::Count,
        ],
        false,
    ));
    let bodies = plain_bodies(&world);
    manifest::write(&world, &first, &subjects, &bodies, full_meta()).expect("first write");
    manifest::write(&world, &second, &subjects, &bodies, full_meta()).expect("second write");

    let a = Connection::open(&first).expect("open first");
    let b = Connection::open(&second).expect("open second");
    for table in [
        "emails",
        "matters",
        "matter_emails",
        "matter_threads",
        "entities",
        "entity_aliases",
        "traps",
        "email_mentions",
        "value_tables",
        "fact_gold",
        "queries",
        "answers",
        "meta",
    ] {
        assert_eq!(dump(&a, table), dump(&b, table), "{table} rows differ");
    }
    assert_eq!(meta_value(&a, "world_hash"), meta_value(&b, "world_hash"));
    assert_eq!(
        scalar(&a, "PRAGMA user_version"),
        scalar(&b, "PRAGMA user_version")
    );
    let _ = std::fs::remove_file(&first);
    let _ = std::fs::remove_file(&second);
}

#[test]
fn email_mentions_mirror_generation_truth() {
    let db = temp_db("mentions");
    let _ = std::fs::remove_file(&db);
    let mut world = minimal();
    // Pin P01's nickname as E002's addressee form — a distinctive pin
    // whose row must fall out of the body scan (E002's crafted body
    // opens with that exact form).
    let sarah = world
        .cast
        .people
        .iter_mut()
        .find(|p| p.id == "P01")
        .expect("P01 in cast");
    let nickname = sarah
        .aliases
        .iter_mut()
        .find(|a| a.form == "Scar")
        .expect("nickname alias exists");
    nickname.emails = vec!["E002".to_owned()];
    let e002 = world
        .emails
        .iter_mut()
        .find(|e| e.id == "E002")
        .expect("E002 in world");
    e002.to[0].alias = "Scar".to_owned();

    let mut bodies = plain_bodies(&world);
    // E001: addressee greeted by given name, sender signs with her
    // pinned initials.
    bodies.insert(
        "E001".to_owned(),
        "Hi Marc,\n\nKickoff notes as promised.\n\nThanks,\nS. Chen".to_owned(),
    );
    // E002: addressee greeted by the pinned nickname, sender signs with
    // his full canonical name.
    bodies.insert(
        "E002".to_owned(),
        "Hi Scar,\n\nDeadline moved, noted.\n\nThanks,\nMarc Tremblay".to_owned(),
    );
    // E005: a quoted parent greeting never counts, and a to-participant
    // named in the sign-off region yields nothing (only the sender is a
    // sign-off candidate); the sender's given-name sign-off does count.
    bodies.insert(
        "E005".to_owned(),
        "> Hi Sarah,\n> quoted parent text\n\nAll set on my side.\n\nThanks,\nBob".to_owned(),
    );
    // E006: the addressee is greeted by given name. "Bob" also lands in
    // the sign-off region (short body), but names the addressee, not
    // the sender — only the sender is a sign-off candidate.
    bodies.insert(
        "E006".to_owned(),
        "Hi Bob,\n\nNotes on the staging window.\n\nTalk soon".to_owned(),
    );

    manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &bodies,
        ManifestMeta::default(),
    )
    .expect("manifest with crafted bodies writes");
    let conn = Connection::open(&db).expect("open manifest");
    let rows = col(
        &conn,
        "SELECT email_id || '/' || entity_id || '/' || surface
           FROM email_mentions ORDER BY rowid",
    );

    // Prose: every non-trap world mention lands once; E012's only
    // mention is the trap editor, which must drop entirely.
    assert!(rows.contains(&"E001/O05/prose".to_owned()));
    assert!(rows.contains(&"E011/O02/prose".to_owned()));
    assert!(
        !rows.iter().any(|row| row.contains("/P06/")),
        "trap ids appear nowhere: {rows:?}"
    );

    // Greeting/sign_off come from the body text: the pinned nickname in
    // E002's salutation, the given-name greeting in E001's, the
    // declared initials and canonical name in the sign-offs.
    assert!(rows.contains(&"E002/P01/greeting".to_owned()));
    assert!(rows.contains(&"E001/P02/greeting".to_owned()));
    assert!(rows.contains(&"E006/P04/greeting".to_owned()));
    assert!(rows.contains(&"E001/P01/sign_off".to_owned()));
    assert!(rows.contains(&"E002/P02/sign_off".to_owned()));
    assert!(rows.contains(&"E005/P04/sign_off".to_owned()));
    // The quoted "> Hi Sarah," mints nothing, and Sarah (E005's
    // addressee) named only as a non-sender in the sign-off region
    // stays out of sign_off; E006's unnamed sign-off yields nothing.
    assert!(
        !rows.contains(&"E005/P01/greeting".to_owned()),
        "quoted greeting lines never count: {rows:?}"
    );
    assert!(
        !rows.contains(&"E006/P04/sign_off".to_owned())
            && !rows.contains(&"E006/P01/sign_off".to_owned()),
        "only the sender is a sign-off candidate: {rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|row| row.ends_with("/greeting")).count(),
        3
    );
    assert_eq!(
        rows.iter().filter(|row| row.ends_with("/sign_off")).count(),
        3
    );

    // Machine-shaped mail (transactional, newsletter, notification,
    // calendar, automated) carries the plain, name-free bodies here and
    // so yields no greeting/sign_off rows.
    for id in [
        "E011", "E012", "E013", "E014", "E015", "E017", "E018", "E019",
    ] {
        assert!(
            !rows.iter().any(|row| {
                (row.starts_with(&format!("{id}/")))
                    && (row.ends_with("/greeting") || row.ends_with("/sign_off"))
            }),
            "{id} carries no personal greeting or sign-off: {rows:?}"
        );
    }
    // E003's plain body opens no personal greeting even though its
    // participants carry alias directives — pins alone mint nothing.
    assert!(
        !rows
            .iter()
            .any(|row| row.starts_with("E003/") && row.ends_with("/greeting")),
        "a body without a personal greeting yields no greeting row: {rows:?}"
    );

    // Headers: one row per display-named From:/To: participant; the
    // DSN's bare daemon From: carries none, its To: display does.
    assert!(rows.contains(&"E001/P01/header".to_owned()));
    assert!(rows.contains(&"E001/P02/header".to_owned()));
    assert!(rows.contains(&"E011/O02/header".to_owned()));
    assert!(rows.contains(&"E012/O03/header".to_owned()));
    assert!(rows.contains(&"E019/P01/header".to_owned()));
    assert!(rows.contains(&"E020/O06/header".to_owned()));
    assert!(
        !rows.contains(&"E019/O02/header".to_owned()),
        "the DSN wrapper's From: is the bare daemon address"
    );

    assert!(
        rows.iter().all(|row| row.ends_with("/prose")
            || row.ends_with("/greeting")
            || row.ends_with("/sign_off")
            || row.ends_with("/header")),
        "surfaces are exactly the four literals: {rows:?}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn frozen_mentions_carry_distinctive_pins_and_region_rows() {
    let db = temp_db("frozen-mentions");
    let _ = std::fs::remove_file(&db);
    let world = northlight();
    manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &frozen_bodies(),
        ManifestMeta::default(),
    )
    .expect("frozen manifest writes");
    let conn = Connection::open(&db).expect("open manifest");
    let rows = col(
        &conn,
        "SELECT email_id || '/' || entity_id || '/' || surface
           FROM email_mentions",
    );

    // The distinctive pins survive as a subset of the region scan:
    // E002's "Chouchou" nickname greeting, and the sign-offs pinned on
    // E002/E003/E016/E018.
    for pinned in [
        "E002/P01/greeting",
        "E002/P09/sign_off",
        "E003/P01/sign_off",
        "E016/P10/sign_off",
        "E018/P13/sign_off",
    ] {
        assert!(
            rows.iter().any(|row| row == pinned),
            "distinctive pin {pinned} missing from the scan: {rows:?}"
        );
    }

    // The design's motivating examples: ordinary display/first-name
    // greetings and sign-offs, not distinctive pins, now carry rows.
    assert!(rows.iter().any(|row| row == "E001/P09/greeting"));
    assert!(rows.iter().any(|row| row == "E001/P01/sign_off"));
    // Machine mail that names its addressee in the opening lines or its
    // sender in the footer carries rows because the text says so.
    assert!(rows.iter().any(|row| row == "E051/P01/greeting"));
    assert!(rows.iter().any(|row| row == "E051/O07/sign_off"));

    let count = |surface: &str| {
        rows.iter()
            .filter(|row| row.ends_with(&format!("/{surface}")))
            .count()
    };
    // Frozen-artifact numbers, pinned exactly like the prose count: a
    // derivation drift that adds or drops rows must fail loudly, not
    // pass inside a loose threshold.
    assert_eq!(
        count("greeting"),
        81,
        "greeting rows: {}",
        count("greeting")
    );
    assert_eq!(
        count("sign_off"),
        150,
        "sign_off rows: {}",
        count("sign_off")
    );
    assert_eq!(count("header"), 409, "header rows: {}", count("header"));
    assert_eq!(count("prose"), 108);
    assert_eq!(rows.len(), 748, "total mention rows: {}", rows.len());
    assert!(
        !rows.iter().any(|row| row.contains("/P14/")
            || row.contains("/P15/")
            || row.contains("/P16/")
            || row.contains("/P25/")),
        "trap entities never carry mention rows: {rows:?}"
    );
    let _ = std::fs::remove_file(&db);
}

#[test]
fn missing_body_text_fails_the_write_loudly() {
    let db = temp_db("missing-body");
    let _ = std::fs::remove_file(&db);
    let world = minimal();
    let mut bodies = plain_bodies(&world);
    bodies.remove("E007");
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &bodies,
        ManifestMeta::default(),
    )
    .expect_err("a world email without body text must fail the write");
    assert!(matches!(error, ManifestError::MissingBody(ref id) if id == "E007"));
    assert!(error.to_string().contains("no frozen body for email E007"));

    let mut blank = plain_bodies(&world);
    blank.insert("E007".to_owned(), "   ".to_owned());
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &blank,
        ManifestMeta::default(),
    )
    .expect_err("a blank body is missing text, not empty truth");
    assert!(matches!(error, ManifestError::MissingBody(_)));
    let _ = std::fs::remove_file(&db);
}

/// A bodies map keyed outside the world's emails means the wrong
/// directory was passed — refuse instead of silently ignoring the
/// extra entries.
#[test]
fn extra_body_key_fails_the_write_loudly() {
    let db = temp_db("extra-body");
    let _ = std::fs::remove_file(&db);
    let world = minimal();
    let mut bodies = plain_bodies(&world);
    bodies.insert("E999".to_owned(), "stray text".to_owned());
    let error = manifest::write(
        &world,
        &db,
        &BTreeMap::new(),
        &bodies,
        ManifestMeta::default(),
    )
    .expect_err("a body for an unknown email must fail the write");
    assert!(matches!(error, ManifestError::ExtraBody(ref id) if id == "E999"));
    let _ = std::fs::remove_file(&db);
}

/// The given-name form is derived only for names that read as given
/// names: honorifics and role-account names whose last token is a
/// generic unit never yield a bare first word — marketing text saying
/// "your Rewards balance" or "Domain expiration" must not mint gold.
#[test]
fn given_name_form_skips_honorifics_and_role_accounts() {
    use anymatter_eval::manifest::given_name_of;
    assert_eq!(given_name_of("Sarah Chen"), Some("Sarah"));
    assert_eq!(given_name_of("Marc Tremblay"), Some("Marc"));
    assert_eq!(given_name_of("Oncle Rémy"), None);
    assert_eq!(given_name_of("Rewards Desk"), None);
    assert_eq!(given_name_of("Domain Registry Services"), None);
    assert_eq!(given_name_of("The Fieldnotes Weekly team"), None);
    assert_eq!(given_name_of("Me Olivier Girard"), None);
    assert_eq!(given_name_of("IT"), None);
}

#[test]
fn answer_json_maps_terminal_values_to_scored_keys() {
    let mut fields = BTreeMap::new();
    fields.insert("name".to_owned(), "Sarah Chen".to_owned());
    fields.insert("organization".to_owned(), "Northlight Studio".to_owned());
    let mut shape = BTreeMap::new();
    shape.insert("name".to_owned(), "string".to_owned());
    assert_eq!(
        answer_json(&Value::Fields(fields.clone()), Some(&shape)).unwrap(),
        serde_json::json!({ "name": "Sarah Chen" })
    );
    assert_eq!(
        answer_json(&Value::Fields(fields), None).unwrap(),
        serde_json::json!({ "name": "Sarah Chen", "organization": "Northlight Studio" })
    );
    assert_eq!(
        answer_json(&Value::Count(3), None).unwrap(),
        serde_json::json!({ "count": 3 })
    );
    assert_eq!(
        answer_json(
            &Value::Typed(TypedValue::Date {
                date: chrono::NaiveDate::from_ymd_opt(2025, 3, 27).unwrap()
            }),
            None
        )
        .unwrap(),
        serde_json::json!({ "value": "2025-03-27" })
    );
    assert_eq!(
        answer_json(&Value::Typed(TypedValue::Number { number: 1840.0 }), None).unwrap(),
        serde_json::json!({ "value": "1840" }),
        "integral numbers drop the trailing .0"
    );
    assert_eq!(
        answer_json(
            &Value::Typed(TypedValue::Text {
                text: "final delivery".into()
            }),
            None
        )
        .unwrap(),
        serde_json::json!({ "value": "final delivery" })
    );
    assert_eq!(
        answer_json(&Value::Email("E001".into()), None).unwrap(),
        serde_json::json!({ "email": "E001" })
    );
    let mut missing = BTreeMap::new();
    missing.insert("role".to_owned(), "string".to_owned());
    let mut bare = BTreeMap::new();
    bare.insert("name".to_owned(), "Sarah Chen".to_owned());
    assert!(matches!(
        answer_json(&Value::Fields(bare), Some(&missing)).unwrap_err(),
        ManifestError::ShapeKey(_)
    ));
}

#[test]
fn queries_table_carries_no_authoring_annotations() {
    // The difficulty label is design-only: it must never reach the
    // manifest the scorer reads, so the column set is pinned here and
    // a new annotation column fails loudly instead of leaking into
    // grading. `drawer` is the one behavioral marker: it gates run
    // inclusion, so it must be present.
    let db = temp_db("query-columns");
    let _ = std::fs::remove_file(&db);
    let world = write_minimal(&db, &BTreeMap::new(), full_meta());
    let conn = Connection::open(&db).expect("open manifest");
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info('queries') ORDER BY cid")
        .expect("prepare");
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    assert_eq!(
        columns,
        vec![
            "id",
            "question",
            "lookup_rule",
            "tie_break",
            "expected_refusal",
            "answer_shape",
            "drawer"
        ],
        "the queries table carries exactly the scorer-facing columns"
    );
    let _ = &world;
}
