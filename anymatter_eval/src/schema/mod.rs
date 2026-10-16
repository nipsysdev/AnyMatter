pub mod cast;
pub mod coverage;
pub mod emails;
pub mod html;
pub mod matters;
pub mod meta;
pub mod personas;
pub mod query;
pub mod style;
pub mod threads;
pub mod timeline;
pub mod zone;

pub use cast::{Alias, AliasKind, Canonical, Cast, Organization, Person};
pub use coverage::{Coverage, StressCase};
pub use emails::{
    Attachment, CalendarMethod, DsnFacts, Email, EmailClass, Evidence, Flags, Language, OtpFormat,
    OtpPlacement, OtpShape, Participant, StyleSlot, TypedValue, ValueAt, ValueRef, ValueTable,
};
pub use html::{HtmlFamily, HtmlMode, HtmlShape, HtmlShapeCharset};
pub use matters::{EvidenceProfile, Matter, MatterEmail};
pub use meta::{Calibration, Meta, PerClassFloor, Range, Span};
pub use personas::{Persona, Relationship};
pub use query::{Difficulty, Lookup, LookupStep, ProjectField, Query, TieBreak, TieBreakRule};
pub use style::Style;
pub use threads::{StructureEdge, Thread, ThreadKind};
pub use timeline::{Event, Timeline};
pub use zone::ZoneId;

/// The complete ground truth of a fictional email universe. Everything
/// downstream (email generation, RFC 5322 formatting, the eval manifest)
/// derives from this structure alone.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct World {
    pub meta: Meta,
    pub cast: Cast,
    pub personas: Vec<Persona>,
    pub timeline: Timeline,
    pub matters: Vec<Matter>,
    pub threads: Vec<Thread>,
    pub emails: Vec<Email>,
    #[serde(default)]
    pub value_tables: Vec<ValueTable>,
    pub style: Style,
    pub queries: Vec<Query>,
    pub coverage: Coverage,
}

impl World {
    /// The inbox owner: the first cast person. The skeleton resolves
    /// the roster's `inbox_owner` into that slot, and the templated
    /// queries already treat `people.first()` as the owner — this is
    /// the one place the convention is named.
    pub fn owner_person_id(&self) -> Option<&str> {
        self.cast.people.first().map(|person| person.id.as_str())
    }
}
