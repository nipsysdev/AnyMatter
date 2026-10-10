use super::ManifestError;
use crate::lookup::{self, EntityKind, LookupSource, Projection, Value};
use crate::schema::{Lookup, LookupStep, TieBreak, TieBreakRule, TypedValue};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashSet};

/// The JSON stored in `answers.answer`: the terminal lookup value keyed
/// for scoring. `Fields` keeps its own keys, filtered to the declared
/// answer shape when one exists; every other terminal shape uses its
/// conventional single key (`count`, `value`, `email`, ...).
pub fn answer_json(
    value: &Value,
    shape: Option<&BTreeMap<String, String>>,
) -> Result<serde_json::Value, ManifestError> {
    Ok(match value {
        Value::Fields(fields) => match shape {
            Some(shape) => {
                let mut out = serde_json::Map::new();
                for key in shape.keys() {
                    let field = fields
                        .get(key)
                        .ok_or_else(|| ManifestError::ShapeKey(key.clone()))?;
                    out.insert(key.clone(), serde_json::Value::String(field.clone()));
                }
                serde_json::Value::Object(out)
            }
            None => serde_json::Value::Object(
                fields
                    .iter()
                    .map(|(key, field)| (key.clone(), serde_json::Value::String(field.clone())))
                    .collect(),
            ),
        },
        Value::Count(count) => serde_json::json!({ "count": count }),
        Value::Typed(typed) => serde_json::json!({ "value": typed.canonical() }),
        Value::Email(id) => serde_json::json!({ "email": id }),
        Value::Thread(id) => serde_json::json!({ "thread": id }),
        Value::Entity(id) => serde_json::json!({ "entity": id }),
        Value::List(items) => {
            let mapped = items
                .iter()
                .map(|item| answer_json(item, None))
                .collect::<Result<Vec<_>, _>>()?;
            serde_json::json!({ "list": mapped })
        }
    })
}

struct QueryRow {
    id: String,
    lookup: Lookup,
    tie_break: TieBreak,
    expected_refusal: bool,
    answer_shape: Option<BTreeMap<String, String>>,
}

/// Execute every stored query's lookup chain against the manifest via
/// SQL and fill `answers` in query-id order. Queries are read back from
/// the table (parsing the serialized rules) so the derivation is
/// manifest-backed end to end; a botched projection fails loudly,
/// naming the query and the failing step.
pub(super) fn derive_answers(conn: &Connection) -> Result<usize, ManifestError> {
    let reader = Reader { conn };
    let mut insert =
        conn.prepare_cached("INSERT INTO answers (query_id, answer, refusal) VALUES (?1, ?2, ?3)")?;
    let mut count = 0;
    for query in read_queries(conn)? {
        let (answer, refusal) = resolve(&reader, &query)?;
        insert.execute(params![
            query.id,
            serde_json::to_string(&answer)?,
            refusal as i64
        ])?;
        count += 1;
    }
    Ok(count)
}

fn read_queries(conn: &Connection) -> Result<Vec<QueryRow>, ManifestError> {
    let mut stmt = conn.prepare(
        "SELECT id, lookup_rule, tie_break, expected_refusal, answer_shape
         FROM queries ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, Option<String>>(4)?,
        ))
    })?;
    let mut queries = Vec::new();
    for row in rows {
        let (id, lookup_rule, tie_break, expected_refusal, answer_shape) = row?;
        queries.push(QueryRow {
            id,
            lookup: serde_json::from_str(&lookup_rule)?,
            tie_break: match tie_break {
                Some(json) => serde_json::from_str(&json)?,
                None => TieBreak {
                    rule: TieBreakRule::None,
                    entity: None,
                },
            },
            expected_refusal: expected_refusal != 0,
            answer_shape: answer_shape
                .map(|json| serde_json::from_str(&json))
                .transpose()?,
        });
    }
    Ok(queries)
}

fn resolve(reader: &Reader, query: &QueryRow) -> Result<(serde_json::Value, bool), ManifestError> {
    match run_steps(reader, &query.lookup, &query.tie_break) {
        Ok(value) if !query.expected_refusal => {
            Ok((answer_json(&value, query.answer_shape.as_ref())?, false))
        }
        Ok(_) => Err(ManifestError::RefusalExpected {
            query_id: query.id.clone(),
        }),
        Err((_, lookup::LookupError::TrapResolved { entity })) if query.expected_refusal => {
            Ok((serde_json::json!({ "entity": entity }), true))
        }
        // A presupposition refusal: the lookup cannot name its referent
        // (alias matches nothing, referenced record does not exist).
        // Mirror of the world-side answer-key gate — the dead end is
        // the refusal answer, and the detail is annotation for the
        // scorer commit, never a graded key.
        Err((_, cause))
            if query.expected_refusal
                && matches!(
                    cause,
                    lookup::LookupError::UnresolvableAlias { .. }
                        | lookup::LookupError::UnknownRef { .. }
                ) =>
        {
            Ok((serde_json::json!({ "missing": true }), true))
        }
        Err((_, lookup::LookupError::TrapResolved { entity })) => {
            Err(ManifestError::TrapWithoutRefusal {
                query_id: query.id.clone(),
                entity,
            })
        }
        Err((step, cause)) => Err(ManifestError::Derivation {
            query_id: query.id.clone(),
            step,
            cause,
        }),
    }
}

fn run_steps(
    source: &Reader,
    lookup_steps: &Lookup,
    tie_break: &TieBreak,
) -> Result<Value, (String, lookup::LookupError)> {
    let mut current: Option<Value> = None;
    for step in &lookup_steps.steps {
        current = Some(
            lookup::apply_step(source, step, current, tie_break)
                .map_err(|cause| (step_op(step).to_owned(), cause))?,
        );
    }
    current.ok_or_else(|| {
        (
            "lookup".to_owned(),
            lookup::LookupError::StepMismatch {
                step: "lookup",
                got: "no steps",
            },
        )
    })
}

fn step_op(step: &LookupStep) -> &'static str {
    match step {
        LookupStep::ResolveAlias { .. } => "resolve_alias",
        LookupStep::Project { .. } => "project",
        LookupStep::SenderOf { .. } => "sender_of",
        LookupStep::EmailsOfMatter { .. } => "emails_of_matter",
        LookupStep::ThreadsOfMatter { .. } => "threads_of_matter",
        LookupStep::ValueAt { .. } => "value_at",
        LookupStep::Count => "count",
        LookupStep::FirstByDate => "first_by_date",
        LookupStep::PeopleOfMatter { .. } => "people_of_matter",
        LookupStep::EmailsOfPerson { .. } => "emails_of_person",
        LookupStep::LatestByDate => "latest_by_date",
        LookupStep::ValueChanged { .. } => "value_changed",
        LookupStep::BeforeDate { .. } => "before_date",
        LookupStep::AfterDate { .. } => "after_date",
        LookupStep::QuietSince { .. } => "quiet_since",
        LookupStep::MentionsIn { .. } => "mentions_in",
        LookupStep::SenderOfCurrent => "sender_of_current",
    }
}

/// The manifest side of `LookupSource`: the same step semantics as the
/// world-backed `Views`, answered from SQL over the frozen tables.
struct Reader<'a> {
    conn: &'a Connection,
}

impl Reader<'_> {
    fn matter(&self, matter_id: &str) -> Result<(), lookup::LookupError> {
        if exists(
            self.conn,
            "SELECT 1 FROM matters WHERE id = ?1",
            params![matter_id],
        ) {
            Ok(())
        } else {
            Err(lookup::LookupError::UnknownRef {
                what: "matter",
                id: matter_id.to_owned(),
            })
        }
    }
}

impl LookupSource for Reader<'_> {
    fn alias_candidates(&self, form: &str) -> Vec<String> {
        query_strings(
            self.conn,
            "SELECT entity_id FROM entity_aliases WHERE alias = ?1
             GROUP BY entity_id ORDER BY MIN(rowid)",
            params![form],
        )
    }

    fn entity_kind(&self, id: &str) -> Option<EntityKind> {
        let kind = query_strings(
            self.conn,
            "SELECT type FROM entities WHERE canonical_id = ?1",
            params![id],
        )
        .into_iter()
        .next()?;
        match kind.as_str() {
            "person" => Some(EntityKind::Person),
            "organization" => Some(EntityKind::Organization),
            _ => None,
        }
    }

    fn person_trap(&self, id: &str) -> bool {
        exists(
            self.conn,
            "SELECT 1 FROM traps WHERE entity_id = ?1",
            params![id],
        )
    }

    fn email_sender(&self, email_id: &str) -> Result<Option<String>, lookup::LookupError> {
        let from_addr: String = self
            .conn
            .query_row(
                "SELECT from_addr FROM emails WHERE id = ?1",
                params![email_id],
                |row| row.get(0),
            )
            .map_err(|_| lookup::LookupError::UnknownRef {
                what: "email",
                id: email_id.to_owned(),
            })?;
        // write() pins each from_addr to exactly the world's sender, so
        // anything but a single owner is a broken artifact.
        let owners = self.alias_candidates(&from_addr);
        match owners.as_slice() {
            [entity] => Ok(Some(entity.clone())),
            _ => Err(lookup::LookupError::UnknownRef {
                what: "participant",
                id: email_id.to_owned(),
            }),
        }
    }

    fn matter_emails(&self, matter_id: &str) -> Result<Vec<String>, lookup::LookupError> {
        self.matter(matter_id)?;
        Ok(query_strings(
            self.conn,
            "SELECT e.id FROM matter_emails me JOIN emails e ON e.id = me.email_id
             WHERE me.matter_id = ?1 GROUP BY e.id ORDER BY MIN(e.rowid)",
            params![matter_id],
        ))
    }

    fn matter_threads(&self, matter_id: &str) -> Result<Vec<String>, lookup::LookupError> {
        self.matter(matter_id)?;
        Ok(query_strings(
            self.conn,
            "SELECT mt.thread_id FROM matter_threads mt WHERE mt.matter_id = ?1
             GROUP BY mt.thread_id ORDER BY MIN(mt.rowid)",
            params![matter_id],
        ))
    }

    fn value_entries(&self, thread: &str, key: &str) -> Option<Vec<(usize, TypedValue)>> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT position, kind, value FROM value_tables
                 WHERE thread_id = ?1 AND key = ?2 ORDER BY position",
            )
            .ok()?;
        let rows = stmt
            .query_map(params![thread, key], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .ok()?;
        let mut entries: Vec<(usize, TypedValue)> = Vec::new();
        for (position, kind, value) in rows.flatten() {
            let typed = TypedValue::parse(&kind, &value)?;
            entries.push((position as usize, typed));
        }
        (!entries.is_empty()).then_some(entries)
    }

    fn matter_persons(&self, matter_id: &str) -> Result<Vec<String>, lookup::LookupError> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut persons = Vec::new();
        for email_id in self.matter_emails(matter_id)? {
            let (from_addr, to_addrs): (String, String) = self
                .conn
                .query_row(
                    "SELECT from_addr, to_addrs FROM emails WHERE id = ?1",
                    params![email_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|_| lookup::LookupError::UnknownRef {
                    what: "email",
                    id: email_id.clone(),
                })?;
            // Addresses are pinned to one owner at write time, so the
            // person filter sees exactly the email's human participants.
            for address in std::iter::once(from_addr.as_str()).chain(to_addrs.split(',')) {
                for entity in self.alias_candidates(address) {
                    if self.entity_kind(&entity) == Some(EntityKind::Person)
                        && seen.insert(entity.clone())
                    {
                        persons.push(entity);
                    }
                }
            }
        }
        Ok(persons)
    }

    fn person_emails(&self, person_id: &str) -> Result<Vec<String>, lookup::LookupError> {
        if self.entity_kind(person_id) != Some(EntityKind::Person) {
            return Err(lookup::LookupError::UnknownRef {
                what: "person",
                id: person_id.to_owned(),
            });
        }
        // The entity's surfaces include its addresses; names never
        // appear in from_addr/to_addrs, so matching against all of them
        // is safe.
        let surfaces: HashSet<String> = query_strings(
            self.conn,
            "SELECT alias FROM entity_aliases WHERE entity_id = ?1",
            [person_id],
        )
        .into_iter()
        .collect();
        let Ok(mut stmt) = self
            .conn
            .prepare("SELECT id, from_addr, to_addrs, date_utc, rowid FROM emails ORDER BY rowid")
        else {
            return Ok(Vec::new());
        };
        let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        }) else {
            return Ok(Vec::new());
        };
        let mut matched: Vec<(String, i64, String)> = Vec::new();
        for (id, from_addr, to_addrs, date_utc, rowid) in rows.flatten() {
            let participates = surfaces.contains(&from_addr)
                || to_addrs
                    .split(',')
                    .any(|address| surfaces.contains(address));
            if participates {
                matched.push((date_utc, rowid, id));
            }
        }
        matched.sort();
        Ok(matched.into_iter().map(|(_, _, id)| id).collect())
    }

    fn participating_persons(&self) -> Vec<String> {
        // entities rows are inserted in cast order, so rowid order is
        // the world's cast order.
        query_strings(
            self.conn,
            "SELECT canonical_id FROM entities WHERE type = 'person' ORDER BY rowid",
            [],
        )
        .into_iter()
        .filter(|id| {
            self.person_emails(id)
                .map(|emails| !emails.is_empty())
                .unwrap_or(false)
        })
        .collect()
    }

    fn thread_emails(&self, thread_id: &str) -> Vec<String> {
        // Thread order is date-ascending and dates are world-unique, so
        // this reproduces the world thread's email list exactly.
        query_strings(
            self.conn,
            "SELECT id FROM emails WHERE thread_id = ?1 ORDER BY date_utc, rowid",
            params![thread_id],
        )
    }

    fn email_mentions(&self, email_id: &str) -> Result<Vec<String>, lookup::LookupError> {
        if !exists(
            self.conn,
            "SELECT 1 FROM emails WHERE id = ?1",
            params![email_id],
        ) {
            return Err(lookup::LookupError::UnknownRef {
                what: "email",
                id: email_id.to_owned(),
            });
        }
        // The 'prose' surface is the manifest image of the world's
        // `mentions` (trap ids dropped at write time), inserted in world
        // order.
        Ok(query_strings(
            self.conn,
            "SELECT entity_id FROM email_mentions WHERE email_id = ?1 AND surface = 'prose'
             GROUP BY entity_id ORDER BY MIN(rowid)",
            params![email_id],
        ))
    }

    fn email_date(
        &self,
        email_id: &str,
    ) -> Result<chrono::DateTime<chrono::Utc>, lookup::LookupError> {
        let raw: String = self
            .conn
            .query_row(
                "SELECT date_utc FROM emails WHERE id = ?1",
                params![email_id],
                |row| row.get(0),
            )
            .map_err(|_| lookup::LookupError::UnknownRef {
                what: "email",
                id: email_id.to_owned(),
            })?;
        chrono::DateTime::parse_from_rfc3339(&raw)
            .map(|datetime| datetime.with_timezone(&chrono::Utc))
            .map_err(|_| lookup::LookupError::UnknownRef {
                what: "date_utc",
                id: raw,
            })
    }

    fn projection(&self, id: &str) -> Option<Projection> {
        let (name, role, organization) = self
            .conn
            .query_row(
                "SELECT name, role, organization_id FROM entities WHERE canonical_id = ?1",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()
            .ok()
            .flatten()?;
        Some(Projection {
            name,
            role,
            organization,
        })
    }

    fn organization_name(&self, org_id: &str) -> Option<String> {
        self.conn
            .query_row(
                "SELECT name FROM entities WHERE canonical_id = ?1 AND type = 'organization'",
                params![org_id],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }
}

/// SQL failures degrade to "not found": derivation then fails loudly on
/// the semantic level instead of panicking on a corrupted artifact.
fn query_strings<P: rusqlite::Params>(conn: &Connection, sql: &str, params: P) -> Vec<String> {
    let Ok(mut stmt) = conn.prepare_cached(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(params, |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn exists<P: rusqlite::Params>(conn: &Connection, sql: &str, params: P) -> bool {
    conn.query_row(sql, params, |_| Ok(())).is_ok()
}
