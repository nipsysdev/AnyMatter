pub mod calibration;
pub mod cast;
pub mod coverage;
pub mod evidence;
pub mod html;
pub mod ids;
pub mod matters;
pub mod meta_checks;
pub mod queries;
pub mod temporal;
pub mod threads;

use crate::schema::{Email, Event, Matter, Organization, Persona, Thread, World};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warn,
}

impl Severity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warn => "warn",
        }
    }
}

/// One named, targeted finding. The check id and cause-bearing message are
/// the contract for the repair loop: fixes are applied against the named
/// target, never by regenerating the whole world.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub check: &'static str,
    pub target: String,
    pub message: String,
}

pub fn error(check: &'static str, target: impl Into<String>, message: String) -> Finding {
    Finding {
        severity: Severity::Error,
        check,
        target: target.into(),
        message,
    }
}

pub fn warn(check: &'static str, target: impl Into<String>, message: String) -> Finding {
    Finding {
        severity: Severity::Warn,
        check,
        target: target.into(),
        message,
    }
}

/// Prebuilt indexes over the world; every check takes the context so
/// lookups stay O(1) and checks stay pure.
pub struct Ctx<'a> {
    pub world: &'a World,
    pub people: HashMap<&'a str, &'a crate::schema::Person>,
    pub orgs: HashMap<&'a str, &'a Organization>,
    pub personas: HashMap<&'a str, &'a Persona>,
    pub events: HashMap<&'a str, &'a Event>,
    pub matters: HashMap<&'a str, &'a Matter>,
    pub threads: HashMap<&'a str, &'a Thread>,
    pub emails: HashMap<&'a str, &'a Email>,
}

impl<'a> Ctx<'a> {
    pub fn new(world: &'a World) -> Self {
        Ctx {
            world,
            people: world
                .cast
                .people
                .iter()
                .map(|p| (p.id.as_str(), p))
                .collect(),
            orgs: world
                .cast
                .organizations
                .iter()
                .map(|o| (o.id.as_str(), o))
                .collect(),
            personas: world.personas.iter().map(|p| (p.id.as_str(), p)).collect(),
            events: world
                .timeline
                .events
                .iter()
                .map(|e| (e.id.as_str(), e))
                .collect(),
            matters: world.matters.iter().map(|m| (m.id.as_str(), m)).collect(),
            threads: world.threads.iter().map(|t| (t.id.as_str(), t)).collect(),
            emails: world.emails.iter().map(|e| (e.id.as_str(), e)).collect(),
        }
    }

    /// Position of an email within its thread (0 = root), or None when the
    /// thread does not list the email.
    pub fn thread_position(&self, email_id: &str) -> Option<usize> {
        let email = self.emails.get(email_id)?;
        let thread = self.threads.get(email.thread.as_str())?;
        thread.emails.iter().position(|e| e == email_id)
    }
}

/// Run every check group in fixed order. Findings are appended in check
/// order so output is deterministic for the same world file.
pub fn run(world: &World) -> Vec<Finding> {
    let ctx = Ctx::new(world);
    let mut findings = Vec::new();
    findings.extend(ids::check(&ctx));
    findings.extend(cast::check(&ctx));
    findings.extend(threads::check(&ctx));
    findings.extend(temporal::check(&ctx));
    findings.extend(matters::check(&ctx));
    findings.extend(queries::check(&ctx));
    findings.extend(evidence::check(&ctx));
    findings.extend(calibration::check(&ctx));
    findings.extend(coverage::check(&ctx));
    findings.extend(meta_checks::check(&ctx));
    findings.extend(html::check(&ctx));
    findings
}

pub fn has_errors(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::Error)
}
