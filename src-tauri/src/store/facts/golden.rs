//! Golden-set instrument for layer-1 extraction: a dev-machine-only
//! harness that measures extraction quality against hand-labeled
//! messages from the live store. The whole module compiles only under
//! `cfg(test)` and the two entry tests carry `#[ignore]`, so neither
//! CI nor a plain `cargo test` ever touches the live store, the local
//! model, or writes report files.
//!
//! Env contract (read in the entry tests):
//! - `GOLDEN_STORE`        live anymatter.db. Default: the app's real
//!   store path. The app resolves it via `app.path().app_data_dir()`
//!   (lib.rs, `Store::new(data_dir.join("anymatter.db"))`), which unit
//!   tests cannot call — the default below reconstructs that path for
//!   the bundle identifier `dev.xav.anymatter`:
//!   `$HOME/Library/Application Support/dev.xav.anymatter/anymatter.db`.
//! - `ANYMATTER_MLX_BASE_URL`  base URL of a running SwiftLM server
//!   (REQUIRED for `golden_run`; the dump needs no model).
//! - `GOLDEN_LABELS`       labels JSON path. Default:
//!   `~/.anymatter-golden/labels.json` (machine-local by design — the
//!   labels carry real names and only resolve against this machine's
//!   store; `golden/labels.example.json` in the repo shows the schema)
//! - `GOLDEN_OUT_DIR`      where local-only artifacts go. Default:
//!   `$HOME/.anymatter-golden` (created if missing).
//!
//! The live store is opened READ-ONLY (`mode=ro` URI,
//! `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_URI`, busy_timeout 1500ms) and
//! is NEVER migrated: the dev machine's store may be at an older
//! schema and this harness must not run migrations on it.
//!
//! Label semantics per field in `expect`:
//! - key absent   = don't care (field not graded for that message)
//! - JSON null    = the model MUST answer null (abstention check; a
//!   non-null answer counts as a fabrication)
//! - value        = the expected answer. `language`, `sender_class`,
//!   `transaction_kind` grade exact after trim + lowercase; the two
//!   name fields grade on layer1's span normalization; `topics`
//!   grades as an exact SET match after trim + lowercase (order and
//!   duplicates within a set are irrelevant).
//!
//! Run on the dev machine, from `src-tauri/`:
//! ```text
//! cargo test --lib golden_dump_candidates -- --ignored
//! GOLDEN_LABELS=... cargo test --lib golden_run -- --ignored        # dump only
//! ANYMATTER_MLX_BASE_URL=http://127.0.0.1:PORT \
//!   cargo test --lib golden_run -- --ignored                        # full run
//! ```
//!
//! PII: test stdout prints aggregate counts/rates only. Per-message
//! detail (candidates text, raw model outputs) goes to files under
//! `GOLDEN_OUT_DIR` — local-only, outside the repo by construction.
//! The in-repo labels file carries message_ids and expected values
//! only.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::extraction::{EXTRACTION_MAX_TOKENS, EXTRACTION_READ_TIMEOUT, EXTRACTION_TEMPERATURE};
use super::layer1::{
    completion_to_llm_result, extract_with_retry, extraction_messages, normalize_for_span,
    request_messages, ExtractionInput, ExtractionOutput, ExtractionResult, LlmCallError,
};
use crate::ingest::envelope::percent_encode_path;
use crate::mlx::json::LadderRung;

/// ~half sent, half received, 60 total.
const CANDIDATES_PER_STRATUM: usize = 30;
/// Diversity cap: at most this many candidates per sender address
/// within one stratum (messages without a sender share one bucket).
const MAX_PER_SENDER: i64 = 3;
/// Gentle pacing between live model calls: easy on the local model,
/// and a human can abort between messages.
const PACE: Duration = Duration::from_millis(1500);
const BUSY_TIMEOUT: Duration = Duration::from_millis(1500);

// ---- environment ----

struct GoldenEnv {
    store: PathBuf,
    labels: PathBuf,
    out_dir: PathBuf,
}

impl GoldenEnv {
    fn resolve() -> Self {
        Self {
            store: env_path("GOLDEN_STORE", default_store_path()),
            labels: env_path(
                "GOLDEN_LABELS",
                home().join(".anymatter-golden").join("labels.json"),
            ),
            out_dir: env_path("GOLDEN_OUT_DIR", home().join(".anymatter-golden")),
        }
    }
}

fn env_path(name: &str, default: PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(default)
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// The app's store path as `app.path().app_data_dir()` resolves it for
/// the bundle identifier `dev.xav.anymatter` (see lib.rs
/// `Store::new(data_dir.join("anymatter.db"))`).
fn default_store_path() -> PathBuf {
    home().join("Library/Application Support/dev.xav.anymatter/anymatter.db")
}

// ---- read-only live store ----

/// Open the live store strictly read-only (URI `mode=ro`): no
/// migrations, no WAL writes, a short busy timeout against a
/// concurrently running app.
fn open_store_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let uri = format!(
        "file:{}?mode=ro",
        percent_encode_path(&path.to_string_lossy())
    );
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

// ---- labels ----

/// Deserialize a "double option": with `#[serde(default)]`, an absent
/// key stays `None` (don't care), an explicit JSON null becomes
/// `Some(None)` (must be null), and a value becomes `Some(Some(v))`.
/// Plain `Option<Option<T>>` alone cannot tell absent from null.
fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    language: Option<String>,
    sender_class: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    salutation_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    signature_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    topics: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "double_option")]
    transaction_kind: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
struct Label {
    message_id: i64,
    #[serde(default)]
    expect: Expect,
}

fn parse_labels(text: &str) -> Result<Vec<Label>, serde_json::Error> {
    serde_json::from_str(text)
}

fn load_labels(path: &Path) -> Vec<Label> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
        panic!(
            "golden labels file unreadable ({:?}); set GOLDEN_LABELS or create it — see golden/labels.example.json",
            e.kind()
        )
    });
    parse_labels(&text).unwrap_or_else(|e| {
        panic!(
            "golden labels file invalid at line {} column {}",
            e.line(),
            e.column()
        )
    })
}

fn load_labels_or_empty(path: &Path) -> Vec<Label> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_labels(&text).unwrap_or_else(|e| {
            panic!(
                "golden labels file invalid at line {} column {}",
                e.line(),
                e.column()
            )
        }),
        Err(_) => Vec::new(),
    }
}

// ---- candidate selection ----

struct Candidate {
    message_id: i64,
    kind: String,
    sender: Option<String>,
    subject: Option<String>,
    body_text: String,
}

/// Stratified candidate selection over body-ready, non-deleted
/// messages: one stratum per `sent` flag, at most `per_sender`
/// messages per sender address within a stratum (NULL senders share
/// one bucket), newest first, one row per message_id per stratum, and
/// never a message_id already in `labeled`. A message filed in both a
/// sent and a non-sent mailbox can surface in both stratum queries;
/// the sent copy wins the final cross-stratum dedupe.
fn select_candidates(
    conn: &Connection,
    labeled: &[i64],
    per_stratum: usize,
    per_sender: i64,
) -> rusqlite::Result<Vec<Candidate>> {
    let labeled_json = serde_json::to_string(labeled).unwrap_or_else(|_| "[]".to_string());
    let mut all = Vec::new();
    for sent_flag in [1i64, 0i64] {
        let sql = "
            SELECT message_id, kind, sender, subject, body_text FROM (
              SELECT eligible.*, ROW_NUMBER() OVER (
                       PARTITION BY sender
                       ORDER BY date_sent DESC, mail_rowid DESC) AS sender_seq
                FROM (
                  SELECT m.message_id, mb.kind, m.sender, m.subject, m.body_text,
                         m.date_sent, m.mail_rowid
                    FROM messages m
                    JOIN mailboxes mb ON mb.mail_rowid = m.mailbox_id
                   WHERE m.body_state = 'ready' AND m.deleted = 0
                     AND ((mb.kind = 'sent') = ?1)
                     AND m.message_id NOT IN (SELECT value FROM json_each(?2))
                     AND m.mail_rowid = (
                       SELECT MAX(m2.mail_rowid)
                         FROM messages m2
                         JOIN mailboxes mb2 ON mb2.mail_rowid = m2.mailbox_id
                        WHERE m2.message_id = m.message_id
                          AND m2.body_state = 'ready' AND m2.deleted = 0
                          AND ((mb2.kind = 'sent') = ?1))
                ) eligible
            )
           WHERE sender_seq <= ?3
           ORDER BY date_sent DESC, mail_rowid DESC
           LIMIT ?4";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(
            rusqlite::params![sent_flag, labeled_json, per_sender, per_stratum as i64],
            |row| {
                Ok(Candidate {
                    message_id: row.get(0)?,
                    kind: row.get(1)?,
                    sender: row.get(2)?,
                    subject: row.get(3)?,
                    body_text: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                })
            },
        )?;
        all.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    let mut seen = HashSet::new();
    all.retain(|c| seen.insert(c.message_id));
    Ok(all)
}

/// One labeled message's raw material for extraction, fetched
/// read-only from the live store.
struct FetchedMessage {
    sender: Option<String>,
    recipient: Option<String>,
    subject: Option<String>,
    body_text: String,
}

/// Fetch one labeled message for extraction. Missing or not-body-ready
/// rows return None (counted, not graded).
fn fetch_message(conn: &Connection, message_id: i64) -> rusqlite::Result<Option<FetchedMessage>> {
    conn.query_row(
        "SELECT m.sender, m.recipients, m.subject, m.body_text
           FROM messages m
          WHERE m.message_id = ?1 AND m.body_state = 'ready' AND m.deleted = 0
          ORDER BY m.mail_rowid DESC
          LIMIT 1",
        [message_id],
        |r| {
            Ok(FetchedMessage {
                sender: r.get(0)?,
                recipient: r
                    .get::<_, Option<String>>(1)?
                    .and_then(|rcpt| rcpt.split_whitespace().next().map(str::to_string)),
                subject: r.get(2)?,
                body_text: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            })
        },
    )
    .optional()
}

// ---- candidates file (LOCAL ONLY) ----

const CANDIDATES_HEADER: &str = "\
AnyMatter golden-set candidates (LOCAL FILE — never commit this file or its contents)
====================================================================================

For each message below, add one entry to ~/.anymatter-golden/labels.json:

  { \"message_id\": <id>, \"expect\": { ...only the fields you are SURE of... } }

Field semantics in \"expect\":
  - omitted key = don't care (the field is not graded for this message)
  - null        = the model MUST answer null (abstention check; a non-null
                  answer counts as a fabrication)
  - value       = the expected answer:
      language / sender_class / transaction_kind : string, exact after trim + lowercase
      salutation_name / signature_name           : string, layer1 span-normalized equality
      topics                                     : array of strings, exact SET match after
                                                   trim + lowercase (order irrelevant)

Judge each field from the message text shown below; skip (omit) any field
you are not sure about.
";

fn body_preview(body: &str) -> Vec<String> {
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(3)
        .map(|l| l.chars().take(200).collect())
        .collect()
}

fn write_candidates_file(path: &Path, candidates: &[Candidate]) -> std::io::Result<()> {
    let mut out = String::from(CANDIDATES_HEADER);
    for c in candidates {
        out.push_str(&format!(
            "\n=== message_id: {} ({}) ===\n",
            c.message_id, c.kind
        ));
        out.push_str(&format!(
            "from: {}\n",
            c.sender.as_deref().unwrap_or("(none)")
        ));
        out.push_str(&format!(
            "subject: {}\n",
            c.subject.as_deref().unwrap_or("(none)")
        ));
        out.push_str("body:\n");
        let lines = body_preview(&c.body_text);
        if lines.is_empty() {
            out.push_str("  (no preview)\n");
        } else {
            for line in lines {
                out.push_str(&format!("  {line}\n"));
            }
        }
        out.push_str("expect:\n");
        for field in [
            "language",
            "sender_class",
            "salutation_name",
            "signature_name",
            "topics",
            "transaction_kind",
        ] {
            out.push_str(&format!("  {field}: \n"));
        }
    }
    std::fs::write(path, out)
}

// ---- grading ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Correct,
    Incorrect,
    Missed,
    Fabricated,
    DontCare,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct FieldTally {
    correct: u64,
    total: u64,
}

#[derive(Default)]
struct GoldenTally {
    n_labels: u64,
    n_parsed: u64,
    name_attempts: u64,
    name_correct: u64,
    /// All nullable fields where the model answered where the label
    /// says null; the names subset is the hard gate.
    fabrication_count: u64,
    name_fabrications: u64,
    /// All nullable fields where the model abstained but the label has
    /// a value; a miss is not a fabrication.
    missed_count: u64,
    name_missed: u64,
    language: FieldTally,
    sender_class: FieldTally,
    topics: FieldTally,
    transaction_kind: FieldTally,
    rung_strict: u64,
    rung_lenient: u64,
    rung_repaired: u64,
    retries: u64,
    terminal_parse: u64,
    terminal_length: u64,
    transport_errors: u64,
    fetch_missing: u64,
}

fn norm_scalar(text: &str) -> String {
    text.trim().to_lowercase()
}

fn topic_set(topics: &[String]) -> BTreeSet<String> {
    topics.iter().map(|t| norm_scalar(t)).collect()
}

fn grade_required(model: &str, want: Option<&str>, field: &mut FieldTally) -> Verdict {
    let Some(want) = want else {
        return Verdict::DontCare;
    };
    field.total += 1;
    if norm_scalar(model) == norm_scalar(want) {
        field.correct += 1;
        Verdict::Correct
    } else {
        Verdict::Incorrect
    }
}

/// One name field (salutation/signature): correctness is layer1's
/// span-normalized equality; null-vs-value mismatches split into
/// fabrication (model answered, label says null) and missed (model
/// abstained, label has a value).
fn grade_name_field(
    got: Option<&str>,
    want: &Option<Option<String>>,
    tally: &mut GoldenTally,
) -> Verdict {
    let Some(want) = want else {
        return Verdict::DontCare;
    };
    tally.name_attempts += 1;
    match (got, want) {
        (None, None) => {
            tally.name_correct += 1;
            Verdict::Correct
        }
        (None, Some(_)) => {
            tally.missed_count += 1;
            tally.name_missed += 1;
            Verdict::Missed
        }
        (Some(_), None) => {
            tally.fabrication_count += 1;
            tally.name_fabrications += 1;
            Verdict::Fabricated
        }
        (Some(got), Some(want)) => {
            if normalize_for_span(got) == normalize_for_span(want) {
                tally.name_correct += 1;
                Verdict::Correct
            } else {
                Verdict::Incorrect
            }
        }
    }
}

/// The nullable scalar field (transaction_kind): exact after trim +
/// lowercase, with the same null-vs-value miss/fabrication split.
fn grade_transaction_kind(
    got: Option<&str>,
    want: &Option<Option<String>>,
    tally: &mut GoldenTally,
) -> Verdict {
    let Some(want) = want else {
        return Verdict::DontCare;
    };
    tally.transaction_kind.total += 1;
    // "none" and null both assert no transaction — same answer.
    let got = got
        .map(str::trim)
        .filter(|g| !g.eq_ignore_ascii_case("none"));
    let want = want
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.eq_ignore_ascii_case("none"));
    match (got, want) {
        (None, None) => {
            tally.transaction_kind.correct += 1;
            Verdict::Correct
        }
        (None, Some(_)) => {
            tally.missed_count += 1;
            Verdict::Missed
        }
        (Some(_), None) => {
            tally.fabrication_count += 1;
            Verdict::Fabricated
        }
        (Some(got), Some(want)) => {
            if norm_scalar(got) == norm_scalar(want) {
                tally.transaction_kind.correct += 1;
                Verdict::Correct
            } else {
                Verdict::Incorrect
            }
        }
    }
}

fn grade_topics(
    got: &Option<Vec<String>>,
    want: &Option<Option<Vec<String>>>,
    tally: &mut GoldenTally,
) -> Verdict {
    let Some(want) = want else {
        return Verdict::DontCare;
    };
    tally.topics.total += 1;
    match (got, want) {
        (None, None) => {
            tally.topics.correct += 1;
            Verdict::Correct
        }
        (None, Some(_)) => {
            tally.missed_count += 1;
            Verdict::Missed
        }
        (Some(_), None) => {
            tally.fabrication_count += 1;
            Verdict::Fabricated
        }
        (Some(got), Some(want)) => {
            if topic_set(got) == topic_set(want) {
                tally.topics.correct += 1;
                Verdict::Correct
            } else {
                Verdict::Incorrect
            }
        }
    }
}

/// Grade one canonicalized extraction against its label, folding the
/// counts into `tally` and returning per-field verdicts for the
/// local-only report.
fn grade_output(
    output: &ExtractionOutput,
    expect: &Expect,
    tally: &mut GoldenTally,
) -> Vec<(&'static str, Verdict)> {
    vec![
        (
            "language",
            grade_required(
                &output.language,
                expect.language.as_deref(),
                &mut tally.language,
            ),
        ),
        (
            "sender_class",
            grade_required(
                &output.sender_class,
                expect.sender_class.as_deref(),
                &mut tally.sender_class,
            ),
        ),
        (
            "salutation_name",
            grade_name_field(
                output.salutation_name.as_deref(),
                &expect.salutation_name,
                tally,
            ),
        ),
        (
            "signature_name",
            grade_name_field(
                output.signature_name.as_deref(),
                &expect.signature_name,
                tally,
            ),
        ),
        (
            "topics",
            grade_topics(&output.topics, &expect.topics, tally),
        ),
        (
            "transaction_kind",
            grade_transaction_kind(
                output.transaction_kind.as_deref(),
                &expect.transaction_kind,
                tally,
            ),
        ),
    ]
}

// ---- Wilson lower bound ----

/// Wilson score 95% lower bound (z = 1.96) for a binomial proportion.
/// Zero samples → 0.0.
fn wilson_lb(correct: u64, n: u64) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let z = 1.96f64;
    let (n, p) = (n as f64, correct as f64 / n as f64);
    let z2 = z * z;
    let centre = p + z2 / (2.0 * n);
    let margin = z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt();
    ((centre - margin) / (1.0 + z2 / n)).max(0.0)
}

fn rate(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

// ---- report ----

fn rung_str(rung: LadderRung) -> &'static str {
    match rung {
        LadderRung::Strict => "strict",
        LadderRung::Lenient => "lenient",
        LadderRung::Repaired => "repaired",
    }
}

/// Aggregate-only stdout report: counts and rates, never
/// message-derived text (the PII rule applies to captured test
/// output too).
fn print_report(t: &GoldenTally) {
    println!(
        "golden: n_labels={} n_parsed={} parse_rate={:.3} parse_wilson_lb={:.3}",
        t.n_labels,
        t.n_parsed,
        rate(t.n_parsed, t.n_labels),
        wilson_lb(t.n_parsed, t.n_labels)
    );
    println!(
        "golden: name_attempts={} name_correct={} name_precision={:.3} name_wilson_lb={:.3}",
        t.name_attempts,
        t.name_correct,
        rate(t.name_correct, t.name_attempts),
        wilson_lb(t.name_correct, t.name_attempts)
    );
    println!(
        "golden: fabrications={} (names={}) missed={} (names={}) [across all nullable fields; names are the hard gate]",
        t.fabrication_count, t.name_fabrications, t.missed_count, t.name_missed
    );
    println!(
        "golden: language={}/{} sender_class={}/{} topics={}/{} transaction_kind={}/{}",
        t.language.correct,
        t.language.total,
        t.sender_class.correct,
        t.sender_class.total,
        t.topics.correct,
        t.topics.total,
        t.transaction_kind.correct,
        t.transaction_kind.total
    );
    println!(
        "golden: rungs strict={} lenient={} repaired={} retries={} terminal=parse:{} length:{} transport:{} missing:{}",
        t.rung_strict,
        t.rung_lenient,
        t.rung_repaired,
        t.retries,
        t.terminal_parse,
        t.terminal_length,
        t.transport_errors,
        t.fetch_missing
    );
}

fn aggregate_json(t: &GoldenTally) -> serde_json::Value {
    let field = |f: &FieldTally| json!({"correct": f.correct, "total": f.total});
    json!({
        "n_labels": t.n_labels,
        "n_parsed": t.n_parsed,
        "parse_rate": rate(t.n_parsed, t.n_labels),
        "parse_wilson_lb": wilson_lb(t.n_parsed, t.n_labels),
        "name_attempts": t.name_attempts,
        "name_correct": t.name_correct,
        "name_precision": rate(t.name_correct, t.name_attempts),
        "name_precision_wilson_lb": wilson_lb(t.name_correct, t.name_attempts),
        "fabrication_count": t.fabrication_count,
        "name_fabrications": t.name_fabrications,
        "missed_count": t.missed_count,
        "name_missed": t.name_missed,
        "fields": {
            "language": field(&t.language),
            "sender_class": field(&t.sender_class),
            "topics": field(&t.topics),
            "transaction_kind": field(&t.transaction_kind),
        },
        "rungs": {
            "strict": t.rung_strict,
            "lenient": t.rung_lenient,
            "repaired": t.rung_repaired,
        },
        "retries": t.retries,
        "terminal_parse": t.terminal_parse,
        "terminal_length": t.terminal_length,
        "transport_errors": t.transport_errors,
        "fetch_missing": t.fetch_missing,
    })
}

// ---- SwiftLM health ----

/// Read the loaded model id from `{base}/health`, requiring
/// `status == "ok"` (the SwiftLM contract; "healthy" is not ok).
fn health_model(base: &str) -> Option<String> {
    let resp = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(5))
        .call()
        .ok()?;
    let v: serde_json::Value = resp.into_json().ok()?;
    if v["status"].as_str() != Some("ok") {
        return None;
    }
    v["model"].as_str().map(String::from)
}

// ---- managed sidecar ----

/// SwiftLM dies on a prefix-cache reuse bug (upstream MLX
/// broadcast_shapes fatal in chunked prefill) after certain
/// shorter-then-longer prompt sequences — a varying-length workload
/// like this run trips it repeatedly. When GOLDEN_SIDECAR_CMD is set
/// the harness owns the server: it spawns it, and on a transport
/// failure respawns on a fresh port and retries the same message, so
/// crashes cost time instead of measurements.
struct ManagedSidecar {
    command: Vec<String>,
    port: u16,
    child: Option<std::process::Child>,
    restarts: u32,
}

impl ManagedSidecar {
    const START_PORT: u16 = 60310;
    const HEALTH_TIMEOUT: Duration = Duration::from_secs(150);

    /// `GOLDEN_SIDECAR_CMD` is a shell-less command line (whitespace
    /// split); the harness appends `--port <n>` itself and cycles the
    /// port on every respawn.
    fn from_env() -> Option<Self> {
        let cmd = std::env::var("GOLDEN_SIDECAR_CMD").ok()?;
        let command = cmd
            .split_whitespace()
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        if command.is_empty() {
            return None;
        }
        Some(Self {
            command,
            port: Self::START_PORT,
            child: None,
            restarts: 0,
        })
    }

    fn spawn(&mut self) -> Option<(String, String)> {
        self.kill_child();
        self.port += 1;
        let mut cmd = std::process::Command::new(&self.command[0]);
        cmd.args(&self.command[1..])
            .arg("--port")
            .arg(self.port.to_string())
            .current_dir(sidecar_dir())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        self.child = cmd.spawn().ok();
        self.child.as_ref()?;
        let base = format!("http://127.0.0.1:{}", self.port);
        let deadline = std::time::Instant::now() + Self::HEALTH_TIMEOUT;
        loop {
            if let Some(model) = health_model(&base) {
                return Some((base, model));
            }
            if std::time::Instant::now() >= deadline {
                self.kill_child();
                return None;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    /// Respawn after a crash (counted) and return the fresh endpoints.
    fn restart(&mut self) -> Option<(String, String)> {
        self.restarts += 1;
        self.spawn()
    }

    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ManagedSidecar {
    fn drop(&mut self) {
        self.kill_child();
    }
}

/// The bundled sidecar binary's directory — `mlx.metallib` must sit
/// next to it and is located via the process working directory.
fn sidecar_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("resources")
}

// ---- entry tests (dev-machine only) ----

/// Dev-machine dump: read the live store read-only, pick up to 60
/// stratified candidates, write the local-only candidates file for
/// hand labeling. No model needed.
#[test]
#[ignore = "dev-machine: writes local candidate file"]
fn golden_dump_candidates() {
    let env = GoldenEnv::resolve();
    let labeled_ids: Vec<i64> = load_labels_or_empty(&env.labels)
        .iter()
        .map(|l| l.message_id)
        .collect();

    let conn = open_store_read_only(&env.store).expect("open live store read-only (GOLDEN_STORE)");
    let candidates = {
        let tx = conn.unchecked_transaction().unwrap();
        let picked =
            select_candidates(&tx, &labeled_ids, CANDIDATES_PER_STRATUM, MAX_PER_SENDER).unwrap();
        tx.commit().unwrap();
        picked
    };
    drop(conn);

    std::fs::create_dir_all(&env.out_dir).unwrap();
    write_candidates_file(&env.out_dir.join("candidates.txt"), &candidates).unwrap();

    let sent = candidates.iter().filter(|c| c.kind == "sent").count();
    println!(
        "golden: candidates_written={} sent={sent} received={}",
        candidates.len(),
        candidates.len() - sent
    );
}

/// Dev-machine run: extract every labeled message through the real
/// layer-1 path against a live SwiftLM, grade against the labels,
/// print the aggregate report, and write the local-only per-message
/// audit file.
#[test]
#[ignore = "dev-machine: live model + hand labels required"]
fn golden_run() {
    let env = GoldenEnv::resolve();
    // With GOLDEN_SIDECAR_CMD set the harness owns the server and
    // heals around the sidecar's prefix-cache crash bug; otherwise it
    // requires a pre-running healthy server at ANYMATTER_MLX_BASE_URL.
    let mut managed = ManagedSidecar::from_env();
    let (base, model) = match managed.as_mut().and_then(|m| m.spawn()) {
        Some(endpoints) => endpoints,
        None => {
            let base = std::env::var_os("ANYMATTER_MLX_BASE_URL")
                .filter(|v| !v.is_empty())
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_else(|| {
                    panic!("GOLDEN_SIDECAR_CMD (managed) or ANYMATTER_MLX_BASE_URL (external) is required")
                });
            let Some(model) = health_model(&base) else {
                panic!(
                    "SwiftLM at ANYMATTER_MLX_BASE_URL is not healthy (status ok + model required)"
                );
            };
            (base, model)
        }
    };
    let endpoints = std::cell::RefCell::new((base, model));
    let labels = load_labels(&env.labels);
    assert!(!labels.is_empty(), "golden labels file has no entries");

    let conn = open_store_read_only(&env.store).expect("open live store read-only (GOLDEN_STORE)");
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(EXTRACTION_READ_TIMEOUT)
        .build();

    let mut tally = GoldenTally::default();
    let mut per_message = Vec::new();
    for (index, label) in labels.iter().enumerate() {
        if index > 0 {
            std::thread::sleep(PACE);
        }
        tally.n_labels += 1;
        let Some(fetched) =
            fetch_message(&conn, label.message_id).expect("labeled message fetch failed")
        else {
            tally.fetch_missing += 1;
            per_message.push(json!({
                "message_id": label.message_id,
                "outcome": "missing_in_store",
            }));
            continue;
        };
        let input = ExtractionInput {
            message_id: label.message_id,
            sender: fetched.sender,
            recipients: fetched.recipient,
            subject: fetched.subject,
            body_text: fetched.body_text,
        };
        // A transport failure with a managed sidecar usually means the
        // server crashed on this request's prefix-cache transition:
        // respawn and retry the same message (bounded). Retries that
        // succeed leave no trace in the tally — only the final outcome
        // of each message is graded.
        const CRASH_RETRIES: u8 = 4;
        let mut result = None;
        for attempt in 0..=CRASH_RETRIES {
            let mut llm = |retry: Option<&str>| -> Result<String, LlmCallError> {
                let (base, model) = endpoints.borrow().clone();
                let (system, fewshots, document, extra) = extraction_messages(&input, retry);
                let messages = request_messages(system, fewshots, &document, extra.as_deref());
                completion_to_llm_result(crate::mlx::complete::complete_with_messages(
                    &agent,
                    &base,
                    &model,
                    &messages,
                    EXTRACTION_MAX_TOKENS,
                    EXTRACTION_TEMPERATURE,
                    false,
                ))
            };
            let outcome = extract_with_retry(&input, &mut llm);
            let retryable = matches!(outcome, ExtractionResult::Fatal(LlmCallError::Retryable));
            result = Some(outcome);
            if !retryable || attempt == CRASH_RETRIES {
                break;
            }
            let healed = managed
                .as_mut()
                .and_then(|m| m.restart())
                .map(|(b, mdl)| *endpoints.borrow_mut() = (b, mdl))
                .is_some();
            if !healed {
                break;
            }
        }
        match result.expect("one attempt always runs") {
            ExtractionResult::Extracted(product) => {
                tally.n_parsed += 1;
                match product.rung {
                    LadderRung::Strict => tally.rung_strict += 1,
                    LadderRung::Lenient => tally.rung_lenient += 1,
                    LadderRung::Repaired => tally.rung_repaired += 1,
                }
                if product.retried {
                    tally.retries += 1;
                }
                let verdicts = grade_output(&product.output, &label.expect, &mut tally);
                per_message.push(json!({
                    "message_id": label.message_id,
                    "outcome": "extracted",
                    "rung": rung_str(product.rung),
                    "retried": product.retried,
                    "fabrication_attempts_dropped": product.fabrication_attempts,
                    "fields": verdicts
                        .into_iter()
                        .map(|(field, verdict)| (field.to_string(), json!(verdict)))
                        .collect::<serde_json::Map<_, _>>(),
                    "raw": product.raw,
                }));
            }
            ExtractionResult::ParseTerminal { raw } => {
                tally.terminal_parse += 1;
                per_message.push(json!({
                    "message_id": label.message_id,
                    "outcome": "parse_terminal",
                    "raw": raw,
                }));
            }
            ExtractionResult::Fatal(LlmCallError::Terminal) => {
                tally.terminal_length += 1;
                per_message.push(json!({
                    "message_id": label.message_id,
                    "outcome": "terminal_length",
                }));
            }
            ExtractionResult::Fatal(LlmCallError::Retryable) => {
                tally.transport_errors += 1;
                per_message.push(json!({
                    "message_id": label.message_id,
                    "outcome": "transport_error",
                }));
            }
        }
    }
    drop(conn);

    print_report(&tally);
    std::fs::create_dir_all(&env.out_dir).unwrap();
    let report_path = env.out_dir.join("report.json");
    std::fs::write(
        &report_path,
        serde_json::to_vec_pretty(&json!({
            "aggregate": aggregate_json(&tally),
            "sidecar_restarts": managed.as_ref().map(|m| m.restarts).unwrap_or(0),
            "messages": per_message,
        }))
        .unwrap(),
    )
    .unwrap();
    println!("golden: report written to {}", report_path.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use rusqlite::params;

    // ---- wilson lower bound ----

    #[test]
    fn wilson_lb_matches_verified_values() {
        for (correct, n, expected) in [
            (45u64, 50u64, 0.7858f64),
            (135, 150, 0.8415),
            (50, 50, 0.9289),
            (150, 150, 0.9755),
        ] {
            let got = wilson_lb(correct, n);
            assert!(
                (got - expected).abs() <= 0.001,
                "wilson_lb({correct},{n}) = {got}, expected {expected} ± 0.001"
            );
        }
    }

    #[test]
    fn wilson_lb_zero_samples_is_zero() {
        assert_eq!(wilson_lb(0, 0), 0.0);
    }

    // ---- labels parsing ----

    #[test]
    fn labels_parse_absent_null_and_value_semantics() {
        let labels = parse_labels(
            r#"[{"message_id": 7, "expect": {
                 "language": "en",
                 "salutation_name": null,
                 "topics": null
               }}]"#,
        )
        .unwrap();
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].message_id, 7);
        let expect = &labels[0].expect;
        assert_eq!(expect.language.as_deref(), Some("en"));
        assert_eq!(expect.salutation_name, Some(None), "null = must be null");
        assert_eq!(expect.signature_name, None, "absent = don't care");
        assert_eq!(expect.sender_class, None);
        assert_eq!(expect.topics, Some(None));
        assert_eq!(expect.transaction_kind, None);
    }

    #[test]
    fn labels_parse_values_and_default_expect() {
        let labels = parse_labels(
            r#"[{"message_id": 8, "expect": {
                 "topics": ["Physics", "radio"],
                 "signature_name": "Marie",
                 "transaction_kind": "bill"
               }},
               {"message_id": 9}]"#,
        )
        .unwrap();
        let expect = &labels[0].expect;
        assert_eq!(
            expect.topics,
            Some(Some(vec!["Physics".to_string(), "radio".to_string()]))
        );
        assert_eq!(expect.signature_name, Some(Some("Marie".to_string())));
        assert_eq!(expect.transaction_kind, Some(Some("bill".to_string())));
        assert_eq!(
            labels[1].expect.language, None,
            "expect defaults to all-don't-care"
        );
    }

    #[test]
    fn labels_reject_unknown_fields_and_bad_shapes() {
        assert!(parse_labels(r#"[{"message_id": 1, "expect": {"languagee": "en"}}]"#).is_err());
        assert!(parse_labels(r#"[{"expect": {"language": "en"}}]"#).is_err());
        assert!(parse_labels(r#"{"message_id": 1}"#).is_err());
    }

    // ---- grading ----

    fn synth_output() -> ExtractionOutput {
        ExtractionOutput {
            language: "en".to_string(),
            sender_class: "person".to_string(),
            salutation_name: Some("Marie Curie".to_string()),
            signature_name: None,
            topics: Some(vec!["Physics".to_string()]),
            transaction_kind: None,
        }
    }

    fn full_expect() -> Expect {
        Expect {
            language: Some("EN".to_string()),
            sender_class: Some("person".to_string()),
            salutation_name: Some(Some("marie curie".to_string())),
            signature_name: Some(None),
            topics: Some(Some(vec!["physics".to_string()])),
            transaction_kind: Some(None),
        }
    }

    #[test]
    fn grade_all_correct_including_normalized_variants() {
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&synth_output(), &full_expect(), &mut tally);
        assert!(verdicts.iter().all(|(_, v)| *v == Verdict::Correct));
        assert_eq!(tally.name_attempts, 2);
        assert_eq!(tally.name_correct, 2);
        assert_eq!(tally.fabrication_count, 0);
        assert_eq!(tally.missed_count, 0);
        for field in [
            tally.language.total,
            tally.sender_class.total,
            tally.topics.total,
            tally.transaction_kind.total,
        ] {
            assert_eq!(field, 1);
        }
    }

    #[test]
    fn grade_name_missed_model_abstained_label_has_value() {
        let mut output = synth_output();
        output.salutation_name = None;
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &full_expect(), &mut tally);
        assert_eq!(
            verdicts
                .iter()
                .find(|(f, _)| *f == "salutation_name")
                .unwrap()
                .1,
            Verdict::Missed
        );
        assert_eq!(
            tally.name_attempts, 2,
            "salutation and signature are both labeled"
        );
        assert_eq!(
            tally.name_correct, 1,
            "the untouched signature field still counts"
        );
        assert_eq!(tally.missed_count, 1);
        assert_eq!(tally.name_missed, 1);
        assert_eq!(tally.fabrication_count, 0, "a miss is not a fabrication");
    }

    #[test]
    fn grade_name_fabricated_model_answered_label_says_null() {
        let mut output = synth_output();
        output.signature_name = Some("Genghis Khan".to_string());
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &full_expect(), &mut tally);
        assert_eq!(
            verdicts
                .iter()
                .find(|(f, _)| *f == "signature_name")
                .unwrap()
                .1,
            Verdict::Fabricated
        );
        assert_eq!(tally.fabrication_count, 1);
        assert_eq!(tally.name_fabrications, 1);
        assert_eq!(tally.missed_count, 0);
    }

    #[test]
    fn grade_name_wrong_value_is_incorrect_not_fabrication() {
        let mut output = synth_output();
        output.salutation_name = Some("Marie Antoinette".to_string());
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &full_expect(), &mut tally);
        assert_eq!(
            verdicts
                .iter()
                .find(|(f, _)| *f == "salutation_name")
                .unwrap()
                .1,
            Verdict::Incorrect
        );
        assert_eq!(tally.name_attempts, 2);
        assert_eq!(tally.fabrication_count, 0);
        assert_eq!(tally.missed_count, 0);
    }

    #[test]
    fn grade_topics_set_match_ignores_order_case_and_duplicates() {
        let mut output = synth_output();
        output.topics = Some(vec!["RADIO".to_string(), " physics ".to_string()]);
        let mut expect = full_expect();
        expect.topics = Some(Some(vec!["Physics".to_string(), "radio".to_string()]));
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &expect, &mut tally);
        assert_eq!(
            verdicts.iter().find(|(f, _)| *f == "topics").unwrap().1,
            Verdict::Correct
        );
        assert_eq!(
            tally.topics,
            FieldTally {
                correct: 1,
                total: 1
            }
        );
    }

    #[test]
    fn grade_topics_null_value_mismatches_split_miss_and_fabrication() {
        let mut output = synth_output();
        output.topics = Some(vec!["invoice".to_string()]);
        let mut expect = full_expect();
        expect.topics = Some(Some(vec!["shipping".to_string()]));
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &expect, &mut tally);
        assert_eq!(
            verdicts.iter().find(|(f, _)| *f == "topics").unwrap().1,
            Verdict::Incorrect
        );

        let mut output = synth_output();
        output.topics = None;
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &expect, &mut tally);
        assert_eq!(
            verdicts.iter().find(|(f, _)| *f == "topics").unwrap().1,
            Verdict::Missed
        );
        assert_eq!(tally.missed_count, 1);

        let mut output = synth_output();
        output.topics = Some(vec!["invoice".to_string()]);
        let mut expect = full_expect();
        expect.topics = Some(None);
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &expect, &mut tally);
        assert_eq!(
            verdicts.iter().find(|(f, _)| *f == "topics").unwrap().1,
            Verdict::Fabricated
        );
        assert_eq!(tally.fabrication_count, 1);
    }

    #[test]
    fn grade_transaction_kind_and_language_exactness() {
        let mut output = synth_output();
        output.transaction_kind = Some("Bill".to_string());
        output.language = "fr".to_string();
        let mut expect = full_expect();
        expect.transaction_kind = Some(Some("bill".to_string()));
        expect.language = Some("en".to_string());
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &expect, &mut tally);
        assert_eq!(
            verdicts
                .iter()
                .find(|(f, _)| *f == "transaction_kind")
                .unwrap()
                .1,
            Verdict::Correct
        );
        assert_eq!(
            verdicts.iter().find(|(f, _)| *f == "language").unwrap().1,
            Verdict::Incorrect
        );

        let mut output = synth_output();
        output.transaction_kind = Some("bill".to_string());
        let mut expect = full_expect();
        expect.transaction_kind = Some(None);
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&output, &expect, &mut tally);
        assert_eq!(
            verdicts
                .iter()
                .find(|(f, _)| *f == "transaction_kind")
                .unwrap()
                .1,
            Verdict::Fabricated
        );
    }

    #[test]
    fn grade_absent_expect_fields_are_dont_care_and_untallied() {
        let mut tally = GoldenTally::default();
        let verdicts = grade_output(&synth_output(), &Expect::default(), &mut tally);
        assert!(verdicts.iter().all(|(_, v)| *v == Verdict::DontCare));
        assert_eq!(tally.name_attempts, 0);
        assert_eq!(tally.language.total, 0);
        assert_eq!(tally.topics.total, 0);
    }

    // ---- candidate selection over a scratch store ----

    /// mailbox kinds: 1 = inbox (received stratum), 2 = sent.
    fn seeded_store(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox'),
                    (2, 'imap://t/Sent', 'acct', 'Sent Messages', 'sent')",
            [],
        )
        .unwrap();
        (conn, dir)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_message(
        conn: &Connection,
        rowid: i64,
        mailbox: i64,
        message_id: i64,
        sender: &str,
        date_sent: i64,
    ) {
        conn.execute(
            "INSERT INTO messages
               (mail_rowid, mailbox_id, message_id, sender, subject, body_text,
                body_state, body_version, date_sent, deleted)
             VALUES (?1, ?2, ?3, ?4, 'Subject', 'Body line one.',
                'ready', 1, ?5, 0)",
            params![rowid, mailbox, message_id, sender, date_sent],
        )
        .unwrap();
    }

    fn ids(candidates: &[Candidate]) -> Vec<i64> {
        candidates.iter().map(|c| c.message_id).collect()
    }

    #[test]
    fn selection_stratifies_caps_per_sender_skips_labeled_and_orders_recent_first() {
        let (conn, dir) = seeded_store("golden-select");
        // Received stratum: a@x has four unlabeled (cap 3, newest kept),
        // 102 is labeled and must never surface; b@y has one; deleted
        // and pending rows never qualify.
        insert_message(&conn, 1, 1, 101, "a@x.test", 14);
        insert_message(&conn, 2, 1, 102, "a@x.test", 13); // labeled
        insert_message(&conn, 3, 1, 103, "a@x.test", 12);
        insert_message(&conn, 4, 1, 104, "a@x.test", 11); // 4th — cap drops
        insert_message(&conn, 12, 1, 112, "a@x.test", 15);
        insert_message(&conn, 5, 1, 105, "b@y.test", 9);
        conn.execute(
            "INSERT INTO messages
               (mail_rowid, mailbox_id, message_id, sender, body_state, deleted, date_sent)
             VALUES (6, 1, 106, 'c@z.test', 'ready', 1, 8),
                    (7, 1, 107, 'd@w.test', 'pending', 0, 7)",
            [],
        )
        .unwrap();
        // Sent stratum: me@x exactly at the cap, plus one other sender.
        insert_message(&conn, 8, 2, 108, "me@x.test", 13);
        insert_message(&conn, 9, 2, 109, "me@x.test", 10);
        insert_message(&conn, 10, 2, 110, "me@x.test", 6);
        insert_message(&conn, 11, 2, 111, "me2@x.test", 4);

        let picked =
            select_candidates(&conn, &[102], CANDIDATES_PER_STRATUM, MAX_PER_SENDER).unwrap();
        assert_eq!(
            ids(&picked),
            vec![108, 109, 110, 111, 112, 101, 103, 105],
            "sent stratum first, newest-first within each stratum, per-sender cap 3, \
             labeled/deleted/pending rows never picked"
        );
        assert!(picked
            .iter()
            .all(|c| c.kind == "sent" || c.message_id != 108));
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selection_respects_per_stratum_limit() {
        let (conn, dir) = seeded_store("golden-limit");
        for i in 0..5i64 {
            insert_message(&conn, i + 1, 1, 200 + i, "r@x.test", 100 + i);
            insert_message(&conn, i + 10, 2, 300 + i, "s@x.test", 100 + i);
        }
        let picked = select_candidates(&conn, &[], 2, MAX_PER_SENDER).unwrap();
        assert_eq!(ids(&picked), vec![304, 303, 204, 203]);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selection_dedupes_message_id_across_mailboxes() {
        let (conn, dir) = seeded_store("golden-dedupe");
        // One message_id filed in both an inbox and a sent mailbox:
        // each stratum's inner MAX(mail_rowid) keeps one copy per
        // stratum, and the final cross-stratum dedupe keeps the sent
        // copy only.
        insert_message(&conn, 20, 1, 400, "dup@x.test", 20);
        insert_message(&conn, 21, 2, 400, "dup@x.test", 20);
        let picked = select_candidates(&conn, &[], CANDIDATES_PER_STRATUM, MAX_PER_SENDER).unwrap();
        assert_eq!(ids(&picked), vec![400]);
        assert_eq!(picked[0].kind, "sent");
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selection_dedupes_duplicate_message_id_within_one_stratum() {
        let (conn, dir) = seeded_store("golden-dedupe-inbox");
        // Same message_id in two inbox mailboxes is impossible (one
        // mailbox row here), but a duplicate mailbox row of the same
        // message_id within the sent stratum must surface once: the
        // newest mail_rowid wins and does not burn two sender-cap
        // slots.
        insert_message(&conn, 30, 2, 500, "duo@x.test", 30);
        insert_message(&conn, 31, 2, 500, "duo@x.test", 29);
        insert_message(&conn, 32, 2, 501, "other@x.test", 28);
        let picked = select_candidates(&conn, &[], CANDIDATES_PER_STRATUM, 1).unwrap();
        // per_sender=1: duo@x keeps its single newest row, other@x its one row.
        assert_eq!(ids(&picked), vec![500, 501]);
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // ---- body preview ----

    #[test]
    fn body_preview_takes_three_nonempty_lines_truncated_to_200_chars() {
        let long = "x".repeat(300);
        let body = format!("\n   \nfirst\n\nsecond line\n{long}\nfifth\n");
        let preview = body_preview(&body);
        assert_eq!(preview.len(), 3);
        assert_eq!(preview[0], "first");
        assert_eq!(preview[1], "second line");
        assert_eq!(preview[2].chars().count(), 200);
    }
}
