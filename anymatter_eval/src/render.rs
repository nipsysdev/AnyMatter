//! The render pipeline: world + frozen bodies -> realified
//! `corpus.mbox` + `sent.mbox` + `manifest_eval.db`, with the HTML
//! fairness door and round-trip validation gating the freeze.

use crate::format::emit::{self, EmissionInputs, FrozenBody};
use crate::format::roundtrip;
use crate::format::threading::ThreadMap;
use crate::generate::compile::mint_otp;
use crate::generate::{bare_month_day_forms, prose_dates, stable_hash, GENERATOR_VINTAGE};
use crate::lint;
use crate::manifest::{self, ManifestError, ManifestMeta};
use crate::realify::{self, RealifyContext, Severity};
use crate::schema::{Email, OtpPlacement, World};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Mirrors the `mail-parser = "=0.11.8"` pin in Cargo.toml — bump the
/// pin and this string together or every frozen manifest carries a
/// stale parser version.
const MAIL_PARSER_VERSION: &str = "0.11.8";

pub struct RenderOptions {
    pub severity: Severity,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            severity: Severity::Moderate,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("world has {0} lint errors; fix the world before freezing artifacts from it")]
    Lint(usize),
    #[error("bodies directory: {0}")]
    Bodies(#[source] std::io::Error),
    #[error("emission: {0}")]
    Emit(#[from] emit::EmitError),
    #[error("round-trip validation:\n{0}")]
    Roundtrip(String),
    #[error("html fairness door:\n{0}")]
    Door(String),
    #[error("manifest: {0}")]
    Manifest(#[from] manifest::ManifestError),
    #[error("cannot write {path}: {err}")]
    Write { path: PathBuf, err: std::io::Error },
}

pub struct RenderReport {
    pub email_count: usize,
    pub query_count: usize,
    pub mbox_path: PathBuf,
    pub sent_mbox_path: PathBuf,
    pub manifest_path: PathBuf,
}

pub fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::None => "none",
        Severity::Light => "light",
        Severity::Moderate => "moderate",
        Severity::Heavy => "heavy",
    }
}

/// The freeze gate over a rendered corpus: the HTML fairness door.
/// The door scopes itself to the html-only mails; a failure is a
/// template bug, so the freeze is blocked with the mail and fact
/// named — surfaced as an error, before any artifact is written.
pub fn door_gate(world: &World, corpus: &emit::EmittedCorpus) -> Result<(), RenderError> {
    let failures = crate::doorcheck::door_check(world, corpus);
    if failures.is_empty() {
        return Ok(());
    }
    let detail = failures
        .iter()
        .map(|failure| failure.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    Err(RenderError::Door(detail))
}

pub fn severity_from_label(label: &str) -> Option<Severity> {
    match label {
        "none" => Some(Severity::None),
        "light" => Some(Severity::Light),
        "moderate" => Some(Severity::Moderate),
        "heavy" => Some(Severity::Heavy),
        _ => None,
    }
}

pub fn render(
    world: &World,
    bodies_dir: &Path,
    out_dir: &Path,
    options: &RenderOptions,
) -> Result<RenderReport, RenderError> {
    let findings = lint::run(world);
    if lint::has_errors(&findings) {
        let errors = findings
            .iter()
            .filter(|finding| finding.severity == lint::Severity::Error)
            .count();
        return Err(RenderError::Lint(errors));
    }
    std::fs::create_dir_all(out_dir).map_err(|err| RenderError::Write {
        path: out_dir.to_owned(),
        err,
    })?;
    let bodies = emit::load_bodies_dir(bodies_dir).map_err(RenderError::Bodies)?;
    let realified = degrade(world, &bodies, options.severity);
    // The per-mail HTML shapes dress the REALIFIED text: the
    // alternative's plain part and the html's embedded text must be
    // the same bytes the wire carries.
    let shape_overrides = crate::format::selection::shape_overrides(world, &realified);
    let corpus = emit::emit(&EmissionInputs {
        world,
        bodies: realified,
        envelope_senders: BTreeMap::new(),
        shape_overrides,
    })?;
    door_gate(world, &corpus)?;
    if let Err(failures) = roundtrip::validate(world, &corpus.messages) {
        let detail = failures
            .iter()
            .map(|failure| format!("- {}: {}", failure.email_id, failure.detail))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(RenderError::Roundtrip(detail));
    }
    if let Err(failures) = roundtrip::validate_structure(world, &corpus.messages) {
        let detail = failures
            .iter()
            .map(|failure| format!("- {}: {}", failure.email_id, failure.detail))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(RenderError::Roundtrip(detail));
    }
    if let Err(detail) = roundtrip::validate_mbox_roundtrip(&corpus) {
        return Err(RenderError::Roundtrip(detail));
    }
    let subjects: BTreeMap<String, String> = corpus
        .messages
        .iter()
        .map(|message| (message.email_id.clone(), message.subject.clone()))
        .collect();
    let meta = ManifestMeta {
        realifier_severity: Some(severity_label(options.severity).to_string()),
        bodies_vintage: Some(GENERATOR_VINTAGE.to_string()),
        mail_parser_version: Some(MAIL_PARSER_VERSION.to_string()),
    };
    // The manifest scans the frozen envelope text, not the realified
    // variant: quote blocks and typo debris are render-time transforms,
    // and a quote attribution naming the parent sender would masquerade
    // as a greeting. Participant surfaces are typo-protected, so the
    // regions survive realification verbatim.
    let manifest_bodies = emit::composed_bodies(&bodies);
    let manifest_path = out_dir.join("manifest_eval.db");
    if manifest_path.exists() {
        std::fs::remove_file(&manifest_path).map_err(|err| RenderError::Write {
            path: manifest_path.clone(),
            err,
        })?;
    }
    let written = manifest::write(world, &manifest_path, &subjects, &manifest_bodies, meta)?;
    stamp_observed_as_of(&manifest_path, world)?;
    let mbox_path = out_dir.join("corpus.mbox");
    write_bytes_atomic(&mbox_path, &corpus.mbox)?;
    let sent_mbox_path = out_dir.join("sent.mbox");
    write_bytes_atomic(&sent_mbox_path, &corpus.sent_mbox)?;
    Ok(RenderReport {
        email_count: corpus.messages.len(),
        query_count: written.query_count,
        mbox_path,
        sent_mbox_path,
        manifest_path,
    })
}

/// The corpus's observation date: the day after the newest email's
/// instant, at UTC midnight — derived from corpus content alone, never
/// the wall clock. Pinned-clock consumers (the eval client, the
/// livecheck corpus battery) read it from the manifest's
/// `observed_as_of` meta row instead of memorizing a date.
fn observed_as_of(world: &World) -> Option<String> {
    let newest = world.emails.iter().map(|email| email.date).max()?;
    Some(utc_midnight_after(newest))
}

fn utc_midnight_after(instant: chrono::DateTime<chrono::Utc>) -> String {
    let next_day = instant
        .naive_utc()
        .date()
        .succ_opt()
        .expect("chrono dates always have a successor day");
    format!("{}T00:00:00Z", next_day.format("%Y-%m-%d"))
}

/// Append the `observed_as_of` meta row to a freshly written manifest.
/// Kept beside the mbox writes so the row is part of the same freeze
/// the other artifacts come from.
fn stamp_observed_as_of(manifest_path: &Path, world: &World) -> Result<(), RenderError> {
    let Some(observed) = observed_as_of(world) else {
        return Ok(());
    };
    let conn = rusqlite::Connection::open(manifest_path).map_err(ManifestError::Db)?;
    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('observed_as_of', ?1)",
        rusqlite::params![observed],
    )
    .map_err(ManifestError::Db)?;
    Ok(())
}

/// Realify every body, threading parents' final text into children so
/// quote chains nest. Quoting happens even on `omit_references` edges:
/// a human replies to the parent regardless of later header loss, so
/// broken threading leaves the quote intact while the headers go
/// missing — that is the trap. Severity `None` is a full passthrough:
/// the frozen envelopes reach emission untouched.
fn degrade(
    world: &World,
    bodies: &BTreeMap<String, FrozenBody>,
    severity: Severity,
) -> BTreeMap<String, FrozenBody> {
    let thread_map = ThreadMap::new(world);
    let mut parent_text: BTreeMap<String, String> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for email in &world.emails {
        let Some(frozen) = bodies.get(&email.id) else {
            continue;
        };
        let degraded = if severity == Severity::None {
            frozen.clone()
        } else {
            let parent = thread_map
                .edge(&email.id)
                .and_then(|edge| thread_map.email(&edge.parent))
                .and_then(|parent| {
                    parent_text
                        .get(&parent.id)
                        .map(|text| (parent, text.clone()))
                });
            let parent_alias = parent
                .as_ref()
                .map(|(parent, _)| parent.sender.alias.clone());
            let context = RealifyContext {
                parent_body: parent.as_ref().map(|(_, text)| text.as_str()),
                parent_alias: parent_alias.as_deref(),
                parent_date: parent.as_ref().map(|(parent, _)| parent.date),
                style: &email.style_slot,
                severity,
                seed: stable_hash(&[world.meta.scenario_id.as_str(), &email.id, "realify"]),
                protected: protected_strings(world, email),
                signature: frozen.signature.as_deref(),
            };
            let body = realify::realify(&frozen.body, &context);
            FrozenBody {
                subject: frozen.subject.clone(),
                body,
                signature: None,
            }
        };
        parent_text.insert(email.id.clone(), degraded.body.clone());
        out.insert(email.id.clone(), degraded);
    }
    out
}

/// Everything typo injection must never touch: participant surface
/// forms, canonical names, mention surfaces (trap queries score on
/// them), the canonical values in force for this email in every prose
/// form the generator's anchor rule accepts, and a body-placed OTP
/// code.
fn protected_strings(world: &World, email: &Email) -> Vec<String> {
    let mut protected: Vec<String> = Vec::new();
    let mut push_participant = |alias: &str| {
        if !alias.is_empty() {
            protected.push(alias.to_string());
        }
    };
    push_participant(&email.sender.alias);
    for participant in email.to.iter().chain(email.cc.iter()) {
        push_participant(&participant.alias);
    }
    if let Some(reply_to) = &email.reply_to {
        push_participant(&reply_to.alias);
    }
    for participant in std::iter::once(&email.sender)
        .chain(email.to.iter())
        .chain(email.cc.iter())
    {
        if let Some(person_id) = &participant.person {
            if let Some(person) = world.cast.people.iter().find(|p| &p.id == person_id) {
                protected.push(person.canonical.name.clone());
                // The gold region scan also mints rows from a bare
                // given-name hit, so the wire text must never typo one.
                if let Some(given) = crate::manifest::given_name_of(&person.canonical.name) {
                    protected.push(given.to_string());
                }
            }
        }
    }
    for mention_id in &email.mentions {
        if let Some(person) = world.cast.people.iter().find(|p| p.id == *mention_id) {
            protected.push(person.canonical.name.clone());
            for alias in &person.aliases {
                protected.push(alias.form.clone());
            }
        } else if let Some(org) = world
            .cast
            .organizations
            .iter()
            .find(|o| o.id == *mention_id)
        {
            protected.push(org.name.clone());
            for alias in &org.aliases {
                protected.push(alias.form.clone());
            }
        }
    }
    for value_ref in &email.value_refs {
        if let Some(table) = world
            .value_tables
            .iter()
            .find(|table| table.thread == value_ref.thread && table.key == value_ref.key)
        {
            let mut applicable: Vec<&crate::schema::ValueAt> = table
                .positions
                .iter()
                .filter(|at| at.position <= value_ref.position)
                .collect();
            applicable.sort_by_key(|at| at.position);
            let Some(latest) = applicable.last() else {
                continue;
            };
            // Bodies render prose dates, not the ISO table value, so
            // every accepted prose form needs the same protection.
            let canonical = latest.value.canonical();
            protected.push(canonical.clone());
            if let Ok(date) = chrono::NaiveDate::parse_from_str(&canonical, "%Y-%m-%d") {
                protected.extend(prose_dates(date));
                protected.extend(bare_month_day_forms(date));
            }
        }
    }
    if let Some(otp) = &email.otp {
        if otp.placement == OtpPlacement::Body {
            protected.push(mint_otp(
                world.meta.scenario_id.as_str(),
                &email.id,
                otp.format,
            ));
        }
    }
    protected
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), RenderError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| RenderError::Write {
            path: parent.to_owned(),
            err,
        })?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, bytes)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|err| RenderError::Write {
            path: path.to_owned(),
            err,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A participant's bare given name is protected from realify
    /// typos: the gold region scan mints rows from "Hi Sarah," so the
    /// wire text must never corrupt one.
    #[test]
    fn given_names_are_typo_protected() {
        let world = crate::parse_world(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/minimal.yaml"
        )))
        .expect("minimal fixture parses");
        let email = world
            .emails
            .iter()
            .find(|email| {
                email.sender.person.as_deref() == Some("P01")
                    || email.to.iter().any(|p| p.person.as_deref() == Some("P01"))
            })
            .expect("an email with Sarah as participant");
        let protected = protected_strings(&world, email);
        assert!(
            protected.iter().any(|s| s == "Sarah"),
            "given name protected: {protected:?}"
        );
    }

    /// The observation-date law on literal instants: always the next
    /// UTC day's midnight, whatever the time of day — crossing month,
    /// year, and leap-day boundaries included.
    #[test]
    fn utc_midnight_after_is_next_day_at_midnight() {
        let instant = |s: &str| s.parse::<chrono::DateTime<chrono::Utc>>().unwrap();
        assert_eq!(
            utc_midnight_after(instant("2026-03-12T23:59:59Z")),
            "2026-03-13T00:00:00Z"
        );
        assert_eq!(
            utc_midnight_after(instant("2026-03-12T00:00:00Z")),
            "2026-03-13T00:00:00Z",
            "a midnight instant still lands on the next day"
        );
        assert_eq!(
            utc_midnight_after(instant("2024-02-28T13:37:00Z")),
            "2024-02-29T00:00:00Z",
            "leap day"
        );
        assert_eq!(
            utc_midnight_after(instant("2024-12-31T09:00:00Z")),
            "2025-01-01T00:00:00Z",
            "year boundary"
        );
    }

    /// The world wiring: the newest email's instant feeds the law, and
    /// an email-less world observes nothing.
    #[test]
    fn observed_as_of_keys_on_the_newest_email() {
        let world = crate::parse_world(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/minimal.yaml"
        )))
        .expect("minimal fixture parses");
        let newest = world.emails.iter().map(|email| email.date).max().unwrap();
        assert_eq!(
            observed_as_of(&world),
            Some(utc_midnight_after(newest)),
            "derived from the fixture's newest email"
        );
        assert_eq!(
            observed_as_of(&crate::schema::World {
                emails: Vec::new(),
                ..world.clone()
            }),
            None,
            "no emails, no observation date"
        );
    }
}
