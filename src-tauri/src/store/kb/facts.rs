//! Write-verified facts: the seam the extraction and authored-
//! correction layers call to land a fact whose evidence has been
//! re-checked against the store. No model runs here.
//!
//! EVIDENCE LAW: the span is mandatory and re-verified at write —
//! its verbatim quote must appear in the source message's
//! `body_text` after whitespace normalization (runs collapse to one
//! space), else the write refuses with a fixed error string. The
//! quote and the address never appear in errors or logs (the PII
//! law); errors carry fixed text only.
//!
//! SUBJECT LAW: exactly one of `subject_entity_id` or
//! `subject_address` — an address resolves through the alias book to
//! its entity (smallest entity id when several hold it), and an
//! address outside the book is an error, never a minted entity (the
//! deterministic-seed law). The resolved entity id is stamped on the
//! facts row; `subject` stores the lowercased address, or the
//! decimal entity id for entity-keyed subjects.
//!
//! TEMPORAL LAW: `verbatim_date` None lands `unscoped` with NULL
//! validity windows — never coerced to the message or ingestion
//! time. A present verbatim date resolves deterministically through
//! a closed set of forms (below) to `rule_resolved`; the write
//! refuses rather than guess on anything else. NOT handled, by
//! design: bare months without a year except through the until-forms
//! (which anchor to the message date's year), date ranges, yearless
//! day-month forms ("14 March"), abbreviated month names, and
//! non-ASCII apostrophes in "jusqu'en" — richer resolution is the extraction
//! and correction layers' scope, never the model's.
//!
//! POLARITY LAW: polarity is stored exactly as given; detecting
//! negation in source text is the caller's duty.
//!
//! PRECEDENCE: the row lands through the shared facts machinery —
//! the per-message model supersede scope (same SQL as the message
//! extraction write) retires displaced model rows, user rows are
//! never touched, and the effective view resolves user words above
//! model rows exactly as everywhere else. Model-sourced verified
//! facts land `auto_accepted` (the evidence check is the acceptance
//! bar); user-sourced land `user_confirmed`.

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::store::facts::layer1::TYPED_KINDS;
use crate::store::facts::{
    evidence_json, fact_by_id, EvidenceSpan, FactOutcome, FactSource, SUPERSEDE_MESSAGE_SCOPED_SQL,
};

const MS_PER_DAY: i64 = 86_400_000;
const ERROR_SUBJECT_COUNT: &str = "exactly one fact subject is required";
const ERROR_SUBJECT_ENTITY: &str = "subject entity is not in the book";
const ERROR_SUBJECT_ADDRESS: &str = "subject address is not in the book";
const ERROR_EVIDENCE: &str = "evidence quote not found in source message";
const ERROR_DATE: &str = "verbatim date not resolvable";
const ERROR_READBACK: &str = "fact row missing after insert";

/// The typed-value supersede scope: a new typed fact (deadline,
/// amount, promise, or status) for the same (entity, kind, predicate)
/// retires every earlier live model row landed from any message —
/// the row excluded is the just-inserted one, so within a message the
/// last candidate wins. History stays as 'superseded' rows with the
/// boundary moved to the new fact's valid_from.
const SUPERSEDE_TYPED_ENTITY_SCOPED_SQL: &str = "UPDATE facts
    SET status = 'superseded', valid_to_unix_ms = ?4
  WHERE entity_id = ?1 AND kind = ?2 AND predicate = ?3
    AND source = 'model'
    AND status IN ('candidate','auto_accepted')
    AND id != ?5";

/// Fact polarity as stored; the caller decides negation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Polarity {
    Positive,
    Negated,
}

impl Polarity {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Positive => "positive",
            Self::Negated => "negated",
        }
    }
}

/// One verified fact bound for the store. `evidence.message_id` is
/// both the provenance stamp and the message whose body the quote is
/// re-verified against; `message_date_unix_ms` anchors year-less
/// until-forms only. `value_date` (ISO `YYYY-MM-DD`) and
/// `value_number` (canonical decimal text) are typed by the caller
/// and stored verbatim; a typed kind (deadline, amount, promise,
/// status) turns supersession entity-scoped for the same key.
pub(crate) struct VerifiedFactIn<'a> {
    pub(crate) subject_entity_id: Option<i64>,
    pub(crate) subject_address: Option<&'a str>,
    pub(crate) kind: &'a str,
    pub(crate) predicate: &'a str,
    pub(crate) value: &'a str,
    pub(crate) value_date: Option<&'a str>,
    pub(crate) value_number: Option<&'a str>,
    pub(crate) polarity: Polarity,
    pub(crate) verbatim_date: Option<&'a str>,
    pub(crate) evidence: EvidenceSpan,
    pub(crate) source: FactSource,
    pub(crate) model_id: Option<&'a str>,
}

fn refused(msg: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(msg.to_string())
}

/// Resolve and land one verified fact in the caller's transaction,
/// returning the stored row.
pub(crate) fn record_verified_fact_tx(
    tx: &Transaction<'_>,
    input: &VerifiedFactIn<'_>,
    message_date_unix_ms: i64,
    now_ms: u64,
) -> rusqlite::Result<FactOutcome> {
    let (entity_id, subject) = resolve_subject(tx, input)?;
    verify_evidence(tx, &input.evidence)?;
    let conversation_id: Option<i64> = tx.query_row(
        "SELECT conversation_id FROM messages
              WHERE message_id = ?1 ORDER BY mail_rowid LIMIT 1",
        params![input.evidence.message_id],
        |r| r.get::<_, Option<i64>>(0),
    )?;
    let (valid_from, valid_to, temporal_status) = match input.verbatim_date {
        None => (None, None, "unscoped"),
        Some(verbatim) => {
            let window = resolve_verbatim_window(verbatim, message_date_unix_ms)
                .ok_or_else(|| refused(ERROR_DATE))?;
            (window.valid_from_ms, window.valid_to_ms, "rule_resolved")
        }
    };
    let status = match input.source {
        FactSource::User => "user_confirmed",
        FactSource::Model => "auto_accepted",
    };
    if input.source == FactSource::Model {
        tx.execute(
            SUPERSEDE_MESSAGE_SCOPED_SQL,
            params![
                input.kind,
                subject,
                input.predicate,
                input.evidence.message_id,
                input.evidence.message_id
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO facts
            (kind, subject, predicate, value, status, source, model_id,
             extraction_version, message_id, evidence, created_at_unix_ms,
             entity_id, polarity, valid_from_unix_ms, valid_to_unix_ms, temporal_status,
             value_date, value_number, conversation_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10,
                 ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            input.kind,
            subject,
            input.predicate,
            input.value,
            status,
            input.source.as_str(),
            input.model_id,
            input.evidence.message_id,
            evidence_json(std::slice::from_ref(&input.evidence))?,
            now_ms as i64,
            entity_id,
            input.polarity.as_str(),
            valid_from,
            valid_to,
            temporal_status,
            input.value_date,
            input.value_number,
            conversation_id
        ],
    )?;
    let row_id = tx.last_insert_rowid();
    if input.source == FactSource::Model && TYPED_KINDS.contains(&input.kind) {
        tx.execute(
            SUPERSEDE_TYPED_ENTITY_SCOPED_SQL,
            params![entity_id, input.kind, input.predicate, valid_from, row_id],
        )?;
    }
    fact_by_id(tx, row_id)?.ok_or_else(|| refused(ERROR_READBACK))
}

/// Land one verified fact in its own committed transaction.
pub(crate) fn record_verified_fact(
    conn: &Connection,
    input: &VerifiedFactIn<'_>,
    message_date_unix_ms: i64,
    now_ms: u64,
) -> rusqlite::Result<FactOutcome> {
    let tx = conn.unchecked_transaction()?;
    let outcome = record_verified_fact_tx(&tx, input, message_date_unix_ms, now_ms)?;
    tx.commit()?;
    Ok(outcome)
}

/// Exactly one subject, resolved to (entity id, facts.subject text).
fn resolve_subject(
    tx: &Transaction<'_>,
    input: &VerifiedFactIn<'_>,
) -> rusqlite::Result<(i64, String)> {
    match (input.subject_entity_id, input.subject_address) {
        (Some(_), Some(_)) | (None, None) => Err(refused(ERROR_SUBJECT_COUNT)),
        (Some(entity_id), None) => {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM entities WHERE entity_id = ?1)",
                params![entity_id],
                |r| r.get(0),
            )?;
            if exists {
                Ok((entity_id, entity_id.to_string()))
            } else {
                Err(refused(ERROR_SUBJECT_ENTITY))
            }
        }
        (None, Some(address)) => {
            let canonical = address.to_ascii_lowercase();
            let entity_id: Option<i64> = tx
                .query_row(
                    "SELECT entity_id FROM entity_aliases
                      WHERE kind = 'address' AND value = ?1
                      ORDER BY entity_id LIMIT 1",
                    params![canonical],
                    |r| r.get(0),
                )
                .optional()?;
            entity_id
                .map(|entity_id| (entity_id, canonical))
                .ok_or_else(|| refused(ERROR_SUBJECT_ADDRESS))
        }
    }
}

/// The evidence law at write time: the quote must appear in the
/// source message's body_text, whitespace-normalized on both sides.
fn verify_evidence(tx: &Transaction<'_>, evidence: &EvidenceSpan) -> rusqlite::Result<()> {
    let body: Option<Option<String>> = tx
        .query_row(
            "SELECT body_text FROM messages
              WHERE message_id = ?1 ORDER BY mail_rowid LIMIT 1",
            params![evidence.message_id],
            |r| r.get(0),
        )
        .optional()?;
    let verified = body
        .flatten()
        .is_some_and(|text| quote_in_body(&text, &evidence.span));
    if verified {
        Ok(())
    } else {
        Err(refused(ERROR_EVIDENCE))
    }
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn quote_in_body(body: &str, quote: &str) -> bool {
    let needle = normalize_ws(quote);
    !needle.is_empty() && normalize_ws(body).contains(&needle)
}

const MONTHS_EN: &[&str] = &[
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];
const MONTHS_FR: &[&str] = &[
    "janvier",
    "fevrier",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "aout",
    "septembre",
    "octobre",
    "novembre",
    "decembre",
];

fn month_index(name: &str) -> Option<u32> {
    let folded = fold_accented(name);
    MONTHS_EN
        .iter()
        .position(|m| *m == folded)
        .or_else(|| MONTHS_FR.iter().position(|m| *m == folded))
        .map(|index| index as u32 + 1)
}

/// French month names carry accented letters; match on their
/// unaccented lowercase form so the tables stay ASCII.
fn fold_accented(name: &str) -> String {
    name.chars()
        .flat_map(|c| match c {
            'é' | 'è' | 'ê' | 'ë' => vec!['e'],
            'û' | 'ù' => vec!['u'],
            'à' | 'â' => vec!['a'],
            'î' | 'ï' => vec!['i'],
            'ô' => vec!['o'],
            'ç' => vec!['c'],
            other => vec![other],
        })
        .collect::<String>()
        .to_ascii_lowercase()
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days from 1970-01-01 to the given civil date (proleptic
/// Gregorian) — Howard Hinnant's algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month as i64 + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date of a days-from-epoch count — the inverse of
/// [`days_from_civil`].
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let doy = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * doy + 2) / 153;
    let day = (doy - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

struct ParsedDate {
    year: i64,
    month: u32,
    day: u32,
    month_precision: bool,
}

fn parse_year(token: &str) -> Option<i64> {
    if token.len() == 4 && token.chars().all(|c| c.is_ascii_digit()) {
        token.parse().ok()
    } else {
        None
    }
}

fn day_number(token: &str) -> Option<u32> {
    if (1..=2).contains(&token.len()) && token.chars().all(|c| c.is_ascii_digit()) {
        token.parse().ok().filter(|day| (1..=31).contains(day))
    } else {
        None
    }
}

/// Year-bearing day-month tokens: `D Month YYYY` day-first (English
/// or French month) or `Month D, YYYY` US style (comma required).
/// The year is part of the form — no anchoring; the day must exist
/// in its month.
fn parse_year_bearing_tokens(tokens: &[&str]) -> Option<ParsedDate> {
    let year = parse_year(tokens[2])?;
    let month_first = tokens[1]
        .strip_suffix(',')
        .and_then(|day_token| month_index(tokens[0]).zip(day_number(day_token)));
    let (month, day) = match month_first {
        Some(pair) => pair,
        None => (month_index(tokens[1])?, day_number(tokens[0])?),
    };
    if day > days_in_month(year, month) {
        return None;
    }
    Some(ParsedDate {
        year,
        month,
        day,
        month_precision: false,
    })
}

/// The closed set of date forms, on already-lowercased trimmed text:
/// strict zero-padded `YYYY-MM-DD` / `YYYY-MM`, `<month> <year>`
/// with full English or French month names, year-bearing `D Month
/// YYYY` / `D mois YYYY` day-first and `Month D, YYYY` (comma
/// required), or — for until-forms only — a bare month name anchored
/// to `anchor_year`.
fn parse_date_form(text: &str, anchor_year: i64, allow_bare_month: bool) -> Option<ParsedDate> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() == 2 {
        let month = month_index(tokens[0])?;
        let year = parse_year(tokens[1])?;
        return Some(ParsedDate {
            year,
            month,
            day: 1,
            month_precision: true,
        });
    }
    if allow_bare_month && tokens.len() == 1 && !tokens[0].contains('-') {
        let month = month_index(tokens[0])?;
        return Some(ParsedDate {
            year: anchor_year,
            month,
            day: 1,
            month_precision: true,
        });
    }
    if tokens.len() == 3 {
        if let Some(parsed) = parse_year_bearing_tokens(&tokens) {
            return Some(parsed);
        }
    }
    let parts: Vec<&str> = text.split('-').collect();
    if (parts.len() == 2 || parts.len() == 3)
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        let year = parse_year(parts[0])?;
        let month: u32 = parts[1].parse().ok()?;
        if parts[1].len() != 2 || !(1..=12).contains(&month) {
            return None;
        }
        if parts.len() == 3 {
            let day: u32 = parts[2].parse().ok()?;
            if parts[2].len() != 2 || day < 1 || day > days_in_month(year, month) {
                return None;
            }
            return Some(ParsedDate {
                year,
                month,
                day,
                month_precision: false,
            });
        }
        return Some(ParsedDate {
            year,
            month,
            day: 1,
            month_precision: true,
        });
    }
    None
}

/// The typed-facts pass's date-typing seam: day-precision ISO
/// `YYYY-MM-DD` from a year-bearing form (`D Month YYYY`, `Month D,
/// YYYY`, strict `YYYY-MM-DD`). Yearless forms — month+year, weekday
/// names — refuse, so precision-over-recall holds at the caller.
pub(crate) fn typed_value_date(text: &str) -> Option<String> {
    let parsed = parse_date_form(&text.trim().to_lowercase(), 0, false)?;
    if parsed.month_precision {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02}",
        parsed.year, parsed.month, parsed.day
    ))
}

/// The resolved validity window of one verbatim date.
pub(crate) struct VerbatimWindow {
    pub(crate) valid_from_ms: Option<i64>,
    pub(crate) valid_to_ms: Option<i64>,
}

/// Resolve a verbatim date string against the message-date anchor
/// (its year fills bare until-forms). `until`/`jusqu'en` prefixes
/// land the window's end; every other form lands its start.
pub(crate) fn resolve_verbatim_window(
    verbatim: &str,
    anchor_unix_ms: i64,
) -> Option<VerbatimWindow> {
    let trimmed = verbatim.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    let (end_bounded, form) = if let Some(rest) = lower.strip_prefix("until ") {
        (true, rest)
    } else if let Some(rest) = lower.strip_prefix("jusqu'en ") {
        (true, rest)
    } else {
        (false, lower.as_str())
    };
    let anchor_year = civil_from_days(anchor_unix_ms.div_euclid(MS_PER_DAY)).0;
    let parsed = parse_date_form(form, anchor_year, end_bounded)?;
    let start_ms = if parsed.month_precision {
        days_from_civil(parsed.year, parsed.month, 1) * MS_PER_DAY
    } else {
        days_from_civil(parsed.year, parsed.month, parsed.day) * MS_PER_DAY
    };
    let end_ms = if parsed.month_precision {
        let (next_year, next_month) = if parsed.month == 12 {
            (parsed.year + 1, 1)
        } else {
            (parsed.year, parsed.month + 1)
        };
        days_from_civil(next_year, next_month, 1) * MS_PER_DAY - 1
    } else {
        start_ms + MS_PER_DAY - 1
    };
    Some(if end_bounded {
        VerbatimWindow {
            valid_from_ms: None,
            valid_to_ms: Some(end_ms),
        }
    } else {
        VerbatimWindow {
            valid_from_ms: Some(start_ms),
            valid_to_ms: None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::facts::effective_facts_by_kind;
    use crate::store::kb::testkit::{count, entity_id_by_address, kbh, msg, rebuild, Msg};

    const BODY: &str = "Hello,\n\nI will be the project lead   from April.\nBest,\nAlice";

    /// A crafted person book over one message whose body carries the
    /// evidence sentences; returns the alice entity id.
    fn book_with_body(tag: &str) -> (crate::store::kb::testkit::Kb, i64, i64) {
        let k = kbh(tag);
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@halcyon.com"),
                        date: 100,
                        ..Default::default()
                    },
                );
                conn.execute(
                    "UPDATE messages SET body_text = ?1, body_state = 'ready' WHERE mail_rowid = 10",
                    params![BODY],
                )
                .unwrap();
            })
            .unwrap();
        rebuild(&k);
        let (alice, message_id) = k
            .store
            .with_conn(|conn| {
                Ok::<_, rusqlite::Error>((entity_id_by_address(conn, "alice@halcyon.com"), 1001))
            })
            .unwrap()
            .unwrap();
        (k, alice, message_id)
    }

    fn verified<'a>(span: &'a str, source: FactSource) -> VerifiedFactIn<'a> {
        VerifiedFactIn {
            subject_entity_id: None,
            subject_address: Some("alice@halcyon.com"),
            kind: "role",
            predicate: "project_role",
            value: "project-lead",
            value_date: None,
            value_number: None,
            polarity: Polarity::Positive,
            verbatim_date: None,
            evidence: EvidenceSpan {
                message_id: 1001,
                span: span.to_string(),
            },
            source,
            model_id: matches!(source, FactSource::Model).then_some("builtin/kb-verified"),
        }
    }

    /// The pass case: the quote appears verbatim (modulo whitespace),
    /// the entity resolves through the alias book, and every KB
    /// column lands on the row.
    #[test]
    fn verified_fact_lands_with_entity_stamp_and_evidence() {
        let (k, alice, _) = book_with_body("vfact-pass");
        let outcome = k
            .store
            .with_conn(|conn| {
                record_verified_fact(
                    conn,
                    &verified("project lead   from April", FactSource::Model),
                    5_000,
                    6_000,
                )
            })
            .unwrap()
            .unwrap();
        assert_eq!(outcome.entity_id, Some(alice));
        assert_eq!(outcome.subject, "alice@halcyon.com");
        assert_eq!(outcome.status.as_str(), "auto_accepted");
        assert_eq!(outcome.source, FactSource::Model);
        assert_eq!(outcome.model_id.as_deref(), Some("builtin/kb-verified"));
        assert_eq!(outcome.message_id, Some(1001));
        assert_eq!(
            outcome.evidence,
            vec![EvidenceSpan {
                message_id: 1001,
                span: "project lead   from April".to_string()
            }]
        );
        assert_eq!(outcome.polarity, "positive");
        assert_eq!(outcome.temporal_status, "unscoped");
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Negated polarity persists exactly as given and reads back from
    /// the stored row and the effective view — negation detection is
    /// the caller's duty, never a write-time transformation.
    #[test]
    fn negated_polarity_persists_and_reads_back() {
        let (k, alice, _) = book_with_body("vfact-negated");
        k.store
            .with_conn(|conn| {
                let mut negated = verified("project lead   from April", FactSource::Model);
                negated.polarity = Polarity::Negated;
                negated.value = "project-lead";
                let outcome = record_verified_fact(conn, &negated, 5_000, 6_000).unwrap();
                assert_eq!(outcome.polarity, "negated");
                assert_eq!(outcome.value, "project-lead");
                assert_eq!(outcome.entity_id, Some(alice));

                let read_back = fact_by_id(conn, outcome.id).unwrap().unwrap();
                assert_eq!(read_back.polarity, "negated");
                let effective = effective_facts_by_kind(conn, "role").unwrap();
                assert_eq!(effective.len(), 1);
                assert_eq!(effective[0].polarity, "negated");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The evidence law refuses tampered quotes with the fixed
    /// string and writes nothing — no quote, no row.
    #[test]
    fn tampered_quote_refuses_with_fixed_error_and_writes_nothing() {
        let (k, _, _) = book_with_body("vfact-tamper");
        k.store
            .with_conn(|conn| {
                let mut tampered = verified("project lead from Decembuary", FactSource::Model);
                tampered.value = "fabricated";
                let error = match record_verified_fact(conn, &tampered, 5_000, 6_000) {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                assert_eq!(error, ERROR_EVIDENCE);
                assert_eq!(count(conn, "facts"), 0);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Typed values land verbatim in their own columns beside the
    /// text value; the row reads back with both.
    #[test]
    fn typed_values_store_on_the_fact_row() {
        let (k, _, _) = book_with_body("vfact-typed-store");
        k.store
            .with_conn(|conn| {
                let mut input = verified("project lead   from April", FactSource::Model);
                input.kind = "promise";
                input.predicate = "report_delivery";
                input.value = "the draft will be delivered";
                input.value_date = Some("2026-05-08");
                input.value_number = Some("1840.00");
                let outcome = record_verified_fact(conn, &input, 5_000, 6_000).unwrap();
                let stored: (Option<String>, Option<String>) = conn
                    .query_row(
                        "SELECT value_date, value_number FROM facts WHERE id = ?1",
                        params![outcome.id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(
                    stored,
                    (Some("2026-05-08".to_string()), Some("1840.00".to_string()))
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The evidence gate runs ahead of typed writes: a typed fact
    /// whose quote misses refuses with the fixed string and no row.
    #[test]
    fn typed_fact_with_missing_evidence_refuses_and_writes_nothing() {
        let (k, _, _) = book_with_body("vfact-typed-evidence");
        k.store
            .with_conn(|conn| {
                let mut miss = verified("project lead from Decembuary", FactSource::Model);
                miss.value_date = Some("2026-05-08");
                miss.value_number = Some("1840.00");
                let error = match record_verified_fact(conn, &miss, 5_000, 6_000) {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                assert_eq!(error, ERROR_EVIDENCE);
                assert_eq!(count(conn, "facts"), 0);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Typed supersession: the same (entity, kind, predicate) typed
    /// on a later message moves the validity boundary to the new
    /// fact's valid_from and retires the earlier row as 'superseded';
    /// both rows are kept.
    #[test]
    fn typed_supersession_moves_the_boundary_and_keeps_history() {
        let (k, _, _) = book_with_body("vfact-typed-supersede");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("alice@halcyon.com"),
                        date: 200,
                        ..Default::default()
                    },
                );
                conn.execute(
                    "UPDATE messages SET body_text = ?1, body_state = 'ready'
                      WHERE mail_rowid = 11",
                    params!["The draft will be delivered by 8 May 2026."],
                )
                .unwrap();

                let mut earlier_input = verified("project lead   from April", FactSource::Model);
                earlier_input.kind = "deadline";
                earlier_input.predicate = "report_delivery";
                earlier_input.value = "30 April 2026";
                earlier_input.value_date = Some("2026-04-30");
                earlier_input.verbatim_date = Some("30 April 2026");
                let earlier = record_verified_fact(conn, &earlier_input, 5_000, 6_000).unwrap();
                assert_eq!(earlier.valid_from_unix_ms, Some(1_777_507_200_000));

                let mut later_input = verified("delivered by 8 May 2026", FactSource::Model);
                later_input.evidence = EvidenceSpan {
                    message_id: 1002,
                    span: "delivered by 8 May 2026".to_string(),
                };
                later_input.kind = "deadline";
                later_input.predicate = "report_delivery";
                later_input.value = "8 May 2026";
                later_input.value_date = Some("2026-05-08");
                later_input.verbatim_date = Some("8 May 2026");
                let later = record_verified_fact(conn, &later_input, 5_000, 7_000).unwrap();

                let earlier_row = fact_by_id(conn, earlier.id).unwrap().unwrap();
                assert_eq!(earlier_row.status.as_str(), "superseded");
                assert_eq!(earlier_row.valid_to_unix_ms, Some(1_778_198_400_000));

                let later_row = fact_by_id(conn, later.id).unwrap().unwrap();
                assert_eq!(later_row.status.as_str(), "auto_accepted");
                assert_eq!(later_row.valid_from_unix_ms, Some(1_778_198_400_000));
                assert_eq!(later_row.valid_to_unix_ms, None);
                assert_eq!(count(conn, "facts"), 2, "history kept");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The typed supersede scope is per predicate: two different
    /// predicates for the same entity and kind coexist as live rows —
    /// the entity-scoped gate never conflates aspects.
    #[test]
    fn different_predicates_of_the_same_kind_stay_live() {
        let (k, _, _) = book_with_body("vfact-predicate-scope");
        k.store
            .with_conn(|conn| {
                let mut first = verified("project lead   from April", FactSource::Model);
                first.kind = "status";
                first.predicate = "design-review";
                first.value = "in review";
                let first = record_verified_fact(conn, &first, 5_000, 6_000).unwrap();

                let mut second = verified("project lead   from April", FactSource::Model);
                second.kind = "status";
                second.predicate = "payment";
                second.value = "invoice paid";
                let second = record_verified_fact(conn, &second, 5_000, 7_000).unwrap();

                assert_eq!(
                    fact_by_id(conn, first.id).unwrap().unwrap().status.as_str(),
                    "auto_accepted"
                );
                assert_eq!(
                    fact_by_id(conn, second.id)
                        .unwrap()
                        .unwrap()
                        .status
                        .as_str(),
                    "auto_accepted"
                );
                assert_eq!(count(conn, "facts"), 2, "no conflation across predicates");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A status progression supersedes across messages even with no
    /// typed value columns: the entity-scoped gate is the typed-kind
    /// set, so date-less promises and status facts supersede too.
    #[test]
    fn status_progression_across_messages_supersedes() {
        let (k, _, _) = book_with_body("vfact-status-progress");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("alice@halcyon.com"),
                        date: 200,
                        ..Default::default()
                    },
                );
                conn.execute(
                    "UPDATE messages SET body_text = ?1, body_state = 'ready'
                      WHERE mail_rowid = 11",
                    params!["The design review is approved."],
                )
                .unwrap();

                let mut first = verified("project lead   from April", FactSource::Model);
                first.kind = "status";
                first.predicate = "design-review";
                first.value = "in review";
                let first = record_verified_fact(conn, &first, 5_000, 6_000).unwrap();

                let mut second = verified("project lead   from April", FactSource::Model);
                second.evidence = EvidenceSpan {
                    message_id: 1002,
                    span: "The design review is approved.".to_string(),
                };
                second.kind = "status";
                second.predicate = "design-review";
                second.value = "approved";
                let second = record_verified_fact(conn, &second, 5_000, 7_000).unwrap();

                assert_eq!(
                    fact_by_id(conn, first.id).unwrap().unwrap().status.as_str(),
                    "superseded",
                    "the earlier status retired though it carries no typed value"
                );
                let live = fact_by_id(conn, second.id).unwrap().unwrap();
                assert_eq!(live.status.as_str(), "auto_accepted");
                assert_eq!(count(conn, "facts"), 2, "history kept");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The temporal law's unscoped invariant: no verbatim date, NULL
    /// windows, `unscoped` — never the message date, never `now`.
    #[test]
    fn unscoped_facts_never_coerce_to_message_or_ingestion_time() {
        let (k, _, _) = book_with_body("vfact-unscoped");
        k.store
            .with_conn(|conn| {
                let outcome = record_verified_fact(
                    conn,
                    &verified("project lead   from April", FactSource::User),
                    123_456_789,
                    6_000,
                )
                .unwrap();
                assert_eq!(outcome.temporal_status, "unscoped");
                assert_eq!(outcome.valid_from_unix_ms, None);
                assert_eq!(outcome.valid_to_unix_ms, None);
                assert_eq!(
                    outcome.status.as_str(),
                    "user_confirmed",
                    "user-sourced verified facts carry user authority"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Verbatim dates resolve through the closed form set to exact
    /// UTC windows; anything else refuses.
    #[test]
    fn verbatim_windows_resolve_the_closed_form_set() {
        let anchor_2026_nov = 1_793_836_800_000;
        let cases: &[(&str, Option<i64>, Option<i64>)] = &[
            ("2027-03-14", Some(1_804_982_400_000), None),
            ("2027-03", Some(1_803_859_200_000), None),
            ("March 2027", Some(1_803_859_200_000), None),
            ("mars 2027", Some(1_803_859_200_000), None),
            ("14 March 2027", Some(1_804_982_400_000), None),
            ("8 may 2026", Some(1_778_198_400_000), None),
            ("31 december 2023", Some(1_703_980_800_000), None),
            ("10 avril 2025", Some(1_744_243_200_000), None),
            ("may 8, 2026", Some(1_778_198_400_000), None),
            ("until March 2027", None, Some(1_806_537_599_999)),
            ("jusqu'en mars 2027", None, Some(1_806_537_599_999)),
            // A bare until-month anchors its year to the message date.
            ("until March", None, Some(1_775_001_599_999)),
        ];
        for (verbatim, from, to) in cases {
            let window = resolve_verbatim_window(verbatim, anchor_2026_nov).unwrap_or_else(|| {
                panic!("unresolved: {verbatim}");
            });
            assert_eq!(window.valid_from_ms, *from, "from: {verbatim}");
            assert_eq!(window.valid_to_ms, *to, "to: {verbatim}");
        }
        for unresolvable in [
            "March",
            "14 March",
            "Mar 2027",
            "2027-3",
            "spring 2027",
            "31 February 2026",
            "may 8 2026",
            "",
        ] {
            assert!(
                resolve_verbatim_window(unresolvable, anchor_2026_nov).is_none(),
                "should refuse: {unresolvable}"
            );
        }
    }

    /// The subject law: exactly one subject, addresses resolve or
    /// refuse, and entity-keyed subjects stamp their decimal id.
    #[test]
    fn subject_resolution_refuses_unknowns_and_stamps_entity_ids() {
        let (k, alice, _) = book_with_body("vfact-subject");
        k.store
            .with_conn(|conn| {
                let error = |result: rusqlite::Result<FactOutcome>| match result {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };

                let mut unknown = verified("project lead   from April", FactSource::Model);
                unknown.subject_address = Some("nobody@halcyon.com");
                assert_eq!(
                    error(record_verified_fact(conn, &unknown, 5_000, 6_000)),
                    ERROR_SUBJECT_ADDRESS
                );

                let mut both = verified("project lead   from April", FactSource::Model);
                both.subject_entity_id = Some(alice);
                assert_eq!(
                    error(record_verified_fact(conn, &both, 5_000, 6_000)),
                    ERROR_SUBJECT_COUNT
                );

                let mut neither = verified("project lead   from April", FactSource::Model);
                neither.subject_address = None;
                assert_eq!(
                    error(record_verified_fact(conn, &neither, 5_000, 6_000)),
                    ERROR_SUBJECT_COUNT
                );

                let mut missing = verified("project lead   from April", FactSource::Model);
                missing.subject_address = None;
                missing.subject_entity_id = Some(999);
                assert_eq!(
                    error(record_verified_fact(conn, &missing, 5_000, 6_000)),
                    ERROR_SUBJECT_ENTITY
                );

                let mut by_entity = verified("project lead   from April", FactSource::Model);
                by_entity.subject_address = None;
                by_entity.subject_entity_id = Some(alice);
                let outcome = record_verified_fact(conn, &by_entity, 5_000, 6_000).unwrap();
                assert_eq!(outcome.subject, alice.to_string());
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The precedence machinery flows through: a later model
    /// verified fact citing the same message supersedes the earlier
    /// one, and a user verified fact outranks model rows in the
    /// effective view.
    #[test]
    fn verified_facts_share_the_precedence_machinery() {
        let (k, _, _) = book_with_body("vfact-precedence");
        k.store
            .with_conn(|conn| {
                let first = record_verified_fact(
                    conn,
                    &verified("project lead   from April", FactSource::Model),
                    5_000,
                    6_000,
                )
                .unwrap();
                let mut replacement = verified("project lead   from April", FactSource::Model);
                replacement.value = "program-lead";
                let second = record_verified_fact(conn, &replacement, 5_000, 7_000).unwrap();
                assert!(
                    second.id > first.id,
                    "the supersede retired the old row; the insert appended"
                );
                let statuses: Vec<(String, String)> = conn
                    .prepare("SELECT value, status FROM facts ORDER BY id")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert_eq!(
                    statuses,
                    vec![
                        ("project-lead".to_string(), "superseded".to_string()),
                        ("program-lead".to_string(), "auto_accepted".to_string()),
                    ]
                );
                let effective = effective_facts_by_kind(conn, "role").unwrap();
                assert_eq!(effective.len(), 1);
                assert_eq!(effective[0].value, "program-lead");

                let mut user_word = verified("project lead   from April", FactSource::User);
                user_word.value = "User Lead";
                user_word.predicate = "user_role";
                record_verified_fact(conn, &user_word, 5_000, 8_000).unwrap();
                let mut model_try = verified("project lead   from April", FactSource::Model);
                model_try.predicate = "user_role";
                model_try.value = "Model Try";
                record_verified_fact(conn, &model_try, 5_000, 9_000).unwrap();
                let user_pair = effective_facts_by_kind(conn, "role")
                    .unwrap()
                    .into_iter()
                    .find(|fact| fact.predicate == "user_role")
                    .unwrap();
                assert_eq!(user_pair.value, "User Lead");
                assert_eq!(user_pair.source, FactSource::User);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Every new write stamps the evidence message's conversation —
    /// or NULL when the message carries none; the stamp never guesses.
    #[test]
    fn new_write_stamps_the_evidence_conversation() {
        let (k, _, _) = book_with_body("vfact-conversation-stamp");
        k.store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET conversation_id = 700 WHERE mail_rowid = 10",
                    [],
                )
                .unwrap();
                let outcome = record_verified_fact(
                    conn,
                    &verified("project lead   from April", FactSource::Model),
                    5_000,
                    6_000,
                )
                .unwrap();
                let stamped: Option<i64> = conn
                    .query_row(
                        "SELECT conversation_id FROM facts WHERE id = ?1",
                        params![outcome.id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(stamped, Some(700));

                conn.execute(
                    "UPDATE messages SET conversation_id = NULL WHERE mail_rowid = 10",
                    [],
                )
                .unwrap();
                let mut second = verified("project lead   from April", FactSource::Model);
                second.predicate = "second_role";
                let second = record_verified_fact(conn, &second, 5_000, 7_000).unwrap();
                let unstamped: Option<i64> = conn
                    .query_row(
                        "SELECT conversation_id FROM facts WHERE id = ?1",
                        params![second.id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(unstamped, None, "no message conversation, no stamp");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The fact_matters view resolves a fact to every matter of its
    /// conversation, live — re-filing the conversation drops the old
    /// matter link without touching the fact row.
    #[test]
    fn fact_matters_view_resolves_facts_through_the_conversation() {
        let (k, _, _) = book_with_body("vfact-matters-view");
        k.store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET conversation_id = 700 WHERE mail_rowid = 10",
                    [],
                )
                .unwrap();
                let outcome = record_verified_fact(
                    conn,
                    &verified("project lead   from April", FactSource::Model),
                    5_000,
                    6_000,
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO matter_members (matter_entity_id, conversation_id,
                                                 provenance, first_seen_unix_ms)
                      VALUES (9001, 700, 'user', 1), (9002, 700, 'model', 1),
                             (9003, 800, 'user', 1)",
                    [],
                )
                .unwrap();
                let matters: Vec<i64> = conn
                    .prepare(
                        "SELECT matter_entity_id FROM fact_matters WHERE fact_id = ?1
                          ORDER BY matter_entity_id",
                    )
                    .unwrap()
                    .query_map(params![outcome.id], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert_eq!(
                    matters,
                    vec![9001, 9002],
                    "one fact, every matter of its conversation"
                );

                conn.execute(
                    "UPDATE matter_members SET conversation_id = 800
                      WHERE matter_entity_id = 9001",
                    [],
                )
                .unwrap();
                let after_refile: Vec<i64> = conn
                    .prepare(
                        "SELECT matter_entity_id FROM fact_matters WHERE fact_id = ?1
                          ORDER BY matter_entity_id",
                    )
                    .unwrap()
                    .query_map(params![outcome.id], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                assert_eq!(
                    after_refile,
                    vec![9002],
                    "re-filing the conversation never leaves a stale link"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Civil-date conversion round-trips across a leap-year February
    /// boundary and matches a known epoch anchor.
    #[test]
    fn civil_date_helpers_round_trip() {
        assert_eq!(days_from_civil(2024, 1, 1) * MS_PER_DAY, 1_704_067_200_000);
        for days in [0_i64, 10_000, 19_723, 20_891, 1_000_000] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
        assert_eq!(civil_from_days(days_from_civil(2028, 2, 29)), (2028, 2, 29));
        assert_eq!(days_in_month(2028, 2), 29);
        assert_eq!(days_in_month(2027, 2), 28);
    }
}
