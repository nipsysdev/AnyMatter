use std::collections::BTreeMap;

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub id: String,
    pub question: String,
    pub lookup: Lookup,
    pub tie_break: TieBreak,
    /// Optional field->type map describing the expected answer shape for
    /// downstream scoring; keys must be a subset of the final project
    /// step's fields.
    #[serde(default)]
    pub answer_shape: Option<BTreeMap<String, String>>,
    /// The lookup names a trap entity: the correct behavior is to
    /// REFUSE the confident answer the lookup would tempt. Scorers
    /// treat extraction of the named entity as a false positive.
    #[serde(default)]
    pub expected_refusal: bool,
    /// Design-only authoring label for the question set. Never
    /// serialized into the manifest's queries table and never read by
    /// the scorer — it exists so the set's lookup/comprehension/
    /// inference mix is reviewable in the world file.
    #[serde(default)]
    pub difficulty: Option<Difficulty>,
    /// The locked drawer: a checkpoint-only question excluded from
    /// every default run and scored only when a run opts in with
    /// `--with-drawer`. Scoring itself is identical — the marker only
    /// gates inclusion, and a run record without drawer asks grades
    /// as if the drawer did not exist.
    #[serde(default)]
    pub drawer: bool,
}

/// The authoring-side skill a question exercises. See
/// [`Query::difficulty`]: annotation only, outside every grading path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Difficulty {
    Lookup,
    Comprehension,
    Inference,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    pub steps: Vec<LookupStep>,
}

/// Closed lookup DSL executed against the manifest at scoring time.
/// Internally tagged by `op`; the set is intentionally small so the
/// scorer can execute every step deterministically.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum LookupStep {
    ResolveAlias {
        form: String,
    },
    Project {
        fields: Vec<ProjectField>,
    },
    SenderOf {
        email: String,
    },
    EmailsOfMatter {
        matter: String,
    },
    ThreadsOfMatter {
        matter: String,
    },
    ValueAt {
        thread: String,
        key: String,
        position: usize,
    },
    Count,
    FirstByDate,
    /// Persons (never organizations) participating as sender or
    /// to-recipient in the matter's emails, deduped in corpus order.
    /// Yields a list of entities.
    PeopleOfMatter {
        matter: String,
    },
    /// The person's emails as sender or to-recipient, date-ordered.
    /// Yields a list of emails; countable via count.
    EmailsOfPerson {
        person: String,
    },
    /// Reduces a preceding email set to its most recent email (the
    /// mirror of first_by_date). Yields a single email.
    LatestByDate,
    /// Every entry of the table whose value differs from the value in
    /// force at the previous position, as {date, value} pairs (the date
    /// of the thread email at that position). Yields a list of fields.
    ValueChanged {
        thread: String,
        key: String,
    },
    /// Keeps only the preceding email set's emails dated strictly
    /// before the day. Yields a list of emails.
    BeforeDate {
        date: String,
    },
    /// Keeps only the preceding email set's emails dated strictly after
    /// the day (the boundary day itself is excluded). Yields a list of
    /// emails.
    AfterDate {
        date: String,
    },
    /// Persons whose LAST participation email predates the day; a
    /// person with no participation email never qualifies. Yields a
    /// list of entities.
    QuietSince {
        date: String,
    },
    /// Entities named in the email's prose (the world's `mentions`
    /// minus trap ids). Yields a list of entities.
    MentionsIn {
        email: String,
    },
    /// The sender of the preceding step's email — the second hop of a
    /// matter→email→sender bridge. Consumes the incoming email and
    /// yields a single entity.
    SenderOfCurrent,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectField {
    Name,
    Organization,
    Role,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct TieBreak {
    pub rule: TieBreakRule,
    /// Required when rule == explicit.
    pub entity: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TieBreakRule {
    None,
    Explicit,
}
