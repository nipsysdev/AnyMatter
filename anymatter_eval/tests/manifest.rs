use anymatter_eval::lookup::{self, LookupError, Value, Views};
use anymatter_eval::manifest::{self, answer_json, ManifestError, ManifestMeta};
use anymatter_eval::parse_world;
use anymatter_eval::schema::{
    Lookup, LookupStep, ProjectField, Query, TieBreak, TieBreakRule, World,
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
    }
}

fn write_minimal(path: &Path, subjects: &BTreeMap<String, String>, meta: ManifestMeta) -> World {
    let world = minimal();
    manifest::write(&world, path, subjects, meta).expect("minimal manifest writes");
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
            "SELECT position || '=' || value FROM value_tables
             WHERE thread_id = 'T001' AND key = 'deadline' ORDER BY position"
        ),
        vec!["0=2025-03-20", "1=2025-03-27"]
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
        ("schema_version", "1"),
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

    assert_eq!(scalar(&conn, "PRAGMA user_version"), 1);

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
    let report = manifest::write(&world, &db, &BTreeMap::new(), ManifestMeta::default())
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
    manifest::write(&world, &db, &BTreeMap::new(), ManifestMeta::default())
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

#[test]
fn writing_into_a_used_database_fails() {
    let db = temp_db("used");
    let _ = std::fs::remove_file(&db);
    write_minimal(&db, &BTreeMap::new(), ManifestMeta::default());
    let error =
        manifest::write(&minimal(), &db, &BTreeMap::new(), ManifestMeta::default()).unwrap_err();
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
    let error = manifest::write(&world, &db, &BTreeMap::new(), ManifestMeta::default())
        .expect_err("unresolvable alias must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QBAD")
            && text.contains("resolve_alias")
            && text.contains("Nobody McUnknowable"),
        "{text}"
    );

    world.queries = vec![query("QNOPE", vec![alias_step("S. Chen")], true)];
    let error = manifest::write(&world, &db, &BTreeMap::new(), ManifestMeta::default())
        .expect_err("resolving query declared expected_refusal must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QNOPE") && text.contains("expected a refusal"),
        "{text}"
    );

    world.queries = vec![query("QTRAP", vec![alias_step("Jean Perron")], false)];
    let error = manifest::write(&world, &db, &BTreeMap::new(), ManifestMeta::default())
        .expect_err("trap without expected_refusal must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QTRAP") && text.contains("trap entity"),
        "{text}"
    );

    world.queries = vec![query("QEMPTY", vec![], false)];
    let error = manifest::write(&world, &db, &BTreeMap::new(), ManifestMeta::default())
        .expect_err("empty lookup must fail the write");
    let text = error.to_string();
    assert!(
        text.contains("QEMPTY") && text.contains("no steps"),
        "{text}"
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
    manifest::write(&world, &first, &subjects, full_meta()).expect("first write");
    manifest::write(&world, &second, &subjects, full_meta()).expect("second write");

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
        "value_tables",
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
        answer_json(&Value::Str("2025-03-27".into()), None).unwrap(),
        serde_json::json!({ "value": "2025-03-27" })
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
