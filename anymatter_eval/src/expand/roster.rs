use super::skeleton;
use super::{ExpandError, Expander};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

// Naming-call output: the roster. Naming only — no ids, no counts, no
// dates.

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Roster {
    pub scenario_title: String,
    pub studio_name: String,
    pub inbox_owner: String,
    pub people: Vec<PersonHint>,
    pub organizations: Vec<OrgHint>,
    pub matters: Vec<MatterHint>,
    pub events: Vec<EventHint>,
    /// Closed set: chain, fork, broken, collision, french, ooo,
    /// list_post, recent_service, recent_person. `chain` is required;
    /// the calibration-dependent structures (dsn bounces, spam trio,
    /// esp receipts, revive pairs) mint unconditionally and carry no
    /// tag.
    #[serde(default)]
    pub stress: Vec<String>,
    pub target_emails: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PersonHint {
    pub name: String,
    /// studio | client | vendor | oneoff
    pub kind: String,
    /// Organization NAME this person belongs to, if any.
    #[serde(default)]
    pub at_org: Option<String>,
    /// en | fr
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub trap: bool,
    /// Name of the distinct person sharing this display name.
    #[serde(default)]
    pub collision_with: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OrgHint {
    pub name: String,
    pub domain: String,
    /// bank | saas | newsletter | list | school | client | vendor |
    /// signage | fintech. The last two are story-planted kinds (corpus
    /// spec §5): their mail mints in the skeleton plantings pass, not
    /// the generic service-purpose loop.
    pub kind: String,
    #[serde(default = "default_language")]
    pub language: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MatterHint {
    pub name: String,
    /// Client organization NAME.
    pub client: String,
    /// Person NAMES involved from the studio side.
    #[serde(default)]
    pub people: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EventHint {
    pub description: String,
    /// "YYYY-MM"; code assigns the exact day.
    pub month: String,
    /// Value key this event changes, if any (e.g. "deadline").
    #[serde(default)]
    pub changes: Option<String>,
}

fn default_language() -> String {
    "en".to_string()
}

impl<'a> Expander<'a> {
    pub(super) fn stage_roster(&self, outline: &str) -> Result<Roster, ExpandError> {
        let system = r#"You turn a fictional email-universe outline into a NAMING roster. You name entities; you never invent structure. Return JSON only:

{"scenario_title": str, "studio_name": str, "inbox_owner": str (person name), "people": [{"name": str, "kind": "studio"|"client"|"vendor"|"oneoff", "at_org": str|null (organization NAME), "language": "en"|"fr", "trap": bool, "collision_with": str|null (name of the person sharing this exact display name)}], "organizations": [{"name": str, "domain": str ending in ".example" (e.g. northlightstudio.example — reserved TLD only, never .com/.ca/.io), "kind": "bank"|"saas"|"newsletter"|"list"|"school"|"client"|"vendor", "language": "en"|"fr"}], "matters": [{"name": str, "client": str (org name), "people": [studio person names]}], "events": [{"description": str, "month": "YYYY-MM", "changes": str|null (value key like "deadline")}], "stress": subset of ["chain","fork","broken","collision","french","ooo","list_post","recent_service","recent_person"], "target_emails": int}

Rules: 12-30 people, 5-12 organizations, 3-6 matters, 4-10 events. Every person has a DISTINCT name; every organization gets a DISTINCT domain and a distinct name (the studio and its clients never share a domain). Every organization domain ends in ".example" or ".test" — reserved TLDs only, so the synthetic world can never collide with a real registration. Trap people get trap: true (they appear in others' mail, never as correspondents in matters). A collision pair is two people entries with the same name and mutual collision_with. target_emails: 90-140. Use the outline's stated numbers where given."#;
        let user = format!("Outline:\n{outline}");
        let mut last = String::new();
        for _ in 0..3 {
            let raw = self
                .client
                .complete_json(system, &user, 0.3, false)
                .map_err(ExpandError::Model)?;
            match serde_json::from_str::<Roster>(&raw) {
                Ok(roster) => {
                    let errors = validate_roster(&roster);
                    if errors.is_empty() {
                        return Ok(roster);
                    }
                    last = errors.join("; ");
                    std::fs::write(self.out_dir.join("roster-failed.json"), &raw).ok();
                }
                Err(err) => {
                    last = err.to_string();
                    std::fs::write(self.out_dir.join("roster-failed.json"), &raw).ok();
                }
            }
        }
        Err(ExpandError::Stage {
            stage: "roster",
            detail: format!("never valid after retries: {last}"),
        })
    }
}

/// A domain the model may draw: RFC 2606/6761 reserved space, which
/// can never be registered, mirroring the exemplar pack's allowlist.
fn reserved_domain(domain: &str) -> bool {
    let d = domain.trim().to_ascii_lowercase();
    d.ends_with(".example")
        || d.ends_with(".test")
        || d.ends_with(".invalid")
        || d == "example.com"
        || d == "example.net"
        || d == "example.org"
        || d == "example.edu"
        || d.ends_with(".example.com")
        || d.ends_with(".example.net")
        || d.ends_with(".example.org")
        || d.ends_with(".example.edu")
}

/// A model-minted domain must be hostname-shaped before it can ride
/// into trace headers: lowercase letters, digits, dots, and hyphens
/// only. Anything else (spaces, '@', newlines, uppercase) is refused
/// so it can never surface inside a Received or Delivered-To line.
fn hostname_safe(domain: &str) -> bool {
    !domain.is_empty()
        && domain
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

/// Roster sanity: the naming call owns uniqueness, so duplicate names
/// fail HERE with a clean retry — anchored fills cannot repair them
/// (the context demands the exact name while the census demands a
/// distinct one). A duplicate name is legal only as a mutual collision
/// pair; everything else (people, org names, domains) must be distinct.
pub fn validate_roster(roster: &Roster) -> Vec<String> {
    let mut errors = Vec::new();
    let mut name_owners: HashMap<&str, Vec<&PersonHint>> = HashMap::new();
    for person in &roster.people {
        name_owners
            .entry(person.name.as_str())
            .or_default()
            .push(person);
    }
    for (name, owners) in &name_owners {
        // The skeleton treats a name as a collision pair when exactly
        // two owners exist and either side declares the twin; only then
        // is the duplicate legal.
        if owners.len() == 2
            && owners
                .iter()
                .any(|owner| owner.collision_with.as_deref() == Some(name))
        {
            continue;
        }
        if owners.len() > 1 {
            errors.push(format!(
                "name {name:?} appears {} times; duplicates are only legal as a collision pair",
                owners.len()
            ));
        }
    }
    let mut org_names: HashSet<&str> = HashSet::new();
    let mut domains: HashSet<&str> = HashSet::new();
    for org in &roster.organizations {
        if !org_names.insert(org.name.as_str()) {
            errors.push(format!("duplicate organization name {:?}", org.name));
        }
        if !domains.insert(org.domain.as_str()) {
            errors.push(format!("duplicate domain {:?}", org.domain));
        }
        if !hostname_safe(&org.domain) {
            errors.push(format!(
                "org {:?} domain {:?} is not hostname-shaped — only lowercase \
                 [a-z0-9.-] may ride into addresses and trace headers",
                org.name, org.domain
            ));
        } else if !reserved_domain(&org.domain) {
            errors.push(format!(
                "org {:?} domain {:?} is not reserved — synthetic worlds use .example/.test \
                 suffixes (or example.com/net/org) so they can never collide with a real \
                 registration",
                org.name, org.domain
            ));
        }
    }
    if !roster.people.iter().any(|p| p.name == roster.inbox_owner) {
        errors.push(format!(
            "inbox owner {:?} is not among the people",
            roster.inbox_owner
        ));
    }
    if roster.target_emails < 40 || roster.target_emails > 500 {
        errors.push(format!(
            "target_emails {} outside 40-500",
            roster.target_emails
        ));
    }
    for event in &roster.events {
        if !skeleton::event_month_in_window(&event.month) {
            errors.push(format!(
                "event month {:?} outside 2000-01..=2100-12",
                event.month
            ));
        }
    }
    // The closed set is enforced: unknown tags mean the wire contract
    // and the generator disagree, which fails loudly here instead of
    // silently at the richness floor.
    const LEGAL_STRESS: &[&str] = &[
        "chain",
        "fork",
        "broken",
        "collision",
        "french",
        "ooo",
        "list_post",
        "recent_service",
        "recent_person",
    ];
    if let Some(unknown) = roster
        .stress
        .iter()
        .find(|s| !LEGAL_STRESS.contains(&s.as_str()))
    {
        errors.push(format!(
            "unknown stress tag {unknown:?} — legal set: {}",
            LEGAL_STRESS.join(", ")
        ));
    }
    if !roster.stress.iter().any(|s| s == "chain") {
        errors.push(
            "stress 'chain' is required — value-history queries read chain-minted value \
             tables (authoring.md: stress switches)"
                .to_string(),
        );
    }
    // Stress cases need cast features the skeleton cannot invent: a
    // name-collision pair and a mailing-list org come from the roster
    // or the case silently vanishes.
    if roster.stress.iter().any(|s| s == "collision")
        && !roster.people.iter().any(|p| p.collision_with.is_some())
    {
        errors.push("stress 'collision' needs a collision_with pair in people".to_string());
    }
    if roster.stress.iter().any(|s| s == "list_post")
        && !roster.organizations.iter().any(|o| o.kind == "list")
    {
        errors.push("stress 'list_post' needs a list-kind organization".to_string());
    }
    errors
}
