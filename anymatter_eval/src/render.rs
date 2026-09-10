//! The render pipeline: world + frozen bodies -> realified `corpus.mbox`
//! + `manifest_eval.db`, with round-trip validation gating the freeze.

use crate::format::emit::{self, EmissionInputs, FrozenBody};
use crate::format::headers;
use crate::format::roundtrip;
use crate::format::threading::ThreadMap;
use crate::generate::stable_hash;
use crate::manifest::{self, ManifestMeta};
use crate::realify::{self, RealifyContext, Severity};
use crate::schema::{Email, OtpPlacement, World};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
    #[error("bodies directory: {0}")]
    Bodies(String),
    #[error("emission: {0}")]
    Emit(#[from] emit::EmitError),
    #[error("round-trip validation: {0}")]
    Roundtrip(String),
    #[error("manifest: {0}")]
    Manifest(#[from] manifest::ManifestError),
    #[error("cannot write {path}: {err}")]
    Write { path: PathBuf, err: std::io::Error },
}

pub struct RenderReport {
    pub email_count: usize,
    pub query_count: usize,
    pub mbox_path: PathBuf,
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
    let bodies =
        emit::load_bodies_dir(bodies_dir).map_err(|err| RenderError::Bodies(err.to_string()))?;
    let realified = degrade(world, &bodies, options.severity);
    let corpus = emit::emit(&EmissionInputs {
        world,
        bodies: realified,
        envelope_senders: BTreeMap::new(),
    })?;
    if let Err(failures) = roundtrip::validate(world, &corpus.messages) {
        return Err(RenderError::Roundtrip(format!("{failures:?}")));
    }
    if let Err(failures) = roundtrip::validate_structure(world, &corpus.messages) {
        return Err(RenderError::Roundtrip(format!("{failures:?}")));
    }
    let subjects: BTreeMap<String, String> = corpus
        .messages
        .iter()
        .map(|message| (message.email_id.clone(), message.subject.clone()))
        .collect();
    let meta = ManifestMeta {
        realifier_severity: Some(severity_label(options.severity).to_string()),
        bodies_vintage: Some("2".to_string()),
        mail_parser_version: Some("0.11.8".to_string()),
    };
    let manifest_path = out_dir.join("manifest_eval.db");
    if manifest_path.exists() {
        std::fs::remove_file(&manifest_path).map_err(|err| RenderError::Write {
            path: manifest_path.clone(),
            err,
        })?;
    }
    let written = manifest::write(world, &manifest_path, &subjects, meta)?;
    let mbox_path = out_dir.join("corpus.mbox");
    write_bytes_atomic(&mbox_path, &corpus.mbox)?;
    Ok(RenderReport {
        email_count: corpus.messages.len(),
        query_count: written.query_count,
        mbox_path,
        manifest_path,
    })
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
/// forms, canonical names, the canonical values in force for this
/// email, and a body-placed OTP code.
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
            if let Some(latest) = applicable.last() {
                protected.push(latest.value.clone());
            }
        }
    }
    if let Some(otp) = &email.otp {
        if otp.placement == OtpPlacement::Body {
            protected.push(headers::mint_otp(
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
