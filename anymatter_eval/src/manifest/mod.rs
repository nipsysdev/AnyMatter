//! Ground-truth SQLite manifest: world file -> `manifest_eval.db`.
//! Answers about the world, derived from these tables — never the
//! expected shape of AnyMatter's own database.
//!
//! Subjects: the world pins subjects only where collisions demand it;
//! every other email takes its subject from `subjects` (envelope
//! subjects supplied by the render stage) or, absent an entry, from the
//! visible `[unrendered:{email_id}]` placeholder, so a manifest written
//! from the world alone cannot pass as a finished artifact.
//!
//! Bodies: the greeting/sign-off mention surfaces are scanned out of
//! `bodies` (the frozen envelope text supplied by the render stage), so
//! the key reflects what each mail's text actually says; a world email
//! without body text fails the write, and a role account's bare first
//! token never becomes gold — the write fails loudly instead.

mod answers;
mod tables;

pub use answers::answer_json;
pub(crate) use tables::{body_mention_rows, resolved_value, text_names_entity};
pub use tables::{given_name_of, DDL};

use crate::lookup::LookupError;
use crate::schema::World;
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Render-stage metadata stamped into `meta` on top of the fixed rows
/// (scenario_id, world_hash, schema_version, generator).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManifestMeta {
    pub realifier_severity: Option<String>,
    pub bodies_vintage: Option<String>,
    pub mail_parser_version: Option<String>,
}

/// Summary of a written manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub path: PathBuf,
    pub world_hash: String,
    pub email_count: usize,
    pub query_count: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("refusing to write into {0}: the database already has tables; delete it first")]
    TargetNotEmpty(PathBuf),
    #[error("sqlite: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{email_id}: {detail}")]
    EmailProjection { email_id: String, detail: String },
    #[error("no frozen body for email {0}")]
    MissingBody(String),
    #[error("frozen body for unknown email {0} — wrong bodies directory?")]
    ExtraBody(String),
    #[error("address '{0}' belongs to more than one entity")]
    SharedAddress(String),
    #[error("dangling {what} '{id}' in the world's matter, alias, value, or mention links")]
    Dangling { what: &'static str, id: String },
    #[error("query {query_id} failed at step {step}: {cause}")]
    Derivation {
        query_id: String,
        step: String,
        cause: LookupError,
    },
    #[error("query {query_id}: expected a refusal but the lookup resolved")]
    RefusalExpected { query_id: String },
    #[error("query {query_id}: resolved trap entity {entity} without expected_refusal")]
    TrapWithoutRefusal { query_id: String, entity: String },
    #[error("answer_shape key '{0}' is missing from the projected fields")]
    ShapeKey(String),
    #[error(
        "given-name form '{given}' of {entity} ('{name}') would mint mention gold, \
         but the account is a oneoff role account — it never corresponds as a human; \
         rename the account or keep its bare first token out of greeting/sign-off text"
    )]
    RoleAccountGivenName {
        entity: String,
        name: String,
        given: String,
    },
}

/// Create a fresh single-file SQLite manifest at `out_path` and derive
/// the `answers` table by executing every query's lookup against these
/// tables via SQL. Fails if the file already holds tables (callers
/// delete first), and fails loudly — naming the query and step — when
/// any lookup does not resolve.
///
/// `bodies` carries each email's composed body text (the frozen
/// envelope body with its signature merged, exactly as
/// `format::emit::compose_body` builds it); the `email_mentions`
/// greeting/sign-off surfaces are scanned out of that text, so the
/// map's key set must equal the world's email ids exactly — a
/// missing or blank body fails the write rather than silently
/// yielding no rows, and an unexpected extra key means the wrong
/// bodies directory was passed.
pub fn write(
    world: &World,
    out_path: &Path,
    subjects: &BTreeMap<String, String>,
    bodies: &BTreeMap<String, String>,
    meta: ManifestMeta,
) -> Result<Manifest, ManifestError> {
    if let Some(extra) = bodies
        .keys()
        .find(|id| !world.emails.iter().any(|email| &email.id == *id))
    {
        return Err(ManifestError::ExtraBody(extra.clone()));
    }
    let world_hash = stable_world_hash(world)?;
    let mut conn = Connection::open(out_path)?;
    ensure_fresh(&conn, out_path)?;
    // Rollback journal, never WAL: a frozen artifact must stay a single
    // file with no -wal/-shm sidecars. The pragma returns the new mode,
    // so it is set before the transaction opens (journal mode cannot
    // change inside one).
    let _: String = conn.query_row("PRAGMA journal_mode = delete", [], |row| row.get(0))?;
    let tx = conn.transaction()?;
    tables::create(&tx)?;
    let fill = tables::fill(&tx, world, subjects, bodies, &meta, &world_hash)?;
    answers::derive_answers(&tx)?;
    tx.commit()?;
    Ok(Manifest {
        path: out_path.to_owned(),
        world_hash,
        email_count: fill.email_count,
        query_count: fill.query_count,
    })
}

fn ensure_fresh(conn: &Connection, path: &Path) -> Result<(), ManifestError> {
    let tables: i64 = conn.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    if tables > 0 {
        return Err(ManifestError::TargetNotEmpty(path.to_owned()));
    }
    Ok(())
}

/// Stable hash of the serialized world (serde JSON is deterministic:
/// fixed field order, sorted maps), via the crate's shared FNV-1a.
fn stable_world_hash(world: &World) -> Result<String, ManifestError> {
    let serialized = serde_json::to_string(world)?;
    Ok(format!(
        "{:016x}",
        crate::generate::stable_hash(&[&serialized])
    ))
}
